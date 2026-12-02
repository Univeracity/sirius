use crate::{invoke_helper_in_go_module, require_go_helper};
use serde::{Deserialize, Serialize};
use sirius_core::adapter::ProfileOptions;
use sirius_core::protocol::{Language, ProfileFinding, Provenance};
use sirius_core::root::WorkspaceRoot;
use std::process::Command;

pub fn check_go_profile(
    workspace: &WorkspaceRoot,
    opts: &ProfileOptions,
) -> Result<Vec<ProfileFinding>, String> {
    if workspace.go_modules.is_empty() {
        return Ok(Vec::new());
    }

    let mut findings = Vec::new();
    let cfg = &opts.config;

    // 1. Canonical gofmt check across each Go module.
    if cfg.canonical_format {
        for go_mod in &workspace.go_modules {
            let Some(mod_dir) = go_mod.parent() else {
                continue;
            };
            let mut fmt_cmd = Command::new("gofmt");
            workspace.prepare_go_module_command(&mut fmt_cmd, mod_dir)?;
            fmt_cmd.args(["-l", "."]);
            let out = sirius_core::policy::capture_command_output(&mut fmt_cmd)
                .map_err(|e| format!("failed to run `gofmt -l .` in {}: {e}", mod_dir.display()))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let detail = stderr.trim();
                return Err(format!(
                    "gofmt failed in {} ({}): {}",
                    mod_dir.display(),
                    out.status,
                    if detail.is_empty() {
                        "nonzero exit"
                    } else {
                        detail
                    }
                ));
            }
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || !trimmed.ends_with(".go") {
                    continue;
                }
                let abs = mod_dir.join(trimmed);
                let rel = abs
                    .strip_prefix(&workspace.root)
                    .unwrap_or(&abs)
                    .to_string_lossy()
                    .replace('\\', "/");
                findings.push(ProfileFinding {
                    language: Language::Go,
                    rule: "go_canonical_format".to_string(),
                    file: rel,
                    line: None,
                    message: "file is not formatted according to canonical gofmt".to_string(),
                    provenance: Provenance::CompilerVerified,
                });
            }
        }
    }

    // 2. AST dialect rules via sirius-go-helper (filtered by `.sirius.toml`).
    if cfg.go_forbid_init_side_effects || cfg.go_forbid_ignored_call_results {
        let helper = require_go_helper(&workspace.root)?;
        #[derive(Serialize)]
        struct ProfileReq {
            op: &'static str,
            root: String,
        }
        #[derive(Deserialize)]
        struct ProfileResp {
            ok: bool,
            #[serde(default)]
            findings: Vec<ProfileFinding>,
            #[serde(default)]
            message: Option<String>,
        }

        for go_mod in &workspace.go_modules {
            let Some(mod_dir) = go_mod.parent() else {
                continue;
            };
            let helper_root = if workspace.root_handle.is_some() {
                ".".to_string()
            } else {
                mod_dir.display().to_string()
            };
            let resp: ProfileResp = invoke_helper_in_go_module(
                &helper,
                workspace,
                mod_dir,
                &ProfileReq {
                    op: "profile",
                    root: helper_root,
                },
            )?;
            if !resp.ok {
                return Err(resp
                    .message
                    .unwrap_or_else(|| "sirius-go-helper profile check failed".to_string()));
            }
            for mut f in resp.findings {
                let enabled = match f.rule.as_str() {
                    "go_no_init_side_effects" => cfg.go_forbid_init_side_effects,
                    "go_no_ignored_call_result" => cfg.go_forbid_ignored_call_results,
                    _ => true,
                };
                if !enabled {
                    continue;
                }
                let abs = mod_dir.join(&f.file);
                f.file = abs
                    .strip_prefix(&workspace.root)
                    .unwrap_or(&abs)
                    .to_string_lossy()
                    .replace('\\', "/");
                findings.push(f);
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
