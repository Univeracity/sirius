#![forbid(unsafe_code)]

pub mod check;
pub mod embedded_helper;
pub mod profile;
pub mod test_runner;

use serde::{Deserialize, Serialize};
use sirius_core::adapter::{
    probe_version_line, CheckOptions, CollectedItems, HolesOptions, ImpactResult, LanguageAdapter,
    ProfileOptions, RawCheckOutput, RawProfileOutput, RawTestOutput, SigsOptions, TestOptions,
    TrustOptions,
};
use sirius_core::protocol::{
    CheckStatus, DoctorCheck, HoleEntry, ImpactRef, Language, Provenance, SymbolEntry,
    TrustFinding, PROTOCOL_VERSION,
};
use sirius_core::root::WorkspaceRoot;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct GoAdapter;

#[derive(Debug, Deserialize)]
struct HelperHandshake {
    ok: bool,
    helper: String,
    version: String,
    protocol: String,
    go_version: String,
}

#[derive(Debug, Serialize)]
struct SigsRequest<'a> {
    op: &'static str,
    root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'a str>,
    include_tests: bool,
}

#[derive(Debug, Deserialize)]
struct SigsHelperResponse {
    ok: bool,
    #[serde(default)]
    symbols: Vec<SymbolEntry>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    message: Option<String>,
}

impl LanguageAdapter for GoAdapter {
    fn language(&self) -> Language {
        Language::Go
    }

