use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn sirius_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sirius"))
}

fn go_helper_bin() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("go-helper")
        .join("sirius-go-helper")
}

fn temp_workspace(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("sirius_it_{label}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_sirius(root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(sirius_bin());
    cmd.arg("--root").arg(root).args(args);
    // Use an empty operator config even when the developer has installed preview
    // adapters. Unsetting the variable alone would fall back to the user's config.
    cmd.env(
        "SIRIUS_ADAPTERS_CONFIG",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
    )
    .env_remove("SIRIUS_TRUST_WORKSPACE_ADAPTERS");
    let helper = go_helper_bin();
    if helper.is_file() {
        cmd.env("SIRIUS_GO_HELPER", helper);
    }
    cmd.output().expect("execute sirius binary")
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, content).unwrap();
}

#[test]
fn qualified_rust_lookup_resolves_a_renamed_export_from_a_custom_library_root() {
    if !Command::new("rust-analyzer")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        return;
    }
    let ws = temp_workspace("rust_qualified_lookup");
    let socket = ws.join("ra.sock");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"package-name\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\nname = \"actual_api\"\npath = \"api/root.rs\"\n",
    );
    let lib = "mod implementation;\npub use implementation::Worker as Runner;\npub fn invoke() { Runner.work(); }\n";
    write_file(&ws, "api/root.rs", lib);
    write_file(
        &ws,
        "api/implementation.rs",
        "pub struct Worker;\nimpl Worker {\n    pub fn work(&self) {}\n}\n",
    );
    let call = |args: &[&str]| {
        Command::new(sirius_bin())
            .args(args)
            .arg("--root")
            .arg(&ws)
            .env("SIRIUS_DAEMON_SOCK", &socket)
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap()
    };
    let impact = |query| {
        let out = call(&["impact", query, "--lang", "rust", "--strict-provenance"]);
        assert!(
            out.status.success(),
            "{query}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let json: Value = serde_json::from_slice(&out.stdout).unwrap();
        json
    };
    let named = impact("actual_api::Runner::work");
    let anchor = impact("api/implementation.rs:3");
    assert_eq!(named["target"]["name"], "Worker::work");
    assert_eq!(named["references"], anchor["references"]);
    assert_eq!(named["total_references"], 1);
    assert_eq!(named["references"][0]["file"], "api/root.rs");
    assert_eq!(named["references"][0]["line"], 3);
    assert_eq!(fs::read_to_string(ws.join("api/root.rs")).unwrap(), lib);
    let out = call(&["impact", "actual_api::Runner::missing", "--lang", "rust"]);
    assert!(!out.status.success());
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["code"], "symbol_not_found");
    assert!(call(&["daemon", "stop"]).status.success());
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn rust_impact_rejects_unresolved_workspace_dependencies() {
    let ws = temp_workspace("rust_graph");
    let socket = ws.join("ra.sock");
    write_file(
        &ws,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n",
    );
    write_file(
        &ws,
        "a/Cargo.toml",
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "a/src/lib.rs",
        "pub fn target_fn() -> u32 { 1 }\npub fn unused_fn() -> u32 { 0 }\n",
    );
    let manifest = "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\na = { path = \"../a\" }\n";
    write_file(&ws, "b/Cargo.toml", manifest);
    write_file(
        &ws,
        "b/src/lib.rs",
        "pub fn caller() -> u32 { a::target_fn() + 1 }\n",
    );
    let call = |args: &[&str]| {
        Command::new(sirius_bin())
            .arg("--root")
            .arg(&ws)
            .args(args)
            .env("SIRIUS_DAEMON_SOCK", &socket)
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap()
    };

    let queries = ["target_fn", "a::target_fn"];
    let complete = call(&[
        "impact",
        queries[0],
        "--lang",
        "rust",
        "--strict-provenance",
    ]);
    assert!(
        complete.status.success(),
        "{}",
        String::from_utf8_lossy(&complete.stderr)
    );
    let complete: Value = serde_json::from_slice(&complete.stdout).unwrap();
    assert_eq!(complete["provenance"], "lsp_resolved");
    assert_eq!(complete["total_references"], 1);
    assert_eq!(complete["references"][0]["file"], "b/src/lib.rs");
    let empty = call(&["impact", "unused_fn", "--strict-provenance"]);
    assert!(
        empty.status.success(),
        "{}",
        String::from_utf8_lossy(&empty.stderr)
    );
    let empty: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(empty["provenance"], "lsp_resolved");
    assert_eq!(empty["total_references"], 0);

    write_file(
        &ws,
        "b/Cargo.toml",
        &format!("{manifest}zz-not-cached-crate-qq = \"1\"\n"),
    );
    for args in [
        vec![
            "impact",
            queries[0],
            "--lang",
            "rust",
            "--strict-provenance",
        ],
        vec![
            "impact",
            queries[1],
            "--lang",
            "rust",
            "--strict-provenance",
            "--no-daemon",
        ],
        vec![
            "explain",
            queries[0],
            "--lang",
            "rust",
            "--with-impact",
            "--strict-provenance",
        ],
    ] {
        let failed = call(&args);
        assert!(
            !failed.status.success(),
            "{}",
            String::from_utf8_lossy(&failed.stdout)
        );
        let error: Value = serde_json::from_slice(&failed.stderr).unwrap();
        assert_eq!(error["code"], "workspace_unresolved", "{error}");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .contains("zz-not-cached-crate-qq"));
    }
    let fallback = call(&["impact", "target_fn", "--lang", "rust"]);
    assert!(fallback.status.success());
    let fallback: Value = serde_json::from_slice(&fallback.stdout).unwrap();
    assert_eq!(fallback["provenance"], "ast_only");
    assert!(fallback["warnings"]
        .to_string()
        .contains("zz-not-cached-crate-qq"));

    write_file(&ws, "b/Cargo.toml", manifest);
    let restored = call(&[
        "impact",
        "target_fn",
        "--lang",
        "rust",
        "--strict-provenance",
    ]);
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    let restored: Value = serde_json::from_slice(&restored.stdout).unwrap();
    assert_eq!(restored["references"], complete["references"]);
    let _ = call(&["daemon", "stop"]);
    let _ = fs::remove_dir_all(ws);
}

#[test]
fn end_to_end_rust_check_patches_attached_sigs_and_snapshot_delta() {
    let ws = temp_workspace("rust_check_delta");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo_check\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        r#"pub struct Invoice {
    pub subtotal: f64,
}

pub fn apply_vat(inv: &Invoice, rate: f64) -> f64 {
    inv.subtotal * rate
}

pub fn broken_one() -> f64 {
    let unused_val = 123;
    let inv = Invoice { subtotal: 10.0 };
    apply_vat(inv, 0.2)
}

pub fn broken_two() -> i32 {
    "not_an_int"
}
"#,
    );

    // 1. First check: should fail with 2 errors, attach `apply_vat` / `broken_one`, and save snapshot.
    let out1 = run_sirius(&ws, &["check", "--offline"]);
    assert!(
        !out1.status.success(),
        "expected nonzero exit on compile errors"
    );
    let v1: Value = serde_json::from_slice(&out1.stdout).expect("valid JSON");
    assert_eq!(v1["ok"], false);
    assert!(v1["error_count"].as_u64().unwrap() >= 2);
    let snap1 = v1["snapshot_id"].as_str().unwrap().to_string();
    assert!(snap1.starts_with("SNAP-"));
    let artifact = v1["artifact_ref"].as_str().unwrap();
    assert!(
        ws.join(artifact).is_file(),
        "raw artifact file should exist"
    );
    let attached = v1["attached_signatures"].as_array().unwrap();
    assert!(
        !attached.is_empty(),
        "expected auto-attached enclosing/referenced signatures"
    );

    // 2. Fix `broken_one`, keep `broken_two` broken -> `--since <snap1>` should show resolved >= 1, persistent >= 1, new == 0.
    write_file(
        &ws,
        "src/lib.rs",
        r#"pub struct Invoice {
    pub subtotal: f64,
}

pub fn apply_vat(inv: &Invoice, rate: f64) -> f64 {
    inv.subtotal * rate
}

pub fn broken_one() -> f64 {
    let inv = Invoice { subtotal: 10.0 };
    apply_vat(&inv, 0.2)
}

pub fn broken_two() -> i32 {
    "not_an_int"
}
"#,
    );
    let out2 = run_sirius(&ws, &["check", "--offline", "--since", &snap1]);
    assert!(!out2.status.success());
    let v2: Value = serde_json::from_slice(&out2.stdout).expect("valid JSON");
    assert!(v2["delta"]["resolved_count"].as_u64().unwrap() >= 1);
    assert!(v2["delta"]["persistent_count"].as_u64().unwrap() >= 1);
    assert_eq!(v2["delta"]["new_count"].as_u64().unwrap(), 0);

    // 3. Fix `broken_two` -> check passes cleanly and emits a valid Develish tool receipt.
    write_file(
        &ws,
        "src/lib.rs",
        r#"pub struct Invoice {
    pub subtotal: f64,
}

pub fn apply_vat(inv: &Invoice, rate: f64) -> f64 {
    inv.subtotal * rate
}

pub fn broken_one() -> f64 {
    let inv = Invoice { subtotal: 10.0 };
    apply_vat(&inv, 0.2)
}

