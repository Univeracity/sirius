use crate::test_runner::{
    list_go_packages_tolerant, normalize_rel, path_matches_go_pkg, strip_mod_prefix,
};
use sirius_core::adapter::{CheckOptions, RawCheckOutput};
use sirius_core::artifacts::diagnostic_fingerprint;
use sirius_core::protocol::{DiagnosticEntry, DiagnosticSeverity, Language, Provenance};
use sirius_core::root::WorkspaceRoot;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

fn package_selector_matches_go_pkg(
    raw_selector: &str,
    mod_rel: &str,
    import_path: &str,
    pkg_rel: &str,
) -> bool {
    let trimmed = raw_selector.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == import_path {
        return true;
    }
    if let Some(prefix) = trimmed.strip_suffix("/...") {
        if let Some(sub) = strip_mod_prefix(mod_rel, prefix) {
            return path_matches_go_pkg(&sub, pkg_rel);
        }
        let norm_prefix = normalize_rel(prefix);
        if norm_prefix == "." || norm_prefix.is_empty() {
            return mod_rel.is_empty();
        }
        return path_matches_go_pkg(&norm_prefix, pkg_rel);
    }
    if trimmed == "." || trimmed == "./" {
        return pkg_rel.is_empty() && mod_rel.is_empty();
    }
    if let Some(sub) = strip_mod_prefix(mod_rel, trimmed) {
        if sub == pkg_rel {
            return true;
        }
    }
    let norm = normalize_rel(trimmed);
    // Direct module-local relative path (e.g. `-p ./billing` or `-p billing`).
    norm == pkg_rel && !norm.is_empty()
}

fn resolve_go_vet_targets(
    workspace: &WorkspaceRoot,
    mod_dir: &Path,
    mod_rel: &str,
    opts: &CheckOptions,
) -> Result<(Vec<String>, Vec<String>), String> {
    if !opts.package_only && opts.packages.is_empty() {
        return Ok((vec!["./...".to_string()], Vec::new()));
    }
    workspace.verify_go_modules_unchanged()?;

    let listed = match list_go_packages_tolerant(workspace, mod_dir) {
        Ok(pkgs) => pkgs,
        Err(err) => {
            workspace.verify_go_modules_unchanged()?;
            if !opts.packages.is_empty() && !opts.package_only {
                // Explicit `-p` may be targeting a Rust crate in a mixed repo; do not run `./...`.
                return Ok((Vec::new(), Vec::new()));
            }
            return Ok((
                vec!["./...".to_string()],
                vec![format!(
                    "Go package listing unavailable ({err}); falling back to `go vet ./...`"
                )],
            ));
        }
    };

    let canonical_mod = std::fs::canonicalize(mod_dir).unwrap_or_else(|_| mod_dir.to_path_buf());
    let mut pkg_entries: Vec<(String, String)> = Vec::new();
    for pkg in listed {
        let dir_path = Path::new(&pkg.dir);
        let canonical_dir =
            std::fs::canonicalize(dir_path).unwrap_or_else(|_| dir_path.to_path_buf());
        let rel = canonical_dir
            .strip_prefix(&canonical_mod)
            .or_else(|_| dir_path.strip_prefix(mod_dir))
            .map(|p| normalize_rel(&p.to_string_lossy()))
            .unwrap_or_default();
        pkg_entries.push((pkg.import_path, rel));
    }

    let mut matched_rels = BTreeSet::new();

    for raw_pkg in &opts.packages {
        for (import_path, pkg_rel) in &pkg_entries {
            if package_selector_matches_go_pkg(raw_pkg, mod_rel, import_path, pkg_rel) {
                matched_rels.insert(pkg_rel.clone());
            }
        }
    }

    if opts.package_only {
        let mod_norm = normalize_rel(mod_rel);
        for raw_scope in &opts.scopes {
            if let Some(sub) = strip_mod_prefix(mod_rel, raw_scope) {
                for (_, pkg_rel) in &pkg_entries {
                    if path_matches_go_pkg(&sub, pkg_rel) {
                        matched_rels.insert(pkg_rel.clone());
                    }
                }
            } else {
                let scope_norm = normalize_rel(raw_scope);
                if !mod_norm.is_empty()
                    && !scope_norm.is_empty()
                    && mod_norm.starts_with(&format!("{scope_norm}/"))
                {
                    for (_, pkg_rel) in &pkg_entries {
                        matched_rels.insert(pkg_rel.clone());
                    }
                }
            }
        }
    }

    let targets: Vec<String> = matched_rels
        .into_iter()
        .map(|rel| {
            if rel.is_empty() {
                ".".to_string()
            } else {
                format!("./{rel}")
            }
        })
        .collect();
    Ok((targets, Vec::new()))
}

