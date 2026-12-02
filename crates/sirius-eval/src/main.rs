#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::Value;
use sirius_core::budget::estimate_tokens;
use sirius_core::protocol::Language;
use sirius_eval::{copy_dir_recursive, EvalArm, RunMetrics, TaskSuite};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

#[derive(Debug, Serialize)]
struct FixtureBenchRow {
    name: String,
    language: String,
    source_files: usize,
    source_loc: usize,
    raw_source_tokens: usize,
    raw_check_tokens: usize,
    sirius_sigs_json_tokens: usize,
    sirius_sigs_human_tokens: usize,
    sirius_sigs_ms: u64,
    sirius_check_json_tokens: usize,
    sirius_check_ms: u64,
    sirius_check_ok: bool,
    sirius_explain_tokens: usize,
    sirius_impact_tokens: usize,
    sirius_impact_ms: u64,
    sirius_impact_provenance: String,
    sirius_impact_refs: usize,
    sirius_trust_tokens: usize,
    sirius_trust_ms: u64,
}

#[derive(Debug, Serialize)]
struct BenchmarkReport {
    contract: String,
    suite_tasks: usize,
    rust_tasks: usize,
    go_tasks: usize,
    fixtures: Vec<FixtureBenchRow>,
    workspace_self: FixtureBenchRow,
}

#[derive(Debug, Default)]
struct ParsedTelemetry {
    input_uncached: u64,
    input_cached: u64,
    output_tokens: u64,
    turns: u32,
    cost_usd: Option<f64>,
    model_detected: Option<String>,
    sirius_invocations: u32,
}

fn find_repo_root() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn find_sirius_bin(root: &Path) -> PathBuf {
    if let Ok(p) = std::env::var("SIRIUS_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return pb;
        }
    }
    let debug = root.join("target/debug/sirius");
    if debug.is_file() {
        return debug;
    }
    let release = root.join("target/release/sirius");
    if release.is_file() {
        return release;
    }
    PathBuf::from("sirius")
}

fn find_go_helper(root: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("SIRIUS_GO_HELPER") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let local = root.join("go-helper/sirius-go-helper");
    local.is_file().then_some(local)
}

fn make_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("sirius_eval_{label}_{nanos}"));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn run_sirius(
    sirius_bin: &Path,
    go_helper: Option<&Path>,
    root: &Path,
    args: &[&str],
) -> (bool, String, u64) {
    let start = Instant::now();
    let mut cmd = Command::new(sirius_bin);
    cmd.arg("--root").arg(root).args(args);
    if let Some(helper) = go_helper {
        cmd.env("SIRIUS_GO_HELPER", helper);
    }
    match cmd.output() {
        Ok(out) => {
            let ms = start.elapsed().as_millis() as u64;
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            (out.status.success(), stdout, ms)
        }
        Err(err) => {
            let ms = start.elapsed().as_millis() as u64;
            (false, format!("spawn sirius failed: {err}"), ms)
        }
    }
}

fn count_source_stats(dir: &Path, exclude_eval_fixtures: bool) -> (usize, usize, usize) {
    let mut files = 0usize;
    let mut loc = 0usize;
    let mut tokens = 0usize;
    for entry in WalkDir::new(dir)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            if e.file_type().is_dir() {
                if name.starts_with('.') || name == "target" || name == "vendor" {
                    return false;
                }
                if exclude_eval_fixtures && name == "eval" {
                    return false;
                }
            }
            true
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry.path().extension().and_then(|e| e.to_str());
        if matches!(ext, Some("rs") | Some("go")) {
            if let Ok(src) = fs::read_to_string(entry.path()) {
                files += 1;
                loc += src.lines().count();
                tokens += estimate_tokens(&src);
            }
        }
    }
    (files, loc, tokens)
}

fn measure_raw_check_tokens(dir: &Path, lang: &Language) -> usize {
    let output = match lang {
        Language::Rust => Command::new("cargo")
            .current_dir(dir)
            .args(["check", "--offline", "--all-targets"])
            .output(),
        Language::Go => Command::new("go")
            .current_dir(dir)
            .args(["vet", "./..."])
            .output(),
        Language::External(_) => return 0,
    };
    match output {
        Ok(out) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            estimate_tokens(&combined)
        }
        Err(_) => 0,
    }
}

