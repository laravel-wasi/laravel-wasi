//! Opt-in dynamic HTTP response compression (`--compress` / `LARAVEL_WASI_COMPRESS`).
//!
//! Negotiates `br` (Brotli) or `gzip` from the incoming `Accept-Encoding` header for buffered
//! dynamic responses (HTML, JSON, JS, CSS, SVG, Wasm) when `Content-Encoding` is absent and the
//! body exceeds [`MIN_COMPRESS_BYTES`]. Disabled by default so benchmarks and CDN-fronted
//! deployments pay zero overhead.

use std::io::Write;

/// Minimum response body size in bytes to consider for dynamic compression.
pub(crate) const MIN_COMPRESS_BYTES: usize = 1024;

/// Supported dynamic response encodings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    /// Brotli (`content-encoding: br`).
    Brotli,
    /// Gzip (`content-encoding: gzip`).
    Gzip,
}

impl Encoding {
    pub(crate) const fn header_value(self) -> &'static str {
        match self {
            Self::Brotli => "br",
            Self::Gzip => "gzip",
        }
    }
}

/// Negotiates the preferred encoding from raw HTTP/1.1 request headers (`key: value\r\n` lines).
///
/// Prefers `br` over `gzip` when both have equal non-zero quality values, respects `q=0` refusals,
/// and returns `None` when neither is acceptable.
pub(crate) fn negotiate(request_headers: &[u8]) -> Option<Encoding> {
    let mut br_q: Option<u16> = None;
    let mut gzip_q: Option<u16> = None;
    let mut star_q: Option<u16> = None;

    for line in request_headers.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|b| *b == b':') else {
            continue;
        };
        if !line[..colon].eq_ignore_ascii_case(b"accept-encoding") {
            continue;
        }
        let Ok(value) = std::str::from_utf8(&line[colon + 1..]) else {
            continue;
        };
        parse_accept_encoding_value(value, &mut br_q, &mut gzip_q, &mut star_q);
    }

    select_encoding(br_q, gzip_q, star_q)
}

/// Negotiates the preferred encoding from an `http::HeaderMap` (HTTP/2 and HTTP/3).
pub(crate) fn negotiate_header_map(headers: &http::HeaderMap) -> Option<Encoding> {
    let mut br_q: Option<u16> = None;
    let mut gzip_q: Option<u16> = None;
    let mut star_q: Option<u16> = None;

    for val in headers.get_all(http::header::ACCEPT_ENCODING) {
        if let Ok(s) = val.to_str() {
            parse_accept_encoding_value(s, &mut br_q, &mut gzip_q, &mut star_q);
        }
    }

    select_encoding(br_q, gzip_q, star_q)
}

fn parse_accept_encoding_value(
    value: &str,
    br_q: &mut Option<u16>,
    gzip_q: &mut Option<u16>,
    star_q: &mut Option<u16>,
) {
    for item in value.split(',') {
        let mut parts = item.split(';');
        let token = parts.next().unwrap_or("").trim();
        if token.is_empty() {
            continue;
        }
        let mut q: u16 = 1000;
        for param in parts {
            let param = param.trim();
            if let Some(raw_q) = param
                .strip_prefix("q=")
                .or_else(|| param.strip_prefix("Q="))
                && let Some(parsed) = parse_qvalue(raw_q.trim())
            {
                q = parsed;
            }
        }
        if token.eq_ignore_ascii_case("br") {
            *br_q = Some(q);
        } else if token.eq_ignore_ascii_case("gzip") || token.eq_ignore_ascii_case("x-gzip") {
            *gzip_q = Some(q);
        } else if token == "*" {
            *star_q = Some(q);
        }
    }
}

fn select_encoding(
    br_q: Option<u16>,
    gzip_q: Option<u16>,
    star_q: Option<u16>,
) -> Option<Encoding> {
    let br = br_q.or(star_q).unwrap_or(0);
    let gzip = gzip_q.or(star_q).unwrap_or(0);
    if br == 0 && gzip == 0 {
        return None;
    }
    if br >= gzip {
        Some(Encoding::Brotli)
    } else {
        Some(Encoding::Gzip)
    }
}

fn parse_qvalue(raw: &str) -> Option<u16> {
    let val: f32 = raw.parse().ok()?;
    if !(0.0..=1.0).contains(&val) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some((val * 1000.0).round() as u16)
}

