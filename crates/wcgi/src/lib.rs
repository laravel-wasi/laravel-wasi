//! WCGI (WebAssembly Common Gateway Interface) adapter for `laravel-wasi`.
//!
//! Runs any `laravel-rust` `axum::Router` on Wasmer and Wasmer Edge via the standard
//! `wasm32-wasip1` target (`runner = "https://webc.org/runner/wcgi"`) using stock `rustc`
//! without `wasix-org/rust` or `tokio::net`.
//!
//! Each incoming HTTP request is delivered by Wasmer's WCGI runner as CGI/1.1 environment
//! variables plus request body bytes on `stdin`. This adapter parses those into an
//! [`http::Request<axum::body::Body>`], dispatches it to the application's [`axum::Router`]
//! via [`tower::ServiceExt::oneshot`], and writes a CGI/1.1 response (`Status:` line, headers,
//! blank line, body) to `stdout`.

use std::fmt::Display;
use std::future::Future;
use std::io::{self, Read as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;

use axum::Router;
use axum::body::Body;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, StatusCode, Uri};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

/// Builds an [`http::Request<Body>`] and optional client [`SocketAddr`] from CGI/1.1
/// environment variables and raw request body bytes.
///
/// # Errors
///
/// Returns an error string if `REQUEST_METHOD` or the constructed request URI is invalid.
pub fn build_request_from_cgi<I, K, V>(
    vars: I,
    body: Vec<u8>,
) -> Result<(Request<Body>, Option<SocketAddr>), String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut method_str = String::from("GET");
    let mut script_name = String::new();
    let mut path_info = String::new();
    let mut query_string = String::new();
    let mut request_uri: Option<String> = None;
    let mut server_name = String::new();
    let mut server_port = String::new();
    let mut remote_addr = String::new();
    let mut remote_port: u16 = 0;
    let mut headers = HeaderMap::new();

    for (raw_key, raw_val) in vars {
        let key = raw_key.as_ref();
        let val = raw_val.as_ref();
        match key {
            "REQUEST_METHOD" if !val.is_empty() => method_str = val.to_owned(),
            "SCRIPT_NAME" => script_name = val.to_owned(),
            "PATH_INFO" => path_info = val.to_owned(),
            "QUERY_STRING" => query_string = val.to_owned(),
            "REQUEST_URI" if !val.is_empty() => request_uri = Some(val.to_owned()),
            "SERVER_NAME" => server_name = val.to_owned(),
            "SERVER_PORT" => server_port = val.to_owned(),
            "REMOTE_ADDR" => remote_addr = val.to_owned(),
            "REMOTE_PORT" => {
                if let Ok(port) = val.parse::<u16>() {
                    remote_port = port;
                }
            }
            "CONTENT_TYPE" if !val.is_empty() => {
                if let Ok(hv) = HeaderValue::from_str(val) {
                    headers.insert(header::CONTENT_TYPE, hv);
                }
            }
            "CONTENT_LENGTH" if !val.is_empty() => {
                if let Ok(hv) = HeaderValue::from_str(val) {
                    headers.insert(header::CONTENT_LENGTH, hv);
                }
            }
            _ if key.starts_with("HTTP_") => {
                let header_name = key["HTTP_".len()..].replace('_', "-").to_ascii_lowercase();
                if let (Ok(name), Ok(hv)) = (
                    HeaderName::from_bytes(header_name.as_bytes()),
                    HeaderValue::from_str(val),
                ) {
                    headers.append(name, hv);
                }
            }
            _ => {}
        }
    }

    if !headers.contains_key(header::HOST) && !server_name.is_empty() {
        let host = if server_port.is_empty() || server_port == "80" || server_port == "443" {
            server_name
        } else {
            format!("{server_name}:{server_port}")
        };
        if let Ok(hv) = HeaderValue::from_str(&host) {
            headers.insert(header::HOST, hv);
        }
    }

    let method = Method::from_bytes(method_str.as_bytes())
        .map_err(|e| format!("invalid REQUEST_METHOD `{method_str}`: {e}"))?;

    let target = build_request_target(
        request_uri.as_deref(),
        &script_name,
        &path_info,
        &query_string,
    );
    let uri: Uri = target
        .parse()
        .map_err(|e| format!("invalid request URI `{target}`: {e}"))?;

    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(map) = builder.headers_mut() {
        *map = headers;
    }
    let request = builder
        .body(Body::from(body))
        .map_err(|e| format!("failed to build HTTP request: {e}"))?;

    let peer = parse_remote_addr(&remote_addr, remote_port);
    Ok((request, peer))
}

