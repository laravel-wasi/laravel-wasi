//! WASI Preview 3 (`wasi:http/handler@0.3`) entrypoint for Spin 4.3+ with instance reuse.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll, Waker};

use axum::Router;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Uri, header};
use http_body::Body as _;
use http_body_util::BodyExt as _;
use tokio::runtime::Runtime;
use tower::ServiceExt as _;
use wasip3::exports::http::handler::Guest;
use wasip3::http::types::{
    ErrorCode, Fields, Method as P3Method, Request as P3Request, Response as P3Response, Scheme,
};

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static ROUTER: OnceLock<Result<Router, String>> = OnceLock::new();

fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("current-thread tokio runtime")
    })
}

fn router() -> Result<&'static Router, &'static str> {
    ROUTER
        .get_or_init(|| {
            runtime()
                .block_on(laravel::__wasi::router(compare_app::configure()))
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(String::as_str)
}

fn convert_method(method: &P3Method) -> Method {
    match method {
        P3Method::Get => Method::GET,
        P3Method::Head => Method::HEAD,
        P3Method::Post => Method::POST,
        P3Method::Put => Method::PUT,
        P3Method::Delete => Method::DELETE,
        P3Method::Connect => Method::CONNECT,
        P3Method::Options => Method::OPTIONS,
        P3Method::Trace => Method::TRACE,
        P3Method::Patch => Method::PATCH,
        P3Method::Other(name) => Method::from_bytes(name.as_bytes()).unwrap_or(Method::GET),
    }
}

enum DecodeError {
    PayloadTooLarge,
    Wasi(ErrorCode),
}

async fn decode_request(request: P3Request) -> Result<Request<axum::body::Body>, DecodeError> {
    let method = convert_method(&request.get_method());
    let path_and_query = request
        .get_path_with_query()
        .unwrap_or_else(|| "/".to_owned());

    let raw_headers = request.get_headers().copy_all();
    let mut headers = HeaderMap::with_capacity(raw_headers.len() + 1);
    for (name, value) in raw_headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_bytes(&value),
        ) {
            headers.append(name, value);
        }
    }
    let mut authority: Option<String> = None;
    if !headers.contains_key(header::HOST) {
        authority = request.get_authority();
        if let Some(ref auth) = authority
            && let Ok(value) = HeaderValue::from_str(auth)
        {
            headers.insert(header::HOST, value);
        }
    }

    let scheme_str = match request.get_scheme() {
        Some(Scheme::Https) => Some("https".to_owned()),
        Some(Scheme::Other(other)) if !other.eq_ignore_ascii_case("http") => Some(other),
        _ => None,
    };
    let uri: Uri = if path_and_query == "*" {
        Uri::try_from("*").map_err(|_| DecodeError::Wasi(ErrorCode::HttpRequestUriInvalid))?
    } else if let Some(scheme) = scheme_str {
        if authority.is_none() && !headers.contains_key(header::HOST) {
            authority = request.get_authority();
        }
        let host = authority
            .as_deref()
            .or_else(|| headers.get(header::HOST).and_then(|v| v.to_str().ok()));
        if let Some(host) = host {
            let full = if path_and_query.starts_with('/') {
                format!("{scheme}://{host}{path_and_query}")
            } else {
                format!("{scheme}://{host}/{path_and_query}")
            };
            Uri::try_from(full).map_err(|_| DecodeError::Wasi(ErrorCode::HttpRequestUriInvalid))?
        } else {
            path_and_query
                .parse()
                .map_err(|_| DecodeError::Wasi(ErrorCode::HttpRequestUriInvalid))?
        }
    } else {
        path_and_query
            .parse()
            .map_err(|_| DecodeError::Wasi(ErrorCode::HttpRequestUriInvalid))?
    };

    let declared_len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok());

    let has_body = (!matches!(method, Method::GET | Method::HEAD) && declared_len != Some(0))
        || declared_len.is_some_and(|n| n > 0)
        || headers.contains_key(header::TRANSFER_ENCODING);

    const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
    if declared_len.is_some_and(|n| n > MAX_BODY_BYTES) {
        return Err(DecodeError::PayloadTooLarge);
    }

    let body = if !has_body {
        axum::body::Body::empty()
    } else {
        let (res_tx, res_rx) = wasip3::wit_future::new(|| Ok(()));
        let (mut reader, _trailers_rx) = P3Request::consume_body(request, res_rx);
        let mut buf = Vec::with_capacity(declared_len.unwrap_or(0).min(64 * 1024));
        loop {
            let (status, chunk) = reader.read(Vec::with_capacity(16 * 1024)).await;
            if !chunk.is_empty() {
                if buf.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
                    drop(reader);
                    drop(res_tx);
                    return Err(DecodeError::PayloadTooLarge);
                }
                buf.extend_from_slice(&chunk);
            }
            if matches!(status, wasip3::wit_bindgen::StreamResult::Dropped) {
                break;
            }
        }
        drop(res_tx);
        axum::body::Body::from(Bytes::from(buf))
    };

    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(map) = builder.headers_mut() {
        *map = headers;
    }
    builder
        .body(body)
        .map_err(|_| DecodeError::Wasi(ErrorCode::InternalError(None)))
}