/// Returns true if `content_type` (without parameters) is a compressible MIME type.
pub(crate) fn is_compressible_type(content_type: &[u8]) -> bool {
    let Ok(ct) = std::str::from_utf8(content_type) else {
        return false;
    };
    let mime = ct.split(';').next().unwrap_or("").trim();
    if mime.is_empty() {
        return false;
    }
    let lower = mime.to_ascii_lowercase();
    lower.starts_with("text/")
        || matches!(
            lower.as_str(),
            "application/json"
                | "application/javascript"
                | "application/ecmascript"
                | "application/xml"
                | "application/xhtml+xml"
                | "application/wasm"
                | "image/svg+xml"
        )
        || lower.ends_with("+json")
        || lower.ends_with("+xml")
}

/// Compresses `body` using fast dynamic settings for `encoding`.
pub(crate) fn compress_bytes(body: &[u8], encoding: Encoding) -> Option<Vec<u8>> {
    match encoding {
        Encoding::Gzip => {
            let mut enc = flate2::write::GzEncoder::new(
                Vec::with_capacity(body.len() / 2),
                flate2::Compression::fast(),
            );
            enc.write_all(body).ok()?;
            enc.finish().ok()
        }
        Encoding::Brotli => {
            let mut out = Vec::with_capacity(body.len() / 2);
            let mut writer = brotli::CompressorWriter::new(&mut out, 4096, 4, 22);
            writer.write_all(body).ok()?;
            writer.flush().ok()?;
            drop(writer);
            Some(out)
        }
    }
}

/// Conditionally compresses a buffered response's raw HTTP/1.1-style header block (`name: val\r\n`)
/// and `Bytes` body in place for HTTP/2 and HTTP/3.
///
/// Strips stale `content-length` when compressed (the framed transport recalculates it from the
/// compressed body), weakens strong ETags (`"..."` -> `W/"..."`), and emits `vary: accept-encoding`
/// on every eligible response.
#[cold]
#[inline(never)]
pub(crate) fn maybe_compress_raw_headers(
    request_method: &[u8],
    accepted: Option<Encoding>,
    status: u16,
    response_headers: &mut Vec<u8>,
    response_body: &mut bytes::Bytes,
) -> Option<Encoding> {
    if request_method == b"HEAD"
        || status < 200
        || status == 204
        || status == 206
        || status == 304
        || response_body.len() < MIN_COMPRESS_BYTES
    {
        return None;
    }
    let (has_ce, has_vary_ae, compressible, has_strong_etag) =
        inspect_response_headers(response_headers);
    if has_ce || !compressible {
        return None;
    }
    if !has_vary_ae {
        if !response_headers.is_empty() && !response_headers.ends_with(b"\r\n") {
            response_headers.extend_from_slice(b"\r\n");
        }
        response_headers.extend_from_slice(b"vary: accept-encoding\r\n");
    }
    let encoding = accepted?;
    let compressed = compress_bytes(response_body, encoding)?;
    if compressed.len() >= response_body.len() {
        return None;
    }
    // Rebuild header block stripping stale content-length and weakening strong ETags.
    let mut rebuilt = Vec::with_capacity(response_headers.len() + 40);
    for line in response_headers.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        if let Some(colon) = line.iter().position(|b| *b == b':') {
            let name = &line[..colon];
            if name.eq_ignore_ascii_case(b"content-length") {
                continue;
            }
            if has_strong_etag && name.eq_ignore_ascii_case(b"etag") {
                let val = trim_ascii_start(&line[colon + 1..]);
                if val.starts_with(b"\"") {
                    rebuilt.extend_from_slice(b"etag: W/");
                    rebuilt.extend_from_slice(val);
                    rebuilt.extend_from_slice(b"\r\n");
                    continue;
                }
            }
        }
        rebuilt.extend_from_slice(line);
        rebuilt.extend_from_slice(b"\r\n");
    }
    rebuilt.extend_from_slice(b"content-encoding: ");
    rebuilt.extend_from_slice(encoding.header_value().as_bytes());
    rebuilt.extend_from_slice(b"\r\n");
    *response_headers = rebuilt;
    *response_body = bytes::Bytes::from(compressed);
    Some(encoding)
}

