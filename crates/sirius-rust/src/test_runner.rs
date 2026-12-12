use crate::cargo_metadata::read_metadata;
use sirius_core::adapter::{RawTestOutput, TestOptions};
use sirius_core::artifacts::short_sha256;
use sirius_core::protocol::{Language, TestFailure};
use sirius_core::root::WorkspaceRoot;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;
use std::process::Command;

pub(crate) struct WorkspaceCrateGraph {
    pub(crate) crates: Vec<(String, String)>, // (name, rel_dir)
    pub(crate) rev_deps: BTreeMap<String, Vec<String>>,
    /// Cargo package ID of each member, by name.
    pub(crate) package_ids: BTreeMap<String, String>,
}

pub fn run_rust_tests(
    workspace: &WorkspaceRoot,
    opts: &TestOptions,
) -> Result<RawTestOutput, String> {
    if workspace.rust_manifest.is_none() {
        return Ok(RawTestOutput::default());
    }

    let (selected_packages, incomplete_selection, warnings) =
        resolve_rust_test_packages(workspace, opts)?;

    if matches!(&selected_packages, Some(pkgs) if pkgs.is_empty()) {
        return Ok(RawTestOutput {
            selected_targets: Vec::new(),
            passed: 0,
            failed: 0,
            ignored: 0,
            failures: Vec::new(),
            raw_log: "no Rust crates matched selection\n".to_string(),
            incomplete_selection,
            warnings,
        });
    }

    let mut cmd = Command::new("cargo");
    workspace.prepare_command(&mut cmd)?;
    cmd.arg("test");
    if opts.offline {
        cmd.arg("--offline");
    }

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

    let output = sirius_core::policy::capture_command_output(&mut cmd)
        .map_err(|e| format!("failed to run cargo test: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let raw_log =
        format!("=== cargo test stdout ===\n{stdout}\n=== cargo test stderr ===\n{stderr}\n");

    let (passed, mut failed, ignored, mut failures) = parse_cargo_test_output(&stdout);
    if !output.status.success() && failed == 0 && failures.is_empty() {
        failed = 1;
        let excerpt: String = stderr
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(12)
            .collect::<Vec<_>>()
            .join("\n");
        failures.push(TestFailure {
            fingerprint: short_sha256(&["rust", "cargo_test_build_failure", &excerpt]),
            language: Language::Rust,
            name: "cargo_test_compilation".to_string(),
            file: None,
            line: None,
            excerpt,
        });
    }

    Ok(RawTestOutput {
        selected_targets,
        passed,
        failed,
        ignored,
        failures,
        raw_log,
        incomplete_selection,
        warnings,
    })
}

fn normalize_rel(raw: &str) -> String {
    raw.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

pub(crate) fn load_workspace_crate_graph(
    workspace: &WorkspaceRoot,
) -> Result<WorkspaceCrateGraph, String> {
    let root = &workspace.root;
    let meta = read_metadata(workspace, false)?;

    let member_ids: BTreeSet<&str> = meta.workspace_members.iter().map(String::as_str).collect();
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());

    let mut crates = Vec::new();
    let mut member_names = BTreeSet::new();
    let mut package_ids = BTreeMap::new();
    for pkg in &meta.packages {
        if !member_ids.is_empty() && !member_ids.contains(pkg.id.as_str()) {
            continue;
        }
        let manifest_path = Path::new(&pkg.manifest_path);
        let crate_dir = manifest_path.parent().unwrap_or(root);
        let canonical_dir = fs::canonicalize(crate_dir).unwrap_or_else(|_| crate_dir.to_path_buf());
        let rel = canonical_dir
            .strip_prefix(&canonical_root)
            .or_else(|_| crate_dir.strip_prefix(root))
            .map(|p| normalize_rel(&p.to_string_lossy()))
            .unwrap_or_default();
        member_names.insert(pkg.name.clone());
        package_ids.insert(pkg.name.clone(), pkg.id.clone());
        crates.push((pkg.name.clone(), rel));
    }

    let mut rev_deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for pkg in &meta.packages {
        if !member_names.contains(&pkg.name) {
            continue;
        }
        for dep in &pkg.dependencies {
            if member_names.contains(&dep.name) && dep.name != pkg.name {
                rev_deps
                    .entry(dep.name.clone())
                    .or_default()
                    .push(pkg.name.clone());
            }
        }
    }

    Ok(WorkspaceCrateGraph {
        crates,
        rev_deps,
        package_ids,
    })
}

pub(crate) fn match_path_to_crates(raw: &str, graph: &WorkspaceCrateGraph) -> Vec<String> {
    let norm = normalize_rel(raw);
    if norm.is_empty() || norm == "Cargo.toml" || norm == "Cargo.lock" {
        return graph.crates.iter().map(|(n, _)| n.clone()).collect();
    }

    // 1. Check deepest enclosing crate(s) first (e.g. `crates/foo/src/lib.rs` -> `foo`, NOT root).
    let mut enclosing: Vec<(usize, String)> = Vec::new();
    let mut contained: Vec<String> = Vec::new();

    for (name, rel_dir) in &graph.crates {
        if rel_dir.is_empty() {
            enclosing.push((0, name.clone()));
        } else if norm == *rel_dir || norm.starts_with(&format!("{rel_dir}/")) {
            enclosing.push((rel_dir.len(), name.clone()));
        } else if rel_dir.starts_with(&format!("{norm}/")) {
            contained.push(name.clone());
        }
    }

    if !contained.is_empty() {
        return contained;
    }
    if let Some(max_len) = enclosing.iter().map(|(l, _)| *l).max() {
        return enclosing
            .into_iter()
            .filter(|(l, _)| *l == max_len)
            .map(|(_, n)| n)
            .collect();
    }
    Vec::new()
}

type RustTestPackageSelection = (Option<Vec<String>>, bool, Vec<String>);

/// Resolves selected Rust workspace packages for `--affected` (including transitive reverse
/// dependencies) or explicit `--scope` paths. Returns `None` when `--workspace` should run.
fn resolve_rust_test_packages(
    workspace: &WorkspaceRoot,
    opts: &TestOptions,
) -> Result<RustTestPackageSelection, String> {
    if !opts.affected_only && opts.scopes.is_empty() {
        return Ok((None, false, Vec::new()));
    }
    workspace.verify_unchanged()?;

    let graph = match load_workspace_crate_graph(workspace) {
        Ok(g) => g,
        Err(err) => {
            workspace.verify_unchanged()?;
            return Ok((
                None,
                true,
                vec![format!(
                    "Rust dependency graph unavailable ({err}); running full `--workspace` suite"
                )],
            ));
        }
    };

    if opts.affected_only {
        if opts.changed_files.is_empty() {
            return Ok((Some(Vec::new()), false, Vec::new()));
        }
        let mut direct = BTreeSet::new();
        for raw in &opts.changed_files {
            let norm = normalize_rel(raw);
            if norm == "Cargo.toml" || norm == "Cargo.lock" {
                return Ok((None, false, Vec::new()));
            }
            if !norm.ends_with(".rs") && !norm.ends_with("Cargo.toml") {
                continue;
            }
            for pkg in match_path_to_crates(&norm, &graph) {
                direct.insert(pkg);
            }
        }
        if direct.is_empty() {
            return Ok((Some(Vec::new()), false, Vec::new()));
        }

        // Traverse transitive reverse dependencies across workspace crates.
        let mut closure = direct.clone();
        let mut queue: VecDeque<String> = direct.into_iter().collect();
        while let Some(cur) = queue.pop_front() {
            if let Some(deps) = graph.rev_deps.get(&cur) {
                for dep in deps {
                    if closure.insert(dep.clone()) {
                        queue.push_back(dep.clone());
                    }
                }
            }
        }
        return Ok((Some(closure.into_iter().collect()), false, Vec::new()));
    }

    // Explicit `--scope` selection without `--affected`.
    let mut matched = BTreeSet::new();
    for scope in &opts.scopes {
        let abs = workspace.root.join(scope);
        // Only match existing paths or known crate prefixes so bogus scopes yield empty targets!
        if abs.exists() {
            for pkg in match_path_to_crates(scope, &graph) {
                matched.insert(pkg);
            }
        } else {
            let norm = normalize_rel(scope);
            for (name, rel_dir) in &graph.crates {
                if !rel_dir.is_empty()
                    && (norm == *rel_dir
                        || norm.starts_with(&format!("{rel_dir}/"))
                        || rel_dir.starts_with(&format!("{norm}/")))
                {
                    matched.insert(name.clone());
                }
            }
        }
    }
    Ok((Some(matched.into_iter().collect()), false, Vec::new()))
}

pub fn parse_cargo_test_output(stdout: &str) -> (usize, usize, usize, Vec<TestFailure>) {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut failure_excerpts: Vec<(String, Vec<String>)> = Vec::new();
    let mut active_failure: Option<(String, Vec<String>)> = None;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("test ") {
            if rest.ends_with(" ... ok") {
                passed += 1;
                continue;
            }
            if rest.ends_with(" ... FAILED") {
                failed += 1;
                continue;
            }
            if rest.ends_with(" ... ignored") {
                ignored += 1;
                continue;
            }
        }

        if trimmed.starts_with("---- ") && trimmed.ends_with(" stdout ----") {
            if let Some(prev) = active_failure.take() {
                failure_excerpts.push(prev);
            }
            let name = trimmed
                .trim_start_matches("---- ")
                .trim_end_matches(" stdout ----")
                .trim()
                .to_string();
            active_failure = Some((name, Vec::new()));
            continue;
        }

        if trimmed == "failures:" {
            if let Some(prev) = active_failure.take() {
                failure_excerpts.push(prev);
            }
            continue;
        }

        if let Some((_, buf)) = &mut active_failure {
            if buf.len() < 12 && !trimmed.is_empty() {
                buf.push(trimmed.to_string());
            }
        }
    }

    if let Some(prev) = active_failure.take() {
        failure_excerpts.push(prev);
    }

    let failures = failure_excerpts
        .into_iter()
        .map(|(name, lines)| {
            let (file, line_no) = extract_panic_location(&lines);
            let excerpt = lines.join("\n");
            let fp = short_sha256(&["rust", &name, file.as_deref().unwrap_or("")]);
            TestFailure {
                fingerprint: fp,
                language: Language::Rust,
                name,
                file,
                line: line_no,
                excerpt,
            }
        })
        .collect();

    (passed, failed, ignored, failures)
}

fn extract_panic_location(lines: &[String]) -> (Option<String>, Option<usize>) {
    for l in lines {
        if let Some(idx) = l.find("panicked at ") {
            let rest = &l[idx + "panicked at ".len()..];
            let loc_token = rest.split_whitespace().next().unwrap_or("");
            let cleaned = loc_token.trim_end_matches(':');
            let parts: Vec<&str> = cleaned.split(':').collect();
            if parts.len() >= 2 {
                if let Ok(line_no) = parts[1].parse::<usize>() {
                    return (Some(parts[0].replace('\\', "/")), Some(line_no));
                }
            }
        }
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_test_pass_and_failure_excerpts() {
        let out = "\
running 2 tests
test ok_case ... ok
test bad_case ... FAILED

failures:

---- bad_case stdout ----
thread 'bad_case' panicked at crates/demo/src/lib.rs:42:9:
assertion `left == right` failed
  left: 1
 right: 2

failures:
    bad_case
";
        let (p, f, i, failures) = parse_cargo_test_output(out);
        assert_eq!((p, f, i), (1, 1, 0));
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].name, "bad_case");
        assert_eq!(failures[0].file.as_deref(), Some("crates/demo/src/lib.rs"));
        assert_eq!(failures[0].line, Some(42));
    }
}
