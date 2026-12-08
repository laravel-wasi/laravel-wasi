//! In-memory static asset store served straight from RAM with zero guest calls.
//!
//! Precompressed `.br` and `.gz` siblings are paired with their uncompressed base file at
//! startup and pre-formatted into complete HTTP/1.1 `200 OK` and `304 Not Modified` wire
//! buffers so every static-asset request (identity, Brotli, Gzip, `HEAD`, or `304`) is served
//! with zero per-request allocations.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use wasmtime::Result;

use crate::config::AssetMount;

/// Pre-formatted HTTP/1.1 static asset variant (identity, Brotli, or Gzip) in RAM.
#[derive(Debug, Clone)]
pub struct AssetVariant {
    /// Complete HTTP/1.1 200 response (`headers + "\r\n\r\n" + body`).
    pub ok_response: Bytes,
    /// Byte offset where the 200 body begins (so `HEAD` writes `&ok_response[..ok_head_len]`).
    pub ok_head_len: usize,
    /// Complete HTTP/1.1 304 Not Modified response (`headers + "\r\n\r\n"`).
    pub not_modified_response: Bytes,
    /// Strong quoted ETag distinct per encoding (e.g. `"0123456789abcdef-1a4-br"`).
    pub etag: String,
}

/// Static asset entry holding the uncompressed representation and optional `.br`/`.gz` siblings.
#[derive(Debug, Clone)]
pub struct StaticAsset {
    pub identity: AssetVariant,
    pub br: Option<AssetVariant>,
    pub gz: Option<AssetVariant>,
}

impl StaticAsset {
    #[cfg(test)]
    #[inline]
    pub fn has_compressed(&self) -> bool {
        self.br.is_some() || self.gz.is_some()
    }

    /// Selects the pre-formatted HTTP/1.1 response bytes for this asset given `HEAD` vs `GET`
    /// and the raw request headers. Performs zero heap allocations.
    #[inline]
    pub fn select_response<'a, 'h, I>(&'a self, is_head: bool, headers: I) -> &'a [u8]
    where
        I: IntoIterator<Item = (&'h [u8], &'h [u8])> + Clone,
    {
        let Some(encoding) = negotiate_encoding(headers.clone(), self) else {
            return if is_head {
                NOT_ACCEPTABLE_HEAD
            } else {
                NOT_ACCEPTABLE_GET
            };
        };
        let variant = match encoding {
            Encoding::Brotli => self.br.as_ref().unwrap_or(&self.identity),
            Encoding::Gzip => self.gz.as_ref().unwrap_or(&self.identity),
            Encoding::Identity => &self.identity,
        };

        if matches_if_none_match(headers, &variant.etag) {
            return &variant.not_modified_response[..];
        }

        if is_head {
            &variant.ok_response[..variant.ok_head_len]
        } else {
            &variant.ok_response[..]
        }
    }
}

/// Immutable RAM table of static assets mounted at startup.
#[derive(Debug, Default)]
pub struct AssetStore {
    files: HashMap<String, StaticAsset>,
}

const DEFAULT_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const SYMLINK_CACHE_CONTROL: &str = "public, max-age=0, must-revalidate";
const NOT_ACCEPTABLE_GET: &[u8] = b"HTTP/1.1 406 Not Acceptable\r\ncontent-type: text/plain; charset=utf-8\r\nvary: accept-encoding\r\ncontent-length: 14\r\n\r\nNot acceptable";
const NOT_ACCEPTABLE_HEAD: &[u8] = b"HTTP/1.1 406 Not Acceptable\r\ncontent-type: text/plain; charset=utf-8\r\nvary: accept-encoding\r\ncontent-length: 14\r\n\r\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Identity,
    Gzip,
    Brotli,
}