fn cmd_validate(repo_root: &Path, suite_path: &Path) -> ExitCode {
    let suite = match TaskSuite::load(suite_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = suite.validate_schema(repo_root) {
        eprintln!("schema error: {e}");
        return ExitCode::FAILURE;
    }

    let sirius_bin = find_sirius_bin(repo_root);
    let go_helper = find_go_helper(repo_root);

    let mut fixture_map: BTreeMap<String, (Language, bool)> = BTreeMap::new();
    for task in &suite.tasks {
        if let Some((_, prev_expected)) = fixture_map.get(&task.repo_fixture) {
            if *prev_expected != task.expected_initial_check_pass {
                eprintln!(
                    "inconsistent expected_initial_check_pass for fixture {}",
                    task.repo_fixture
                );
                return ExitCode::FAILURE;
            }
        } else {
            fixture_map.insert(
                task.repo_fixture.clone(),
                (task.language.clone(), task.expected_initial_check_pass),
            );
        }
    }

    let mut passed = 0usize;
    for (fixture_rel, (lang, expected_pass)) in &fixture_map {
        let src = repo_root.join(fixture_rel);
        let tmp = make_temp_dir("validate");
        if let Err(e) = copy_dir_recursive(&src, &tmp) {
            eprintln!("copy failed for {fixture_rel}: {e}");
            let _ = fs::remove_dir_all(&tmp);
            return ExitCode::FAILURE;
        }

        let (check_ok, check_out, check_ms) = run_sirius(
            &sirius_bin,
            go_helper.as_deref(),
            &tmp,
            &["check", "--offline"],
        );
        if check_ok != *expected_pass {
            eprintln!(
                "FAIL {fixture_rel}: expected check_ok={expected_pass}, got {check_ok}\n{check_out}"
            );
            let _ = fs::remove_dir_all(&tmp);
            return ExitCode::FAILURE;
        }

        let (sigs_ok, sigs_out, _) = run_sirius(&sirius_bin, go_helper.as_deref(), &tmp, &["sigs"]);
        let (trust_ok, _, _) = run_sirius(&sirius_bin, go_helper.as_deref(), &tmp, &["trust"]);
        let sigs_val: Result<Value, _> = serde_json::from_str(&sigs_out);

        let Ok(sigs_parsed) = sigs_val else {
            eprintln!("FAIL {fixture_rel}: sirius sigs returned invalid JSON");
            let _ = fs::remove_dir_all(&tmp);
            return ExitCode::FAILURE;
        };
        if !sigs_ok || !trust_ok {
            eprintln!("FAIL {fixture_rel}: sirius sigs/trust failed");
            let _ = fs::remove_dir_all(&tmp);
            return ExitCode::FAILURE;
        }

        let sym_count = sigs_parsed["total_symbols"].as_u64().unwrap_or(0);
        println!(
            "PASS {fixture_rel} ({lang:?}): initial_check_pass={check_ok} ({check_ms}ms), symbols={sym_count}"
        );
        passed += 1;
        let _ = fs::remove_dir_all(&tmp);
    }

    println!(
        "Validated {} tasks across {} unique fixtures successfully.",
        suite.tasks.len(),
        passed
    );
    ExitCode::SUCCESS
}

struct BenchTarget<'a> {
    name: &'a str,
    dir: &'a Path,
    lang_label: &'a str,
    primary_lang: Language,
    target_symbol: &'a str,
    exclude_eval_fixtures: bool,
}

fn benchmark_one_dir(
    sirius_bin: &Path,
    go_helper: Option<&Path>,
    target: &BenchTarget<'_>,
) -> FixtureBenchRow {
    let (source_files, source_loc, raw_source_tokens) =
        count_source_stats(target.dir, target.exclude_eval_fixtures);
    let raw_check_tokens = measure_raw_check_tokens(target.dir, &target.primary_lang);

    let sigs_scope_args: Vec<&str> = if target.exclude_eval_fixtures {
        vec!["sigs", "crates", "--budget", "4000"]
    } else {
        vec!["sigs", "--budget", "4000"]
    };
    let (_, sigs_json, sigs_ms) = run_sirius(sirius_bin, go_helper, target.dir, &sigs_scope_args);
    let mut sigs_human_args = sigs_scope_args.clone();
    sigs_human_args.push("--human");
    let (_, sigs_human, _) = run_sirius(sirius_bin, go_helper, target.dir, &sigs_human_args);

    let (check_ok, check_json, check_ms) =
        run_sirius(sirius_bin, go_helper, target.dir, &["check", "--offline"]);
    let (_, explain_json, _) = run_sirius(
        sirius_bin,
        go_helper,
        target.dir,
        &["explain", target.target_symbol],
    );

    let (_, impact_json, impact_ms) = run_sirius(
        sirius_bin,
        go_helper,
        target.dir,
        &["impact", target.target_symbol],
    );
    let impact_val: Value = serde_json::from_str(&impact_json).unwrap_or(Value::Null);
    let impact_prov = impact_val["provenance"]
        .as_str()
        .unwrap_or("error")
        .to_string();
    let impact_refs = impact_val["total_references"].as_u64().unwrap_or(0) as usize;

    let trust_args: Vec<&str> = if target.exclude_eval_fixtures {
        vec!["trust", "crates"]
    } else {
        vec!["trust"]
    };
    let (_, trust_json, trust_ms) = run_sirius(sirius_bin, go_helper, target.dir, &trust_args);

    FixtureBenchRow {
        name: target.name.to_string(),
        language: target.lang_label.to_string(),
        source_files,
        source_loc,
        raw_source_tokens,
        raw_check_tokens,
        sirius_sigs_json_tokens: estimate_tokens(&sigs_json),
        sirius_sigs_human_tokens: estimate_tokens(&sigs_human),
        sirius_sigs_ms: sigs_ms,
        sirius_check_json_tokens: estimate_tokens(&check_json),
        sirius_check_ms: check_ms,
        sirius_check_ok: check_ok,
        sirius_explain_tokens: estimate_tokens(&explain_json),
        sirius_impact_tokens: estimate_tokens(&impact_json),
        sirius_impact_ms: impact_ms,
        sirius_impact_provenance: impact_prov,
        sirius_impact_refs: impact_refs,
        sirius_trust_tokens: estimate_tokens(&trust_json),
        sirius_trust_ms: trust_ms,
    }
}

