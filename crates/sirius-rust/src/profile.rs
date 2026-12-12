use crate::check::parse_cargo_json_lines;
use crate::test_runner::{load_workspace_crate_graph, match_path_to_crates};
use sirius_core::adapter::{ProfileOptions, RawProfileOutput};
use sirius_core::protocol::{Language, ProfileFinding, Provenance};
use sirius_core::root::WorkspaceRoot;
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

/// Resolves `--package` and `--package-only` to workspace members (name to package ID), or `None` for the whole
/// workspace. Unlike a workspace run, a selection that cannot be resolved is an error: falling
/// back would compile what the caller asked to leave out.
fn resolve_profile_packages(
    workspace: &WorkspaceRoot,
    opts: &ProfileOptions,
) -> Result<Option<BTreeMap<String, String>>, String> {
    if !opts.package_only && opts.packages.is_empty() {
        return Ok(None);
    }
    let graph = load_workspace_crate_graph(workspace)
        .map_err(|err| format!("cannot resolve the package selection: {err}"))?;
    let mut selected = BTreeSet::new();
    for package in opts.packages.iter().map(|p| p.trim()) {
        if !graph.crates.iter().any(|(name, _)| name == package) {
            return Err(format!(
                "package `{package}` is not a member of this Cargo workspace"
            ));
        }
        selected.insert(package.to_string());
    }
    if opts.package_only {
        for scope in &opts.scopes {
            selected.extend(match_path_to_crates(scope, &graph));
        }
    }
    let mut ids = graph.package_ids;
    ids.retain(|name, _| selected.contains(name));
    Ok(Some(ids))
}

fn message_is_from(line: &str, package_ids: &BTreeSet<&str>) -> bool {
    #[derive(serde::Deserialize)]
    struct Origin<'a> {
        #[serde(borrow)]
        package_id: std::borrow::Cow<'a, str>,
    }
    serde_json::from_str::<Origin>(line)
        .is_ok_and(|origin| package_ids.contains(origin.package_id.as_ref()))
}

/// Checks Sirius's agent-friendly Rust dialect profile according to `.sirius.toml` (or strict defaults).
pub fn check_rust_profile(
    workspace: &WorkspaceRoot,
    opts: &ProfileOptions,
) -> Result<RawProfileOutput, String> {
    if workspace.rust_manifest.is_none() {
        return Ok(RawProfileOutput::default());
    }
    let packages = resolve_profile_packages(workspace, opts)?;
    if packages.as_ref().is_some_and(BTreeMap::is_empty) {
        return Ok(RawProfileOutput::default());
    }
    let select = |cmd: &mut Command, all: &str| match &packages {
        Some(packages) => {
            for package in packages.keys() {
                cmd.args(["-p", package]);
            }
        }
        None => {
            cmd.arg(all);
        }
    };

    let mut findings = Vec::new();
    let cfg = &opts.config;

    // 1. Canonical formatting check.
    if cfg.canonical_format {
        let mut fmt_cmd = Command::new("cargo");
        workspace.prepare_command(&mut fmt_cmd)?;
        fmt_cmd.arg("fmt");
        select(&mut fmt_cmd, "--all");
        fmt_cmd.args(["--", "--check", "-l"]);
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
        cmd.arg("clippy");
        select(&mut cmd, "--workspace");
        cmd.arg("--message-format=json");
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
        // Cargo also lints the workspace dependencies it compiles for a selection. `--no-deps` would
        // silence them, but it caches them as lint-free, so selecting one later would look clean.
        let diags = match &packages {
            Some(packages) => {
                let ids: BTreeSet<&str> = packages.values().map(String::as_str).collect();
                let selected: Vec<&str> = stdout
                    .lines()
                    .filter(|line| message_is_from(line, &ids))
                    .collect();
                parse_cargo_json_lines(&selected.join("\n"))
            }
            None => parsed_diags,
        };
        for diag in diags {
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
    let selected_targets = match packages {
        Some(packages) => packages.keys().map(|p| format!("rust:{p}")).collect(),
        None => vec!["rust:--workspace".to_string()],
    };
    Ok(RawProfileOutput {
        findings,
        selected_targets,
    })
}
