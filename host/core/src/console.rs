//! The host's half of the console bridge: a command of the application, run inside its component by a
//! signed `POST /__laravel/console` (`docs/contracts.md`, sections 2.1 and 3).
//!
//! [`run`] sends the request to a [`Host`] in this process; [`run_at`] sends it to a component served
//! elsewhere, such as under `spin up` or `wasmtime serve`.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use http::{Method, Request, StatusCode, Uri, header};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use sha2::{Digest, Sha256};
use wasmtime::error::Context as _;

use crate::Host;

/// Where the bridge is mounted.
pub const CONSOLE: &str = "/__laravel/console";
/// What the signing key is derived from `APP_KEY` with.
const DERIVATION: &[u8] = b"laravel-wasi:internal-route:v1";
/// The longest answer [`run_at`] reads from a site: 64 MiB, far past any command's output.
const MAX_ANSWER: usize = 64 * 1024 * 1024;

/// What a command printed, and how it exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// The key the guest checks signatures with, from its environment: `LARAVEL_WASI_INTERNAL_KEY` when
/// set, otherwise one derived from `APP_KEY`.
///
/// # Errors
///
/// When neither is set, or `LARAVEL_WASI_INTERNAL_KEY` is shorter than 32 bytes or isn't valid base64
/// after its `base64:` prefix.
pub fn signing_key(env: &[(String, String)]) -> wasmtime::Result<Vec<u8>> {
    let variable = |name: &str| {
        env.iter()
            .rev()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.as_bytes())
    };
    let decoded = |value: &[u8], name: &str| match value.strip_prefix(b"base64:") {
        Some(encoded) => base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .with_context(|| format!("`{name}` isn't valid base64 after `base64:`")),
        None => Ok(value.to_vec()),
    };
    if let Some(key) = variable("LARAVEL_WASI_INTERNAL_KEY") {
        let key = decoded(key, "LARAVEL_WASI_INTERNAL_KEY")?;
        wasmtime::ensure!(
            key.len() >= 32,
            "`LARAVEL_WASI_INTERNAL_KEY` must be at least 32 bytes"
        );
        return Ok(key);
    }
    let app_key = variable("APP_KEY").context(
        "the guest has neither `APP_KEY` nor `LARAVEL_WASI_INTERNAL_KEY`, so it can't check a signed \
         command: set one in `[variables]` or with `--env`",
    )?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&decoded(app_key, "APP_KEY")?)
        .expect("HMAC accepts keys of any length");
    mac.update(DERIVATION);
    Ok(mac.finalize().into_bytes().to_vec())
}

/// `POST` to a signed reserved route `path` with JSON `body`, signed with `key` at `timestamp`
/// (Unix seconds) with `nonce`.
#[must_use]
pub(crate) fn sign_post(
    key: &[u8],
    path: &str,
    body: Vec<u8>,
    timestamp: u64,
    nonce: &str,
) -> Request<Full<Bytes>> {
    let timestamp = timestamp.to_string();
    let canonical = format!(
        "POST\n{path}\n{timestamp}\n{nonce}\n{}",
        hex::encode(Sha256::digest(&body))
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(canonical.as_bytes());
    let signature = format!("v1={}", hex::encode(mac.finalize().into_bytes()));
    Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-laravel-wasi-timestamp", timestamp)
        .header("x-laravel-wasi-nonce", nonce)
        .header("x-laravel-wasi-signature", signature)
        .body(Full::new(Bytes::from(body)))
        .expect("the request's parts are valid")
}

/// `POST` to a signed reserved route `path` with JSON `body` using the current system clock and a
/// fresh random nonce.
pub(crate) fn signed_post(
    key: &[u8],
    path: &str,
    body: Vec<u8>,
    host: &str,
) -> wasmtime::Result<Request<Full<Bytes>>> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the clock is before 1970")?
        .as_secs();
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce)
        .map_err(|error| wasmtime::format_err!("couldn't make a nonce: {error}"))?;
    let mut request = sign_post(key, path, body, timestamp, &hex::encode(nonce));
    request.headers_mut().insert(header::HOST, host.parse()?);
    Ok(request)
}

/// `POST /__laravel/console` running `argv`, signed with `key` at `timestamp` (Unix seconds) with
/// `nonce`.
///
/// # Panics
///
/// When `argv` can't be written as JSON, which strings always can.
#[must_use]
pub fn signed_request(
    key: &[u8],
    argv: &[String],
    timestamp: u64,
    nonce: &str,
) -> Request<Full<Bytes>> {
    let body = serde_json::to_vec(&serde_json::json!({ "argv": argv }))
        .expect("strings are written as JSON");
    sign_post(key, CONSOLE, body, timestamp, nonce)
}

