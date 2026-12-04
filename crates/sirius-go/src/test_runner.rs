use serde::Deserialize;
use sirius_core::adapter::{RawTestOutput, TestOptions};
use sirius_core::artifacts::short_sha256;
use sirius_core::protocol::{Language, TestFailure};
use sirius_core::root::WorkspaceRoot;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Deserialize)]
pub(crate) struct GoListPkg {
    #[serde(rename = "Dir", default)]
    pub(crate) dir: String,
    #[serde(rename = "ImportPath", default)]
    pub(crate) import_path: String,
    #[serde(rename = "Imports", default)]
    imports: Vec<String>,
    #[serde(rename = "Deps", default)]
    deps: Vec<String>,
    #[serde(rename = "TestImports", default)]
    test_imports: Vec<String>,
    #[serde(rename = "XTestImports", default)]
    x_test_imports: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct GoTestEvent {
    #[serde(rename = "Action")]
    action: String,
    #[serde(rename = "Package", default)]
    package: String,
    #[serde(rename = "Test", default)]
    test: String,
    #[serde(rename = "Output", default)]
    output: String,
}

pub fn run_go_tests(
    workspace: &WorkspaceRoot,
    opts: &TestOptions,
) -> Result<RawTestOutput, String> {
    if workspace.go_modules.is_empty() {
        return Ok(RawTestOutput::default());
    }

    let mut total_passed = 0usize;
    let mut total_failed = 0usize;
    let mut total_ignored = 0usize;
    let mut all_failures = Vec::new();
    let mut selected_targets = Vec::new();
    let mut raw_log = String::new();
    let mut incomplete_selection = false;
    let mut warnings = Vec::new();

    for go_mod in &workspace.go_modules {
        let Some(mod_dir) = go_mod.parent() else {
            continue;
        };
        let mod_rel = mod_dir
            .strip_prefix(&workspace.root)
            .unwrap_or(mod_dir)
            .to_string_lossy()
            .replace('\\', "/");

        let (pkg_args, mod_incomplete, mod_warnings) =
            resolve_go_test_packages(workspace, mod_dir, &mod_rel, opts)?;
        if mod_incomplete {
            incomplete_selection = true;
        }
        warnings.extend(mod_warnings);
        if pkg_args.is_empty() {
            continue;
        }

        for arg in &pkg_args {
            if mod_rel.is_empty() {
                selected_targets.push(format!("go:{arg}"));
            } else {
                selected_targets.push(format!("go:{mod_rel}/{arg}"));
            }
        }

        let mut cmd = Command::new("go");
        sirius_core::policy::ensure_writable_go_cache_env(&mut cmd);
        workspace.prepare_go_module_command(&mut cmd, mod_dir)?;
        cmd.arg("test");
        if opts.go_race_detector {
            cmd.arg("-race");
        }
        cmd.arg("-json");
        cmd.args(&pkg_args);

        let output = sirius_core::policy::capture_command_output(&mut cmd)
            .map_err(|e| format!("failed to run go test in {}: {e}", mod_dir.display()))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        raw_log.push_str(&format!(
            "=== go test ({}) ===\n{stdout}\n{stderr}\n",
            mod_dir.display()
        ));

        let (p, mut f, i, mut fails, parse_warnings) = parse_go_test_json_with_warnings(&stdout);
        warnings.extend(parse_warnings);
        if !output.status.success() && f == 0 && fails.is_empty() {
            f = 1;
            let excerpt: String = stderr
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(12)
                .collect::<Vec<_>>()
                .join("\n");
            fails.push(TestFailure {
                fingerprint: short_sha256(&["go", "go_test_build_failure", &excerpt]),
                language: Language::Go,
                name: "go_test_compilation".to_string(),
                file: None,
                line: None,
                excerpt,
            });
        }
        total_passed += p;
        total_failed += f;
        total_ignored += i;
        all_failures.extend(fails);
    }

    Ok(RawTestOutput {
        selected_targets,
        passed: total_passed,
        failed: total_failed,
        ignored: total_ignored,
        failures: all_failures,
        raw_log,
        incomplete_selection,
        warnings,
    })
}

pub(crate) fn normalize_rel(raw: &str) -> String {
    raw.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

pub(crate) fn strip_mod_prefix(mod_rel: &str, raw: &str) -> Option<String> {
    let norm = normalize_rel(raw);
    let mod_norm = normalize_rel(mod_rel);
    if mod_norm.is_empty() {
        return Some(norm);
    }
    if norm == mod_norm {
        return Some(String::new());
    }
    norm.strip_prefix(&format!("{mod_norm}/"))
        .map(ToOwned::to_owned)
}

pub(crate) fn path_matches_go_pkg(sub: &str, pkg_rel: &str) -> bool {
    if sub.is_empty() {
        return true;
    }
    if sub.ends_with(".go") {
        let parent = Path::new(sub)
            .parent()
            .map(|p| normalize_rel(&p.to_string_lossy()))
            .unwrap_or_default();
        return parent == pkg_rel;
    }
    pkg_rel == sub || pkg_rel.starts_with(&format!("{sub}/"))
}

pub(crate) fn list_go_packages_tolerant(
    workspace: &WorkspaceRoot,
    mod_dir: &Path,
) -> Result<Vec<GoListPkg>, String> {
    list_go_packages_inner(workspace, mod_dir, true)
}

fn list_go_packages(workspace: &WorkspaceRoot, mod_dir: &Path) -> Result<Vec<GoListPkg>, String> {
    list_go_packages_inner(workspace, mod_dir, false)
}

fn list_go_packages_inner(
    workspace: &WorkspaceRoot,
    mod_dir: &Path,
    tolerant: bool,
) -> Result<Vec<GoListPkg>, String> {
    let mut cmd = Command::new("go");
    sirius_core::policy::ensure_writable_go_cache_env(&mut cmd);
    workspace.prepare_go_module_command(&mut cmd, mod_dir)?;
    cmd.arg("list");
    if tolerant {
        cmd.arg("-e");
    }
    cmd.args(["-json", "./..."]);
    let out = sirius_core::policy::capture_command_output(&mut cmd)
        .map_err(|e| format!("failed to run `go list -json ./...`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("`go list` exited {}", out.status)
        } else {
            detail.to_string()
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stream = serde_json::Deserializer::from_str(&stdout).into_iter::<GoListPkg>();
    let mut pkgs = Vec::new();
    for item in stream {
        match item {
            Ok(p) => pkgs.push(p),
            Err(e) => return Err(format!("parse `go list -json` output: {e}")),
        }
    }
    Ok(pkgs)
}

fn resolve_go_test_packages(
    workspace: &WorkspaceRoot,
    mod_dir: &Path,
    mod_rel: &str,
    opts: &TestOptions,
) -> Result<(Vec<String>, bool, Vec<String>), String> {
    if !opts.affected_only && opts.scopes.is_empty() {
        return Ok((vec!["./...".to_string()], false, Vec::new()));
    }
    workspace.verify_go_modules_unchanged()?;

    let listed = match list_go_packages(workspace, mod_dir) {
        Ok(pkgs) => pkgs,
        Err(err) => {
            workspace.verify_go_modules_unchanged()?;
            return Ok((
                vec!["./...".to_string()],
                true,
                vec![format!(
                    "go dependency graph unavailable ({err}); running full module suite `./...`"
                )],
            ));
        }
    };

    let canonical_mod = std::fs::canonicalize(mod_dir).unwrap_or_else(|_| mod_dir.to_path_buf());
    let mut pkg_rels: Vec<(String, String)> = Vec::new(); // (import_path, pkg_rel)
    let mut rev_edges: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for pkg in &listed {
        let pkg_dir = Path::new(&pkg.dir);
        let canonical_pkg =
            std::fs::canonicalize(pkg_dir).unwrap_or_else(|_| pkg_dir.to_path_buf());
        let rel = canonical_pkg
            .strip_prefix(&canonical_mod)
            .or_else(|_| pkg_dir.strip_prefix(mod_dir))
            .map(|p| normalize_rel(&p.to_string_lossy()))
            .unwrap_or_default();
        pkg_rels.push((pkg.import_path.clone(), rel));

        let mut all_deps = BTreeSet::new();
        for d in pkg
            .imports
            .iter()
            .chain(&pkg.deps)
            .chain(&pkg.test_imports)
            .chain(&pkg.x_test_imports)
        {
            all_deps.insert(d.clone());
        }
        for dep in all_deps {
            rev_edges
                .entry(dep)
                .or_default()
                .push(pkg.import_path.clone());
        }
    }

    let to_arg = |pkg_rel: &str| -> String {
        if pkg_rel.is_empty() {
            ".".to_string()
        } else {
            format!("./{pkg_rel}")
        }
    };

    if opts.affected_only {
        let mut direct_imports = BTreeSet::new();
        for raw in &opts.changed_files {
            let Some(sub) = strip_mod_prefix(mod_rel, raw) else {
                continue;
            };
            if sub == "go.mod" || sub == "go.sum" {
                return Ok((vec!["./...".to_string()], false, Vec::new()));
            }
            for (imp, pkg_rel) in &pkg_rels {
                if path_matches_go_pkg(&sub, pkg_rel) {
                    direct_imports.insert(imp.clone());
                }
            }
        }
        if direct_imports.is_empty() {
            return Ok((Vec::new(), false, Vec::new()));
        }

        // Traverse transitive reverse dependencies so downstream importing packages and tests run.
        let mut affected_imports = direct_imports.clone();
        let mut queue: VecDeque<String> = direct_imports.into_iter().collect();
        while let Some(cur) = queue.pop_front() {
            if let Some(dependents) = rev_edges.get(&cur) {
                for dep in dependents {
                    if affected_imports.insert(dep.clone()) {
                        queue.push_back(dep.clone());
                    }
                }
            }
        }

        let mut selected = BTreeSet::new();
        for (imp, pkg_rel) in &pkg_rels {
            if affected_imports.contains(imp) {
                selected.insert(to_arg(pkg_rel));
            }
        }
        return Ok((selected.into_iter().collect(), false, Vec::new()));
    }

    // Explicit `--scope` selection without `--affected`: resolve directory or file scopes to packages.
    let mut selected = BTreeSet::new();
    for raw in &opts.scopes {
        let Some(sub) = strip_mod_prefix(mod_rel, raw) else {
            continue;
        };
        for (_imp, pkg_rel) in &pkg_rels {
            if path_matches_go_pkg(&sub, pkg_rel) {
                selected.insert(to_arg(pkg_rel));
            }
        }
    }
    Ok((selected.into_iter().collect(), false, Vec::new()))
}

pub fn parse_go_test_json(stdout: &str) -> (usize, usize, usize, Vec<TestFailure>) {
    let (p, f, i, fails, _) = parse_go_test_json_with_warnings(stdout);
    (p, f, i, fails)
}

pub fn parse_go_test_json_with_warnings(
    stdout: &str,
) -> (usize, usize, usize, Vec<TestFailure>, Vec<String>) {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    let mut dropped_json_lines = 0usize;
    let mut outputs: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut failed_tests: Vec<(String, String)> = Vec::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<GoTestEvent>(trimmed) else {
            dropped_json_lines += 1;
            continue;
        };
        if ev.test.is_empty() {
            continue;
        }
        let key = (ev.package.clone(), ev.test.clone());
        match ev.action.as_str() {
            "pass" => passed += 1,
            "skip" => ignored += 1,
            "fail" => {
                failed += 1;
                failed_tests.push(key);
            }
            "output" => {
                let entry = outputs.entry(key).or_default();
                let clean = ev.output.trim();
                if !clean.is_empty() && entry.len() < 12 {
                    entry.push(clean.to_string());
                }
            }
            _ => {}
        }
    }

    let failures = failed_tests
        .into_iter()
        .map(|(pkg, test)| {
            let lines = outputs
                .remove(&(pkg.clone(), test.clone()))
                .unwrap_or_default();
            let (file, line_no) = extract_go_test_location(&lines);
            let full_name = if pkg.is_empty() {
                test
            } else {
                format!("{pkg}::{test}")
            };
            let fp = short_sha256(&["go", &full_name]);
            TestFailure {
                fingerprint: fp,
                language: Language::Go,
                name: full_name,
                file,
                line: line_no,
                excerpt: lines.join("\n"),
            }
        })
        .collect();

    let mut warnings = Vec::new();
    if dropped_json_lines > 0 {
        warnings.push(format!(
            "go test -json emitted {dropped_json_lines} JSON line(s) that did not match the expected Go test event schema; test counts may be incomplete"
        ));
    }

    (passed, failed, ignored, failures, warnings)
}

fn extract_go_test_location(lines: &[String]) -> (Option<String>, Option<usize>) {
    for l in lines {
        for token in l.split_whitespace() {
            if let Some(idx) = token.find(".go:") {
                let file = &token[..idx + 3];
                let rest = &token[idx + 4..];
                let num_str: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(line_no) = num_str.parse::<usize>() {
                    return (Some(file.to_string()), Some(line_no));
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
    fn parses_go_test_json_stream() {
        let stream = "\
{\"Action\":\"pass\",\"Package\":\"example.com/app\",\"Test\":\"TestOk\"}
{\"Action\":\"output\",\"Package\":\"example.com/app\",\"Test\":\"TestBad\",\"Output\":\"    app_test.go:19: expected 2, got 3\\n\"}
{\"Action\":\"fail\",\"Package\":\"example.com/app\",\"Test\":\"TestBad\"}
";
        let (p, f, i, failures) = parse_go_test_json(stream);
        assert_eq!((p, f, i), (1, 1, 0));
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].file.as_deref(), Some("app_test.go"));
        assert_eq!(failures[0].line, Some(19));
    }

    #[test]
    fn parse_go_test_json_reports_schema_drop_warnings() {
        let stream =
            "{\"NotAction\":true}\n{\"Action\":\"pass\",\"Package\":\"p\",\"Test\":\"TestA\"}\n";
        let (p, f, i, failures, warnings) = parse_go_test_json_with_warnings(stream);
        assert_eq!((p, f, i), (1, 0, 0));
        assert!(failures.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("1 JSON line(s)"));
    }
}
