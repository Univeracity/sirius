use crate::test_runner::{load_workspace_crate_graph, match_path_to_crates};
use serde::Deserialize;
use sirius_core::adapter::{CheckOptions, RawCheckOutput};
use sirius_core::artifacts::diagnostic_fingerprint;
use sirius_core::protocol::{
    DiagnosticEntry, DiagnosticSeverity, Language, Provenance, SuggestedPatch,
};
use sirius_core::root::WorkspaceRoot;
use std::collections::BTreeSet;
use std::process::Command;

#[derive(Debug, Deserialize)]
struct CargoMessage {
    reason: String,
    #[serde(default)]
    message: Option<RustcDiagnostic>,
}

#[derive(Debug, Deserialize)]
struct RustcDiagnostic {
    message: String,
    level: String,
    #[serde(default)]
    code: Option<RustcCode>,
    #[serde(default)]
    spans: Vec<RustcSpan>,
    #[serde(default)]
    children: Vec<RustcDiagnostic>,
}

#[derive(Debug, Deserialize)]
struct RustcCode {
    code: String,
}

#[derive(Debug, Deserialize)]
struct RustcSpan {
    file_name: String,
    line_start: usize,
    line_end: usize,
    column_start: usize,
    column_end: usize,
    #[serde(default)]
    is_primary: bool,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    suggested_replacement: Option<String>,
    #[serde(default)]
    suggestion_applicability: Option<String>,
}

fn resolve_rust_check_packages(
    workspace: &WorkspaceRoot,
    opts: &CheckOptions,
) -> Result<(Option<Vec<String>>, Vec<String>), String> {
    if !opts.package_only && opts.packages.is_empty() {
        return Ok((None, Vec::new()));
    }
    workspace.verify_unchanged()?;

    let explicit_pkgs: Vec<String> = opts
        .packages
        .iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let mut selected = BTreeSet::new();
    let mut warnings = Vec::new();

    match load_workspace_crate_graph(workspace) {
        Ok(graph) => {
            let member_names: BTreeSet<&str> =
                graph.crates.iter().map(|(n, _)| n.as_str()).collect();
            for pkg in &explicit_pkgs {
                if member_names.contains(pkg.as_str()) {
                    selected.insert(pkg.clone());
                }
            }
            if opts.package_only && !opts.scopes.is_empty() {
                for scope in &opts.scopes {
                    for crate_name in match_path_to_crates(scope, &graph) {
                        selected.insert(crate_name);
                    }
                }
            }
        }
        Err(err) => {
            workspace.verify_unchanged()?;
            for pkg in explicit_pkgs {
                selected.insert(pkg);
            }
            if selected.is_empty() {
                warnings.push(format!(
                    "Rust workspace metadata unavailable ({err}); falling back to `cargo check --workspace`"
                ));
                return Ok((None, warnings));
            }
            warnings.push(format!(
                "Rust workspace metadata unavailable ({err}); checking explicit --package targets only"
            ));
        }
    }

    Ok((Some(selected.into_iter().collect()), warnings))
}

