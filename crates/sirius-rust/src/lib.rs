#![forbid(unsafe_code)]

mod cargo_metadata;
pub mod check;
pub mod daemon;
pub mod holes;
pub mod impact;
pub mod profile;
mod qualified_lookup;
mod reference_context;
pub mod sigs;
pub mod test_runner;
pub mod trust;

use cargo_metadata::RustSrc;
use sirius_core::adapter::{
    probe_version_line, CheckOptions, CollectedItems, HolesOptions, ImpactResult, LanguageAdapter,
    ProfileOptions, RawCheckOutput, RawProfileOutput, RawTestOutput, SigsOptions, TestOptions,
    TrustOptions,
};
use sirius_core::protocol::{
    CheckStatus, DoctorCheck, HoleEntry, Language, Provenance, SymbolEntry, TrustFinding,
};
use sirius_core::root::WorkspaceRoot;

pub struct RustAdapter;

pub(crate) const MAX_AST_WARNINGS: usize = 50;

pub(crate) fn push_bounded_warning(
    warnings: &mut Vec<String>,
    suppressed: &mut usize,
    msg: String,
) {
    if warnings.len() < MAX_AST_WARNINGS {
        warnings.push(msg);
    } else {
        *suppressed += 1;
    }
}

pub(crate) fn finalize_bounded_warnings(warnings: &mut Vec<String>, suppressed: usize) {
    if suppressed > 0 {
        warnings.push(format!(
            "...and {suppressed} additional read/parse/traversal warning(s) omitted"
        ));
    }
}

impl LanguageAdapter for RustAdapter {
    fn language(&self) -> Language {
        Language::Rust
    }

    fn collect_sigs(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        sigs::collect_rust_sigs(workspace, opts)
    }

    fn collect_lookup_symbols(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        sigs::collect_rust_lookup_symbols(workspace, opts)
    }

    fn collect_lookup_symbols_at(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
        file: &str,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        sigs::collect_rust_lookup_symbols_at(workspace, opts, file)
    }

    fn resolve_qualified_lookup(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
        query: &str,
    ) -> Result<Vec<SymbolEntry>, String> {
        qualified_lookup::resolve(workspace, opts, query)
    }

    fn run_check(
        &self,
        workspace: &WorkspaceRoot,
        opts: &CheckOptions,
    ) -> Result<RawCheckOutput, String> {
        check::run_rust_check(workspace, opts)
    }

    fn collect_trust(
        &self,
        workspace: &WorkspaceRoot,
        opts: &TrustOptions,
    ) -> Result<CollectedItems<TrustFinding>, String> {
        trust::collect_rust_trust(workspace, opts)
    }

    fn analyze_impact(
        &self,
        workspace: &WorkspaceRoot,
        target: &SymbolEntry,
        strict_provenance: bool,
    ) -> Result<ImpactResult, String> {
        impact::analyze_rust_impact(workspace, target, strict_provenance)
    }

    fn collect_holes(
        &self,
        workspace: &WorkspaceRoot,
        opts: &HolesOptions,
    ) -> Result<CollectedItems<HoleEntry>, String> {
        holes::collect_rust_holes(workspace, opts)
    }

    fn run_tests(
        &self,
        workspace: &WorkspaceRoot,
        opts: &TestOptions,
    ) -> Result<RawTestOutput, String> {
        test_runner::run_rust_tests(workspace, opts)
    }

    fn check_profile(
        &self,
        workspace: &WorkspaceRoot,
        opts: &ProfileOptions,
    ) -> Result<RawProfileOutput, String> {
        profile::check_rust_profile(workspace, opts)
    }

    fn doctor_checks(&self, workspace: &WorkspaceRoot) -> Vec<DoctorCheck> {
        let has_rust = workspace.rust_manifest.is_some();
        let mut checks = vec![
            tool_check(
                "rust_cargo",
                "cargo",
                "cargo",
                &["--version"],
                has_rust,
                "Install Rust via rustup so cargo is on PATH.",
            ),
            tool_check(
                "rust_rustc",
                "rustc",
                "rustc",
                &["--version"],
                has_rust,
                "Install Rust via rustup so rustc is on PATH.",
            ),
            tool_check(
                "rust_clippy",
                "clippy",
                "cargo",
                &["clippy", "--version"],
                false,
                "Run `rustup component add clippy` for agent dialect profiles.",
            ),
            tool_check(
                "rust_rustfmt",
                "rustfmt",
                "rustfmt",
                &["--version"],
                false,
                "Run `rustup component add rustfmt` for canonical formatting.",
            ),
            tool_check(
                "rust_analyzer",
                "rust-analyzer",
                "rust-analyzer",
                &["--version"],
                false,
                "Run `rustup component add rust-analyzer rust-src` for lsp_resolved impact queries.",
            ),
            rust_src_check(workspace, has_rust),
        ];
        if has_rust {
            checks.push(rust_workspace_check(workspace));
        }
        checks
    }
}