/// Conditionally compresses a full HTTP/1.1 formatted buffer (from the mailbox fast path) in
/// place, updating `content-length`, `content-encoding`, `vary`, and weakening strong ETags.
#[cold]
#[inline(never)]
pub(crate) fn maybe_compress_http1_buffer(
    request_method: &[u8],
    request_headers: &[u8],
    out: &mut Vec<u8>,
) -> Option<Encoding> {
    if request_method == b"HEAD" {
        return None;
    }
    let sep = out.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = &out[..sep];
    let body = &out[sep + 4..];
    if body.len() < MIN_COMPRESS_BYTES {
        return None;
    }
    let first_crlf = head.windows(2).position(|w| w == b"\r\n")?;
    let status_line = &head[..first_crlf];
    let status = parse_status_line(status_line)?;
    if status < 200 || status == 204 || status == 206 || status == 304 {
        return None;
    }
    let raw_headers = &head[first_crlf + 2..];
    let (has_ce, has_vary_ae, compressible, has_strong_etag) =
        inspect_response_headers(raw_headers);
    if has_ce || !compressible {
        return None;
    }
    let encoding = negotiate(request_headers);
    let compressed = encoding
        .and_then(|enc| compress_bytes(body, enc).map(|buf| (enc, buf)))
        .filter(|(_, buf)| buf.len() < body.len());
    let Some((encoding, compressed)) = compressed else {
        if !has_vary_ae {
            let vary = b"\r\nvary: accept-encoding";
            out.splice(sep..sep, vary.iter().copied());
        }
        return None;
    };

    let mut rebuilt = Vec::with_capacity(first_crlf + raw_headers.len() + 96 + compressed.len());
    rebuilt.extend_from_slice(status_line);
    rebuilt.extend_from_slice(b"\r\n");
    for line in raw_headers.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        if let Some(colon) = line.iter().position(|b| *b == b':') {
            let name = &line[..colon];
            if name.eq_ignore_ascii_case(b"content-length") {
                continue;
            }
            if has_strong_etag && name.eq_ignore_ascii_case(b"etag") {
                let val = trim_ascii_start(&line[colon + 1..]);
                if val.starts_with(b"\"") {
                    rebuilt.extend_from_slice(b"etag: W/");
                    rebuilt.extend_from_slice(val);
                    rebuilt.extend_from_slice(b"\r\n");
                    continue;
                }
            }
        }
        rebuilt.extend_from_slice(line);
        rebuilt.extend_from_slice(b"\r\n");
    }
    rebuilt.extend_from_slice(b"content-encoding: ");
    rebuilt.extend_from_slice(encoding.header_value().as_bytes());
    rebuilt.extend_from_slice(b"\r\n");
    if !has_vary_ae {
        rebuilt.extend_from_slice(b"vary: accept-encoding\r\n");
    }
    let _ = write!(rebuilt, "content-length: {}\r\n\r\n", compressed.len());
    rebuilt.extend_from_slice(&compressed);
    *out = rebuilt;
    Some(encoding)
}

fn parse_status_line(line: &[u8]) -> Option<u16> {
    let mut parts = line.split(|b| *b == b' ');
    let _version = parts.next()?;
    let code = parts.next()?;
    std::str::from_utf8(code).ok()?.parse().ok()
}

fn trim_ascii_start(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| *b != b' ' && *b != b'\t')
        .unwrap_or(bytes.len());
    &bytes[start..]
}