pub fn run_go_check(
    workspace: &WorkspaceRoot,
    opts: &CheckOptions,
) -> Result<RawCheckOutput, String> {
    if workspace.go_modules.is_empty() {
        return Ok(RawCheckOutput::default());
    }

    let mut all_diags = Vec::new();
    let mut raw_log = String::new();
    let mut exit_code: Option<i32> = Some(0);
    let mut invocation_errors = Vec::new();
    let mut selected_targets = Vec::new();
    let mut warnings = Vec::new();

    let gowork_uses: Option<BTreeSet<String>> = if std::env::var("GOWORK")
        .map(|v| v.eq_ignore_ascii_case("off"))
        .unwrap_or(false)
    {
        None
    } else if let Ok(Some(raw)) = workspace.read_rel_file_to_string(Path::new("go.work")) {
        let mut set = BTreeSet::new();
        for dir in sirius_core::root::parse_go_work_use_dirs(&raw) {
            let norm = normalize_rel(&dir);
            set.insert(if norm == "." { String::new() } else { norm });
        }
        Some(set)
    } else {
        None
    };

    for go_mod in &workspace.go_modules {
        let Some(mod_dir) = go_mod.parent() else {
            continue;
        };
        let mod_rel = mod_dir
            .strip_prefix(&workspace.root)
            .map(|p| normalize_rel(&p.to_string_lossy()))
            .unwrap_or_default();
        let mod_rel_key = if mod_rel == "." {
            String::new()
        } else {
            mod_rel.clone()
        };

        let (vet_targets, mod_warnings) =
            resolve_go_vet_targets(workspace, mod_dir, &mod_rel, opts)?;
        warnings.extend(mod_warnings);
        if vet_targets.is_empty() {
            continue;
        }
        for t in &vet_targets {
            if mod_rel.is_empty() {
                selected_targets.push(format!("go:{t}"));
            } else {
                selected_targets.push(format!("go:{mod_rel}/{t}"));
            }
        }
        let mut cmd = Command::new("go");
        sirius_core::policy::ensure_writable_go_cache_env(&mut cmd);
        if let Some(uses) = &gowork_uses {
            if !uses.contains(&mod_rel_key) {
                cmd.env("GOWORK", "off");
            }
        }
        workspace.prepare_go_module_command(&mut cmd, mod_dir)?;
        cmd.args(["vet", "-json"]);
        for t in &vet_targets {
            cmd.arg(t);
        }
        let output = sirius_core::policy::capture_command_output(&mut cmd)
            .map_err(|e| format!("failed to run `go vet` in {}: {e}", mod_dir.display()))?;

        if !output.status.success() {
            exit_code = output.status.code().or(Some(1));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        raw_log.push_str(&format!(
            "=== go vet -json ({}) ===\n{stdout}\n{stderr}\n",
            mod_dir.display()
        ));

        let combined = format!("{stdout}\n{stderr}");
        let (mut parsed, vet_parse_errors) =
            parse_go_vet_output(&combined, &workspace.root, mod_dir);
        if !vet_parse_errors.is_empty() {
            // Unparseable/drifted `go vet -json` output or analyzer errors must fail closed
            // rather than reporting a clean `passed` result on exit 0.
            invocation_errors.extend(vet_parse_errors);
            if exit_code == Some(0) {
                exit_code = Some(1);
            }
        }
        if !parsed.is_empty() && exit_code == Some(0) {
            // `go vet -json` exits 0 when reporting analyzer findings; normalize to exit 1.
            exit_code = Some(1);
        }
        if !output.status.success() && parsed.is_empty() {
            let fallback_msg = combined
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .unwrap_or("go vet failed")
                .to_string();
            invocation_errors.push(fallback_msg.clone());
            let fp = diagnostic_fingerprint(
                "go",
                "error",
                Some("go_invocation_error"),
                None,
                None,
                &fallback_msg,
            );
            parsed.push(DiagnosticEntry {
                fingerprint: fp,
                language: Language::Go,
                severity: DiagnosticSeverity::Error,
                code: Some("go_invocation_error".to_string()),
                file: None,
                line: None,
                column: None,
                message: fallback_msg,
                patches: Vec::new(),
                provenance: Provenance::CompilerVerified,
            });
        }
        all_diags.extend(parsed);
    }

    all_diags.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });

    Ok(RawCheckOutput {
        diagnostics: all_diags,
        raw_log,
        exit_code,
        invocation_errors,
        selected_targets,
        warnings,
    })
}