impl Encoding {
    fn header_value(self) -> Option<&'static str> {
        match self {
            Self::Identity => None,
            Self::Gzip => Some("gzip"),
            Self::Brotli => Some("br"),
        }
    }

    fn etag_suffix(self) -> &'static str {
        match self {
            Self::Identity => "",
            Self::Gzip => "-gz",
            Self::Brotli => "-br",
        }
    }
}

struct RawFile {
    body: Vec<u8>,
    rel_path: PathBuf,
    via_symlink: bool,
}

fn path_contains_symlink(path: &Path) -> bool {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if std::fs::symlink_metadata(&cur)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

impl AssetStore {
    /// Load all configured mounts into memory. Symlinks escaping the mount root and symlink
    /// loops are safely skipped. Sibling `.br` and `.gz` files are paired with their base asset.
    pub fn load(mounts: &[AssetMount], cache_control: Option<&str>) -> Result<Self> {
        let mut files = HashMap::new();
        for mount in mounts {
            if !mount.dir.is_dir() {
                continue;
            }
            let mount_via_symlink = path_contains_symlink(&mount.dir);
            let root = std::fs::canonicalize(&mount.dir)?;
            let is_topcoat = is_topcoat_prefix(&mount.prefix);
            let manifest_types = if is_topcoat {
                load_topcoat_manifest_types(&root)
            } else {
                HashMap::new()
            };
            let mut ancestors = HashSet::new();
            let mut raw_files = HashMap::new();
            walk(
                &root,
                &root,
                Path::new(""),
                &mount.prefix,
                is_topcoat,
                mount_via_symlink,
                &mut ancestors,
                &mut raw_files,
            )?;
            pair_compressed_into(raw_files, &manifest_types, cache_control, &mut files);
        }
        Ok(Self { files })
    }

    /// Look up a validated request path (without query string).
    ///
    /// Keys in `self.files` are canonicalized, root-confined safe paths loaded at startup, so a
    /// direct lookup cannot match traversal segments, backslashes, or encoded dot segments.
    #[inline]
    pub fn get(&self, raw_target: &str) -> Option<&StaticAsset> {
        let path = match raw_target.as_bytes().iter().position(|&b| b == b'?') {
            Some(i) => &raw_target[..i],
            None => raw_target,
        };
        self.files.get(path)
    }

    /// Returns `true` if no assets are mounted.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

fn is_compressed_ext(url: &str) -> bool {
    Path::new(url)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("br") || ext.eq_ignore_ascii_case("gz"))
}

fn pair_compressed_into(
    mut raw: HashMap<String, RawFile>,
    manifest_types: &HashMap<String, String>,
    cache_control_override: Option<&str>,
    out: &mut HashMap<String, StaticAsset>,
) {
    let mut br_siblings: HashMap<String, RawFile> = HashMap::new();
    let mut gz_siblings: HashMap<String, RawFile> = HashMap::new();
    let urls: Vec<String> = raw.keys().cloned().collect();
    for url in urls {
        if let Some(base) = url.strip_suffix(".br")
            && !is_compressed_ext(base)
            && raw.contains_key(base)
            && let Some(file) = raw.remove(&url)
        {
            br_siblings.insert(base.to_owned(), file);
        } else if let Some(base) = url.strip_suffix(".gz")
            && !is_compressed_ext(base)
            && raw.contains_key(base)
            && let Some(file) = raw.remove(&url)
        {
            gz_siblings.insert(base.to_owned(), file);
        }
    }

    for (url, base) in raw {
        let rel_key = base.rel_path.to_string_lossy().replace('\\', "/");
        let ct = manifest_types
            .get(&rel_key)
            .map(String::as_str)
            .unwrap_or_else(|| content_type_for(&base.rel_path));
        let br_raw = br_siblings.remove(&url);
        let gz_raw = gz_siblings.remove(&url);

        // Always emit `vary: accept-encoding` on negotiated static assets (even without
        // compressed siblings) so shared caches never reuse a stored 200 for an
        // `accept-encoding: identity;q=0` request that the origin rejects with 406.
        let identity = build_variant(
            &base.body,
            ct,
            Encoding::Identity,
            true,
            cache_control_for(cache_control_override, base.via_symlink),
        );
        let br = br_raw.map(|f| {
            build_variant(
                &f.body,
                ct,
                Encoding::Brotli,
                true,
                cache_control_for(cache_control_override, base.via_symlink || f.via_symlink),
            )
        });
        let gz = gz_raw.map(|f| {
            build_variant(
                &f.body,
                ct,
                Encoding::Gzip,
                true,
                cache_control_for(cache_control_override, base.via_symlink || f.via_symlink),
            )
        });

        out.insert(url, StaticAsset { identity, br, gz });
    }
}

fn cache_control_for(override_val: Option<&str>, via_symlink: bool) -> &str {
    match override_val {
        Some(cc) => cc,
        None if via_symlink => SYMLINK_CACHE_CONTROL,
        None => DEFAULT_CACHE_CONTROL,
    }
}

fn build_variant(
    body: &[u8],
    content_type: &str,
    encoding: Encoding,
    vary_accept_encoding: bool,
    cache_control: &str,
) -> AssetVariant {
    use std::fmt::Write as _;

    let etag = etag_of(body, content_type, encoding.etag_suffix());

    let mut head = String::with_capacity(256);
    let _ = write!(
        head,
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\nx-content-type-options: nosniff\r\netag: {etag}\r\n"
    );
    if vary_accept_encoding {
        head.push_str("vary: accept-encoding\r\n");
    }
    if let Some(enc) = encoding.header_value() {
        let _ = write!(head, "content-encoding: {enc}\r\n");
    }
    let _ = write!(
        head,
        "cache-control: {cache_control}\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    let ok_head_len = head.len();
    let mut ok_raw = Vec::with_capacity(ok_head_len + body.len());
    ok_raw.extend_from_slice(head.as_bytes());
    ok_raw.extend_from_slice(body);

    let mut not_mod = String::with_capacity(192);
    let _ = write!(not_mod, "HTTP/1.1 304 Not Modified\r\netag: {etag}\r\n");
    if vary_accept_encoding {
        not_mod.push_str("vary: accept-encoding\r\n");
    }
    let _ = write!(not_mod, "cache-control: {cache_control}\r\n\r\n");

    AssetVariant {
        ok_response: Bytes::from(ok_raw),
        ok_head_len,
        not_modified_response: Bytes::from(not_mod.into_bytes()),
        etag,
    }
}

fn etag_of(bytes: &[u8], content_type: &str, suffix: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content_type.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("\"{hash:016x}-{:x}{suffix}\"", bytes.len())
}

#[inline]
fn matches_if_none_match<'h, I>(headers: I, etag: &str) -> bool
where
    I: IntoIterator<Item = (&'h [u8], &'h [u8])>,
{
    for (name, raw_val) in headers {
        if name.len() != 13 || !name.eq_ignore_ascii_case(b"if-none-match") {
            continue;
        }
        let Ok(value) = std::str::from_utf8(raw_val) else {
            continue;
        };
        if value
            .split(',')
            .map(str::trim)
            .any(|candidate| candidate == "*" || candidate.trim_start_matches("W/") == etag)
        {
            return true;
        }
    }
    false
}

fn negotiate_encoding<'h, I>(headers: I, asset: &StaticAsset) -> Option<Encoding>
where
    I: IntoIterator<Item = (&'h [u8], &'h [u8])>,
{
    let mut br_q: Option<u16> = None;
    let mut gz_q: Option<u16> = None;
    let mut id_q: Option<u16> = None;
    let mut star_q: Option<u16> = None;

    for (name, raw_val) in headers {
        if name.len() != 15 || !name.eq_ignore_ascii_case(b"accept-encoding") {
            continue;
        }
        let Ok(value) = std::str::from_utf8(raw_val) else {
            continue;
        };
        for item in value.split(',') {
            let mut parts = item.split(';');
            let coding = parts.next().unwrap_or_default().trim();
            if coding.is_empty() {
                continue;
            }
            let Some(q) = parse_q(parts) else {
                continue;
            };
            if coding.eq_ignore_ascii_case("br") {
                br_q = Some(q);
            } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
                gz_q = Some(q);
            } else if coding.eq_ignore_ascii_case("identity") {
                id_q = Some(q);
            } else if coding == "*" {
                star_q = Some(q);
            }
        }
    }

    let br = if asset.br.is_some() {
        br_q.or(star_q).unwrap_or(0)
    } else {
        0
    };
    let gz = if asset.gz.is_some() {
        gz_q.or(star_q).unwrap_or(0)
    } else {
        0
    };
    let id_acceptable = match (id_q, star_q) {
        (Some(q), _) => q > 0,
        (None, Some(0)) => false,
        (None, _) => true,
    };
    let id = id_q.unwrap_or(0);

    // Prefer br > gzip > identity by highest positive quality; return None when
    // no available encoding is acceptable (e.g. identity;q=0 or *;q=0).
    if br > 0 && br >= gz && br >= id {
        Some(Encoding::Brotli)
    } else if gz > 0 && gz >= id {
        Some(Encoding::Gzip)
    } else if id_acceptable {
        Some(Encoding::Identity)
    } else {
        None
    }
}

/// Parses RFC 9110 `qvalue` (`0`..=`1` with up to 3 decimals) into `0..=1000`.
fn parse_q<'a>(params: impl Iterator<Item = &'a str>) -> Option<u16> {
    let mut q = 1000u16;
    for param in params {
        let Some((k, v)) = param.split_once('=') else {
            continue;
        };
        if !k.trim().eq_ignore_ascii_case("q") {
            continue;
        }
        let v = v.trim();
        // RFC 9110 §12.4.2: qvalue = ( "0" [ "." 0*3DIGIT ] ) / ( "1" [ "." 0*3("0") ] )
        let parsed = if let Some(frac) = v.strip_prefix("1.") {
            if frac.len() > 3 || !frac.bytes().all(|b| b == b'0') {
                return None;
            }
            1000
        } else if v == "1" {
            1000
        } else if v == "0" {
            0
        } else {
            let frac = v.strip_prefix("0.")?;
            if frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            if frac.is_empty() {
                0
            } else {
                let mut val = frac.parse::<u16>().ok()?;
                for _ in frac.len()..3 {
                    val *= 10;
                }
                val
            }
        };
        q = parsed;
    }
    Some(q)
}