    fn collect_sigs(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        if workspace.go_modules.is_empty() && opts.scope.is_none() {
            return Ok(CollectedItems::default());
        }
        let helper_path = match locate_go_helper(&workspace.root) {
            Ok(Some(path)) => path,
            Ok(None) => {
                return Err(
                    "sirius-go-helper companion binary not found; build it with `cd go-helper && go build -o sirius-go-helper .`"
                        .to_string(),
                );
            }
            Err(explicit) => {
                return Err(format!(
                    "SIRIUS_GO_HELPER points to missing binary: {explicit}"
                ));
            }
        };

        let helper_root = if workspace.root_handle.is_some() {
            ".".to_string()
        } else {
            workspace.root.display().to_string()
        };
        let req = SigsRequest {
            op: "sigs",
            root: helper_root,
            scope: opts.scope.as_deref(),
            include_tests: opts.include_tests,
        };
        let resp: SigsHelperResponse = invoke_helper_in_workspace(&helper_path, workspace, &req)?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "sirius-go-helper returned ok=false for sigs".to_string()));
        }
        Ok(CollectedItems {
            items: resp.symbols,
            warnings: resp.warnings,
            ..Default::default()
        })
    }

    fn run_check(
        &self,
        workspace: &WorkspaceRoot,
        opts: &CheckOptions,
    ) -> Result<RawCheckOutput, String> {
        check::run_go_check(workspace, opts)
    }

    fn collect_trust(
        &self,
        workspace: &WorkspaceRoot,
        opts: &TrustOptions,
    ) -> Result<CollectedItems<TrustFinding>, String> {
        if workspace.go_modules.is_empty() && opts.scope.is_none() {
            return Ok(CollectedItems::default());
        }
        let helper_path = require_go_helper(&workspace.root)?;
        #[derive(Serialize)]
        struct TrustReq<'a> {
            op: &'static str,
            root: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            scope: Option<&'a str>,
            include_tests: bool,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            extra_files: &'a Vec<String>,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            scan_vendor: bool,
        }
        #[derive(Deserialize)]
        struct TrustResp {
            ok: bool,
            #[serde(default)]
            findings: Vec<TrustFinding>,
            #[serde(default)]
            warnings: Vec<String>,
            #[serde(default)]
            skipped_symlinks: usize,
            #[serde(default)]
            excluded_dirs_with_sources: usize,
            #[serde(default)]
            changed_unscanned_files: Vec<String>,
            #[serde(default)]
            message: Option<String>,
        }
        let helper_root = if workspace.root_handle.is_some() {
            ".".to_string()
        } else {
            workspace.root.display().to_string()
        };
        let resp: TrustResp = invoke_helper_in_workspace(
            &helper_path,
            workspace,
            &TrustReq {
                op: "trust",
                root: helper_root,
                scope: opts.scope.as_deref(),
                include_tests: opts.include_tests,
                extra_files: &opts.extra_files,
                scan_vendor: opts.scan_vendor,
            },
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "sirius-go-helper returned ok=false for trust".to_string()));
        }
        Ok(CollectedItems {
            items: resp.findings,
            warnings: resp.warnings,
            skipped_symlinks: resp.skipped_symlinks,
            excluded_dirs_with_sources: resp.excluded_dirs_with_sources,
            changed_unscanned_files: resp.changed_unscanned_files,
        })
    }

    fn analyze_impact(
        &self,
        workspace: &WorkspaceRoot,
        target: &SymbolEntry,
        strict_provenance: bool,
    ) -> Result<ImpactResult, String> {
        let helper_path = require_go_helper(&workspace.root)?;
        #[derive(Serialize)]
        struct ImpactReq<'a> {
            op: &'static str,
            root: String,
            target_file: &'a str,
            target_line: usize,
            target_name: &'a str,
            strict: bool,
        }
        #[derive(Deserialize)]
        struct ImpactResp {
            ok: bool,
            #[serde(default = "default_ast_only")]
            provenance: Provenance,
            #[serde(default)]
            references: Vec<ImpactRef>,
            #[serde(default)]
            warnings: Vec<String>,
            #[serde(default)]
            message: Option<String>,
        }
        fn default_ast_only() -> Provenance {
            Provenance::AstOnly
        }

        let helper_root = if workspace.root_handle.is_some() {
            ".".to_string()
        } else {
            workspace.root.display().to_string()
        };
        let resp: ImpactResp = invoke_helper_in_workspace(
            &helper_path,
            workspace,
            &ImpactReq {
                op: "impact",
                root: helper_root,
                target_file: &target.file,
                target_line: target.line,
                target_name: &target.name,
                strict: strict_provenance,
            },
        )?;
        if !resp.ok {
            return Err(resp.message.unwrap_or_else(|| {
                if !resp.warnings.is_empty() {
                    resp.warnings.join("; ")
                } else {
                    "sirius-go-helper failed impact analysis".to_string()
                }
            }));
        }
        Ok(ImpactResult {
            provenance: resp.provenance,
            cold_start_ms: None,
            references: resp.references,
            warnings: resp.warnings,
        })
    }

    fn collect_holes(
        &self,
        workspace: &WorkspaceRoot,
        opts: &HolesOptions,
    ) -> Result<CollectedItems<HoleEntry>, String> {
        if workspace.go_modules.is_empty() && opts.scope.is_none() {
            return Ok(CollectedItems::default());
        }
        let helper_path = require_go_helper(&workspace.root)?;
        #[derive(Serialize)]
        struct HolesReq<'a> {
            op: &'static str,
            root: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            scope: Option<&'a str>,
            include_tests: bool,
        }
        #[derive(Deserialize)]
        struct HolesResp {
            ok: bool,
            #[serde(default)]
            holes: Vec<HoleEntry>,
            #[serde(default)]
            warnings: Vec<String>,
            #[serde(default)]
            message: Option<String>,
        }
        let helper_root = if workspace.root_handle.is_some() {
            ".".to_string()
        } else {
            workspace.root.display().to_string()
        };
        let resp: HolesResp = invoke_helper_in_workspace(
            &helper_path,
            workspace,
            &HolesReq {
                op: "holes",
                root: helper_root,
                scope: opts.scope.as_deref(),
                include_tests: opts.include_tests,
            },
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "sirius-go-helper returned ok=false for holes".to_string()));
        }
        Ok(CollectedItems {
            items: resp.holes,
            warnings: resp.warnings,
            ..Default::default()
        })
    }

    fn run_tests(
        &self,
        workspace: &WorkspaceRoot,
        opts: &TestOptions,
    ) -> Result<RawTestOutput, String> {
        test_runner::run_go_tests(workspace, opts)
    }

    fn check_profile(
        &self,
        workspace: &WorkspaceRoot,
        opts: &ProfileOptions,
    ) -> Result<RawProfileOutput, String> {
        // gofmt and the AST rules compile nothing, so they always cover each whole module.
        Ok(RawProfileOutput {
            findings: profile::check_go_profile(workspace, opts)?,
            selected_targets: Vec::new(),
        })
    }

    fn doctor_checks(&self, workspace: &WorkspaceRoot) -> Vec<DoctorCheck> {
        let has_go = !workspace.go_modules.is_empty();
        let mut checks = vec![
            match probe_version_line("go", &["version"]) {
                Some(version) => DoctorCheck {
                    id: "go_toolchain".to_string(),
                    status: CheckStatus::Pass,
                    summary: "go toolchain is available.".to_string(),
                    provenance: Provenance::CompilerVerified,
                    path: None,
                    version: Some(version),
                    hint: None,
                },
                None => DoctorCheck {
                    id: "go_toolchain".to_string(),
                    status: if has_go {
                        CheckStatus::Fail
                    } else {
                        CheckStatus::Warn
                    },
                    summary: "go toolchain was not found on PATH.".to_string(),
                    provenance: Provenance::Advisory,
                    path: None,
                    version: None,
                    hint: Some("Install Go 1.22+ so `go` is on PATH.".to_string()),
                },
            },
            check_go_helper(workspace, has_go),
        ];
        if has_go {
            checks.push(check_go_workspace(workspace));
        }
        checks
    }
}