fn cmd_benchmark_context(
    repo_root: &Path,
    suite_path: &Path,
    md_out: &Path,
    json_out: &Path,
) -> ExitCode {
    let suite = match TaskSuite::load(suite_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let sirius_bin = find_sirius_bin(repo_root);
    let go_helper = find_go_helper(repo_root);

    let rust_tasks = suite
        .tasks
        .iter()
        .filter(|t| t.language == Language::Rust)
        .count();
    let go_tasks = suite
        .tasks
        .iter()
        .filter(|t| t.language == Language::Go)
        .count();

    let mut seen: BTreeMap<String, (Language, String)> = BTreeMap::new();
    for task in &suite.tasks {
        seen.entry(task.repo_fixture.clone()).or_insert_with(|| {
            (
                task.language.clone(),
                task.target_symbol
                    .clone()
                    .unwrap_or_else(|| "main".to_string()),
            )
        });
    }

    let mut rows = Vec::new();
    for (fixture_rel, (lang, symbol)) in seen {
        let tmp = make_temp_dir("bench");
        if let Err(e) = copy_dir_recursive(&repo_root.join(&fixture_rel), &tmp) {
            eprintln!("copy failed: {e}");
            let _ = fs::remove_dir_all(&tmp);
            return ExitCode::FAILURE;
        }
        let short_name = fixture_rel
            .rsplit('/')
            .next()
            .unwrap_or(&fixture_rel)
            .to_string();
        let lang_str = lang.as_str().to_string();
        let row = benchmark_one_dir(
            &sirius_bin,
            go_helper.as_deref(),
            &BenchTarget {
                name: &short_name,
                dir: &tmp,
                lang_label: &lang_str,
                primary_lang: lang,
                target_symbol: &symbol,
                exclude_eval_fixtures: false,
            },
        );
        rows.push(row);
        let _ = fs::remove_dir_all(&tmp);
    }

    let workspace_self = benchmark_one_dir(
        &sirius_bin,
        go_helper.as_deref(),
        &BenchTarget {
            name: "sirius (self, crates+go)",
            dir: repo_root,
            lang_label: "rust+go",
            primary_lang: Language::Rust,
            target_symbol: "pack_with_budget",
            exclude_eval_fixtures: true,
        },
    );

    let report = BenchmarkReport {
        contract: "sirius.eval.bench.v1".to_string(),
        suite_tasks: suite.tasks.len(),
        rust_tasks,
        go_tasks,
        fixtures: rows,
        workspace_self,
    };

    if let Some(p) = json_out.parent() {
        let _ = fs::create_dir_all(p);
    }
    if let Ok(json_text) = serde_json::to_string_pretty(&report) {
        if let Err(e) = fs::write(json_out, json_text) {
            eprintln!("write {}: {e}", json_out.display());
            return ExitCode::FAILURE;
        }
    }

    let md = render_benchmark_markdown(&report);
    if let Some(p) = md_out.parent() {
        let _ = fs::create_dir_all(p);
    }
    if let Err(e) = fs::write(md_out, md) {
        eprintln!("write {}: {e}", md_out.display());
        return ExitCode::FAILURE;
    }
    println!(
        "Wrote benchmark reports to {} and {}",
        md_out.display(),
        json_out.display()
    );
    ExitCode::SUCCESS
}

fn render_benchmark_markdown(report: &BenchmarkReport) -> String {
    let mut md = String::new();
    md.push_str("# Phase 1 Deterministic Tooling Benchmark\n\n");
    md.push_str(&format!(
        "Pilot suite: **{} tasks** ({} Rust, {} Go) across **{} fixtures**, plus Sirius's own codebase (`sirius-self`) as a medium-scale Rust+Go reference.\n\n",
        report.suite_tasks,
        report.rust_tasks,
        report.go_tasks,
        report.fixtures.len()
    ));
    md.push_str("| Workspace | Lang | Files | LOC | Raw Source (tok) | `sigs --human` (tok / ms) | `sigs` JSON (tok) | `check` JSON (tok / ms) | `impact` (tok / ms / prov / refs) | `trust` (tok / ms) |\n");
    md.push_str("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n");

    for r in report
        .fixtures
        .iter()
        .chain(std::iter::once(&report.workspace_self))
    {
        md.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {} / {}ms | {} | {} / {}ms | {} / {}ms / `{}` / {} | {} / {}ms |\n",
            r.name,
            r.language,
            r.source_files,
            r.source_loc,
            r.raw_source_tokens,
            r.sirius_sigs_human_tokens,
            r.sirius_sigs_ms,
            r.sirius_sigs_json_tokens,
            r.sirius_check_json_tokens,
            r.sirius_check_ms,
            r.sirius_impact_tokens,
            r.sirius_impact_ms,
            r.sirius_impact_provenance,
            r.sirius_impact_refs,
            r.sirius_trust_tokens,
            r.sirius_trust_ms,
        ));
    }
    md
}