fn inspect_response_headers(raw: &[u8]) -> (bool, bool, bool, bool) {
    let mut has_ce = false;
    let mut has_vary_ae = false;
    let mut compressible = false;
    let mut has_strong_etag = false;

    for line in raw.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|b| *b == b':') else {
            continue;
        };
        let name = &line[..colon];
        let val = trim_ascii_start(&line[colon + 1..]);
        if name.eq_ignore_ascii_case(b"content-encoding") {
            has_ce = true;
        } else if name.eq_ignore_ascii_case(b"content-type") {
            compressible = is_compressible_type(val);
        } else if name.eq_ignore_ascii_case(b"vary") {
            if let Ok(s) = std::str::from_utf8(val)
                && s.split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("accept-encoding"))
            {
                has_vary_ae = true;
            }
        } else if name.eq_ignore_ascii_case(b"etag") && val.starts_with(b"\"") {
            has_strong_etag = true;
        }
    }
    (has_ce, has_vary_ae, compressible, has_strong_etag)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn negotiates_br_gzip_and_qvalues() {
        assert_eq!(
            negotiate(b"accept-encoding: gzip, deflate, br\r\n"),
            Some(Encoding::Brotli)
        );
        assert_eq!(
            negotiate(b"accept-encoding: gzip, deflate\r\n"),
            Some(Encoding::Gzip)
        );
        assert_eq!(
            negotiate(b"accept-encoding: br;q=0.5, gzip;q=1.0\r\n"),
            Some(Encoding::Gzip)
        );
        assert_eq!(negotiate(b"accept-encoding: br;q=0, gzip;q=0\r\n"), None);
        assert_eq!(negotiate(b"host: example.com\r\n"), None);
    }

    #[test]
    fn compresses_http1_buffer_and_roundtrips() {
        let html = format!(
            "<html><body>{}</body></html>",
            "Hello from laravel-wasi! ".repeat(80)
        );
        for (ae, enc_header, is_br) in [
            (
                b"accept-encoding: br, gzip\r\n".as_slice(),
                "content-encoding: br\r\n",
                true,
            ),
            (
                b"accept-encoding: gzip\r\n".as_slice(),
                "content-encoding: gzip\r\n",
                false,
            ),
        ] {
            let mut wire = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\netag: \"v1\"\r\ncontent-length: {}\r\n\r\n{}",
                html.len(),
                html
            )
            .into_bytes();
            let chosen = maybe_compress_http1_buffer(b"GET", ae, &mut wire);
            assert!(chosen.is_some());
            let sep = wire.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let head = std::str::from_utf8(&wire[..sep + 2]).unwrap();
            let body = &wire[sep + 4..];
            assert!(head.contains(enc_header), "{head}");
            assert!(head.contains("vary: accept-encoding\r\n"), "{head}");
            assert!(head.contains("etag: W/\"v1\"\r\n"), "{head}");
            assert!(head.contains(&format!("content-length: {}\r\n", body.len())));

            let mut decoded = Vec::new();
            if is_br {
                brotli::Decompressor::new(body, 4096)
                    .read_to_end(&mut decoded)
                    .unwrap();
            } else {
                flate2::read::GzDecoder::new(body)
                    .read_to_end(&mut decoded)
                    .unwrap();
            }
            assert_eq!(decoded, html.as_bytes());
        }
    }

    #[test]
    fn skips_small_head_206_and_binary_responses_and_emits_vary_on_identity() {
        let html = "a".repeat(2048);
        let mut wire = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\n\r\n{}",
            html.len(),
            html
        )
        .into_bytes();
        // Client does not accept compression -> still emits Vary: accept-encoding.
        assert_eq!(
            maybe_compress_http1_buffer(b"GET", b"host: example.com\r\n", &mut wire),
            None
        );
        let head =
            std::str::from_utf8(&wire[..wire.windows(4).position(|w| w == b"\r\n\r\n").unwrap()])
                .unwrap();
        assert!(head.contains("vary: accept-encoding"), "{head}");

        // 206 Partial Content is never dynamically compressed.
        let mut partial = format!(
            "HTTP/1.1 206 Partial Content\r\ncontent-type: text/html\r\ncontent-length: {}\r\n\r\n{}",
            html.len(),
            html
        )
        .into_bytes();
        assert_eq!(
            maybe_compress_http1_buffer(b"GET", b"accept-encoding: br\r\n", &mut partial),
            None
        );

        // Raw-header path (H2/H3) weakens strong ETag and drops stale content-length.
        let mut raw_headers = format!(
            "content-type: application/json\r\netag: \"abc\"\r\ncontent-length: {}\r\n",
            html.len()
        )
        .into_bytes();
        let mut body = bytes::Bytes::from(html.into_bytes());
        assert_eq!(
            maybe_compress_raw_headers(
                b"GET",
                Some(Encoding::Brotli),
                200,
                &mut raw_headers,
                &mut body
            ),
            Some(Encoding::Brotli)
        );
        let hdr_str = std::str::from_utf8(&raw_headers).unwrap();
        assert!(hdr_str.contains("content-encoding: br\r\n"), "{hdr_str}");
        assert!(hdr_str.contains("vary: accept-encoding\r\n"), "{hdr_str}");
        assert!(hdr_str.contains("etag: W/\"abc\"\r\n"), "{hdr_str}");
        assert!(!hdr_str.contains("content-length:"), "{hdr_str}");
    }
}
