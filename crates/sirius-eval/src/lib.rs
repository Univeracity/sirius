#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sirius_core::protocol::Language;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskCategory {
    MultiFileRefactor,
    CompilerRepair,
    ConcurrencyBug,
    TrustConstrainedRefactor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalArm {
    RawCli,
    Sirius,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalTask {
    pub id: String,
    pub language: Language,
    pub category: TaskCategory,
    pub prompt: String,
    pub repo_fixture: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_symbol: Option<String>,
    #[serde(default = "default_true")]
    pub expected_initial_check_pass: bool,
    pub verify_command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_diff_max_added: Option<usize>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunMetrics {
    pub task_id: String,
    pub language: Language,
    pub category: TaskCategory,
    pub arm: EvalArm,
    pub runner: String,
    pub model: String,
    pub passed: bool,
    pub verify_passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_added_count: Option<usize>,
    pub input_tokens_uncached: u64,
    pub input_tokens_cached: u64,
    pub output_tokens: u64,
    pub repair_turns: u32,
    pub wall_time_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub sirius_invocations: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSuite {
    pub schema_version: String,
    pub tasks: Vec<EvalTask>,
}

impl TaskSuite {
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let raw =
            fs::read_to_string(path).map_err(|e| format!("read suite {}: {e}", path.display()))?;
        Self::from_json_str(&raw).map_err(|e| format!("parse suite {}: {e}", path.display()))
    }

    pub fn validate_schema(&self, repo_root: &Path) -> Result<(), String> {
        if self.schema_version != "sirius.eval.v1" {
            return Err(format!(
                "unsupported schema_version: {}",
                self.schema_version
            ));
        }
        let mut ids = BTreeSet::new();
        for task in &self.tasks {
            if !ids.insert(task.id.clone()) {
                return Err(format!("duplicate task id: {}", task.id));
            }
            let fixture = repo_root.join(&task.repo_fixture);
            if !fixture.is_dir() {
                return Err(format!(
                    "task {} references missing fixture directory: {}",
                    task.id,
                    fixture.display()
                ));
            }
        }
        Ok(())
    }
}

/// Recursively copies a fixture directory into a fresh destination directory.
pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    for entry in WalkDir::new(src)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !(e.file_type().is_dir()
                && (name == "target" || name == ".git" || name == ".sirius-artifacts"))
        })
        .flatten()
    {
        let rel = entry.path().strip_prefix(src).map_err(|e| e.to_string())?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("mkdir {}: {e}", target.display()))?;
        } else if entry.file_type().is_file() {
            fs::copy(entry.path(), &target).map_err(|e| {
                format!(
                    "copy {} -> {}: {e}",
                    entry.path().display(),
                    target.display()
                )
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_eval_task_suite() {
        let raw = r#"{
          "schema_version": "sirius.eval.v1",
          "tasks": [
            {
              "id": "go-vat-config-01",
              "language": "go",
              "category": "multi_file_refactor",
              "prompt": "Move the hardcoded VAT rate into Config and thread it through invoice calculation.",
              "repo_fixture": "eval/fixtures/go-invoice",
              "target_symbol": "StandardVATRate",
              "expected_initial_check_pass": true,
              "verify_command": "go test -race ./..."
            }
          ]
        }"#;
        let suite = TaskSuite::from_json_str(raw).unwrap();
        assert_eq!(suite.schema_version, "sirius.eval.v1");
        assert_eq!(suite.tasks.len(), 1);
        assert_eq!(suite.tasks[0].language, Language::Go);
    }
}
