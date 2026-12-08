use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let key = rel.to_string_lossy().replace('\\', "/");
                out.push((key, path));
            }
        }
    }
}

fn content_type(rel: &str) -> &'static str {
    if rel.ends_with(".js") || rel.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if rel.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if rel.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if rel.ends_with(".svg") {
        "image/svg+xml"
    } else if rel.ends_with(".png") {
        "image/png"
    } else if rel.ends_with(".woff2") {
        "font/woff2"
    } else {
        "application/octet-stream"
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let build_dir = manifest_dir.join("..").join("public").join("build");
    println!("cargo::rerun-if-changed={}", build_dir.display());

    let mut files = Vec::new();
    collect_files(&build_dir, &build_dir, &mut files);
    for (_, path) in &files {
        println!("cargo::rerun-if-changed={}", path.display());
    }

    let mut generated = String::from(
        "pub fn lookup(path: &str) -> Option<(&'static str, &'static [u8])> {\n    match path {\n",
    );
    for (rel, path) in files {
        let abs = fs::canonicalize(&path).unwrap_or(path);
        let mime = content_type(&rel);
        generated.push_str(&format!(
            "        {rel:?} => Some(({mime:?}, include_bytes!({:?}))),\n",
            abs.to_string_lossy()
        ));
    }
    generated.push_str("        _ => None,\n    }\n}\n");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    fs::write(out_dir.join("embedded_build_assets.rs"), generated).unwrap();
}