fn build_p3_response(
    status: StatusCode,
    headers: &HeaderMap,
    bytes: Option<Bytes>,
) -> Result<P3Response, ErrorCode> {
    let entries: Vec<(String, Vec<u8>)> = headers
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.as_bytes().to_vec()))
        .collect();
    let fields = Fields::from_list(&entries).map_err(|_| ErrorCode::InternalError(None))?;

    match bytes {
        Some(bytes) if !bytes.is_empty() => {
            let (mut stream_tx, stream_rx) = wasip3::wit_stream::new();
            let (trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
            let (response, _result_rx) = P3Response::new(fields, Some(stream_rx), trailers_rx);
            if status != StatusCode::OK {
                let _ = response.set_status_code(status.as_u16());
            }
            wasip3::spawn_local(async move {
                let _ = stream_tx.write_all(bytes.to_vec()).await;
                drop(stream_tx);
                let _ = trailers_tx.write(Ok(None)).await;
            });
            Ok(response)
        }
        _ => {
            let (trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
            let (response, _result_rx) = P3Response::new(fields, None, trailers_rx);
            if status != StatusCode::OK {
                let _ = response.set_status_code(status.as_u16());
            }
            wasip3::spawn_local(async move {
                let _ = trailers_tx.write(Ok(None)).await;
            });
            Ok(response)
        }
    }
}

fn build_p3_streaming_response(
    status: StatusCode,
    headers: &HeaderMap,
    first: Option<Bytes>,
    mut rest: axum::body::Body,
) -> Result<P3Response, ErrorCode> {
    let entries: Vec<(String, Vec<u8>)> = headers
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.as_bytes().to_vec()))
        .collect();
    let fields = Fields::from_list(&entries).map_err(|_| ErrorCode::InternalError(None))?;

    let (mut stream_tx, stream_rx) = wasip3::wit_stream::new();
    let (trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
    let (response, _result_rx) = P3Response::new(fields, Some(stream_rx), trailers_rx);
    if status != StatusCode::OK {
        let _ = response.set_status_code(status.as_u16());
    }
    wasip3::spawn_local(async move {
        let mut stream_err = false;
        if let Some(bytes) = first
            && !bytes.is_empty()
            && !stream_tx.write_all(bytes.to_vec()).await.is_empty()
        {
            stream_err = true;
        }
        if !stream_err {
            loop {
                match runtime().block_on(rest.frame()) {
                    Some(Ok(frame)) => {
                        if let Ok(chunk) = frame.into_data()
                            && !chunk.is_empty()
                            && !stream_tx.write_all(chunk.to_vec()).await.is_empty()
                        {
                            break;
                        }
                    }
                    Some(Err(_)) => {
                        drop(stream_tx);
                        let _ = trailers_tx.write(Err(ErrorCode::InternalError(None))).await;
                        return;
                    }
                    None => break,
                }
            }
        }
        drop(stream_tx);
        let _ = trailers_tx.write(Ok(None)).await;
    });
    Ok(response)
}

struct Server;

impl Guest for Server {
    async fn handle(request: P3Request) -> Result<P3Response, ErrorCode> {
        let Ok(router) = router() else {
            return build_p3_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &HeaderMap::new(),
                Some(Bytes::from_static(b"The application failed to start.")),
            );
        };

        let req = match decode_request(request).await {
            Ok(req) => req,
            Err(DecodeError::PayloadTooLarge) => {
                return build_p3_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &HeaderMap::new(),
                    Some(Bytes::from_static(b"Payload Too Large")),
                );
            }
            Err(DecodeError::Wasi(code)) => return Err(code),
        };
        let is_head = *req.method() == Method::HEAD;

        let response = runtime().block_on(async {
            router
                .clone()
                .oneshot(req)
                .await
                .unwrap_or_else(|never: Infallible| match never {})
        });

        let (parts, mut body) = response.into_parts();
        if is_head || body.is_end_stream() {
            return build_p3_response(parts.status, &parts.headers, None);
        }

        // Fast path: single-frame ready body without spinning up Tokio again.
        let mut cx = Context::from_waker(Waker::noop());
        if let Poll::Ready(first) = Pin::new(&mut body).poll_frame(&mut cx) {
            match first {
                None => return build_p3_response(parts.status, &parts.headers, None),
                Some(Ok(frame)) if body.is_end_stream() => {
                    return build_p3_response(parts.status, &parts.headers, frame.into_data().ok());
                }
                Some(Ok(frame)) => {
                    return build_p3_streaming_response(
                        parts.status,
                        &parts.headers,
                        frame.into_data().ok(),
                        body,
                    );
                }
                Some(Err(_)) => return Err(ErrorCode::InternalError(None)),
            }
        }

        build_p3_streaming_response(parts.status, &parts.headers, None, body)
    }
}

wasip3::http::service::export!(Server with_types_in wasip3);