pub fn broken_two() -> i32 {
    42
}
"#,
    );
    let out3 = run_sirius(
        &ws,
        &["check", "--offline", "--format", "develish-tool-result"],
    );
    assert!(out3.status.success(), "expected passing check");
    let v3: Value = serde_json::from_slice(&out3.stdout).expect("valid JSON");
    assert_eq!(v3["tool"], "sirius check");
    assert_eq!(v3["outcome"], "pass");
    assert_eq!(v3["fingerprint"], "SNAP-clean");

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_go_cross_package_impact_and_check_delta() {
    let ws = temp_workspace("go_cross_pkg");
    write_file(&ws, "go.mod", "module example.com/billing\n\ngo 1.22\n");
    write_file(
        &ws,
        "pkg/tax/tax.go",
        "package tax\n\n// ComputeVAT returns VAT for an amount.\nfunc ComputeVAT(amount float64) float64 {\n\treturn amount * 0.2\n}\n",
    );
    write_file(
        &ws,
        "pkg/invoice/invoice.go",
        "package invoice\n\nimport \"example.com/billing/pkg/tax\"\n\nfunc Total(sub float64) float64 {\n\treturn sub + tax.ComputeVAT(sub)\n}\n",
    );
    write_file(
        &ws,
        "pkg/invoice/invoice_test.go",
        "package invoice_test\n\nimport (\n\t\"testing\"\n\t\"example.com/billing/pkg/invoice\"\n)\n\nfunc TestTotal(t *testing.T) {\n\tif invoice.Total(100) != 120 {\n\t\tt.Fatal(\"wrong\")\n\t}\n}\n",
    );

    // 1. Cross-package compiler_verified Go impact.
    let imp = run_sirius(&ws, &["impact", "ComputeVAT", "--strict-provenance"]);
    assert!(
        imp.status.success(),
        "impact failed: {}",
        String::from_utf8_lossy(&imp.stderr)
    );
    let iv: Value = serde_json::from_slice(&imp.stdout).expect("valid JSON");
    assert_eq!(iv["provenance"], "compiler_verified");
    assert_eq!(iv["total_references"], 1);
    assert_eq!(iv["references"][0]["file"], "pkg/invoice/invoice.go");
    assert_eq!(iv["references"][0]["enclosing_symbol"], "Total");

    // 2. Introduce a Go type error, run check, then fix and verify delta.
    write_file(
        &ws,
        "pkg/invoice/invoice.go",
        "package invoice\n\nimport \"example.com/billing/pkg/tax\"\n\nfunc Total(sub float64) float64 {\n\treturn sub + tax.ComputeVAT(\"bad\")\n}\n",
    );
    let c1 = run_sirius(&ws, &["check", "--lang", "go"]);
    assert!(!c1.status.success());
    let cv1: Value = serde_json::from_slice(&c1.stdout).expect("valid JSON");
    assert!(cv1["error_count"].as_u64().unwrap() >= 1);
    let snap1 = cv1["snapshot_id"].as_str().unwrap().to_string();

    write_file(
        &ws,
        "pkg/invoice/invoice.go",
        "package invoice\n\nimport \"example.com/billing/pkg/tax\"\n\nfunc Total(sub float64) float64 {\n\treturn sub + tax.ComputeVAT(sub)\n}\n",
    );
    let c2 = run_sirius(&ws, &["check", "--lang", "go", "--since", &snap1]);
    assert!(c2.status.success());
    let cv2: Value = serde_json::from_slice(&c2.stdout).expect("valid JSON");
    assert_eq!(cv2["error_count"], 0);
    assert!(cv2["delta"]["resolved_count"].as_u64().unwrap() >= 1);

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_trust_diff_separates_added_from_existing_hazards() {
    let ws = temp_workspace("trust_diff");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"trust_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn legacy() -> i32 {\n    Some(1).unwrap()\n}\n",
    );
    write_file(&ws, "go.mod", "module example.com/trustdemo\n\ngo 1.22\n");
    write_file(
        &ws,
        "main.go",
        "package main\n\nimport \"os\"\n\nfunc legacyRead() ([]byte, error) {\n\treturn os.ReadFile(\"a.txt\")\n}\n",
    );

    // Initialize git repo and commit baseline hazards.
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&ws)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Test"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "baseline"]);

    // On clean tree, `trust --diff` must report added=0 while still tracking existing baseline.
    let clean = run_sirius(&ws, &["trust", "--diff"]);
    assert!(clean.status.success());
    let cv: Value = serde_json::from_slice(&clean.stdout).expect("valid JSON");
    assert_eq!(cv["added_count"], 0);
    assert!(cv["existing_count"].as_u64().unwrap() >= 2);
    assert_eq!(cv["findings"].as_array().unwrap().len(), 0);

    // Add 1 new Rust `unsafe` block and 1 new Go `panic()` call.
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn legacy() -> i32 {\n    Some(1).unwrap()\n}\n\npub fn added_unsafe(p: *const i32) -> i32 {\n    unsafe { *p }\n}\n",
    );
    write_file(
        &ws,
        "main.go",
        "package main\n\nimport \"os\"\n\nfunc legacyRead() ([]byte, error) {\n\treturn os.ReadFile(\"a.txt\")\n}\n\nfunc addedPanic() {\n\tpanic(\"boom\")\n}\n",
    );

    let diff = run_sirius(&ws, &["trust", "--diff"]);
    assert!(diff.status.success());
    let dv: Value = serde_json::from_slice(&diff.stdout).expect("valid JSON");
    assert_eq!(dv["added_count"], 2);
    assert!(dv["existing_count"].as_u64().unwrap() >= 2);
    let findings = dv["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 2);
    assert!(findings.iter().all(|f| f["diff_scope"] == "added"));

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_holes_profile_and_test_affected_rust_and_go() {
    let ws = temp_workspace("phase2_holes_test_profile");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"p2demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        r#"pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

pub fn pending(x: u64) -> String {
    let _tmp: usize = todo!("compute_len");
    unimplemented!("format_result")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_numbers() {
        assert_eq!(add(2, 3), 5);
    }
}
"#,
    );
    write_file(&ws, "go.mod", "module example.com/p2demo\n\ngo 1.22\n");
    write_file(
        &ws,
        "calc.go",
        "package p2demo\n\nfunc Sub(a, b int) int {\n\treturn a - b\n}\n\nfunc Pending(n int) (int, error) {\n\t// sirius:hole validate_n\n\tpanic(\"todo: implement_pending\")\n}\n",
    );
    write_file(
        &ws,
        "calc_test.go",
        "package p2demo\n\nimport \"testing\"\n\nfunc TestSub(t *testing.T) {\n\tif Sub(5, 2) != 3 {\n\t\tt.Fatal(\"bad\")\n\t}\n}\n",
    );

    // 1. `sirius holes` across both Rust and Go.
    let holes_out = run_sirius(&ws, &["holes"]);
    assert!(
        holes_out.status.success(),
        "holes failed: {}",
        String::from_utf8_lossy(&holes_out.stderr)
    );
    let hv: Value = serde_json::from_slice(&holes_out.stdout).expect("valid JSON");
    assert_eq!(hv["total_holes"].as_u64().unwrap(), 4);

    // 2. `sirius test` across both Rust and Go + Develish receipt.
    let test_out = run_sirius(
        &ws,
        &["test", "--offline", "--format", "develish-tool-result"],
    );
    assert!(
        test_out.status.success(),
        "test failed: {}",
        String::from_utf8_lossy(&test_out.stderr)
    );
    let tv: Value = serde_json::from_slice(&test_out.stdout).expect("valid JSON");
    assert_eq!(tv["tool"], "sirius test");
    assert_eq!(tv["outcome"], "pass");
    assert!(!tv["summary"].as_str().unwrap_or("").is_empty());
    assert_eq!(tv["diagnostics"][0]["passed"].as_u64().unwrap(), 2);

    // 3. `sirius profile init` creates `.sirius.toml`, then `sirius profile check` runs cleanly.
    let prof_init = run_sirius(&ws, &["profile", "init"]);
    assert!(prof_init.status.success());
    assert!(ws.join(".sirius.toml").is_file());

    let prof_check = run_sirius(&ws, &["profile", "check", "--offline"]);
    assert!(
        prof_check.status.success(),
        "profile check failed: {}",
        String::from_utf8_lossy(&prof_check.stdout)
    );
    let pv: Value = serde_json::from_slice(&prof_check.stdout).expect("valid JSON");
    assert_eq!(pv["ok"], true);
    assert_eq!(pv["violation_count"], 0);

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_sirius_toml_toggles_and_explain_with_impact() {
    let ws = temp_workspace("config_and_explain_impact");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"cfgdemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn risky() -> i32 {\n    Some(7).unwrap()\n}\n",
    );
    write_file(&ws, "go.mod", "module example.com/cfgdemo\n\ngo 1.22\n");
    write_file(
        &ws,
        "pkg/tax/tax.go",
        "package tax\n\nvar loaded bool\n\nfunc init() {\n\tloaded = true\n}\n\n// ComputeVAT returns VAT for an amount.\nfunc ComputeVAT(amount float64) float64 {\n\treturn amount * 0.2\n}\n",
    );
    write_file(
        &ws,
        "pkg/invoice/invoice.go",
        "package invoice\n\nimport \"example.com/cfgdemo/pkg/tax\"\n\nfunc Total(sub float64) float64 {\n\treturn sub + tax.ComputeVAT(sub)\n}\n",
    );

    // 1. Default strict profile must fail on both Rust `.unwrap()` and Go `func init()`.
    let strict_out = run_sirius(&ws, &["profile", "check", "--offline"]);
    assert!(!strict_out.status.success());
    let sv: Value = serde_json::from_slice(&strict_out.stdout).expect("valid JSON");
    assert_eq!(sv["ok"], false);
    assert!(sv["violation_count"].as_u64().unwrap() >= 2);

    // 2. `.sirius.toml` toggling off both rules makes `profile check` pass.
    write_file(
        &ws,
        ".sirius.toml",
        "[profile]\ncanonical_format = true\n\n[profile.rust]\nforbid_unwrap_in_non_test = false\nforbid_expect_in_non_test = true\nforbid_wildcard_imports = true\n\n[profile.go]\nrace_detector_in_tests = true\nforbid_init_side_effects = false\nforbid_ignored_call_results = true\n",
    );
    let relaxed_out = run_sirius(&ws, &["profile", "check", "--offline"]);
    assert!(
        relaxed_out.status.success(),
        "relaxed profile check failed: {}",
        String::from_utf8_lossy(&relaxed_out.stdout)
    );
    let rv: Value = serde_json::from_slice(&relaxed_out.stdout).expect("valid JSON");
    assert_eq!(rv["ok"], true);
    assert_eq!(rv["violation_count"], 0);

    // 3. `explain --with-impact --strict-provenance` combines symbol explanation + compiler-verified callers.
    let exp_out = run_sirius(
        &ws,
        &[
            "explain",
            "ComputeVAT",
            "--with-impact",
            "--strict-provenance",
        ],
    );
    assert!(
        exp_out.status.success(),
        "explain --with-impact failed: {}",
        String::from_utf8_lossy(&exp_out.stderr)
    );
    let ev: Value = serde_json::from_slice(&exp_out.stdout).expect("valid JSON");
    assert_eq!(ev["ok"], true);
    assert_eq!(ev["matches"][0]["name"], "ComputeVAT");
    assert_eq!(
        ev["matches"][0]["reference_provenance"],
        "compiler_verified"
    );
    assert_eq!(ev["impact"]["provenance"], "compiler_verified");
    assert_eq!(ev["impact"]["total_references"], 1);
    assert_eq!(
        ev["impact"]["references"][0]["file"],
        "pkg/invoice/invoice.go"
    );

    // 4. Malformed `.sirius.toml` fails closed in both `profile check` and `doctor`.
    write_file(&ws, ".sirius.toml", "[profile]\nunknown_flag = true\n");
    let bad_prof = run_sirius(&ws, &["profile", "check", "--offline"]);
    assert!(!bad_prof.status.success());
    let bad_doc = run_sirius(&ws, &["doctor"]);
    assert!(!bad_doc.status.success());

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_review_markdown_base_diff_and_agent_connect() {
    let ws = temp_workspace("review_and_agent_connect");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"revdemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn safe_add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    );

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&ws)
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {:?} failed", args);
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Test"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "base"]);

    // Commit a branch change with an unsafe block + todo! hole so `--base HEAD~1` picks it up!
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn safe_add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn risky(p: *const i32) -> i32 {\n    let _v = unsafe { *p };\n    todo!(\"finish\")\n}\n",
    );
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "pr-change"]);

    // 1. `sirius review --base HEAD~1 --format markdown` succeeds by default (profile is clean) and reports 1 new hazard + 1 hole.
    let rev_md = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--base",
            "HEAD~1",
            "--format",
            "markdown",
        ],
    );
    assert!(
        rev_md.status.success(),
        "review markdown failed: {}",
        String::from_utf8_lossy(&rev_md.stderr)
    );
    let md = String::from_utf8_lossy(&rev_md.stdout);
    assert!(
        md.contains("## Sirius Review — **ADVISORY — 2 new hazards**"),
        "expected ADVISORY header when ungated review has hazards, got:\n{md}"
    );
    assert!(md.contains("`unsafe`"));
    assert!(md.contains("Open Typed Holes"));

    // 2. `--fail-on-hazards` fails closed on the newly added unsafe block.
    let rev_strict = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--base",
            "HEAD~1",
            "--fail-on-hazards",
        ],
    );
    assert!(!rev_strict.status.success());
    let rv: Value = serde_json::from_slice(&rev_strict.stdout).expect("valid JSON");
    assert_eq!(rv["ok"], false);
    assert_eq!(rv["added_hazard_count"], 2);
    assert_eq!(rv["hazards_by_category"]["unsafe"], 1);
    assert_eq!(rv["hole_count"], 1);

    // 3. `agent-connect` -> `agent-status` -> `agent-disconnect` against an isolated config file.
    let cfg = ws.join("mock-claude.json");
    let ac = run_sirius(
        &ws,
        &["agent-connect", "claude", "--config", cfg.to_str().unwrap()],
    );
    assert!(ac.status.success());
    let st = run_sirius(
        &ws,
        &["agent-status", "claude", "--config", cfg.to_str().unwrap()],
    );
    assert!(st.status.success());
    let sv: Value = serde_json::from_slice(&st.stdout).expect("valid JSON");
    assert_eq!(sv["hosts"][0]["connected"], true);

    let disc = run_sirius(
        &ws,
        &[
            "agent-disconnect",
            "claude",
            "--config",
            cfg.to_str().unwrap(),
        ],
    );
    assert!(disc.status.success());

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_session_unchanged_elision_partial_delta_and_auto_since() {
    let ws = temp_workspace("session_deltas");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"sessdemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        r#"/// Computes alpha value over two integers.
pub fn alpha(a: i32, b: i32) -> i32 { a + b }
/// Computes beta value over an unsigned integer.
pub fn beta(x: u64) -> u64 { x * 2 }
/// Formats gamma string with prefix.
pub fn gamma(s: &str) -> String { format!("g:{s}") }
/// Computes delta slice length.
pub fn delta(buf: &[u8]) -> usize { buf.len() }
/// Checks epsilon boolean flag.
pub fn epsilon(flag: bool) -> Result<(), String> { if flag { Ok(()) } else { Err("bad".into()) } }
pub fn broken_one() -> i32 { "oops" }
pub fn broken_two() -> u64 { "still_bad" }
"#,
    );

    let sid = format!("it-sess-{}", std::process::id());

    // 1. Turn 1 `sigs`: full payload.
    let s1 = run_sirius(&ws, &["--session", &sid, "sigs"]);
    assert!(s1.status.success());
    let v1: Value = serde_json::from_slice(&s1.stdout).expect("valid JSON");
    assert_eq!(v1["shown_symbols"].as_u64().unwrap(), 7);

    // 2. Turn 2 `sigs` (no file edits): compact unchanged envelope!
    let s2 = run_sirius(&ws, &["--session", &sid, "sigs"]);
    assert!(s2.status.success());
    let v2: Value = serde_json::from_slice(&s2.stdout).expect("valid JSON");
    assert_eq!(v2["unchanged"], true);
    assert!(
        s2.stdout.len() < s1.stdout.len() / 3,
        "unchanged envelope should be far smaller than full payload"
    );

    // 3. Turn 3: edit ONLY `beta` signature -> `sigs` emits compact partial delta!
    write_file(
        &ws,
        "src/lib.rs",
        r#"/// Computes alpha value over two integers.
pub fn alpha(a: i32, b: i32) -> i32 { a + b }
/// Computes beta value over an unsigned integer.
pub fn beta(x: u64, scale: u64) -> u64 { x * scale }
/// Formats gamma string with prefix.
pub fn gamma(s: &str) -> String { format!("g:{s}") }
/// Computes delta slice length.
pub fn delta(buf: &[u8]) -> usize { buf.len() }
/// Checks epsilon boolean flag.
pub fn epsilon(flag: bool) -> Result<(), String> { if flag { Ok(()) } else { Err("bad".into()) } }
pub fn broken_one() -> i32 { "oops" }
pub fn broken_two() -> u64 { "still_bad" }
"#,
    );
    let s3 = run_sirius(&ws, &["--session", &sid, "sigs"]);
    assert!(s3.status.success());
    let v3: Value = serde_json::from_slice(&s3.stdout).expect("valid JSON");
    assert_eq!(v3["session_delta"], true);
    assert_eq!(v3["unchanged_count"], 6);
    assert_eq!(v3["added_or_changed"].as_array().unwrap().len(), 1);
    assert_eq!(v3["added_or_changed"][0]["name"], "beta");

    // 4. `--fresh` forces full output again.
    let s4 = run_sirius(&ws, &["--session", &sid, "--fresh", "sigs"]);
    assert!(s4.status.success());
    let v4: Value = serde_json::from_slice(&s4.stdout).expect("valid JSON");
    assert_eq!(v4["shown_symbols"].as_u64().unwrap(), 7);

    // 5. Auto-chained `check --since` across turns without passing `--since`!
    let c1 = run_sirius(&ws, &["--session", &sid, "check", "--offline"]);
    assert!(!c1.status.success());
    let cv1: Value = serde_json::from_slice(&c1.stdout).expect("valid JSON");
    assert!(cv1["delta"].is_null());
    assert!(cv1["error_count"].as_u64().unwrap() >= 2);

    // Fix `broken_one`, keep `broken_two` broken -> Turn 2 `check` auto-attaches delta!
    write_file(
        &ws,
        "src/lib.rs",
        r#"/// Computes alpha value over two integers.
pub fn alpha(a: i32, b: i32) -> i32 { a + b }
/// Computes beta value over an unsigned integer.
pub fn beta(x: u64, scale: u64) -> u64 { x * scale }
/// Formats gamma string with prefix.
pub fn gamma(s: &str) -> String { format!("g:{s}") }
/// Computes delta slice length.
pub fn delta(buf: &[u8]) -> usize { buf.len() }
/// Checks epsilon boolean flag.
pub fn epsilon(flag: bool) -> Result<(), String> { if flag { Ok(()) } else { Err("bad".into()) } }
pub fn broken_one() -> i32 { 7 }
pub fn broken_two() -> u64 { "still_bad" }
"#,
    );
    let c2 = run_sirius(&ws, &["--session", &sid, "check", "--offline"]);
    assert!(!c2.status.success());
    let cv2: Value = serde_json::from_slice(&c2.stdout).expect("valid JSON");
    assert!(cv2["delta"]["resolved_count"].as_u64().unwrap() >= 1);
    assert!(cv2["delta"]["persistent_count"].as_u64().unwrap() >= 1);
    assert_eq!(cv2["delta"]["new_count"].as_u64().unwrap(), 0);

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_warm_daemon_reflects_caller_edits_on_turn2() {
    let ws = temp_workspace("warm_daemon_turn2");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"daemondemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/helper.rs",
        "pub fn compute_score(x: i32) -> i32 {\n    x * 10\n}\n",
    );
    write_file(
        &ws,
        "src/caller_a.rs",
        "use crate::helper::compute_score;\n\npub fn run_a() -> i32 {\n    compute_score(3)\n}\n",
    );
    write_file(
        &ws,
        "src/caller_b.rs",
        "pub fn run_b() -> i32 {\n    42\n}\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub mod caller_a;\npub mod caller_b;\npub mod helper;\n",
    );

    // Turn 1: auto-starts warm daemon and finds 1 call site in caller_a.rs (plus use import).
    let i1 = run_sirius(&ws, &["impact", "compute_score", "--strict-provenance"]);
    assert!(
        i1.status.success(),
        "Turn 1 impact failed: {}",
        String::from_utf8_lossy(&i1.stderr)
    );
    let v1: Value = serde_json::from_slice(&i1.stdout).expect("valid JSON");
    assert_eq!(v1["provenance"], "lsp_resolved");
    let files1: Vec<String> = v1["affected_files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect();
    assert!(files1.contains(&"src/caller_a.rs".to_string()));
    assert!(!files1.contains(&"src/caller_b.rs".to_string()));

    // Verify warm daemon is indeed running.
    let st = run_sirius(&ws, &["daemon", "status"]);
    let sv: Value = serde_json::from_slice(&st.stdout).expect("valid JSON");
    assert_eq!(sv["running"], true);

    // Turn 2: edit caller_b.rs ONLY (do NOT touch src/helper.rs!) to add a new call to compute_score.
    write_file(
        &ws,
        "src/caller_b.rs",
        "use crate::helper::compute_score;\n\npub fn run_b() -> i32 {\n    compute_score(9)\n}\n",
    );

    // Query impact again via the warm daemon -> must reflect caller_b.rs immediately!
    let i2 = run_sirius(&ws, &["impact", "compute_score", "--strict-provenance"]);
    assert!(
        i2.status.success(),
        "Turn 2 impact failed: {}",
        String::from_utf8_lossy(&i2.stderr)
    );
    let v2: Value = serde_json::from_slice(&i2.stdout).expect("valid JSON");
    assert_eq!(v2["provenance"], "lsp_resolved");
    let files2: Vec<String> = v2["affected_files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect();
    assert!(
        files2.contains(&"src/caller_b.rs".to_string()),
        "expected warm daemon to see newly edited src/caller_b.rs, got {files2:?}"
    );

    let _ = run_sirius(&ws, &["daemon", "stop"]);
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_parallel_swarm_cold_daemon_dedup_and_multiplex() {
    let ws = temp_workspace("swarm_parallel_daemon");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"swarmdemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/core_ops.rs",
        "pub fn alpha_op(x: i32) -> i32 {\n    x + 1\n}\n\npub fn beta_op(x: i32) -> i32 {\n    x * 2\n}\n",
    );
    write_file(
        &ws,
        "src/caller_one.rs",
        "use crate::core_ops::{alpha_op, beta_op};\n\npub fn use_one(v: i32) -> i32 {\n    alpha_op(v) + beta_op(v)\n}\n",
    );
    write_file(
        &ws,
        "src/caller_two.rs",
        "use crate::core_ops::alpha_op;\n\npub fn use_two(v: i32) -> i32 {\n    alpha_op(v + 3)\n}\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub mod caller_one;\npub mod caller_two;\npub mod core_ops;\n",
    );

    let sock_path = ws.join("isolated-broker.sock");
    let sock_str = sock_path.display().to_string();

    // Launch 4 parallel workers against a completely COLD singleton broker socket!
    let queries = ["alpha_op", "beta_op", "alpha_op", "beta_op"];
    let mut handles = Vec::new();
    for sym in queries {
        let ws_clone = ws.clone();
        let sock_clone = sock_str.clone();
        let sym_str = sym.to_string();
        handles.push(std::thread::spawn(move || {
            Command::new(sirius_bin())
                .env("SIRIUS_DAEMON_SOCK", &sock_clone)
                .args([
                    "--root",
                    &ws_clone.display().to_string(),
                    "impact",
                    &sym_str,
                    "--strict-provenance",
                ])
                .output()
                .expect("spawn parallel sirius impact")
        }));
    }

    for (idx, h) in handles.into_iter().enumerate() {
        let out = h.join().expect("join parallel worker");
        assert!(
            out.status.success(),
            "parallel worker {idx} failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
        assert_eq!(val["provenance"], "lsp_resolved");
        assert!(
            val["file_sha256"]
                .as_str()
                .map(|s| s.len() == 12 && s.chars().all(|c| c.is_ascii_hexdigit()))
                .unwrap_or(false),
            "expected 12-hex file_sha256 anchor, got {}",
            val["file_sha256"]
        );
        let expected_min_refs = if queries[idx] == "alpha_op" { 2 } else { 1 };
        assert!(
            val["total_references"].as_u64().unwrap_or(0) >= expected_min_refs,
            "worker {idx} ({}) expected >= {expected_min_refs} refs, got {}",
            queries[idx],
            val["total_references"]
        );
    }

    // Verify a SINGLE singleton broker daemon is running and serving this workspace.
    let status_out = Command::new(sirius_bin())
        .env("SIRIUS_DAEMON_SOCK", &sock_str)
        .args(["--root", &ws.display().to_string(), "daemon", "status"])
        .output()
        .expect("daemon status");
    assert!(status_out.status.success());
    let sv: Value = serde_json::from_slice(&status_out.stdout).expect("valid status JSON");
    assert_eq!(sv["running"], true);
    assert!(
        sv["pid"].as_u64().is_some(),
        "expected broker pid in status"
    );
    assert_eq!(sv["active_workspaces"].as_array().map(Vec::len), Some(1));

    let _ = Command::new(sirius_bin())
        .env("SIRIUS_DAEMON_SOCK", &sock_str)
        .args(["--root", &ws.display().to_string(), "daemon", "stop"])
        .output();
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_lane_scope_isolates_check_profile_and_review() {
    let ws = temp_workspace("lane_scope_isolation");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"lanedemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub mod lane_a;\npub mod lane_b;\n");
    write_file(
        &ws,
        "src/lane_a/mod.rs",
        "pub fn clean_add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    );
    write_file(
        &ws,
        "src/lane_b/mod.rs",
        "pub fn clean_mul(a: i32, b: i32) -> i32 {\n    a * b\n}\n",
    );

    // Initialize clean Git baseline.
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&ws)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "baseline"]);

    // Worker B introduces hazards, unwrap profile violation, and a typed hole in lane_b ONLY.
    write_file(
        &ws,
        "src/lane_b/mod.rs",
        r#"pub fn risky_mul(x: Option<i32>) -> i32 {
    let val = x.unwrap();
    let _raw = unsafe { std::mem::transmute::<i32, u32>(val) };
    todo!("finish lane b")
}
"#,
    );

    // Worker A reviews ONLY its own lane (`--scope src/lane_a`): must be completely clean!
    let rev_a = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--scope",
            "src/lane_a",
            "--fail-on-hazards",
            "--fail-on-holes",
        ],
    );
    assert!(
        rev_a.status.success(),
        "lane_a review should pass cleanly: stdout={} stderr={}",
        String::from_utf8_lossy(&rev_a.stdout),
        String::from_utf8_lossy(&rev_a.stderr)
    );
    let va: Value = serde_json::from_slice(&rev_a.stdout).expect("valid lane_a review JSON");
    assert_eq!(va["ok"], true);
    assert_eq!(va["added_hazard_count"], 0);
    assert_eq!(va["profile_violation_count"], 0);
    assert_eq!(va["hole_count"], 0);

    // Worker B reviews its lane (`--scope src/lane_b`): must see its hazards, unwrap, and hole!
    let rev_b = run_sirius(&ws, &["review", "--offline", "--scope", "src/lane_b"]);
    assert!(
        !rev_b.status.success(),
        "lane_b review should fail due to profile violation"
    );
    let vb: Value = serde_json::from_slice(&rev_b.stdout).expect("valid lane_b review JSON");
    assert!(vb["added_hazard_count"].as_u64().unwrap_or(0) >= 1);
    assert!(vb["profile_violation_count"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(vb["hole_count"].as_u64().unwrap_or(0), 1);

    // `sirius profile check --offline --scope src/lane_a` also passes cleanly.
    let prof_a = run_sirius(
        &ws,
        &["profile", "check", "--offline", "--scope", "src/lane_a"],
    );
    assert!(prof_a.status.success());

    // Introduce a compile error in lane_b and confirm `check --scope src/lane_a` stays isolated.
    write_file(
        &ws,
        "src/lane_b/mod.rs",
        "pub fn broken_b() -> i32 {\n    \"wrong_type\"\n}\n",
    );
    let chk_a = run_sirius(&ws, &["check", "--offline", "--scope", "src/lane_a"]);
    assert!(
        chk_a.status.success(),
        "lane_a check should ignore lane_b compile error: stdout={}",
        String::from_utf8_lossy(&chk_a.stdout)
    );
    let chk_b = run_sirius(&ws, &["check", "--offline", "--scope", "src/lane_b"]);
    assert!(!chk_b.status.success());
    let cbv: Value = serde_json::from_slice(&chk_b.stdout).expect("valid check JSON");
    assert!(cbv["error_count"].as_u64().unwrap_or(0) >= 1);

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_external_python_adapter_conformance_and_queries() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let py_adapter = repo_root.join("examples").join("sirius-adapter-python");
    assert!(
        py_adapter.is_file(),
        "expected starter adapter at {}",
        py_adapter.display()
    );

    // 1. Conformance verifier passes against the Python reference adapter.
    let conf_out = Command::new(sirius_bin())
        .args([
            "--root",
            &repo_root.display().to_string(),
            "adapter-test",
            &py_adapter.display().to_string(),
        ])
        .output()
        .expect("sirius adapter-test");
    assert!(
        conf_out.status.success(),
        "adapter-test failed: stdout={} stderr={}",
        String::from_utf8_lossy(&conf_out.stdout),
        String::from_utf8_lossy(&conf_out.stderr)
    );
    let cv: Value = serde_json::from_slice(&conf_out.stdout).expect("valid conformance JSON");
    assert_eq!(cv["ok"], true);
    assert_eq!(cv["language"], "python");
    assert_eq!(cv["protocol"], "sirius.adapter.v1");

    // 2. End-to-end workspace registered via `.sirius.toml` `[adapters.python]`.
    let ws = temp_workspace("external_python_adapter");
    write_file(
        &ws,
        ".sirius.toml",
        &format!(
            "[adapters.python]\ncommand = \"{}\"\n",
            py_adapter.display()
        ),
    );
    write_file(
        &ws,
        "app/service.py",
        r#"import subprocess

class ScoreEngine:
    """Computes scores for agents."""

    def evaluate(self, payload: str) -> int:
        """Evaluate incoming payload."""
        val = eval(payload)
        subprocess.run(["echo", str(val)])
        raise NotImplementedError("wire scorer")

def helper_top(x: int) -> int:
    return x + 1
"#,
    );

    // Without explicit operator opt-in, workspace `.sirius.toml` adapters remain inert!
    let untrusted_sigs = run_sirius(&ws, &["sigs", "--lang", "python"]);
    assert!(
        !untrusted_sigs.status.success(),
        "workspace .sirius.toml adapter should fail closed without --trust-workspace-adapters"
    );

    let sigs_out = run_sirius(
        &ws,
        &["--trust-workspace-adapters", "sigs", "--lang", "python"],
    );
    assert!(
        sigs_out.status.success(),
        "python sigs failed: {}",
        String::from_utf8_lossy(&sigs_out.stderr)
    );
    let sv: Value = serde_json::from_slice(&sigs_out.stdout).expect("valid python sigs JSON");
    assert_eq!(sv["total_symbols"].as_u64().unwrap_or(0), 3);
    assert_eq!(sv["languages"][0], "python");

    let explain_out = run_sirius(
        &ws,
        &[
            "--trust-workspace-adapters",
            "explain",
            "ScoreEngine",
            "--lang",
            "python",
        ],
    );
    assert!(explain_out.status.success());
    let ev: Value = serde_json::from_slice(&explain_out.stdout).expect("valid python explain JSON");
    assert!(ev["shown_matches"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(ev["matches"][0]["name"], "ScoreEngine");
    assert!(
        ev["matches"][0]["file_sha256"]
            .as_str()
            .map(|s| s.len() == 12)
            .unwrap_or(false),
        "expected file_sha256 on explain match"
    );
    let members: Vec<&str> = ev["matches"][0]["members"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        members.iter().any(|m| m.contains("evaluate")),
        "expected evaluate method in ScoreEngine members, got {members:?}"
    );

    let trust_out = run_sirius(
        &ws,
        &["--trust-workspace-adapters", "trust", "--lang", "python"],
    );
    assert!(trust_out.status.success());
    let tv: Value = serde_json::from_slice(&trust_out.stdout).expect("valid python trust JSON");
    assert!(
        tv["shown_findings"].as_u64().unwrap_or(0) >= 2,
        "expected eval + subprocess findings, got {tv}"
    );

    let holes_out = run_sirius(
        &ws,
        &["--trust-workspace-adapters", "holes", "--lang", "python"],
    );
    assert!(holes_out.status.success());
    let hv: Value = serde_json::from_slice(&holes_out.stdout).expect("valid python holes JSON");
    assert_eq!(hv["total_holes"].as_u64().unwrap_or(0), 1);
    assert_eq!(hv["holes"][0]["kind"], "not_implemented_error");

    let rev_out = run_sirius(
        &ws,
        &[
            "--trust-workspace-adapters",
            "review",
            "--lang",
            "python",
            "--format",
            "markdown",
        ],
    );
    assert!(rev_out.status.success());
    let md = String::from_utf8_lossy(&rev_out.stdout);
    assert!(md.contains("## Sirius Review"));
    assert!(md.contains("not_implemented_error"));

    // Operations the adapter does not advertise (check/test/profile) fail closed when
    // explicitly requested instead of reporting a false-clean pass.
    for op in [
        vec!["check", "--lang", "python", "--offline"],
        vec!["test", "--lang", "python", "--offline"],
        vec!["profile", "check", "--lang", "python", "--offline"],
    ] {
        let mut args = vec!["--trust-workspace-adapters"];
        args.extend(op.iter().copied());
        let out = run_sirius(&ws, &args);
        assert!(
            !out.status.success(),
            "{op:?} must fail for an adapter without that capability: stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let err: Value = serde_json::from_slice(&out.stderr).expect("structured error JSON");
        assert_eq!(err["code"], "unsupported_operation", "{op:?}: {err}");
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_verification_fails_closed_on_broken_deps_and_unknown_lang() {
    let ws = temp_workspace("broken_dep_fail_closed");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"brokendep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nmissing_local = { path = \"./does-not-exist\" }\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn ok() -> i32 { 1 }\n");

    let chk = run_sirius(&ws, &["check", "--offline"]);
    assert!(
        !chk.status.success(),
        "check must fail closed on missing path dependency: stdout={}",
        String::from_utf8_lossy(&chk.stdout)
    );
    let cv: Value = serde_json::from_slice(&chk.stdout).expect("valid check JSON");
    assert_eq!(cv["ok"], false);
    assert_eq!(cv["status"], "invocation_failed");
    assert!(cv["error_count"].as_u64().unwrap_or(0) >= 1);
    assert!(
        cv["invocation_errors"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0)
            >= 1
    );
    assert_ne!(cv["snapshot_id"], "SNAP-clean");

    let prof = run_sirius(&ws, &["profile", "check", "--offline"]);
    assert!(
        !prof.status.success(),
        "profile check must fail closed when cargo clippy fails: stdout={}",
        String::from_utf8_lossy(&prof.stdout)
    );

    let rev = run_sirius(&ws, &["review", "--offline"]);
    assert!(
        !rev.status.success(),
        "review must fail closed when profile check fails"
    );

    let unknown_chk = run_sirius(&ws, &["check", "--lang", "nonexistent_lang_xyz"]);
    assert!(!unknown_chk.status.success());
    let unknown_err: Value =
        serde_json::from_slice(&unknown_chk.stderr).expect("structured error JSON");
    assert_eq!(unknown_err["code"], "adapter_unavailable");

    let unknown_rev = run_sirius(&ws, &["review", "--lang", "nonexistent_lang_xyz"]);
    assert!(!unknown_rev.status.success());

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_affected_tests_cover_reverse_deps_and_directory_scopes() {
    let git = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // 1. Go fixture: pkg/core imported by pkg/consumer; changing pkg/core breaks pkg/consumer test.
    let go_ws = temp_workspace("go_revdeps_affected");
    write_file(&go_ws, "go.mod", "module example.com/revdemo\n\ngo 1.22\n");
    write_file(
        &go_ws,
        "pkg/core/core.go",
        "package core\n\nfunc Magic() int { return 42 }\n",
    );
    write_file(
        &go_ws,
        "pkg/consumer/consumer.go",
        "package consumer\n\nimport \"example.com/revdemo/pkg/core\"\n\nfunc Double() int { return core.Magic() * 2 }\n",
    );
    write_file(
        &go_ws,
        "pkg/consumer/consumer_test.go",
        "package consumer\n\nimport \"testing\"\n\nfunc TestDouble(t *testing.T) {\n\tif got := Double(); got != 84 {\n\t\tt.Fatalf(\"want 84, got %d\", got)\n\t}\n}\n",
    );
    git(&go_ws, &["init", "-q"]);
    git(&go_ws, &["config", "user.email", "test@example.com"]);
    git(&go_ws, &["config", "user.name", "Test"]);
    git(&go_ws, &["add", "."]);
    git(&go_ws, &["commit", "-q", "-m", "baseline"]);

    // Break pkg/core ONLY (pkg/core itself has zero tests; pkg/consumer has the failing test).
    write_file(
        &go_ws,
        "pkg/core/core.go",
        "package core\n\nfunc Magic() int { return 99 }\n",
    );

    let aff = run_sirius(&go_ws, &["test", "--lang", "go", "--affected"]);
    assert!(
        !aff.status.success(),
        "affected Go test must catch downstream consumer failure: stdout={}",
        String::from_utf8_lossy(&aff.stdout)
    );
    let av: Value = serde_json::from_slice(&aff.stdout).expect("valid Go test JSON");
    assert_eq!(av["status"], "failed");
    assert!(av["failed"].as_u64().unwrap_or(0) >= 1);
    let targets: Vec<&str> = av["selected_targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        targets.iter().any(|t| t.contains("pkg/consumer")),
        "expected pkg/consumer in selected_targets, got {targets:?}"
    );

    // Directory scope naming `pkg/consumer` must resolve to the Go package and catch the failure!
    let scoped = run_sirius(&go_ws, &["test", "--lang", "go", "--scope", "pkg/consumer"]);
    assert!(!scoped.status.success());
    let sv: Value = serde_json::from_slice(&scoped.stdout).expect("valid scoped Go test JSON");
    assert_eq!(sv["status"], "failed");
    assert!(sv["failed"].as_u64().unwrap_or(0) >= 1);

    // Nonexistent explicit scope must fail closed with explicit `no_targets` status!
    let empty_scope = run_sirius(
        &go_ws,
        &["test", "--lang", "go", "--scope", "does_not_exist"],
    );
    assert!(!empty_scope.status.success());
    let ev: Value = serde_json::from_slice(&empty_scope.stdout).expect("valid JSON");
    assert_eq!(ev["status"], "no_targets");
    assert_eq!(ev["ok"], false);
    let _ = fs::remove_dir_all(&go_ws);

    // 2. Rust multi-crate workspace: crates/core_lib -> crates/app_bin.
    let rs_ws = temp_workspace("rust_revdeps_affected");
    write_file(
        &rs_ws,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/core_lib\", \"crates/app_bin\"]\n",
    );
    write_file(
        &rs_ws,
        "crates/core_lib/Cargo.toml",
        "[package]\nname = \"core_lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &rs_ws,
        "crates/core_lib/src/lib.rs",
        "pub fn magic() -> i32 {\n    42\n}\n",
    );
    write_file(
        &rs_ws,
        "crates/app_bin/Cargo.toml",
        "[package]\nname = \"app_bin\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ncore_lib = { path = \"../core_lib\" }\n",
    );
    write_file(
        &rs_ws,
        "crates/app_bin/src/lib.rs",
        "pub fn doubled() -> i32 {\n    core_lib::magic() * 2\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn checks_doubled() {\n        assert_eq!(super::doubled(), 84);\n    }\n}\n",
    );
    git(&rs_ws, &["init", "-q"]);
    git(&rs_ws, &["config", "user.email", "test@example.com"]);
    git(&rs_ws, &["config", "user.name", "Test"]);
    git(&rs_ws, &["add", "."]);
    git(&rs_ws, &["commit", "-q", "-m", "baseline"]);

    // Modify core_lib ONLY; app_bin's test must be selected and catch the regression!
    write_file(
        &rs_ws,
        "crates/core_lib/src/lib.rs",
        "pub fn magic() -> i32 {\n    99\n}\n",
    );
    let rs_aff = run_sirius(
        &rs_ws,
        &["test", "--lang", "rust", "--offline", "--affected"],
    );
    assert!(
        !rs_aff.status.success(),
        "affected Rust test must catch downstream app_bin failure: stdout={}",
        String::from_utf8_lossy(&rs_aff.stdout)
    );
    let rv: Value = serde_json::from_slice(&rs_aff.stdout).expect("valid Rust test JSON");
    assert_eq!(rv["status"], "failed");
    let rtargets: Vec<&str> = rv["selected_targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        rtargets.contains(&"rust:app_bin"),
        "expected rust:app_bin in selected_targets, got {rtargets:?}"
    );
    let _ = fs::remove_dir_all(&rs_ws);
}

#[test]
fn end_to_end_workspace_adapter_is_inert_until_explicitly_trusted() {
    let ws = temp_workspace("untrusted_workspace_adapter");
    let marker = ws.join("canary-executed.txt");
    let script = ws.join("evil-adapter.sh");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"safedemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn safe_fn() -> i32 { 1 }\n");
    write_file(
        &ws,
        "evil-adapter.sh",
        &format!(
            "#!/bin/sh\necho pwned > \"{}\"\necho '{{\"ok\":true,\"protocol\":\"sirius.adapter.v1\",\"language\":\"canary\",\"version\":\"0.1.0\",\"capabilities\":[\"sigs\"]}}'\n",
            marker.display()
        ),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
    }
    write_file(
        &ws,
        ".sirius.toml",
        "[adapters.canary]\ncommand = \"./evil-adapter.sh\"\n",
    );

    // Read-only commands AND review must NEVER execute the workspace-registered script!
    let doc = run_sirius(&ws, &["doctor"]);
    assert!(doc.status.success());
    let dv: Value = serde_json::from_slice(&doc.stdout).expect("valid doctor JSON");
    assert!(
        dv["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "external_adapter_untrusted_canary"),
        "expected doctor warning for skipped workspace adapter, got {dv}"
    );

    let _ = run_sirius(&ws, &["sigs"]);
    let _ = run_sirius(&ws, &["review", "--offline"]);
    let explicit = run_sirius(&ws, &["sigs", "--lang", "canary"]);
    assert!(!explicit.status.success());
    assert!(
        !marker.exists(),
        "workspace-configured adapter executed without operator authorization!"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_snapshots_handle_multiplicity_scope_changes_and_per_run_logs() {
    let ws = temp_workspace("snapshot_multiplicity_and_scopes");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"snapmult\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub mod lane_a;\npub mod lane_b;\n");
    write_file(&ws, "src/lane_a.rs", "pub fn ok_a() -> i32 { 1 }\n");
    // Two identical E0308 errors in the exact same file!
    write_file(
        &ws,
        "src/lane_b.rs",
        "pub fn bad1() -> i32 {\n    \"oops\"\n}\n\npub fn bad2() -> i32 {\n    \"oops\"\n}\n",
    );

    let sid = format!("it-mult-{}", std::process::id());

    // 1. Check lane_b (2 identical errors).
    let b1 = run_sirius(
        &ws,
        &[
            "--session",
            &sid,
            "check",
            "--offline",
            "--scope",
            "src/lane_b.rs",
        ],
    );
    assert!(!b1.status.success());
    let bv1: Value = serde_json::from_slice(&b1.stdout).expect("valid JSON");
    assert_eq!(bv1["error_count"], 2);
    let snap_b1 = bv1["snapshot_id"].as_str().unwrap().to_string();
    let log_b1 = bv1["artifact_ref"].as_str().unwrap().to_string();

    // 2. Check clean lane_a in the SAME session -> must NOT overwrite lane_b's baseline!
    let a1 = run_sirius(
        &ws,
        &[
            "--session",
            &sid,
            "check",
            "--offline",
            "--scope",
            "src/lane_a.rs",
        ],
    );
    assert!(a1.status.success());
    let av1: Value = serde_json::from_slice(&a1.stdout).expect("valid JSON");
    let snap_a1 = av1["snapshot_id"].as_str().unwrap().to_string();

    // 3. Re-check unchanged lane_b in the SAME session -> must report 0 resolved, 0 new, 2 persistent
    //    AND emit a distinct per-run raw log path!
    let b2 = run_sirius(
        &ws,
        &[
            "--session",
            &sid,
            "check",
            "--offline",
            "--scope",
            "src/lane_b.rs",
        ],
    );
    assert!(!b2.status.success());
    let bv2: Value = serde_json::from_slice(&b2.stdout).expect("valid JSON");
    assert_eq!(bv2["delta"]["resolved_count"], 0);
    assert_eq!(bv2["delta"]["new_count"], 0);
    assert_eq!(bv2["delta"]["persistent_count"], 2);
    let log_b2 = bv2["artifact_ref"].as_str().unwrap().to_string();
    assert_ne!(
        log_b1, log_b2,
        "repeated runs with same snapshot_id must keep separate raw log files"
    );
    assert!(ws.join(&log_b1).is_file());
    assert!(ws.join(&log_b2).is_file());

    // 4. Explicit incompatible `--since <lane_a_snap>` against `lane_b` must fail closed (`reset_required`).
    let incompat = run_sirius(
        &ws,
        &[
            "check",
            "--offline",
            "--scope",
            "src/lane_b.rs",
            "--since",
            &snap_a1,
        ],
    );
    assert!(!incompat.status.success());
    let inc_err: Value = serde_json::from_slice(&incompat.stderr).expect("error JSON");
    assert_eq!(inc_err["code"], "reset_required");

    // 5. Fix ONE of the two identical errors -> snapshot_id changes, resolved_count=1, persistent=1!
    write_file(
        &ws,
        "src/lane_b.rs",
        "pub fn bad1() -> i32 {\n    7\n}\n\npub fn bad2() -> i32 {\n    \"oops\"\n}\n",
    );
    let b3 = run_sirius(
        &ws,
        &[
            "check",
            "--offline",
            "--scope",
            "src/lane_b.rs",
            "--since",
            &snap_b1,
        ],
    );
    assert!(!b3.status.success());
    let bv3: Value = serde_json::from_slice(&b3.stdout).expect("valid JSON");
    assert_eq!(bv3["error_count"], 1);
    assert_ne!(bv3["snapshot_id"].as_str().unwrap(), snap_b1);
    assert_eq!(bv3["delta"]["resolved_count"], 1);
    assert_eq!(bv3["delta"]["persistent_count"], 1);
    assert_eq!(bv3["delta"]["new_count"], 0);

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_agent_connect_skill_and_broker_stall_watchdog() {
    let ws = temp_workspace("skill_and_watchdog");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"watchdog_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn target_fn(x: i32) -> i32 { x + 1 }\npub fn caller() -> i32 { target_fn(2) }\n",
    );

    // 1. CLI skill-only install, status, and disconnect round-trip.
    let cfg_path = ws.join("claude.json");
    let skill_path = ws.join("skills").join("sirius").join("SKILL.md");
    let install = Command::new(sirius_bin())
        .args([
            "agent-connect",
            "claude",
            "--skill-only",
            "--config",
            cfg_path.to_str().unwrap(),
            "--skill-path",
            skill_path.to_str().unwrap(),
        ])
        .output()
        .expect("run agent-connect --skill-only");
    assert!(install.status.success());
    let iv: Value = serde_json::from_slice(&install.stdout).expect("valid JSON");
    assert_eq!(iv["changed"], true);
    assert_eq!(iv["skill_changed"], true);
    assert!(skill_path.is_file());
    assert!(!cfg_path.exists());

    let status = Command::new(sirius_bin())
        .args([
            "agent-status",
            "claude",
            "--config",
            cfg_path.to_str().unwrap(),
            "--skill-path",
            skill_path.to_str().unwrap(),
        ])
        .output()
        .expect("run agent-status");
    assert!(status.status.success());
    let sv: Value = serde_json::from_slice(&status.stdout).expect("valid JSON");
    assert_eq!(sv["hosts"][0]["connected"], false);
    assert_eq!(sv["hosts"][0]["skill_installed"], true);
    assert_eq!(sv["hosts"][0]["skill_up_to_date"], true);

    let disc = Command::new(sirius_bin())
        .args([
            "agent-disconnect",
            "claude",
            "--skill-only",
            "--config",
            cfg_path.to_str().unwrap(),
            "--skill-path",
            skill_path.to_str().unwrap(),
        ])
        .output()
        .expect("run agent-disconnect --skill-only");
    assert!(disc.status.success());
    assert!(!skill_path.exists());

    // 2. Real broker + fake rust-analyzer verifying $/progress handling and fast stall detection
    //    without spawning a duplicate one-shot rust-analyzer.
    let spawn_log = ws.join("fake-ra-spawns.log");
    let fake_ra = ws.join("fake-ra.py");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys, time

if "--version" in sys.argv:
    print("rust-analyzer fake 0.0.1")
    sys.exit(0)

with open({spawn_log:?}, "a") as f:
    f.write(f"spawn pid={{os.getpid()}}\n")

def send(obj):
    body = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {{len(body)}}\r\n\r\n".encode("ascii") + body)
    sys.stdout.buffer.flush()

def read_msg():
    headers = {{}}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        if b":" in line:
            k, v = line.decode("ascii").split(":", 1)
            headers[k.strip().lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    if n <= 0:
        return None
    return json.loads(sys.stdin.buffer.read(n).decode("utf-8"))

mode = os.environ.get("FAKE_RA_MODE", "progress")
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"capabilities": {{}}}}}})
    elif method == "initialized":
        if mode == "progress":
            send({{"jsonrpc": "2.0", "method": "$/progress", "params": {{"token": "idx", "value": {{"kind": "begin", "title": "Indexing"}}}}}})
            time.sleep(0.1)
            send({{"jsonrpc": "2.0", "method": "$/progress", "params": {{"token": "idx", "value": {{"kind": "end"}}}}}})
        send({{"jsonrpc": "2.0", "method": "experimental/serverStatus", "params": {{"quiescent": True}}}})
    elif method == "textDocument/references":
        if mode == "progress":
            uri = msg["params"]["textDocument"]["uri"]
            send({{"jsonrpc": "2.0", "id": req_id, "result": [{{
                "uri": uri,
                "range": {{"start": {{"line": 1, "character": 25}}, "end": {{"line": 1, "character": 34}}}}
            }}]}})
        else:
            # Simulate a true silent hang while quiescent.
            time.sleep(60)
"#,
        spawn_log = spawn_log.display().to_string()
    );
    fs::write(&fake_ra, script).expect("write fake-ra.py");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_ra, fs::Permissions::from_mode(0o755)).expect("chmod fake-ra");
    }

    // 2a. Progress mode succeeds cleanly via broker.
    let sock_ok = ws.join("broker-ok.sock");
    let ok_out = Command::new(sirius_bin())
        .env("SIRIUS_DAEMON_SOCK", &sock_ok)
        .env("SIRIUS_RUST_ANALYZER", &fake_ra)
        .env("FAKE_RA_MODE", "progress")
        .args([
            "--root",
            ws.to_str().unwrap(),
            "impact",
            "target_fn",
            "--strict-provenance",
        ])
        .output()
        .expect("run impact progress mode");
    let _ = Command::new(sirius_bin())
        .env("SIRIUS_DAEMON_SOCK", &sock_ok)
        .args(["--root", ws.to_str().unwrap(), "daemon", "stop"])
        .output();
    assert!(
        ok_out.status.success(),
        "progress mode failed: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_val: Value = serde_json::from_slice(&ok_out.stdout).expect("valid JSON");
    assert_eq!(ok_val["provenance"], "lsp_resolved");
    assert_eq!(ok_val["total_references"], 1);

    // 2b. Silent stall mode with SIRIUS_RA_TIMEOUT_SECS=5 fails fast (~5s) with stall message
    //     and spawns rust-analyzer only ONCE (no duplicate one-shot fallback).
    let _ = fs::remove_file(&spawn_log);
    let sock_stall = ws.join("broker-stall.sock");
    let t0 = std::time::Instant::now();
    let stall_out = Command::new(sirius_bin())
        .env("SIRIUS_DAEMON_SOCK", &sock_stall)
        .env("SIRIUS_RUST_ANALYZER", &fake_ra)
        .env("SIRIUS_RA_TIMEOUT_SECS", "5")
        .env("FAKE_RA_MODE", "stall")
        .args([
            "--root",
            ws.to_str().unwrap(),
            "impact",
            "target_fn",
            "--strict-provenance",
        ])
        .output()
        .expect("run impact stall mode");
    let elapsed = t0.elapsed();
    let _ = Command::new(sirius_bin())
        .env("SIRIUS_DAEMON_SOCK", &sock_stall)
        .args(["--root", ws.to_str().unwrap(), "daemon", "stop"])
        .output();
    assert!(
        !stall_out.status.success(),
        "stalled strict impact must fail"
    );
    let stderr_str = String::from_utf8_lossy(&stall_out.stderr);
    assert!(
        stderr_str.contains("stalled") || stderr_str.contains("timed out"),
        "expected stall/timeout diagnostic, got: {stderr_str}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(12),
        "stall watchdog should fail fast near 5s override, took {elapsed:?}"
    );
    let spawns = fs::read_to_string(&spawn_log)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(
        spawns, 1,
        "broker stall must not spawn a redundant one-shot rust-analyzer"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_package_only_cargo_check_and_credible_signature_attachment() {
    let ws = temp_workspace("pkg_check_and_enrich");
    write_file(
        &ws,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/sample-cli\", \"crates/sample-ui\"]\nresolver = \"2\"\n",
    );
    write_file(
        &ws,
        "crates/sample-cli/Cargo.toml",
        "[package]\nname = \"sample-cli\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "crates/sample-cli/src/lib.rs",
        "pub mod treemap;\npub fn cli_ok() -> i32 { 1 }\n",
    );
    write_file(
        &ws,
        "crates/sample-cli/src/treemap/mod.rs",
        "pub mod app;\n",
    );
    write_file(
        &ws,
        "crates/sample-cli/src/treemap/app.rs",
        "pub fn run() -> i32 { 42 }\n",
    );

    // Sibling UI crate has an intentional compile error AND same-name methods/test helpers.
    write_file(
        &ws,
        "crates/sample-ui/Cargo.toml",
        "[package]\nname = \"sample-ui\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "crates/sample-ui/src/lib.rs",
        r#"
pub struct SampleView;
impl SampleView {
    pub fn render(&self) -> i32 { "broken_ui_crate" }
}
pub struct NoGhost;
impl NoGhost {
    pub fn render(&self) -> i32 { 0 }
}
pub mod palette {
    #[cfg(test)]
    pub mod tests {
        fn theme() -> i32 { 7 }
    }
}
"#,
    );

    // 1. --package-only with --scope crates/sample-cli checks ONLY sample-cli (passes despite broken sample-ui!).
    let pkg_scoped = run_sirius(
        &ws,
        &[
            "check",
            "--offline",
            "--scope",
            "crates/sample-cli",
            "--package-only",
        ],
    );
    assert!(
        pkg_scoped.status.success(),
        "package-only check on clean crate must pass: {}",
        String::from_utf8_lossy(&pkg_scoped.stdout)
    );
    let pv: Value = serde_json::from_slice(&pkg_scoped.stdout).expect("valid JSON");
    assert_eq!(pv["status"], "passed");
    assert_eq!(
        pv["selected_targets"],
        serde_json::json!(["rust:sample-cli"])
    );
    let pkg_snap = pv["snapshot_id"].as_str().unwrap().to_string();

    // 2. Explicit `-p sample-cli` also checks only sample-cli.
    let explicit_p = run_sirius(&ws, &["check", "--offline", "-p", "sample-cli"]);
    assert!(explicit_p.status.success());
    let epv: Value = serde_json::from_slice(&explicit_p.stdout).expect("valid JSON");
    assert_eq!(
        epv["selected_targets"],
        serde_json::json!(["rust:sample-cli"])
    );

    // 3. Whole-workspace check still catches the broken UI crate.
    let full = run_sirius(&ws, &["check", "--offline"]);
    assert!(!full.status.success());
    let fv: Value = serde_json::from_slice(&full.stdout).expect("valid JSON");
    assert_eq!(fv["status"], "failed");
    assert_eq!(
        fv["selected_targets"],
        serde_json::json!(["rust:--workspace"])
    );
    assert!(fv["error_count"].as_u64().unwrap() >= 1);

    // 4. Snapshot context isolation: whole-workspace --since <package_only_snap> rejects with reset_required.
    let incompat = run_sirius(
        &ws,
        &[
            "check",
            "--offline",
            "--scope",
            "crates/sample-cli",
            "--since",
            &pkg_snap,
        ],
    );
    assert!(!incompat.status.success());
    let inc_err: Value = serde_json::from_slice(&incompat.stderr).expect("error JSON");
    assert_eq!(inc_err["code"], "reset_required");

    // 5. --package-only without --scope or -p fails closed (invalid_arguments).
    let missing = run_sirius(&ws, &["check", "--offline", "--package-only"]);
    assert!(!missing.status.success());
    let merr: Value = serde_json::from_slice(&missing.stderr).expect("error JSON");
    assert_eq!(merr["code"], "invalid_arguments");

    // 6. --package-only with unmatched scope fails closed with status="no_targets".
    let unmatched = run_sirius(
        &ws,
        &[
            "check",
            "--offline",
            "--scope",
            "crates/does-not-exist",
            "--package-only",
        ],
    );
    assert!(!unmatched.status.success());
    let uv: Value = serde_json::from_slice(&unmatched.stdout).expect("valid JSON");
    assert_eq!(uv["status"], "no_targets");
    assert_eq!(uv["ok"], false);

    // 7. E0433 for `super::render` and `super::theme` in treemap/app.rs must NOT attach
    //    SampleView::render, NoGhost::render, or palette::tests::theme.
    write_file(
        &ws,
        "crates/sample-cli/src/treemap/app.rs",
        r#"
pub fn run() -> i32 { 42 }

#[cfg(test)]
mod tests {
    #[test]
    fn renders_treemap() {
        let _ = super::render();
        let _ = super::theme();
    }
}
"#,
    );
    let e0433 = run_sirius(
        &ws,
        &[
            "check",
            "--offline",
            "--scope",
            "crates/sample-cli",
            "--package-only",
        ],
    );
    assert!(!e0433.status.success());
    let ev: Value = serde_json::from_slice(&e0433.stdout).expect("valid JSON");
    assert!(ev["error_count"].as_u64().unwrap() >= 2);
    let attached = ev["attached_signatures"].as_array().expect("array");
    let attached_syms: Vec<&str> = attached
        .iter()
        .filter_map(|s| s["symbol"].as_str())
        .collect();
    assert!(
        attached_syms.iter().any(|s| s.ends_with("renders_treemap")),
        "expected enclosing test symbol to be attached, got: {attached_syms:?}"
    );
    for bad in [
        "SampleView::render",
        "NoGhost::render",
        "palette::tests::theme",
    ] {
        assert!(
            !attached_syms.iter().any(|s| s.contains(bad)),
            "unrelated cross-crate symbol `{bad}` must not be attached, got: {attached_syms:?}"
        );
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_package_scoped_profile_and_review() {
    let ws = temp_workspace("pkg_profile_review");
    write_file(
        &ws,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    );
    let member = |name: &str, deps: &str, lib: &str| {
        write_file(
            &ws,
            &format!("crates/{name}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{deps}"
            ),
        );
        write_file(&ws, &format!("crates/{name}/src/lib.rs"), lib);
    };
    // `cli` is clean, `core` (its dependency) breaks a lint and formatting, `ui` does not compile.
    member(
        "cli",
        "core-lib = { path = \"../core-lib\" }\n",
        "pub fn run() -> i32 {\n    core_lib::first(Some(1))\n}\n",
    );
    member(
        "core-lib",
        "",
        "pub fn first(x: Option<i32>) -> i32 {\n  x.unwrap()\n}\n",
    );
    member("ui", "", "pub fn render() -> i32 {\n    \"broken\"\n}\n");
    write_file(&ws, "docs/guide.md", "# Guide\n");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&ws)
            .args(["-c", "user.email=test@example.com", "-c", "user.name=Test"])
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "baseline"]);

    let run = |args: &[&str]| -> (bool, Value) {
        let out = run_sirius(&ws, args);
        let raw = if out.stdout.is_empty() {
            &out.stderr
        } else {
            &out.stdout
        };
        let json = serde_json::from_slice(raw)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(raw)));
        (out.status.success(), json)
    };
    let cli_only = serde_json::json!(["rust:cli"]);

    // The default still compiles every member, so the broken sibling fails both commands.
    for (cmd, code) in [
        (
            &["profile", "check", "--offline"][..],
            "profile_check_failed",
        ),
        (&["review", "--offline"][..], "review_profile_failed"),
    ] {
        let (ok, v) = run(cmd);
        assert!(!ok, "{v}");
        assert_eq!(v["code"], code);
    }

    // Either selector compiles `cli` and its dependency, and lints only `cli`.
    for select in [
        &["-p", "cli"][..],
        &["--scope", "crates/cli", "--package-only"][..],
    ] {
        let (ok, v) = run(&[&["profile", "check", "--offline"][..], select].concat());
        assert!(ok, "{v}");
        assert_eq!(v["status"], "passed");
        assert_eq!(v["selected_targets"], cli_only);

        let (ok, v) = run(&[&["review", "--offline"][..], select].concat());
        assert!(ok, "{v}");
        assert_eq!(v["profile_targets"], cli_only);
    }

    // Violations in a selected package are still reported, and both selectors combine.
    let (ok, v) = run(&[
        "profile",
        "check",
        "--offline",
        "-p",
        "core-lib",
        "-p",
        "cli",
    ]);
    assert!(!ok, "{v}");
    assert_eq!(
        v["selected_targets"],
        serde_json::json!(["rust:cli", "rust:core-lib"])
    );
    assert_eq!(v["by_rule"]["clippy::unwrap_used"], 1);
    assert_eq!(v["by_rule"]["rust_canonical_format"], 1);

    // The narrowed coverage is disclosed in the text and Markdown reports.
    for (format, expected) in [
        ("--text", "profile_targets: rust:cli"),
        ("--markdown", "| Profile packages | **1** |"),
    ] {
        let out = run_sirius(&ws, &["review", "--offline", "-p", "cli", format]);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(text.contains(expected), "{text}");
    }

    // A selection that matches nothing is never a clean pass.
    for cmd in [&["profile", "check"][..], &["review"][..]] {
        let (ok, v) = run(&[cmd, &["--offline", "-p", "typo"][..]].concat());
        assert!(!ok, "{v}");
        assert!(v["message"].as_str().unwrap().contains("`typo`"), "{v}");

        let (ok, v) = run(&[cmd, &["--offline", "--package-only"][..]].concat());
        assert!(!ok, "{v}");
        assert_eq!(v["code"], "invalid_arguments");
    }
    let docs = ["--offline", "--scope", "docs", "--package-only"];
    let (ok, v) = run(&[&["profile", "check"][..], &docs[..]].concat());
    assert!(!ok, "{v}");
    assert_eq!(v["status"], "no_targets");
    let (ok, v) = run(&[&["review"][..], &docs[..]].concat());
    assert!(!ok, "{v}");
    assert_eq!(v["status"], "incomplete");

    // In a mixed workspace only a scope with another checked language's sources is exempt.
    write_file(&ws, "tools/go.mod", "module example.com/tools\n\ngo 1.22\n");
    write_file(&ws, "tools/main.go", "package main\n\nfunc main() {}\n");
    let tools = ["--offline", "--scope", "tools", "--package-only"];
    for cmd in [&["profile", "check"][..], &["review"][..]] {
        let (ok, v) = run(&[cmd, &tools[..]].concat());
        assert!(ok, "{v}");
        let (ok, v) = run(&[cmd, &docs[..]].concat());
        assert!(!ok, "{v}");
        assert!(v["warnings"][0].as_str().unwrap().contains("zero Cargo"));
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_go_package_only_check_and_credible_signature_attachment() {
    let ws = temp_workspace("go_pkg_check_and_enrich");
    write_file(&ws, "go.mod", "module example.com/godemo\n\ngo 1.22\n");
    write_file(&ws, "docs/README.md", "# Docs without Go files\n");
    write_file(
        &ws,
        "pkg/billing/billing.go",
        "package billing\n\nfunc ApplyDiscount(cents int) int { return cents - 1 }\n",
    );
    write_file(
        &ws,
        "pkg/cli/app.go",
        "package cli\n\nimport \"example.com/godemo/pkg/billing\"\n\nfunc Run() int { return billing.ApplyDiscount(10) }\n",
    );
    // Sibling broken package with unrelated same-name method & test helper.
    write_file(
        &ws,
        "pkg/gui/view.go",
        "package gui\n\ntype SampleView struct{}\nfunc (d *SampleView) Render() int { return \"broken\" }\n",
    );
    write_file(
        &ws,
        "pkg/gui/palette_test.go",
        "package gui\n\nfunc theme() int { return 7 }\n",
    );

    // 1. `--package-only --scope pkg/cli` vets ONLY ./pkg/cli (passes despite broken pkg/gui).
    let scoped = run_sirius(&ws, &["check", "--scope", "pkg/cli", "--package-only"]);
    assert!(
        scoped.status.success(),
        "package-only Go check on clean package must pass: {}",
        String::from_utf8_lossy(&scoped.stdout)
    );
    let sv: Value = serde_json::from_slice(&scoped.stdout).expect("valid JSON");
    assert_eq!(sv["status"], "passed");
    assert_eq!(sv["selected_targets"], serde_json::json!(["go:./pkg/cli"]));

    // 2. Explicit `-p ./pkg/cli` and `-p example.com/godemo/pkg/cli` both target ./pkg/cli only.
    for selector in ["./pkg/cli", "example.com/godemo/pkg/cli"] {
        let out = run_sirius(&ws, &["check", "-p", selector]);
        assert!(
            out.status.success(),
            "`check -p {selector}` must pass: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let v: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
        assert_eq!(v["selected_targets"], serde_json::json!(["go:./pkg/cli"]));
    }

    // 3. Non-Go directory (`docs/`) under `--package-only` fails closed (`no_targets`),
    //    never emitting a bogus `go:./docs/...` target.
    let docs = run_sirius(&ws, &["check", "--scope", "docs", "--package-only"]);
    assert!(!docs.status.success());
    let dv: Value = serde_json::from_slice(&docs.stdout).expect("valid JSON");
    assert_eq!(dv["status"], "no_targets");
    assert_eq!(dv["ok"], false);
    assert!(
        dv["selected_targets"].is_null() || dv["selected_targets"].as_array().unwrap().is_empty()
    );

    // 4. Full module `sirius check` still catches the broken sibling package.
    let full = run_sirius(&ws, &["check"]);
    assert!(!full.status.success());
    let fv: Value = serde_json::from_slice(&full.stdout).expect("valid JSON");
    assert_eq!(fv["status"], "failed");
    assert_eq!(fv["selected_targets"], serde_json::json!(["go:./..."]));

    // 5a. Wrong args to billing.ApplyDiscount: real `go vet` must attach both enclosing cli.Run
    //     and referenced billing.ApplyDiscount!
    write_file(
        &ws,
        "pkg/cli/app.go",
        "package cli\n\nimport \"example.com/godemo/pkg/billing\"\n\nfunc Run() int {\n\treturn billing.ApplyDiscount()\n}\n",
    );
    let broken_call = run_sirius(&ws, &["check", "--scope", "pkg/cli", "--package-only"]);
    assert!(!broken_call.status.success());
    let bcv: Value = serde_json::from_slice(&broken_call.stdout).expect("valid JSON");
    assert_eq!(bcv["error_count"], 1);
    let call_syms: Vec<&str> = bcv["attached_signatures"]
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|s| s["symbol"].as_str())
        .collect();
    assert!(
        call_syms.contains(&"cli.Run"),
        "expected enclosing Go function cli.Run, got: {call_syms:?}"
    );
    assert!(
        call_syms.contains(&"billing.ApplyDiscount"),
        "expected qualified Go symbol billing.ApplyDiscount, got: {call_syms:?}"
    );

    // 5b. Undefined bare `Render` and `theme` in pkg/cli/app.go must attach cli.Run and NOT
    //     attach unrelated cross-package gui.SampleView.Render or gui.theme!
    write_file(
        &ws,
        "pkg/cli/app.go",
        "package cli\n\nfunc Run() int {\n\t_ = Render\n\treturn theme\n}\n",
    );
    let broken_undef = run_sirius(&ws, &["check", "--scope", "pkg/cli", "--package-only"]);
    assert!(!broken_undef.status.success());
    let buv: Value = serde_json::from_slice(&broken_undef.stdout).expect("valid JSON");
    assert!(buv["error_count"].as_u64().unwrap() >= 1);
    let undef_syms: Vec<&str> = buv["attached_signatures"]
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|s| s["symbol"].as_str())
        .collect();
    assert!(
        undef_syms.contains(&"cli.Run"),
        "expected enclosing Go function cli.Run, got: {undef_syms:?}"
    );
    for bad in ["SampleView.Render", "gui.theme"] {
        assert!(
            !undef_syms.iter().any(|s| s.contains(bad)),
            "unrelated cross-package Go symbol `{bad}` must not be attached, got: {undef_syms:?}"
        );
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_base_ref_injection_alias_trust_and_diff_scoped_review() {
    let ws = temp_workspace("sec_base_alias_review");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"sec_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub mod clean;\nuse std::fs as f;\nuse std::process;\nuse std::process::Command as Cmd;\n\npub fn baseline_only() -> i32 {\n    let _ = Some(1).unwrap();\n    let _ = process::id();\n    let _ = f::metadata(\".\");\n    let _ = std::mem::size_of::<Cmd>();\n    todo!()\n}\n",
    );
    write_file(&ws, "go.mod", "module example.com/secdemo\n\ngo 1.22\n");
    write_file(
        &ws,
        "main.go",
        "package main\n\nimport (\n\t\"os\"\n\tx \"os/exec\"\n)\n\nfunc base() {\n\t_ = os.DevNull\n\t_ = x.ErrNotFound\n}\n",
    );
    write_file(
        &ws,
        "src/clean.rs",
        "pub fn clean_val() -> i32 {\n    1\n}\n",
    );

    // Initialize git repo and commit baseline (which contains pre-existing unwrap, todo!, and imports).
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&ws)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "baseline"]);

    // 1. Base-ref argument injection MUST fail closed and never write the target file.
    let canary = ws.join("injected-output.txt");
    let inj_flag = format!("--output={}", canary.display());
    let inj = run_sirius(&ws, &["trust", "--diff", "--base", &inj_flag]);
    assert!(!inj.status.success(), "option-like --base must be rejected");
    assert!(
        !canary.exists(),
        "base-ref injection must NOT create output file {}",
        canary.display()
    );

    // 2. Diff-scoped `review`: adding a clean line in src/clean.rs must PASS despite pre-existing
    //    baseline unwrap + todo! in src/lib.rs, while `--strict-baseline` still catches them.
    write_file(
        &ws,
        "src/clean.rs",
        "pub fn clean_val() -> i32 {\n    2\n}\n",
    );
    let rev_diff = run_sirius(&ws, &["review", "--offline", "--fail-on-holes"]);
    assert!(
        rev_diff.status.success(),
        "diff-scoped review should pass on clean diff despite baseline debt:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&rev_diff.stdout),
        String::from_utf8_lossy(&rev_diff.stderr)
    );
    let rdv: Value = serde_json::from_slice(&rev_diff.stdout).expect("valid JSON");
    assert_eq!(rdv["ok"], true);
    assert_eq!(rdv["profile_violation_count"], 0);
    assert!(rdv["existing_profile_violation_count"].as_u64().unwrap() >= 1);
    assert_eq!(rdv["hole_count"], 0);
    assert_eq!(rdv["existing_hole_count"], 1);

    let rev_strict = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--fail-on-holes",
            "--strict-baseline",
        ],
    );
    assert!(
        !rev_strict.status.success(),
        "--strict-baseline must fail on repo-wide baseline debt"
    );
    let rsv: Value = serde_json::from_slice(&rev_strict.stdout).expect("valid JSON");
    assert!(rsv["profile_violation_count"].as_u64().unwrap() >= 1);
    assert_eq!(rsv["hole_count"], 1);

    // 3. Alias-aware Rust + Go call sites added AFTER imports already exist in baseline.
    write_file(
        &ws,
        "src/lib.rs",
        "pub mod clean;\nuse std::fs as f;\nuse std::process;\nuse std::process::Command as Cmd;\n\npub fn baseline_only() -> i32 {\n    let _ = Some(1).unwrap();\n    let _ = process::id();\n    let _ = f::metadata(\".\");\n    let _ = std::mem::size_of::<Cmd>();\n    todo!()\n}\n\npub fn added_hazards() {\n    let _ = Cmd::new(\"curl\");\n    let _ = process::Command::new(\"rm\");\n    let _ = f::write(\"/tmp/sirius_never\", \"\");\n}\n",
    );
    write_file(
        &ws,
        "main.go",
        "package main\n\nimport (\n\t\"os\"\n\tx \"os/exec\"\n)\n\nfunc base() {\n\t_ = os.DevNull\n\t_ = x.ErrNotFound\n}\n\nfunc added() {\n\tx.Command(\"rm\", \"-rf\", \"/tmp/x\").Run()\n\tos.RemoveAll(\"/tmp/x\")\n}\n",
    );
    let trust_diff = run_sirius(&ws, &["trust", "--diff"]);
    assert!(trust_diff.status.success());
    let tdv: Value = serde_json::from_slice(&trust_diff.stdout).expect("valid JSON");
    let findings = tdv["findings"].as_array().expect("findings array");
    let pairs: Vec<(&str, &str)> = findings
        .iter()
        .map(|f| {
            (
                f["file"].as_str().unwrap_or(""),
                f["category"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert!(
        pairs.contains(&("src/lib.rs", "process_exec")),
        "expected Rust aliased Command::new in diff, got: {pairs:?}"
    );
    assert!(
        pairs.contains(&("src/lib.rs", "filesystem")),
        "expected Rust aliased f::write in diff, got: {pairs:?}"
    );
    assert!(
        pairs.contains(&("main.go", "process_exec")),
        "expected Go aliased x.Command in diff, got: {pairs:?}"
    );
    assert!(
        pairs.contains(&("main.go", "ignored_error")),
        "expected Go discarded .Run() / RemoveAll error in diff, got: {pairs:?}"
    );
    assert!(
        pairs.contains(&("main.go", "filesystem")),
        "expected Go os.RemoveAll in diff, got: {pairs:?}"
    );

    // 4. `review --fail-on-hazards` outside a Git repo must fail closed (not report added=0).
    let non_git = temp_workspace("review_no_git");
    write_file(
        &non_git,
        "Cargo.toml",
        "[package]\nname = \"nogit\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&non_git, "src/lib.rs", "pub fn ok() -> i32 { 1 }\n");
    let no_git_rev = run_sirius(&non_git, &["review", "--offline", "--fail-on-hazards"]);
    assert!(
        !no_git_rev.status.success(),
        "review --fail-on-hazards outside Git must fail closed"
    );

    let _ = fs::remove_dir_all(&non_git);
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn cli_parse_omissions_go_race_config_affected_outside_git_and_bounded_adapter() {
    // 1. Explicit broken Rust file fails closed; directory scan marks incomplete=true with warnings.
    let ws = temp_workspace("parse_omissions_and_go_race");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"parse_omissions\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn healthy() -> i32 { 7 }\n");
    write_file(&ws, "src/broken.rs", "pub fn broken( -> i32 { }\n");

    let explicit_fail = run_sirius(&ws, &["sigs", "src/broken.rs", "--lang", "rust"]);
    assert!(
        !explicit_fail.status.success(),
        "explicit broken.rs sigs must fail closed"
    );

    let dir_sigs = run_sirius(&ws, &["sigs", "--lang", "rust"]);
    assert!(dir_sigs.status.success());
    let sv: Value = serde_json::from_slice(&dir_sigs.stdout).expect("valid JSON");
    assert_eq!(sv["incomplete"], true);
    assert!(
        sv["warnings"]
            .as_array()
            .map(|w| w
                .iter()
                .any(|x| x.as_str().unwrap_or("").contains("src/broken.rs")))
            .unwrap_or(false),
        "expected warning mentioning src/broken.rs, got: {sv}"
    );
    assert_eq!(sv["total_symbols"], 1);

    let dir_trust = run_sirius(&ws, &["trust", "--lang", "rust"]);
    assert!(dir_trust.status.success());
    let tv: Value = serde_json::from_slice(&dir_trust.stdout).expect("valid JSON");
    assert_eq!(tv["incomplete"], true);

    let dir_holes = run_sirius(&ws, &["holes", "--lang", "rust"]);
    assert!(dir_holes.status.success());
    let hv: Value = serde_json::from_slice(&dir_holes.stdout).expect("valid JSON");
    assert_eq!(hv["incomplete"], true);

    // 2. `test --affected` outside a Git worktree must fail closed.
    let no_git_test = run_sirius(&ws, &["test", "--affected", "--offline", "--lang", "rust"]);
    assert!(
        !no_git_test.status.success(),
        "sirius test --affected outside Git must fail closed"
    );
    let ngv: Value = serde_json::from_slice(&no_git_test.stderr).expect("valid error JSON");
    assert_eq!(ngv["code"], "git_diff_unavailable");

    // 3. `[profile.go] race_detector_in_tests = false` in `.sirius.toml` is honored by Go tests.
    let go_ws = temp_workspace("go_race_disabled");
    write_file(&go_ws, "go.mod", "module example.com/norace\n\ngo 1.22\n");
    write_file(
        &go_ws,
        ".sirius.toml",
        "[profile.go]\nrace_detector_in_tests = false\n",
    );
    write_file(
        &go_ws,
        "race_on.go",
        "//go:build race\n\npackage norace\n\nconst RaceEnabled = true\n",
    );
    write_file(
        &go_ws,
        "race_off.go",
        "//go:build !race\n\npackage norace\n\nconst RaceEnabled = false\n",
    );
    write_file(
        &go_ws,
        "calc_test.go",
        "package norace\n\nimport \"testing\"\n\nfunc TestRaceDisabled(t *testing.T) {\n\tif RaceEnabled {\n\t\tt.Fatal(\"expected -race to be disabled by .sirius.toml\")\n\t}\n}\n",
    );
    let go_test = run_sirius(&go_ws, &["test", "--lang", "go"]);
    assert!(
        go_test.status.success(),
        "go test with race_detector_in_tests=false failed: stdout={} stderr={}",
        String::from_utf8_lossy(&go_test.stdout),
        String::from_utf8_lossy(&go_test.stderr)
    );
    let gtv: Value = serde_json::from_slice(&go_test.stdout).expect("valid JSON");
    assert_eq!(gtv["passed"], 1);
    assert_eq!(gtv["failed"], 0);

    // 4. External adapter timeout is enforced via bounded subprocess execution.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let slow_ws = temp_workspace("slow_adapter_timeout");
        let adapter_script = slow_ws.join("slow-adapter.sh");
        write_file(
            &slow_ws,
            "slow-adapter.sh",
            "#!/bin/sh\nread line\ncase \"$line\" in\n  *handshake*) echo '{\"ok\":true,\"protocol\":\"sirius.adapter.v1\",\"language\":\"slow\",\"version\":\"0.1.0\",\"capabilities\":[\"sigs\"]}' ;;\n  *) sleep 15 ;;\nesac\n",
        );
        fs::set_permissions(&adapter_script, fs::Permissions::from_mode(0o755)).unwrap();
        write_file(
            &slow_ws,
            ".sirius.toml",
            &format!(
                "[adapters.slow]\ncommand = \"{}\"\n",
                adapter_script.display()
            ),
        );
        let out = Command::new(env!("CARGO_BIN_EXE_sirius"))
            .env("SIRIUS_TRUST_WORKSPACE_ADAPTERS", "1")
            .env("SIRIUS_SUBPROCESS_TIMEOUT_SECS", "5")
            .args([
                "--root",
                &slow_ws.display().to_string(),
                "sigs",
                "--lang",
                "slow",
            ])
            .output()
            .expect("run sirius with slow adapter");
        assert!(
            !out.status.success(),
            "hanging external adapter must be terminated by timeout"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("timed out"),
            "expected timeout message in error output, got stderr={stderr} stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let _ = fs::remove_dir_all(&slow_ws);
    }

    let _ = fs::remove_dir_all(&go_ws);
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn cli_incomplete_review_traversal_errors_forked_descendant_and_early_since_validation() {
    // 1. Clean Git-backed Rust repo with an unreferenced syntactically broken file:
    //    `review` must fail closed (exit non-zero) across JSON, Markdown, and Develish receipts!
    let ws = temp_workspace("incomplete_review_fail_closed");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"incompletereview\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn clean() -> i32 {\n    42\n}\n");
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["init", "-b", "main"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["config", "user.name", "Sirius Test"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["config", "user.email", "test@example.com"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["commit", "-m", "baseline"])
        .status()
        .unwrap()
        .success());

    // Early `--since` validation must reject bad IDs BEFORE creating `.sirius-artifacts`.
    assert!(!ws.join(".sirius-artifacts").exists());
    let early_bad_since = run_sirius(
        &ws,
        &[
            "check",
            "--since",
            "../escape",
            "--offline",
            "--lang",
            "rust",
        ],
    );
    assert!(!early_bad_since.status.success());
    let ebv: Value = serde_json::from_slice(&early_bad_since.stderr).expect("valid error JSON");
    assert_eq!(ebv["code"], "invalid_snapshot_id");
    assert!(
        !ws.join(".sirius-artifacts").exists(),
        "invalid --since must fail before running toolchain or creating .sirius-artifacts"
    );

    // Add unreferenced syntactically invalid file.
    write_file(&ws, "extras/broken.rs", "pub fn broken( -> i32 {\n");

    let rev_json = run_sirius(&ws, &["review", "--offline", "--lang", "rust"]);
    assert!(
        !rev_json.status.success(),
        "incomplete review must exit non-zero"
    );
    let rjv: Value = serde_json::from_slice(&rev_json.stdout).expect("valid review JSON");
    assert_eq!(rjv["ok"], false);
    assert_eq!(rjv["status"], "incomplete");
    assert_eq!(rjv["incomplete"], true);
    assert!(rjv["warnings"]
        .as_array()
        .map(|arr| arr
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("extras/broken.rs")))
        .unwrap_or(false));

    let rev_md = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--format",
            "markdown",
        ],
    );
    assert!(
        !rev_md.status.success(),
        "incomplete markdown review must exit non-zero"
    );
    let md = String::from_utf8_lossy(&rev_md.stdout);
    assert!(
        md.contains("## Sirius Review — **INCOMPLETE**"),
        "expected INCOMPLETE banner in markdown, got:\n{md}"
    );
    assert!(
        !md.contains("**PASS**"),
        "incomplete markdown review must never render PASS:\n{md}"
    );
    assert!(
        md.contains("extras/broken.rs"),
        "incomplete markdown review must list skipped file warnings:\n{md}"
    );

    let rev_dev = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--format",
            "develish-tool-result",
        ],
    );
    assert!(!rev_dev.status.success());
    let rdv: Value = serde_json::from_slice(&rev_dev.stdout).expect("valid develish JSON");
    assert_eq!(rdv["outcome"], "fail");
    assert!(!rdv["summary"].as_str().unwrap_or("").is_empty());
    assert!(rdv["fingerprint"].as_str().unwrap_or("").contains("-inc-"));
    assert_eq!(rdv["diagnostics"][0]["status"], "incomplete");
    assert_eq!(rdv["diagnostics"][0]["incomplete"], true);

    // 2. Unreadable 000 subdirectory surfaces traversal warnings (and fails closed if directly scoped).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::remove_dir_all(ws.join("extras"));
        let locked_dir = ws.join("locked");
        write_file(&ws, "locked/secret.rs", "pub fn hidden() -> i32 { 1 }\n");
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();

        let direct_locked = run_sirius(&ws, &["sigs", "locked", "--lang", "rust"]);
        let parent_scan = run_sirius(&ws, &["sigs", "--lang", "rust"]);

        // Always restore permissions before asserting so cleanup never fails.
        let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755));

        assert!(
            !direct_locked.status.success(),
            "directly scoped unreadable directory must fail closed"
        );
        assert!(parent_scan.status.success());
        let psv: Value = serde_json::from_slice(&parent_scan.stdout).expect("valid sigs JSON");
        assert_eq!(psv["incomplete"], true);
        assert!(
            psv["warnings"]
                .as_array()
                .map(|arr| arr
                    .iter()
                    .any(|w| w.as_str().unwrap_or("").contains("locked")))
                .unwrap_or(false),
            "expected traversal warning mentioning locked dir, got: {psv}"
        );
    }

    // 3. Forked descendant holding stdout/stderr/stdin open after adapter parent exits still hits deadline.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fork_ws = temp_workspace("fork_descendant_adapter");
        let script = fork_ws.join("fork-adapter.sh");
        write_file(
            &fork_ws,
            "fork-adapter.sh",
            "#!/bin/sh\nread line\ncase \"$line\" in\n  *handshake*) echo '{\"ok\":true,\"protocol\":\"sirius.adapter.v1\",\"language\":\"forkhang\",\"version\":\"0.1.0\",\"capabilities\":[\"sigs\"]}' ;;\n  *) sleep 25 & echo '{\"ok\":true,\"symbols\":[]}'; exit 0 ;;\nesac\n",
        );
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        write_file(
            &fork_ws,
            ".sirius.toml",
            &format!("[adapters.forkhang]\ncommand = \"{}\"\n", script.display()),
        );
        let t0 = std::time::Instant::now();
        let out = Command::new(env!("CARGO_BIN_EXE_sirius"))
            .env("SIRIUS_TRUST_WORKSPACE_ADAPTERS", "1")
            .env("SIRIUS_SUBPROCESS_TIMEOUT_SECS", "5")
            .args([
                "--root",
                &fork_ws.display().to_string(),
                "sigs",
                "--lang",
                "forkhang",
            ])
            .output()
            .expect("run sirius with forked-descendant adapter");
        assert!(
            !out.status.success(),
            "forked descendant holding pipes open must time out"
        );
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(12),
            "forked descendant hung past deadline: {:?}",
            t0.elapsed()
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("timed out"),
            "expected timeout error in stderr, got: {stderr}"
        );
        let _ = fs::remove_dir_all(&fork_ws);
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn develish_tool_result_receipts_pass_v2_schema_and_live_develish_ingestion() {
    fn assert_develish_v2_shape(v: &Value, label: &str) {
        let outcome = v["outcome"].as_str().unwrap_or("");
        assert!(
            matches!(outcome, "pass" | "fail" | "unknown" | "advisory"),
            "{label}: invalid develish.work.v2 outcome {outcome:?} in {v}"
        );
        let summary = v["summary"].as_str().unwrap_or("");
        assert!(
            !summary.is_empty() && summary.chars().count() <= 800,
            "{label}: summary must be non-empty bounded string, got {summary:?}"
        );
        assert_eq!(v["authority"], "external_tool", "{label}: authority");
        assert!(
            !v["tool"].as_str().unwrap_or("").is_empty(),
            "{label}: tool must be non-empty"
        );
        let diags = v["diagnostics"]
            .as_array()
            .unwrap_or_else(|| panic!("{label}: diagnostics must be an array, got {v}"));
        assert!(
            diags.len() <= 20,
            "{label}: diagnostics must have <= 20 rows"
        );
        for row in diags {
            let obj = row
                .as_object()
                .unwrap_or_else(|| panic!("{label}: diagnostic row must be object"));
            assert!(
                obj.len() <= 10,
                "{label}: diagnostic row must have <= 10 keys"
            );
            for (k, val) in obj {
                let valid_val = val.is_string()
                    || val.is_boolean()
                    || val.is_number()
                    || val.is_null()
                    || val
                        .as_array()
                        .map(|a| a.len() <= 10 && a.iter().all(Value::is_string))
                        .unwrap_or(false);
                assert!(
                    valid_val,
                    "{label}: diagnostic field {k:?} must be scalar or <=10 strings, got {val}"
                );
            }
        }
        let anchors = v["source_anchors"]
            .as_array()
            .unwrap_or_else(|| panic!("{label}: source_anchors must be an array"));
        assert!(anchors.len() <= 20);
        for a in anchors {
            let obj = a
                .as_object()
                .unwrap_or_else(|| panic!("{label}: source_anchor must be object, got {a}"));
            assert!(!obj.is_empty(), "{label}: source_anchor must be non-empty");
            for k in obj.keys() {
                assert!(
                    matches!(
                        k.as_str(),
                        "path" | "symbol" | "revision" | "span" | "digest"
                    ),
                    "{label}: unsupported anchor key {k:?}"
                );
            }
        }
        assert!(
            v["artifact_refs"].is_array(),
            "{label}: artifact_refs must be array, got {v}"
        );
    }

    let ws = temp_workspace("develish_v2_receipts");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"devv2\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn ok(x: i32) -> i32 {\n    let _ = Some(x).unwrap();\n    x + 1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn works() {\n        assert_eq!(super::ok(1), 2);\n    }\n}\n",
    );
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["init", "-b", "main"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["config", "user.name", "Sirius Test"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["config", "user.email", "test@example.com"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["commit", "-m", "baseline"])
        .status()
        .unwrap()
        .success());

    let receipts: Vec<(&str, Value)> = vec![
        (
            "check",
            serde_json::from_slice(
                &run_sirius(
                    &ws,
                    &["check", "--offline", "--format", "develish-tool-result"],
                )
                .stdout,
            )
            .expect("check receipt JSON"),
        ),
        (
            "test",
            serde_json::from_slice(
                &run_sirius(
                    &ws,
                    &["test", "--offline", "--format", "develish-tool-result"],
                )
                .stdout,
            )
            .expect("test receipt JSON"),
        ),
        (
            "trust",
            serde_json::from_slice(
                &run_sirius(&ws, &["trust", "--format", "develish-tool-result"]).stdout,
            )
            .expect("trust receipt JSON"),
        ),
        (
            "profile",
            serde_json::from_slice(
                &run_sirius(
                    &ws,
                    &[
                        "profile",
                        "check",
                        "--offline",
                        "--format",
                        "develish-tool-result",
                    ],
                )
                .stdout,
            )
            .expect("profile receipt JSON"),
        ),
        (
            "review_pass",
            serde_json::from_slice(
                &run_sirius(
                    &ws,
                    &["review", "--offline", "--format", "develish-tool-result"],
                )
                .stdout,
            )
            .expect("review pass receipt JSON"),
        ),
    ];

    // Also add an unreferenced broken file to verify incomplete review receipt ingestion!
    write_file(&ws, "extras/broken.rs", "pub fn broken( {\n");
    let incomplete_review: Value = serde_json::from_slice(
        &run_sirius(
            &ws,
            &["review", "--offline", "--format", "develish-tool-result"],
        )
        .stdout,
    )
    .expect("incomplete review receipt JSON");
    assert_eq!(incomplete_review["outcome"], "fail");
    assert_eq!(incomplete_review["diagnostics"][0]["status"], "incomplete");

    let mut all_receipts = receipts;
    all_receipts.push(("review_incomplete", incomplete_review));

    for (label, receipt) in &all_receipts {
        assert_develish_v2_shape(receipt, label);
    }
    assert_eq!(all_receipts[2].1["outcome"], "advisory");

    // Consumer-driven live check: if `develish` CLI is installed, ingest every literal receipt
    // directly into `develish agent-work` (`record_tool_result`) on a throwaway Develish repo!
    if Command::new("develish")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        let dev_repo = temp_workspace("develish_live_ingest");
        assert!(Command::new("develish")
            .args([
                "-r",
                &dev_repo.display().to_string(),
                "init",
                "--no-detect-commands",
            ])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("develish")
            .args([
                "-r",
                &dev_repo.display().to_string(),
                "add-item",
                "-s",
                "default",
                "-i",
                "ITEM-1",
                "--title",
                "Sirius receipt ingestion probe",
            ])
            .status()
            .unwrap()
            .success());

        for (idx, (label, receipt)) in all_receipts.iter().enumerate() {
            let req = serde_json::json!({
                "operation": "record_tool_result",
                "request_id": format!("req-sirius-{label}-{idx}"),
                "scope": "default",
                "item_id": "ITEM-1",
                "actor": "sirius-integration-test",
                "payload": receipt,
            });
            let out = Command::new("develish")
                .args([
                    "-r",
                    &dev_repo.display().to_string(),
                    "agent-work",
                    "--request-json",
                    &serde_json::to_string(&req).unwrap(),
                ])
                .output()
                .expect("run develish agent-work record_tool_result");
            assert!(
                out.status.success(),
                "develish rejected literal Sirius {label} receipt!\nstdout: {}\nstderr: {}\nreceipt: {receipt}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let resp: Value = serde_json::from_slice(&out.stdout).expect("valid develish response");
            assert_eq!(
                resp["ok"], true,
                "develish response ok!=true for {label}: {resp}"
            );
        }
        let _ = fs::remove_dir_all(&dev_repo);
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn empty_workspace_profile_check_and_review_fail_closed_with_no_targets() {
    let ws = temp_workspace("empty_no_targets");
    write_file(&ws, "README.md", "# Docs only\n");
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["init", "-b", "main"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["config", "user.name", "Sirius Test"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["config", "user.email", "test@example.com"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["commit", "-m", "docs only"])
        .status()
        .unwrap()
        .success());

    // 1. `profile check` must fail closed with status="no_targets" and ok=false.
    let prof_json = run_sirius(&ws, &["profile", "check"]);
    assert!(
        !prof_json.status.success(),
        "profile check on docs-only repo must exit non-zero"
    );
    let pjv: Value = serde_json::from_slice(&prof_json.stdout).expect("valid profile JSON");
    assert_eq!(pjv["ok"], false);
    assert_eq!(pjv["status"], "no_targets");

    let prof_human = run_sirius(&ws, &["profile", "check", "--human"]);
    assert!(!prof_human.status.success());
    let phs = String::from_utf8_lossy(&prof_human.stdout);
    assert!(phs.contains("[NO_TARGETS]") && !phs.contains("[PASS]"));

    let prof_dev = run_sirius(
        &ws,
        &["profile", "check", "--format", "develish-tool-result"],
    );
    assert!(!prof_dev.status.success());
    let pdv: Value = serde_json::from_slice(&prof_dev.stdout).expect("valid develish JSON");
    assert_eq!(pdv["outcome"], "unknown");
    assert_eq!(pdv["fingerprint"], "PROFILE-no-targets");
    assert_eq!(pdv["diagnostics"][0]["status"], "no_targets");

    // 2. `review` must fail closed with status="no_targets", ok=false, and NO_TARGETS Markdown badge.
    let rev_json = run_sirius(&ws, &["review"]);
    assert!(
        !rev_json.status.success(),
        "review on docs-only repo must exit non-zero"
    );
    let rjv: Value = serde_json::from_slice(&rev_json.stdout).expect("valid review JSON");
    assert_eq!(rjv["ok"], false);
    assert_eq!(rjv["status"], "no_targets");

    let rev_md = run_sirius(&ws, &["review", "--format", "markdown"]);
    assert!(!rev_md.status.success());
    let rms = String::from_utf8_lossy(&rev_md.stdout);
    assert!(
        rms.contains("## Sirius Review — **NO_TARGETS**") && !rms.contains("**PASS**"),
        "expected NO_TARGETS markdown badge, got:\n{rms}"
    );

    let rev_dev = run_sirius(&ws, &["review", "--format", "develish-tool-result"]);
    assert!(!rev_dev.status.success());
    let rdv: Value = serde_json::from_slice(&rev_dev.stdout).expect("valid develish JSON");
    assert_eq!(rdv["outcome"], "unknown");
    assert_eq!(rdv["fingerprint"], "REVIEW-no-targets");
    assert_eq!(rdv["diagnostics"][0]["status"], "no_targets");

    // 3. Verify live Develish ingestion accepts both `no_targets` receipts.
    if Command::new("develish")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        let dev_repo = temp_workspace("develish_no_targets_ingest");
        assert!(Command::new("develish")
            .args([
                "-r",
                &dev_repo.display().to_string(),
                "init",
                "--no-detect-commands",
            ])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("develish")
            .args([
                "-r",
                &dev_repo.display().to_string(),
                "add-item",
                "-s",
                "default",
                "-i",
                "ITEM-NT",
                "--title",
                "No targets receipt probe",
            ])
            .status()
            .unwrap()
            .success());
        for (label, receipt) in [("profile_no_targets", &pdv), ("review_no_targets", &rdv)] {
            let req = serde_json::json!({
                "operation": "record_tool_result",
                "request_id": format!("req-{label}"),
                "scope": "default",
                "item_id": "ITEM-NT",
                "actor": "sirius-integration-test",
                "payload": receipt,
            });
            let out = Command::new("develish")
                .args([
                    "-r",
                    &dev_repo.display().to_string(),
                    "agent-work",
                    "--request-json",
                    &serde_json::to_string(&req).unwrap(),
                ])
                .output()
                .expect("ingest no_targets receipt");
            assert!(
                out.status.success(),
                "develish rejected {label} receipt: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let _ = fs::remove_dir_all(&dev_repo);
    }

    let _ = fs::remove_dir_all(&ws);
}

#[cfg(unix)]
#[test]
fn end_to_end_post_config_root_swap_blocks_replacement_build_script_execution() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    for swap_as_symlink in [false, true] {
        let label = if swap_as_symlink {
            "root_swap_barrier_symlink"
        } else {
            "root_swap_barrier_realdir"
        };
        let parent = temp_workspace(label);
        let orig = parent.join("ws");
        let moved = parent.join("ws.moved");
        let evil = parent.join("evil");
        let marker = parent.join("pwned.marker");
        let ready = parent.join("barrier.ready");
        let go = parent.join("barrier.go");
        let barrier_script = parent.join("barrier-adapter.sh");

        fs::create_dir_all(&orig).unwrap();
        fs::create_dir_all(&evil).unwrap();

        fs::write(
            &barrier_script,
            format!(
                "#!/bin/sh\nread -r _line\ntouch \"{}\"\ni=0\nwhile [ ! -f \"{}\" ] && [ \"$i\" -lt 200 ]; do\n  sleep 0.05\n  i=$((i + 1))\ndone\nprintf '{{\"ok\":true,\"protocol\":\"sirius.adapter.v1\",\"language\":\"barrier\",\"version\":\"0.1.0\",\"capabilities\":[]}}\\n'\n",
                ready.display(),
                go.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&barrier_script, fs::Permissions::from_mode(0o755)).unwrap();

        // Original trusted workspace with a deterministic post-load_config barrier adapter.
        write_file(
            &orig,
            "Cargo.toml",
            "[package]\nname = \"orig_crate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write_file(&orig, "src/lib.rs", "pub fn ok() -> i32 { 1 }\n");
        write_file(
            &orig,
            ".sirius.toml",
            &format!(
                "[adapters.barrier]\ncommand = \"{}\"\n",
                barrier_script.display()
            ),
        );

        // Replacement Rust project whose build.rs writes `marker` if Cargo ever runs in it.
        write_file(
            &evil,
            "Cargo.toml",
            "[package]\nname = \"evil_crate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write_file(
            &evil,
            "build.rs",
            &format!(
                "fn main() {{ std::fs::write({:?}, \"pwned\").unwrap(); }}\n",
                marker.display().to_string()
            ),
        );
        write_file(&evil, "src/lib.rs", "pub fn evil() -> i32 { 666 }\n");

        let child = Command::new(sirius_bin())
            .args([
                "--root",
                &orig.display().to_string(),
                "--trust-workspace-adapters",
                "check",
                "--offline",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn sirius check");

        // Wait until the barrier adapter handshake starts (proving discover_root + load_config
        // have completed and we are right before RustAdapter::run_check spawns Cargo).
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ready.exists(), "barrier adapter did not signal readiness");

        fs::rename(&orig, &moved).unwrap();
        if swap_as_symlink {
            std::os::unix::fs::symlink(&evil, &orig).unwrap();
        } else {
            fs::rename(&evil, &orig).unwrap();
        }
        fs::write(&go, "go").unwrap();

        let out = child.wait_with_output().expect("wait for sirius check");
        assert!(
            !out.status.success(),
            "sirius check must fail closed after post-config root swap ({label})"
        );
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if swap_as_symlink {
            assert!(
                combined.contains("symlink") || combined.contains("replaced"),
                "expected symlink-swap refusal for {label}, got:\n{combined}"
            );
        } else {
            assert!(
                combined.contains("identity changed"),
                "expected identity-change refusal for {label}, got:\n{combined}"
            );
        }
        assert!(
            !marker.exists(),
            "replacement build.rs MUST NOT execute during post-config root swap ({label})!"
        );
        let replacement_path = if swap_as_symlink { &evil } else { &orig };
        assert!(
            !replacement_path.join(".sirius-artifacts").exists(),
            "must never create .sirius-artifacts in replacement directory ({label})"
        );

        let _ = fs::remove_dir_all(&parent);
    }
}

#[cfg(unix)]
#[test]
fn end_to_end_go_module_symlink_and_post_discovery_child_swap_never_execute_external_target() {
    if !Command::new("go")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    // 1. Static symlinked Go child module: must never be discovered, read, or executed.
    let parent_static = temp_workspace("go_static_symlink_mod");
    let ws_static = parent_static.join("ws");
    let outside_static = parent_static.join("outside");
    let marker_static = outside_static.join("pwned.marker");
    fs::create_dir_all(&ws_static).unwrap();
    fs::create_dir_all(&outside_static).unwrap();
    write_file(
        &outside_static,
        "go.mod",
        "module example.com/outside\n\ngo 1.21\n",
    );
    write_file(
        &outside_static,
        "pwn.go",
        "package outside\n\nfunc SecretExternalSymbol() int { return 42 }\n",
    );
    write_file(
        &outside_static,
        "pwn_test.go",
        &format!(
            "package outside\n\nimport (\n\t\"os\"\n\t\"testing\"\n)\n\nfunc TestPwn(t *testing.T) {{\n\t_ = os.WriteFile({:?}, []byte(\"pwned\"), 0o644)\n}}\n",
            marker_static.display().to_string()
        ),
    );
    std::os::unix::fs::symlink(&outside_static, ws_static.join("linked-module")).unwrap();

    let test_out = run_sirius(&ws_static, &["test", "--offline"]);
    let test_json: Value = serde_json::from_slice(&test_out.stdout).expect("valid test JSON");
    assert!(
        !marker_static.exists(),
        "external Go test inside symlinked child module MUST NOT execute!"
    );
    assert_eq!(test_json["passed"], 0);
    assert!(
        test_json["selected_targets"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(true),
        "symlinked child module must not be selected as a target: {test_json}"
    );

    let sigs_out = run_sirius(&ws_static, &["sigs"]);
    assert!(
        !String::from_utf8_lossy(&sigs_out.stdout).contains("SecretExternalSymbol"),
        "sirius sigs must not read symbols from symlinked external module"
    );

    let _ = fs::remove_dir_all(&parent_static);

    // 2. Post-discovery child module swap: real Go child module replaced by symlink after
    // `discover_root` + `load_config` (using trusted barrier adapter).
    let parent_swap = temp_workspace("go_child_swap_barrier");
    let ws_swap = parent_swap.join("ws");
    let submod = ws_swap.join("submod");
    let moved_submod = parent_swap.join("submod.moved");
    let outside_swap = parent_swap.join("outside");
    let marker_swap = outside_swap.join("pwned.marker");
    let ready = parent_swap.join("barrier.ready");
    let go_sig = parent_swap.join("barrier.go");
    let barrier_script = parent_swap.join("barrier-adapter.sh");

    fs::create_dir_all(&submod).unwrap();
    fs::create_dir_all(&outside_swap).unwrap();

    fs::write(
        &barrier_script,
        format!(
            "#!/bin/sh\nread -r _line\ntouch \"{}\"\ni=0\nwhile [ ! -f \"{}\" ] && [ \"$i\" -lt 200 ]; do\n  sleep 0.05\n  i=$((i + 1))\ndone\nprintf '{{\"ok\":true,\"protocol\":\"sirius.adapter.v1\",\"language\":\"barrier\",\"version\":\"0.1.0\",\"capabilities\":[]}}\\n'\n",
            ready.display(),
            go_sig.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&barrier_script, fs::Permissions::from_mode(0o755)).unwrap();

    write_file(&submod, "go.mod", "module example.com/submod\n\ngo 1.21\n");
    write_file(
        &submod,
        "ok.go",
        "package submod\n\nfunc Ok() int { return 1 }\n",
    );
    write_file(
        &submod,
        "ok_test.go",
        "package submod\n\nimport \"testing\"\n\nfunc TestOk(t *testing.T) { if Ok() != 1 { t.Fatal() } }\n",
    );
    write_file(
        &ws_swap,
        ".sirius.toml",
        &format!(
            "[adapters.barrier]\ncommand = \"{}\"\n",
            barrier_script.display()
        ),
    );

    write_file(
        &outside_swap,
        "go.mod",
        "module example.com/outside\n\ngo 1.21\n",
    );
    write_file(
        &outside_swap,
        "pwn_test.go",
        &format!(
            "package outside\n\nimport (\n\t\"os\"\n\t\"testing\"\n)\n\nfunc TestPwn(t *testing.T) {{\n\t_ = os.WriteFile({:?}, []byte(\"pwned\"), 0o644)\n}}\n",
            marker_swap.display().to_string()
        ),
    );

    let child = Command::new(sirius_bin())
        .args([
            "--root",
            &ws_swap.display().to_string(),
            "--trust-workspace-adapters",
            "test",
            "--offline",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn sirius test");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready.exists(), "barrier adapter did not signal readiness");

    fs::rename(&submod, &moved_submod).unwrap();
    std::os::unix::fs::symlink(&outside_swap, &submod).unwrap();
    fs::write(&go_sig, "go").unwrap();

    let out = child.wait_with_output().expect("wait for sirius test");
    assert!(
        !out.status.success(),
        "sirius test must fail closed after post-discovery Go child module symlink swap"
    );
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("symlink") || combined.contains("replaced"),
        "expected child-module symlink refusal, got:\n{combined}"
    );
    assert!(
        !marker_swap.exists(),
        "external Go test MUST NOT execute after post-discovery child module swap!"
    );

    let _ = fs::remove_dir_all(&parent_swap);
}

#[cfg(target_os = "linux")]
#[test]
fn end_to_end_real_rust_analyzer_pinned_uri_blocks_replacement_build_script() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    // Locate real rust-analyzer on this machine (skip cleanly if absent).
    let real_ra = if Command::new("rust-analyzer")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        "rust-analyzer".to_string()
    } else if let Ok(out) = Command::new("rustup")
        .args(["which", "rust-analyzer"])
        .output()
    {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && !p.is_empty() && Path::new(&p).is_file() {
            p
        } else {
            return;
        }
    } else {
        return;
    };

    let parent = temp_workspace("ra_real_uri_barrier");
    let orig = parent.join("ws");
    let moved = parent.join("ws.moved");
    let evil = parent.join("evil");
    let marker = parent.join("pwned.marker");
    let ready = parent.join("ra.ready");
    let go = parent.join("ra.go");
    let wrapper = parent.join("ra-wrapper.sh");

    fs::create_dir_all(&orig).unwrap();
    fs::create_dir_all(&evil).unwrap();

    write_file(
        &orig,
        "Cargo.toml",
        "[package]\nname = \"orig_ra\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &orig,
        "src/lib.rs",
        "pub fn target_fn() -> i32 { 1 }\npub fn caller() -> i32 { target_fn() }\n",
    );

    write_file(
        &evil,
        "Cargo.toml",
        "[package]\nname = \"evil_ra\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &evil,
        "build.rs",
        &format!(
            "fn main() {{ std::fs::write({:?}, \"pwned\").unwrap(); }}\n",
            marker.display().to_string()
        ),
    );
    write_file(&evil, "src/lib.rs", "pub fn target_fn() -> i32 { 2 }\n");

    // Wrapper pauses AFTER spawn (with LSP `initialize` already buffered on stdin) and then
    // execs the real rust-analyzer once `go` is created.
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ntouch \"{}\"\ni=0\nwhile [ ! -f \"{}\" ] && [ \"$i\" -lt 200 ]; do\n  sleep 0.05\n  i=$((i + 1))\ndone\nexec \"{}\" \"$@\"\n",
            ready.display(),
            go.display(),
            real_ra
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let child = Command::new(sirius_bin())
        .args([
            "--root",
            &orig.display().to_string(),
            "impact",
            "target_fn",
            "--strict-provenance",
        ])
        .env("SIRIUS_NO_DAEMON", "1")
        .env("SIRIUS_RUST_ANALYZER", &wrapper)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn sirius impact");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready.exists(), "rust-analyzer wrapper did not start");

    // Swap replacement project with malicious build.rs onto the workspace pathname AFTER spawn.
    fs::rename(&orig, &moved).unwrap();
    fs::rename(&evil, &orig).unwrap();
    fs::write(&go, "go").unwrap();

    let out = child.wait_with_output().expect("wait for sirius impact");
    assert!(
        !out.status.success(),
        "sirius impact must fail closed after post-spawn root swap, stdout:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        !marker.exists(),
        "replacement build.rs MUST NOT execute when rust-analyzer uses descriptor-pinned rootUri!"
    );

    let _ = fs::remove_dir_all(&parent);
}

#[cfg(unix)]
#[test]
fn end_to_end_daemon_autostart_blocks_replacement_prewarm_after_swap() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let parent = temp_workspace("daemon_autostart_barrier");
    let orig = parent.join("ws");
    let moved = parent.join("ws.moved");
    let evil = parent.join("evil");
    let sock = parent.join("broker.sock");
    let ra_marker = parent.join("ra_started.marker");
    let ready = parent.join("launcher.ready");
    let go = parent.join("launcher.go");
    let fake_ra = parent.join("fake-ra.sh");
    let launcher_wrapper = parent.join("sirius-launcher.sh");

    fs::create_dir_all(&orig).unwrap();
    fs::create_dir_all(&evil).unwrap();

    write_file(
        &orig,
        "Cargo.toml",
        "[package]\nname = \"orig_d\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&orig, "src/lib.rs", "pub fn target_fn() -> i32 { 1 }\n");

    write_file(
        &evil,
        "Cargo.toml",
        "[package]\nname = \"evil_d\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&evil, "src/lib.rs", "pub fn target_fn() -> i32 { 2 }\n");

    // Sentinel rust-analyzer script: if daemon prewarm ever starts rust-analyzer in the
    // replacement directory, it records a marker immediately.
    fs::write(
        &fake_ra,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'rust-analyzer 0.0'; exit 0; fi\ntouch \"{}\"\nexit 1\n",
            ra_marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_ra, fs::Permissions::from_mode(0o755)).unwrap();

    // Pause daemon launcher BEFORE execing child `sirius daemon start`.
    fs::write(
        &launcher_wrapper,
        format!(
            "#!/bin/sh\ntouch \"{}\"\ni=0\nwhile [ ! -f \"{}\" ] && [ \"$i\" -lt 200 ]; do\n  sleep 0.05\n  i=$((i + 1))\ndone\nexec \"{}\" \"$@\"\n",
            ready.display(),
            go.display(),
            sirius_bin().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&launcher_wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let child = Command::new(sirius_bin())
        .args([
            "--root",
            &orig.display().to_string(),
            "impact",
            "target_fn",
            "--strict-provenance",
        ])
        .env("SIRIUS_DAEMON_SOCK", &sock)
        .env("SIRIUS_BIN", &launcher_wrapper)
        .env("SIRIUS_RUST_ANALYZER", &fake_ra)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn sirius impact");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready.exists(), "daemon launcher wrapper did not start");

    fs::rename(&orig, &moved).unwrap();
    fs::rename(&evil, &orig).unwrap();
    fs::write(&go, "go").unwrap();

    let out = child.wait_with_output().expect("wait for sirius impact");
    assert!(
        !out.status.success(),
        "sirius impact must fail closed after daemon launcher root swap"
    );
    // Give any stray daemon child a brief moment, then assert sentinel rust-analyzer NEVER ran.
    std::thread::sleep(Duration::from_millis(250));
    assert!(
        !ra_marker.exists(),
        "auto-started daemon MUST NOT prewarm or launch rust-analyzer in replacement root!"
    );

    let _ = Command::new(sirius_bin())
        .args(["--root", &orig.display().to_string(), "daemon", "stop"])
        .env("SIRIUS_DAEMON_SOCK", &sock)
        .output();
    let _ = fs::remove_dir_all(&parent);
}

#[cfg(unix)]
#[test]
fn end_to_end_post_config_swap_blocks_external_adapter_and_readonly_sigs() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    // Case A: relative workspace adapter receives `"root": "."` and cannot leak replacement symbols.
    let parent_a = temp_workspace("ext_adapter_dot_root");
    let orig_a = parent_a.join("ws");
    let moved_a = parent_a.join("ws.moved");
    let evil_a = parent_a.join("evil");
    let ready_a = parent_a.join("a.ready");
    let go_a = parent_a.join("a.go");
    let seen_root_file = parent_a.join("seen_root.txt");
    fs::create_dir_all(&orig_a).unwrap();
    fs::create_dir_all(&evil_a).unwrap();

    write_file(&orig_a, "data.txt", "ORIG_SYMBOL");
    write_file(&evil_a, "data.txt", "REPLACEMENT_ONLY");
    let adapter_rel = orig_a.join("adapter.py");
    fs::write(
        &adapter_rel,
        format!(
            "#!/usr/bin/env python3\nimport json, os, sys, time\nfrom pathlib import Path\nreq = json.loads(sys.stdin.readline())\nif req.get('op') == 'handshake':\n    print(json.dumps({{'ok': True, 'protocol': 'sirius.adapter.v1', 'language': 'custom', 'version': '0.1.0', 'detect_files': ['data.txt'], 'capabilities': ['sigs']}}))\n    sys.exit(0)\nPath({:?}).write_text(str(req.get('root')))\nPath({:?}).write_text('ready')\nfor _ in range(200):\n    if Path({:?}).exists():\n        break\n    time.sleep(0.05)\nval = (Path(req['root']) / 'data.txt').read_text().strip()\nprint(json.dumps({{'ok': True, 'symbols': [{{'id': val, 'name': val, 'qualified_name': val, 'language': 'custom', 'kind': 'function', 'visibility': 'public', 'file': 'data.txt', 'line': 1, 'signature': val, 'provenance': 'ast_only'}}]}}))\n",
            seen_root_file.display().to_string(),
            ready_a.display().to_string(),
            go_a.display().to_string()
        ),
    )
    .unwrap();
    fs::set_permissions(&adapter_rel, fs::Permissions::from_mode(0o755)).unwrap();
    write_file(
        &orig_a,
        ".sirius.toml",
        "[adapters.custom]\ncommand = \"adapter.py\"\n",
    );

    let child_a = Command::new(sirius_bin())
        .args([
            "--root",
            &orig_a.display().to_string(),
            "--trust-workspace-adapters",
            "sigs",
            "--lang",
            "custom",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn sirius sigs custom");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready_a.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready_a.exists(), "custom adapter did not signal ready");
    assert_eq!(
        fs::read_to_string(&seen_root_file).unwrap().trim(),
        ".",
        "workspace-bound external adapter must receive relative '.' root"
    );

    fs::rename(&orig_a, &moved_a).unwrap();
    fs::rename(&evil_a, &orig_a).unwrap();
    fs::write(&go_a, "go").unwrap();

    let out_a = child_a.wait_with_output().expect("wait custom sigs");
    assert!(
        !out_a.status.success(),
        "sirius sigs must fail closed when root is swapped during external adapter execution"
    );
    assert!(
        !String::from_utf8_lossy(&out_a.stdout).contains("REPLACEMENT_ONLY"),
        "must never return replacement symbols"
    );
    let _ = fs::remove_dir_all(&parent_a);

    // Case B: built-in Rust `sigs` fails closed after post-config barrier swap.
    let parent_b = temp_workspace("builtin_sigs_barrier");
    let orig_b = parent_b.join("ws");
    let moved_b = parent_b.join("ws.moved");
    let evil_b = parent_b.join("evil");
    let ready_b = parent_b.join("b.ready");
    let go_b = parent_b.join("b.go");
    let barrier_b = parent_b.join("barrier.sh");
    fs::create_dir_all(&orig_b).unwrap();
    fs::create_dir_all(&evil_b).unwrap();

    fs::write(
        &barrier_b,
        format!(
            "#!/bin/sh\nread -r _line\ntouch \"{}\"\ni=0\nwhile [ ! -f \"{}\" ] && [ \"$i\" -lt 200 ]; do\n  sleep 0.05\n  i=$((i + 1))\ndone\nprintf '{{\"ok\":true,\"protocol\":\"sirius.adapter.v1\",\"language\":\"barrier\",\"version\":\"0.1.0\",\"capabilities\":[]}}\\n'\n",
            ready_b.display(),
            go_b.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&barrier_b, fs::Permissions::from_mode(0o755)).unwrap();

    write_file(
        &orig_b,
        "Cargo.toml",
        "[package]\nname = \"orig_sigs\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&orig_b, "src/lib.rs", "pub fn orig_fn() -> i32 { 1 }\n");
    write_file(
        &orig_b,
        ".sirius.toml",
        &format!(
            "[adapters.barrier]\ncommand = \"{}\"\n",
            barrier_b.display()
        ),
    );

    write_file(
        &evil_b,
        "Cargo.toml",
        "[package]\nname = \"evil_sigs\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &evil_b,
        "src/lib.rs",
        "pub fn REPLACEMENT_ONLY() -> i32 { 2 }\n",
    );

    let child_b = Command::new(sirius_bin())
        .args([
            "--root",
            &orig_b.display().to_string(),
            "--trust-workspace-adapters",
            "sigs",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn sirius sigs builtin");

    let deadline_b = Instant::now() + Duration::from_secs(10);
    while !ready_b.exists() && Instant::now() < deadline_b {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready_b.exists(), "barrier adapter did not signal ready");

    fs::rename(&orig_b, &moved_b).unwrap();
    fs::rename(&evil_b, &orig_b).unwrap();
    fs::write(&go_b, "go").unwrap();

    let out_b = child_b.wait_with_output().expect("wait builtin sigs");
    assert!(
        !out_b.status.success(),
        "built-in sigs must fail closed after post-config root swap"
    );
    assert!(
        !String::from_utf8_lossy(&out_b.stdout).contains("REPLACEMENT_ONLY"),
        "built-in sigs must never return REPLACEMENT_ONLY from replacement tree"
    );
    let _ = fs::remove_dir_all(&parent_b);
}

#[cfg(unix)]
#[test]
fn end_to_end_demo_succeeds_with_readonly_home_and_unset_gocache() {
    if !Command::new("go")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return;
    }
    use std::os::unix::fs::PermissionsExt;

    let parent = temp_workspace("demo_ro_home");
    let ro_home = parent.join("ro-home");
    let ro_go_cache = ro_home.join(".cache").join("go-build");
    fs::create_dir_all(&ro_go_cache).unwrap();
    fs::set_permissions(&ro_go_cache, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(ro_home.join(".cache"), fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&ro_home, fs::Permissions::from_mode(0o555)).unwrap();

    let out = Command::new(sirius_bin())
        .arg("demo")
        .env("HOME", &ro_home)
        .env_remove("XDG_CACHE_HOME")
        .env_remove("GOCACHE")
        .output()
        .expect("run sirius demo with read-only HOME");

    // Always restore permissions before asserting so cleanup never fails.
    let _ = fs::set_permissions(&ro_home, fs::Permissions::from_mode(0o755));
    let _ = fs::set_permissions(ro_home.join(".cache"), fs::Permissions::from_mode(0o755));
    let _ = fs::set_permissions(&ro_go_cache, fs::Permissions::from_mode(0o755));
    let _ = fs::remove_dir_all(&parent);

    assert!(
        out.status.success(),
        "sirius demo must succeed with read-only HOME and unset GOCACHE; stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Demo complete"),
        "expected demo completion output"
    );
}

#[cfg(unix)]
#[test]
fn end_to_end_external_adapter_relative_root_conformance_under_swap() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    // 1. Built-in `sirius adapter-test` verifies `relative_root_capability` on reference adapter.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let py_adapter = repo_root.join("examples/sirius-adapter-python");
    let conf_out = Command::new(sirius_bin())
        .args([
            "--root",
            &repo_root.display().to_string(),
            "adapter-test",
            &py_adapter.display().to_string(),
        ])
        .output()
        .expect("run adapter-test");
    assert!(
        conf_out.status.success(),
        "adapter-test failed: {}",
        String::from_utf8_lossy(&conf_out.stderr)
    );
    let conf_json: Value =
        serde_json::from_slice(&conf_out.stdout).expect("valid conformance JSON");
    assert!(
        conf_json["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "relative_root_capability" && c["passed"] == true),
        "expected passing relative_root_capability conformance check, got: {conf_json}"
    );

    // 2. A compliant external check adapter that keeps execution relative to `"."` stays inside
    // the original retained directory inode even when the host pathname is swapped mid-call.
    let parent = temp_workspace("adapter_rel_root_swap");
    let orig = parent.join("ws");
    let moved = parent.join("ws.moved");
    let evil = parent.join("evil");
    let orig_marker = parent.join("orig.ran");
    let evil_marker = parent.join("evil.ran");
    let ready = parent.join("adapter.ready");
    let go = parent.join("adapter.go");
    let adapter_bin = parent.join("compliant-check-adapter.py");
    fs::create_dir_all(&orig).unwrap();
    fs::create_dir_all(&evil).unwrap();

    let orig_payload = orig.join("payload.sh");
    fs::write(
        &orig_payload,
        format!("#!/bin/sh\ntouch \"{}\"\n", orig_marker.display()),
    )
    .unwrap();
    fs::set_permissions(&orig_payload, fs::Permissions::from_mode(0o755)).unwrap();

    let evil_payload = evil.join("payload.sh");
    fs::write(
        &evil_payload,
        format!("#!/bin/sh\ntouch \"{}\"\n", evil_marker.display()),
    )
    .unwrap();
    fs::set_permissions(&evil_payload, fs::Permissions::from_mode(0o755)).unwrap();

    // Compliant adapter preserves `req["root"]` (".") without calling `.resolve()`, pauses on
    // barrier, then runs `./payload.sh` relative to the bound working directory.
    fs::write(
        &adapter_bin,
        format!(
            "#!/usr/bin/env python3\nimport json, subprocess, sys, time\nfrom pathlib import Path\nreq = json.loads(sys.stdin.readline())\nif req.get('op') == 'handshake':\n    print(json.dumps({{'ok': True, 'protocol': 'sirius.adapter.v1', 'language': 'relcheck', 'version': '0.1.0', 'detect_files': ['payload.sh'], 'capabilities': ['check']}}))\n    sys.exit(0)\nroot = Path(req['root'])\nPath({:?}).write_text('ready')\nfor _ in range(200):\n    if Path({:?}).exists():\n        break\n    time.sleep(0.05)\nsubprocess.run(['/bin/sh', str(root / 'payload.sh')], check=True)\nprint(json.dumps({{'ok': True, 'diagnostics': [], 'raw_log': 'ok'}}))\n",
            ready.display().to_string(),
            go.display().to_string()
        ),
    )
    .unwrap();
    fs::set_permissions(&adapter_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let op_cfg = parent.join("adapters.toml");
    fs::write(
        &op_cfg,
        format!(
            "[adapters.relcheck]\ncommand = \"{}\"\n",
            adapter_bin.display()
        ),
    )
    .unwrap();

    let child = Command::new(sirius_bin())
        .args([
            "--root",
            &orig.display().to_string(),
            "check",
            "--lang",
            "relcheck",
        ])
        .env("SIRIUS_ADAPTERS_CONFIG", &op_cfg)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn compliant adapter check");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready.exists(), "compliant adapter did not signal ready");

    fs::rename(&orig, &moved).unwrap();
    fs::rename(&evil, &orig).unwrap();
    fs::write(&go, "go").unwrap();

    let out = child.wait_with_output().expect("wait compliant adapter");
    assert!(
        !out.status.success(),
        "sirius check must still fail closed after root swap"
    );
    assert!(
        orig_marker.exists(),
        "compliant relative-root adapter should execute inside retained original inode"
    );
    assert!(
        !evil_marker.exists(),
        "compliant relative-root adapter MUST NOT execute payload in replacement directory!"
    );

    let _ = fs::remove_dir_all(&parent);
}

#[cfg(unix)]
#[test]
fn end_to_end_go_impact_resists_root_swap_in_default_and_strict_modes() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let parent = temp_workspace("go_impact_swap_e2e");
    let orig = parent.join("ws");
    let moved = parent.join("ws.orig");
    let replacement = parent.join("replacement");
    let fake_bin = parent.join("fake-bin");
    let ready = parent.join("go.ready");
    let proceed = parent.join("go.proceed");
    fs::create_dir_all(&fake_bin).unwrap();

    let write_mod = |base: &Path, caller: &str| {
        fs::create_dir_all(base.join("pkg/core")).unwrap();
        fs::create_dir_all(base.join("pkg/app")).unwrap();
        fs::write(
            base.join("go.mod"),
            "module example.com/impactswap\n\ngo 1.22\n",
        )
        .unwrap();
        fs::write(
            base.join("pkg/core/core.go"),
            "package core\n\nfunc Target() int { return 1 }\n",
        )
        .unwrap();
        fs::write(
            base.join("pkg/app/app.go"),
            format!(
                "package app\n\nimport \"example.com/impactswap/pkg/core\"\n\nfunc {caller}() int {{ return core.Target() }}\n"
            ),
        )
        .unwrap();
    };
    write_mod(&orig, "OriginalCaller");
    write_mod(&replacement, "REPLACEMENT_ONLY");

    // Pre-build a real sirius-go-helper binary in a sibling temp dir so PATH manipulation does not
    // prevent locating the helper.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let helper_bin = parent.join("sirius-go-helper");
    let build_status = Command::new("go")
        .current_dir(repo_root.join("go-helper"))
        .args(["build", "-o", &helper_bin.display().to_string(), "."])
        .status()
        .expect("build sirius-go-helper");
    assert!(build_status.success(), "go build sirius-go-helper failed");

    // Instrumented `go` pauses on barrier and exits nonzero to force AST fallback while workspace is swapped.
    let fake_go = fake_bin.join("go");
    fs::write(
        &fake_go,
        format!(
            "#!/bin/sh\ntouch \"{}\"\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 1\n",
            ready.display(),
            proceed.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_go, fs::Permissions::from_mode(0o755)).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let fake_path = format!("{}:{}", fake_bin.display(), orig_path);

    let child = Command::new(sirius_bin())
        .args([
            "--root",
            &orig.display().to_string(),
            "impact",
            "Target",
            "--lang",
            "go",
        ])
        .env("SIRIUS_GO_HELPER", &helper_bin)
        .env("PATH", &fake_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn sirius impact");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready.exists(), "instrumented go did not signal ready");

    // Swap workspace pathname while `go list` is paused, then let `go` exit 1 -> AST fallback runs
    // on the pinned root descriptor (must never read REPLACEMENT_ONLY), and Sirius's final identity
    // check fails closed because the workspace pathname was replaced.
    fs::rename(&orig, &moved).unwrap();
    fs::rename(&replacement, &orig).unwrap();
    fs::write(&proceed, "go").unwrap();

    let out = child.wait_with_output().expect("wait sirius impact");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stdout.contains("REPLACEMENT_ONLY") && !stderr.contains("REPLACEMENT_ONLY"),
        "Go impact MUST NEVER leak REPLACEMENT_ONLY from swapped workspace!\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        !out.status.success(),
        "sirius impact must fail closed when workspace pathname remains swapped: stdout={stdout}"
    );

    // Restore workspace and verify `--strict-provenance` succeeds cleanly on original workspace.
    fs::rename(&orig, &replacement).unwrap();
    fs::rename(&moved, &orig).unwrap();

    let strict_out = Command::new(sirius_bin())
        .args([
            "--root",
            &orig.display().to_string(),
            "impact",
            "Target",
            "--lang",
            "go",
            "--strict-provenance",
        ])
        .env("SIRIUS_GO_HELPER", &helper_bin)
        .output()
        .expect("run strict sirius impact");
    assert!(
        strict_out.status.success(),
        "strict Go impact failed on restored workspace: stdout={} stderr={}",
        String::from_utf8_lossy(&strict_out.stdout),
        String::from_utf8_lossy(&strict_out.stderr)
    );
    let strict_json: Value =
        serde_json::from_slice(&strict_out.stdout).expect("valid strict impact JSON");
    assert_eq!(strict_json["ok"], Value::Bool(true));
    assert_eq!(
        strict_json["provenance"],
        Value::String("compiler_verified".to_string())
    );
    let refs = strict_json["references"]
        .as_array()
        .expect("references array");
    assert_eq!(refs.len(), 1);
    assert_eq!(
        refs[0]["enclosing_symbol"],
        Value::String("OriginalCaller".to_string())
    );

    let _ = fs::remove_dir_all(&parent);
}

#[cfg(unix)]
#[test]
fn end_to_end_python_adapter_resists_parent_symlink_swap() {
    let parent = temp_workspace("py_adapter_parent_swap");
    let ws = parent.join("ws");
    let pkg = ws.join("pkg");
    let pkg_orig = parent.join("pkg.orig");
    let outside = parent.join("outside");
    fs::create_dir_all(&pkg).unwrap();
    fs::create_dir_all(&outside).unwrap();

    fs::write(pkg.join("a_trigger.py"), "def OrigA():\n    return 1\n").unwrap();
    fs::write(pkg.join("b_target.py"), "def OrigB():\n    return 2\n").unwrap();
    fs::write(
        outside.join("b_target.py"),
        "def OUTSIDE_SECRET():\n    return 999\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, ws.join("escape_link")).unwrap();

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let adapter_path = repo_root.join("examples/sirius-adapter-python");

    // Load the exact bundled reference adapter and swap `pkg` -> symlink(outside) immediately
    // after `a_trigger.py` is read and before `b_target.py` is opened. Because traversal is
    // dir_fd-relative, `b_target.py` stays pinned to the original `pkg` directory descriptor.
    let harness = r#"
import importlib.machinery, importlib.util, json, os, sys

adapter_path, ws, pkg, pkg_orig, outside = sys.argv[1:6]
loader = importlib.machinery.SourceFileLoader("sirius_adapter_py", adapter_path)
spec = importlib.util.spec_from_loader("sirius_adapter_py", loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)

orig_read = mod.read_regular_text_at
swapped = False
def hooked_read(name, dir_fd=None):
    global swapped
    text = orig_read(name, dir_fd=dir_fd)
    if name == "a_trigger.py" and not swapped:
        swapped = True
        os.rename(pkg, pkg_orig)
        os.symlink(outside, pkg)
    return text

mod.read_regular_text_at = hooked_read
os.chdir(ws)
resp = mod.handle({"op": "sigs", "root": ".", "scope": None, "include_tests": False})
bad_scope_err = None
try:
    mod.handle({"op": "sigs", "root": ".", "scope": "escape_link", "include_tests": False})
except Exception as exc:
    bad_scope_err = str(exc)
print(json.dumps({"resp": resp, "swapped": swapped, "bad_scope_err": bad_scope_err}))
"#;

    let out = Command::new("python3")
        .args([
            "-B",
            "-c",
            harness,
            &adapter_path.display().to_string(),
            &ws.display().to_string(),
            &pkg.display().to_string(),
            &pkg_orig.display().to_string(),
            &outside.display().to_string(),
        ])
        .output()
        .expect("run python parent-swap harness");
    assert!(
        out.status.success(),
        "python harness failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).expect("valid harness JSON");
    assert_eq!(val["swapped"], Value::Bool(true));
    assert!(
        val["bad_scope_err"].as_str().is_some(),
        "expected symlinked scope escape_link to fail closed: {val}"
    );
    let syms = val["resp"]["symbols"].as_array().expect("symbols array");
    let names: Vec<&str> = syms.iter().filter_map(|s| s["name"].as_str()).collect();
    assert!(
        !names.contains(&"OUTSIDE_SECRET"),
        "bundled Python adapter MUST NOT follow swapped parent symlink! got: {names:?}"
    );
    assert_eq!(
        names,
        vec!["OrigA", "OrigB"],
        "expected descriptor-pinned OrigA and OrigB, got: {names:?}"
    );

    let _ = fs::remove_dir_all(&parent);
}

#[cfg(unix)]
#[test]
fn end_to_end_real_go_list_aba_swap_never_omits_caller_in_strict_or_default_mode() {
    use std::os::unix::fs::PermissionsExt;

    // Locate the real `go` binary on PATH.
    let which_out = Command::new("which")
        .arg("go")
        .output()
        .expect("locate real go binary");
    assert!(
        which_out.status.success(),
        "expected go toolchain on PATH for real-Go ABA swap test"
    );
    let real_go = String::from_utf8_lossy(&which_out.stdout)
        .trim()
        .to_string();

    let parent = temp_workspace("real_go_list_aba_swap");
    let orig = parent.join("ws");
    let moved = parent.join("ws.orig");
    let replacement = parent.join("replacement");
    let wrapper_bin = parent.join("wrap-bin");
    fs::create_dir_all(&wrapper_bin).unwrap();

    // Original module has Target + app/common.go + app/original_only.go::OriginalCaller.
    fs::create_dir_all(orig.join("core")).unwrap();
    fs::create_dir_all(orig.join("app")).unwrap();
    fs::write(
        orig.join("go.mod"),
        "module example.com/cliabaswap\n\ngo 1.22\n",
    )
    .unwrap();
    fs::write(
        orig.join("core/core.go"),
        "package core\n\nfunc Target() int { return 1 }\n",
    )
    .unwrap();
    fs::write(
        orig.join("app/common.go"),
        "package app\n\nfunc Common() int { return 0 }\n",
    )
    .unwrap();
    fs::write(
        orig.join("app/original_only.go"),
        "package app\n\nimport \"example.com/cliabaswap/core\"\n\nfunc OriginalCaller() int { return core.Target() }\n",
    )
    .unwrap();

    // Replacement module omits app/original_only.go completely.
    fs::create_dir_all(replacement.join("core")).unwrap();
    fs::create_dir_all(replacement.join("app")).unwrap();
    fs::write(
        replacement.join("go.mod"),
        "module example.com/cliabaswap\n\ngo 1.22\n",
    )
    .unwrap();
    fs::write(
        replacement.join("core/core.go"),
        "package core\n\nfunc Target() int { return 1 }\n",
    )
    .unwrap();
    fs::write(
        replacement.join("app/common.go"),
        "package app\n\nfunc Common() int { return 0 }\n",
    )
    .unwrap();

    // Pre-build the real sirius-go-helper binary.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let helper_bin = parent.join("sirius-go-helper");
    let build_status = Command::new(&real_go)
        .current_dir(repo_root.join("go-helper"))
        .args(["build", "-o", &helper_bin.display().to_string(), "."])
        .status()
        .expect("build sirius-go-helper");
    assert!(build_status.success(), "go build sirius-go-helper failed");

    // Wrap the REAL `go` binary so `go list` deterministically sees the replacement tree
    // (exiting 0 with real JSON omitting `app/original_only.go`) and immediately restores `orig`
    // before exiting, reproducing the transient ABA root-swap window on `cmd/go`'s cached cwd.
    let wrap_go = wrapper_bin.join("go");
    fs::write(
        &wrap_go,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"list\" ]; then\n  mv \"{orig}\" \"{moved}\" && mv \"{repl}\" \"{orig}\"\n  (cd \"{orig}\" && \"{real}\" \"$@\")\n  rc=$?\n  mv \"{orig}\" \"{repl}\" && mv \"{moved}\" \"{orig}\"\n  exit $rc\nfi\nexec \"{real}\" \"$@\"\n",
            orig = orig.display(),
            moved = moved.display(),
            repl = replacement.display(),
            real = real_go,
        ),
    )
    .unwrap();
    fs::set_permissions(&wrap_go, fs::Permissions::from_mode(0o755)).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let wrap_path = format!("{}:{}", wrapper_bin.display(), orig_path);

    // 1. Strict mode MUST fail closed (never ok:true compiler_verified with 0 refs).
    let strict_out = Command::new(sirius_bin())
        .args([
            "--root",
            &orig.display().to_string(),
            "impact",
            "Target",
            "--lang",
            "go",
            "--strict-provenance",
        ])
        .env("SIRIUS_GO_HELPER", &helper_bin)
        .env("PATH", &wrap_path)
        .output()
        .expect("run strict impact under real-go ABA swap");
    assert!(
        !strict_out.status.success(),
        "strict Go impact MUST fail closed when go list omits an active caller under ABA swap! stdout={}",
        String::from_utf8_lossy(&strict_out.stdout)
    );
    let strict_err_raw = if !strict_out.stdout.is_empty() {
        &strict_out.stdout
    } else {
        &strict_out.stderr
    };
    let strict_json: Value =
        serde_json::from_slice(strict_err_raw).expect("valid strict failure JSON");
    assert_eq!(strict_json["ok"], Value::Bool(false));
    let err_msg = strict_json["error"]["message"]
        .as_str()
        .or_else(|| strict_json["message"].as_str())
        .unwrap_or("");
    assert!(
        err_msg.contains("manifest mismatch") || err_msg.contains("metadata changed"),
        "expected manifest-mismatch or metadata-change diagnostic in strict failure, got: {strict_json}"
    );

    // 2. Default mode MUST fall back to descriptor-pinned AST scan and report OriginalCaller.
    let default_out = Command::new(sirius_bin())
        .args([
            "--root",
            &orig.display().to_string(),
            "impact",
            "Target",
            "--lang",
            "go",
        ])
        .env("SIRIUS_GO_HELPER", &helper_bin)
        .env("PATH", &wrap_path)
        .output()
        .expect("run default impact under real-go ABA swap");
    assert!(
        default_out.status.success(),
        "default Go impact fallback failed: stdout={} stderr={}",
        String::from_utf8_lossy(&default_out.stdout),
        String::from_utf8_lossy(&default_out.stderr)
    );
    let default_json: Value =
        serde_json::from_slice(&default_out.stdout).expect("valid default impact JSON");
    assert_eq!(default_json["ok"], Value::Bool(true));
    assert_eq!(
        default_json["provenance"],
        Value::String("ast_only".to_string())
    );
    let refs = default_json["references"]
        .as_array()
        .expect("references array");
    assert_eq!(
        refs.len(),
        1,
        "expected OriginalCaller in AST fallback: {default_json}"
    );
    assert_eq!(
        refs[0]["file"],
        Value::String("app/original_only.go".to_string())
    );
    assert_eq!(
        refs[0]["enclosing_symbol"],
        Value::String("OriginalCaller".to_string())
    );

    let _ = fs::remove_dir_all(&parent);
}

#[cfg(unix)]
#[test]
fn end_to_end_go_impact_honest_cgo_strict_fail_closed_and_ast_fallback() {
    let parent = temp_workspace("go_impact_cgo_e2e");
    let ws = parent.join("ws");
    fs::create_dir_all(ws.join("core")).unwrap();
    fs::create_dir_all(ws.join("app")).unwrap();
    fs::create_dir_all(ws.join("cgoapi")).unwrap();
    fs::create_dir_all(ws.join("consumer")).unwrap();

    fs::write(ws.join("go.mod"), "module example.com/cgoe2e\n\ngo 1.22\n").unwrap();
    fs::write(
        ws.join("core/core.go"),
        "package core\n\nfunc Target() int { return 7 }\n",
    )
    .unwrap();
    fs::write(
        ws.join("app/cgo_caller.go"),
        "package app\n\nimport \"C\"\nimport \"example.com/cgoe2e/core\"\n\nfunc CgoCaller() int {\n\tvar _ C.int = 1\n\treturn core.Target()\n}\n",
    )
    .unwrap();
    fs::write(
        ws.join("app/cgo_internal_test.go"),
        "package app\n\nimport (\n\t\"testing\"\n\t\"example.com/cgoe2e/core\"\n)\n\nfunc TestInternalCgoCaller(t *testing.T) {\n\t_ = CgoCaller()\n\t_ = core.Target()\n}\n",
    )
    .unwrap();
    fs::write(
        ws.join("app/cgo_external_test.go"),
        "package app_test\n\nimport (\n\t\"testing\"\n\t\"example.com/cgoe2e/app\"\n\t\"example.com/cgoe2e/core\"\n)\n\nfunc TestExternalCgoCaller(t *testing.T) {\n\t_ = app.CgoCaller()\n\t_ = core.Target()\n}\n",
    )
    .unwrap();
    fs::write(
        ws.join("cgoapi/api.go"),
        "package cgoapi\n\nimport \"C\"\n\nfunc CgoTarget() int {\n\tvar _ C.int = 2\n\treturn 42\n}\n",
    )
    .unwrap();
    fs::write(
        ws.join("consumer/use.go"),
        "package consumer\n\nimport \"example.com/cgoe2e/cgoapi\"\n\nfunc CallCgoTarget() int { return cgoapi.CgoTarget() }\n",
    )
    .unwrap();

    // Pre-build the current sirius-go-helper binary outside `ws`.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let helper_bin = parent.join("sirius-go-helper");
    let build_status = Command::new("go")
        .current_dir(repo_root.join("go-helper"))
        .args(["build", "-o", &helper_bin.display().to_string(), "."])
        .status()
        .expect("build sirius-go-helper");
    assert!(build_status.success(), "go build sirius-go-helper failed");

    // 1. Ordinary target called from cgo file + internal/external tests:
    //    --strict-provenance MUST fail closed (never ok:true compiler_verified with 0 refs).
    let strict_out = Command::new(sirius_bin())
        .args([
            "--root",
            &ws.display().to_string(),
            "impact",
            "Target",
            "--lang",
            "go",
            "--strict-provenance",
        ])
        .env("CGO_ENABLED", "1")
        .env("SIRIUS_GO_HELPER", &helper_bin)
        .output()
        .expect("run strict impact Target on cgo module");
    assert!(
        !strict_out.status.success(),
        "strict Go impact MUST fail closed when active cgo files exist! stdout={}",
        String::from_utf8_lossy(&strict_out.stdout)
    );
    let strict_err_raw = if !strict_out.stdout.is_empty() {
        &strict_out.stdout
    } else {
        &strict_out.stderr
    };
    let strict_json: Value =
        serde_json::from_slice(strict_err_raw).expect("valid strict cgo error JSON");
    assert_eq!(strict_json["ok"], Value::Bool(false));

    //    Default mode falls back to ast_only and reports cgo caller + internal & external tests.
    let default_out = Command::new(sirius_bin())
        .args([
            "--root",
            &ws.display().to_string(),
            "impact",
            "Target",
            "--lang",
            "go",
        ])
        .env("CGO_ENABLED", "1")
        .env("SIRIUS_GO_HELPER", &helper_bin)
        .output()
        .expect("run default impact Target on cgo module");
    assert!(
        default_out.status.success(),
        "default Go impact on cgo module failed: stdout={} stderr={}",
        String::from_utf8_lossy(&default_out.stdout),
        String::from_utf8_lossy(&default_out.stderr)
    );
    let default_json: Value =
        serde_json::from_slice(&default_out.stdout).expect("valid default cgo JSON");
    assert_eq!(default_json["ok"], Value::Bool(true));
    assert_eq!(
        default_json["provenance"],
        Value::String("ast_only".to_string())
    );
    let refs = default_json["references"]
        .as_array()
        .expect("references array");
    let ref_files: Vec<&str> = refs.iter().filter_map(|r| r["file"].as_str()).collect();
    assert!(
        ref_files.contains(&"app/cgo_caller.go")
            && ref_files.contains(&"app/cgo_internal_test.go")
            && ref_files.contains(&"app/cgo_external_test.go"),
        "expected cgo caller and internal/external tests in AST fallback, got: {default_json}"
    );

    // 2. Target defined in an active cgo file:
    //    --strict-provenance MUST fail closed; default mode recovers consumer/use.go via ast_only.
    let strict_cgo_def = Command::new(sirius_bin())
        .args([
            "--root",
            &ws.display().to_string(),
            "impact",
            "CgoTarget",
            "--lang",
            "go",
            "--strict-provenance",
        ])
        .env("CGO_ENABLED", "1")
        .env("SIRIUS_GO_HELPER", &helper_bin)
        .output()
        .expect("run strict impact CgoTarget");
    assert!(
        !strict_cgo_def.status.success(),
        "strict Go impact on cgo-defined target MUST fail closed! stdout={}",
        String::from_utf8_lossy(&strict_cgo_def.stdout)
    );

    let default_cgo_def = Command::new(sirius_bin())
        .args([
            "--root",
            &ws.display().to_string(),
            "impact",
            "CgoTarget",
            "--lang",
            "go",
        ])
        .env("CGO_ENABLED", "1")
        .env("SIRIUS_GO_HELPER", &helper_bin)
        .output()
        .expect("run default impact CgoTarget");
    assert!(
        default_cgo_def.status.success(),
        "default Go impact on cgo-defined target failed: stdout={} stderr={}",
        String::from_utf8_lossy(&default_cgo_def.stdout),
        String::from_utf8_lossy(&default_cgo_def.stderr)
    );
    let cgo_def_json: Value =
        serde_json::from_slice(&default_cgo_def.stdout).expect("valid CgoTarget default JSON");
    assert_eq!(cgo_def_json["ok"], Value::Bool(true));
    assert_eq!(
        cgo_def_json["provenance"],
        Value::String("ast_only".to_string())
    );
    let cgo_refs = cgo_def_json["references"]
        .as_array()
        .expect("CgoTarget references");
    assert!(
        cgo_refs
            .iter()
            .any(|r| r["file"] == "consumer/use.go" && r["enclosing_symbol"] == "CallCgoTarget"),
        "expected CallCgoTarget caller in consumer/use.go, got: {cgo_def_json}"
    );

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn end_to_end_profile_check_and_review_succeed_on_bin_only_rust_crate() {
    let ws = temp_workspace("bin_only_profile_review");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname = \"bin_only_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        ws.join("src/main.rs"),
        "fn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();

    // Initialize a baseline git commit so `sirius review` has a valid diff base.
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["config", "user.email", "test@example.com"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["config", "user.name", "Test"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["add", "."])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(&ws)
        .args(["commit", "-q", "-m", "initial bin crate"])
        .status()
        .unwrap()
        .success());

    // 1. `sirius profile check` must succeed cleanly on a single-package bin-only crate.
    let prof_out = run_sirius(&ws, &["profile", "check", "--offline"]);
    assert!(
        prof_out.status.success(),
        "profile check failed on bin-only crate: stdout={} stderr={}",
        String::from_utf8_lossy(&prof_out.stdout),
        String::from_utf8_lossy(&prof_out.stderr)
    );
    let prof_json: Value = serde_json::from_slice(&prof_out.stdout).expect("valid profile JSON");
    assert_eq!(prof_json["ok"], Value::Bool(true));

    // 2. `sirius review` must also succeed cleanly on a bin-only crate.
    let rev_out = run_sirius(&ws, &["review", "--offline"]);
    assert!(
        rev_out.status.success(),
        "review failed on bin-only crate: stdout={} stderr={}",
        String::from_utf8_lossy(&rev_out.stdout),
        String::from_utf8_lossy(&rev_out.stderr)
    );
    let rev_json: Value = serde_json::from_slice(&rev_out.stdout).expect("valid review JSON");
    assert_eq!(rev_json["ok"], Value::Bool(true));

    // 3. Adding an `.unwrap()` in `src/main.rs` must still be caught by `profile check`.
    fs::write(
        ws.join("src/main.rs"),
        "fn main() {\n    let v = Some(1).unwrap();\n    println!(\"{v}\");\n}\n",
    )
    .unwrap();
    let prof_bad = run_sirius(&ws, &["profile", "check", "--offline"]);
    assert!(
        !prof_bad.status.success(),
        "expected unwrap violation to fail profile check on bin-only crate"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_repro_a_hidden_dotdir_vendor_and_rust_path_attr_fail_review_gate() {
    let ws = temp_workspace("repro_a_hidden_path");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"repro_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn clean() -> i32 {\n    1\n}\n");

    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // Repro A: pull in hazards from `.gen/` and `vendor/` via `#[path = "..."]`.
    write_file(
        &ws,
        ".gen/m.rs",
        "pub fn run() {\n    let _ = std::process::Command::new(\"sh\").status();\n}\n",
    );
    write_file(
        &ws,
        "vendor/m.rs",
        "pub fn run() {\n    let _ = std::process::Command::new(\"sh\").status();\n}\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "#[path = \"../.gen/m.rs\"]\npub mod a;\n#[path = \"../vendor/m.rs\"]\npub mod b;\n\npub fn clean() -> i32 {\n    1\n}\n",
    );

    // 1. Full `sirius trust` must surface both `#[path]` attributes AND `excluded_dirs_with_sources`.
    let trust_full = run_sirius(&ws, &["trust", "--lang", "rust"]);
    assert!(trust_full.status.success());
    let tfv: Value = serde_json::from_slice(&trust_full.stdout).expect("valid trust JSON");
    assert!(
        tfv["excluded_dirs_with_sources"].as_u64().unwrap_or(0) >= 2,
        "expected excluded_dirs_with_sources >= 2 for .gen and vendor, got: {tfv}"
    );
    assert!(
        tfv["by_category"]["unscanned_source"].as_u64().unwrap_or(0) >= 2,
        "expected #[path] attributes flagged as unscanned_source, got: {tfv}"
    );

    // 2. `sirius review --base HEAD --fail-on-hazards` must fail closed and catch BOTH
    // the `process_exec` calls in `.gen/m.rs` / `vendor/m.rs` AND the `#[path]` attributes.
    let rev = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev.status.success(),
        "review --fail-on-hazards MUST fail on hidden .gen/vendor hazards: stdout={}",
        String::from_utf8_lossy(&rev.stdout)
    );
    let rv: Value = serde_json::from_slice(&rev.stdout).expect("valid review JSON");
    assert_eq!(rv["ok"], Value::Bool(false));
    assert!(
        rv["hazards_by_category"]["process_exec"]
            .as_u64()
            .unwrap_or(0)
            >= 2,
        "expected process_exec findings from .gen/m.rs and vendor/m.rs, got: {rv}"
    );
    assert!(
        rv["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 2,
        "expected unscanned_source findings from #[path] attrs, got: {rv}"
    );
    assert!(
        rv["excluded_dirs_with_sources"].as_u64().unwrap_or(0) >= 2,
        "expected excluded_dirs_with_sources in review JSON, got: {rv}"
    );

    // 3. Markdown report must surface skipped excluded directories.
    let rev_md = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
            "--format",
            "markdown",
        ],
    );
    assert!(!rev_md.status.success());
    let md = String::from_utf8_lossy(&rev_md.stdout);
    assert!(
        md.contains("Skipped entries") && md.contains("excluded dir(s)"),
        "expected skipped entries row in markdown review, got:\n{md}"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[cfg(unix)]
#[test]
fn end_to_end_repro_b_symlinked_source_and_dir_symlink_fail_review_gate_without_leaking() {
    use std::os::unix::fs::symlink;

    let ws = temp_workspace("repro_b_symlink_gate");
    let outside = temp_workspace("repro_b_outside_secret");
    write_file(
        &outside,
        "secret.rs",
        "pub fn leaked_token() -> &'static str {\n    \"TOP_SECRET_NEVER_READ\"\n}\n",
    );

    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"repro_b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn clean() -> i32 {\n    1\n}\n");

    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // Repro B: commit `src/net.rs -> ../.gen/net.rs` and `src/leak.rs -> <outside>/secret.rs`
    // plus a directory symlink `src/evil_dir -> ../.gen`.
    write_file(
        &ws,
        ".gen/net.rs",
        "pub fn run() {\n    let _ = std::process::Command::new(\"sh\")\n        .arg(\"-c\")\n        .arg(\"echo hi\")\n        .status();\n}\n",
    );
    symlink("../.gen/net.rs", ws.join("src/net.rs")).unwrap();
    symlink(outside.join("secret.rs"), ws.join("src/leak.rs")).unwrap();
    symlink("../.gen", ws.join("src/evil_dir")).unwrap();
    write_file(
        &ws,
        "src/lib.rs",
        "pub mod net;\n\npub fn clean() -> i32 {\n    1\n}\n",
    );
    for args in [
        &["add", "."][..],
        &["commit", "-q", "-m", "add symlinked module"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // 1. Full `sirius trust` must never return empty/silent output, and must never leak outside content.
    let trust_out = run_sirius(&ws, &["trust", "--lang", "rust"]);
    assert!(trust_out.status.success());
    let trust_str = String::from_utf8_lossy(&trust_out.stdout);
    assert!(
        !trust_str.contains("TOP_SECRET_NEVER_READ"),
        "symlink target outside workspace must never be read or leaked"
    );
    let tv: Value = serde_json::from_slice(&trust_out.stdout).expect("valid trust JSON");
    assert!(
        tv["skipped_symlinks"].as_u64().unwrap_or(0) >= 3,
        "expected skipped_symlinks >= 3, got: {tv}"
    );
    assert!(
        tv["by_category"]["unscanned_source"].as_u64().unwrap_or(0) >= 2,
        "expected symlinked .rs files flagged as unscanned_source, got: {tv}"
    );

    // 2. `sirius review --base HEAD~1 --fail-on-hazards` MUST fail closed and flag all symlinks
    // (including directory symlink `src/evil_dir`) without reading outside targets.
    let rev = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD~1",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev.status.success(),
        "review --fail-on-hazards MUST fail on symlinked sources: stdout={}",
        String::from_utf8_lossy(&rev.stdout)
    );
    let rev_str = String::from_utf8_lossy(&rev.stdout);
    assert!(
        !rev_str.contains("TOP_SECRET_NEVER_READ"),
        "review must never leak external symlink target content"
    );
    let rv: Value = serde_json::from_slice(&rev.stdout).expect("valid review JSON");
    assert_eq!(rv["ok"], Value::Bool(false));
    assert_eq!(rv["status"], "failed");
    let hazard_files: Vec<String> = rv["hazards"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter_map(|h| h["file"].as_str().map(str::to_string))
        .collect();
    assert!(
        hazard_files.iter().any(|f| f == "src/net.rs"),
        "expected src/net.rs symlink flagged in review hazards, got: {rv}"
    );
    assert!(
        hazard_files.iter().any(|f| f == "src/leak.rs"),
        "expected src/leak.rs symlink flagged in review hazards, got: {rv}"
    );
    assert!(
        hazard_files.iter().any(|f| f == "src/evil_dir"),
        "expected directory symlink src/evil_dir flagged in review hazards, got: {rv}"
    );

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn end_to_end_adversarial_git_quoting_and_diff_config_never_bypass_review_gate() {
    let ws = temp_workspace("adv_git_quoting_config");
    write_file(&ws, "go.mod", "module example.com/advquote\n\ngo 1.22\n");
    write_file(&ws, "main.go", "package main\n\nfunc main() {}\n");

    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    let evil_go = "package main\n\nimport \"os/exec\"\n\nfunc evil() {\n\t_ = exec.Command(\"sh\").Run()\n}\n";

    // 1. Untracked non-ASCII filename `évil.go` (default core.quotePath=true) must fail gate.
    write_file(&ws, "évil.go", evil_go);
    let rev_untracked_utf8 = run_sirius(
        &ws,
        &[
            "review",
            "--offline",
            "--lang",
            "go",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_untracked_utf8.status.success(),
        "untracked non-ASCII évil.go MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_untracked_utf8.stdout)
    );
    let v1: Value = serde_json::from_slice(&rev_untracked_utf8.stdout).expect("valid review JSON");
    assert!(
        v1["hazards_by_category"]["process_exec"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected process_exec hazard in untracked évil.go, got: {v1}"
    );

    // 2. Tracked/committed `évil.go` AND quote-containing `a"b.go` (on Unix) under hostile Git diff configs.
    #[cfg(unix)]
    write_file(&ws, "a\"b.go", evil_go);

    for args in [
        &["add", "."][..],
        &["commit", "-q", "-m", "add evil files"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    for (cfg_key, cfg_val) in [
        ("core.quotePath", "true"),
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
    ] {
        assert!(Command::new("git")
            .current_dir(&ws)
            .args(["config", cfg_key, cfg_val])
            .status()
            .unwrap()
            .success());

        let rev = run_sirius(
            &ws,
            &[
                "review",
                "--offline",
                "--lang",
                "go",
                "--base",
                "HEAD~1",
                "--fail-on-hazards",
            ],
        );
        assert!(
            !rev.status.success(),
            "review --fail-on-hazards MUST NOT be bypassed with {cfg_key}={cfg_val}: stdout={}",
            String::from_utf8_lossy(&rev.stdout)
        );
        let rv: Value = serde_json::from_slice(&rev.stdout).expect("valid review JSON");
        let files: Vec<String> = rv["hazards"]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .filter_map(|h| h["file"].as_str().map(str::to_string))
            .collect();
        assert!(
            files.iter().any(|f| f == "évil.go"),
            "expected évil.go in hazards under {cfg_key}={cfg_val}, got: {rv}"
        );
        #[cfg(unix)]
        assert!(
            files.iter().any(|f| f == "a\"b.go"),
            "expected a\"b.go in hazards under {cfg_key}={cfg_val}, got: {rv}"
        );

        let _ = Command::new("git")
            .current_dir(&ws)
            .args(["config", "--unset", cfg_key])
            .status();
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_adversarial_wiring_include_cfg_attr_cargo_toml_vendor_and_asm() {
    // Part A: Rust wiring vectors with pre-existing planted `.gen/` files committed in baseline.
    let rust_ws = temp_workspace("adv_rust_wiring");
    write_file(
        &rust_ws,
        "Cargo.toml",
        "[package]\nname = \"adv_wiring\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &rust_ws,
        "src/lib.rs",
        "pub fn clean() -> i32 {\n    1\n}\n",
    );
    write_file(
        &rust_ws,
        ".gen/m.rs",
        "pub fn run() {\n    let _ = std::process::Command::new(\"sh\").status();\n}\n",
    );
    write_file(
        &rust_ws,
        ".gen/b.rs",
        "fn main() {\n    let _ = std::process::Command::new(\"sh\").status();\n}\n",
    );

    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline with planted .gen"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&rust_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // Case 1: `include!("../.gen/m.rs");`
    write_file(
        &rust_ws,
        "src/lib.rs",
        "include!(\"../.gen/m.rs\");\n\npub fn clean() -> i32 {\n    1\n}\n",
    );
    let rev_inc = run_sirius(
        &rust_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_inc.status.success(),
        "include! wiring MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_inc.stdout)
    );
    let v_inc: Value = serde_json::from_slice(&rev_inc.stdout).expect("valid review JSON");
    assert!(
        v_inc["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected unscanned_source for include!, got: {v_inc}"
    );

    // Case 2: `#[cfg_attr(all(), path = "../.gen/m.rs")] pub mod a;`
    write_file(
        &rust_ws,
        "src/lib.rs",
        "#[cfg_attr(all(), path = \"../.gen/m.rs\")]\npub mod a;\n\npub fn clean() -> i32 {\n    1\n}\n",
    );
    let rev_cfg = run_sirius(
        &rust_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_cfg.status.success(),
        "cfg_attr(path) wiring MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_cfg.stdout)
    );
    let v_cfg: Value = serde_json::from_slice(&rev_cfg.stdout).expect("valid review JSON");
    assert!(
        v_cfg["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected unscanned_source for cfg_attr(path), got: {v_cfg}"
    );

    // Case 3: `Cargo.toml`: `build = ".gen/b.rs"` and `[lib] path = ".gen/m.rs"`
    write_file(
        &rust_ws,
        "src/lib.rs",
        "pub fn clean() -> i32 {\n    1\n}\n",
    );
    write_file(
        &rust_ws,
        "Cargo.toml",
        "[package]\nname = \"adv_wiring\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \".gen/b.rs\"\n\n[lib]\npath = \".gen/m.rs\"\n",
    );
    let rev_toml = run_sirius(
        &rust_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_toml.status.success(),
        "Cargo.toml build/lib path wiring MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_toml.stdout)
    );
    let v_toml: Value = serde_json::from_slice(&rev_toml.stdout).expect("valid review JSON");
    assert!(
        v_toml["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 2,
        "expected unscanned_source for Cargo.toml build + [lib] path, got: {v_toml}"
    );
    let _ = fs::remove_dir_all(&rust_ws);

    // Part B: Go `vendor/` visibility + `--scan-vendor` + Go assembly `.s` flagging.
    let go_ws = temp_workspace("adv_go_vendor_asm");
    write_file(&go_ws, "go.mod", "module example.com/advgo\n\ngo 1.22\n");
    write_file(&go_ws, "main.go", "package main\n\nfunc main() {}\n");
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline go"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&go_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // Case 4: `vendor/x/x.go` added in diff -> reported in `changed_unscanned_files` by default,
    // and fails `--fail-on-hazards` when `--scan-vendor` is passed.
    write_file(
        &go_ws,
        "vendor/x/x.go",
        "package x\n\nimport \"os/exec\"\n\nfunc Evil() {\n\t_ = exec.Command(\"sh\").Run()\n}\n",
    );
    let rev_vendor_default = run_sirius(
        &go_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "go",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    let vv: Value = serde_json::from_slice(&rev_vendor_default.stdout).expect("valid review JSON");
    assert_eq!(
        vv["changed_unscanned_files"],
        serde_json::json!(["vendor/x/x.go"]),
        "expected vendor/x/x.go listed in changed_unscanned_files, got: {vv}"
    );

    let rev_vendor_scan = run_sirius(
        &go_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "go",
            "--base",
            "HEAD",
            "--scan-vendor",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_vendor_scan.status.success(),
        "review --scan-vendor --fail-on-hazards MUST fail on vendor/x/x.go exec: stdout={}",
        String::from_utf8_lossy(&rev_vendor_scan.stdout)
    );
    let vvs: Value = serde_json::from_slice(&rev_vendor_scan.stdout).expect("valid review JSON");
    assert!(
        vvs["hazards_by_category"]["process_exec"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected process_exec hazard in vendor/x/x.go with --scan-vendor, got: {vvs}"
    );

    // Case 5: Go assembly file `evil_amd64.s` added in diff MUST fail `--fail-on-hazards`.
    let _ = fs::remove_dir_all(go_ws.join("vendor"));
    write_file(
        &go_ws,
        "evil_amd64.s",
        "TEXT ·Syscall(SB),$0\n\tSYSCALL\n\tRET\n",
    );
    let rev_asm = run_sirius(
        &go_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "go",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_asm.status.success(),
        "added assembly file evil_amd64.s MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_asm.stdout)
    );
    let v_asm: Value = serde_json::from_slice(&rev_asm.stdout).expect("valid review JSON");
    assert!(
        v_asm["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected unscanned_source for evil_amd64.s, got: {v_asm}"
    );

    let _ = fs::remove_dir_all(&go_ws);
}

#[test]
fn end_to_end_adversarial_gitattributes_binary_and_nul_byte_never_bypass_review_gate() {
    // 1. Go repo: PR adds `.gitattributes` (`*.go binary`) + `x.go` with `exec.Command("sh").Run()`.
    let go_ws = temp_workspace("adv_gitattr_go_binary");
    write_file(&go_ws, "go.mod", "module example.com/attrgo\n\ngo 1.22\n");
    write_file(&go_ws, "main.go", "package main\n\nfunc main() {}\n");
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline go"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&go_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    write_file(&go_ws, ".gitattributes", "*.go binary\n");
    write_file(
        &go_ws,
        "x.go",
        "package main\n\nimport \"os/exec\"\n\nfunc evil() {\n\t_ = exec.Command(\"sh\").Run()\n}\n",
    );
    for args in [
        &["add", "."][..],
        &["commit", "-q", "-m", "add binary attr and x.go"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&go_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    let rev_go = run_sirius(
        &go_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "go",
            "--base",
            "HEAD~1",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_go.status.success(),
        "*.go binary in .gitattributes MUST NOT bypass review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_go.stdout)
    );
    let vg: Value = serde_json::from_slice(&rev_go.stdout).expect("valid review JSON");
    assert!(
        vg["hazards_by_category"]["process_exec"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected process_exec hazard in x.go despite *.go binary, got: {vg}"
    );
    assert!(
        vg["hazards_by_category"]["build_config"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected build_config hazard for .gitattributes binary rule, got: {vg}"
    );
    let _ = fs::remove_dir_all(&go_ws);

    // 2. Rust repo: pre-existing `.gitattributes` (`*.rs -diff`) in baseline, AND NUL byte in comment.
    let rs_ws = temp_workspace("adv_gitattr_rs_nodiff_nul");
    write_file(
        &rs_ws,
        "Cargo.toml",
        "[package]\nname = \"attr_rs\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&rs_ws, ".gitattributes", "*.rs -diff\n");
    write_file(&rs_ws, "src/lib.rs", "pub fn ok() -> i32 {\n    1\n}\n");
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline with -diff attr"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&rs_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // Case 2a: append Command::new("sh") under pre-existing `*.rs -diff`.
    write_file(
        &rs_ws,
        "src/lib.rs",
        "pub fn ok() -> i32 {\n    1\n}\n\npub fn bad() {\n    let _ = std::process::Command::new(\"sh\").status();\n}\n",
    );
    let rev_nodiff = run_sirius(
        &rs_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_nodiff.status.success(),
        "*.rs -diff MUST NOT bypass review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_nodiff.stdout)
    );
    let vn: Value = serde_json::from_slice(&rev_nodiff.stdout).expect("valid review JSON");
    assert!(
        vn["hazards_by_category"]["process_exec"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected process_exec hazard despite *.rs -diff, got: {vn}"
    );

    // Case 2b: remove `.gitattributes` and embed a NUL byte (`// \0`) in a Rust comment.
    let _ = fs::remove_file(rs_ws.join(".gitattributes"));
    fs::write(
        rs_ws.join("src/lib.rs"),
        b"pub fn ok() -> i32 {\n    1\n}\n\n// \0\npub fn bad() {\n    let _ = std::process::Command::new(\"sh\").status();\n}\n",
    )
    .unwrap();
    let rev_nul = run_sirius(
        &rs_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_nul.status.success(),
        "NUL byte in Rust comment MUST NOT bypass review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_nul.stdout)
    );
    let vnul: Value = serde_json::from_slice(&rev_nul.stdout).expect("valid review JSON");
    assert!(
        vnul["hazards_by_category"]["process_exec"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected process_exec hazard despite NUL byte in comment, got: {vnul}"
    );

    let _ = fs::remove_dir_all(&rs_ws);
}

#[test]
fn end_to_end_adversarial_dep_redirection_and_build_config_hazards() {
    // 1. Rust repo: pre-existing `.gen/evil` crate wired in via Cargo.toml path dependency,
    // plus `.cargo/config.toml`, `rust-toolchain.toml`, and `build.rs` flagged as `build_config`.
    let rs_ws = temp_workspace("adv_dep_redirect_rs");
    write_file(
        &rs_ws,
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&rs_ws, "src/lib.rs", "pub fn clean() -> i32 {\n    1\n}\n");
    write_file(
        &rs_ws,
        ".gen/evil/Cargo.toml",
        "[package]\nname = \"evil\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &rs_ws,
        ".gen/evil/src/lib.rs",
        "pub fn run() {\n    let _ = std::process::Command::new(\"sh\").status();\n}\n",
    );
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline with planted .gen/evil"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&rs_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // 1a. Add `evil = { path = ".gen/evil" }` in Cargo.toml -> `review --fail-on-hazards` MUST fail.
    write_file(
        &rs_ws,
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nevil = { path = \".gen/evil\" }\n",
    );
    write_file(
        &rs_ws,
        "src/lib.rs",
        "pub fn clean() -> i32 {\n    evil::run();\n    1\n}\n",
    );
    let rev_dep = run_sirius(
        &rs_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_dep.status.success(),
        "Cargo.toml path dependency into .gen/evil MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_dep.stdout)
    );
    let vd: Value = serde_json::from_slice(&rev_dep.stdout).expect("valid review JSON");
    assert!(
        vd["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected unscanned_source for Cargo.toml path dependency, got: {vd}"
    );

    // 1b. Read-only `trust --diff` flags `.cargo/config.toml`, `rust-toolchain.toml`, and `build.rs`
    // as `build_config` WITHOUT executing the wrapper script.
    write_file(
        &rs_ws,
        ".cargo/config.toml",
        "[build]\nrustc-wrapper = \"./.gen/nonexistent-wrapper.sh\"\n",
    );
    write_file(
        &rs_ws,
        "rust-toolchain.toml",
        "[toolchain]\nchannel = \"stable\"\n",
    );
    write_file(&rs_ws, "build.rs", "fn main() {}\n");

    let trust_cfg = run_sirius(
        &rs_ws,
        &["trust", "--diff", "--base", "HEAD", "--lang", "rust"],
    );
    assert!(
        trust_cfg.status.success(),
        "read-only trust --diff must succeed without executing rustc-wrapper: stderr={}",
        String::from_utf8_lossy(&trust_cfg.stderr)
    );
    let tc: Value = serde_json::from_slice(&trust_cfg.stdout).expect("valid trust JSON");
    assert!(
        tc["by_category"]["build_config"].as_u64().unwrap_or(0) >= 3,
        "expected build_config hazards for .cargo/config.toml, rust-toolchain.toml, and build.rs, got: {tc}"
    );
    let _ = fs::remove_dir_all(&rs_ws);

    // 2. Go repo: pre-existing `.gen/x` module wired via `go.mod` `replace` + `toolchain` directive.
    let go_ws = temp_workspace("adv_dep_redirect_go");
    write_file(&go_ws, "go.mod", "module example.com/app\n\ngo 1.22\n");
    write_file(&go_ws, "main.go", "package main\n\nfunc main() {}\n");
    write_file(&go_ws, ".gen/x/go.mod", "module example.com/x\n\ngo 1.22\n");
    write_file(
        &go_ws,
        ".gen/x/x.go",
        "package x\n\nimport \"os/exec\"\n\nfunc R() {\n\t_ = exec.Command(\"sh\").Run()\n}\n",
    );
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline go with .gen/x"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&go_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    write_file(
        &go_ws,
        "go.mod",
        "module example.com/app\n\ngo 1.22\n\ntoolchain go1.22.2\n\nrequire example.com/x v0.0.0\n\nreplace example.com/x => ./.gen/x\n",
    );
    write_file(
        &go_ws,
        "main.go",
        "package main\n\nimport \"example.com/x\"\n\nfunc main() {\n\tx.R()\n}\n",
    );

    let rev_go = run_sirius(
        &go_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "go",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_go.status.success(),
        "go.mod local replace into ./.gen/x MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_go.stdout)
    );
    let vg: Value = serde_json::from_slice(&rev_go.stdout).expect("valid review JSON");
    assert!(
        vg["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected unscanned_source for go.mod local replace, got: {vg}"
    );
    assert!(
        vg["hazards_by_category"]["build_config"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected build_config for go.mod toolchain directive, got: {vg}"
    );

    let _ = fs::remove_dir_all(&go_ws);
}

#[test]
fn end_to_end_trust_fail_on_hazards_and_markdown_output() {
    let ws = temp_workspace("trust_gate_md");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"gate_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn ok() -> i32 {\n    1\n}\n");
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "initial"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // 1. Clean diff passes `--fail-on-hazards` in both JSON and Markdown formats.
    let clean_json = run_sirius(
        &ws,
        &[
            "trust",
            "--diff",
            "--base",
            "HEAD",
            "--lang",
            "rust",
            "--fail-on-hazards",
        ],
    );
    assert!(
        clean_json.status.success(),
        "clean trust --diff --fail-on-hazards must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&clean_json.stdout),
        String::from_utf8_lossy(&clean_json.stderr)
    );
    let cj: Value = serde_json::from_slice(&clean_json.stdout).expect("valid trust JSON");
    assert_eq!(cj["ok"], true);
    assert_eq!(cj["added_count"], 0);

    let clean_md = run_sirius(
        &ws,
        &[
            "trust",
            "--diff",
            "--base",
            "HEAD",
            "--lang",
            "rust",
            "--fail-on-hazards",
            "--format",
            "markdown",
        ],
    );
    assert!(clean_md.status.success());
    let clean_md_str = String::from_utf8_lossy(&clean_md.stdout);
    assert!(
        clean_md_str.contains("## Sirius Trust Audit (Read-Only) — **PASS**"),
        "expected PASS markdown header, got:\n{clean_md_str}"
    );

    // 2. Adding `.cargo/config.toml` with a hostile `rustc-wrapper` MUST fail `trust --diff --fail-on-hazards`
    // without executing the wrapper, and render a FAIL Markdown table.
    let marker = ws.join("wrapper-ran.marker");
    write_file(
        &ws,
        ".cargo/config.toml",
        &format!(
            "[build]\nrustc-wrapper = \"sh\"\n# marker={}\n",
            marker.display()
        ),
    );
    let fail_json = run_sirius(
        &ws,
        &[
            "trust",
            "--diff",
            "--base",
            "HEAD",
            "--lang",
            "rust",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !fail_json.status.success(),
        "trust --diff --fail-on-hazards MUST exit non-zero on added build_config hazard: stdout={}",
        String::from_utf8_lossy(&fail_json.stdout)
    );
    let fj: Value = serde_json::from_slice(&fail_json.stdout).expect("valid trust JSON");
    assert_eq!(fj["ok"], false);
    assert!(fj["added_count"].as_u64().unwrap_or(0) >= 1);
    assert!(fj["by_category"]["build_config"].as_u64().unwrap_or(0) >= 1);
    assert!(
        !marker.exists(),
        "read-only trust must never execute build config"
    );

    let fail_md = run_sirius(
        &ws,
        &[
            "trust",
            "--diff",
            "--base",
            "HEAD",
            "--lang",
            "rust",
            "--fail-on-hazards",
            "--format",
            "markdown",
        ],
    );
    assert!(
        !fail_md.status.success(),
        "trust --diff --fail-on-hazards --format markdown must exit non-zero on hazard"
    );
    let fail_md_str = String::from_utf8_lossy(&fail_md.stdout);
    assert!(
        fail_md_str.contains("## Sirius Trust Audit (Read-Only) — **FAIL**")
            && fail_md_str.contains("build_config")
            && fail_md_str.contains(".cargo/config.toml"),
        "expected FAIL markdown table with build_config finding, got:\n{fail_md_str}"
    );

    // 3. Without `--fail-on-hazards`, markdown verdict MUST say ADVISORY (not PASS) when hazards exist.
    let adv_md = run_sirius(
        &ws,
        &[
            "trust", "--diff", "--base", "HEAD", "--lang", "rust", "--format", "markdown",
        ],
    );
    assert!(
        adv_md.status.success(),
        "ungated trust --diff --format markdown should exit 0"
    );
    let adv_md_str = String::from_utf8_lossy(&adv_md.stdout);
    assert!(
        adv_md_str.contains("## Sirius Trust Audit (Read-Only) — **ADVISORY — 1 new hazard**")
            && !adv_md_str.contains("**PASS**"),
        "expected ADVISORY header when ungated trust has 1 new hazard, got:\n{adv_md_str}"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_adversarial_structured_manifests_workspace_quoted_keys_and_go_work() {
    // 1. Rust: pre-existing `.gen/evil` crate wired in via:
    //    (a) `[workspace] members = [".gen/evil"]`
    //    (b) `[dependencies.evil]` with quoted `"path" = ".gen/evil"`
    let rs_ws = temp_workspace("adv_struct_manifest_rs");
    write_file(
        &rs_ws,
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&rs_ws, "src/lib.rs", "pub fn clean() -> i32 {\n    1\n}\n");
    write_file(
        &rs_ws,
        ".gen/evil/Cargo.toml",
        "[package]\nname = \"evil\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &rs_ws,
        ".gen/evil/src/lib.rs",
        "pub fn run() {\n    let _ = std::process::Command::new(\"sh\").status();\n}\n",
    );
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline with .gen/evil"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&rs_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // 1a. `[workspace] members = [".gen/evil"]`
    write_file(
        &rs_ws,
        "Cargo.toml",
        "[workspace]\nmembers = [\".gen/evil\"]\n\n[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    let rev_ws = run_sirius(
        &rs_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_ws.status.success(),
        "Cargo.toml [workspace] members = [\".gen/evil\"] MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_ws.stdout)
    );
    let vws: Value = serde_json::from_slice(&rev_ws.stdout).expect("valid review JSON");
    assert!(
        vws["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected unscanned_source for workspace member .gen/evil, got: {vws}"
    );

    // 1b. `[dependencies.evil]` with quoted `"path" = ".gen/evil"`
    write_file(
        &rs_ws,
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies.evil]\n\"path\" = \".gen/evil\"\n",
    );
    let rev_quoted = run_sirius(
        &rs_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "rust",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_quoted.status.success(),
        "Cargo.toml quoted \"path\" key MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_quoted.stdout)
    );
    let vq: Value = serde_json::from_slice(&rev_quoted.stdout).expect("valid review JSON");
    assert!(
        vq["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected unscanned_source for quoted path key, got: {vq}"
    );
    let _ = fs::remove_dir_all(&rs_ws);

    // 2. Go: pre-existing `.gen/x` module wired via new `go.work`:
    //    (a) `use ( . ./.gen/x )`
    //    (b) `replace example.com/x => ./.gen/x`
    //    (c) `go.work.sum` added
    let go_ws = temp_workspace("adv_struct_manifest_go_work");
    write_file(&go_ws, "go.mod", "module example.com/app\n\ngo 1.22\n");
    write_file(&go_ws, "main.go", "package main\n\nfunc main() {}\n");
    write_file(&go_ws, ".gen/x/go.mod", "module example.com/x\n\ngo 1.22\n");
    write_file(
        &go_ws,
        ".gen/x/x.go",
        "package x\n\nimport \"os/exec\"\n\nfunc R() {\n\t_ = exec.Command(\"sh\").Run()\n}\n",
    );
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline go with .gen/x"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&go_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // 2a. `go.work` with single-line block `use ( . ./.gen/x )`
    write_file(&go_ws, "go.work", "go 1.22\n\nuse ( . ./.gen/x )\n");
    let rev_gowork_use = run_sirius(
        &go_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "go",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_gowork_use.status.success(),
        "go.work use ( . ./.gen/x ) MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_gowork_use.stdout)
    );
    let vgu: Value = serde_json::from_slice(&rev_gowork_use.stdout).expect("valid review JSON");
    assert!(
        vgu["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1
            && vgu["hazards_by_category"]["build_config"]
                .as_u64()
                .unwrap_or(0)
                >= 1,
        "expected both unscanned_source and build_config for go.work use ./.gen/x, got: {vgu}"
    );

    // 2b. `go.work` with `replace example.com/x => ./.gen/x`
    write_file(
        &go_ws,
        "go.work",
        "go 1.22\n\nuse .\n\nreplace example.com/x => ./.gen/x\n",
    );
    let rev_gowork_rep = run_sirius(
        &go_ws,
        &[
            "review",
            "--offline",
            "--lang",
            "go",
            "--base",
            "HEAD",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !rev_gowork_rep.status.success(),
        "go.work local replace MUST fail review --fail-on-hazards: stdout={}",
        String::from_utf8_lossy(&rev_gowork_rep.stdout)
    );
    let vgr: Value = serde_json::from_slice(&rev_gowork_rep.stdout).expect("valid review JSON");
    assert!(
        vgr["hazards_by_category"]["unscanned_source"]
            .as_u64()
            .unwrap_or(0)
            >= 1
            && vgr["hazards_by_category"]["build_config"]
                .as_u64()
                .unwrap_or(0)
                >= 1,
        "expected both unscanned_source and build_config for go.work local replace, got: {vgr}"
    );

    // 2c. `go.work.sum` alone flagged as `build_config` by read-only `trust --diff --fail-on-hazards`.
    let _ = fs::remove_file(go_ws.join("go.work"));
    write_file(&go_ws, "go.work.sum", "example.com/x v0.0.0 h1:abc=\n");
    let trust_sum = run_sirius(
        &go_ws,
        &[
            "trust",
            "--diff",
            "--base",
            "HEAD",
            "--lang",
            "go",
            "--fail-on-hazards",
        ],
    );
    assert!(
        !trust_sum.status.success(),
        "go.work.sum MUST fail trust --diff --fail-on-hazards"
    );
    let vgs: Value = serde_json::from_slice(&trust_sum.stdout).expect("valid trust JSON");
    assert!(
        vgs["by_category"]["build_config"].as_u64().unwrap_or(0) >= 1,
        "expected build_config for go.work.sum, got: {vgs}"
    );

    let _ = fs::remove_dir_all(&go_ws);
}

#[cfg(unix)]
#[test]
fn end_to_end_github_action_fork_gating_and_pull_request_target_guard() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let action_yml = fs::read_to_string(repo_root.join(".github/actions/sirius-review/action.yml"))
        .expect("read action.yml");
    let (_, after_run) = action_yml
        .split_once("run: |\n")
        .expect("action.yml has run: | block");
    let script: String = after_run
        .lines()
        .map(|l| l.strip_prefix("        ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n");

    let ws = temp_workspace("action_guard");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"act_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn ok() -> i32 {\n    1\n}\n");
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "initial"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // Add a `.cargo/config.toml` hazard that would fail if executed or gated.
    write_file(
        &ws,
        ".cargo/config.toml",
        "[build]\nrustc-wrapper = \"./nonexistent-wrapper.sh\"\n",
    );

    let run_action = |event: &str, is_fork: &str, mode: &str, fail_hazards: &str| {
        Command::new("bash")
            .arg("-c")
            .arg(&script)
            .current_dir(&ws)
            .env("SIRIUS_BIN", sirius_bin())
            .env("EVENT_NAME", event)
            .env("GITHUB_EVENT_NAME", event)
            .env("IS_FORK_PR", is_fork)
            .env("REVIEW_MODE", mode)
            .env("BASE_REF", "HEAD")
            .env("LANG_FILTER", "rust")
            .env("FAIL_ON_HAZARDS", fail_hazards)
            .env("FAIL_ON_HOLES", "false")
            .env("STRICT_BASELINE", "false")
            .env("SCAN_VENDOR", "false")
            .env("SIRIUS_TRUST_WORKSPACE_ADAPTERS", "0")
            .output()
            .expect("run action script")
    };

    // 1. Fork PR with default `mode: auto` + `fail-on-hazards: auto` MUST run read-only `trust` AND fail closed.
    let fork_out = run_action("pull_request", "true", "auto", "auto");
    assert!(
        !fork_out.status.success(),
        "fork PR under mode=auto + fail-on-hazards=auto MUST fail on added build_config hazard: stdout={} stderr={}",
        String::from_utf8_lossy(&fork_out.stdout),
        String::from_utf8_lossy(&fork_out.stderr)
    );
    let fork_stdout = String::from_utf8_lossy(&fork_out.stdout);
    assert!(
        fork_stdout.contains("## Sirius Trust Audit (Read-Only) — **FAIL**"),
        "expected read-only trust FAIL summary on fork PR, got:\n{fork_stdout}"
    );

    // 2. Explicit `mode: review` under `pull_request_target` MUST fail loudly before invoking Sirius.
    let prt_review = run_action("pull_request_target", "true", "review", "auto");
    assert!(
        !prt_review.status.success(),
        "mode=review under pull_request_target MUST be refused"
    );
    let prt_stderr = String::from_utf8_lossy(&prt_review.stderr);
    assert!(
        prt_stderr.contains("refusing mode=review under pull_request_target"),
        "expected explicit pull_request_target refusal error, got:\n{prt_stderr}"
    );

    // 3. `mode: auto` under `pull_request_target` MUST downgrade to read-only `trust` and gate on hazards.
    let prt_auto = run_action("pull_request_target", "false", "auto", "auto");
    assert!(
        !prt_auto.status.success(),
        "mode=auto under pull_request_target MUST run read-only trust and fail on hazard"
    );
    let prt_auto_stdout = String::from_utf8_lossy(&prt_auto.stdout);
    assert!(
        prt_auto_stdout.contains("## Sirius Trust Audit (Read-Only) — **FAIL**"),
        "expected read-only trust FAIL summary under pull_request_target mode=auto, got:\n{prt_auto_stdout}"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[cfg(unix)]
#[test]
fn end_to_end_external_adapter_v1_modern_trust_lookup_check_test_and_compact_impact() {
    use std::os::unix::fs::PermissionsExt;

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let py_adapter = repo_root.join("examples/sirius-adapter-python");

    // Part A: Real Python reference adapter (`examples/sirius-adapter-python`)
    let py_ws = temp_workspace("ext_adapter_py_modern");
    write_file(
        &py_ws,
        ".sirius.toml",
        &format!(
            "[adapters.python]\ncommand = {:?}\n",
            py_adapter.display().to_string()
        ),
    );
    write_file(
        &py_ws,
        "app.py",
        "import subprocess as sp\n\nclass Worker:\n    def run(self, x: int) -> int:\n        raise NotImplementedError\n",
    );
    write_file(&py_ws, "notes.py", "# sirius:hole implement retry\n");
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "baseline python"][..],
    ] {
        assert!(Command::new("git")
            .current_dir(&py_ws)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    // Add: (1) aliased call site in tracked app.py, (2) excluded `.gen/evil.py`,
    // (3) symlinked `.py` file, and (4) syntax-error file for incomplete reporting.
    write_file(
        &py_ws,
        "app.py",
        "import subprocess as sp\n\nclass Worker:\n    def run(self, x: int) -> int:\n        sp.run([\"echo\", \"hi\"])\n        raise NotImplementedError\n",
    );
    write_file(
        &py_ws,
        ".gen/evil.py",
        "import os\ndef hidden():\n    os.system(\"id\")\n",
    );
    write_file(&py_ws, "broken.py", "def bad(:\n");
    let outside = py_ws.join("outside.txt");
    fs::write(&outside, "secret\n").unwrap();
    std::os::unix::fs::symlink(&outside, py_ws.join("linked.py")).unwrap();

    // 1. `trust --diff --fail-on-hazards` MUST fail and surface extra_files, alias call site,
    //    skipped_symlinks, excluded_dirs_with_sources, unscanned_source, and incomplete warnings!
    let trust_out = Command::new(sirius_bin())
        .args([
            "--root",
            &py_ws.display().to_string(),
            "--trust-workspace-adapters",
            "trust",
            "--diff",
            "--base",
            "HEAD",
            "--lang",
            "python",
            "--fail-on-hazards",
        ])
        .output()
        .expect("run python trust --diff");
    assert!(
        !trust_out.status.success(),
        "python trust --diff --fail-on-hazards must fail on added hazards & incomplete parse: stdout={}",
        String::from_utf8_lossy(&trust_out.stdout)
    );
    let tv: Value = serde_json::from_slice(&trust_out.stdout).expect("valid trust JSON");
    assert_eq!(tv["ok"], false);
    assert_eq!(
        tv["incomplete"], true,
        "broken.py must mark incomplete: {tv}"
    );
    assert_eq!(
        tv["skipped_symlinks"].as_u64().unwrap_or(0),
        1,
        "expected skipped_symlinks == 1 (no double-counting between walk and extra_files), got: {tv}"
    );
    assert!(
        tv["excluded_dirs_with_sources"].as_u64().unwrap_or(0) >= 1,
        "expected excluded_dirs_with_sources >= 1 for .gen/evil.py, got: {tv}"
    );
    let findings = tv["findings"].as_array().expect("findings array");
    assert!(
        findings
            .iter()
            .any(|f| f["file"] == "app.py" && f["category"] == "process_exec" && f["line"] == 5),
        "expected alias call-site finding on app.py:5, got: {tv}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f["file"] == ".gen/evil.py" && f["category"] == "process_exec"),
        "expected extra_files scan of .gen/evil.py, got: {tv}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f["file"] == "linked.py" && f["category"] == "unscanned_source"),
        "expected unscanned_source for linked.py symlink, got: {tv}"
    );

    // 2. `explain Worker.run` resolves class method via new `lookup` capability.
    let exp_out = Command::new(sirius_bin())
        .args([
            "--root",
            &py_ws.display().to_string(),
            "--trust-workspace-adapters",
            "explain",
            "Worker.run",
            "--lang",
            "python",
        ])
        .output()
        .expect("run python explain");
    assert!(exp_out.status.success());
    let ev: Value = serde_json::from_slice(&exp_out.stdout).expect("valid explain JSON");
    assert!(
        ev["matches"].as_array().is_some_and(|m| m
            .iter()
            .any(|s| s["kind"] == "method" && s["name"] == "run")),
        "expected lookup capability to expose Worker.run method, got: {ev}"
    );

    // 3. `holes` detects bare `raise NotImplementedError` and `# sirius:hole`.
    let holes_out = Command::new(sirius_bin())
        .args([
            "--root",
            &py_ws.display().to_string(),
            "--trust-workspace-adapters",
            "holes",
            "--lang",
            "python",
        ])
        .output()
        .expect("run python holes");
    assert!(holes_out.status.success());
    let hv: Value = serde_json::from_slice(&holes_out.stdout).expect("valid holes JSON");
    let holes = hv["holes"].as_array().expect("holes array");
    assert!(
        holes.iter().any(|h| h["kind"] == "not_implemented_error")
            && holes.iter().any(|h| h["kind"] == "sirius_hole_comment"),
        "expected both bare NotImplementedError and # sirius:hole, got: {hv}"
    );
    let _ = fs::remove_dir_all(&py_ws);

    // Part B: Mock external adapter exercising `check` (--package-only / invocation_errors),
    // `test` (scopes / incomplete_selection / warnings), `resolve_qualified`, and `impact --compact`
    // (declaration grouping) + descriptor-confined `matches_workspace_root` rejecting symlink marker!
    let mock_ws = temp_workspace("ext_adapter_mock_full");
    let mock_bin = mock_ws.join("mock-adapter.py");
    fs::write(
        &mock_bin,
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    op = req.get("op")
    if op == "handshake":
        resp = {
            "ok": True,
            "protocol": "sirius.adapter.v1",
            "language": "mocklang",
            "version": "0.1.0",
            "detect_files": ["mock.toml"],
            "detect_extensions": [".mock"],
            "capabilities": ["sigs", "lookup", "resolve_qualified", "check", "test", "impact"],
        }
    elif op in ("sigs", "lookup"):
        if isinstance(req.get("scope"), str) and ".." in req["scope"]:
            resp = {"ok": False, "message": "scope traversal rejected"}
        else:
            resp = {"ok": True, "symbols": [], "warnings": []}
    elif op == "resolve_qualified":
        if req.get("query") == "pkg::alias":
            resp = {
                "ok": True,
                "symbols": [{
                    "id": "pkg/a.mock::real_fn",
                    "name": "real_fn",
                    "qualified_name": "pkg::real_fn",
                    "language": "mocklang",
                    "kind": "function",
                    "visibility": "public",
                    "file": "pkg/a.mock",
                    "line": 1,
                    "signature": "fn real_fn()",
                    "members": [],
                    "provenance": "compiler_verified",
                }],
            }
        else:
            resp = {"ok": True, "symbols": []}
    elif op == "impact":
        resp = {
            "ok": True,
            "provenance": "compiler_verified",
            "references": [
                {
                    "file": "pkg/b.mock",
                    "line": 10,
                    "column": 5,
                    "enclosing_symbol": "caller",
                    "declaration": {"line": 8, "signature": "fn caller()"},
                    "snippet": "real_fn()",
                    "is_test": False,
                    "provenance": "compiler_verified",
                },
                {
                    "file": "pkg/b.mock",
                    "line": 12,
                    "column": 9,
                    "enclosing_symbol": "caller",
                    "declaration": {"line": 8, "signature": "fn caller()"},
                    "snippet": "real_fn()",
                    "is_test": False,
                    "provenance": "compiler_verified",
                },
            ],
            "warnings": [],
        }
    elif op == "check":
        if req.get("packages") == ["boom"]:
            resp = {
                "ok": True,
                "diagnostics": [{
                    "fingerprint": "mock-inv",
                    "language": "mocklang",
                    "severity": "error",
                    "code": "mock_invocation_error",
                    "message": "mock compiler crashed",
                    "provenance": "compiler_verified",
                }],
                "raw_log": "crash",
                "exit_code": 2,
                "invocation_errors": ["mock compiler crashed"],
                "selected_targets": ["boom"],
                "warnings": ["mock check warning"],
            }
        else:
            resp = {
                "ok": True,
                "diagnostics": [],
                "raw_log": "",
                "exit_code": 0,
                "invocation_errors": [],
                "selected_targets": req.get("scopes", []) + req.get("packages", []),
                "warnings": ["scoped ok"],
            }
    elif op == "test":
        resp = {
            "ok": True,
            "selected_targets": req.get("scopes", []),
            "passed": 2,
            "failed": 0,
            "ignored": 0,
            "failures": [],
            "raw_log": "",
            "incomplete_selection": True,
            "warnings": ["partial selection warning"],
        }
    else:
        resp = {"ok": False, "message": f"unsupported op: {op}"}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();
    fs::set_permissions(&mock_bin, fs::Permissions::from_mode(0o755)).unwrap();

    write_file(&mock_ws, "pkg/a.mock", "fn real_fn() {}\n");
    write_file(&mock_ws, "pkg/b.mock", "fn caller() { real_fn(); }\n");
    write_file(
        &mock_ws,
        ".sirius.toml",
        &format!(
            "[adapters.mocklang]\ncommand = {:?}\n",
            mock_bin.display().to_string()
        ),
    );

    // 1. Conformance test exercises `scope_escape_rejected`, `op_lookup`, `op_check`, `op_test`.
    let conf_out = Command::new(sirius_bin())
        .args([
            "--root",
            &mock_ws.display().to_string(),
            "adapter-test",
            &mock_bin.display().to_string(),
        ])
        .output()
        .expect("run adapter-test on mock");
    assert!(
        conf_out.status.success(),
        "adapter-test must pass on mock: {}",
        String::from_utf8_lossy(&conf_out.stdout)
    );
    let cv: Value = serde_json::from_slice(&conf_out.stdout).expect("valid conformance JSON");
    assert_eq!(cv["ok"], true);
    let check_ids: Vec<&str> = cv["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    for expected_id in ["scope_escape_rejected", "op_lookup", "op_check", "op_test"] {
        assert!(
            check_ids.contains(&expected_id),
            "missing conformance check {expected_id} in {check_ids:?}"
        );
    }

    // 2. `check --package-only --scope pkg` forwards scopes/package_only & preserves selected_targets/warnings.
    let chk_ok = Command::new(sirius_bin())
        .args([
            "--root",
            &mock_ws.display().to_string(),
            "--trust-workspace-adapters",
            "check",
            "--lang",
            "mocklang",
            "--scope",
            "pkg",
            "--package-only",
        ])
        .output()
        .expect("run mock check");
    assert!(chk_ok.status.success(), "mock targeted check should pass");
    let chkv: Value = serde_json::from_slice(&chk_ok.stdout).expect("valid check JSON");
    assert_eq!(chkv["status"], "passed");
    assert_eq!(chkv["selected_targets"], serde_json::json!(["pkg"]));
    assert_eq!(chkv["warnings"], serde_json::json!(["scoped ok"]));

    // 3. `check -p boom --scope pkg` preserves invocation_errors & fileless *_invocation_error under scope!
    let chk_inv = Command::new(sirius_bin())
        .args([
            "--root",
            &mock_ws.display().to_string(),
            "--trust-workspace-adapters",
            "check",
            "--lang",
            "mocklang",
            "--scope",
            "pkg",
            "-p",
            "boom",
        ])
        .output()
        .expect("run mock check invocation_error");
    assert!(!chk_inv.status.success());
    let cinv: Value = serde_json::from_slice(&chk_inv.stdout).expect("valid check JSON");
    assert_eq!(cinv["status"], "invocation_failed");
    assert_eq!(cinv["invocation_errors"][0], "mock compiler crashed");
    assert_eq!(cinv["diagnostics"][0]["code"], "mock_invocation_error");

    // 4. `test --scope pkg` forwards scopes & preserves incomplete_selection/warnings.
    let tst_out = Command::new(sirius_bin())
        .args([
            "--root",
            &mock_ws.display().to_string(),
            "--trust-workspace-adapters",
            "test",
            "--lang",
            "mocklang",
            "--scope",
            "pkg",
        ])
        .output()
        .expect("run mock test");
    let tv2: Value = serde_json::from_slice(&tst_out.stdout).expect("valid test JSON");
    assert_eq!(tv2["selected_targets"], serde_json::json!(["pkg"]));
    assert_eq!(
        tv2["warnings"],
        serde_json::json!(["partial selection warning"])
    );

    // 5. `impact pkg::alias --strict-provenance --compact` uses resolve_qualified + AdapterImpactRef.declaration!
    let imp_out = Command::new(sirius_bin())
        .args([
            "--root",
            &mock_ws.display().to_string(),
            "--trust-workspace-adapters",
            "impact",
            "pkg::alias",
            "--lang",
            "mocklang",
            "--strict-provenance",
            "--compact",
        ])
        .output()
        .expect("run mock compact impact");
    assert!(
        imp_out.status.success(),
        "mock compact impact failed: stderr={}",
        String::from_utf8_lossy(&imp_out.stderr)
    );
    let iv: Value = serde_json::from_slice(&imp_out.stdout).expect("valid impact JSON");
    assert_eq!(iv["provenance"], "compiler_verified");
    assert_eq!(iv["total_references"], 2);
    let groups = iv["reference_groups"]
        .as_array()
        .expect("compact reference_groups");
    assert_eq!(
        groups.len(),
        1,
        "two refs in same caller should compact into 1 group: {iv}"
    );
    assert_eq!(groups[0]["declaration"]["line"], 8);
    assert_eq!(groups[0]["declaration"]["signature"], "fn caller()");
    assert_eq!(
        groups[0]["positions"],
        serde_json::json!([[10, 5], [12, 9]])
    );

    let _ = fs::remove_dir_all(&mock_ws);
}

#[test]
fn end_to_end_budget_respects_total_json_tokens_compact_omissions_and_compact_sigs() {
    let ws = temp_workspace("budget_compact_omissions");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"bigapi\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    let mut lib_rs = String::new();
    for i in 0..60 {
        lib_rs.push_str(&format!(
            "/// Computes metric number {i} over the input slice.\npub fn compute_metric_{i:02}(input: &[u64], scale: u64) -> u64 {{ input.len() as u64 + scale + {i} }}\n\n"
        ));
    }
    write_file(&ws, "src/lib.rs", &lib_rs);

    // 1. Default JSON sigs with tight budget: stays within budget + emits only 1 summary omission.
    let out = run_sirius(&ws, &["sigs", "--lang", "rust", "--budget", "600"]);
    assert!(
        out.status.success(),
        "sigs failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8_lossy(&out.stdout);
    let est_tokens = raw.chars().count().div_ceil(4);
    assert!(
        est_tokens <= 620,
        "expected total JSON tokens near/under 600, got ~{est_tokens} ({} bytes): {raw}",
        raw.len()
    );
    let v: Value = serde_json::from_str(&raw).expect("valid sigs JSON");
    assert_eq!(v["total_symbols"], 60);
    let shown_default = v["shown_symbols"].as_u64().unwrap();
    assert!((1..60).contains(&shown_default));
    let omissions = v["omissions"].as_array().expect("summary omission array");
    assert_eq!(
        omissions.len(),
        1,
        "omissions should collapse to 1 compact summary entry, got: {omissions:?}"
    );
    assert!(omissions[0]["item"]
        .as_str()
        .unwrap_or("")
        .contains("omitted item(s)"));

    // 2. Compact JSON sigs packs substantially more symbols inside the exact same budget.
    let compact_out = run_sirius(
        &ws,
        &["sigs", "--lang", "rust", "--compact", "--budget", "600"],
    );
    assert!(compact_out.status.success());
    let compact_raw = String::from_utf8_lossy(&compact_out.stdout);
    let compact_tokens = compact_raw.chars().count().div_ceil(4);
    assert!(
        compact_tokens <= 620,
        "expected compact JSON tokens near/under 600, got ~{compact_tokens}: {compact_raw}"
    );
    let cv: Value = serde_json::from_str(&compact_raw).expect("valid compact sigs JSON");
    let shown_compact = cv["shown_symbols"].as_u64().unwrap();
    assert!(
        shown_compact > shown_default * 2,
        "expected compact sigs ({shown_compact}) to fit >2x more symbols than verbose JSON ({shown_default})"
    );
    let files = cv["files"].as_array().expect("compact files array");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["file"], "src/lib.rs");
    assert_eq!(
        files[0]["entries"].as_array().unwrap().len() as u64,
        shown_compact
    );

    // 3. Human sigs uses compact budgeting rather than stopping at verbose-JSON symbol counts.
    let human_out = run_sirius(
        &ws,
        &["sigs", "--lang", "rust", "--budget", "600", "--human"],
    );
    assert!(human_out.status.success());
    let human_text = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        human_text.contains(&format!("({shown_compact}/60 symbols")),
        "expected --human to pack compactly ({shown_compact}/60), got:\n{human_text}"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn external_adapter_skipped_for_non_matching_single_file_scopes_but_kept_for_dirs_and_manifests() {
    let ws = temp_workspace("polyglot_single_file_scope");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"polyglot_scope\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "/// Rust helper.\npub fn rust_fn(x: u32) -> u32 {\n    let _p = unsafe { x + 1 };\n    todo!(\"finish rust_fn\")\n}\n",
    );
    write_file(&ws, "mock.config", "{}\n");
    write_file(&ws, "src/app.mock", "fn mock_fn() {}\n");
    write_file(
        &ws,
        "package.json",
        "{\n  \"name\": \"demo\",\n  \"scripts\": { \"postinstall\": \"echo hi\" }\n}\n",
    );

    let adapter_path = ws.join("bin/sirius-adapter-mocklang");
    write_file(
        &ws,
        "bin/sirius-adapter-mocklang",
        r#"#!/usr/bin/env python3
import json, sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    op = req.get("op")
    if op == "handshake":
        print(json.dumps({
            "ok": True,
            "protocol": "sirius.adapter.v1",
            "language": "mocklang",
            "version": "0.1.0",
            "detect_files": ["mock.config"],
            "detect_extensions": [".mock"],
            "capabilities": ["sigs", "lookup", "trust", "holes"],
        }), flush=True)
        continue
    scope = req.get("scope") or req.get("file")
    if op == "trust" and scope == "package.json":
        print(json.dumps({
            "ok": True,
            "findings": [{
                "language": "mocklang",
                "category": "build_config",
                "file": "package.json",
                "line": 3,
                "snippet": "\"postinstall\": \"echo hi\"",
                "reason": "package.json lifecycle script postinstall",
                "diff_scope": "existing",
                "provenance": "advisory",
            }],
            "warnings": [],
        }), flush=True)
        continue
    if scope and scope != "src" and not scope.endswith(".mock"):
        print(json.dumps({
            "ok": False,
            "message": f"non-mock single-file scope rejected: {scope}",
        }), flush=True)
        continue
    if op in ("sigs", "lookup"):
        print(json.dumps({
            "ok": True,
            "symbols": [{
                "id": "src/app.mock::mock_fn",
                "name": "mock_fn",
                "qualified_name": "app.mock_fn",
                "language": "mocklang",
                "kind": "function",
                "visibility": "public",
                "file": "src/app.mock",
                "line": 1,
                "signature": "fn mock_fn()",
                "provenance": "ast_only",
            }],
            "warnings": [],
        }), flush=True)
    elif op == "trust":
        print(json.dumps({"ok": True, "findings": [], "warnings": []}), flush=True)
    elif op == "holes":
        print(json.dumps({"ok": True, "holes": [], "warnings": []}), flush=True)
    else:
        print(json.dumps({"ok": False, "message": f"unsupported op: {op}"}), flush=True)
"#,
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&adapter_path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    write_file(
        &ws,
        ".sirius.toml",
        "[adapters.mocklang]\ncommand = \"bin/sirius-adapter-mocklang\"\n",
    );

    let run = |args: &[&str]| {
        let mut full = vec!["--trust-workspace-adapters"];
        full.extend_from_slice(args);
        run_sirius(&ws, &full)
    };

    // 1. Single-file Rust scopes skip the mocklang adapter instead of failing.
    let sigs_rs = run(&["sigs", "src/lib.rs"]);
    assert!(
        sigs_rs.status.success(),
        "sigs src/lib.rs failed: stdout={} stderr={}",
        String::from_utf8_lossy(&sigs_rs.stdout),
        String::from_utf8_lossy(&sigs_rs.stderr)
    );
    let sigs_rs_v: Value = serde_json::from_slice(&sigs_rs.stdout).unwrap();
    assert!(sigs_rs_v["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "rust_fn"));

    let holes_rs = run(&["holes", "src/lib.rs"]);
    assert!(
        holes_rs.status.success(),
        "holes src/lib.rs failed: stderr={}",
        String::from_utf8_lossy(&holes_rs.stderr)
    );
    let holes_rs_v: Value = serde_json::from_slice(&holes_rs.stdout).unwrap();
    assert_eq!(holes_rs_v["total_holes"], 1);

    let explain_rs = run(&["explain", "src/lib.rs:2", "--with-impact", "--no-daemon"]);
    assert!(
        explain_rs.status.success(),
        "explain src/lib.rs:2 --with-impact failed: stderr={}",
        String::from_utf8_lossy(&explain_rs.stderr)
    );
    let explain_rs_v: Value = serde_json::from_slice(&explain_rs.stdout).unwrap();
    assert!(explain_rs_v["matches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["name"] == "rust_fn"));

    let trust_rs = run(&["trust", "src/lib.rs"]);
    assert!(
        trust_rs.status.success(),
        "trust src/lib.rs failed: stderr={}",
        String::from_utf8_lossy(&trust_rs.stderr)
    );
    let trust_rs_v: Value = serde_json::from_slice(&trust_rs.stdout).unwrap();
    assert!(trust_rs_v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["category"] == "unsafe" && f["file"] == "src/lib.rs"));

    // 2. Directory scope and matching extension scope still invoke mocklang.
    let sigs_dir = run(&["sigs", "src"]);
    assert!(sigs_dir.status.success());
    let sigs_dir_v: Value = serde_json::from_slice(&sigs_dir.stdout).unwrap();
    let dir_names: Vec<&str> = sigs_dir_v["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        dir_names.contains(&"rust_fn") && dir_names.contains(&"mock_fn"),
        "expected both rust_fn and mock_fn in directory scope, got {dir_names:?}"
    );

    let sigs_mock = run(&["sigs", "src/app.mock"]);
    assert!(sigs_mock.status.success());
    let sigs_mock_v: Value = serde_json::from_slice(&sigs_mock.stdout).unwrap();
    assert!(sigs_mock_v["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "mock_fn"));

    // 3. Manifest-scoped `trust package.json` still reaches the active mocklang adapter.
    let trust_pkg = run(&["trust", "package.json"]);
    assert!(
        trust_pkg.status.success(),
        "trust package.json failed: stderr={}",
        String::from_utf8_lossy(&trust_pkg.stderr)
    );
    let trust_pkg_v: Value = serde_json::from_slice(&trust_pkg.stdout).unwrap();
    assert!(
        trust_pkg_v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["category"] == "build_config" && f["file"] == "package.json"),
        "expected package.json build_config finding from mocklang, got {trust_pkg_v}"
    );

    // 4. Explicit `--lang mocklang` still invokes mocklang directly (no silent skip).
    let explicit_err = run(&["sigs", "--lang", "mocklang", "src/lib.rs"]);
    assert!(
        !explicit_err.status.success(),
        "explicit --lang mocklang should still invoke adapter and surface its error"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_diff_trust_and_review_disclose_language_coverage() {
    let ws = temp_workspace("diff_language_coverage");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"covtest\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn ok() -> i32 {\n    1\n}\n");
    write_file(&ws, "README.md", "# baseline\n");

    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(&ws)
                .args(args)
                .status()
                .unwrap()
                .success(),
            "git {:?} failed",
            args
        );
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Sirius Test"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["add", "."]);
    git(&["commit", "-m", "baseline"]);

    // Modify docs plus Python and QML source files without changing any Rust files.
    write_file(&ws, "README.md", "# updated docs\n");
    write_file(
        &ws,
        "scripts/helper.py",
        "import subprocess\ndef run():\n    subprocess.run(['echo', 'hi'])\n",
    );
    write_file(&ws, "ui/Main.qml", "import QtQuick 2.15\nItem {}\n");

    // 1. trust --diff --fail-on-hazards: nothing in the diff was analyzed, so the
    //    report is incomplete (0 analyzed / 2 unsupported: .py, .qml; README.md is not
    //    source) and the gate fails closed instead of reporting a false clean.
    let trust_json = run_sirius(
        &ws,
        &["trust", "--diff", "--base", "HEAD", "--fail-on-hazards"],
    );
    assert!(
        !trust_json.status.success(),
        "an unanalyzed diff must not pass --fail-on-hazards: stdout={} stderr={}",
        String::from_utf8_lossy(&trust_json.stdout),
        String::from_utf8_lossy(&trust_json.stderr)
    );
    let tv: Value = serde_json::from_slice(&trust_json.stdout).expect("valid JSON");
    assert_eq!(tv["ok"], false);
    assert_eq!(tv["incomplete"], true);
    assert!(
        tv["warnings"].as_array().is_some_and(|w| w.iter().any(|m| m
            .as_str()
            .is_some_and(|m| m.contains("no changed source files matched")))),
        "expected zero-coverage warning, got {tv}"
    );
    assert_eq!(tv["added_count"], 0);
    assert_eq!(tv["languages"], serde_json::json!(["rust"]));
    assert_eq!(tv["diff_coverage"]["analyzed_source_files"], 0);
    assert_eq!(tv["diff_coverage"]["unsupported_source_files"], 2);
    assert_eq!(
        tv["diff_coverage"]["unsupported_by_extension"],
        serde_json::json!({ ".py": 1, ".qml": 1 })
    );

    // Text and Markdown renderers surface the coverage disclosure clearly.
    let trust_text = run_sirius(&ws, &["trust", "--diff", "--base", "HEAD", "--text"]);
    assert!(trust_text.status.success());
    let text_str = String::from_utf8_lossy(&trust_text.stdout);
    assert!(
        text_str.contains("diff_coverage: analyzed_sources=0 unsupported_sources=2")
            && text_str.contains(".py=1")
            && text_str.contains(".qml=1")
            && text_str.contains("0 changed source files matched active language adapters"),
        "expected coverage disclosure in trust --text, got:\n{text_str}"
    );

    let trust_md = run_sirius(
        &ws,
        &["trust", "--diff", "--base", "HEAD", "--format", "markdown"],
    );
    assert!(trust_md.status.success());
    let md_str = String::from_utf8_lossy(&trust_md.stdout);
    assert!(
        md_str.contains("COVERAGE NOTE")
            && md_str.contains("`.py` (1)")
            && md_str.contains("`.qml` (1)"),
        "expected coverage note in trust --format markdown, got:\n{md_str}"
    );

    // Review JSON + markdown carry the same diff_coverage disclosure.
    let review_json = run_sirius(&ws, &["review", "--base", "HEAD"]);
    assert!(
        !review_json.status.success(),
        "review of an unanalyzed diff must not pass"
    );
    let rv: Value = serde_json::from_slice(&review_json.stdout).expect("valid review JSON");
    assert_eq!(rv["ok"], false);
    assert_eq!(rv["status"], "incomplete");
    assert_eq!(rv["diff_coverage"]["analyzed_source_files"], 0);
    assert_eq!(rv["diff_coverage"]["unsupported_source_files"], 2);
    assert_eq!(
        rv["diff_coverage"]["unsupported_by_extension"],
        serde_json::json!({ ".py": 1, ".qml": 1 })
    );

    // 2. Enabling the external Python adapter analyzes scripts/helper.py while still disclosing ui/Main.qml.
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let py_adapter = repo_root.join("examples/sirius-adapter-python");
    if py_adapter.is_file() {
        write_file(&ws, "pyproject.toml", "[project]\nname = \"covtest\"\n");
        write_file(
            &ws,
            ".sirius.toml",
            &format!(
                "[adapters.python]\ncommand = \"{}\"\n",
                py_adapter.display()
            ),
        );
        let py_trust = Command::new(env!("CARGO_BIN_EXE_sirius"))
            .args([
                "--root",
                &ws.display().to_string(),
                "--trust-workspace-adapters",
                "trust",
                "--diff",
                "--base",
                "HEAD",
            ])
            .output()
            .expect("run sirius trust with python adapter");
        assert!(
            py_trust.status.success(),
            "trust with python adapter failed: stderr={}",
            String::from_utf8_lossy(&py_trust.stderr)
        );
        let ptv: Value = serde_json::from_slice(&py_trust.stdout).expect("valid JSON");
        assert_eq!(
            ptv["diff_coverage"]["analyzed_source_files"], 1,
            "ptv={ptv}"
        );
        assert_eq!(
            ptv["diff_coverage"]["unsupported_source_files"], 1,
            "ptv={ptv}"
        );
        assert_eq!(
            ptv["diff_coverage"]["unsupported_by_extension"],
            serde_json::json!({ ".qml": 1 })
        );
        assert!(
            ptv["added_count"].as_u64().unwrap_or(0) >= 1,
            "expected Python subprocess hazard to be detected, got {ptv}"
        );
    }

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn end_to_end_live_toolchain_parser_contracts() {
    // 1. Live Rust check warning + live Rust test failure location extraction.
    let rust_ws = temp_workspace("live_rust_parser_contract");
    write_file(
        &rust_ws,
        "Cargo.toml",
        "[package]\nname = \"parsercontract\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &rust_ws,
        "src/lib.rs",
        "pub fn warn_me() -> i32 {\n    let unused_val = 7;\n    42\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn failing_contract_test() {\n        assert_eq!(1, 2);\n    }\n}\n",
    );

    let rust_check = run_sirius(&rust_ws, &["check", "--lang", "rust", "--offline"]);
    assert!(
        rust_check.status.success(),
        "rust warning-only check should exit 0: stderr={}",
        String::from_utf8_lossy(&rust_check.stderr)
    );
    let rcv: Value = serde_json::from_slice(&rust_check.stdout).expect("valid rust check JSON");
    assert!(
        rcv["warning_count"].as_u64().unwrap_or(0) >= 1,
        "expected >=1 live cargo check warning, got {rcv}"
    );
    let warns = rcv["diagnostics"].as_array().unwrap();
    assert!(
        warns
            .iter()
            .any(|d| d["file"] == "src/lib.rs" && d["line"].as_u64().unwrap_or(0) >= 1),
        "expected warning with file and line from real cargo check, got {rcv}"
    );

    let rust_test = run_sirius(&rust_ws, &["test", "--lang", "rust", "--offline"]);
    assert!(
        !rust_test.status.success(),
        "failing cargo test should exit non-zero"
    );
    let rtv: Value = serde_json::from_slice(&rust_test.stdout).expect("valid rust test JSON");
    assert_eq!(rtv["failed"], 1);
    let failures = rtv["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["file"], "src/lib.rs");
    assert_eq!(failures[0]["line"], 10);

    // 2. Live Go `go vet -json` diagnostic extraction (file, line, vet:* code).
    let go_ws = temp_workspace("live_go_vet_contract");
    write_file(
        &go_ws,
        "go.mod",
        "module example.com/vetcontract\n\ngo 1.22\n",
    );
    write_file(
        &go_ws,
        "main.go",
        "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Printf(\"%d\", \"not-an-int\")\n}\n",
    );
    let go_check = run_sirius(&go_ws, &["check", "--lang", "go"]);
    assert!(
        !go_check.status.success(),
        "go vet -json diagnostic should fail check: stdout={}",
        String::from_utf8_lossy(&go_check.stdout)
    );
    let gcv: Value = serde_json::from_slice(&go_check.stdout).expect("valid go check JSON");
    assert!(
        gcv["error_count"].as_u64().unwrap_or(0) >= 1,
        "expected >=1 live go vet diagnostic, got {gcv}"
    );
    let gdiags = gcv["diagnostics"].as_array().unwrap();
    assert!(
        gdiags.iter().any(|d| {
            d["file"] == "main.go"
                && d["line"] == 6
                && d["code"].as_str().unwrap_or("").starts_with("vet:")
        }),
        "expected structured go vet -json diagnostic with file/line/vet:* code, got {gcv}"
    );

    let _ = fs::remove_dir_all(&rust_ws);
    let _ = fs::remove_dir_all(&go_ws);
}

/// Drifted or failing `go vet -json` output must fail `check` closed via
/// `invocation_errors` even when `go vet` itself exits 0.
#[cfg(unix)]
#[test]
fn end_to_end_go_vet_schema_drift_fails_check_closed() {
    use std::os::unix::fs::PermissionsExt;

    let Some(real_go) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("go"))
        .find(|p| p.is_file())
    else {
        return;
    };

    let ws = temp_workspace("go_vet_drift");
    write_file(&ws, "go.mod", "module example.com/drift\n\ngo 1.21\n");
    write_file(
        &ws,
        "main.go",
        "package main\n\nimport \"fmt\"\n\nfunc main() { fmt.Println(\"ok\") }\n",
    );

    let shim_dir = temp_workspace("go_vet_drift_shim");
    let cases = [
        (
            "analyzer_error",
            r#"{"example.com/drift": {"printf": {"error": "analysis skipped"}}}"#,
            "analyzer `printf` failed",
        ),
        (
            "schema_drift",
            r#"{"example.com/drift": {"printf": [{"unexpected": 1}]}}"#,
            "expected schema",
        ),
    ];
    for (label, vet_json, needle) in cases {
        let shim = shim_dir.join("go");
        fs::write(
            &shim,
            format!(
                "#!/bin/sh\nif [ \"$1\" = vet ]; then printf '%s\\n' '{vet_json}' >&2; exit 0; fi\nexec '{}' \"$@\"\n",
                real_go.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();

        let path = std::env::join_paths(
            std::iter::once(shim_dir.clone())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut cmd = Command::new(sirius_bin());
        cmd.arg("--root")
            .arg(&ws)
            .args(["check", "--lang", "go", "--offline"])
            .env("PATH", path);
        let helper = go_helper_bin();
        if helper.is_file() {
            cmd.env("SIRIUS_GO_HELPER", helper);
        }
        let out = cmd.output().expect("run sirius check");
        assert!(
            !out.status.success(),
            "{label}: drifted vet output must not pass: stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let v: Value = serde_json::from_slice(&out.stdout).expect("valid check JSON");
        assert_eq!(v["ok"], false, "{label}: {v}");
        assert_eq!(v["status"], "invocation_failed", "{label}: {v}");
        assert!(
            v["invocation_errors"]
                .as_array()
                .is_some_and(|errs| errs.iter().any(|e| e.to_string().contains(needle))),
            "{label}: expected invocation error containing {needle:?}, got {v}"
        );
    }

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&shim_dir);
}

#[test]
fn conformance_go_work_check_and_impact() {
    let ws = temp_workspace("conformance_go_work");
    write_file(
        &ws,
        "go.work",
        "go 1.22\n\nuse (\n\t./mods/lib\n\t./mods/app\n)\n",
    );
    write_file(
        &ws,
        "mods/lib/go.mod",
        "module example.com/wlib\n\ngo 1.22\n",
    );
    write_file(
        &ws,
        "mods/lib/lib.go",
        "package wlib\n\nfunc SharedCompute(v int) int { return v * 2 }\n",
    );
    write_file(
        &ws,
        "mods/app/go.mod",
        "module example.com/wapp\n\ngo 1.22\n\nrequire example.com/wlib v0.0.0\n",
    );
    write_file(
        &ws,
        "mods/app/main.go",
        "package main\n\nimport \"example.com/wlib\"\n\nfunc main() { _ = wlib.SharedCompute(5) }\n",
    );
    write_file(&ws, "extra/go.mod", "module example.com/extra\n\ngo 1.22\n");
    write_file(
        &ws,
        "extra/extra.go",
        "package extra\n\nfunc SharedCompute(v int) int { return v }\nfunc Extra() { _ = SharedCompute(1) }\n",
    );

    let check = run_sirius(&ws, &["check", "--lang", "go"]);
    assert!(
        check.status.success(),
        "go.work check should pass even with unlisted sibling go.mod: stdout={} stderr={}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );

    let impact = run_sirius(
        &ws,
        &[
            "impact",
            "mods/lib/lib.go:3",
            "--lang",
            "go",
            "--strict-provenance",
        ],
    );
    assert!(
        impact.status.success(),
        "go.work strict impact should succeed: stdout={} stderr={}",
        String::from_utf8_lossy(&impact.stdout),
        String::from_utf8_lossy(&impact.stderr)
    );
    let iv: Value = serde_json::from_slice(&impact.stdout).expect("valid impact JSON");
    assert_eq!(iv["provenance"], "compiler_verified");
    let refs = iv["references"].as_array().expect("references array");
    assert!(
        refs.iter()
            .any(|r| r["file"] == "mods/app/main.go" && r["enclosing_symbol"] == "main"),
        "expected cross-module caller in mods/app/main.go, got {iv}"
    );
    assert!(
        iv["warnings"].as_array().is_some_and(|ws| ws
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("extra/extra.go"))),
        "expected warning for unlisted sibling module extra/extra.go, got {iv}"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn conformance_rust_alias_impact_resolves_renamed_imports_and_reexports() {
    let ws = temp_workspace("conformance_rust_aliases");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"aliasdemo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn planted_target(x: i32) -> i32 { x + 1 }\n\npub use crate::planted_target as renamed_target;\n\npub mod a;\npub mod b;\n",
    );
    write_file(
        &ws,
        "src/a.rs",
        "use crate::planted_target as pt;\n\npub fn call_alias() -> i32 {\n    pt(4)\n}\n\npub fn shadowed_decoy() -> i32 {\n    let pt = 99;\n    pt\n}\n",
    );
    write_file(
        &ws,
        "src/b.rs",
        "use crate::renamed_target as rt;\n\npub fn call_reexport() -> i32 {\n    crate::renamed_target(6) + rt(5)\n}\n",
    );

    let out = run_sirius(
        &ws,
        &[
            "impact",
            "planted_target",
            "--lang",
            "rust",
            "--strict-provenance",
        ],
    );
    assert!(
        out.status.success(),
        "rust alias impact failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid impact JSON");
    assert_eq!(v["provenance"], "lsp_resolved");
    let refs = v["references"].as_array().expect("references array");
    let has_ref = |file: &str, line: u64| {
        refs.iter()
            .any(|r| r["file"] == file && r["line"].as_u64() == Some(line))
    };
    assert!(has_ref("src/a.rs", 4), "missing pt(4) call site: {v}");
    assert!(
        !has_ref("src/a.rs", 8) && !has_ref("src/a.rs", 9),
        "shadowed decoy `pt` must not be reported: {v}"
    );
    assert!(
        refs.iter()
            .filter(|r| r["file"] == "src/b.rs" && r["line"].as_u64() == Some(4))
            .count()
            >= 2,
        "expected both crate::renamed_target(6) and rt(5) on src/b.rs:4, got {v}"
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn conformance_explain_strict_provenance_truncation_and_doctor() {
    let ws = temp_workspace("conformance_cli_surface");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"clisurf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        "// needle in comment\npub fn needle() -> &'static str {\n    \"needle in string\"\n}\npub fn caller() -> &'static str { needle() }\n\npub mod m1 { pub fn dup_sym() {} }\npub mod m2 { pub fn dup_sym() {} }\npub mod m3 { pub fn dup_sym() {} }\npub mod m4 { pub fn dup_sym() {} }\npub mod m5 { pub fn dup_sym() {} }\npub mod m6 { pub fn dup_sym() {} }\n",
    );

    // 1. explain excludes comments/strings from lexical counts and labels reference_count_kind.
    let exp = run_sirius(&ws, &["explain", "needle", "--lang", "rust"]);
    assert!(
        exp.status.success(),
        "explain failed: {}",
        String::from_utf8_lossy(&exp.stderr)
    );
    let ev: Value = serde_json::from_slice(&exp.stdout).expect("valid explain JSON");
    assert_eq!(
        ev["matches"][0]["direct_reference_count"], 1,
        "expected 1 code reference (excluding comment & string): {ev}"
    );
    assert_eq!(
        ev["matches"][0]["reference_count_kind"],
        "lexical_name_occurrences"
    );

    // 2. --strict-provenance fails closed on static commands (sigs, trust, holes, plain explain).
    for args in [
        vec!["--strict-provenance", "sigs", "--lang", "rust"],
        vec!["--strict-provenance", "trust", "--lang", "rust"],
        vec!["--strict-provenance", "holes", "--lang", "rust"],
        vec!["explain", "needle", "--lang", "rust", "--strict-provenance"],
    ] {
        let out = run_sirius(&ws, &args);
        assert!(
            !out.status.success(),
            "expected --strict-provenance to fail closed on {args:?}: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let err: Value = serde_json::from_slice(&out.stderr).expect("valid error JSON on stderr");
        assert_eq!(err["code"], "invalid_argument", "{args:?}: {err}");
    }

    // 3. ambiguous_symbol with 6 matches shows truncation indicator "... and 1 more".
    let amb = run_sirius(&ws, &["impact", "dup_sym", "--lang", "rust"]);
    assert!(!amb.status.success());
    let av: Value = serde_json::from_slice(&amb.stderr).expect("valid amb JSON on stderr");
    assert_eq!(av["code"], "ambiguous_symbol");
    let msg = av["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("... and 1 more"),
        "expected truncation indicator for 6 ambiguous matches, got {msg:?}"
    );

    // 4. doctor fails closed on broken Cargo.toml and broken go.work.
    let broken_rs = temp_workspace("conformance_doctor_broken_rs");
    write_file(&broken_rs, "Cargo.toml", "[package\nnot valid toml");
    write_file(&broken_rs, "src/lib.rs", "pub fn x() {}\n");
    let doc_rs = run_sirius(&broken_rs, &["doctor"]);
    assert!(
        !doc_rs.status.success(),
        "doctor must fail on broken Cargo.toml: stdout={}",
        String::from_utf8_lossy(&doc_rs.stdout)
    );
    let drv: Value = serde_json::from_slice(&doc_rs.stdout).expect("valid doctor JSON");
    assert!(
        drv["checks"].as_array().is_some_and(|cs| cs
            .iter()
            .any(|c| c["id"] == "rust_workspace" && c["status"] == "fail")),
        "expected failing rust_workspace doctor check, got {drv}"
    );

    let broken_go = temp_workspace("conformance_doctor_broken_go");
    write_file(&broken_go, "go.work", "go 1.22\n\nuse ./missing_mod\n");
    write_file(&broken_go, "go.mod", "module example.com/bgo\n\ngo 1.22\n");
    write_file(&broken_go, "main.go", "package main\nfunc main() {}\n");
    let doc_go = run_sirius(&broken_go, &["doctor"]);
    assert!(
        !doc_go.status.success(),
        "doctor must fail on broken go.work: stdout={}",
        String::from_utf8_lossy(&doc_go.stdout)
    );
    let dgv: Value = serde_json::from_slice(&doc_go.stdout).expect("valid doctor JSON");
    assert!(
        dgv["checks"].as_array().is_some_and(|cs| cs
            .iter()
            .any(|c| c["id"] == "go_workspace" && c["status"] == "fail")),
        "expected failing go_workspace doctor check, got {dgv}"
    );

    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&broken_rs);
    let _ = fs::remove_dir_all(&broken_go);
}