fn build_request_target(
    request_uri: Option<&str>,
    script_name: &str,
    path_info: &str,
    query_string: &str,
) -> String {
    if !path_info.is_empty() || !script_name.is_empty() {
        let mut path = String::with_capacity(script_name.len() + path_info.len() + 1);
        if !script_name.is_empty() {
            path.push_str(script_name);
        }
        if !path_info.is_empty() {
            if !path.ends_with('/') && !path_info.starts_with('/') {
                path.push('/');
            }
            path.push_str(path_info);
        }
        if path.is_empty() {
            path.push('/');
        } else if !path.starts_with('/') {
            path.insert(0, '/');
        }
        if !query_string.is_empty() {
            path.push('?');
            path.push_str(query_string);
        }
        return path;
    }

    if let Some(uri) = request_uri {
        let mut target = if uri.starts_with('/') {
            uri.to_owned()
        } else {
            format!("/{uri}")
        };
        if !query_string.is_empty() && !target.contains('?') {
            target.push('?');
            target.push_str(query_string);
        }
        return target;
    }

    if query_string.is_empty() {
        "/".to_owned()
    } else {
        format!("/?{query_string}")
    }
}

fn parse_remote_addr(raw: &str, fallback_port: u16) -> Option<SocketAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Some(addr);
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, fallback_port));
    }
    None
}

/// Writes an HTTP response in CGI/1.1 wire format to `writer`.
///
/// Emits `Status: <code> <reason>\r\n`, all response headers (preserving repeated headers such
/// as `Set-Cookie`, while omitting hop-by-hop `Transfer-Encoding`), a blank `\r\n`, and the
/// response body bytes.
///
/// # Errors
///
/// Propagates any [`io::Error`] from `writer`.
pub fn write_cgi_response<W: io::Write>(
    writer: &mut W,
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) -> io::Result<()> {
    let reason = status.canonical_reason().unwrap_or("");
    if reason.is_empty() {
        write!(writer, "Status: {}\r\n", status.as_u16())?;
    } else {
        write!(writer, "Status: {} {reason}\r\n", status.as_u16())?;
    }

    for (name, value) in headers {
        if name == header::TRANSFER_ENCODING {
            continue;
        }
        writer.write_all(name.as_str().as_bytes())?;
        writer.write_all(b": ")?;
        writer.write_all(value.as_bytes())?;
        writer.write_all(b"\r\n")?;
    }

    writer.write_all(b"\r\n")?;
    writer.write_all(body)?;
    writer.flush()
}

fn write_error_response<W: io::Write>(
    writer: &mut W,
    status: StatusCode,
    message: &str,
) -> io::Result<()> {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    write_cgi_response(writer, status, &headers, message.as_bytes())
}

/// Dispatches a single CGI request through an async `boot` function that produces an
/// [`axum::Router`], writing the CGI/1.1 response into `out`.
///
/// `connect` converts the client [`SocketAddr`] (defaulting to `127.0.0.1:0` when
/// `REMOTE_ADDR` is absent) into the request extension expected by the application.
pub async fn handle_cgi<Boot, Booting, Failure, Connect, Connected, W>(
    vars: Vec<(String, String)>,
    body: Vec<u8>,
    boot: Boot,
    connect: Connect,
    out: &mut W,
) -> Result<(), String>
where
    Boot: FnOnce() -> Booting,
    Booting: Future<Output = Result<Router, Failure>>,
    Failure: Display,
    Connect: FnOnce(SocketAddr) -> Connected,
    Connected: Clone + Send + Sync + 'static,
    W: io::Write,
{
    let (mut request, peer) = match build_request_from_cgi(vars, body) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = write_error_response(out, StatusCode::BAD_REQUEST, &err);
            return Err(err);
        }
    };

    let addr = peer.unwrap_or_else(|| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    request.extensions_mut().insert(connect(addr));

    let router = match boot().await {
        Ok(router) => router,
        Err(err) => {
            let msg = format!("application boot failed: {err}");
            let _ = write_error_response(out, StatusCode::INTERNAL_SERVER_ERROR, &msg);
            return Err(msg);
        }
    };

    let response = match router.oneshot(request).await {
        Ok(resp) => resp,
        Err(never) => match never {},
    };

    let (parts, resp_body) = response.into_parts();
    let collected = match resp_body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(err) => {
            let msg = format!("failed to collect response body: {err}");
            let _ = write_error_response(out, StatusCode::INTERNAL_SERVER_ERROR, &msg);
            return Err(msg);
        }
    };

    write_cgi_response(out, parts.status, &parts.headers, &collected)
        .map_err(|e| format!("failed to write CGI response: {e}"))
}

