//! In-memory static asset store served straight from RAM with zero guest calls.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use wasmtime::Result;

use crate::config::AssetMount;

/// Pre-formatted HTTP/1.1 static asset entry in RAM.
#[derive(Debug, Clone)]
pub struct StaticAsset {
    /// Complete HTTP/1.1 200 response (`headers + "\r\n\r\n" + body`).
    pub response: Bytes,
    /// Byte offset where the body begins (so `HEAD` writes `&response[..head_len]`).
    pub head_len: usize,
}

/// Immutable RAM table of static assets mounted at startup.
#[derive(Debug, Default)]
pub struct AssetStore {
    files: HashMap<String, StaticAsset>,
}

const DEFAULT_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const SYMLINK_CACHE_CONTROL: &str = "public, max-age=0, must-revalidate";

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
    /// loops are safely skipped.
    pub fn load(mounts: &[AssetMount], cache_control: Option<&str>) -> Result<Self> {
        let mut files = HashMap::new();
        for mount in mounts {
            if !mount.dir.is_dir() {
                continue;
            }
            let mount_via_symlink = path_contains_symlink(&mount.dir);
            let root = std::fs::canonicalize(&mount.dir)?;
            let mut ancestors = HashSet::new();
            walk(
                &root,
                &root,
                Path::new(""),
                &mount.prefix,
                cache_control,
                mount_via_symlink,
                &mut ancestors,
                &mut files,
            )?;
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
    cache_control_override: Option<&str>,
    via_symlink: bool,
    ancestors: &mut HashSet<PathBuf>,
    out: &mut HashMap<String, StaticAsset>,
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
                cache_control_override,
                entry_via_symlink,
                ancestors,
                out,
            )?;
        } else if meta.is_file() {
            let canon_file = match std::fs::canonicalize(&path) {
                Ok(p) if p.starts_with(root) => p,
                _ => continue,
            };
            let rel_str = rel_path.to_string_lossy().replace('\\', "/");
            let url = if prefix == "/" {
                format!("/{rel_str}")
            } else {
                format!("{prefix}/{rel_str}")
            };
            let body = std::fs::read(&canon_file)?;
            let ct = content_type_for(&rel_path);
            let cache_control = match cache_control_override {
                Some(cc) => cc,
                None if entry_via_symlink => SYMLINK_CACHE_CONTROL,
                None => DEFAULT_CACHE_CONTROL,
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {ct}\r\nx-content-type-options: nosniff\r\ncache-control: {cache_control}\r\ncontent-length: {}\r\n\r\n",
                body.len()
            );
            let head_len = head.len();
            let mut raw = Vec::with_capacity(head_len + body.len());
            raw.extend_from_slice(head.as_bytes());
            raw.extend_from_slice(&body);
            out.insert(
                url,
                StaticAsset {
                    response: Bytes::from(raw),
                    head_len,
                },
            );
        }
    }
    ancestors.remove(&canon_dir);
    Ok(())
}

fn content_type_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("wasm") => "application/wasm",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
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

    #[cfg(unix)]
    #[test]
    fn preserves_in_mount_symlink_aliases_and_skips_loops_and_escapes() {
        use std::os::unix::fs::symlink;

        let base =
            std::env::temp_dir().join(format!("laravel-ultra-assets-test-{}", std::process::id()));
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

        let canonical_hdr = std::str::from_utf8(&canonical.response[..canonical.head_len]).unwrap();
        let file_alias_hdr =
            std::str::from_utf8(&file_alias.response[..file_alias.head_len]).unwrap();
        let dir_alias_hdr = std::str::from_utf8(&dir_alias.response[..dir_alias.head_len]).unwrap();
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
        let override_hdr =
            std::str::from_utf8(&override_alias.response[..override_alias.head_len]).unwrap();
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
        let mounted_hdr =
            std::str::from_utf8(&mounted_file.response[..mounted_file.head_len]).unwrap();
        assert!(mounted_hdr.contains(SYMLINK_CACHE_CONTROL));

        let _ = std::fs::remove_dir_all(&base);
    }
}
