use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: &str = "sirius.code.v1";
pub const ADAPTER_PROTOCOL_VERSION: &str = "sirius.adapter.v1";
pub const TOOL_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Language {
    Rust,
    Go,
    External(String),
}

impl Language {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Self::Rust,
            "go" | "golang" => Self::Go,
            "c#" => Self::External("csharp".to_string()),
            "c++" => Self::External("cpp".to_string()),
            other => Self::External(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Rust => "rust",
            Self::Go => "go",
            Self::External(name) => name.as_str(),
        }
    }
}

impl Serialize for Language {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Language {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::parse(&raw))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    CompilerVerified,
    LspResolved,
    AstOnly,
    Advisory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub id: String,
    pub status: CheckStatus,
    pub summary: String,
    pub provenance: Provenance,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCounts {
    pub passed: usize,
    pub warnings: usize,
    pub failures: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub contract: String,
    pub version: String,
    pub root: String,
    pub git_worktree: bool,
    pub languages: Vec<Language>,
    pub status: String,
    pub counts: DoctorCounts,
    pub checks: Vec<DoctorCheck>,
    pub next_actions: Vec<String>,
    pub mutation_policy: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitiesReport {
    pub ok: bool,
    pub contract: String,
    pub version: String,
    pub mode: String,
    /// Languages built into this binary (every operation supported).
    pub languages: Vec<Language>,
    /// First-party `sirius.adapter.v1` adapters that are installed separately and
    /// resolved from `PATH`, with the operations each one advertises. Operations not
    /// listed fail with `unsupported_operation` when requested via `--lang`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub first_party_adapters: Vec<FirstPartyAdapter>,
    pub implemented_commands: Vec<String>,
    pub planned_commands: Vec<String>,
    pub provenance_tiers: Vec<Provenance>,
    pub develish_tool_result_compat: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirstPartyAdapter {
    pub language: String,
    pub protocol: String,
    pub command: String,
    /// Empty for non-npm adapters. Keep the field for existing v1 decoders.
    #[serde(default)]
    pub npm_package: String,
    /// PyPI package name for Python-distributed adapters (e.g. `sirius-python`, `sirius-cpp`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pypi_package: String,
    pub operations: Vec<String>,
}

/// Operations advertised by the first-party TypeScript adapter handshake
/// (`adapters/typescript/src/cli.ts`); kept in sync by a unit test.
pub const TYPESCRIPT_ADAPTER_OPERATIONS: &[&str] = &[
    "sigs", "lookup", "trust", "holes", "check", "impact", "doctor",
];

impl CapabilitiesReport {
    pub fn current() -> Self {
        let adapter = |lang: &str, npm: &str, pypi: &str, ops: &[&str]| FirstPartyAdapter {
            language: lang.into(),
            protocol: "sirius.adapter.v1".into(),
            command: format!("sirius-adapter-{lang}"),
            npm_package: npm.into(),
            pypi_package: pypi.into(),
            operations: ops.iter().map(|s| (*s).into()).collect(),
        };
        Self {
            ok: true,
            contract: PROTOCOL_VERSION.to_string(),
            version: TOOL_VERSION.to_string(),
            mode: "mode_a_unified_tooling".to_string(),
            languages: vec![Language::Rust, Language::Go],
            first_party_adapters: vec![
                adapter(
                    "typescript",
                    "sirius-typescript",
                    "",
                    TYPESCRIPT_ADAPTER_OPERATIONS,
                ),
                adapter(
                    "python",
                    "",
                    "sirius-python",
                    &["sigs", "lookup", "trust", "holes", "impact", "doctor"],
                ),
                adapter(
                    "cpp",
                    "",
                    "sirius-cpp",
                    &["sigs", "lookup", "impact", "doctor"],
                ),
                adapter(
                    "csharp",
                    "",
                    "sirius-csharp",
                    &["sigs", "lookup", "trust", "holes", "impact", "doctor"],
                ),
                adapter("c", "", "sirius-c", &["sigs", "lookup", "impact", "doctor"]),
            ],
            implemented_commands: vec![
                "capabilities".to_string(),
                "doctor".to_string(),
                "sigs".to_string(),
                "explain".to_string(),
                "check".to_string(),
                "impact".to_string(),
                "trust".to_string(),
                "holes".to_string(),
                "test".to_string(),
                "profile".to_string(),
                "review".to_string(),
                "adapter-test".to_string(),
            ],
            planned_commands: vec![],
            provenance_tiers: vec![
                Provenance::CompilerVerified,
                Provenance::LspResolved,
                Provenance::AstOnly,
                Provenance::Advisory,
            ],
            develish_tool_result_compat: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Class,
    Enum,
    Trait,
    Interface,
    TypeAlias,
    Const,
    Static,
    Var,
    Mod,
    /// Catch-all for future symbol kinds emitted by newer adapters so older
    /// cores degrade gracefully instead of failing JSON decoding.
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Public,
    Crate,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolEntry {
    pub id: String,
    pub name: String,
    pub qualified_name: String,
    pub language: Language,
    pub kind: SymbolKind,
    pub visibility: Visibility,
    pub file: String,
    pub line: usize,
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigsFileGroup {
    pub file: String,
    pub language: Language,
    pub entries: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigsReport {
    pub ok: bool,
    pub contract: String,
    pub root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub languages: Vec<Language>,
    pub provenance: Vec<Provenance>,
    pub used_tokens: usize,
    pub budget_tokens: usize,
    pub total_symbols: usize,
    pub shown_symbols: usize,
    pub symbols: Vec<SymbolEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<SigsFileGroup>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<OmissionEntry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplainMatch {
    #[serde(flatten)]
    pub symbol: SymbolEntry,
    pub direct_reference_count: usize,
    pub reference_provenance: Provenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_count_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplainImpact {
    pub provenance: Provenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_start_ms: Option<u64>,
    pub total_references: usize,
    pub affected_files: Vec<String>,
    pub affected_tests: Vec<String>,
    pub references: Vec<ImpactRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplainReport {
    pub ok: bool,
    pub contract: String,
    pub root: String,
    pub query: String,
    pub total_matches: usize,
    pub shown_matches: usize,
    pub used_tokens: usize,
    pub budget_tokens: usize,
    pub matches: Vec<ExplainMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<ExplainImpact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<OmissionEntry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedPatch {
    pub file: String,
    pub line_start: usize,
    pub line_end: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub replacement: String,
    pub applicability: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticEntry {
    pub fingerprint: String,
    pub language: Language,
    pub severity: DiagnosticSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patches: Vec<SuggestedPatch>,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedSignature {
    pub symbol: String,
    pub file: String,
    pub line: usize,
    pub signature: String,
    pub reason: String,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDelta {
    pub since: String,
    pub resolved_count: usize,
    pub new_count: usize,
    pub persistent_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_fingerprints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReport {
    pub ok: bool,
    #[serde(default)]
    pub status: String,
    pub contract: String,
    pub root: String,
    pub languages: Vec<Language>,
    pub duration_ms: u64,
    pub snapshot_id: String,
    pub error_count: usize,
    pub warning_count: usize,
    pub shown_diagnostics: usize,
    pub used_tokens: usize,
    pub budget_tokens: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<SnapshotDelta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invocation_errors: Vec<String>,
    pub diagnostics: Vec<DiagnosticEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_signatures: Vec<AttachedSignature>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<OmissionEntry>,
    pub artifact_ref: String,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustCategory {
    Unsafe,
    Ffi,
    ProcessExec,
    Network,
    Filesystem,
    PanicUnwrap,
    IgnoredError,
    UnscannedSource,
    BuildConfig,
}

impl TrustCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unsafe => "unsafe",
            Self::Ffi => "ffi",
            Self::ProcessExec => "process_exec",
            Self::Network => "network",
            Self::Filesystem => "filesystem",
            Self::PanicUnwrap => "panic_unwrap",
            Self::IgnoredError => "ignored_error",
            Self::UnscannedSource => "unscanned_source",
            Self::BuildConfig => "build_config",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffScope {
    Added,
    Existing,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustFinding {
    pub language: Language,
    pub category: TrustCategory,
    pub file: String,
    pub line: usize,
    pub snippet: String,
    pub reason: String,
    pub diff_scope: DiffScope,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLanguageCoverage {
    pub analyzed_source_files: usize,
    pub unsupported_source_files: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unsupported_by_extension: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustReport {
    pub ok: bool,
    pub contract: String,
    pub root: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<Language>,
    pub diff_only: bool,
    pub added_count: usize,
    pub existing_count: usize,
    pub by_category: BTreeMap<String, usize>,
    pub shown_findings: usize,
    pub used_tokens: usize,
    pub budget_tokens: usize,
    pub findings: Vec<TrustFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<OmissionEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_coverage: Option<DiffLanguageCoverage>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_symlinks: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub excluded_dirs_with_sources: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_unscanned_files: Vec<String>,
    /// Languages present in the workspace whose adapter does not provide an operation this
    /// report would otherwise run, such as `"cpp: trust"`. Informational: does not set `incomplete`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coverage_gaps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub advisory_note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactRef {
    pub file: String,
    pub line: usize,
    pub column: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosing_symbol: Option<String>,
    #[serde(skip)]
    pub declaration: Option<ReferenceDeclaration>,
    pub snippet: String,
    pub is_test: bool,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ReferenceDeclaration {
    pub line: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ImpactReferenceContext {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enclosing_symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declaration: Option<ReferenceDeclaration>,
    pub is_test: bool,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactReferenceGroup {
    #[serde(flatten)]
    pub context: ImpactReferenceContext,
    pub positions: Vec<[usize; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactReport {
    pub ok: bool,
    pub contract: String,
    pub root: String,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SymbolEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_sha256: Option<String>,
    pub provenance: Provenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_start_ms: Option<u64>,
    pub total_references: usize,
    pub affected_files: Vec<String>,
    pub affected_tests: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affected_file_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affected_test_count: Option<usize>,
    pub shown_references: usize,
    pub used_tokens: usize,
    pub budget_tokens: usize,
    pub references: Vec<ImpactRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_groups: Option<Vec<ImpactReferenceGroup>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<OmissionEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoleEntry {
    pub language: Language,
    pub file: String,
    pub line: usize,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hole_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosing_symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub in_scope_locals: Vec<String>,
    pub snippet: String,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HolesReport {
    pub ok: bool,
    pub contract: String,
    pub root: String,
    pub total_holes: usize,
    pub shown_holes: usize,
    pub used_tokens: usize,
    pub budget_tokens: usize,
    pub holes: Vec<HoleEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<OmissionEntry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestFailure {
    pub fingerprint: String,
    pub language: Language,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub excerpt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestReport {
    pub ok: bool,
    #[serde(default)]
    pub status: String,
    pub contract: String,
    pub root: String,
    pub affected_only: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_targets: Vec<String>,
    pub languages: Vec<Language>,
    pub duration_ms: u64,
    pub snapshot_id: String,
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<SnapshotDelta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub failures: Vec<TestFailure>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<OmissionEntry>,
    pub artifact_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileFinding {
    pub language: Language,
    pub rule: String,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub message: String,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileReport {
    pub ok: bool,
    #[serde(default)]
    pub status: String,
    pub contract: String,
    pub root: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    /// Cargo targets the Rust profile covered, such as `rust:--workspace` or `rust:my-cli`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_targets: Vec<String>,
    pub violation_count: usize,
    pub by_rule: BTreeMap<String, usize>,
    pub shown_findings: usize,
    pub used_tokens: usize,
    pub budget_tokens: usize,
    pub findings: Vec<ProfileFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omissions: Vec<OmissionEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReport {
    pub ok: bool,
    #[serde(default)]
    pub status: String,
    pub contract: String,
    pub root: String,
    pub languages: Vec<Language>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    pub diff_scoped: bool,
    #[serde(default)]
    pub strict_baseline: bool,
    pub duration_ms: u64,
    pub added_hazard_count: usize,
    pub existing_hazard_count: usize,
    pub hazards_by_category: BTreeMap<String, usize>,
    pub hazards: Vec<TrustFinding>,
    /// Cargo targets the Rust profile covered, such as `rust:--workspace` or `rust:my-cli`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profile_targets: Vec<String>,
    pub profile_violation_count: usize,
    #[serde(default)]
    pub existing_profile_violation_count: usize,
    pub profile_by_rule: BTreeMap<String, usize>,
    pub profile_findings: Vec<ProfileFinding>,
    pub hole_count: usize,
    #[serde(default)]
    pub existing_hole_count: usize,
    pub holes: Vec<HoleEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_coverage: Option<DiffLanguageCoverage>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_symlinks: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub excluded_dirs_with_sources: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_unscanned_files: Vec<String>,
    /// Languages present in the workspace whose adapter does not provide an operation this
    /// report would otherwise run, such as `"cpp: trust"`. Informational: does not set `incomplete`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coverage_gaps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub advisory_note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OmissionEntry {
    pub item: String,
    pub reason: String,
    pub estimated_tokens: usize,
    pub fetch_command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetedPack<T> {
    pub items: Vec<T>,
    pub used_tokens: usize,
    pub budget_tokens: usize,
    pub omissions: Vec<OmissionEntry>,
}

/// Structured source anchor matching Develish's `develish.work.v2` `record_tool_result` contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevelishSourceAnchor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// Normalized tool-result payload matching Develish's `develish.work.v2` `record_tool_result` contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevelishToolResult {
    pub tool: String,
    pub summary: String,
    pub outcome: String,
    pub authority: String,
    pub source: String,
    pub duration_ms: u64,
    pub fingerprint: String,
    pub affected_paths: Vec<String>,
    pub diagnostics: Vec<BTreeMap<String, serde_json::Value>>,
    pub source_anchors: Vec<DevelishSourceAnchor>,
    pub artifact_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiriusErrorEnvelope {
    pub ok: bool,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl SiriusErrorEnvelope {
    pub fn new(code: impl Into<String>, message: impl Into<String>, hint: Option<String>) -> Self {
        Self {
            ok: false,
            code: code.into(),
            message: message.into(),
            hint,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typescript_adapter_operations_match_adapter_handshake() {
        let cli_ts = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../adapters/typescript/src/cli.ts");
        let Ok(src) = std::fs::read_to_string(&cli_ts) else {
            // Not present outside the repository checkout (e.g. a published crate).
            return;
        };
        let line = src
            .lines()
            .find(|l| l.trim_start().starts_with("capabilities:"))
            .expect("capabilities line in adapters/typescript/src/cli.ts");
        let start = line.find('[').expect("capabilities array start");
        let end = line.rfind(']').expect("capabilities array end");
        let ops: Vec<String> =
            serde_json::from_str(&line[start..=end]).expect("JSON-compatible array");
        assert_eq!(ops, TYPESCRIPT_ADAPTER_OPERATIONS);
    }
}
