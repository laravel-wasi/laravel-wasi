use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaseStatus {
    Pass,
    Fail,
    Skip,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaseResult {
    pub id: String,
    pub status: CaseStatus,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetReport {
    pub target: String,
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
    pub cases: Vec<CaseResult>,
}

impl TargetReport {
    pub fn skipped(
        target: impl Into<String>,
        reason: impl Into<String>,
        case_ids: &[&str],
    ) -> Self {
        let reason = reason.into();
        Self {
            target: target.into(),
            skipped: true,
            skip_reason: Some(reason.clone()),
            cases: case_ids
                .iter()
                .map(|id| CaseResult {
                    id: (*id).to_string(),
                    status: CaseStatus::Skip,
                    duration_ms: 0,
                    message: Some(reason.clone()),
                })
                .collect(),
        }
    }

    pub fn failed_target(
        target: impl Into<String>,
        reason: impl Into<String>,
        case_ids: &[&str],
    ) -> Self {
        let reason = reason.into();
        Self {
            target: target.into(),
            skipped: false,
            skip_reason: None,
            cases: case_ids
                .iter()
                .map(|id| CaseResult {
                    id: (*id).to_string(),
                    status: CaseStatus::Fail,
                    duration_ms: 0,
                    message: Some(reason.clone()),
                })
                .collect(),
        }
    }

    pub fn passed(&self) -> usize {
        self.cases
            .iter()
            .filter(|c| c.status == CaseStatus::Pass)
            .count()
    }

    pub fn failed(&self) -> usize {
        self.cases
            .iter()
            .filter(|c| c.status == CaseStatus::Fail)
            .count()
    }

    pub fn skipped_count(&self) -> usize {
        self.cases
            .iter()
            .filter(|c| c.status == CaseStatus::Skip)
            .count()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConformanceMatrix {
    pub case_ids: Vec<String>,
    pub targets: Vec<TargetReport>,
}

impl ConformanceMatrix {
    pub fn has_failures(&self, strict: bool) -> bool {
        self.targets
            .iter()
            .any(|t| t.failed() > 0 || (strict && (t.skipped || t.skipped_count() > 0)))
    }

    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("| Test Case |");
        for t in &self.targets {
            out.push_str(&format!(" {} |", t.target));
        }
        out.push('\n');

        out.push_str("|---|");
        for _ in &self.targets {
            out.push_str(":---:|");
        }
        out.push('\n');

        let lookup: Vec<BTreeMap<&str, CaseStatus>> = self
            .targets
            .iter()
            .map(|t| t.cases.iter().map(|c| (c.id.as_str(), c.status)).collect())
            .collect();

        for case_id in &self.case_ids {
            out.push_str(&format!("| `{case_id}` |"));
            for map in &lookup {
                let cell = match map.get(case_id.as_str()).copied() {
                    Some(CaseStatus::Pass) => "PASS",
                    Some(CaseStatus::Fail) => "FAIL",
                    Some(CaseStatus::Skip) | None => "SKIP",
                };
                out.push_str(&format!(" {cell} |"));
            }
            out.push('\n');
        }

        out.push_str("| **Summary** |");
        for t in &self.targets {
            if t.skipped {
                out.push_str(&format!(" SKIP ({}) |", t.skipped_count()));
            } else {
                out.push_str(&format!(" {}/{} PASS |", t.passed(), t.cases.len()));
            }
        }
        out.push('\n');

        let notes: Vec<String> = self
            .targets
            .iter()
            .filter_map(|t| {
                t.skip_reason
                    .as_ref()
                    .map(|reason| format!("- `{}` skipped: {reason}", t.target))
            })
            .collect();
        if !notes.is_empty() {
            out.push('\n');
            for note in notes {
                out.push_str(&note);
                out.push('\n');
            }
        }

        let failures: Vec<String> = self
            .targets
            .iter()
            .flat_map(|t| {
                t.cases.iter().filter_map(move |c| {
                    if c.status == CaseStatus::Fail {
                        Some(format!(
                            "- `{}` / `{}`: {}",
                            t.target,
                            c.id,
                            c.message.as_deref().unwrap_or("failed")
                        ))
                    } else {
                        None
                    }
                })
            })
            .collect();
        if !failures.is_empty() {
            out.push_str("\nFailures:\n");
            for f in failures {
                out.push_str(&f);
                out.push('\n');
            }
        }

        out
    }

    pub fn to_json_pretty(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }
}