/// Runs `argv` in `host`'s component, signed with the key from `host`'s guest environment.
///
/// # Errors
///
/// When the guest has no key, or the bridge doesn't run the command: see [`read`].
pub async fn run(host: &Host, argv: &[String]) -> wasmtime::Result<Outcome> {
    let key = signing_key(&host.handler.state().options.env)?;
    let request = signed(&key, argv, "localhost")?;
    let response = host
        .respond(request, SocketAddr::from(([127, 0, 0, 1], 0)))
        .await;
    let (parts, body) = response.into_parts();
    let body = body
        .collect()
        .await
        .map_err(|error| wasmtime::format_err!("the command's output was cut short: {error}"))?
        .to_bytes();
    read(parts.status, &body)
}

/// Runs `argv` in the component served at `site`, such as `https://app.example.com` or
/// `http://127.0.0.1:3000`, signed with `key`, waiting at most `timeout` for the whole exchange.
///
/// The answer isn't signed, so only the transport vouches for the exit code. `https://` is checked
/// against this system's root certificates. Plain `http://` is sent to a loopback host (`127.0.0.0/8`,
/// `::1` or `localhost`), and to any other only with `allow_plaintext`.
///
/// # Errors
///
/// When `site` isn't such an address, can't be reached, doesn't answer within `timeout` (the
/// command may then still be running there) or answers with more than 64 MiB, or the bridge doesn't
/// run the command: see [`read`].
pub async fn run_at(
    site: &str,
    key: &[u8],
    argv: &[String],
    timeout: Duration,
    allow_plaintext: bool,
) -> wasmtime::Result<Outcome> {
    let uri = console_uri(site, allow_plaintext)?;
    let authority = uri.authority().expect("console_uri has an authority");
    let mut request = signed(key, argv, authority.as_str())?;
    let https = uri.scheme_str() == Some("https");
    *request.uri_mut() = uri;
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new());
    let exchange = async {
        let response = if https {
            let connector = hyper_rustls::HttpsConnectorBuilder::new()
                .with_native_roots()
                .context("couldn't load this system's root certificates")?
                .https_only()
                .enable_http1()
                .build();
            client.build(connector).request(request).await
        } else {
            client.build_http().request(request).await
        }
        .with_context(|| format!("couldn't reach `{site}`"))?;
        let status = response.status();
        let body = Limited::new(response.into_body(), MAX_ANSWER)
            .collect()
            .await
            .map_err(|error| {
                if error.is::<LengthLimitError>() {
                    wasmtime::format_err!(
                        "the answer from `{site}` is longer than {} MiB, so this client stopped \
                         reading it, but the command may have run there",
                        MAX_ANSWER / (1024 * 1024)
                    )
                } else {
                    wasmtime::format_err!("the answer from `{site}` was cut short: {error}")
                }
            })?
            .to_bytes();
        wasmtime::Result::<_>::Ok((status, body))
    };
    let (status, body) = tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| {
            wasmtime::format_err!(
                "`{site}` didn't answer within {timeout:?}, so this client stopped waiting, but the \
                 command may still be running there: check before running it again, and raise \
                 `--request-timeout` for a command that takes longer"
            )
        })??;
    read(status, &body)
}

/// Where [`run_at`] sends a command for `site`, if its transport is allowed.
fn console_uri(site: &str, allow_plaintext: bool) -> wasmtime::Result<Uri> {
    let base = site
        .parse::<Uri>()
        .ok()
        .filter(|base| {
            matches!(base.scheme_str(), Some("http" | "https")) && base.authority().is_some()
        })
        .with_context(|| {
            format!(
                "`{site}` isn't an address such as https://app.example.com or http://127.0.0.1:3000"
            )
        })?;
    // Not quoted: it may hold a password, which the `Host` header would also carry.
    wasmtime::ensure!(
        !base
            .authority()
            .expect("checked above")
            .as_str()
            .contains('@'),
        "the address has a user name or password before its host, which the console bridge has no \
         use for: it checks the request's signature. Give the address without them"
    );
    // The bridge is mounted at the site's root, so a path would be dropped without a word.
    wasmtime::ensure!(
        matches!(base.path(), "" | "/") && base.query().is_none(),
        "`{site}` has a path or a query: the console bridge is at `{CONSOLE}` of the site's root, so \
         give the address alone, such as {}://{}",
        base.scheme_str().expect("checked above"),
        base.authority().expect("checked above")
    );
    let authority = base.authority().expect("checked above").clone();
    let plaintext = base.scheme_str() == Some("http");
    if plaintext && !allow_plaintext {
        let host = authority.host();
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback());
        wasmtime::ensure!(
            loopback,
            "`{site}` is plain http:// to a host that isn't loopback: the command, and the exit code \
             it answers with, would cross the network unencrypted and unauthenticated, for anyone on \
             the path to read or change. Use https://, or pass `--allow-plaintext` to send it anyway"
        );
    }
    Ok(Uri::builder()
        .scheme(if plaintext { "http" } else { "https" })
        .authority(authority)
        .path_and_query(CONSOLE)
        .build()?)
}