/// WCGI process entrypoint: reads CGI environment variables and `stdin`, boots and dispatches
/// the application [`axum::Router`] on a single-threaded Tokio runtime, and writes the CGI/1.1
/// response to `stdout`.
pub fn run<Boot, Booting, Failure, Connect, Connected>(boot: Boot, connect: Connect) -> ExitCode
where
    Boot: FnOnce() -> Booting,
    Booting: Future<Output = Result<Router, Failure>>,
    Failure: Display,
    Connect: FnOnce(SocketAddr) -> Connected,
    Connected: Clone + Send + Sync + 'static,
{
    let vars: Vec<(String, String)> = std::env::vars().collect();
    let content_length = vars
        .iter()
        .find(|(k, _)| k == "CONTENT_LENGTH")
        .and_then(|(_, v)| v.parse::<usize>().ok());

    let mut body = Vec::new();
    let read_result = match content_length {
        Some(0) => Ok(0),
        Some(len) => {
            body.reserve(len.min(1024 * 1024));
            io::stdin().take(len as u64).read_to_end(&mut body)
        }
        None => {
            // Only read stdin when a body may be present; avoids blocking if stdin is left open on GET/HEAD.
            let method = vars
                .iter()
                .find(|(k, _)| k == "REQUEST_METHOD")
                .map(|(_, v)| v.as_str())
                .unwrap_or("GET");
            if matches!(method, "GET" | "HEAD" | "DELETE" | "OPTIONS") {
                Ok(0)
            } else {
                io::stdin().read_to_end(&mut body)
            }
        }
    };

    let mut stdout = io::stdout().lock();
    if let Err(err) = read_result {
        let msg = format!("failed to read CGI stdin: {err}");
        eprintln!("{msg}");
        let _ = write_error_response(&mut stdout, StatusCode::BAD_REQUEST, &msg);
        return ExitCode::FAILURE;
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let msg = format!("failed to start Tokio runtime: {err}");
            eprintln!("{msg}");
            let _ = write_error_response(&mut stdout, StatusCode::INTERNAL_SERVER_ERROR, &msg);
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(handle_cgi(vars, body, boot, connect, &mut stdout)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Extension;
    use axum::response::IntoResponse;
    use axum::routing::{get, post};

    #[derive(Clone, Debug)]
    struct TestConnectInfo(SocketAddr);

    #[test]
    fn parses_cgi_env_and_synthesizes_host() {
        let vars = vec![
            ("REQUEST_METHOD", "GET"),
            ("PATH_INFO", "/users/42"),
            ("QUERY_STRING", "tab=profile"),
            ("SERVER_NAME", "example.test"),
            ("SERVER_PORT", "8080"),
            ("REMOTE_ADDR", "203.0.113.10"),
            ("REMOTE_PORT", "54321"),
            ("HTTP_X_CUSTOM_HEADER", "hello-wcgi"),
            ("HTTP_ACCEPT", "application/json"),
        ];

        let (req, peer) = build_request_from_cgi(vars, Vec::new()).expect("valid CGI env");
        assert_eq!(req.method(), Method::GET);
        assert_eq!(req.uri(), "/users/42?tab=profile");
        assert_eq!(
            req.headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok()),
            Some("example.test:8080")
        );
        assert_eq!(
            req.headers()
                .get("x-custom-header")
                .and_then(|v| v.to_str().ok()),
            Some("hello-wcgi")
        );
        assert_eq!(peer, Some("203.0.113.10:54321".parse().unwrap()));
    }

    #[test]
    fn prefers_http_host_and_request_uri_fallback() {
        let vars = vec![
            ("REQUEST_METHOD", "POST"),
            ("REQUEST_URI", "/api/items?page=2"),
            ("SERVER_NAME", "internal.local"),
            ("HTTP_HOST", "public.example.com"),
            ("CONTENT_TYPE", "application/json"),
            ("CONTENT_LENGTH", "11"),
        ];

        let (req, peer) =
            build_request_from_cgi(vars, b"{\"ok\":true}".to_vec()).expect("valid CGI env");
        assert_eq!(req.method(), Method::POST);
        assert_eq!(req.uri(), "/api/items?page=2");
        assert_eq!(
            req.headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok()),
            Some("public.example.com")
        );
        assert_eq!(
            req.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        assert_eq!(peer, None);
    }

    #[test]
    fn writes_cgi_response_preserving_multiple_set_cookie_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
        headers.append(header::SET_COOKIE, HeaderValue::from_static("a=1; Path=/"));
        headers.append(
            header::SET_COOKIE,
            HeaderValue::from_static("b=2; HttpOnly"),
        );
        headers.insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );

        let mut buf = Vec::new();
        write_cgi_response(&mut buf, StatusCode::OK, &headers, b"<h1>Hi</h1>")
            .expect("write succeeds");
        let text = String::from_utf8(buf).expect("utf-8");
        assert!(text.starts_with("Status: 200 OK\r\n"));
        assert!(text.contains("set-cookie: a=1; Path=/\r\n"));
        assert!(text.contains("set-cookie: b=2; HttpOnly\r\n"));
        assert!(!text.contains("transfer-encoding"));
        assert!(text.ends_with("\r\n\r\n<h1>Hi</h1>"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handle_cgi_dispatches_axum_router_roundtrip() {
        let app = Router::new()
            .route(
                "/hello",
                get(
                    |Extension(TestConnectInfo(addr)): Extension<TestConnectInfo>| async move {
                        (
                            StatusCode::IM_A_TEAPOT,
                            [("x-peer", addr.to_string())],
                            "teapot-body",
                        )
                            .into_response()
                    },
                ),
            )
            .route(
                "/echo",
                post(|body: String| async move { format!("echo:{body}") }),
            );

        let mut out = Vec::new();
        handle_cgi(
            vec![
                ("REQUEST_METHOD".into(), "GET".into()),
                ("PATH_INFO".into(), "/hello".into()),
                ("REMOTE_ADDR".into(), "198.51.100.7".into()),
            ],
            Vec::new(),
            move || async move { Ok::<_, String>(app) },
            TestConnectInfo,
            &mut out,
        )
        .await
        .expect("GET succeeds");
        let text = String::from_utf8(out).expect("utf-8");
        assert!(text.starts_with("Status: 418 I'm a teapot\r\n"));
        assert!(text.contains("x-peer: 198.51.100.7:0\r\n"));
        assert!(text.ends_with("\r\n\r\nteapot-body"));

        let echo_app = Router::new().route(
            "/echo",
            post(|body: String| async move { format!("echo:{body}") }),
        );
        let mut out2 = Vec::new();
        handle_cgi(
            vec![
                ("REQUEST_METHOD".into(), "POST".into()),
                ("PATH_INFO".into(), "/echo".into()),
                ("CONTENT_LENGTH".into(), "5".into()),
            ],
            b"hello".to_vec(),
            move || async move { Ok::<_, String>(echo_app) },
            TestConnectInfo,
            &mut out2,
        )
        .await
        .expect("POST succeeds");
        let text2 = String::from_utf8(out2).expect("utf-8");
        assert!(text2.starts_with("Status: 200 OK\r\n"));
        assert!(text2.ends_with("\r\n\r\necho:hello"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handle_cgi_writes_500_on_boot_error() {
        let mut out = Vec::new();
        let res = handle_cgi(
            vec![
                ("REQUEST_METHOD".into(), "GET".into()),
                ("PATH_INFO".into(), "/".into()),
            ],
            Vec::new(),
            || async { Err::<Router, _>("missing APP_KEY") },
            TestConnectInfo,
            &mut out,
        )
        .await;
        assert!(res.is_err());
        let text = String::from_utf8(out).expect("utf-8");
        assert!(text.starts_with("Status: 500 Internal Server Error\r\n"));
        assert!(text.contains("missing APP_KEY"));
    }
}
