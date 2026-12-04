//! `laravel-wasi doctor` — checks toolchain, wasm targets, wasi-sdk, and host runtimes.

use std::path::PathBuf;
use std::process::{Command, ExitCode};

use crate::find_wasi_sdk;

const USAGE: &str = "\
Usage: laravel-wasi doctor [options]

Checks the local toolchain required to build and run Laravel-WASI applications.

Options:
  --strict     Exit non-zero if optional tools (Spin, worker-build, Node/Wrangler) are missing
  -h, --help   Show this help";

/// Outcome of a single environment check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub required: bool,
    pub ok: bool,
    pub detail: String,
    pub hint: Option<&'static str>,
}

/// Runs all diagnostic checks and returns their structured results.
#[must_use]
pub fn diagnose() -> Vec<Check> {
    let mut checks = Vec::new();

    // 1. rustc version >= 1.99
    checks.push(check_rustc());

    // 2. rustup wasm targets
    let installed_targets = rustup_installed_targets();
    checks.push(Check {
        name: "target wasm32-wasip2",
        required: true,
        ok: installed_targets.iter().any(|t| t == "wasm32-wasip2"),
        detail: if installed_targets.iter().any(|t| t == "wasm32-wasip2") {
            "installed".into()
        } else {
            "missing".into()
        },
        hint: Some("rustup target add wasm32-wasip2"),
    });
    checks.push(Check {
        name: "target wasm32-unknown-unknown",
        required: false,
        ok: installed_targets
            .iter()
            .any(|t| t == "wasm32-unknown-unknown"),
        detail: if installed_targets
            .iter()
            .any(|t| t == "wasm32-unknown-unknown")
        {
            "installed".into()
        } else {
            "missing (needed for Cloudflare Workers)".into()
        },
        hint: Some("rustup target add wasm32-unknown-unknown"),
    });

    // 3. wasi-sdk (clang + llvm-ar for ring/C dependencies on wasm32-wasip2)
    checks.push(match find_wasi_sdk(None) {
        Some(dir) => Check {
            name: "wasi-sdk",
            required: true,
            ok: true,
            detail: dir.display().to_string(),
            hint: None,
        },
        None => Check {
            name: "wasi-sdk",
            required: true,
            ok: false,
            detail: "not found (set WASI_SDK_PATH or run `just setup`)".into(),
            hint: Some("WASI_SDK_PATH=.wasi-sdk ./scripts/install-wasi-sdk.sh"),
        },
    });

    // 4. Optional external runtimes
    checks.push(check_binary(
        "wasmtime",
        &[".wasmtime/wasmtime"],
        &["--version"],
        false,
        "./scripts/install-wasmtime.sh",
    ));
    checks.push(check_binary(
        "spin",
        &[".spin/spin"],
        &["--version"],
        false,
        "./scripts/install-spin.sh",
    ));
    checks.push(check_binary(
        "worker-build",
        &[],
        &["--version"],
        false,
        "cargo install worker-build --version 0.9.0 --locked",
    ));
    checks.push(check_js_runner());

    checks
}

pub fn run(args: &[String]) -> ExitCode {
    let mut strict = false;
    for arg in args {
        match arg.as_str() {
            "--strict" => strict = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("laravel-wasi doctor: unknown option `{other}`\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }

    let checks = diagnose();
    let mut failed = false;
    for check in &checks {
        let status = if check.ok {
            "ok  "
        } else if check.required || strict {
            failed = true;
            "FAIL"
        } else {
            "warn"
        };
        println!("[{status}] {:<30} {}", check.name, check.detail);
        if !check.ok
            && let Some(hint) = check.hint
        {
            println!("       fix: {hint}");
        }
    }

    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn check_rustc() -> Check {
    match Command::new("rustc").arg("--version").output() {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let ok = parse_rustc_minor(&line).is_some_and(|(maj, min)| maj > 1 || min >= 99);
            Check {
                name: "rustc (>= 1.99)",
                required: true,
                ok,
                detail: line,
                hint: Some("rustup toolchain install 1.100.1"),
            }
        }
        _ => Check {
            name: "rustc (>= 1.99)",
            required: true,
            ok: false,
            detail: "not found".into(),
            hint: Some("install rustup from https://rustup.rs"),
        },
    }
}

fn parse_rustc_minor(version_line: &str) -> Option<(u32, u32)> {
    let token = version_line.split_whitespace().nth(1)?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

fn rustup_installed_targets() -> Vec<String> {
    let Ok(out) = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn check_binary(
    name: &'static str,
    local_relatives: &[&str],
    version_args: &[&str],
    required: bool,
    hint: &'static str,
) -> Check {
    let candidate = find_local_binary(local_relatives).unwrap_or_else(|| PathBuf::from(name));
    match Command::new(&candidate).args(version_args).output() {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("installed")
                .trim()
                .to_owned();
            Check {
                name,
                required,
                ok: true,
                detail: line,
                hint: None,
            }
        }
        _ => Check {
            name,
            required,
            ok: false,
            detail: "not found (optional)".into(),
            hint: Some(hint),
        },
    }
}

fn find_local_binary(relatives: &[&str]) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    for ancestor in cwd.ancestors() {
        for rel in relatives {
            let path = ancestor.join(rel);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn check_js_runner() -> Check {
    for bin in ["npx", "bun"] {
        if let Ok(out) = Command::new(bin).arg("--version").output()
            && out.status.success()
        {
            let ver = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            return Check {
                name: "JS runner (npx / bun)",
                required: false,
                ok: true,
                detail: format!("{bin} {ver}"),
                hint: None,
            };
        }
    }
    Check {
        name: "JS runner (npx / bun)",
        required: false,
        ok: false,
        detail: "not found (needed for Wrangler / Vite)".into(),
        hint: Some("install Node.js (npx) or Bun"),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_rustc_minor;

    #[test]
    fn parses_rustc_version() {
        assert_eq!(
            parse_rustc_minor("rustc 1.100.1 (20ddd0171 2026-11-25)"),
            Some((1, 100))
        );
        assert_eq!(parse_rustc_minor("rustc 1.99.0-nightly"), Some((1, 99)));
        assert_eq!(parse_rustc_minor("garbage"), None);
    }
}