#[cfg(test)]
fn is_safe_asset_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    for b in path.bytes() {
        if b < 0x20 || b == 0x7f || b == b'\\' {
            return false;
        }
    }
    if path.contains("%2e")
        || path.contains("%2E")
        || path.contains("%2f")
        || path.contains("%2F")
        || path.contains("%5c")
        || path.contains("%5C")
    {
        return false;
    }
    for seg in path.split('/') {
        if seg == "." || seg == ".." {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn walk(
    root: &Path,
    dir: &Path,
    rel_dir: &Path,
    prefix: &str,
    is_topcoat: bool,
    via_symlink: bool,
    ancestors: &mut HashSet<PathBuf>,
    out: &mut HashMap<String, RawFile>,
) -> Result<()> {
    let canon_dir = match std::fs::canonicalize(dir) {
        Ok(p) if p.starts_with(root) => p,
        _ => return Ok(()),
    };
    if !ancestors.insert(canon_dir.clone()) {
        return Ok(());
    }

    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let rel_path = rel_dir.join(&name);
        let is_entry_symlink = std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        let entry_via_symlink = via_symlink || is_entry_symlink;
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            walk(
                root,
                &path,
                &rel_path,
                prefix,
                is_topcoat,
                entry_via_symlink,
                ancestors,
                out,
            )?;
        } else if meta.is_file() {
            let canon_file = match std::fs::canonicalize(&path) {
                Ok(p) if p.starts_with(root) => p,
                _ => continue,
            };
            let rel_str = if is_topcoat {
                encode_topcoat_rel_path(&rel_path)
            } else {
                rel_path.to_string_lossy().replace('\\', "/")
            };
            let url = if prefix == "/" {
                format!("/{rel_str}")
            } else {
                format!("{prefix}/{rel_str}")
            };
            let body = std::fs::read(&canon_file)?;
            out.insert(
                url,
                RawFile {
                    body,
                    rel_path,
                    via_symlink: entry_via_symlink,
                },
            );
        }
    }
    ancestors.remove(&canon_dir);
    Ok(())
}

