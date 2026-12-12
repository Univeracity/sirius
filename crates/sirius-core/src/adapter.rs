use crate::config::SiriusConfig;
use crate::protocol::{
    DiagnosticEntry, DoctorCheck, HoleEntry, ImpactRef, Language, ProfileFinding, Provenance,
    SymbolEntry, TestFailure, TrustFinding,
};
use crate::root::WorkspaceRoot;
use std::process::Command;

#[derive(Debug, Clone, Default)]
pub struct SigsOptions {
    pub scope: Option<String>,
    pub include_tests: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CheckOptions {
    pub offline: bool,
    pub scopes: Vec<String>,
    pub package_only: bool,
    pub packages: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TrustOptions {
    pub scope: Option<String>,
    pub include_tests: bool,
    /// Additional workspace-relative paths (typically from a Git diff) that must be scanned
    /// even if they reside in normally excluded directories (e.g. `.gen/`, `vendor/`).
    pub extra_files: Vec<String>,
    /// When true, also scan diff-changed Go `vendor/` source files instead of reporting them
    /// in `changed_unscanned_files`.
    pub scan_vendor: bool,
}

#[derive(Debug, Clone, Default)]
pub struct HolesOptions {
    pub scope: Option<String>,
    pub include_tests: bool,
}

#[derive(Debug, Clone)]
pub struct TestOptions {
    pub affected_only: bool,
    pub offline: bool,
    pub changed_files: Vec<String>,
    pub scopes: Vec<String>,
    pub go_race_detector: bool,
}

impl Default for TestOptions {
    fn default() -> Self {
        Self {
            affected_only: false,
            offline: false,
            changed_files: Vec::new(),
            scopes: Vec::new(),
            go_race_detector: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProfileOptions {
    pub offline: bool,
    pub config: SiriusConfig,
    pub scopes: Vec<String>,
    /// Compile only the Cargo packages containing `scopes`.
    pub package_only: bool,
    /// Compile only these Cargo packages.
    pub packages: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RawProfileOutput {
    pub findings: Vec<ProfileFinding>,
    /// Cargo targets the profile covered, such as `rust:--workspace` or `rust:my-cli`.
    pub selected_targets: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RawCheckOutput {
    pub diagnostics: Vec<DiagnosticEntry>,
    pub raw_log: String,
    pub exit_code: Option<i32>,
    pub invocation_errors: Vec<String>,
    pub selected_targets: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RawTestOutput {
    pub selected_targets: Vec<String>,
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub failures: Vec<TestFailure>,
    pub raw_log: String,
    pub incomplete_selection: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ImpactResult {
    pub provenance: Provenance,
    pub cold_start_ms: Option<u64>,
    pub references: Vec<ImpactRef>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedItems<T> {
    pub items: Vec<T>,
    pub warnings: Vec<String>,
    pub skipped_symlinks: usize,
    pub excluded_dirs_with_sources: usize,
    pub changed_unscanned_files: Vec<String>,
}

impl<T> Default for CollectedItems<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            warnings: Vec::new(),
            skipped_symlinks: 0,
            excluded_dirs_with_sources: 0,
            changed_unscanned_files: Vec::new(),
        }
    }
}

impl<T> From<Vec<T>> for CollectedItems<T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            items,
            warnings: Vec::new(),
            skipped_symlinks: 0,
            excluded_dirs_with_sources: 0,
            changed_unscanned_files: Vec::new(),
        }
    }
}

pub trait LanguageAdapter {
    fn language(&self) -> Language;
    fn doctor_checks(&self, workspace: &WorkspaceRoot) -> Vec<DoctorCheck>;
    fn collect_sigs(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
    ) -> Result<CollectedItems<SymbolEntry>, String>;
    fn collect_lookup_symbols(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        self.collect_sigs(workspace, opts)
    }
    fn collect_lookup_symbols_at(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
        _file: &str,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        self.collect_lookup_symbols(workspace, opts)
    }
    /// Resolve a qualified name that did not match the syntax index.
    /// This is used only for semantic lookups that already allow toolchain execution.
    fn resolve_qualified_lookup(
        &self,
        _workspace: &WorkspaceRoot,
        _opts: &SigsOptions,
        _query: &str,
    ) -> Result<Vec<SymbolEntry>, String> {
        Ok(Vec::new())
    }
    fn run_check(
        &self,
        workspace: &WorkspaceRoot,
        opts: &CheckOptions,
    ) -> Result<RawCheckOutput, String>;
    fn collect_trust(
        &self,
        workspace: &WorkspaceRoot,
        opts: &TrustOptions,
    ) -> Result<CollectedItems<TrustFinding>, String>;
    fn analyze_impact(
        &self,
        workspace: &WorkspaceRoot,
        target: &SymbolEntry,
        strict_provenance: bool,
    ) -> Result<ImpactResult, String>;
    fn collect_holes(
        &self,
        workspace: &WorkspaceRoot,
        opts: &HolesOptions,
    ) -> Result<CollectedItems<HoleEntry>, String>;
    fn run_tests(
        &self,
        workspace: &WorkspaceRoot,
        opts: &TestOptions,
    ) -> Result<RawTestOutput, String>;
    fn check_profile(
        &self,
        workspace: &WorkspaceRoot,
        opts: &ProfileOptions,
    ) -> Result<RawProfileOutput, String>;
}

/// Runs a read-only version probe command and returns its first non-empty output line.
pub fn probe_version_line(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            let stderr = String::from_utf8_lossy(&output.stderr);
            stderr
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(ToOwned::to_owned)
        })
}