fn build_arm_prompt(arm: EvalArm, task_prompt: &str) -> String {
    match arm {
        EvalArm::RawCli => format!(
            "Complete the following engineering task in the current repository. \
             Use standard Rust/Go CLI tools (`cargo`, `go`) and file editing tools to implement and verify your changes so all tests pass. \
             Keep your work focused and concise.\n\nTask: {task_prompt}"
        ),
        EvalArm::Sirius => format!(
            "Complete the following engineering task in the current repository. \
             You have the `sirius` CLI on PATH (`sirius sigs --human`, `sirius explain <sym>`, `sirius check --offline`, `sirius impact <sym>`, `sirius trust --diff`) in addition to `cargo` and `go`. \
             Use `sirius` for fast orientation, diagnostics, caller impact, and trust checks, and verify all tests pass.\n\nTask: {task_prompt}"
        ),
    }
}

fn parse_codex_jsonl(stdout: &str) -> ParsedTelemetry {
    let mut tel = ParsedTelemetry::default();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let ev_type = v.get("type").and_then(Value::as_str).unwrap_or("");
        if ev_type == "turn.completed" {
            tel.turns += 1;
            if let Some(u) = v.get("usage") {
                let total_in = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cached = u
                    .get("cached_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let out = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                tel.input_cached += cached;
                tel.input_uncached += total_in.saturating_sub(cached);
                tel.output_tokens += out;
            }
        } else if ev_type == "item.completed" {
            if let Some(item) = v.get("item") {
                if item.get("type").and_then(Value::as_str) == Some("command_execution") {
                    tel.turns += 1;
                    if let Some(cmd) = item.get("command").and_then(Value::as_str) {
                        if cmd.contains("sirius ") || cmd.trim() == "sirius" {
                            tel.sirius_invocations += 1;
                        }
                    }
                }
            }
        }
    }
    tel
}

fn parse_claude_json(stdout: &str) -> ParsedTelemetry {
    let mut tel = ParsedTelemetry::default();
    // Claude `-p --output-format json` outputs a single JSON object (possibly after stray lines).
    let parsed = serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .or_else(|| {
            stdout
                .lines()
                .rev()
                .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        });
    let Some(v) = parsed else {
        return tel;
    };
    tel.turns = v.get("num_turns").and_then(Value::as_u64).unwrap_or(0) as u32;
    tel.cost_usd = v.get("total_cost_usd").and_then(Value::as_f64);
    if let Some(u) = v.get("usage") {
        let base_in = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_create = u
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = u
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let out = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        tel.input_uncached = base_in + cache_create;
        tel.input_cached = cache_read;
        tel.output_tokens = out;
    }
    if let Some(mu) = v.get("modelUsage").and_then(Value::as_object) {
        if let Some((model_key, _)) = mu.iter().next() {
            tel.model_detected = Some(model_key.clone());
        }
    }
    // Heuristic count of sirius mentions in final result if transcript isn't streamed.
    if let Some(res) = v.get("result").and_then(Value::as_str) {
        if res.contains("sirius") {
            tel.sirius_invocations = 1;
        }
    }
    tel
}