fn is_topcoat_prefix(prefix: &str) -> bool {
    prefix == "/_topcoat/assets" || prefix.starts_with("/_topcoat/assets/")
}

/// Encodes each path segment using Topcoat's `AssetCatalog` `FILENAME` percent-encoding set
/// so filenames with spaces or non-ASCII bytes match the exact URLs emitted in rendered HTML.
fn encode_topcoat_rel_path(rel_path: &Path) -> String {
    let raw = rel_path.to_string_lossy().replace('\\', "/");
    raw.split('/')
        .map(encode_topcoat_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn encode_topcoat_segment(segment: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(segment.len());
    for &b in segment.as_bytes() {
        let needs_encode = b <= 0x1F
            || b >= 0x7F
            || matches!(
                b,
                b' ' | b'"'
                    | b'#'
                    | b'%'
                    | b'('
                    | b')'
                    | b'/'
                    | b'<'
                    | b'>'
                    | b'?'
                    | b'`'
                    | b'{'
                    | b'}'
                    | b'\\'
            );
        if needs_encode {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        } else {
            out.push(b as char);
        }
    }
    out
}

#[derive(serde::Deserialize)]
struct TopcoatAssetManifest {
    version: u32,
    #[serde(default)]
    assets: Vec<TopcoatAssetManifestEntry>,
}

#[derive(serde::Deserialize)]
struct TopcoatAssetManifestEntry {
    file: String,
    content_type: String,
}

fn load_topcoat_manifest_types(root: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(manifest_path) = std::fs::canonicalize(root.join("manifest.toml")) else {
        return map;
    };
    if !manifest_path.starts_with(root) {
        return map;
    }
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return map;
    };
    let Ok(manifest) = toml::from_str::<TopcoatAssetManifest>(&raw) else {
        return map;
    };
    if manifest.version != 1 {
        return map;
    }
    for entry in manifest.assets {
        let trimmed = entry.content_type.trim();
        if !trimmed.is_empty()
            && !trimmed.contains('\r')
            && !trimmed.contains('\n')
            && http::HeaderValue::from_str(trimmed).is_ok()
        {
            map.insert(entry.file, trimmed.to_owned());
        }
    }
    map
}

fn content_type_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("wasm") => "application/wasm",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_traversal_and_encoded_dot_segments() {
        assert!(is_safe_asset_path("/pkg/counter.js"));
        assert!(!is_safe_asset_path("/pkg/../secret"));
        assert!(!is_safe_asset_path("/pkg/%2e%2e/secret"));
        assert!(!is_safe_asset_path("/pkg\\counter.js"));
        assert!(!is_safe_asset_path("/pkg/a\0b"));
    }

    #[test]
    fn negotiates_precompressed_br_gz_identity_etag_304_and_406() {
        let base = std::env::temp_dir().join(format!(
            "laravel-server-precompressed-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("app.js"), b"console.log('hello world');").unwrap();
        std::fs::write(base.join("app.js.br"), b"BR_BYTES").unwrap();
        std::fs::write(base.join("app.js.gz"), b"GZ_BYTES").unwrap();
        std::fs::write(base.join("plain.css"), b"body{color:red}").unwrap();

        let store = AssetStore::load(
            &[AssetMount {
                prefix: "/pkg".into(),
                dir: base.clone(),
            }],
            None,
        )
        .unwrap();

        // Sibling .br/.gz files are paired and not exposed as standalone URLs.
        assert!(store.get("/pkg/app.js.br").is_none());
        assert!(store.get("/pkg/app.js.gz").is_none());

        let app = store.get("/pkg/app.js").unwrap();
        assert!(app.has_compressed());
        assert_ne!(app.identity.etag, app.br.as_ref().unwrap().etag);
        assert_ne!(app.identity.etag, app.gz.as_ref().unwrap().etag);
        assert_ne!(app.br.as_ref().unwrap().etag, app.gz.as_ref().unwrap().etag);

        // Prefers br over gzip when both are accepted.
        let br_resp = std::str::from_utf8(app.select_response(
            false,
            [(
                b"accept-encoding".as_slice(),
                b"gzip, deflate, br".as_slice(),
            )],
        ))
        .unwrap();
        assert!(br_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(br_resp.contains("content-type: text/javascript; charset=utf-8\r\n"));
        assert!(br_resp.contains("content-encoding: br\r\n"));
        assert!(br_resp.contains("vary: accept-encoding\r\n"));
        assert!(br_resp.ends_with("\r\n\r\nBR_BYTES"));

        // Respects q-values (gzip higher than br).
        let gz_resp = std::str::from_utf8(app.select_response(
            false,
            [(
                b"accept-encoding".as_slice(),
                b"br;q=0.5, gzip;q=0.9".as_slice(),
            )],
        ))
        .unwrap();
        assert!(gz_resp.contains("content-encoding: gzip\r\n"));
        assert!(gz_resp.ends_with("\r\n\r\nGZ_BYTES"));

        // Falls back to identity with Vary: Accept-Encoding when no compressed encoding accepted.
        let id_resp = std::str::from_utf8(app.select_response(false, [])).unwrap();
        assert!(id_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(!id_resp.contains("content-encoding:"));
        assert!(id_resp.contains("vary: accept-encoding\r\n"));
        assert!(id_resp.ends_with("\r\n\r\nconsole.log('hello world');"));

        // Returns 304 Not Modified on matching ETag (and weak W/ ETag), without body.
        let br_etag = app.br.as_ref().unwrap().etag.as_str();
        let not_mod = std::str::from_utf8(app.select_response(
            false,
            [
                (b"accept-encoding".as_slice(), b"br".as_slice()),
                (b"if-none-match".as_slice(), br_etag.as_bytes()),
            ],
        ))
        .unwrap();
        assert!(not_mod.starts_with("HTTP/1.1 304 Not Modified\r\n"));
        assert!(not_mod.contains(&format!("etag: {br_etag}\r\n")));
        assert!(not_mod.contains("vary: accept-encoding\r\n"));
        assert!(not_mod.ends_with("\r\n\r\n"));

        // Identity ETag must NOT match a br-negotiated request.
        let mismatch = std::str::from_utf8(app.select_response(
            false,
            [
                (b"accept-encoding".as_slice(), b"br".as_slice()),
                (b"if-none-match".as_slice(), app.identity.etag.as_bytes()),
            ],
        ))
        .unwrap();
        assert!(mismatch.starts_with("HTTP/1.1 200 OK\r\n"));

        // HEAD returns headers without body.
        let head_br = std::str::from_utf8(
            app.select_response(true, [(b"accept-encoding".as_slice(), b"br".as_slice())]),
        )
        .unwrap();
        assert!(head_br.contains("content-encoding: br\r\n"));
        assert!(head_br.contains("content-length: 8\r\n"));
        assert!(head_br.ends_with("\r\n\r\n"));

        // 406 Not Acceptable when identity;q=0 and no compressed variant is accepted.
        let not_acc = std::str::from_utf8(app.select_response(
            false,
            [(b"accept-encoding".as_slice(), b"identity;q=0".as_slice())],
        ))
        .unwrap();
        assert!(not_acc.starts_with("HTTP/1.1 406 Not Acceptable\r\n"));
        assert!(not_acc.contains("vary: accept-encoding\r\n"));

        // Trailing decimal qvalues per RFC 9110 §12.4.2 (`q=0.`, `q=1.`).
        let trailing_zero = std::str::from_utf8(app.select_response(
            false,
            [(b"accept-encoding".as_slice(), b"identity;q=0.".as_slice())],
        ))
        .unwrap();
        assert!(trailing_zero.starts_with("HTTP/1.1 406 Not Acceptable\r\n"));
        let trailing_one = std::str::from_utf8(app.select_response(
            false,
            [(
                b"accept-encoding".as_slice(),
                b"gzip;q=1., br;q=0.5".as_slice(),
            )],
        ))
        .unwrap();
        assert!(trailing_one.contains("content-encoding: gzip\r\n"));

        // Asset without compressed siblings still emits Vary: Accept-Encoding on both 200 and 304
        // and enforces Accept-Encoding exclusions (identity;q=0 -> 406).
        let plain = store.get("/pkg/plain.css").unwrap();
        assert!(!plain.has_compressed());
        let plain_resp = std::str::from_utf8(plain.select_response(false, [])).unwrap();
        assert!(plain_resp.contains("vary: accept-encoding\r\n"));
        let plain_304 = std::str::from_utf8(plain.select_response(
            false,
            [(b"if-none-match".as_slice(), plain.identity.etag.as_bytes())],
        ))
        .unwrap();
        assert!(plain_304.starts_with("HTTP/1.1 304 Not Modified\r\n"));
        assert!(plain_304.contains("vary: accept-encoding\r\n"));
        let plain_406 = std::str::from_utf8(plain.select_response(
            false,
            [(b"accept-encoding".as_slice(), b"identity;q=0".as_slice())],
        ))
        .unwrap();
        assert!(plain_406.starts_with("HTTP/1.1 406 Not Acceptable\r\n"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn preserves_in_mount_symlink_aliases_and_skips_loops_and_escapes() {
        use std::os::unix::fs::symlink;

        let base =
            std::env::temp_dir().join(format!("laravel-wasi-assets-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("public");
        let outside = base.join("outside.txt");
        std::fs::create_dir_all(root.join("v1")).unwrap();
        std::fs::write(&outside, b"secret").unwrap();
        std::fs::write(root.join("v1/app.123.js"), b"console.log(1);").unwrap();
        // In-mount file alias
        symlink(root.join("v1/app.123.js"), root.join("current.js")).unwrap();
        // In-mount directory alias
        symlink(root.join("v1"), root.join("latest")).unwrap();
        // Symlink loop back to root
        symlink(&root, root.join("v1/loop")).unwrap();
        // Escape outside root
        symlink(&outside, root.join("escape.txt")).unwrap();

        let store = AssetStore::load(
            &[AssetMount {
                prefix: "/pkg".into(),
                dir: root.clone(),
            }],
            None,
        )
        .unwrap();

        let canonical = store.get("/pkg/v1/app.123.js").unwrap();
        let file_alias = store.get("/pkg/current.js").unwrap();
        let dir_alias = store.get("/pkg/latest/app.123.js").unwrap();
        assert!(store.get("/pkg/escape.txt").is_none());

        let canonical_hdr =
            std::str::from_utf8(&canonical.identity.ok_response[..canonical.identity.ok_head_len])
                .unwrap();
        let file_alias_hdr = std::str::from_utf8(
            &file_alias.identity.ok_response[..file_alias.identity.ok_head_len],
        )
        .unwrap();
        let dir_alias_hdr =
            std::str::from_utf8(&dir_alias.identity.ok_response[..dir_alias.identity.ok_head_len])
                .unwrap();
        assert!(canonical_hdr.contains(DEFAULT_CACHE_CONTROL));
        assert!(file_alias_hdr.contains(SYMLINK_CACHE_CONTROL));
        assert!(dir_alias_hdr.contains(SYMLINK_CACHE_CONTROL));

        let overridden = AssetStore::load(
            &[AssetMount {
                prefix: "/pkg".into(),
                dir: root.clone(),
            }],
            Some("public, max-age=60"),
        )
        .unwrap();
        let override_alias = overridden.get("/pkg/current.js").unwrap();
        let override_hdr = std::str::from_utf8(
            &override_alias.identity.ok_response[..override_alias.identity.ok_head_len],
        )
        .unwrap();
        assert!(override_hdr.contains("cache-control: public, max-age=60"));

        // Mounting a symlinked release directory directly must also default to must-revalidate.
        let release_link = base.join("current-release");
        symlink(&root, &release_link).unwrap();
        let symlink_mount = AssetStore::load(
            &[AssetMount {
                prefix: "/pkg".into(),
                dir: release_link.clone(),
            }],
            None,
        )
        .unwrap();
        let mounted_file = symlink_mount.get("/pkg/v1/app.123.js").unwrap();
        let mounted_hdr = std::str::from_utf8(
            &mounted_file.identity.ok_response[..mounted_file.identity.ok_head_len],
        )
        .unwrap();
        assert!(mounted_hdr.contains(SYMLINK_CACHE_CONTROL));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn topcoat_mount_handles_u64_ids_escaped_names_and_mime_etag_invalidation() {
        let base = std::env::temp_dir().join(format!(
            "laravel-wasi-topcoat-assets-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("brand logo-0123456789abcdef.svg"), b"<svg/>").unwrap();
        std::fs::write(
            base.join("mod-0123456789abcdef.bundle"),
            b"export const x = 1;",
        )
        .unwrap();

        // First deployment: no manifest override -> application/octet-stream
        let store_before = AssetStore::load(
            &[AssetMount {
                prefix: "/_topcoat/assets".into(),
                dir: base.clone(),
            }],
            Some("no-cache"),
        )
        .unwrap();
        assert!(
            store_before
                .get("/_topcoat/assets/brand%20logo-0123456789abcdef.svg")
                .is_some()
        );
        let old_asset = store_before
            .get("/_topcoat/assets/mod-0123456789abcdef.bundle")
            .unwrap();
        let old_etag = old_asset.identity.etag.clone();

        // Second deployment: manifest with u64 ID > i64::MAX overrides MIME type for the same bytes
        std::fs::write(
            base.join("manifest.toml"),
            r#"
version = 1

[[assets]]
id = 10432197580274207506
file = "mod-0123456789abcdef.bundle"
hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
content_type = "text/javascript; charset=utf-8"
"#,
        )
        .unwrap();
        let store_after = AssetStore::load(
            &[AssetMount {
                prefix: "/_topcoat/assets".into(),
                dir: base.clone(),
            }],
            Some("no-cache"),
        )
        .unwrap();
        let new_asset = store_after
            .get("/_topcoat/assets/mod-0123456789abcdef.bundle")
            .unwrap();
        let new_hdr =
            std::str::from_utf8(&new_asset.identity.ok_response[..new_asset.identity.ok_head_len])
                .unwrap();
        assert!(
            new_hdr.contains("content-type: text/javascript; charset=utf-8"),
            "manifest MIME override missing: {new_hdr}"
        );
        assert_ne!(
            old_etag, new_asset.identity.etag,
            "MIME-only change must produce a new ETag"
        );
        let reval =
            new_asset.select_response(false, [(b"if-none-match".as_slice(), old_etag.as_bytes())]);
        assert!(
            reval.starts_with(b"HTTP/1.1 200 OK"),
            "old ETag must not produce 304 after MIME change"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