fn check_go_helper(workspace: &WorkspaceRoot, has_go: bool) -> DoctorCheck {
    let helper_path = match locate_go_helper(&workspace.root) {
        Ok(Some(path)) => path,
        Ok(None) => {
            return DoctorCheck {
                id: "go_helper".to_string(),
                status: if has_go {
                    CheckStatus::Fail
                } else {
                    CheckStatus::Warn
                },
                summary: "sirius-go-helper companion binary was not found.".to_string(),
                provenance: Provenance::Advisory,
                path: None,
                version: None,
                hint: Some(
                    "Build it with `cd go-helper && go build -o sirius-go-helper .` or set SIRIUS_GO_HELPER."
                        .to_string(),
                ),
            };
        }
        Err(explicit_path) => {
            return DoctorCheck {
                id: "go_helper".to_string(),
                status: CheckStatus::Fail,
                summary: format!("SIRIUS_GO_HELPER points to missing binary: {explicit_path}"),
                provenance: Provenance::Advisory,
                path: Some(explicit_path),
                version: None,
                hint: Some("Unset SIRIUS_GO_HELPER or build the binary at that path.".to_string()),
            };
        }
    };

    match run_handshake(&helper_path) {
        Ok(hs) if hs.ok && hs.protocol == PROTOCOL_VERSION => DoctorCheck {
            id: "go_helper".to_string(),
            status: CheckStatus::Pass,
            summary: format!("{} handshake verified ({}).", hs.helper, hs.protocol),
            provenance: Provenance::CompilerVerified,
            path: Some(helper_path.display().to_string()),
            version: Some(format!("{} ({})", hs.version, hs.go_version)),
            hint: None,
        },
        Ok(hs) => DoctorCheck {
            id: "go_helper".to_string(),
            status: CheckStatus::Fail,
            summary: format!(
                "sirius-go-helper protocol mismatch: expected {PROTOCOL_VERSION}, got {}",
                hs.protocol
            ),
            provenance: Provenance::Advisory,
            path: Some(helper_path.display().to_string()),
            version: Some(hs.version),
            hint: Some("Rebuild sirius-go-helper from the matching Sirius revision.".to_string()),
        },
        Err(err) => DoctorCheck {
            id: "go_helper".to_string(),
            status: if has_go {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            summary: format!("sirius-go-helper handshake failed: {err}"),
            provenance: Provenance::Advisory,
            path: Some(helper_path.display().to_string()),
            version: None,
            hint: Some(
                "Verify sirius-go-helper is executable and speaks sirius.code.v1.".to_string(),
            ),
        },
    }
}

fn check_go_workspace(workspace: &WorkspaceRoot) -> DoctorCheck {
    let timeout = sirius_core::policy::configured_subprocess_timeout(30);
    let has_go_work = workspace.root.join("go.work").is_file();

    let run_go_list = |mod_dir: Option<&Path>, disable_work: bool| -> Result<(), String> {
        let mut cmd = Command::new("go");
        cmd.args(["list", "-m"]);
        cmd.env("GOPROXY", "off");
        if disable_work {
            cmd.env("GOWORK", "off");
        }
        sirius_core::policy::ensure_writable_go_cache_env(&mut cmd);
        match mod_dir {
            Some(dir) => workspace.prepare_go_module_command(&mut cmd, dir)?,
            None => workspace.prepare_command(&mut cmd)?,
        }
        let output = sirius_core::policy::run_bounded_command(
            &mut cmd,
            None,
            timeout,
            64 * 1024,
            64 * 1024,
            "go list -m",
        )?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("go list -m failed");
            Err(detail.to_string())
        }
    };

    if has_go_work {
        if let Err(err) = run_go_list(None, false) {
            return DoctorCheck {
                id: "go_workspace".to_string(),
                status: CheckStatus::Fail,
                summary: format!("Go workspace (go.work) failed to resolve: {err}"),
                provenance: Provenance::CompilerVerified,
                path: Some(workspace.root.join("go.work").display().to_string()),
                version: None,
                hint: Some(
                    "Fix invalid `go.work` directives or missing module directories so Go semantic tools can load the workspace."
                        .to_string(),
                ),
            };
        }
    } else {
        for go_mod in &workspace.go_modules {
            let Some(mod_dir) = go_mod.parent() else {
                continue;
            };
            if let Err(err) = run_go_list(Some(mod_dir), true) {
                return DoctorCheck {
                    id: "go_workspace".to_string(),
                    status: CheckStatus::Fail,
                    summary: format!(
                        "Go module failed to resolve ({}): {err}",
                        mod_dir.display()
                    ),
                    provenance: Provenance::CompilerVerified,
                    path: Some(go_mod.display().to_string()),
                    version: None,
                    hint: Some(
                        "Fix `go.mod` syntax or module paths so Go semantic tools can load the workspace."
                            .to_string(),
                    ),
                };
            }
        }
    }

    DoctorCheck {
        id: "go_workspace".to_string(),
        status: CheckStatus::Pass,
        summary: format!(
            "Go workspace resolved cleanly ({} module{}).",
            workspace.go_modules.len(),
            if workspace.go_modules.len() == 1 {
                ""
            } else {
                "s"
            }
        ),
        provenance: Provenance::CompilerVerified,
        path: None,
        version: None,
        hint: None,
    }
}