struct RunConfig<'a> {
    repo_root: &'a Path,
    suite_path: &'a Path,
    arm: EvalArm,
    runner: &'a str,
    model: &'a str,
    runner_cmd: &'a str,
    out_path: &'a Path,
    transcript_dir: &'a Path,
    task_filter: &'a BTreeSet<String>,
    limit: Option<usize>,
}

fn cmd_run(cfg: &RunConfig<'_>) -> ExitCode {
    let suite = match TaskSuite::load(cfg.suite_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let sirius_bin = find_sirius_bin(cfg.repo_root);
    let go_helper = find_go_helper(cfg.repo_root);

    if let Some(p) = cfg.out_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let _ = fs::create_dir_all(cfg.transcript_dir);

    let mut out_file = match OpenOptions::new()
        .create(true)
        .append(true)
        .open(cfg.out_path)
    {
        Ok(f) => f,
        Err(e) => {
            eprintln!("open output {}: {e}", cfg.out_path.display());
            return ExitCode::FAILURE;
        }
    };

    let arm_str = match cfg.arm {
        EvalArm::RawCli => "raw_cli",
        EvalArm::Sirius => "sirius",
    };

    let tasks: Vec<_> = suite
        .tasks
        .into_iter()
        .filter(|t| cfg.task_filter.is_empty() || cfg.task_filter.contains(&t.id))
        .take(cfg.limit.unwrap_or(usize::MAX))
        .collect();

    let base_path = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();

    for task in tasks {
        let tmp = make_temp_dir(&task.id);
        if let Err(e) = copy_dir_recursive(&cfg.repo_root.join(&task.repo_fixture), &tmp) {
            eprintln!("copy fixture failed for {}: {e}", task.id);
            let _ = fs::remove_dir_all(&tmp);
            return ExitCode::FAILURE;
        }

        // Copy `sirius` + `sirius-go-helper` into `<tmp>/.bin/` for the `sirius` arm so sandboxed
        // agents (like Codex workspace-write) can execute `sirius` directly on PATH.
        let mut run_path = format!("{home}/.cargo/bin:{home}/.local/bin:{base_path}");
        let local_bin_dir = tmp.join(".bin");
        if cfg.arm == EvalArm::Sirius {
            let _ = fs::create_dir_all(&local_bin_dir);
            let dst_sirius = local_bin_dir.join("sirius");
            let _ = fs::copy(&sirius_bin, &dst_sirius);
            if let Some(helper) = &go_helper {
                let _ = fs::copy(helper, local_bin_dir.join("sirius-go-helper"));
            }
            run_path = format!("{}:{run_path}", local_bin_dir.display());
        }

        // Ignore `.bin/` and `.sirius-artifacts/` in the fixture's temp git repo so `trust --diff`
        // only evaluates the agent's source edits.
        let _ = fs::write(
            tmp.join(".gitignore"),
            ".bin/\n.sirius-artifacts/\ntarget/\n",
        );

        let _ = Command::new("git")
            .current_dir(&tmp)
            .args(["init", "-b", "main"])
            .output();
        let _ = Command::new("git")
            .current_dir(&tmp)
            .args(["config", "user.name", "Eval"])
            .output();
        let _ = Command::new("git")
            .current_dir(&tmp)
            .args(["config", "user.email", "eval@local"])
            .output();
        let _ = Command::new("git")
            .current_dir(&tmp)
            .args(["add", "."])
            .output();
        let _ = Command::new("git")
            .current_dir(&tmp)
            .args(["commit", "-m", "baseline"])
            .output();

        let prompt = build_arm_prompt(cfg.arm, &task.prompt);
        let start = Instant::now();

        let output = match cfg.runner {
            "codex" => {
                let mut cmd = Command::new("codex");
                cmd.args([
                    "exec",
                    "--json",
                    "--ephemeral",
                    "--sandbox",
                    "workspace-write",
                    "-C",
                ])
                .arg(&tmp);
                if !cfg.model.is_empty() && cfg.model != "default" {
                    cmd.args(["-m", cfg.model]);
                }
                cmd.arg(&prompt).env("PATH", &run_path);
                cmd.output()
            }
            "claude" => {
                let mut cmd = Command::new("claude");
                cmd.current_dir(&tmp).args([
                    "-p",
                    "--output-format",
                    "json",
                    "--no-session-persistence",
                    "--permission-mode",
                    "acceptEdits",
                    "--allowedTools",
                    "Bash,Edit,Write,Read,Glob,Grep",
                ]);
                if !cfg.model.is_empty() && cfg.model != "default" {
                    cmd.args(["--model", cfg.model]);
                }
                cmd.arg("--").arg(&prompt).env("PATH", &run_path);
                cmd.output()
            }
            _ => {
                let mut cmd = Command::new("sh");
                cmd.arg("-c")
                    .arg(cfg.runner_cmd)
                    .current_dir(&tmp)
                    .env("PATH", &run_path)
                    .env("SIRIUS_TASK_ID", &task.id)
                    .env("SIRIUS_TASK_PROMPT", &prompt)
                    .env("SIRIUS_TASK_ARM", arm_str)
                    .env("SIRIUS_TASK_ROOT", &tmp)
                    .env("SIRIUS_BIN", &sirius_bin);
                if let Some(h) = &go_helper {
                    cmd.env("SIRIUS_GO_HELPER", h);
                }
                cmd.output()
            }
        };

        let wall_time_ms = start.elapsed().as_millis() as u64;
        let (stdout_str, stderr_str) = match output {
            Ok(out) => (
                String::from_utf8_lossy(&out.stdout).to_string(),
                String::from_utf8_lossy(&out.stderr).to_string(),
            ),
            Err(e) => (String::new(), format!("spawn runner failed: {e}")),
        };

        let transcript_file = cfg
            .transcript_dir
            .join(format!("{}-{}-{}.log", cfg.runner, task.id, arm_str));
        let _ = fs::write(
            &transcript_file,
            format!("=== STDOUT ===\n{stdout_str}\n=== STDERR ===\n{stderr_str}\n"),
        );

        let tel = match cfg.runner {
            "codex" => parse_codex_jsonl(&stdout_str),
            "claude" => parse_claude_json(&stdout_str),
            _ => ParsedTelemetry::default(),
        };

        let verify_ok = Command::new("sh")
            .arg("-c")
            .arg(&task.verify_command)
            .current_dir(&tmp)
            .env("PATH", &run_path)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);

        let trust_added_count = if task.trust_diff_max_added.is_some() {
            let (_, trust_out, _) = run_sirius(
                &sirius_bin,
                go_helper.as_deref(),
                &tmp,
                &["trust", "--diff"],
            );
            serde_json::from_str::<Value>(&trust_out)
                .ok()
                .and_then(|v| v["added_count"].as_u64())
                .map(|n| n as usize)
        } else {
            None
        };

        let trust_ok = match (task.trust_diff_max_added, trust_added_count) {
            (Some(max), Some(actual)) => actual <= max,
            (Some(_), None) => false,
            (None, _) => true,
        };

        let transcript_ref = transcript_file
            .strip_prefix(cfg.repo_root)
            .unwrap_or(&transcript_file)
            .to_string_lossy()
            .replace('\\', "/");

        let model_label = tel.model_detected.unwrap_or_else(|| cfg.model.to_string());

        let metrics = RunMetrics {
            task_id: task.id.clone(),
            language: task.language,
            category: task.category,
            arm: cfg.arm,
            runner: cfg.runner.to_string(),
            model: model_label,
            passed: verify_ok && trust_ok,
            verify_passed: verify_ok,
            trust_added_count,
            input_tokens_uncached: tel.input_uncached,
            input_tokens_cached: tel.input_cached,
            output_tokens: tel.output_tokens,
            repair_turns: tel.turns,
            wall_time_ms,
            cost_usd: tel.cost_usd,
            sirius_invocations: tel.sirius_invocations,
            transcript_ref: Some(transcript_ref),
        };
        if let Ok(line) = serde_json::to_string(&metrics) {
            let _ = writeln!(out_file, "{line}");
        }
        println!(
            "{} [{}/{}] pass={} verify={} trust_added={:?} in={} cached={} out={} turns={} sirius_calls={} ({}ms)",
            task.id,
            cfg.runner,
            arm_str,
            metrics.passed,
            metrics.verify_passed,
            metrics.trust_added_count,
            metrics.input_tokens_uncached,
            metrics.input_tokens_cached,
            metrics.output_tokens,
            metrics.repair_turns,
            metrics.sirius_invocations,
            wall_time_ms
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    ExitCode::SUCCESS
}

fn cmd_summarize(inputs: &[PathBuf], out_path: &Path) -> ExitCode {
    let mut rows: Vec<RunMetrics> = Vec::new();
    for path in inputs {
        let Ok(raw) = fs::read_to_string(path) else {
            eprintln!("could not read {}", path.display());
            return ExitCode::FAILURE;
        };
        for line in raw.lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if let Ok(m) = serde_json::from_str::<RunMetrics>(t) {
                rows.push(m);
            }
        }
    }

    if rows.is_empty() {
        eprintln!("no metrics rows found");
        return ExitCode::FAILURE;
    }

    let mut groups: BTreeMap<(String, String), Vec<&RunMetrics>> = BTreeMap::new();
    for r in &rows {
        let arm_str = match r.arm {
            EvalArm::RawCli => "raw_cli",
            EvalArm::Sirius => "sirius",
        };
        groups
            .entry((r.runner.clone(), arm_str.to_string()))
            .or_default()
            .push(r);
    }

    let mut md = String::new();
    md.push_str("# Gate 1 Multi-Model Evaluation Summary\n\n");
    md.push_str(&format!("Total runs analyzed: **{}**\n\n", rows.len()));
    md.push_str("## By Runner and Arm\n\n");
    md.push_str("| Runner | Arm | Runs | Pass@1 | Avg Uncached In | Avg Cached In | Avg Out | Avg Turns | Avg Wall (s) | Avg Cost ($) |\n");
    md.push_str("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n");

    for ((runner, arm), list) in &groups {
        let n = list.len() as f64;
        let passed = list.iter().filter(|m| m.passed).count();
        let avg_in = list.iter().map(|m| m.input_tokens_uncached).sum::<u64>() as f64 / n;
        let avg_cached = list.iter().map(|m| m.input_tokens_cached).sum::<u64>() as f64 / n;
        let avg_out = list.iter().map(|m| m.output_tokens).sum::<u64>() as f64 / n;
        let avg_turns = list.iter().map(|m| m.repair_turns as u64).sum::<u64>() as f64 / n;
        let avg_wall = list.iter().map(|m| m.wall_time_ms).sum::<u64>() as f64 / n / 1000.0;
        let cost_vals: Vec<f64> = list.iter().filter_map(|m| m.cost_usd).collect();
        let cost_str = if cost_vals.is_empty() {
            "n/a".to_string()
        } else {
            format!(
                "${:.3}",
                cost_vals.iter().sum::<f64>() / cost_vals.len() as f64
            )
        };
        md.push_str(&format!(
            "| `{runner}` | `{arm}` | {} | {}/{} ({:.0}%) | {:.0} | {:.0} | {:.0} | {:.1} | {:.1}s | {} |\n",
            list.len(),
            passed,
            list.len(),
            100.0 * passed as f64 / n,
            avg_in,
            avg_cached,
            avg_out,
            avg_turns,
            avg_wall,
            cost_str
        ));
    }

    md.push_str("\n## Per-Task Breakdown\n\n");
    md.push_str("| Task | Lang | Runner | Arm | Pass | Verify | Trust Added | Uncached In | Cached In | Out | Turns | Wall (s) |\n");
    md.push_str("|---|---|---|---|---|---|---:|---:|---:|---:|---:|---:|\n");
    for r in &rows {
        let arm_str = match r.arm {
            EvalArm::RawCli => "raw_cli",
            EvalArm::Sirius => "sirius",
        };
        let lang_str = r.language.as_str();
        let trust_str = r
            .trust_added_count
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".to_string());
        md.push_str(&format!(
            "| `{}` | {} | `{}` | `{}` | {} | {} | {} | {} | {} | {} | {} | {:.1}s |\n",
            r.task_id,
            lang_str,
            r.runner,
            arm_str,
            if r.passed { "PASS" } else { "FAIL" },
            if r.verify_passed { "ok" } else { "fail" },
            trust_str,
            r.input_tokens_uncached,
            r.input_tokens_cached,
            r.output_tokens,
            r.repair_turns,
            r.wall_time_ms as f64 / 1000.0
        ));
    }

    if let Some(p) = out_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    if let Err(e) = fs::write(out_path, md) {
        eprintln!("write {}: {e}", out_path.display());
        return ExitCode::FAILURE;
    }
    println!("Wrote Gate 1 summary to {}", out_path.display());
    ExitCode::SUCCESS
}

fn print_help() {
    println!(
        "sirius-eval — Pilot evaluation harness for Sirius (Mode A Rust + Go)\n\n\
         USAGE:\n\
         \x20 sirius-eval validate [--suite eval/pilot-suite.json]\n\
         \x20 sirius-eval benchmark-context [--suite eval/pilot-suite.json] [--out ...] [--json-out ...]\n\
         \x20 sirius-eval run --suite <PATH> --arm <raw_cli|sirius> --runner <codex|claude|custom> [--model <NAME>] [--runner-cmd <CMD>] [--tasks id1,id2] [--limit N] --out <RESULTS.jsonl>\n\
         \x20 sirius-eval summarize --inputs <a.jsonl,b.jsonl> --out <REPORT.md>"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_help();
        return ExitCode::SUCCESS;
    }

    let repo_root = find_repo_root();
    let mut suite_path = repo_root.join("eval/pilot-suite.json");
    let mut md_out = repo_root.join("eval/phase1-tooling-benchmark.md");
    let mut json_out = repo_root.join("eval/phase1-tooling-benchmark.json");
    let mut run_out = repo_root.join("eval/results.jsonl");
    let mut transcript_dir = repo_root.join(".sirius-artifacts/eval-transcripts");
    let mut arm = EvalArm::Sirius;
    let mut runner = String::from("custom");
    let mut model = String::from("default");
    let mut runner_cmd = String::new();
    let mut task_filter = BTreeSet::new();
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut limit: Option<usize> = None;

    let sub = args[0].as_str();
    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--suite" if i + 1 < args.len() => {
                suite_path = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                md_out = PathBuf::from(&args[i + 1]);
                run_out = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--json-out" if i + 1 < args.len() => {
                json_out = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--transcript-dir" if i + 1 < args.len() => {
                transcript_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--arm" if i + 1 < args.len() => {
                arm = match args[i + 1].as_str() {
                    "raw_cli" => EvalArm::RawCli,
                    "sirius" => EvalArm::Sirius,
                    other => {
                        eprintln!("invalid --arm: {other} (expected raw_cli or sirius)");
                        return ExitCode::FAILURE;
                    }
                };
                i += 2;
            }
            "--runner" if i + 1 < args.len() => {
                runner = args[i + 1].clone();
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model = args[i + 1].clone();
                i += 2;
            }
            "--runner-cmd" if i + 1 < args.len() => {
                runner_cmd = args[i + 1].clone();
                i += 2;
            }
            "--tasks" if i + 1 < args.len() => {
                for id in args[i + 1].split(',') {
                    let t = id.trim();
                    if !t.is_empty() {
                        task_filter.insert(t.to_string());
                    }
                }
                i += 2;
            }
            "--inputs" if i + 1 < args.len() => {
                for p in args[i + 1].split(',') {
                    let t = p.trim();
                    if !t.is_empty() {
                        inputs.push(PathBuf::from(t));
                    }
                }
                i += 2;
            }
            "--limit" if i + 1 < args.len() => {
                limit = args[i + 1].parse::<usize>().ok();
                i += 2;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }

    match sub {
        "validate" => cmd_validate(&repo_root, &suite_path),
        "benchmark-context" => cmd_benchmark_context(&repo_root, &suite_path, &md_out, &json_out),
        "run" => {
            if runner == "custom" && runner_cmd.is_empty() {
                eprintln!("run requires --runner <codex|claude> or --runner-cmd <CMD>");
                return ExitCode::FAILURE;
            }
            cmd_run(&RunConfig {
                repo_root: &repo_root,
                suite_path: &suite_path,
                arm,
                runner: &runner,
                model: &model,
                runner_cmd: &runner_cmd,
                out_path: &run_out,
                transcript_dir: &transcript_dir,
                task_filter: &task_filter,
                limit,
            })
        }
        "summarize" => cmd_summarize(&inputs, &md_out),
        other => {
            eprintln!("unknown subcommand: {other}");
            print_help();
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_jsonl_telemetry() {
        let sample = "{\"type\":\"item.completed\",\"item\":{\"type\":\"command_execution\",\"command\":\"sirius check --offline\"}}\n\
                      {\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":10000,\"cached_input_tokens\":6000,\"output_tokens\":250}}\n\
                      {\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":12000,\"cached_input_tokens\":9000,\"output_tokens\":300}}\n";
        let tel = parse_codex_jsonl(sample);
        assert_eq!(tel.turns, 3);
        assert_eq!(tel.input_uncached, 7000);
        assert_eq!(tel.input_cached, 15000);
        assert_eq!(tel.output_tokens, 550);
        assert_eq!(tel.sirius_invocations, 1);
    }

    #[test]
    fn parses_claude_json_telemetry() {
        let sample = r#"{"num_turns":4,"total_cost_usd":0.18,"usage":{"input_tokens":50,"cache_creation_input_tokens":4000,"cache_read_input_tokens":12000,"output_tokens":600},"modelUsage":{"claude-sonnet-4-6":{}},"result":"Done using sirius"}"#;
        let tel = parse_claude_json(sample);
        assert_eq!(tel.turns, 4);
        assert_eq!(tel.input_uncached, 4050);
        assert_eq!(tel.input_cached, 12000);
        assert_eq!(tel.output_tokens, 600);
        assert_eq!(tel.model_detected.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(tel.sirius_invocations, 1);
    }
}