pub fn run_rust_check(
    workspace: &WorkspaceRoot,
    opts: &CheckOptions,
) -> Result<RawCheckOutput, String> {
    if workspace.rust_manifest.is_none() {
        return Ok(RawCheckOutput::default());
    }

    let (selected_packages, warnings) = resolve_rust_check_packages(workspace, opts)?;
    if matches!(&selected_packages, Some(pkgs) if pkgs.is_empty()) {
        return Ok(RawCheckOutput {
            diagnostics: Vec::new(),
            raw_log: "no Rust crates matched selection\n".to_string(),
            exit_code: Some(0),
            invocation_errors: Vec::new(),
            selected_targets: Vec::new(),
            warnings,
        });
    }

    let mut cmd = Command::new("cargo");
    workspace.prepare_command(&mut cmd)?;
    cmd.arg("check");

    let mut selected_targets = Vec::new();
    match selected_packages {
        Some(pkgs) => {
            for pkg in pkgs {
                cmd.args(["-p", &pkg]);
                selected_targets.push(format!("rust:{pkg}"));
            }
        }
        None => {
            cmd.arg("--workspace");
            selected_targets.push("rust:--workspace".to_string());
        }
    }

    cmd.args(["--all-targets", "--message-format=json"]);
    if opts.offline {
        cmd.arg("--offline");
    }

    let output = sirius_core::policy::capture_command_output(&mut cmd)
        .map_err(|e| format!("failed to run cargo check: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let raw_log = format!("=== cargo stdout ===\n{stdout}\n=== cargo stderr ===\n{stderr}\n");

    let (mut diagnostics, parse_errors) = parse_cargo_json_lines_with_warnings(&stdout);
    let mut invocation_errors = parse_errors;
    let has_error_diag = diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error);

    if !output.status.success() && !has_error_diag {
        let stderr_summary: String = stderr
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(4)
            .collect::<Vec<_>>()
            .join(" | ");
        let msg = if stderr_summary.is_empty() {
            format!("cargo check exited with status {}", output.status)
        } else {
            format!("cargo check failed ({}): {stderr_summary}", output.status)
        };
        invocation_errors.push(msg.clone());
        let fp = diagnostic_fingerprint(
            "rust",
            "error",
            Some("cargo_invocation_error"),
            None,
            None,
            &msg,
        );
        diagnostics.push(DiagnosticEntry {
            fingerprint: fp,
            language: Language::Rust,
            severity: DiagnosticSeverity::Error,
            code: Some("cargo_invocation_error".to_string()),
            file: None,
            line: None,
            column: None,
            message: msg,
            patches: Vec::new(),
            provenance: Provenance::CompilerVerified,
        });
    }

    Ok(RawCheckOutput {
        diagnostics,
        raw_log,
        exit_code: output.status.code(),
        invocation_errors,
        selected_targets,
        warnings,
    })
}

pub fn parse_cargo_json_lines(stdout: &str) -> Vec<DiagnosticEntry> {
    parse_cargo_json_lines_with_warnings(stdout).0
}

pub fn parse_cargo_json_lines_with_warnings(stdout: &str) -> (Vec<DiagnosticEntry>, Vec<String>) {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut dropped_json_lines = 0usize;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<CargoMessage>(trimmed) else {
            dropped_json_lines += 1;
            continue;
        };
        if msg.reason != "compiler-message" {
            continue;
        }
        let Some(diag) = msg.message else {
            continue;
        };
        let severity = match diag.level.as_str() {
            "error" | "error: internal compiler error" => DiagnosticSeverity::Error,
            "warning" => DiagnosticSeverity::Warning,
            _ => continue,
        };

        // Filter non-actionable compiler summary lines ("aborting due to N previous errors", etc.).
        if diag.spans.is_empty()
            && (diag.message.starts_with("aborting due to")
                || diag.message.ends_with("warning emitted")
                || diag.message.ends_with("warnings emitted"))
        {
            continue;
        }

        let primary = diag
            .spans
            .iter()
            .find(|s| s.is_primary)
            .or_else(|| diag.spans.first());

        let file = primary.map(|s| s.file_name.replace('\\', "/"));
        let line_num = primary.map(|s| s.line_start);
        let col_num = primary.map(|s| s.column_start);
        let code = diag.code.as_ref().map(|c| c.code.clone());
        let message = match primary.and_then(|s| s.label.as_deref()) {
            Some(label) if !label.trim().is_empty() && !diag.message.contains(label.trim()) => {
                format!("{}: {}", diag.message, label.trim())
            }
            _ => diag.message,
        };

        let mut patches = Vec::new();
        collect_patches(&diag.spans, &mut patches);
        for child in &diag.children {
            collect_patches(&child.spans, &mut patches);
        }

        let sev_str = match severity {
            DiagnosticSeverity::Error => "error",
            DiagnosticSeverity::Warning => "warning",
            DiagnosticSeverity::Note => "note",
        };
        let fingerprint = diagnostic_fingerprint(
            "rust",
            sev_str,
            code.as_deref(),
            file.as_deref(),
            line_num,
            &message,
        );

        if seen.insert((fingerprint.clone(), line_num)) {
            out.push(DiagnosticEntry {
                fingerprint,
                language: Language::Rust,
                severity,
                code,
                file,
                line: line_num,
                column: col_num,
                message,
                patches,
                provenance: Provenance::CompilerVerified,
            });
        }
    }

    out.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
    let mut warnings = Vec::new();
    if dropped_json_lines > 0 {
        warnings.push(format!(
            "cargo check emitted {dropped_json_lines} JSON line(s) that did not match the expected Cargo message schema; diagnostics may be incomplete"
        ));
    }
    (out, warnings)
}

fn collect_patches(spans: &[RustcSpan], out: &mut Vec<SuggestedPatch>) {
    for span in spans {
        if let Some(replacement) = &span.suggested_replacement {
            let applicability = span
                .suggestion_applicability
                .as_deref()
                .unwrap_or("unspecified")
                .to_ascii_lowercase();
            out.push(SuggestedPatch {
                file: span.file_name.replace('\\', "/"),
                line_start: span.line_start,
                line_end: span.line_end,
                col_start: span.column_start,
                col_end: span.column_end,
                replacement: replacement.clone(),
                applicability,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_diagnostic_and_machine_applicable_patch() {
        let sample = r#"{"reason":"compiler-message","message":{"message":"unused variable: `x`","code":{"code":"unused_variables"},"level":"warning","spans":[{"file_name":"src/lib.rs","line_start":12,"line_end":12,"column_start":9,"column_end":10,"is_primary":true}],"children":[{"message":"if this is intentional, prefix it with an underscore","level":"help","spans":[{"file_name":"src/lib.rs","line_start":12,"line_end":12,"column_start":9,"column_end":10,"is_primary":true,"suggested_replacement":"_x","suggestion_applicability":"MachineApplicable"}]}]}}
{"reason":"compiler-message","message":{"message":"1 warning emitted","level":"warning","spans":[],"children":[]}}"#;

        let diags = parse_cargo_json_lines(sample);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code.as_deref(), Some("unused_variables"));
        assert_eq!(diags[0].file.as_deref(), Some("src/lib.rs"));
        assert_eq!(diags[0].line, Some(12));
        assert_eq!(diags[0].patches.len(), 1);
        assert_eq!(diags[0].patches[0].replacement, "_x");
        assert_eq!(diags[0].patches[0].applicability, "machineapplicable");
    }

    #[test]
    fn parse_cargo_json_lines_reports_schema_drop_warnings() {
        let sample = "{\"unexpected_schema\":123}\n{\"reason\":42}\n";
        let (diags, warnings) = parse_cargo_json_lines_with_warnings(sample);
        assert!(diags.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("2 JSON line(s)"));
    }
}
