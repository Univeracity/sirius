use crate::check::parse_cargo_json_lines;
use sirius_core::adapter::ProfileOptions;
use sirius_core::protocol::{Language, ProfileFinding, Provenance};
use sirius_core::root::WorkspaceRoot;
use std::process::Command;

/// Checks Sirius's agent-friendly Rust dialect profile according to `.sirius.toml` (or strict defaults).
pub fn check_rust_profile(
    workspace: &WorkspaceRoot,
    opts: &ProfileOptions,
) -> Result<Vec<ProfileFinding>, String> {
    if workspace.rust_manifest.is_none() {
        return Ok(Vec::new());
    }

    let mut findings = Vec::new();
    let cfg = &opts.config;

    // 1. Canonical formatting check.
    if cfg.canonical_format {
        let mut fmt_cmd = Command::new("cargo");
        workspace.prepare_command(&mut fmt_cmd)?;
        fmt_cmd.args(["fmt", "--all", "--", "--check", "-l"]);
        let fmt_out = sirius_core::policy::capture_command_output(&mut fmt_cmd)
            .map_err(|e| format!("failed to run `cargo fmt`: {e}"))?;
        if !fmt_out.status.success() {
            let stdout = String::from_utf8_lossy(&fmt_out.stdout);
            let mut fmt_files = 0usize;
            for line in stdout.lines() {
                let trimmed = line.trim();
                if trimmed.ends_with(".rs") {
                    fmt_files += 1;
                    let rel = std::path::Path::new(trimmed)
                        .strip_prefix(&workspace.root)
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| trimmed.replace('\\', "/"));
                    findings.push(ProfileFinding {
                        language: Language::Rust,
                        rule: "rust_canonical_format".to_string(),
                        file: rel,
                        line: None,
                        message: "file is not formatted according to canonical rustfmt".to_string(),
                        provenance: Provenance::CompilerVerified,
                    });
                }
            }
            if fmt_files == 0 {
                let stderr = String::from_utf8_lossy(&fmt_out.stderr);
                let summary: String = stderr
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .take(4)
                    .collect::<Vec<_>>()
                    .join(" | ");
                let detail = if summary.is_empty() {
                    format!("exit status {}", fmt_out.status)
                } else {
                    summary
                };
                return Err(format!("cargo fmt failed: {detail}"));
            }
        }
    }

    // 2. Agent-safe non-test clippy profile (`cargo clippy --workspace` checks libs and bins by
    // default without failing on bin-only or lib-only crates, leaving test assertions free to unwrap).
    let mut enabled_lints = Vec::new();
    if cfg.rust_forbid_unwrap_in_non_test {
        enabled_lints.push("clippy::unwrap_used");
    }
    if cfg.rust_forbid_expect_in_non_test {
        enabled_lints.push("clippy::expect_used");
    }
    if cfg.rust_forbid_wildcard_imports {
        enabled_lints.push("clippy::wildcard_imports");
    }

    if !enabled_lints.is_empty() {
        let mut cmd = Command::new("cargo");
        workspace.prepare_command(&mut cmd)?;
        cmd.args(["clippy", "--workspace", "--message-format=json"]);
        if opts.offline {
            cmd.arg("--offline");
        }
        cmd.arg("--");
        cmd.args(["-A", "clippy::all"]);
        for lint in &enabled_lints {
            cmd.args(["-W", lint]);
        }

        let clippy_out = sirius_core::policy::capture_command_output(&mut cmd)
            .map_err(|e| format!("failed to run `cargo clippy`: {e}"))?;
        let stdout = String::from_utf8_lossy(&clippy_out.stdout);
        let parsed_diags = parse_cargo_json_lines(&stdout);
        if !clippy_out.status.success() {
            let stderr = String::from_utf8_lossy(&clippy_out.stderr);
            let summary: String = stderr
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .take(4)
                .collect::<Vec<_>>()
                .join(" | ");
            let diag_err = parsed_diags
                .iter()
                .find(|d| d.severity == sirius_core::protocol::DiagnosticSeverity::Error)
                .map(|d| d.message.clone());
            let detail = match (diag_err, summary.is_empty()) {
                (Some(d), _) => d,
                (None, false) => summary,
                (None, true) => format!("exit status {}", clippy_out.status),
            };
            return Err(format!("cargo clippy failed: {detail}"));
        }
        for diag in parsed_diags {
            let code = diag.code.unwrap_or_else(|| "rust_clippy".to_string());
            if enabled_lints.contains(&code.as_str()) {
                findings.push(ProfileFinding {
                    language: Language::Rust,
                    rule: code,
                    file: diag.file.unwrap_or_else(|| "<workspace>".to_string()),
                    line: diag.line,
                    message: diag.message,
                    provenance: Provenance::CompilerVerified,
                });
            }
        }
    }

    findings.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.rule.cmp(&b.rule))
    });
    Ok(findings)
}