fn relativize_go_path(file_part: &str, workspace_root: &Path, mod_dir: &Path) -> String {
    let raw = Path::new(file_part);
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        mod_dir.join(file_part.trim_start_matches("./"))
    };
    if let Ok(rel) = abs.strip_prefix(workspace_root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    if let (Ok(canon_root), Ok(canon_abs)) = (
        std::fs::canonicalize(workspace_root),
        std::fs::canonicalize(&abs),
    ) {
        if let Ok(rel) = canon_abs.strip_prefix(&canon_root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    abs.to_string_lossy().replace('\\', "/")
}

fn parse_go_vet_posn(posn: &str) -> Option<(&str, usize, Option<usize>)> {
    let go_idx = posn.find(".go:")?;
    let file_end = go_idx + 3;
    let file = &posn[..file_end];
    let rest = &posn[file_end + 1..];
    let mut parts = rest.split(':');
    let line_num = parts.next()?.trim().parse::<usize>().ok()?;
    let col_num = parts.next().and_then(|s| s.trim().parse::<usize>().ok());
    Some((file, line_num, col_num))
}

pub fn parse_go_vet_output(
    output: &str,
    workspace_root: &Path,
    mod_dir: &Path,
) -> (Vec<DiagnosticEntry>, Vec<String>) {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut warnings = Vec::new();
    let mut json_buf = String::new();
    let mut plain_buf = String::new();
    let mut brace_depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut collecting_json = false;

    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if !collecting_json && trimmed.starts_with('{') {
            collecting_json = true;
            brace_depth = 0;
            in_string = false;
            escaped = false;
            json_buf.clear();
        }
        if collecting_json {
            json_buf.push_str(raw_line);
            json_buf.push('\n');
            for ch in raw_line.chars() {
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        in_string = false;
                    }
                } else {
                    match ch {
                        '"' => in_string = true,
                        '{' => brace_depth += 1,
                        '}' => brace_depth = brace_depth.saturating_sub(1),
                        _ => {}
                    }
                }
            }
            if brace_depth == 0 {
                collecting_json = false;
                parse_go_vet_json_block(
                    &json_buf,
                    workspace_root,
                    mod_dir,
                    &mut out,
                    &mut seen,
                    &mut warnings,
                );
                json_buf.clear();
            }
        } else {
            plain_buf.push_str(raw_line);
            plain_buf.push('\n');
        }
    }
    if collecting_json && !json_buf.trim().is_empty() {
        warnings.push(
            "go vet -json emitted an incomplete JSON object; diagnostics may be incomplete"
                .to_string(),
        );
    }

    for diag in parse_go_diagnostics(&plain_buf, workspace_root, mod_dir) {
        if seen.insert((diag.fingerprint.clone(), diag.line.unwrap_or(0))) {
            out.push(diag);
        }
    }

    (out, warnings)
}