fn signed(key: &[u8], argv: &[String], host: &str) -> wasmtime::Result<Request<Full<Bytes>>> {
    let body = serde_json::to_vec(&serde_json::json!({ "argv": argv }))
        .expect("strings are written as JSON");
    signed_post(key, CONSOLE, body, host)
}

/// The bridge's answer: its output frames, or why it didn't run the command.
///
/// # Errors
///
/// On a status other than `200 OK` (`401` for a bad signature, a replay or a clock more than a minute
/// off; `404` when the bridge is off or missing; `413` for arguments past the body limit; `503` with
/// no key or no database to record nonces in; `504` for a command that ran past the request limit),
/// or frames that don't end with an exit code.
pub fn read(status: StatusCode, body: &[u8]) -> wasmtime::Result<Outcome> {
    let why = match status {
        StatusCode::OK => None,
        StatusCode::UNAUTHORIZED => Some(
            "the signature was refused: the guest's key differs, the clocks are more than a minute \
             apart, or the request was replayed",
        ),
        StatusCode::NOT_FOUND => Some(
            "the application has no console bridge: it isn't built with `laravel::main!`, or \
             `LARAVEL_WASI_CONSOLE` is false",
        ),
        StatusCode::SERVICE_UNAVAILABLE => Some(
            "the bridge can't check signed requests: the guest has no key, or no default database \
             to record their nonces in",
        ),
        StatusCode::GATEWAY_TIMEOUT => Some(
            "the command ran past the request timeout of the host running it, which stopped it: \
             raise it with `--request-timeout` or `limits.request_timeout_ms`, on the serving host \
             when the command was sent with `--url`",
        ),
        StatusCode::PAYLOAD_TOO_LARGE => Some(
            "the command's request is larger than the host running it accepts: its arguments \
             exceed `limits.max_body_bytes`",
        ),
        _ => Some(""),
    };
    if let Some(why) = why {
        let answer = String::from_utf8_lossy(body);
        let answer = answer.trim();
        wasmtime::bail!(
            "the console bridge answered {status}{}{}",
            if why.is_empty() {
                String::new()
            } else {
                format!(": {why}")
            },
            if answer.is_empty() {
                String::new()
            } else {
                format!(" ({answer})")
            }
        );
    }

    let (mut stdout, mut stderr, mut exit_code) = (String::new(), String::new(), None);
    for line in body
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let frame: serde_json::Value = serde_json::from_slice(line)
            .context("the console bridge sent a frame that isn't JSON")?;
        if let Some(code) = frame.get("exit_code") {
            exit_code = Some(
                code.as_i64()
                    .and_then(|code| i32::try_from(code).ok())
                    .with_context(|| {
                        format!("the console bridge sent an exit code that isn't one: `{code}`")
                    })?,
            );
            continue;
        }
        let data = frame
            .get("data")
            .and_then(|data| data.as_str())
            .unwrap_or_default();
        match frame.get("stream").and_then(|stream| stream.as_str()) {
            Some("stderr") => stderr.push_str(data),
            _ => stdout.push_str(data),
        }
    }
    Ok(Outcome {
        stdout,
        stderr,
        exit_code: exit_code.context("the console bridge's answer ended without an exit code")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP_KEY: &str = "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    /// The same request as `scripts/lib/console.sh` signs, which the guest's tests check.
    #[test]
    fn a_request_is_signed_as_the_contract_says() {
        let key = signing_key(&env(&[("APP_KEY", APP_KEY)])).unwrap();
        assert_eq!(
            hex::encode(&key),
            "c189962444f792d3db330a99e51a0e3934f5f7a53097ec1538aa16410a033365"
        );
        let request = signed_request(
            &key,
            &["migrate".into(), "--force".into()],
            1_796_360_000,
            "00112233445566778899aabbccddeeff",
        );
        let header = |name: &str| request.headers()[name].to_str().unwrap().to_owned();
        assert_eq!(request.uri(), CONSOLE);
        assert_eq!(header("x-laravel-wasi-timestamp"), "1796360000");
        assert_eq!(
            header("x-laravel-wasi-signature"),
            "v1=155e5245b6def9270d7fcd8a975ac52f12883fe7c4f8128dee4ce7fed23e4d8e"
        );
    }

    #[test]
    fn the_internal_key_comes_first_and_must_be_long_enough() {
        let internal = "base64:".to_owned() + &"QkJC".repeat(11);
        let key = signing_key(&env(&[
            ("APP_KEY", APP_KEY),
            ("LARAVEL_WASI_INTERNAL_KEY", &internal),
        ]))
        .unwrap();
        assert_eq!(key, vec![b'B'; 33]);
        let short = signing_key(&env(&[("LARAVEL_WASI_INTERNAL_KEY", "too-short")])).unwrap_err();
        assert!(short.to_string().contains("at least 32 bytes"), "{short}");
        let none = signing_key(&[]).unwrap_err();
        assert!(none.to_string().contains("APP_KEY"), "{none}");
    }

    #[test]
    fn frames_become_output_and_an_exit_code() {
        let body = b"{\"stream\":\"stdout\",\"data\":\"Migrated\\n\"}\n{\"stream\":\"stderr\",\"data\":\"warn\"}\n{\"exit_code\":3}\n";
        assert_eq!(
            read(StatusCode::OK, body).unwrap(),
            Outcome {
                stdout: "Migrated\n".into(),
                stderr: "warn".into(),
                exit_code: 3,
            }
        );
        for code in ["4294967296", "\"0\"", "1.5"] {
            let odd = read(
                StatusCode::OK,
                format!("{{\"exit_code\":{code}}}\n").as_bytes(),
            )
            .unwrap_err()
            .to_string();
            assert!(odd.contains("isn't one") && odd.contains(code), "{odd}");
        }
        let cut = read(StatusCode::OK, b"{\"stream\":\"stdout\",\"data\":\"\"}\n").unwrap_err();
        assert!(cut.to_string().contains("without an exit code"), "{cut}");
        let refused = read(StatusCode::UNAUTHORIZED, b"").unwrap_err();
        assert!(
            refused.to_string().contains("signature was refused"),
            "{refused}"
        );
    }

    #[test]
    fn a_command_past_the_host_limits_is_explained() {
        let late = read(StatusCode::GATEWAY_TIMEOUT, b"")
            .unwrap_err()
            .to_string();
        assert!(
            late.contains("request timeout") && late.contains("`--request-timeout`"),
            "{late}"
        );
        let large = read(StatusCode::PAYLOAD_TOO_LARGE, b"")
            .unwrap_err()
            .to_string();
        assert!(large.contains("`limits.max_body_bytes`"), "{large}");
    }

    #[test]
    fn plain_http_is_sent_only_to_loopback_unless_allowed() {
        let uri = |site: &str, allow_plaintext| {
            console_uri(site, allow_plaintext).map(|uri| uri.to_string())
        };
        for site in [
            "http://127.0.0.1:3000",
            "http://127.8.9.10",
            "http://[::1]:3000",
            "http://localhost:3000",
            "http://LOCALHOST",
        ] {
            assert!(uri(site, false).is_ok(), "{site} was refused");
        }
        assert_eq!(
            uri("http://127.0.0.1:3000/", false).unwrap(),
            "http://127.0.0.1:3000/__laravel/console"
        );
        for site in [
            "https://user:secret@app.example.com",
            "http://user@127.0.0.1:3000",
        ] {
            let refused = uri(site, true).unwrap_err().to_string();
            assert!(
                refused.contains("user name or password") && !refused.contains("secret"),
                "{refused}"
            );
        }
        for site in [
            "http://127.0.0.1:3000/laravel",
            "https://app.example.com/laravel/",
            "https://app.example.com/?tenant=1",
        ] {
            let refused = uri(site, false).unwrap_err().to_string();
            assert!(refused.contains("has a path or a query"), "{refused}");
        }

        for site in [
            "http://10.0.0.5:3000",
            "http://app.example.com",
            "http://[::ffff:10.0.0.5]",
            "http://localhost.example.com",
        ] {
            let refused = uri(site, false).unwrap_err().to_string();
            assert!(
                refused.contains("isn't loopback") && refused.contains("`--allow-plaintext`"),
                "{refused}"
            );
            assert!(
                uri(site, true).is_ok(),
                "{site} was refused with --allow-plaintext"
            );
        }

        assert_eq!(
            uri("https://app.example.com", false).unwrap(),
            "https://app.example.com/__laravel/console"
        );
        for site in [
            "",
            "not an address",
            "app.example.com:3000",
            "ftp://app.example.com",
            "/path",
        ] {
            let error = uri(site, true).unwrap_err().to_string();
            assert!(
                error.contains("isn't an address such as"),
                "{site}: {error}"
            );
        }
    }

    #[tokio::test]
    async fn a_site_that_never_answers_times_out_saying_the_command_may_still_run() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", listener.local_addr().unwrap());
        // Accepts connections and holds them open without a word.
        let silent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        let error = run_at(
            &site,
            b"key",
            &["migrate".into()],
            Duration::from_millis(200),
            false,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("didn't answer within 200ms") && error.contains("may still be running"),
            "{error}"
        );
        silent.abort();
    }
}
