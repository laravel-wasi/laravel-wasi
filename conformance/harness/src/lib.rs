pub mod http_client;
pub mod report;
pub mod suite;
pub mod targets;

use std::path::PathBuf;
use std::process::ExitCode;

use report::ConformanceMatrix;
use targets::{RunOptions, TargetKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Markdown,
    Json,
}

#[derive(Debug, Clone)]
pub struct CliArgs {
    pub targets: Vec<TargetKind>,
    pub repo_root: Option<PathBuf>,
    pub no_build: bool,
    pub strict: bool,
    pub format: OutputFormat,
    pub output: Option<PathBuf>,
}

pub fn parse_args(args: &[String]) -> Result<Option<CliArgs>, String> {
    let mut targets = None;
    let mut repo_root = None;
    let mut no_build = false;
    let mut strict = false;
    let mut format = OutputFormat::Markdown;
    let mut output = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "laravel-wasi-conformance\n\n\
                     USAGE:\n\
                     \x20 laravel-wasi-conformance [OPTIONS]\n\n\
                     OPTIONS:\n\
                     \x20 --targets <list>     Comma-separated targets: native,host,spin,workerd\n\
                     \x20 --repo-root <path>   Repository root (default: auto-detected)\n\
                     \x20 --no-build           Reuse existing built binaries/components\n\
                     \x20 --strict             Fail if any target is skipped\n\
                     \x20 --format <fmt>       Output format: markdown (default) or json\n\
                     \x20 --output <path>      Also write report to file\n"
                );
                return Ok(None);
            }
            "--targets" => {
                i += 1;
                let raw = args.get(i).ok_or("--targets requires a value")?;
                let mut parsed = Vec::new();
                for item in raw.split(',').filter(|s| !s.trim().is_empty()) {
                    parsed.push(TargetKind::parse(item)?);
                }
                if parsed.is_empty() {
                    return Err("--targets requires at least one target".to_string());
                }
                targets = Some(parsed);
            }
            "--repo-root" => {
                i += 1;
                let raw = args.get(i).ok_or("--repo-root requires a value")?;
                repo_root = Some(PathBuf::from(raw));
            }
            "--no-build" => no_build = true,
            "--strict" => strict = true,
            "--format" => {
                i += 1;
                let raw = args.get(i).ok_or("--format requires a value")?;
                format = match raw.as_str() {
                    "markdown" | "md" | "table" => OutputFormat::Markdown,
                    "json" => OutputFormat::Json,
                    other => {
                        return Err(format!(
                            "unknown format '{other}' (expected markdown or json)"
                        ));
                    }
                };
            }
            "--output" => {
                i += 1;
                let raw = args.get(i).ok_or("--output requires a value")?;
                output = Some(PathBuf::from(raw));
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
        i += 1;
    }

    Ok(Some(CliArgs {
        targets: targets.unwrap_or_else(TargetKind::all),
        repo_root,
        no_build,
        strict,
        format,
        output,
    }))
}

fn detect_repo_root() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors() {
            if ancestor.join("conformance/app/Cargo.toml").exists() {
                return ancestor.to_path_buf();
            }
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub async fn run(args: Vec<String>) -> ExitCode {
    let parsed = match parse_args(&args) {
        Ok(Some(p)) => p,
        Ok(None) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };

    let opts = RunOptions {
        repo_root: parsed.repo_root.unwrap_or_else(detect_repo_root),
        no_build: parsed.no_build,
    };

    let mut target_reports = Vec::new();
    for target in parsed.targets {
        eprintln!("[conformance] running target: {}", target.name());
        let report = targets::run_target(target, &opts).await;
        if report.skipped {
            eprintln!(
                "[conformance] {} -> SKIP ({})",
                report.target,
                report.skip_reason.as_deref().unwrap_or("skipped")
            );
        } else {
            eprintln!(
                "[conformance] {} -> {}/{} PASS",
                report.target,
                report.passed(),
                report.cases.len()
            );
        }
        target_reports.push(report);
    }

    let matrix = ConformanceMatrix {
        case_ids: suite::case_ids().into_iter().map(String::from).collect(),
        targets: target_reports,
    };

    let rendered = match parsed.format {
        OutputFormat::Markdown => matrix.to_markdown(),
        OutputFormat::Json => match matrix.to_json_pretty() {
            Ok(j) => j,
            Err(err) => {
                eprintln!("error serializing matrix: {err}");
                return ExitCode::FAILURE;
            }
        },
    };

    if let Some(path) = parsed.output {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(err) = std::fs::write(&path, &rendered) {
            eprintln!("error writing {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    }

    println!("{rendered}");

    if matrix.has_failures(parsed.strict) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{CaseResult, CaseStatus, TargetReport};

    #[test]
    fn parse_args_handles_targets_and_flags() {
        let args = vec![
            "--targets".into(),
            "native,host".into(),
            "--no-build".into(),
            "--strict".into(),
            "--format".into(),
            "json".into(),
        ];
        let parsed = parse_args(&args).unwrap().unwrap();
        assert_eq!(parsed.targets, vec![TargetKind::Native, TargetKind::Host]);
        assert!(parsed.no_build);
        assert!(parsed.strict);
        assert_eq!(parsed.format, OutputFormat::Json);
    }

    #[test]
    fn matrix_renders_markdown_and_json() {
        let matrix = ConformanceMatrix {
            case_ids: vec!["root_text".into(), "health_up".into()],
            targets: vec![
                TargetReport {
                    target: "native".into(),
                    skipped: false,
                    skip_reason: None,
                    cases: vec![
                        CaseResult {
                            id: "root_text".into(),
                            status: CaseStatus::Pass,
                            duration_ms: 4,
                            message: None,
                        },
                        CaseResult {
                            id: "health_up".into(),
                            status: CaseStatus::Pass,
                            duration_ms: 2,
                            message: None,
                        },
                    ],
                },
                TargetReport::skipped(
                    "workerd",
                    "wrangler not installed",
                    &["root_text", "health_up"],
                ),
            ],
        };

        let md = matrix.to_markdown();
        assert!(md.contains("| `root_text` | PASS | SKIP |"));
        assert!(md.contains("| **Summary** | 2/2 PASS | SKIP (2) |"));
        assert!(!matrix.has_failures(false));
        assert!(matrix.has_failures(true));

        let json = matrix.to_json_pretty().unwrap();
        assert!(json.contains("\"target\": \"native\""));

        let broken = ConformanceMatrix {
            case_ids: vec!["root_text".into()],
            targets: vec![TargetReport::failed_target(
                "host",
                "WASI build failed",
                &["root_text"],
            )],
        };
        assert!(broken.has_failures(false));
        assert!(broken.has_failures(true));
    }
}