fn parse_go_vet_json_block(
    block: &str,
    workspace_root: &Path,
    mod_dir: &Path,
    out: &mut Vec<DiagnosticEntry>,
    seen: &mut BTreeSet<(String, usize)>,
    warnings: &mut Vec<String>,
) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(block) else {
        warnings.push(
            "go vet -json emitted malformed JSON that did not match expected schema; diagnostics may be incomplete"
                .to_string(),
        );
        return;
    };
    let Some(pkg_map) = val.as_object() else {
        warnings.push(
            "go vet -json emitted non-object JSON payload; diagnostics may be incomplete"
                .to_string(),
        );
        return;
    };
    let mut dropped_entries = 0usize;
    for (_pkg, analyzers_val) in pkg_map {
        let Some(analyzers) = analyzers_val.as_object() else {
            dropped_entries += 1;
            continue;
        };
        for (analyzer, items_val) in analyzers {
            if let Some(err) = items_val.get("error").and_then(serde_json::Value::as_str) {
                warnings.push(format!(
                    "go vet analyzer `{analyzer}` failed: {err}; diagnostics may be incomplete"
                ));
                continue;
            }
            let Some(items) = items_val.as_array() else {
                dropped_entries += 1;
                continue;
            };
            for item in items {
                let (Some(posn), Some(message)) = (
                    item.get("posn").and_then(serde_json::Value::as_str),
                    item.get("message").and_then(serde_json::Value::as_str),
                ) else {
                    dropped_entries += 1;
                    continue;
                };
                let (file, line_num, col_num) = match parse_go_vet_posn(posn) {
                    Some((f, l, c)) => (
                        Some(relativize_go_path(f, workspace_root, mod_dir)),
                        Some(l),
                        c,
                    ),
                    None => (None, None, None),
                };
                let code = Some(format!("vet:{analyzer}"));
                let fp = diagnostic_fingerprint(
                    "go",
                    "error",
                    code.as_deref(),
                    file.as_deref(),
                    line_num,
                    message,
                );
                if seen.insert((fp.clone(), line_num.unwrap_or(0))) {
                    out.push(DiagnosticEntry {
                        fingerprint: fp,
                        language: Language::Go,
                        severity: DiagnosticSeverity::Error,
                        code,
                        file,
                        line: line_num,
                        column: col_num,
                        message: message.to_string(),
                        patches: Vec::new(),
                        provenance: Provenance::CompilerVerified,
                    });
                }
            }
        }
    }
    if dropped_entries > 0 {
        warnings.push(format!(
            "go vet -json emitted {dropped_entries} entry(ies) that did not match expected schema; diagnostics may be incomplete"
        ));
    }
}

pub fn parse_go_diagnostics(
    output: &str,
    workspace_root: &Path,
    mod_dir: &Path,
) -> Vec<DiagnosticEntry> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let line = trimmed
            .strip_prefix("vet:")
            .map(str::trim)
            .unwrap_or(trimmed);
        let Some((file_part, line_num, col_num, msg)) = split_go_diagnostic_line(line) else {
            continue;
        };
        let abs = mod_dir.join(file_part.trim_start_matches("./"));
        let rel = abs
            .strip_prefix(workspace_root)
            .unwrap_or(&abs)
            .to_string_lossy()
            .replace('\\', "/");

        let fp = diagnostic_fingerprint("go", "error", None, Some(&rel), Some(line_num), msg);
        if seen.insert((fp.clone(), line_num)) {
            out.push(DiagnosticEntry {
                fingerprint: fp,
                language: Language::Go,
                severity: DiagnosticSeverity::Error,
                code: None,
                file: Some(rel),
                line: Some(line_num),
                column: col_num,
                message: msg.to_string(),
                patches: Vec::new(),
                provenance: Provenance::CompilerVerified,
            });
        }
    }

    out
}