fn require_go_helper(workspace_root: &Path) -> Result<PathBuf, String> {
    match locate_go_helper(workspace_root) {
        Ok(Some(path)) => Ok(path),
        Ok(None) => Err(
            "sirius-go-helper companion binary not found; build it with `cd go-helper && go build -o sirius-go-helper .`"
                .to_string(),
        ),
        Err(explicit) => Err(format!(
            "SIRIUS_GO_HELPER points to missing binary: {explicit}"
        )),
    }
}

/// Returns Ok(Some(path)) if located from operator-trusted locations, Ok(None) if absent,
/// or Err(explicit) if SIRIUS_GO_HELPER points to a missing path.
///
/// Security: NEVER resolves or executes `sirius-go-helper` from inside the target `workspace_root`
/// so untrusted repository checkouts cannot hijack helper execution.
pub fn locate_go_helper(_workspace_root: &Path) -> Result<Option<PathBuf>, String> {
    if let Ok(explicit) = std::env::var("SIRIUS_GO_HELPER") {
        let p = PathBuf::from(&explicit);
        if p.is_file() {
            return Ok(Some(p));
        }
        return Err(explicit);
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("sirius-go-helper");
            if sibling.is_file() {
                return Ok(Some(sibling));
            }
        }
    }

    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join("sirius-go-helper");
            if candidate.is_file() {
                return Ok(Some(candidate));
            }
        }
    }

    if let Ok(built) = embedded_helper::ensure_embedded_helper() {
        return Ok(Some(built));
    }

    Ok(None)
}

fn run_handshake(helper_path: &Path) -> Result<HelperHandshake, String> {
    #[derive(Serialize)]
    struct HandshakeReq {
        op: &'static str,
    }
    invoke_helper(helper_path, &HandshakeReq { op: "handshake" })
}

pub fn invoke_helper<Req, Resp>(helper_path: &Path, req: &Req) -> Result<Resp, String>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    let mut cmd = Command::new(helper_path);
    invoke_helper_cmd(&mut cmd, req)
}

pub(crate) fn invoke_helper_in_workspace<Req, Resp>(
    helper_path: &Path,
    workspace: &WorkspaceRoot,
    req: &Req,
) -> Result<Resp, String>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    workspace.verify_go_modules_unchanged()?;
    let mut cmd = Command::new(helper_path);
    workspace.prepare_command(&mut cmd)?;
    invoke_helper_cmd(&mut cmd, req)
}

pub(crate) fn invoke_helper_in_go_module<Req, Resp>(
    helper_path: &Path,
    workspace: &WorkspaceRoot,
    mod_dir: &Path,
    req: &Req,
) -> Result<Resp, String>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    let mut cmd = Command::new(helper_path);
    workspace.prepare_go_module_command(&mut cmd, mod_dir)?;
    invoke_helper_cmd(&mut cmd, req)
}

fn invoke_helper_cmd<Req, Resp>(cmd: &mut Command, req: &Req) -> Result<Resp, String>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    sirius_core::policy::ensure_writable_go_cache_env(cmd);
    let mut payload = serde_json::to_string(req).map_err(|e| e.to_string())?;
    payload.push('\n');

    let timeout = sirius_core::policy::configured_subprocess_timeout(120);
    let max_stdout = 32 * 1024 * 1024;
    let max_stderr = 2 * 1024 * 1024;
    let output = sirius_core::policy::run_bounded_command(
        cmd,
        Some(payload.as_bytes()),
        timeout,
        max_stdout,
        max_stderr,
        "sirius-go-helper",
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("exit {}: {}", output.status, stderr.trim()));
    }
    if output.stdout_truncated {
        return Err(format!(
            "sirius-go-helper exceeded stdout output limit ({max_stdout} bytes)"
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let first_line = stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| "empty response from sirius-go-helper".to_string())?;

    serde_json::from_str::<Resp>(first_line).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_handshake_json() {
        let raw = r#"{"ok":true,"helper":"sirius-go-helper","version":"0.1.0","protocol":"sirius.code.v1","go_version":"go1.22.2","ops":["handshake"]}"#;
        let hs: HelperHandshake = serde_json::from_str(raw).unwrap();
        assert!(hs.ok);
        assert_eq!(hs.helper, "sirius-go-helper");
        assert_eq!(hs.protocol, PROTOCOL_VERSION);
    }
}