fn rust_workspace_check(workspace: &WorkspaceRoot) -> DoctorCheck {
    match cargo_metadata::verify_dependency_resolution(
        workspace,
        std::time::Duration::from_secs(15),
    ) {
        Ok(()) => DoctorCheck {
            id: "rust_workspace".to_string(),
            status: CheckStatus::Pass,
            summary: "Cargo workspace manifest and dependencies resolve cleanly.".to_string(),
            provenance: Provenance::CompilerVerified,
            path: workspace
                .rust_manifest
                .as_ref()
                .map(|p| p.display().to_string()),
            version: None,
            hint: None,
        },
        Err(err) => {
            let detail = err
                .strip_prefix(cargo_metadata::WORKSPACE_UNRESOLVED)
                .unwrap_or(&err);
            DoctorCheck {
                id: "rust_workspace".to_string(),
                status: CheckStatus::Fail,
                summary: format!("Rust workspace failed to resolve: {detail}"),
                provenance: Provenance::CompilerVerified,
                path: workspace
                    .rust_manifest
                    .as_ref()
                    .map(|p| p.display().to_string()),
                version: None,
                hint: Some(
                    "Fix Cargo.toml / workspace dependencies so `cargo metadata` succeeds."
                        .to_string(),
                ),
            }
        }
    }
}

fn rust_src_check(workspace: &WorkspaceRoot, has_rust: bool) -> DoctorCheck {
    let located = cargo_metadata::locate_rust_src(workspace, std::time::Duration::from_secs(30));
    let (status, summary, hint) = match located {
        Ok(RustSrc::Found { path, from_env }) => {
            let via = if from_env { " (via RUST_SRC_PATH)" } else { "" };
            return DoctorCheck {
                id: "rust_src".to_string(),
                status: CheckStatus::Pass,
                summary: format!("rust-src sysroot sources are available{via}."),
                provenance: Provenance::CompilerVerified,
                path: Some(path.display().to_string()),
                version: None,
                hint: None,
            };
        }
        Ok(RustSrc::InvalidEnv(path)) => (
            if has_rust {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            format!(
                "RUST_SRC_PATH is set to {}, which has no `core` sources; Rust impact queries cannot resolve the workspace.",
                path.display()
            ),
            "Unset RUST_SRC_PATH or point it at the `library` directory of rust-src.",
        ),
        Ok(RustSrc::Missing {
            rustup_managed: true,
            ..
        }) => (
            CheckStatus::Warn,
            "rust-src sysroot sources were not found; rust-analyzer will try to add them through rustup on the first Rust impact query.".to_string(),
            "Run `rustup component add rust-src` in this workspace so rust-analyzer can resolve core/std types and callers.",
        ),
        Ok(RustSrc::Missing { .. }) | Err(_) => (
            if has_rust {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            "rust-src sysroot sources were not found; Rust impact queries cannot resolve the workspace.".to_string(),
            "Install your distribution's rust-src package, set RUST_SRC_PATH, or run `rustup component add rust-src`.",
        ),
    };
    DoctorCheck {
        id: "rust_src".to_string(),
        status,
        summary,
        provenance: Provenance::Advisory,
        path: None,
        version: None,
        hint: Some(hint.to_string()),
    }
}

fn tool_check(
    id: &str,
    label: &str,
    program: &str,
    args: &[&str],
    required: bool,
    missing_hint: &str,
) -> DoctorCheck {
    match probe_version_line(program, args) {
        Some(version) => DoctorCheck {
            id: id.to_string(),
            status: CheckStatus::Pass,
            summary: format!("{label} is available."),
            provenance: Provenance::CompilerVerified,
            path: None,
            version: Some(version),
            hint: None,
        },
        None => DoctorCheck {
            id: id.to_string(),
            status: if required {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            summary: format!("{label} was not found on PATH."),
            provenance: Provenance::Advisory,
            path: None,
            version: None,
            hint: Some(missing_hint.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn adapter_reports_rust_language() {
        let adapter = RustAdapter;
        assert_eq!(adapter.language(), Language::Rust);
    }

    #[test]
    fn doctor_checks_return_expected_ids() {
        let ws = WorkspaceRoot {
            root: PathBuf::from("."),
            git_root: None,
            languages: vec![Language::Rust],
            rust_manifest: Some(PathBuf::from("Cargo.toml")),
            go_modules: vec![],
            root_identity: None,
            root_handle: None,
            go_module_handles: std::collections::BTreeMap::new(),
        };
        let ids: Vec<String> = RustAdapter
            .doctor_checks(&ws)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(
            ids,
            vec![
                "rust_cargo",
                "rust_rustc",
                "rust_clippy",
                "rust_rustfmt",
                "rust_analyzer",
                "rust_src",
                "rust_workspace"
            ]
        );
    }
}