fn split_go_diagnostic_line(line: &str) -> Option<(&str, usize, Option<usize>, &str)> {
    let go_idx = line.find(".go:")?;
    let file_end = go_idx + 3;
    let file = &line[..file_end];
    let rest = &line[file_end + 1..];

    let mut parts = rest.splitn(3, ':');
    let line_str = parts.next()?.trim();
    let line_num = line_str.parse::<usize>().ok()?;
    let second = parts.next()?;

    if let Ok(col_num) = second.trim().parse::<usize>() {
        let msg = parts.next()?.trim();
        Some((file, line_num, Some(col_num), msg))
    } else {
        let msg = match parts.next() {
            Some(tail) => {
                // Reconstruct `second:tail` inside `rest`
                let offset = line_str.len() + 1;
                let _ = tail;
                rest[offset..].trim()
            }
            None => second.trim(),
        };
        Some((file, line_num, None, msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parses_go_vet_and_compiler_lines() {
        let raw = "# github.com/example/app\n./main.go:42:13: undefined: missingVar\nvet: pkg/api/api.go:12:23: cannot use id as string\nsigs.go:19: Printf format %d has arg s of wrong type string\n";
        let root = PathBuf::from("/repo");
        let mod_dir = PathBuf::from("/repo/go-helper");
        let diags = parse_go_diagnostics(raw, &root, &mod_dir);

        assert_eq!(diags.len(), 3);
        assert_eq!(diags[0].file.as_deref(), Some("go-helper/main.go"));
        assert_eq!(diags[0].line, Some(42));
        assert_eq!(diags[0].column, Some(13));
        assert_eq!(diags[0].message, "undefined: missingVar");

        assert_eq!(diags[1].file.as_deref(), Some("go-helper/pkg/api/api.go"));
        assert_eq!(diags[1].line, Some(12));
        assert_eq!(diags[1].column, Some(23));

        assert_eq!(diags[2].file.as_deref(), Some("go-helper/sigs.go"));
        assert_eq!(diags[2].line, Some(19));
        assert_eq!(diags[2].column, None);
    }

    #[test]
    fn parses_go_vet_json_and_reports_schema_drop_warnings() {
        let raw = "# example.com/app\n{\n\t\"example.com/app\": {\n\t\t\"printf\": [\n\t\t\t{\n\t\t\t\t\"posn\": \"/repo/go-helper/main.go:14:9\",\n\t\t\t\t\"message\": \"fmt.Printf format %d has arg s of wrong type string\"\n\t\t\t}\n\t\t]\n\t}\n}\n";
        let root = PathBuf::from("/repo");
        let mod_dir = PathBuf::from("/repo/go-helper");
        let (diags, warnings) = parse_go_vet_output(raw, &root, &mod_dir);
        assert!(warnings.is_empty());
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code.as_deref(), Some("vet:printf"));
        assert_eq!(diags[0].file.as_deref(), Some("go-helper/main.go"));
        assert_eq!(diags[0].line, Some(14));
        assert_eq!(diags[0].column, Some(9));

        let drifted = "{\"example.com/app\": {\"printf\": [{\"unexpected\": 1}]}}\n";
        let (diags2, warnings2) = parse_go_vet_output(drifted, &root, &mod_dir);
        assert!(diags2.is_empty());
        assert_eq!(warnings2.len(), 1);
        assert!(warnings2[0].contains("expected schema"));
    }

    #[test]
    fn go_vet_json_analyzer_error_is_reported_as_failure_not_schema_drift() {
        let raw = "{\"example.com/app\": {\"printf\": {\"error\": \"analysis skipped\"}}}\n";
        let root = PathBuf::from("/repo");
        let (diags, warnings) = parse_go_vet_output(raw, &root, &root);
        assert!(diags.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("analyzer `printf` failed: analysis skipped"));
    }
}
