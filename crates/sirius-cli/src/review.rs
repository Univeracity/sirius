use crate::{emit_engine_error, print_json, OutputFormat};
use sirius_core::artifacts::{
    develish_bounded_strings, develish_path_anchor, develish_truncate, short_sha256,
};
use sirius_core::engine::{ReviewRequest, SiriusEngine};
use sirius_core::protocol::{DevelishToolResult, ReviewReport};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;

fn review_badge(report: &ReviewReport) -> &'static str {
    match report.status.as_str() {
        "failed" => "FAIL",
        "incomplete" => "INCOMPLETE",
        "no_targets" => "NO_TARGETS",
        "passed" => "PASS",
        _ if !report.ok => "FAIL",
        _ if report.incomplete => "INCOMPLETE",
        _ => "PASS",
    }
}

pub fn run_review(
    engine: &SiriusEngine,
    explicit_root: Option<&Path>,
    req: ReviewRequest,
    format: OutputFormat,
) -> ExitCode {
    let report = match engine.review(explicit_root, req) {
        Ok(r) => r,
        Err(err) => return emit_engine_error(&err),
    };

    match format {
        OutputFormat::Human => print_review_human(&report),
        OutputFormat::Markdown => print!("{}", render_review_markdown(&report)),
        OutputFormat::DevelishToolResult => {
            let receipt = review_report_to_develish_receipt(&report);
            if let Err(code) = print_json(&receipt) {
                return code;
            }
        }
        OutputFormat::Json => {
            if let Err(code) = print_json(&report) {
                return code;
            }
        }
    }

    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_review_human(report: &ReviewReport) {
    let status = review_badge(report);
    let scope_tag = if report.diff_scoped {
        match &report.base_ref {
            Some(b) => format!("diff vs {b}"),
            None => "diff vs HEAD".to_string(),
        }
    } else {
        "full workspace".to_string()
    };
    println!(
        "sirius review [{status}] ({scope_tag}, {}ms) — new_hazards={} (baseline={}) profile_violations={} (baseline={}) holes={} (baseline={})",
        report.duration_ms,
        report.added_hazard_count,
        report.existing_hazard_count,
        report.profile_violation_count,
        report.existing_profile_violation_count,
        report.hole_count,
        report.existing_hole_count
    );
    if !report.languages.is_empty() {
        let langs: Vec<&str> = report.languages.iter().map(|l| l.as_str()).collect();
        println!("  languages: {}", langs.join(", "));
    }
    if !report.profile_targets.is_empty() {
        println!("  profile_targets: {}", report.profile_targets.join(", "));
    }
    if !report.coverage_gaps.is_empty() {
        println!("  coverage_gaps: {}", report.coverage_gaps.join("; "));
    }
    if let Some(cov) = &report.diff_coverage {
        if cov.unsupported_source_files > 0 {
            let exts: Vec<String> = cov
                .unsupported_by_extension
                .iter()
                .map(|(ext, count)| format!("{ext}={count}"))
                .collect();
            println!(
                "  diff_coverage: analyzed_sources={} unsupported_sources={} ({})",
                cov.analyzed_source_files,
                cov.unsupported_source_files,
                exts.join(", ")
            );
            if cov.analyzed_source_files == 0 {
                println!(
                    "  note: 0 changed source files matched active language adapters; unsupported changes were not scanned."
                );
            }
        }
    }
    if !report.hazards.is_empty() {
        println!("New advisory hazards:");
        for h in report.hazards.iter().take(20) {
            println!(
                "  [{}] {}:{} — {} ({})",
                h.category.as_str(),
                h.file,
                h.line,
                h.reason,
                h.snippet
            );
        }
    }
    if !report.profile_findings.is_empty() {
        println!("Dialect profile violations:");
        for p in report.profile_findings.iter().take(20) {
            let loc = match p.line {
                Some(l) => format!("{}:{l}", p.file),
                None => p.file.clone(),
            };
            println!("  [{}] {} — {}", p.rule, loc, p.message);
        }
    }
    if !report.holes.is_empty() {
        println!("Open typed holes:");
        for h in report.holes.iter().take(20) {
            println!("  {}:{} [{}]", h.file, h.line, h.kind);
        }
    }
    if report.skipped_symlinks > 0 || report.excluded_dirs_with_sources > 0 {
        println!(
            "  coverage: skipped_symlinks={} excluded_dirs_with_sources={}",
            report.skipped_symlinks, report.excluded_dirs_with_sources
        );
    }
    if !report.changed_unscanned_files.is_empty() {
        println!(
            "  changed_unscanned_files ({}): {}",
            report.changed_unscanned_files.len(),
            report.changed_unscanned_files.join(", ")
        );
    }
    for w in &report.warnings {
        println!("  warning: {w}");
    }
}

fn review_markdown_badge(report: &ReviewReport) -> String {
    let base = review_badge(report);
    if base == "PASS" && report.added_hazard_count > 0 {
        let noun = if report.added_hazard_count == 1 {
            "new hazard"
        } else {
            "new hazards"
        };
        format!("ADVISORY — {} {noun}", report.added_hazard_count)
    } else {
        base.to_string()
    }
}

pub fn render_review_markdown(report: &ReviewReport) -> String {
    let mut out = String::new();
    let badge = review_markdown_badge(report);
    let scope = if report.diff_scoped {
        match &report.base_ref {
            Some(b) => format!("diff vs `{b}`"),
            None => "diff vs `HEAD`".to_string(),
        }
    } else {
        "workspace".to_string()
    };

    out.push_str(&format!("## Sirius Review — **{badge}**\n\n"));
    let langs_summary = if report.languages.is_empty() {
        "none".to_string()
    } else {
        report
            .languages
            .iter()
            .map(|l| l.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    out.push_str(&format!(
        "Scope: {scope} · Languages: `{langs_summary}` · Contract: `{}` · Duration: `{}ms`\n\n",
        report.contract, report.duration_ms
    ));
    if report.incomplete {
        out.push_str(&format!(
            "> **INCOMPLETE SCAN:** {} file(s)/subtree(s) could not be read or parsed; review failed closed to prevent false-clean results.\n\n",
            report.warnings.len()
        ));
    } else if report.status == "no_targets" {
        out.push_str(
            "> **NO TARGETS:** No supported Rust, Go, or configured external adapter targets were detected in this workspace; review did not pass.\n\n",
        );
    }
    if let Some(cov) = &report.diff_coverage {
        if cov.analyzed_source_files == 0 && cov.unsupported_source_files > 0 {
            let exts: Vec<String> = cov
                .unsupported_by_extension
                .iter()
                .map(|(ext, count)| format!("`{ext}` ({count})"))
                .collect();
            out.push_str(&format!(
                "> **COVERAGE NOTE:** No changed source files matched active language adapters (`{langs_summary}`). {} changed source file(s) outside active language coverage ({}) were not scanned.\n\n",
                cov.unsupported_source_files,
                exts.join(", ")
            ));
        }
    }
    out.push_str("| Gate | Count | Notes |\n");
    out.push_str("| :--- | :---: | :--- |\n");
    out.push_str(&format!(
        "| New advisory hazards (`trust`) | **{}** | {} pre-existing baseline findings outside diff |\n",
        report.added_hazard_count, report.existing_hazard_count
    ));
    out.push_str(&format!(
        "| Dialect profile violations (`profile`) | **{}** | {} ({} baseline outside diff) |\n",
        report.profile_violation_count,
        if report.profile_violation_count == 0 {
            "Clean against `.sirius.toml`"
        } else {
            "Action required"
        },
        report.existing_profile_violation_count
    ));
    // The default covers every package. Say so only when the caller narrowed it.
    if report
        .profile_targets
        .iter()
        .any(|t| t != "rust:--workspace")
    {
        out.push_str(&format!(
            "| Profile packages | **{}** | Other Cargo packages were not profiled: `{}` only |\n",
            report.profile_targets.len(),
            report.profile_targets.join("`, `")
        ));
    }
    out.push_str(&format!(
        "| Open typed holes (`holes`) | **{}** | `todo!`, `unimplemented!`, Go `sirius:hole` / `panic(\"todo\")` ({} baseline outside diff) |\n",
        report.hole_count, report.existing_hole_count
    ));
    if !report.coverage_gaps.is_empty() {
        out.push_str(&format!(
            "| Coverage gaps | **{}** | Operations unavailable for present languages: {} |\n",
            report.coverage_gaps.len(),
            report.coverage_gaps.join("; ")
        ));
    }
    if let Some(cov) = &report.diff_coverage {
        if cov.unsupported_source_files > 0 {
            let exts: Vec<String> = cov
                .unsupported_by_extension
                .iter()
                .map(|(ext, count)| format!("`{ext}` ({count})"))
                .collect();
            out.push_str(&format!(
                "| Diff source coverage | **{} analyzed / {} unsupported** | Unsupported source extensions not scanned: {} |\n",
                cov.analyzed_source_files,
                cov.unsupported_source_files,
                exts.join(", ")
            ));
        }
    }
    if report.incomplete || !report.warnings.is_empty() {
        out.push_str(&format!(
            "| Scan completeness | **Incomplete** | {} warning(s); skipped files prevented complete analysis |\n",
            report.warnings.len()
        ));
    } else if report.status == "no_targets" {
        out.push_str(
            "| Checked languages | **0** | No supported language targets detected in workspace |\n",
        );
    }
    if report.skipped_symlinks > 0 || report.excluded_dirs_with_sources > 0 {
        out.push_str(&format!(
            "| Skipped entries | **{}** | {} skipped symlink(s), {} excluded dir(s) containing source files |\n",
            report.skipped_symlinks + report.excluded_dirs_with_sources,
            report.skipped_symlinks,
            report.excluded_dirs_with_sources
        ));
    }
    if !report.changed_unscanned_files.is_empty() {
        let preview: Vec<&str> = report
            .changed_unscanned_files
            .iter()
            .take(5)
            .map(String::as_str)
            .collect();
        let more = if report.changed_unscanned_files.len() > 5 {
            format!(", …+{} more", report.changed_unscanned_files.len() - 5)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "| Changed unscanned files | **{}** | `{}`{more} (pass `--scan-vendor` to scan Go vendor changes) |\n",
            report.changed_unscanned_files.len(),
            preview.join("`, `")
        ));
    }
    out.push('\n');

    if !report.hazards.is_empty() {
        out.push_str("### New Advisory Hazards\n\n");
        out.push_str("| Category | Location | Signal |\n");
        out.push_str("| :--- | :--- | :--- |\n");
        for h in report.hazards.iter().take(30) {
            let reason = h.reason.replace('|', "\\|");
            out.push_str(&format!(
                "| `{}` | `{}:{}` | {} |\n",
                h.category.as_str(),
                h.file,
                h.line,
                reason
            ));
        }
        if report.hazards.len() > 30 {
            out.push_str(&format!(
                "\n*…and {} additional hazard(s). Run `sirius trust --diff` locally for the full list.*\n",
                report.hazards.len() - 30
            ));
        }
        out.push('\n');
    }

    if !report.profile_findings.is_empty() {
        out.push_str("### Dialect Profile Violations\n\n");
        out.push_str("| Rule | Location | Message |\n");
        out.push_str("| :--- | :--- | :--- |\n");
        for p in report.profile_findings.iter().take(30) {
            let loc = match p.line {
                Some(l) => format!("{}:{l}", p.file),
                None => p.file.clone(),
            };
            let msg = p.message.replace('|', "\\|");
            out.push_str(&format!("| `{}` | `{loc}` | {msg} |\n", p.rule));
        }
        out.push('\n');
    }

    if !report.holes.is_empty() {
        out.push_str("### Open Typed Holes\n\n");
        out.push_str("| Location | Kind | Expected Type |\n");
        out.push_str("| :--- | :--- | :--- |\n");
        for h in report.holes.iter().take(20) {
            let ty = h.expected_type.as_deref().unwrap_or("—");
            out.push_str(&format!(
                "| `{}:{}` | `{}` | `{ty}` |\n",
                h.file, h.line, h.kind
            ));
        }
        out.push('\n');
    }

    if !report.warnings.is_empty() {
        out.push_str("### Incomplete Scan Warnings\n\n");
        for w in report.warnings.iter().take(20) {
            out.push_str(&format!("- {}\n", w.replace('\n', " ")));
        }
        if report.warnings.len() > 20 {
            out.push_str(&format!(
                "\n*…and {} additional warning(s).*\n",
                report.warnings.len() - 20
            ));
        }
        out.push('\n');
    }

    out.push_str(&format!("> *{}*\n", report.advisory_note));
    out
}

fn review_report_to_develish_receipt(report: &ReviewReport) -> DevelishToolResult {
    let mut affected = BTreeSet::new();
    let mut anchors = Vec::new();
    for h in &report.hazards {
        affected.insert(h.file.clone());
        let anchor = develish_path_anchor(&h.file, Some(h.line));
        if anchors.len() < 12 && !anchors.contains(&anchor) {
            anchors.push(anchor);
        }
    }
    for p in &report.profile_findings {
        affected.insert(p.file.clone());
        let anchor = develish_path_anchor(&p.file, p.line);
        if anchors.len() < 12 && !anchors.contains(&anchor) {
            anchors.push(anchor);
        }
    }

    let mut diagnostics = Vec::new();
    let mut summary_row = BTreeMap::new();
    summary_row.insert("kind".to_string(), serde_json::json!("summary"));
    if !report.status.is_empty() {
        summary_row.insert(
            "status".to_string(),
            serde_json::json!(develish_truncate(&report.status, 100)),
        );
    }
    summary_row.insert(
        "added_hazard_count".to_string(),
        serde_json::json!(report.added_hazard_count),
    );
    summary_row.insert(
        "existing_hazard_count".to_string(),
        serde_json::json!(report.existing_hazard_count),
    );
    summary_row.insert(
        "profile_violation_count".to_string(),
        serde_json::json!(report.profile_violation_count),
    );
    summary_row.insert(
        "hole_count".to_string(),
        serde_json::json!(report.hole_count),
    );
    if report.incomplete || !report.warnings.is_empty() {
        summary_row.insert("incomplete".to_string(), serde_json::json!(true));
        summary_row.insert(
            "warnings".to_string(),
            serde_json::json!(develish_bounded_strings(
                report.warnings.iter().map(String::as_str),
                10,
                300,
            )),
        );
    }
    diagnostics.push(summary_row);

    for p in report.profile_findings.iter().take(8) {
        let mut row = BTreeMap::new();
        row.insert("kind".to_string(), serde_json::json!("profile_violation"));
        row.insert(
            "rule".to_string(),
            serde_json::json!(develish_truncate(&p.rule, 120)),
        );
        row.insert(
            "file".to_string(),
            serde_json::json!(develish_truncate(&p.file, 300)),
        );
        if let Some(line) = p.line {
            row.insert("line".to_string(), serde_json::json!(line));
        }
        row.insert(
            "message".to_string(),
            serde_json::json!(develish_truncate(&p.message, 450)),
        );
        diagnostics.push(row);
    }
    for h in report.hazards.iter().take(8) {
        if diagnostics.len() >= 18 {
            break;
        }
        let mut row = BTreeMap::new();
        row.insert("kind".to_string(), serde_json::json!("trust_hazard"));
        row.insert(
            "category".to_string(),
            serde_json::json!(h.category.as_str()),
        );
        row.insert(
            "file".to_string(),
            serde_json::json!(develish_truncate(&h.file, 300)),
        );
        row.insert("line".to_string(), serde_json::json!(h.line));
        row.insert(
            "reason".to_string(),
            serde_json::json!(develish_truncate(&h.reason, 450)),
        );
        diagnostics.push(row);
    }

    // Map onto develish.work.v2 accepted outcomes: pass | fail | unknown | advisory.
    // Incomplete scans fail closed with outcome="fail" while retaining status="incomplete";
    // empty/unrecognized workspaces emit non-passing outcome="unknown" with status="no_targets".
    let outcome = if report.status == "no_targets" {
        "unknown"
    } else if report.ok && !report.incomplete {
        "pass"
    } else {
        "fail"
    };
    let badge = review_badge(report);
    let summary = if report.status == "no_targets" {
        "sirius review [NO_TARGETS]: no supported language targets detected in workspace"
            .to_string()
    } else if report.incomplete {
        develish_truncate(
            &format!(
                "sirius review [{badge}]: {} scan warning(s), {} new hazard(s), {} profile violation(s), {} hole(s)",
                report.warnings.len(),
                report.added_hazard_count,
                report.profile_violation_count,
                report.hole_count
            ),
            400,
        )
    } else {
        develish_truncate(
            &format!(
                "sirius review [{badge}]: {} new hazard(s), {} profile violation(s), {} hole(s)",
                report.added_hazard_count, report.profile_violation_count, report.hole_count
            ),
            400,
        )
    };

    let fingerprint = if report.status == "no_targets" {
        "REVIEW-no-targets".to_string()
    } else if report.incomplete || !report.warnings.is_empty() {
        let warn_refs: Vec<&str> = report.warnings.iter().map(String::as_str).collect();
        let digest = short_sha256(&warn_refs);
        format!(
            "REVIEW-h{}-p{}-t{}-inc-{}",
            report.added_hazard_count,
            report.profile_violation_count,
            report.hole_count,
            &digest[..8]
        )
    } else {
        format!(
            "REVIEW-h{}-p{}-t{}",
            report.added_hazard_count, report.profile_violation_count, report.hole_count
        )
    };

    DevelishToolResult {
        tool: "sirius review".to_string(),
        summary,
        outcome: outcome.to_string(),
        authority: "external_tool".to_string(),
        source: "sirius".to_string(),
        duration_ms: report.duration_ms.min(86_400_000),
        fingerprint,
        affected_paths: develish_bounded_strings(affected.iter().map(String::as_str), 30, 500),
        diagnostics,
        source_anchors: anchors,
        artifact_refs: Vec::new(),
    }
}
