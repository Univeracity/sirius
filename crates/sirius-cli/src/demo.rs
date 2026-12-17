use crate::emit_error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

fn write_demo_file(root: &Path, rel: &str, content: &str) -> Result<(), String> {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::write(&full, content).map_err(|e| format!("write {}: {e}", full.display()))
}

fn run_step(exe: &Path, root: &Path, label: &str, args: &[&str]) -> Result<String, String> {
    println!("\n=== {label} ===");
    println!("$ sirius {}", args.join(" "));
    let mut cmd = Command::new(exe);
    sirius_core::policy::ensure_writable_go_cache_env(&mut cmd);
    let out = cmd
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("spawn sirius: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !stdout.trim().is_empty() {
        print!("{stdout}");
    }
    if !stderr.trim().is_empty() {
        eprint!("{stderr}");
    }
    if !out.status.success() {
        return Err(format!(
            "step '{label}' failed with exit status {}",
            out.status
        ));
    }
    Ok(stdout)
}

fn run_git(root: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn run_demo(keep: bool) -> ExitCode {
    if sirius_core::adapter::probe_version_line("rustfmt", &["--version"]).is_none() {
        return emit_error(
            "demo_prerequisite_missing",
            "rustfmt was not found on PATH; `sirius demo` requires rustfmt for the Rust profile check step",
            Some("Run `rustup component add rustfmt` and re-run `sirius demo`.".to_string()),
        );
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return emit_error("demo_failed", &e.to_string(), None),
    };

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let ws: PathBuf = std::env::temp_dir().join(format!("sirius-demo-{nanos}"));
    if let Err(e) = fs::create_dir_all(&ws) {
        return emit_error("demo_failed", &e.to_string(), None);
    }

    let setup = (|| -> Result<(), String> {
        write_demo_file(
            &ws,
            "Cargo.toml",
            "[package]\nname = \"sirius_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )?;
        write_demo_file(
            &ws,
            "src/lib.rs",
            r#"/// An invoice line item.
pub struct Invoice {
    pub subtotal: f64,
}

/// Computes VAT for an invoice.
pub fn compute_vat(inv: &Invoice, rate: f64) -> f64 {
    inv.subtotal * rate
}

pub fn total_with_vat(inv: &Invoice, rate: f64) -> f64 {
    inv.subtotal + compute_vat(inv, rate)
}
"#,
        )?;
        write_demo_file(&ws, "go.mod", "module example.com/siriusdemo\n\ngo 1.22\n")?;
        write_demo_file(
            &ws,
            "pkg/tax/tax.go",
            "package tax\n\n// ComputeVAT returns VAT for an amount.\nfunc ComputeVAT(amount float64) float64 {\n\treturn amount * 0.2\n}\n",
        )?;
        write_demo_file(
            &ws,
            "pkg/billing/billing.go",
            "package billing\n\nimport \"example.com/siriusdemo/pkg/tax\"\n\n// Total adds VAT to subtotal.\nfunc Total(sub float64) float64 {\n\treturn sub + tax.ComputeVAT(sub)\n}\n",
        )?;
        write_demo_file(
            &ws,
            "pkg/billing/billing_test.go",
            "package billing_test\n\nimport (\n\t\"example.com/siriusdemo/pkg/billing\"\n\t\"testing\"\n)\n\nfunc TestTotal(t *testing.T) {\n\tif billing.Total(100) != 120 {\n\t\tt.Fatal(\"unexpected total\")\n\t}\n}\n",
        )?;
        Ok(())
    })();

    if let Err(e) = setup {
        let _ = fs::remove_dir_all(&ws);
        return emit_error("demo_setup_failed", &e, None);
    }

    // Initialize baseline git commit so `trust --diff` and `review` show added vs baseline clearly.
    let _ = run_git(&ws, &["init", "-b", "main"]);
    let _ = run_git(&ws, &["config", "user.name", "Sirius Demo"]);
    let _ = run_git(&ws, &["config", "user.email", "demo@example.com"]);
    let _ = run_git(&ws, &["add", "."]);
    let _ = run_git(&ws, &["commit", "-m", "baseline"]);

    println!(
        "Sirius 10-second Rust + Go demo workspace: {}",
        ws.display()
    );

    // 1. Compact API skeleton across Rust + Go.
    if let Err(e) = run_step(
        &exe,
        &ws,
        "1. Budgeted Rust + Go API Skeletons",
        &["sigs", "--budget", "800", "--human"],
    ) {
        if !keep {
            let _ = fs::remove_dir_all(&ws);
        }
        return emit_error("demo_failed", &e, None);
    }

    // 2. Focused symbol explanation + compiler-verified cross-package Go callers.
    if let Err(e) = run_step(
        &exe,
        &ws,
        "2. Single-Call Symbol + Semantic Callers (Go go/types)",
        &[
            "explain",
            "ComputeVAT",
            "--with-impact",
            "--strict-provenance",
            "--human",
        ],
    ) {
        if !keep {
            let _ = fs::remove_dir_all(&ws);
        }
        return emit_error("demo_failed", &e, None);
    }

    // 3. Introduce an agent-style change with a new `unsafe` block and a `todo!` hole, then run `review --format markdown`.
    if let Err(e) = write_demo_file(
        &ws,
        "src/lib.rs",
        r#"/// An invoice line item.
pub struct Invoice {
    pub subtotal: f64,
}

/// Computes VAT for an invoice.
pub fn compute_vat(inv: &Invoice, rate: f64) -> f64 {
    inv.subtotal * rate
}

pub fn total_with_vat(inv: &Invoice, rate: f64) -> f64 {
    inv.subtotal + compute_vat(inv, rate)
}

/// # Safety
/// Caller must pass a valid pointer to an `f64`.
pub unsafe fn preview_discount(ptr: *const f64) -> f64 {
    let _raw = unsafe { *ptr };
    todo!("apply_tier_discount")
}
"#,
    ) {
        if !keep {
            let _ = fs::remove_dir_all(&ws);
        }
        return emit_error("demo_setup_failed", &e, None);
    }

    if let Err(e) = run_step(
        &exe,
        &ws,
        "3. PR Governance Summary (trust --diff + profile + holes)",
        &["review", "--offline", "--format", "markdown"],
    ) {
        if !keep {
            let _ = fs::remove_dir_all(&ws);
        }
        return emit_error("demo_failed", &e, None);
    }

    if keep {
        println!("\nDemo workspace preserved at: {}", ws.display());
    } else {
        let _ = fs::remove_dir_all(&ws);
        println!("\nDemo complete (temporary sandbox cleaned up). Pass --keep to inspect files.");
    }

    ExitCode::SUCCESS
}
