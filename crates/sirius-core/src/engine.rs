use crate::adapter::{
    CheckOptions, HolesOptions, LanguageAdapter, ProfileOptions, SigsOptions, TestOptions,
    TrustOptions,
};
use crate::artifacts::{
    bytes_short_sha256, compute_snapshot_delta_for_workspace, compute_snapshot_id_with_context,
    compute_test_delta_for_workspace, compute_test_snapshot_id_with_context,
    save_check_artifact_and_snapshot_for_workspace, save_test_artifact_and_snapshot_for_workspace,
};
use crate::budget::{estimate_tokens, pack_within_total_budget};
use crate::check_enrich::attach_relevant_signatures;
use crate::config::SiriusConfig;
use crate::diff::{
    git_changed_files_for_workspace, git_diff_summary_since_for_workspace_with_extensions,
    git_show_file_at_commit_for_workspace, GitDiffSummary,
};
use crate::explain::{
    attach_adapter_reference_counts, group_impact_references, match_lookup_symbols, match_symbols,
    source_anchor,
};
use crate::external_adapter::{
    discover_external_adapters_for_workspace, untrusted_workspace_adapters, ExternalAdapter,
};
use crate::manifest::{diff_cargo_manifest_hazards, diff_go_manifest_hazards};
use crate::protocol::{
    CapabilitiesReport, CheckReport, CheckStatus, DiagnosticSeverity, DiffScope, DoctorCheck,
    DoctorCounts, DoctorReport, ExplainImpact, ExplainMatch, ExplainReport, HolesReport,
    ImpactReport, Language, ProfileReport, Provenance, ReviewReport, SigsFileGroup, SigsReport,
    SiriusErrorEnvelope, SymbolEntry, SymbolKind, TestReport, TrustReport, Visibility,
    PROTOCOL_VERSION, TOOL_VERSION,
};
use crate::root::{discover_root, WorkspaceRoot};
use crate::session::{DeltaKind, SessionState};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

pub const DEFAULT_SIGS_BUDGET: usize = 1500;
pub const DEFAULT_EXPLAIN_BUDGET: usize = 1200;
pub const DEFAULT_CHECK_BUDGET: usize = 1500;
pub const DEFAULT_TRUST_BUDGET: usize = 1500;
pub const DEFAULT_IMPACT_BUDGET: usize = 1500;
pub const DEFAULT_HOLES_BUDGET: usize = 1500;
pub const DEFAULT_TEST_BUDGET: usize = 1500;
pub const DEFAULT_PROFILE_BUDGET: usize = 1500;

pub const DEFAULT_SIRIUS_TOML: &str = r#"# Sirius agent-friendly dialect profile (sirius.code.v1)
[profile]
canonical_format = true

[profile.rust]
forbid_unwrap_in_non_test = true
forbid_expect_in_non_test = true
forbid_wildcard_imports = true

[profile.go]
race_detector_in_tests = true
forbid_init_side_effects = true
forbid_ignored_call_results = true
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineError {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

impl EngineError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, hint: Option<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint,
        }
    }

    pub fn to_envelope(&self) -> SiriusErrorEnvelope {
        SiriusErrorEnvelope::new(&self.code, &self.message, self.hint.clone())
    }
}

fn semantic_error(language: &Language, default_code: &str, message: String) -> EngineError {
    if let Some(detail) = message.strip_prefix("workspace_unresolved: ") {
        let hint = match language {
            Language::Rust => Some(
                "Restore Rust workspace resolution (Cargo dependencies / `rust-src`) and retry."
                    .into(),
            ),
            Language::Go => None,
            Language::External(name) => {
                if detail.contains("external dependency")
                    || detail.contains("outside workspace sources")
                {
                    Some(
                        "Sirius impact only resolves workspace declarations; external dependency symbols are out of scope."
                            .into(),
                    )
                } else {
                    Some(format!(
                        "The {name} adapter could not resolve the workspace; fix its project configuration or dependencies and retry."
                    ))
                }
            }
        };
        return EngineError::new("workspace_unresolved", detail, hint);
    }
    EngineError::new(default_code, message, None)
}

// A bare .h cannot determine the language. Prefer the C++ parser only when
// neither adapter has an unambiguous activation signal. Explicit --lang wins.
fn workspace_adapters(ws: &WorkspaceRoot, config: &SiriusConfig) -> Vec<(ExternalAdapter, bool)> {
    let mut adapters: Vec<_> = discover_external_adapters_for_workspace(ws, config)
        .into_iter()
        .map(|ext| {
            let active = ext.matches_workspace_root(ws);
            (ext, active)
        })
        .collect();
    if !adapters
        .iter()
        .any(|(ext, active)| *active && matches!(ext.language_id.as_str(), "c" | "cpp"))
    {
        for lang in ["cpp", "c"] {
            if let Some((_, active)) = adapters.iter_mut().find(|(ext, _)| {
                ext.language_id.as_str() == lang
                    && ext.manifest.detect_extensions.iter().any(|e| e == ".h")
            }) {
                *active = ExternalAdapter::workspace_has_extension(ws, &[".h".into()]);
                break;
            }
        }
    }
    adapters
}

fn merge_shared_headers(symbols: &mut Vec<SymbolEntry>) {
    // Both adapters use the same byte anchors and the same mixed Clang graph.
    // Preserve distinct declarations and any disagreement between the parsers.
    let key = |s: &SymbolEntry| {
        (
            s.id.clone(),
            s.file.clone(),
            s.line,
            s.kind,
            s.signature.clone(),
        )
    };
    let c_headers: BTreeSet<_> = symbols
        .iter()
        .filter(|s| s.language.as_str() == "c" && s.file.ends_with(".h"))
        .map(key)
        .collect();
    if !c_headers.is_empty() {
        symbols.retain(|s| {
            s.language.as_str() != "cpp" || !s.file.ends_with(".h") || !c_headers.contains(&key(s))
        });
    }
}

fn is_c_cpp_header(lang: &str, file: &str) -> bool {
    match lang {
        "c" => file.ends_with(".h"),
        "cpp" => matches!(
            file.rsplit_once('.').map(|(_, ext)| ext),
            Some("h" | "hh" | "hpp" | "hxx" | "ipp" | "inl" | "tpp" | "tcc")
        ),
        _ => false,
    }
}

fn is_c_cpp_unit(lang: &str, file: &str) -> bool {
    match lang {
        "c" => file.ends_with(".c"),
        "cpp" => matches!(
            file.rsplit_once('.').map(|(_, ext)| ext),
            Some("cc" | "cpp" | "cxx")
        ),
        _ => false,
    }
}

fn tokenize_c_cpp(s: &str) -> Vec<String> {
    let bytes = s.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b.is_ascii_alphanumeric() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(s[start..i].to_string());
        } else if i + 2 < bytes.len() && &bytes[i..i + 3] == b"..." {
            tokens.push("...".to_string());
            i += 3;
        } else if i + 1 < bytes.len() && matches!(&bytes[i..i + 2], b"::" | b"&&" | b"->") {
            tokens.push(s[i..i + 2].to_string());
            i += 2;
        } else {
            tokens.push((b as char).to_string());
            i += 1;
        }
    }
    tokens
}

fn is_c_cpp_ident(tok: &str) -> bool {
    let mut chars = tok.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_c_cpp_type_keyword(tok: &str) -> bool {
    matches!(
        tok,
        "void"
            | "bool"
            | "char"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "signed"
            | "unsigned"
            | "const"
            | "volatile"
            | "restrict"
            | "auto"
            | "wchar_t"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "_Bool"
            | "_Complex"
            | "_Imaginary"
            | "struct"
            | "union"
            | "enum"
            | "class"
            | "typename"
    )
}

fn normalize_c_cpp_param(raw: &str) -> Option<Vec<String>> {
    // Strip top-level default argument (`= ...`).
    let mut depth_paren = 0usize;
    let mut depth_angle = 0usize;
    let mut depth_bracket = 0usize;
    let mut end = raw.len();
    for (idx, ch) in raw.char_indices() {
        match ch {
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '<' => depth_angle += 1,
            '>' => depth_angle = depth_angle.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            '=' if depth_paren == 0 && depth_angle == 0 && depth_bracket == 0 => {
                end = idx;
                break;
            }
            _ => {}
        }
    }
    let mut tokens = tokenize_c_cpp(&raw[..end]);
    if tokens.is_empty() {
        return None;
    }
    // Find where trailing array brackets start (e.g., `int arr[10]` -> strip `arr`).
    let bracket_pos = tokens.iter().position(|t| t == "[").unwrap_or(tokens.len());
    if bracket_pos >= 2 {
        let candidate = &tokens[bracket_pos - 1];
        let prev = &tokens[bracket_pos - 2];
        let prev_is_standalone_qualifier = bracket_pos == 2
            && matches!(
                prev.as_str(),
                "const" | "volatile" | "restrict" | "register"
            );
        if is_c_cpp_ident(candidate)
            && !is_c_cpp_type_keyword(candidate)
            && !prev_is_standalone_qualifier
            && !matches!(
                prev.as_str(),
                "struct" | "union" | "enum" | "class" | "typename" | "::"
            )
        {
            tokens.remove(bracket_pos - 1);
        }
    }
    Some(tokens)
}

fn extract_c_cpp_callable_sig(sym: &SymbolEntry) -> Option<(Vec<Vec<String>>, Vec<String>)> {
    let sig = sym.signature.as_str();
    let name = sym.name.as_str();
    if name.is_empty() {
        return None;
    }
    // Find the last occurrence of `name` followed by optional whitespace and `(`.
    let mut open_paren = None;
    let mut search_from = 0;
    while let Some(rel) = sig[search_from..].find(name) {
        let pos = search_from + rel;
        let left_ok = pos == 0
            || !sig[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after = pos + name.len();
        if left_ok {
            let rest = &sig[after..];
            let trimmed = rest.trim_start();
            if trimmed.starts_with('(') {
                open_paren = Some(after + (rest.len() - trimmed.len()));
            }
        }
        search_from = pos + 1;
    }
    let open = open_paren?;
    let mut depth = 0usize;
    let mut close = None;
    for (idx, ch) in sig[open..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close = Some(open + idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let inner = sig[open + 1..close].trim();
    let mut params = Vec::new();
    if !inner.is_empty() && inner != "void" {
        let mut p_depth = 0usize;
        let mut a_depth = 0usize;
        let mut b_depth = 0usize;
        let mut start = 0;
        for (idx, ch) in inner.char_indices() {
            match ch {
                '(' => p_depth += 1,
                ')' => p_depth = p_depth.saturating_sub(1),
                '<' => a_depth += 1,
                '>' => a_depth = a_depth.saturating_sub(1),
                '[' => b_depth += 1,
                ']' => b_depth = b_depth.saturating_sub(1),
                ',' if p_depth == 0 && a_depth == 0 && b_depth == 0 => {
                    params.push(normalize_c_cpp_param(&inner[start..idx])?);
                    start = idx + 1;
                }
                _ => {}
            }
        }
        params.push(normalize_c_cpp_param(&inner[start..])?);
    }
    // Preserve C++ method cv/ref qualifiers after `)` (ignoring override/final/noexcept/= 0).
    let mut qualifiers = Vec::new();
    for tok in tokenize_c_cpp(&sig[close + 1..]) {
        if matches!(tok.as_str(), "const" | "volatile" | "&" | "&&") {
            qualifiers.push(tok);
        } else if matches!(tok.as_str(), "->" | "=") {
            break;
        }
    }
    Some((params, qualifiers))
}

fn collapse_c_cpp_header_decl_def(matched: &[SymbolEntry]) -> Option<SymbolEntry> {
    if matched.len() != 2 {
        return None;
    }
    let (a, b) = (&matched[0], &matched[1]);
    let lang = a.language.as_str();
    if !matches!(lang, "c" | "cpp")
        || a.language != b.language
        || a.qualified_name != b.qualified_name
    {
        return None;
    }
    let (header, unit) = if is_c_cpp_header(lang, &a.file) && is_c_cpp_unit(lang, &b.file) {
        (a, b)
    } else if is_c_cpp_header(lang, &b.file) && is_c_cpp_unit(lang, &a.file) {
        (b, a)
    } else {
        return None;
    };
    let kind_ok = match (header.kind, unit.kind) {
        (SymbolKind::Function, SymbolKind::Function) => {
            header.visibility != Visibility::Private && unit.visibility != Visibility::Private
        }
        (SymbolKind::Method, SymbolKind::Function) if lang == "cpp" => {
            unit.visibility != Visibility::Private && header.qualified_name.contains("::")
        }
        _ => false,
    };
    if !kind_ok {
        return None;
    }
    let sig_h = extract_c_cpp_callable_sig(header)?;
    let sig_u = extract_c_cpp_callable_sig(unit)?;
    if sig_h == sig_u {
        Some(header.clone())
    } else {
        None
    }
}

fn select_lookup_symbol(
    symbols: &[SymbolEntry],
    query: &str,
    resolve_qualified: impl FnOnce() -> Result<Vec<SymbolEntry>, EngineError>,
) -> Result<SymbolEntry, EngineError> {
    let mut matched: Vec<_> = match_lookup_symbols(symbols, query)
        .into_iter()
        .cloned()
        .collect();
    if matched.is_empty() && query.contains("::") {
        matched = resolve_qualified()?;
    }
    if matched.len() > 1 {
        if let Some(collapsed) = collapse_c_cpp_header_decl_def(&matched) {
            return Ok(collapsed);
        }
    }
    match matched.as_slice() {
        [_] => Ok(matched.remove(0)),
        [] => Err(EngineError::new(
            "symbol_not_found",
            format!("no exact symbol or source location matching {query:?} was found"),
            Some("Use `sirius explain <partial>` to find a symbol ID or file:line.".into()),
        )),
        _ => {
            let mut candidates = matched
                .iter()
                .take(5)
                .map(|sym| {
                    format!(
                        "{} ({}:{}, --lang {})",
                        sym.id,
                        sym.file,
                        sym.line,
                        sym.language.as_str()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            if matched.len() > 5 {
                candidates.push_str(&format!(", ... and {} more", matched.len() - 5));
            }
            Err(EngineError::new(
                "ambiguous_symbol",
                format!("{query:?} matches {} symbols: {candidates}", matched.len()),
                Some("Use one of the symbol IDs or a unique file:line. For shared anchors specify --lang.".into()),
            ))
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionContext {
    pub session_id: Option<String>,
    pub fresh: bool,
}

impl SessionContext {
    pub fn from_env() -> Self {
        let session_id = std::env::var("SIRIUS_SESSION")
            .ok()
            .filter(|s| !s.is_empty());
        let fresh = matches!(
            std::env::var("SIRIUS_FRESH")
                .ok()
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("1" | "true" | "yes")
        );
        Self { session_id, fresh }
    }
}

#[derive(Debug, Clone)]
pub struct SessionOutput<T> {
    pub report: T,
    pub kind: DeltaKind,
    pub envelope: Option<Value>,
    pub session_id: Option<String>,
}

impl<T: Serialize> SessionOutput<T> {
    pub fn to_json_string(&self) -> Result<String, EngineError> {
        if let Some(env) = &self.envelope {
            serde_json::to_string(env)
                .map_err(|e| EngineError::new("serialize_failed", e.to_string(), None))
        } else {
            serde_json::to_string(&self.report)
                .map_err(|e| EngineError::new("serialize_failed", e.to_string(), None))
        }
    }
}

#[derive(Debug, Clone)]
pub struct SigsRequest {
    pub scope: Option<String>,
    pub scopes: Vec<String>,
    pub budget: usize,
    pub lang: Option<Language>,
    pub include_tests: bool,
    pub compact: bool,
}

impl Default for SigsRequest {
    fn default() -> Self {
        Self {
            scope: None,
            scopes: Vec::new(),
            budget: DEFAULT_SIGS_BUDGET,
            lang: None,
            include_tests: false,
            compact: false,
        }
    }
}

fn estimate_json_tokens<T: Serialize>(value: &T) -> usize {
    serde_json::to_string(value)
        .map(|s| estimate_tokens(&s))
        .unwrap_or(0)
}

pub fn format_compact_sig_entry(sym: &SymbolEntry) -> String {
    match sym.doc.as_deref() {
        Some(doc) if !doc.is_empty() => format!("L{}: {}  // {}", sym.line, sym.signature, doc),
        _ => format!("L{}: {}", sym.line, sym.signature),
    }
}

fn group_compact_sigs(symbols: Vec<SymbolEntry>) -> Vec<SigsFileGroup> {
    let mut groups: Vec<SigsFileGroup> = Vec::new();
    for sym in symbols {
        let entry = format_compact_sig_entry(&sym);
        if let Some(last) = groups
            .last_mut()
            .filter(|g| g.file == sym.file && g.language == sym.language)
        {
            last.entries.push(entry);
        } else {
            groups.push(SigsFileGroup {
                file: sym.file,
                language: sym.language,
                entries: vec![entry],
            });
        }
    }
    groups
}

#[derive(Debug, Clone)]
pub struct ExplainRequest {
    pub query: String,
    pub budget: usize,
    pub lang: Option<Language>,
    pub include_tests: bool,
    pub with_impact: bool,
    pub strict_provenance: bool,
}

#[derive(Debug, Clone)]
pub struct CheckRequest {
    pub since: Option<String>,
    pub scopes: Vec<String>,
    pub budget: usize,
    pub lang: Option<Language>,
    pub offline: bool,
    pub package_only: bool,
    pub packages: Vec<String>,
}

impl Default for CheckRequest {
    fn default() -> Self {
        Self {
            since: None,
            scopes: Vec::new(),
            budget: DEFAULT_CHECK_BUDGET,
            lang: None,
            offline: false,
            package_only: false,
            packages: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrustRequest {
    pub scope: Option<String>,
    pub scopes: Vec<String>,
    pub diff_only: bool,
    pub base: Option<String>,
    pub budget: usize,
    pub lang: Option<Language>,
    pub include_tests: bool,
    pub scan_vendor: bool,
    pub fail_on_hazards: bool,
}

impl Default for TrustRequest {
    fn default() -> Self {
        Self {
            scope: None,
            scopes: Vec::new(),
            diff_only: false,
            base: None,
            budget: DEFAULT_TRUST_BUDGET,
            lang: None,
            include_tests: false,
            scan_vendor: false,
            fail_on_hazards: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImpactRequest {
    pub query: String,
    pub budget: usize,
    pub lang: Option<Language>,
    pub strict_provenance: bool,
    pub compact: bool,
}

#[derive(Debug, Clone)]
pub struct HolesRequest {
    pub scope: Option<String>,
    pub scopes: Vec<String>,
    pub budget: usize,
    pub lang: Option<Language>,
    pub include_tests: bool,
}

impl Default for HolesRequest {
    fn default() -> Self {
        Self {
            scope: None,
            scopes: Vec::new(),
            budget: DEFAULT_HOLES_BUDGET,
            lang: None,
            include_tests: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TestRequest {
    pub affected_only: bool,
    pub since: Option<String>,
    pub scopes: Vec<String>,
    pub budget: usize,
    pub lang: Option<Language>,
    pub offline: bool,
}

impl Default for TestRequest {
    fn default() -> Self {
        Self {
            affected_only: false,
            since: None,
            scopes: Vec::new(),
            budget: DEFAULT_TEST_BUDGET,
            lang: None,
            offline: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProfileRequest {
    pub action: String,
    pub force: bool,
    pub scopes: Vec<String>,
    pub budget: usize,
    pub lang: Option<Language>,
    pub offline: bool,
    pub package_only: bool,
    pub packages: Vec<String>,
}

impl Default for ProfileRequest {
    fn default() -> Self {
        Self {
            action: "check".to_string(),
            force: false,
            scopes: Vec::new(),
            budget: DEFAULT_PROFILE_BUDGET,
            lang: None,
            offline: false,
            package_only: false,
            packages: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReviewRequest {
    pub base: Option<String>,
    pub scopes: Vec<String>,
    pub lang: Option<Language>,
    pub offline: bool,
    pub include_tests: bool,
    pub fail_on_hazards: bool,
    pub fail_on_holes: bool,
    pub strict_baseline: bool,
    pub scan_vendor: bool,
    pub package_only: bool,
    pub packages: Vec<String>,
}

fn validate_package_selection(
    command: &str,
    package_only: bool,
    scopes: &[String],
    packages: &[String],
) -> Result<(), EngineError> {
    if package_only && scopes.is_empty() && packages.is_empty() {
        return Err(EngineError::new(
            "invalid_arguments",
            "--package-only requires at least one --scope <PATH> or --package <PKG>",
            Some(format!(
                "Example: `sirius {command} --scope crates/my-cli --package-only`"
            )),
        ));
    }
    Ok(())
}

/// Explains a `profile` package selection that covered no Cargo package, so that it is never
/// reported as clean. A scope holding another checked language's sources is not a mismatch.
fn unmatched_profile_selection(
    ws: &WorkspaceRoot,
    opts: &ProfileOptions,
    targets: &[String],
    languages: &[Language],
    adapters: &[AdapterRef<'_>],
) -> Option<String> {
    if !targets.is_empty() || (opts.packages.is_empty() && !opts.package_only) {
        return None;
    }
    if opts.packages.is_empty() {
        let mut extensions: Vec<&str> = Vec::new();
        for adapter in adapters {
            match adapter.as_adapter().language() {
                Language::Rust => {}
                lang if !languages.contains(&lang) => {}
                Language::Go => extensions.push(".go"),
                _ => extensions.extend(adapter.extra_diff_extensions().iter().map(String::as_str)),
            }
        }
        if scopes_contain_source(ws, &opts.scopes, &extensions) {
            return None;
        }
    }
    Some(
        "targeted profile check (--package-only / --package) matched zero Cargo packages"
            .to_string(),
    )
}

fn scopes_contain_source(ws: &WorkspaceRoot, scopes: &[String], extensions: &[&str]) -> bool {
    if extensions.is_empty() {
        return false;
    }
    scopes.iter().any(|scope| {
        walkdir::WalkDir::new(ws.root.join(scope))
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                e.depth() == 0
                    || !e.file_type().is_dir()
                    || !(name.starts_with('.')
                        || matches!(&*name, "target" | "vendor" | "node_modules"))
            })
            .flatten()
            .any(|e| {
                let name = e.file_name().to_string_lossy();
                e.file_type().is_file() && extensions.iter().any(|ext| name.ends_with(ext))
            })
    })
}

fn collect_gitattributes_hazards(
    ws: &WorkspaceRoot,
    rel: &str,
    added_lines: &BTreeSet<usize>,
    default_lang: &Language,
    findings: &mut Vec<crate::protocol::TrustFinding>,
) {
    let Ok(Some(content)) = ws.read_rel_file_to_string(Path::new(rel)) else {
        return;
    };
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if !added_lines.contains(&line_no) {
            continue;
        }
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().skip(1).collect();
        if tokens
            .iter()
            .any(|t| *t == "binary" || *t == "-diff" || t.starts_with("diff="))
        {
            findings.push(crate::protocol::TrustFinding {
                language: default_lang.clone(),
                category: crate::protocol::TrustCategory::BuildConfig,
                file: rel.to_string(),
                line: line_no,
                snippet: trimmed.to_string(),
                reason:
                    ".gitattributes modifies diff/binary attributes (could alter diff rendering)"
                        .to_string(),
                diff_scope: DiffScope::Added,
                provenance: Provenance::AstOnly,
            });
        }
    }
}

fn is_cargo_build_config_path(rel: &str) -> bool {
    rel == ".cargo/config"
        || rel.ends_with("/.cargo/config")
        || rel == ".cargo/config.toml"
        || rel.ends_with("/.cargo/config.toml")
        || rel == "rust-toolchain"
        || rel.ends_with("/rust-toolchain")
        || rel == "rust-toolchain.toml"
        || rel.ends_with("/rust-toolchain.toml")
}

fn collect_diff_unscanned_hazards(
    ws: &WorkspaceRoot,
    diff: &GitDiffSummary,
    scopes: &[String],
    default_lang: &Language,
    findings: &mut Vec<crate::protocol::TrustFinding>,
    warnings: &mut Vec<String>,
    skipped_symlinks: &mut usize,
) {
    let mut already_unscanned: BTreeSet<String> = findings
        .iter()
        .filter(|f| f.category == crate::protocol::TrustCategory::UnscannedSource)
        .map(|f| f.file.clone())
        .collect();

    for (rel, added_lines) in &diff.added_lines {
        if !scopes.is_empty() && !path_matches_scopes(rel, scopes) {
            continue;
        }

        // 1. Symlinks added or modified in diff (file or directory symlinks).
        let is_symlink = diff.changed_symlinks.contains(rel)
            || matches!(
                ws.rel_path_kind(Path::new(rel)),
                Ok(crate::root::RelPathKind::Symlink)
            );
        if is_symlink {
            if already_unscanned.insert(rel.clone()) {
                *skipped_symlinks += 1;
                findings.push(crate::protocol::TrustFinding {
                    language: if rel.ends_with(".go") {
                        Language::Go
                    } else if rel.ends_with(".rs") {
                        Language::Rust
                    } else {
                        default_lang.clone()
                    },
                    category: crate::protocol::TrustCategory::UnscannedSource,
                    file: rel.clone(),
                    line: 1,
                    snippet: "(symlink)".to_string(),
                    reason: "symlink added or modified in diff was not followed or scanned"
                        .to_string(),
                    diff_scope: DiffScope::Added,
                    provenance: Provenance::AstOnly,
                });
                warnings.push(format!(
                    "skipped changed {rel}: refusing symlinked workspace entry"
                ));
            }
            continue;
        }

        // 2. Git submodule pointer changes (mode 160000).
        if diff.changed_submodules.contains(rel) {
            if already_unscanned.insert(rel.clone()) {
                findings.push(crate::protocol::TrustFinding {
                    language: default_lang.clone(),
                    category: crate::protocol::TrustCategory::UnscannedSource,
                    file: rel.clone(),
                    line: 1,
                    snippet: "(git submodule)".to_string(),
                    reason:
                        "git submodule pointer changed in diff (submodule contents are not scanned)"
                            .to_string(),
                    diff_scope: DiffScope::Added,
                    provenance: Provenance::AstOnly,
                });
            }
            continue;
        }

        // 3. Assembly source files (`.s` / `.S`, e.g. Go Plan 9 assembly compiled without cgo).
        if (rel.ends_with(".s") || rel.ends_with(".S")) && already_unscanned.insert(rel.clone()) {
            let line = added_lines.iter().next().copied().unwrap_or(1);
            findings.push(crate::protocol::TrustFinding {
                language: if !ws.go_modules.is_empty() {
                    Language::Go
                } else {
                    default_lang.clone()
                },
                category: crate::protocol::TrustCategory::UnscannedSource,
                file: rel.clone(),
                line,
                snippet: "(assembly)".to_string(),
                reason: "assembly source file added or modified in diff (not AST-scanned; can invoke raw syscalls)"
                    .to_string(),
                diff_scope: DiffScope::Added,
                provenance: Provenance::AstOnly,
            });
            continue;
        }

        // 4. Cargo / Rust build-configuration execution surfaces.
        if is_cargo_build_config_path(rel) {
            let line = added_lines.iter().next().copied().unwrap_or(1);
            findings.push(crate::protocol::TrustFinding {
                language: Language::Rust,
                category: crate::protocol::TrustCategory::BuildConfig,
                file: rel.clone(),
                line,
                snippet: format!("({rel})"),
                reason: "Cargo/Rust build configuration changed (can run custom rustc-wrapper, linker, or toolchain)"
                    .to_string(),
                diff_scope: DiffScope::Added,
                provenance: Provenance::AstOnly,
            });
            continue;
        }

        // 5. Rust build script (`build.rs`) creation or modification (runs arbitrary code at build time).
        if rel == "build.rs" || rel.ends_with("/build.rs") {
            let line = added_lines.iter().next().copied().unwrap_or(1);
            findings.push(crate::protocol::TrustFinding {
                language: Language::Rust,
                category: crate::protocol::TrustCategory::BuildConfig,
                file: rel.clone(),
                line,
                snippet: format!("({rel})"),
                reason: "Rust build script (build.rs) added or modified (executes at compile time)"
                    .to_string(),
                diff_scope: DiffScope::Added,
                provenance: Provenance::AstOnly,
            });
        }

        // 6. Structured base-vs-head Cargo.toml source-root audit (`[workspace]`, target paths, path/git deps).
        if rel == "Cargo.toml" || rel.ends_with("/Cargo.toml") {
            match ws.read_rel_file_to_string(Path::new(rel)) {
                Ok(Some(head_src)) => {
                    let base_src = git_show_file_at_commit_for_workspace(ws, &diff.base_sha, rel)
                        .ok()
                        .flatten();
                    diff_cargo_manifest_hazards(
                        rel,
                        base_src.as_deref(),
                        &head_src,
                        added_lines,
                        findings,
                    );
                }
                Ok(None) => {}
                Err(err) => {
                    findings.push(crate::protocol::TrustFinding {
                        language: Language::Rust,
                        category: crate::protocol::TrustCategory::UnscannedSource,
                        file: rel.clone(),
                        line: 1,
                        snippet: "(unreadable Cargo.toml)".to_string(),
                        reason: format!(
                            "changed Cargo.toml could not be read for manifest audit: {err}"
                        ),
                        diff_scope: DiffScope::Added,
                        provenance: Provenance::AstOnly,
                    });
                }
            }
        }

        // 7. Structured base-vs-head go.mod / go.work source-root audit, plus go.work(.sum) build_config.
        if rel == "go.mod" || rel.ends_with("/go.mod") {
            match ws.read_rel_file_to_string(Path::new(rel)) {
                Ok(Some(head_src)) => {
                    let base_src = git_show_file_at_commit_for_workspace(ws, &diff.base_sha, rel)
                        .ok()
                        .flatten();
                    diff_go_manifest_hazards(
                        rel,
                        false,
                        base_src.as_deref(),
                        &head_src,
                        added_lines,
                        findings,
                    );
                }
                Ok(None) => {}
                Err(err) => {
                    findings.push(crate::protocol::TrustFinding {
                        language: Language::Go,
                        category: crate::protocol::TrustCategory::UnscannedSource,
                        file: rel.clone(),
                        line: 1,
                        snippet: "(unreadable go.mod)".to_string(),
                        reason: format!(
                            "changed go.mod could not be read for manifest audit: {err}"
                        ),
                        diff_scope: DiffScope::Added,
                        provenance: Provenance::AstOnly,
                    });
                }
            }
        }

        if rel == "go.work" || rel.ends_with("/go.work") {
            let line = added_lines.iter().next().copied().unwrap_or(1);
            findings.push(crate::protocol::TrustFinding {
                language: Language::Go,
                category: crate::protocol::TrustCategory::BuildConfig,
                file: rel.clone(),
                line,
                snippet: format!("({rel})"),
                reason: "Go workspace file (go.work) added or modified (alters compiled module set and replace directives)"
                    .to_string(),
                diff_scope: DiffScope::Added,
                provenance: Provenance::AstOnly,
            });
            match ws.read_rel_file_to_string(Path::new(rel)) {
                Ok(Some(head_src)) => {
                    let base_src = git_show_file_at_commit_for_workspace(ws, &diff.base_sha, rel)
                        .ok()
                        .flatten();
                    diff_go_manifest_hazards(
                        rel,
                        true,
                        base_src.as_deref(),
                        &head_src,
                        added_lines,
                        findings,
                    );
                }
                Ok(None) => {}
                Err(err) => {
                    findings.push(crate::protocol::TrustFinding {
                        language: Language::Go,
                        category: crate::protocol::TrustCategory::UnscannedSource,
                        file: rel.clone(),
                        line: 1,
                        snippet: "(unreadable go.work)".to_string(),
                        reason: format!(
                            "changed go.work could not be read for manifest audit: {err}"
                        ),
                        diff_scope: DiffScope::Added,
                        provenance: Provenance::AstOnly,
                    });
                }
            }
        }

        if rel == "go.work.sum" || rel.ends_with("/go.work.sum") {
            let line = added_lines.iter().next().copied().unwrap_or(1);
            findings.push(crate::protocol::TrustFinding {
                language: Language::Go,
                category: crate::protocol::TrustCategory::BuildConfig,
                file: rel.clone(),
                line,
                snippet: format!("({rel})"),
                reason: "Go workspace checksum file (go.work.sum) added or modified".to_string(),
                diff_scope: DiffScope::Added,
                provenance: Provenance::AstOnly,
            });
        }

        // 8. `.gitattributes` `binary` / `-diff` / `diff=` changes.
        if rel == ".gitattributes" || rel.ends_with("/.gitattributes") {
            collect_gitattributes_hazards(ws, rel, added_lines, default_lang, findings);
        }
    }
}

pub fn parse_lang(raw: &str) -> Result<Language, EngineError> {
    let trimmed = raw.trim();
    let canonical = match trimmed.to_ascii_lowercase().as_str() {
        "c#" => "csharp",
        "c++" => "cpp",
        _ => trimmed,
    };
    if canonical.is_empty()
        || !canonical
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(EngineError::new(
            "invalid_language",
            format!("invalid language identifier: {raw} (expected e.g. rust, go, python)"),
            None,
        ));
    }
    Ok(Language::parse(canonical))
}

pub fn path_matches_scopes(rel_path: &str, scopes: &[String]) -> bool {
    if scopes.is_empty() {
        return true;
    }
    let norm = rel_path
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string();
    for raw in scopes {
        let s = raw
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_string();
        if s.is_empty() || norm == s || norm.starts_with(&format!("{s}/")) {
            return true;
        }
    }
    false
}

pub fn confine_scopes(
    ws: &WorkspaceRoot,
    raw_scopes: &[String],
) -> Result<Vec<String>, EngineError> {
    let mut confined = Vec::with_capacity(raw_scopes.len());
    for raw in raw_scopes {
        let rel = crate::policy::resolve_confined_scope(&ws.root, raw).map_err(|msg| {
            EngineError::new(
                "invalid_scope",
                msg,
                Some(
                    "Pass workspace-relative scope paths without `..` or external symlinks.".into(),
                ),
            )
        })?;
        if !rel.is_empty() {
            confined.push(rel);
        }
    }
    Ok(confined)
}

pub fn merge_scopes(positional: Option<String>, flag_scopes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(p) = positional {
        if !p.trim().is_empty() {
            out.push(p);
        }
    }
    for s in flag_scopes {
        if !s.trim().is_empty() && !out.contains(s) {
            out.push(s.clone());
        }
    }
    out
}

pub fn verification_context_key(
    lang: Option<&Language>,
    scopes: &[String],
    extra: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(l) = lang {
        parts.push(format!("lang={}", l.as_str()));
    }
    if !scopes.is_empty() {
        let mut norm: Vec<String> = scopes
            .iter()
            .map(|s| {
                s.replace('\\', "/")
                    .trim_start_matches("./")
                    .trim_start_matches('/')
                    .trim_end_matches('/')
                    .to_string()
            })
            .filter(|s| !s.is_empty())
            .collect();
        norm.sort();
        norm.dedup();
        if !norm.is_empty() {
            parts.push(format!("scopes={}", norm.join(",")));
        }
    }
    if let Some(e) = extra {
        if !e.is_empty() {
            parts.push(e.to_string());
        }
    }
    parts.join(";")
}

enum AdapterRef<'a> {
    Builtin(&'a dyn LanguageAdapter),
    External(Box<ExternalAdapter>),
}

#[derive(Clone, Copy)]
enum SymbolCollection<'a> {
    Skeleton,
    Lookup { file: Option<&'a str> },
}

struct CollectedSymbols {
    items: Vec<SymbolEntry>,
    warnings: Vec<String>,
    extensions: BTreeMap<Language, Vec<String>>,
}

impl AdapterRef<'_> {
    fn as_adapter(&self) -> &dyn LanguageAdapter {
        match self {
            Self::Builtin(a) => *a,
            Self::External(e) => e.as_ref(),
        }
    }

    fn extra_diff_extensions(&self) -> &[String] {
        match self {
            Self::Builtin(_) => &[],
            Self::External(e) => &e.manifest.detect_extensions,
        }
    }

    /// Built-in adapters implement every operation; external adapters only those
    /// advertised in their handshake `capabilities`.
    fn supports_op(&self, op: &str) -> bool {
        match self {
            Self::Builtin(_) => true,
            Self::External(e) => e.supports(op),
        }
    }
}

/// Operations `review` composes; an adapter missing some of them is reported in `coverage_gaps`.
const REVIEW_OPS: [&str; 3] = ["trust", "profile", "holes"];

/// The explicitly selected language's adapter does not advertise `op`.
fn unsupported_operation_error(lang: &Language, op: &str) -> EngineError {
    EngineError::new(
        "unsupported_operation",
        format!(
            "external adapter '{}' does not advertise the `{op}` capability",
            lang.as_str()
        ),
        Some(format!(
            "Run `sirius capabilities` or the adapter handshake to see supported operations; `{op}` cannot verify {} code.",
            lang.as_str()
        )),
    )
}

fn collect_adapter_extensions(adapters: &[AdapterRef<'_>]) -> Vec<String> {
    let mut exts = Vec::new();
    for adapter in adapters {
        for ext in adapter.extra_diff_extensions() {
            if !exts.contains(ext) {
                exts.push(ext.clone());
            }
        }
    }
    exts
}

fn is_known_source_extension(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        // Systems / compiled
        "rs"
            | "go"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hh"
            | "hpp"
            | "hxx"
            | "m"
            | "mm"
            | "zig"
            | "nim"
            | "v"
            | "odin"
            | "swift"
            | "kt"
            | "kts"
            | "java"
            | "scala"
            | "groovy"
            | "cs"
            | "fs"
            | "fsx"
            | "vb"
            | "dart"
            | "hs"
            | "ml"
            | "mli"
            | "ex"
            | "exs"
            | "erl"
            | "hrl"
            | "clj"
            | "cljs"
            | "cljc"
            | "gleam"
            | "roc"
            | "elm"
            | "purs"
            | "cr"
            // Scripting / web / UI / shaders / IaC / IDL
            | "py"
            | "pyi"
            | "pyw"
            | "ts"
            | "tsx"
            | "mts"
            | "cts"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "rb"
            | "php"
            | "pl"
            | "pm"
            | "lua"
            | "r"
            | "jl"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "nu"
            | "ps1"
            | "psm1"
            | "qml"
            | "vue"
            | "svelte"
            | "astro"
            | "graphql"
            | "gql"
            | "proto"
            | "thrift"
            | "wgsl"
            | "glsl"
            | "hlsl"
            | "metal"
            | "nix"
            | "tf"
            | "hcl"
            | "bzl"
            | "star"
            | "el"
            | "vim"
            | "sol"
            | "move"
            | "cairo"
            | "awk"
            | "sed"
            | "tcl"
            | "cmake"
            | "mk"
    )
}

/// A diff whose changed source files all fall outside active language coverage
/// was not analyzed at all; report it as incomplete instead of a clean pass.
fn zero_coverage_warning(cov: &crate::protocol::DiffLanguageCoverage) -> Option<String> {
    if cov.analyzed_source_files > 0 || cov.unsupported_source_files == 0 {
        return None;
    }
    let exts: Vec<String> = cov
        .unsupported_by_extension
        .iter()
        .map(|(ext, n)| format!("{ext}={n}"))
        .collect();
    Some(format!(
        "no changed source files matched active language adapters; {} changed source file(s) were not scanned ({})",
        cov.unsupported_source_files,
        exts.join(", ")
    ))
}

fn compute_diff_language_coverage(
    diff: &GitDiffSummary,
    scopes: &[String],
    checked_languages: &[Language],
    adapters: &[AdapterRef<'_>],
) -> crate::protocol::DiffLanguageCoverage {
    let mut active_exts = BTreeSet::new();
    let mut declared_exts = BTreeSet::new();
    if checked_languages.contains(&Language::Rust) {
        active_exts.insert(".rs".to_string());
    }
    if checked_languages.contains(&Language::Go) {
        active_exts.insert(".go".to_string());
    }
    for adapter in adapters {
        let lang = adapter.as_adapter().language();
        for ext in adapter.extra_diff_extensions() {
            let ext = ext.trim_start_matches('.').to_ascii_lowercase();
            if !ext.is_empty() {
                let dotted = format!(".{ext}");
                declared_exts.insert(dotted.clone());
                if checked_languages.contains(&lang) && adapter.supports_op("trust") {
                    active_exts.insert(dotted);
                }
            }
        }
    }

    let mut analyzed_source_files = 0usize;
    let mut unsupported_source_files = 0usize;
    let mut unsupported_by_extension: BTreeMap<String, usize> = BTreeMap::new();

    for rel in &diff.changed_files {
        if !scopes.is_empty() && !path_matches_scopes(rel, scopes) {
            continue;
        }
        if diff.changed_symlinks.contains(rel) || diff.changed_submodules.contains(rel) {
            continue;
        }
        if rel.split('/').any(|seg| {
            matches!(
                seg,
                ".git" | ".sirius-artifacts" | "target" | "node_modules" | "vendor"
            )
        }) {
            continue;
        }
        let Some(ext) = Path::new(rel).extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let ext_lower = ext.to_ascii_lowercase();
        let dotted = format!(".{ext_lower}");
        if active_exts.contains(&dotted) {
            analyzed_source_files += 1;
        } else if is_known_source_extension(&ext_lower) || declared_exts.contains(&dotted) {
            unsupported_source_files += 1;
            *unsupported_by_extension.entry(dotted).or_insert(0) += 1;
        }
    }

    crate::protocol::DiffLanguageCoverage {
        analyzed_source_files,
        unsupported_source_files,
        unsupported_by_extension,
    }
}

/// Shared execution engine powering both `sirius` CLI and `sirius-mcp` in-process,
/// ensuring identical adapter selection, security trust boundaries, status classification,
/// scope filtering, session caching, and snapshot/artifact semantics.
pub struct SiriusEngine {
    builtins: Vec<Box<dyn LanguageAdapter>>,
}

impl SiriusEngine {
    pub fn new(builtins: Vec<Box<dyn LanguageAdapter>>) -> Self {
        Self { builtins }
    }

    pub fn capabilities(&self) -> CapabilitiesReport {
        CapabilitiesReport::current()
    }

    pub fn resolve_workspace(
        &self,
        explicit_root: Option<&Path>,
    ) -> Result<WorkspaceRoot, EngineError> {
        let cwd = std::env::current_dir()
            .map_err(|err| EngineError::new("cwd_unavailable", err.to_string(), None))?;
        discover_root(explicit_root, &cwd).map_err(|err| {
            EngineError::new(
                "invalid_root",
                err.to_string(),
                Some("Pass --root <dir> pointing to an existing project directory.".to_string()),
            )
        })
    }

    fn verify_workspace_integrity(ws: &WorkspaceRoot) -> Result<(), EngineError> {
        ws.verify_go_modules_unchanged().map_err(|err| {
            EngineError::new(
                "invalid_root",
                err,
                Some(
                    "Workspace root changed during execution; re-run against a stable directory."
                        .to_string(),
                ),
            )
        })
    }

    fn load_config(&self, ws: &WorkspaceRoot) -> Result<SiriusConfig, EngineError> {
        Self::verify_workspace_integrity(ws)?;
        SiriusConfig::load_or_default_for_workspace(ws).map_err(|err| {
            if err.contains("workspace root") || err.contains("identity changed") {
                EngineError::new(
                    "invalid_root",
                    err,
                    Some(
                        "Workspace root changed during execution; re-run against a stable directory."
                            .to_string(),
                    ),
                )
            } else {
                EngineError::new(
                    "invalid_config",
                    err,
                    Some("Fix .sirius.toml syntax or run `sirius profile init --force`.".to_string()),
                )
            }
        })
    }

    fn select_adapters<'a>(
        &'a self,
        ws: &WorkspaceRoot,
        config: &SiriusConfig,
        lang: Option<&Language>,
    ) -> Result<Vec<AdapterRef<'a>>, EngineError> {
        Self::verify_workspace_integrity(ws)?;
        let mut adapters: Vec<AdapterRef<'a>> = Vec::new();
        match lang {
            Some(target_lang) => {
                for b in &self.builtins {
                    if b.language() == *target_lang {
                        adapters.push(AdapterRef::Builtin(b.as_ref()));
                    }
                }
                if adapters.is_empty() {
                    for ext in discover_external_adapters_for_workspace(ws, config) {
                        if ext.language() == *target_lang {
                            adapters.push(AdapterRef::External(Box::new(ext)));
                        }
                    }
                }
                Self::verify_workspace_integrity(ws)?;
                if adapters.is_empty() {
                    let untrusted = untrusted_workspace_adapters(config);
                    let hint = if untrusted.iter().any(|l| l == target_lang.as_str()) {
                        format!(
                            "Workspace .sirius.toml registers [adapters.{}], which is skipped by default for security. Pass --trust-workspace-adapters (or SIRIUS_TRUST_WORKSPACE_ADAPTERS=1) or install sirius-adapter-{} on PATH.",
                            target_lang.as_str(),
                            target_lang.as_str()
                        )
                    } else {
                        format!(
                            "No adapter is installed for language '{}'. Built-in languages are rust and go; external adapters are discovered via sirius-adapter-{} on PATH or ~/.config/sirius/adapters.toml.",
                            target_lang.as_str(),
                            target_lang.as_str()
                        )
                    };
                    return Err(EngineError::new(
                        "adapter_unavailable",
                        format!(
                            "no available adapter for language '{}'",
                            target_lang.as_str()
                        ),
                        Some(hint),
                    ));
                }
            }
            None => {
                for b in &self.builtins {
                    adapters.push(AdapterRef::Builtin(b.as_ref()));
                }
                for (ext, active) in workspace_adapters(ws, config) {
                    if active {
                        adapters.push(AdapterRef::External(Box::new(ext)));
                    }
                }
                Self::verify_workspace_integrity(ws)?;
            }
        }
        Ok(adapters)
    }

    fn should_run_adapter(
        ws: &WorkspaceRoot,
        adapter_lang: &Language,
        explicit_lang: bool,
    ) -> bool {
        explicit_lang
            || ws.languages.contains(adapter_lang)
            || !matches!(adapter_lang, Language::Rust | Language::Go)
    }

    fn other_source_extensions_for(
        ext: &ExternalAdapter,
        all_adapters: &[AdapterRef<'_>],
    ) -> Vec<String> {
        let mut exts = vec![".rs".to_string(), ".go".to_string()];
        for candidate in all_adapters {
            if let AdapterRef::External(other) = candidate {
                if other.language_id != ext.language_id {
                    exts.extend(other.manifest.detect_extensions.iter().cloned());
                }
            }
        }
        exts
    }

    fn should_skip_external_for_file(
        ws: &WorkspaceRoot,
        adapter: &AdapterRef<'_>,
        explicit_lang: bool,
        rel_path: &str,
        trust_mode: bool,
        all_adapters: &[AdapterRef<'_>],
    ) -> bool {
        if explicit_lang {
            return false;
        }
        let AdapterRef::External(ext) = adapter else {
            return false;
        };
        let path = Path::new(rel_path);
        if !ws.has_rel_regular_file(path).unwrap_or(false) {
            return false;
        }
        if trust_mode {
            let other_exts = Self::other_source_extensions_for(ext, all_adapters);
            !ext.matches_trust_rel_file(path, &other_exts)
        } else {
            !ext.matches_rel_file(path)
        }
    }

    fn should_skip_external_for_scopes(
        ws: &WorkspaceRoot,
        adapter: &AdapterRef<'_>,
        explicit_lang: bool,
        scopes: &[String],
        trust_mode: bool,
        all_adapters: &[AdapterRef<'_>],
    ) -> bool {
        if explicit_lang || scopes.is_empty() {
            return false;
        }
        scopes.iter().all(|scope| {
            Self::should_skip_external_for_file(
                ws,
                adapter,
                explicit_lang,
                scope,
                trust_mode,
                all_adapters,
            )
        })
    }

    fn collect_all_symbols(
        &self,
        ws: &WorkspaceRoot,
        config: &SiriusConfig,
        opts: &SigsOptions,
        lang: Option<&Language>,
        collection: SymbolCollection<'_>,
    ) -> Result<CollectedSymbols, EngineError> {
        self.collect_all_symbols_for_scopes(ws, config, opts, &[], lang, collection)
    }

    fn collect_all_symbols_for_scopes(
        &self,
        ws: &WorkspaceRoot,
        config: &SiriusConfig,
        opts: &SigsOptions,
        scopes: &[String],
        lang: Option<&Language>,
        collection: SymbolCollection<'_>,
    ) -> Result<CollectedSymbols, EngineError> {
        let mut all = Vec::new();
        let mut warnings = Vec::new();
        let mut extensions = BTreeMap::new();
        let adapters = self.select_adapters(ws, config, lang)?;
        let explicit_lang = lang.is_some();
        for adapter in &adapters {
            let skip = match collection {
                SymbolCollection::Lookup { file: Some(file) } => {
                    Self::should_skip_external_for_file(
                        ws,
                        adapter,
                        explicit_lang,
                        file,
                        false,
                        &adapters,
                    )
                }
                _ => {
                    if !scopes.is_empty() {
                        Self::should_skip_external_for_scopes(
                            ws,
                            adapter,
                            explicit_lang,
                            scopes,
                            false,
                            &adapters,
                        )
                    } else if let Some(scope) = opts.scope.as_deref() {
                        Self::should_skip_external_for_file(
                            ws,
                            adapter,
                            explicit_lang,
                            scope,
                            false,
                            &adapters,
                        )
                    } else {
                        false
                    }
                }
            };
            if skip {
                continue;
            }
            if let AdapterRef::External(ext) = adapter {
                extensions.insert(ext.language(), ext.manifest.detect_extensions.clone());
            }
            Self::verify_workspace_integrity(ws)?;
            let adapter = adapter.as_adapter();
            let collected = match collection {
                SymbolCollection::Skeleton => adapter.collect_sigs(ws, opts),
                SymbolCollection::Lookup { file: Some(file) } => {
                    adapter.collect_lookup_symbols_at(ws, opts, file)
                }
                SymbolCollection::Lookup { file: None } => adapter.collect_lookup_symbols(ws, opts),
            }
            .map_err(|err| EngineError::new("sigs_failed", err, None))?;
            all.extend(collected.items);
            warnings.extend(collected.warnings);
        }
        Self::verify_workspace_integrity(ws)?;
        if !explicit_lang {
            merge_shared_headers(&mut all);
        }
        all.sort_by(|a, b| {
            a.visibility
                .cmp(&b.visibility)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
        });
        Ok(CollectedSymbols {
            items: all,
            warnings,
            extensions,
        })
    }

    fn resolve_qualified_lookup(
        &self,
        ws: &WorkspaceRoot,
        config: &SiriusConfig,
        opts: &SigsOptions,
        lang: Option<&Language>,
        query: &str,
    ) -> Result<Vec<SymbolEntry>, EngineError> {
        let mut targets = Vec::new();
        for adapter in self.select_adapters(ws, config, lang)? {
            Self::verify_workspace_integrity(ws)?;
            let adapter_lang = adapter.as_adapter().language();
            targets.extend(
                adapter
                    .as_adapter()
                    .resolve_qualified_lookup(ws, opts, query)
                    .map_err(|err| {
                        semantic_error(&adapter_lang, "symbol_resolution_failed", err)
                    })?,
            );
        }
        Self::verify_workspace_integrity(ws)?;
        Ok(targets)
    }

    fn apply_session<T: Serialize>(
        ws: &WorkspaceRoot,
        session: &SessionContext,
        query_key: &str,
        tool: &str,
        item_field: &str,
        key_fields: &[&str],
        report: T,
    ) -> SessionOutput<T> {
        if let Some(sid) = &session.session_id {
            if let Ok(full_val) = serde_json::to_value(&report) {
                let mut sess = SessionState::load_or_new(&ws.root, sid);
                let (out_val, kind) = sess.apply_query_delta(
                    query_key,
                    tool,
                    &full_val,
                    item_field,
                    key_fields,
                    session.fresh,
                );
                let _ = sess.save(&ws.root);
                if kind != DeltaKind::Full {
                    return SessionOutput {
                        report,
                        kind,
                        envelope: Some(out_val),
                        session_id: Some(sid.clone()),
                    };
                }
            }
        }
        SessionOutput {
            report,
            kind: DeltaKind::Full,
            envelope: None,
            session_id: session.session_id.clone(),
        }
    }

    pub fn doctor(&self, explicit_root: Option<&Path>) -> Result<DoctorReport, EngineError> {
        let mut ws = self.resolve_workspace(explicit_root)?;

        let mut checks = vec![
            DoctorCheck {
                id: "workspace_root".to_string(),
                status: CheckStatus::Pass,
                summary: "Workspace root resolved.".to_string(),
                provenance: Provenance::AstOnly,
                path: Some(ws.root.display().to_string()),
                version: None,
                hint: None,
            },
            DoctorCheck {
                id: "git_worktree".to_string(),
                status: if ws.git_root.is_some() {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Warn
                },
                summary: if ws.git_root.is_some() {
                    "Git worktree boundary detected.".to_string()
                } else {
                    "No .git boundary found; diff-scoped checks will be unavailable.".to_string()
                },
                provenance: Provenance::Advisory,
                path: ws.git_root.as_ref().map(|p| p.display().to_string()),
                version: None,
                hint: ws
                    .git_root
                    .is_none()
                    .then(|| "Initialize Git if you want `sirius trust --diff`.".to_string()),
            },
        ];

        let cfg_path = ws.root.join(".sirius.toml");
        let config = if ws
            .has_rel_regular_file(Path::new(".sirius.toml"))
            .unwrap_or(false)
        {
            match SiriusConfig::load_or_default_for_workspace(&ws) {
                Ok(cfg) => {
                    checks.push(DoctorCheck {
                        id: "sirius_config".to_string(),
                        status: CheckStatus::Pass,
                        summary: "Valid .sirius.toml dialect profile detected.".to_string(),
                        provenance: Provenance::AstOnly,
                        path: Some(cfg_path.display().to_string()),
                        version: None,
                        hint: None,
                    });
                    cfg
                }
                Err(err) => {
                    checks.push(DoctorCheck {
                        id: "sirius_config".to_string(),
                        status: CheckStatus::Fail,
                        summary: err,
                        provenance: Provenance::AstOnly,
                        path: Some(cfg_path.display().to_string()),
                        version: None,
                        hint: Some(
                            "Fix .sirius.toml syntax or regenerate with `sirius profile init --force`."
                                .to_string(),
                        ),
                    });
                    SiriusConfig::default()
                }
            }
        } else {
            SiriusConfig::default()
        };

        for builtin in &self.builtins {
            checks.extend(builtin.doctor_checks(&ws));
        }
        for (ext, active) in workspace_adapters(&ws, &config) {
            checks.extend(ext.doctor_checks_for_workspace(&ws, active));
            if active && !ws.languages.contains(&ext.language()) {
                ws.languages.push(ext.language());
            }
        }
        Self::verify_workspace_integrity(&ws)?;
        for skipped_lang in untrusted_workspace_adapters(&config) {
            checks.push(DoctorCheck {
                id: format!("external_adapter_untrusted_{skipped_lang}"),
                status: CheckStatus::Warn,
                summary: format!(
                    "Workspace .sirius.toml registers [adapters.{skipped_lang}], skipped because workspace executables are untrusted by default."
                ),
                provenance: Provenance::Advisory,
                path: Some(cfg_path.display().to_string()),
                version: None,
                hint: Some(format!(
                    "Pass --trust-workspace-adapters (or SIRIUS_TRUST_WORKSPACE_ADAPTERS=1) only on trusted repos, or install sirius-adapter-{skipped_lang} on PATH."
                )),
            });
        }

        let passed = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Pass)
            .count();
        let warnings = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Warn)
            .count();
        let failures = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Fail)
            .count();

        let next_actions: Vec<String> = checks
            .iter()
            .filter(|c| c.status != CheckStatus::Pass)
            .filter_map(|c| c.hint.clone())
            .collect();

        let status = if failures > 0 {
            "failed"
        } else if warnings > 0 {
            "ready_with_warnings"
        } else {
            "ready"
        };

        Ok(DoctorReport {
            ok: failures == 0,
            contract: PROTOCOL_VERSION.to_string(),
            version: TOOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            git_worktree: ws.git_root.is_some(),
            languages: ws.languages,
            status: status.to_string(),
            counts: DoctorCounts {
                passed,
                warnings,
                failures,
            },
            checks,
            next_actions,
            mutation_policy:
                "Doctor does not modify workspace source files, install tools, or run project builds (it may lazily compile Sirius's own embedded sirius-go-helper into the user cache when Go is present and no prebuilt helper is found)."
                    .to_string(),
        })
    }

    pub fn sigs(
        &self,
        explicit_root: Option<&Path>,
        req: SigsRequest,
        session: &SessionContext,
    ) -> Result<SessionOutput<SigsReport>, EngineError> {
        let ws = self.resolve_workspace(explicit_root)?;
        let config = self.load_config(&ws)?;

        let scopes = confine_scopes(&ws, &merge_scopes(req.scope, &req.scopes))?;
        let single_scope = if scopes.len() == 1 {
            Some(scopes[0].clone())
        } else {
            None
        };
        let display_scope = if scopes.is_empty() {
            None
        } else {
            Some(scopes.join(","))
        };

        let opts = SigsOptions {
            scope: single_scope,
            include_tests: req.include_tests,
        };
        let collected = self.collect_all_symbols_for_scopes(
            &ws,
            &config,
            &opts,
            &scopes,
            req.lang.as_ref(),
            SymbolCollection::Skeleton,
        )?;
        let mut symbols = collected.items;
        let warnings = collected.warnings;
        let incomplete = !warnings.is_empty();
        if !scopes.is_empty() {
            symbols.retain(|s| path_matches_scopes(&s.file, &scopes));
        }

        for sym in &mut symbols {
            sym.members.clear();
        }

        let total_symbols = symbols.len();
        let mut preview_languages = Vec::new();
        let mut preview_provenance = Vec::new();
        for sym in &symbols {
            if !preview_languages.contains(&sym.language) {
                preview_languages.push(sym.language.clone());
            }
            if !preview_provenance.contains(&sym.provenance) {
                preview_provenance.push(sym.provenance);
            }
        }

        let mut report = SigsReport {
            ok: true,
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            scope: display_scope,
            languages: preview_languages,
            provenance: preview_provenance,
            used_tokens: 0,
            budget_tokens: req.budget,
            total_symbols,
            shown_symbols: 0,
            symbols: Vec::new(),
            files: req.compact.then(Vec::new),
            omissions: Vec::new(),
            incomplete,
            warnings,
        };
        let envelope_tokens = estimate_json_tokens(&report);

        let packed = if req.compact {
            let mut prev_file: Option<String> = None;
            let indexed_costs: Vec<(SymbolEntry, usize)> = symbols
                .into_iter()
                .map(|sym| {
                    let entry = format_compact_sig_entry(&sym);
                    let entry_tokens = estimate_json_tokens(&entry).saturating_add(1);
                    let header_tokens = if prev_file.as_deref() == Some(sym.file.as_str()) {
                        0
                    } else {
                        prev_file = Some(sym.file.clone());
                        estimate_tokens(&format!(
                            r#"{{"file":"{}","language":"{}","entries":[]}},"#,
                            sym.file,
                            sym.language.as_str()
                        ))
                    };
                    (sym, entry_tokens.saturating_add(header_tokens))
                })
                .collect();
            let packed_pairs = pack_within_total_budget(
                indexed_costs,
                req.budget,
                envelope_tokens,
                |(_, cost)| *cost,
                |(sym, _)| format!("{} ({}:{})", sym.qualified_name, sym.file, sym.line),
                |(sym, _)| format!("sirius explain {}", sym.qualified_name),
            );
            crate::protocol::BudgetedPack {
                items: packed_pairs.items.into_iter().map(|(s, _)| s).collect(),
                used_tokens: packed_pairs.used_tokens,
                budget_tokens: packed_pairs.budget_tokens,
                omissions: packed_pairs.omissions,
            }
        } else {
            pack_within_total_budget(
                symbols,
                req.budget,
                envelope_tokens,
                |sym| {
                    serde_json::to_string(sym)
                        .map(|s| estimate_tokens(&s))
                        .unwrap_or(24)
                },
                |sym| format!("{} ({}:{})", sym.qualified_name, sym.file, sym.line),
                |sym| format!("sirius explain {}", sym.qualified_name),
            )
        };

        let mut languages = Vec::new();
        let mut provenance = Vec::new();
        for sym in &packed.items {
            if !languages.contains(&sym.language) {
                languages.push(sym.language.clone());
            }
            if !provenance.contains(&sym.provenance) {
                provenance.push(sym.provenance);
            }
        }

        report.languages = languages;
        report.provenance = provenance;
        report.used_tokens = packed.used_tokens;
        report.budget_tokens = packed.budget_tokens;
        report.shown_symbols = packed.items.len();
        report.omissions = packed.omissions;
        if req.compact {
            report.files = Some(group_compact_sigs(packed.items));
        } else {
            report.symbols = packed.items;
        }

        let (delta_field, delta_keys): (&str, &[&str]) = if req.compact {
            ("files", &["file"])
        } else {
            ("symbols", &["id"])
        };
        let query_key = format!(
            "sigs:{:?}:{:?}:{}:{}:{}",
            report.scope, req.lang, req.include_tests, req.budget, req.compact
        );
        Ok(Self::apply_session(
            &ws,
            session,
            &query_key,
            "sigs",
            delta_field,
            delta_keys,
            report,
        ))
    }

    pub fn explain(
        &self,
        explicit_root: Option<&Path>,
        req: ExplainRequest,
        session: &SessionContext,
    ) -> Result<SessionOutput<ExplainReport>, EngineError> {
        let ws = self.resolve_workspace(explicit_root)?;
        let config = self.load_config(&ws)?;

        let opts = SigsOptions {
            scope: None,
            include_tests: req.include_tests,
        };
        let file = source_anchor(&req.query).map(|(file, _)| file);
        let collected = self
            .collect_all_symbols(
                &ws,
                &config,
                &opts,
                req.lang.as_ref(),
                SymbolCollection::Lookup { file },
            )
            .map_err(|e| {
                if e.code == "sigs_failed" {
                    EngineError::new("explain_failed", e.message, e.hint)
                } else {
                    e
                }
            })?;
        let all = collected.items;
        let warnings = collected.warnings;
        let incomplete = !warnings.is_empty();

        let enriched = if req.with_impact {
            let symbol = select_lookup_symbol(&all, &req.query, || {
                self.resolve_qualified_lookup(&ws, &config, &opts, req.lang.as_ref(), &req.query)
            })?;
            let file_sha256 = ws
                .read_rel_file_to_string(Path::new(&symbol.file))
                .ok()
                .flatten()
                .map(|content| bytes_short_sha256(content.as_bytes()));
            vec![ExplainMatch {
                symbol,
                direct_reference_count: 0,
                reference_provenance: Provenance::AstOnly,
                reference_count_kind: Some("semantic_references".to_string()),
                file_sha256,
            }]
        } else {
            attach_adapter_reference_counts(
                &ws,
                match_symbols(&all, &req.query),
                &collected.extensions,
            )
        };
        let total_matches = enriched.len();
        Self::verify_workspace_integrity(&ws)?;

        let mut report = ExplainReport {
            ok: true,
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            query: req.query,
            total_matches,
            shown_matches: 0,
            used_tokens: 0,
            budget_tokens: req.budget,
            matches: Vec::new(),
            impact: None,
            omissions: Vec::new(),
            incomplete,
            warnings,
            scope_note: Some(
                "workspace_declarations_only: searches parsed workspace source declarations; external dependencies, re-export aliases, macro-defined, and compiler-generated symbols may not appear"
                    .to_string(),
            ),
        };
        let envelope_tokens = estimate_json_tokens(&report);

        let match_budget = if req.with_impact {
            (req.budget / 2).max(200).min(req.budget)
        } else {
            req.budget
        };
        let mut packed = pack_within_total_budget(
            enriched,
            match_budget,
            envelope_tokens,
            |m| {
                serde_json::to_string(m)
                    .map(|s| estimate_tokens(&s))
                    .unwrap_or(32)
            },
            |m| {
                format!(
                    "{} ({}:{})",
                    m.symbol.qualified_name, m.symbol.file, m.symbol.line
                )
            },
            |m| format!("sirius explain {}", m.symbol.id),
        );

        let mut used_tokens = packed.used_tokens;
        let mut omissions = packed.omissions;
        let mut impact = None;

        if req.with_impact {
            if let Some(top) = packed.items.first_mut() {
                let adapters = self.select_adapters(&ws, &config, Some(&top.symbol.language))?;
                let Some(adapter) = adapters.into_iter().next() else {
                    return Err(EngineError::new(
                        "adapter_unavailable",
                        format!(
                            "no adapter available for language '{}'",
                            top.symbol.language.as_str()
                        ),
                        None,
                    ));
                };
                let res = adapter
                    .as_adapter()
                    .analyze_impact(&ws, &top.symbol, req.strict_provenance)
                    .map_err(|err| semantic_error(&top.symbol.language, "impact_failed", err))?;
                Self::verify_workspace_integrity(&ws)?;

                let total_references = res.references.len();
                top.direct_reference_count = total_references;
                top.reference_provenance = res.provenance;
                top.reference_count_kind = Some(
                    match res.provenance {
                        Provenance::CompilerVerified | Provenance::LspResolved => {
                            "semantic_references"
                        }
                        _ => "lexical_name_occurrences",
                    }
                    .to_string(),
                );

                let mut affected_files_set = BTreeSet::new();
                let mut affected_tests_set = BTreeSet::new();
                for r in &res.references {
                    affected_files_set.insert(r.file.clone());
                    if r.is_test {
                        let label = match &r.enclosing_symbol {
                            Some(fn_name) => format!("{}::{}", r.file, fn_name),
                            None => format!("{}:{}", r.file, r.line),
                        };
                        affected_tests_set.insert(label);
                    }
                }

                let mut impact_skeleton = ExplainImpact {
                    provenance: res.provenance,
                    cold_start_ms: res.cold_start_ms,
                    total_references,
                    affected_files: affected_files_set.into_iter().collect(),
                    affected_tests: affected_tests_set.into_iter().collect(),
                    references: Vec::new(),
                    warnings: res.warnings,
                };
                let impact_meta_tokens = estimate_json_tokens(&impact_skeleton);
                let base_tokens = used_tokens.saturating_add(impact_meta_tokens);
                let impact_packed = pack_within_total_budget(
                    res.references,
                    req.budget,
                    base_tokens,
                    |r| {
                        serde_json::to_string(r)
                            .map(|s| estimate_tokens(&s))
                            .unwrap_or(28)
                    },
                    |r| format!("{}:{}", r.file, r.line),
                    |r| format!("inspect {}:{}", r.file, r.line),
                );
                used_tokens = impact_packed.used_tokens;
                omissions.extend(impact_packed.omissions);
                impact_skeleton.references = impact_packed.items;
                impact = Some(impact_skeleton);
            }
        }

        report.shown_matches = packed.items.len();
        report.used_tokens = used_tokens;
        report.matches = packed.items;
        report.impact = impact;
        report.omissions = omissions;

        let query_key = format!(
            "explain:{}:{:?}:{}:{}:{}",
            report.query, req.lang, req.include_tests, req.with_impact, req.budget
        );
        Ok(Self::apply_session(
            &ws,
            session,
            &query_key,
            "explain",
            "matches",
            &["id"],
            report,
        ))
    }

    pub fn check(
        &self,
        explicit_root: Option<&Path>,
        req: CheckRequest,
        session: &SessionContext,
    ) -> Result<CheckReport, EngineError> {
        validate_package_selection("check", req.package_only, &req.scopes, &req.packages)?;
        let ws = self.resolve_workspace(explicit_root)?;
        let req_scopes = confine_scopes(&ws, &req.scopes)?;
        if let Some(since) = req.since.as_deref() {
            crate::policy::validate_snapshot_id(since, crate::policy::SnapshotKind::Check)
                .map_err(|err| {
                    EngineError::new(
                        "invalid_snapshot_id",
                        err,
                        Some(
                            "Use a snapshot_id returned by an earlier `sirius check` (e.g. SNAP-clean or SNAP-<12 hex>)."
                                .into(),
                        ),
                    )
                })?;
        }
        let config = self.load_config(&ws)?;
        let adapters = self.select_adapters(&ws, &config, req.lang.as_ref())?;

        let start = Instant::now();
        let check_opts = CheckOptions {
            offline: req.offline,
            scopes: req_scopes.clone(),
            package_only: req.package_only,
            packages: req.packages.clone(),
        };
        let mut all_diagnostics = Vec::new();
        let mut invocation_errors = Vec::new();
        let mut selected_targets = Vec::new();
        let mut warnings = Vec::new();
        let mut raw_log = String::new();
        let mut checked_languages = Vec::new();

        for adapter in adapters {
            let adapter_lang = adapter.as_adapter().language();
            if !Self::should_run_adapter(&ws, &adapter_lang, req.lang.is_some()) {
                continue;
            }
            if !adapter.supports_op("check") {
                if req.lang.is_some() {
                    return Err(unsupported_operation_error(&adapter_lang, "check"));
                }
                continue;
            }
            checked_languages.push(adapter_lang);
            let out = adapter
                .as_adapter()
                .run_check(&ws, &check_opts)
                .map_err(|err| EngineError::new("check_failed", err, None))?;
            all_diagnostics.extend(out.diagnostics);
            invocation_errors.extend(out.invocation_errors);
            selected_targets.extend(out.selected_targets);
            warnings.extend(out.warnings);
            raw_log.push_str(&out.raw_log);
        }

        if !req_scopes.is_empty() {
            all_diagnostics.retain(|d| match d.file.as_deref() {
                Some(f) => path_matches_scopes(f, &req_scopes),
                None => d
                    .code
                    .as_deref()
                    .is_some_and(|c| c.ends_with("_invocation_error")),
            });
        }

        all_diagnostics.sort_by(|a, b| {
            a.severity
                .cmp(&b.severity)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.fingerprint.cmp(&b.fingerprint))
        });

        let error_count = all_diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .count();
        let warning_count = all_diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning)
            .count();

        let mut extra_parts = Vec::new();
        if req.package_only {
            extra_parts.push("package_only=true".to_string());
        }
        if !req.packages.is_empty() {
            let mut pkgs: Vec<String> = req
                .packages
                .iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            pkgs.sort();
            pkgs.dedup();
            if !pkgs.is_empty() {
                extra_parts.push(format!("packages={}", pkgs.join(",")));
            }
        }
        let extra_str = extra_parts.join(";");
        let extra_opt = (!extra_str.is_empty()).then_some(extra_str.as_str());
        let ctx_key = verification_context_key(req.lang.as_ref(), &req_scopes, extra_opt);
        let ctx_opt = (!ctx_key.is_empty()).then_some(ctx_key.as_str());
        let snapshot_id = compute_snapshot_id_with_context(&all_diagnostics, ctx_opt);
        let artifact_ref = save_check_artifact_and_snapshot_for_workspace(
            &ws,
            &snapshot_id,
            ctx_opt,
            &all_diagnostics,
            &raw_log,
        )
        .map_err(|err| EngineError::new("artifact_write_failed", err, None))?;

        let auto_session = if req.since.is_none() && !session.fresh {
            session.session_id.as_deref()
        } else {
            None
        };

        let (delta, display_candidates) = if let Some(since_id) = req.since {
            match compute_snapshot_delta_for_workspace(&ws, &since_id, ctx_opt, &all_diagnostics) {
                Ok((d, new_only)) => (Some(d), new_only),
                Err(err) => {
                    let code = if err.starts_with("invalid_snapshot_id:") {
                        "invalid_snapshot_id"
                    } else if err.starts_with("reset_required:") {
                        "reset_required"
                    } else {
                        "snapshot_error"
                    };
                    return Err(EngineError::new(
                        code,
                        err,
                        Some(
                            "Run `sirius check` without --since to establish a fresh snapshot."
                                .into(),
                        ),
                    ));
                }
            }
        } else if let Some(sid) = auto_session {
            let sess = SessionState::load_or_new(&ws.root, sid);
            if let Some(prev_id) = sess.get_check_baseline(&ctx_key) {
                match compute_snapshot_delta_for_workspace(&ws, prev_id, ctx_opt, &all_diagnostics)
                {
                    Ok((d, new_only)) => (Some(d), new_only),
                    Err(_) => (None, all_diagnostics),
                }
            } else {
                (None, all_diagnostics)
            }
        } else {
            (None, all_diagnostics)
        };

        if let Some(sid) = &session.session_id {
            let mut sess = SessionState::load_or_new(&ws.root, sid);
            sess.set_check_baseline(ctx_key, snapshot_id.clone());
            let _ = sess.save(&ws.root);
        }

        let targeted_check = req.package_only || !req.packages.is_empty();
        let (status, ok) = if !invocation_errors.is_empty() {
            ("invocation_failed", false)
        } else if checked_languages.is_empty() || (targeted_check && selected_targets.is_empty()) {
            if targeted_check && selected_targets.is_empty() && warnings.is_empty() {
                warnings.push(
                    "targeted package check (--package-only / --package) matched zero packages"
                        .to_string(),
                );
            }
            ("no_targets", false)
        } else if error_count > 0 {
            ("failed", false)
        } else {
            ("passed", true)
        };

        let mut report = CheckReport {
            ok,
            status: status.to_string(),
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            languages: checked_languages,
            duration_ms: start.elapsed().as_millis() as u64,
            snapshot_id,
            error_count,
            warning_count,
            shown_diagnostics: 0,
            used_tokens: 0,
            budget_tokens: req.budget,
            delta,
            selected_targets,
            warnings,
            invocation_errors,
            diagnostics: Vec::new(),
            attached_signatures: Vec::new(),
            omissions: Vec::new(),
            artifact_ref,
        };
        let envelope_tokens = estimate_json_tokens(&report);
        let content_budget = req.budget.saturating_sub(envelope_tokens);
        let sig_budget = if display_candidates.is_empty() {
            0
        } else {
            (content_budget * 3) / 10
        };
        let diag_total_budget = req.budget.saturating_sub(sig_budget);
        let artifact_hint = report.artifact_ref.clone();

        let packed = pack_within_total_budget(
            display_candidates,
            diag_total_budget,
            envelope_tokens,
            |d| {
                serde_json::to_string(d)
                    .map(|s| estimate_tokens(&s))
                    .unwrap_or(28)
            },
            |d| {
                format!(
                    "{:?} {}:{} {}",
                    d.severity,
                    d.file.as_deref().unwrap_or("<unknown>"),
                    d.line.unwrap_or(0),
                    d.code.as_deref().unwrap_or("")
                )
            },
            |_| format!("read {artifact_hint}"),
        );

        let attached_signatures = if !packed.items.is_empty() && sig_budget > 0 {
            let symbols = self
                .collect_all_symbols(
                    &ws,
                    &config,
                    &SigsOptions {
                        scope: None,
                        include_tests: true,
                    },
                    req.lang.as_ref(),
                    SymbolCollection::Skeleton,
                )
                .map(|c| c.items)
                .unwrap_or_default();
            attach_relevant_signatures(&packed.items, &symbols, sig_budget)
        } else {
            Vec::new()
        };

        let attached_tokens: usize = attached_signatures
            .iter()
            .map(|s| {
                serde_json::to_string(s)
                    .map(|j| estimate_tokens(&j))
                    .unwrap_or(24)
            })
            .sum();

        report.shown_diagnostics = packed.items.len();
        report.used_tokens = packed.used_tokens.saturating_add(attached_tokens);
        report.diagnostics = packed.items;
        report.attached_signatures = attached_signatures;
        report.omissions = packed.omissions;
        Ok(report)
    }

    pub fn trust(
        &self,
        explicit_root: Option<&Path>,
        req: TrustRequest,
        session: &SessionContext,
    ) -> Result<(SessionOutput<TrustReport>, u64), EngineError> {
        let ws = self.resolve_workspace(explicit_root)?;
        let config = self.load_config(&ws)?;

        let scopes = confine_scopes(&ws, &merge_scopes(req.scope, &req.scopes))?;
        let single_scope = if scopes.len() == 1 {
            Some(scopes[0].clone())
        } else {
            None
        };

        let adapters = self.select_adapters(&ws, &config, req.lang.as_ref())?;
        let extra_extensions = collect_adapter_extensions(&adapters);

        let start = Instant::now();
        let diff_summary = if req.diff_only {
            Some(
                git_diff_summary_since_for_workspace_with_extensions(
                    &ws,
                    req.base.as_deref(),
                    &extra_extensions,
                )
                .map_err(|err| {
                    EngineError::new(
                        "git_diff_unavailable",
                        err,
                        Some(
                            "Run inside a Git worktree with at least one commit, or omit --diff."
                                .into(),
                        ),
                    )
                })?,
            )
        } else {
            None
        };

        let extra_files: Vec<String> = diff_summary
            .as_ref()
            .map(|d| {
                d.added_lines
                    .keys()
                    .filter(|p| scopes.is_empty() || path_matches_scopes(p, &scopes))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let opts = TrustOptions {
            scope: single_scope,
            include_tests: req.include_tests,
            extra_files,
            scan_vendor: req.scan_vendor,
        };

        let mut findings = Vec::new();
        let mut warnings = Vec::new();
        let mut skipped_symlinks = 0usize;
        let mut excluded_dirs_with_sources = 0usize;
        let mut changed_unscanned_set = BTreeSet::new();
        let mut checked_languages = Vec::new();
        let mut coverage_gaps = Vec::new();
        for adapter in &adapters {
            let adapter_lang = adapter.as_adapter().language();
            if !Self::should_run_adapter(&ws, &adapter_lang, req.lang.is_some()) {
                continue;
            }
            if Self::should_skip_external_for_scopes(
                &ws,
                adapter,
                req.lang.is_some(),
                &scopes,
                true,
                &adapters,
            ) && (opts.extra_files.is_empty()
                || Self::should_skip_external_for_scopes(
                    &ws,
                    adapter,
                    req.lang.is_some(),
                    &opts.extra_files,
                    true,
                    &adapters,
                ))
            {
                continue;
            }
            if !adapter.supports_op("trust") {
                if req.lang.is_some() {
                    return Err(unsupported_operation_error(&adapter_lang, "trust"));
                }
                // Partial coverage is reported, not failed, matching `--diff` coverage.
                coverage_gaps.push(format!("{}: trust", adapter_lang.as_str()));
                continue;
            }
            checked_languages.push(adapter_lang);
            Self::verify_workspace_integrity(&ws)?;
            let collected = adapter
                .as_adapter()
                .collect_trust(&ws, &opts)
                .map_err(|err| EngineError::new("trust_failed", err, None))?;
            findings.extend(collected.items);
            warnings.extend(collected.warnings);
            skipped_symlinks += collected.skipped_symlinks;
            excluded_dirs_with_sources += collected.excluded_dirs_with_sources;
            for f in collected.changed_unscanned_files {
                changed_unscanned_set.insert(f);
            }
        }
        Self::verify_workspace_integrity(&ws)?;
        if !scopes.is_empty() {
            findings.retain(|f| path_matches_scopes(&f.file, &scopes));
        }

        let mut added_count = 0usize;
        let mut existing_count = 0usize;
        let mut diff_coverage = None;

        if let Some(diff_summary) = diff_summary {
            diff_coverage = Some(compute_diff_language_coverage(
                &diff_summary,
                &scopes,
                &checked_languages,
                &adapters,
            ));
            if let Some(w) = diff_coverage.as_ref().and_then(zero_coverage_warning) {
                warnings.push(w);
            }
            let default_lang = checked_languages.first().cloned().unwrap_or(Language::Rust);
            collect_diff_unscanned_hazards(
                &ws,
                &diff_summary,
                &scopes,
                &default_lang,
                &mut findings,
                &mut warnings,
                &mut skipped_symlinks,
            );

            for f in &mut findings {
                let is_added = diff_summary
                    .added_lines
                    .get(&f.file)
                    .map(|lines| lines.contains(&f.line))
                    .unwrap_or(false);
                if is_added {
                    f.diff_scope = DiffScope::Added;
                    added_count += 1;
                } else {
                    f.diff_scope = DiffScope::Existing;
                    existing_count += 1;
                }
            }
            findings.retain(|f| f.diff_scope == DiffScope::Added);
        } else {
            existing_count = findings.len();
        }

        findings.sort_by(|a, b| {
            a.category
                .cmp(&b.category)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
        });

        let mut by_category: BTreeMap<String, usize> = BTreeMap::new();
        for f in &findings {
            *by_category
                .entry(f.category.as_str().to_string())
                .or_insert(0) += 1;
        }

        coverage_gaps.sort();
        if !req.diff_only && checked_languages.is_empty() && !coverage_gaps.is_empty() {
            // Nothing present could be hazard-scanned: an empty ledger here is not a clean pass.
            warnings.push(format!(
                "no hazard scan ran: {} adapter(s) present do not provide trust",
                coverage_gaps.len()
            ));
        }
        let incomplete = !warnings.is_empty();
        let changed_unscanned_files: Vec<String> = changed_unscanned_set.into_iter().collect();
        let gate_failed = req.fail_on_hazards
            && (incomplete
                || if req.diff_only {
                    added_count > 0
                } else {
                    added_count > 0 || existing_count > 0
                });
        let mut report = TrustReport {
            ok: !gate_failed,
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            languages: checked_languages,
            diff_only: req.diff_only,
            added_count,
            existing_count,
            by_category,
            shown_findings: 0,
            used_tokens: 0,
            budget_tokens: req.budget,
            findings: Vec::new(),
            omissions: Vec::new(),
            diff_coverage,
            incomplete,
            skipped_symlinks,
            excluded_dirs_with_sources,
            changed_unscanned_files,
            coverage_gaps,
            warnings,
            advisory_note:
                "Trust findings are advisory authority/hazard signals for human review, not a formal safety proof."
                    .to_string(),
        };
        let envelope_tokens = estimate_json_tokens(&report);

        let packed = pack_within_total_budget(
            findings,
            req.budget,
            envelope_tokens,
            |f| {
                serde_json::to_string(f)
                    .map(|s| estimate_tokens(&s))
                    .unwrap_or(28)
            },
            |f| format!("{} {}:{}", f.category.as_str(), f.file, f.line),
            |f| format!("sirius trust {}", f.file),
        );
        report.shown_findings = packed.items.len();
        report.used_tokens = packed.used_tokens;
        report.budget_tokens = packed.budget_tokens;
        report.findings = packed.items;
        report.omissions = packed.omissions;

        let duration_ms = start.elapsed().as_millis() as u64;
        let query_key = format!(
            "trust:{:?}:{}:{:?}:{:?}:{}:{}:{}:{}",
            opts.scope,
            req.diff_only,
            req.base,
            req.lang,
            req.include_tests,
            req.scan_vendor,
            req.fail_on_hazards,
            req.budget
        );
        let out = Self::apply_session(
            &ws,
            session,
            &query_key,
            "trust",
            "findings",
            &["category", "file", "line"],
            report,
        );
        Ok((out, duration_ms))
    }

    pub fn impact(
        &self,
        explicit_root: Option<&Path>,
        req: ImpactRequest,
        session: &SessionContext,
    ) -> Result<SessionOutput<ImpactReport>, EngineError> {
        let ws = self.resolve_workspace(explicit_root)?;
        let config = self.load_config(&ws)?;

        let opts = SigsOptions {
            scope: None,
            include_tests: false,
        };
        let all_syms = self
            .collect_all_symbols(
                &ws,
                &config,
                &opts,
                req.lang.as_ref(),
                SymbolCollection::Lookup {
                    file: source_anchor(&req.query).map(|(file, _)| file),
                },
            )
            .map_err(|e| {
                if e.code == "sigs_failed" {
                    EngineError::new("impact_symbol_lookup_failed", e.message, e.hint)
                } else {
                    e
                }
            })?
            .items;

        let target = select_lookup_symbol(&all_syms, &req.query, || {
            self.resolve_qualified_lookup(&ws, &config, &opts, req.lang.as_ref(), &req.query)
        })?;

        let adapters = self.select_adapters(&ws, &config, Some(&target.language))?;
        let Some(adapter) = adapters.into_iter().next() else {
            return Err(EngineError::new(
                "adapter_unavailable",
                format!(
                    "no adapter available for language '{}'",
                    target.language.as_str()
                ),
                None,
            ));
        };

        let res = adapter
            .as_adapter()
            .analyze_impact(&ws, &target, req.strict_provenance)
            .map_err(|err| semantic_error(&target.language, "impact_failed", err))?;

        let total_references = res.references.len();
        let mut affected_files_set = BTreeSet::new();
        let mut affected_tests_set = BTreeSet::new();
        for r in &res.references {
            affected_files_set.insert(r.file.clone());
            if r.is_test {
                let label = match &r.enclosing_symbol {
                    Some(fn_name) => format!("{}::{}", r.file, fn_name),
                    None => format!("{}:{}", r.file, r.line),
                };
                affected_tests_set.insert(label);
            }
        }

        Self::verify_workspace_integrity(&ws)?;
        let file_sha256 = ws
            .read_rel_file_to_string(Path::new(&target.file))
            .ok()
            .flatten()
            .map(|content| bytes_short_sha256(content.as_bytes()));

        let mut report = ImpactReport {
            ok: true,
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            query: req.query,
            target: Some(target),
            file_sha256,
            provenance: res.provenance,
            cold_start_ms: res.cold_start_ms,
            total_references,
            affected_file_count: req.compact.then_some(affected_files_set.len()),
            affected_test_count: req.compact.then_some(affected_tests_set.len()),
            affected_files: if req.compact {
                Vec::new()
            } else {
                affected_files_set.into_iter().collect()
            },
            affected_tests: if req.compact {
                Vec::new()
            } else {
                affected_tests_set.into_iter().collect()
            },
            shown_references: 0,
            used_tokens: 0,
            budget_tokens: req.budget,
            references: Vec::new(),
            reference_groups: None,
            omissions: Vec::new(),
            warnings: res.warnings,
        };
        let envelope_tokens = estimate_json_tokens(&report);
        if req.compact {
            let packed = pack_within_total_budget(
                group_impact_references(res.references),
                req.budget,
                envelope_tokens,
                |group| estimate_tokens(&serde_json::to_string(group).unwrap_or_default()),
                |group| {
                    format!(
                        "{}:{} ({} references)",
                        group.context.file,
                        group.positions[0][0],
                        group.positions.len()
                    )
                },
                |group| format!("inspect {}:{}", group.context.file, group.positions[0][0]),
            );
            report.shown_references = packed.items.iter().map(|group| group.positions.len()).sum();
            report.used_tokens = packed.used_tokens;
            report.reference_groups = Some(packed.items);
            report.omissions = packed.omissions;
        } else {
            let packed = pack_within_total_budget(
                res.references,
                req.budget,
                envelope_tokens,
                |r| {
                    serde_json::to_string(r)
                        .map(|s| estimate_tokens(&s))
                        .unwrap_or(28)
                },
                |r| format!("{}:{}", r.file, r.line),
                |r| format!("inspect {}:{}", r.file, r.line),
            );
            report.shown_references = packed.items.len();
            report.used_tokens = packed.used_tokens;
            report.references = packed.items;
            report.omissions = packed.omissions;
        }

        let (field, keys): (&str, &[&str]) = if req.compact {
            (
                "reference_groups",
                &[
                    "file",
                    "enclosing_symbol",
                    "declaration",
                    "is_test",
                    "provenance",
                ],
            )
        } else {
            ("references", &["file", "line", "column"])
        };
        let query_key = format!(
            "impact:{}:{:?}:{}:{}",
            report.query, req.lang, req.budget, field
        );
        Ok(Self::apply_session(
            &ws, session, &query_key, "impact", field, keys, report,
        ))
    }

    pub fn holes(
        &self,
        explicit_root: Option<&Path>,
        req: HolesRequest,
        session: &SessionContext,
    ) -> Result<SessionOutput<HolesReport>, EngineError> {
        let ws = self.resolve_workspace(explicit_root)?;
        let config = self.load_config(&ws)?;

        let scopes = confine_scopes(&ws, &merge_scopes(req.scope, &req.scopes))?;
        let single_scope = if scopes.len() == 1 {
            Some(scopes[0].clone())
        } else {
            None
        };

        let opts = HolesOptions {
            scope: single_scope,
            include_tests: req.include_tests,
        };
        let adapters = self.select_adapters(&ws, &config, req.lang.as_ref())?;
        let mut holes = Vec::new();
        let mut warnings = Vec::new();
        for adapter in &adapters {
            let adapter_lang = adapter.as_adapter().language();
            if !Self::should_run_adapter(&ws, &adapter_lang, req.lang.is_some()) {
                continue;
            }
            if Self::should_skip_external_for_scopes(
                &ws,
                adapter,
                req.lang.is_some(),
                &scopes,
                false,
                &adapters,
            ) {
                continue;
            }
            if !adapter.supports_op("holes") {
                if req.lang.is_some() {
                    return Err(unsupported_operation_error(&adapter_lang, "holes"));
                }
                warnings.push(format!(
                    "{} adapter does not provide holes",
                    adapter_lang.as_str()
                ));
                continue;
            }
            Self::verify_workspace_integrity(&ws)?;
            let collected = adapter
                .as_adapter()
                .collect_holes(&ws, &opts)
                .map_err(|err| EngineError::new("holes_failed", err, None))?;
            holes.extend(collected.items);
            warnings.extend(collected.warnings);
        }
        Self::verify_workspace_integrity(&ws)?;
        if !scopes.is_empty() {
            holes.retain(|h| path_matches_scopes(&h.file, &scopes));
        }
        holes.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));

        let total_holes = holes.len();
        let incomplete = !warnings.is_empty();
        let mut report = HolesReport {
            ok: true,
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            total_holes,
            shown_holes: 0,
            used_tokens: 0,
            budget_tokens: req.budget,
            holes: Vec::new(),
            omissions: Vec::new(),
            incomplete,
            warnings,
        };
        let envelope_tokens = estimate_json_tokens(&report);
        let packed = pack_within_total_budget(
            holes,
            req.budget,
            envelope_tokens,
            |h| {
                serde_json::to_string(h)
                    .map(|s| estimate_tokens(&s))
                    .unwrap_or(28)
            },
            |h| format!("{}:{} ({})", h.file, h.line, h.kind),
            |h| format!("sirius holes {}", h.file),
        );
        report.shown_holes = packed.items.len();
        report.used_tokens = packed.used_tokens;
        report.budget_tokens = packed.budget_tokens;
        report.holes = packed.items;
        report.omissions = packed.omissions;

        let query_key = format!(
            "holes:{:?}:{:?}:{}:{}",
            opts.scope, req.lang, req.include_tests, req.budget
        );
        Ok(Self::apply_session(
            &ws,
            session,
            &query_key,
            "holes",
            "holes",
            &["file", "line", "kind"],
            report,
        ))
    }

    pub fn test(
        &self,
        explicit_root: Option<&Path>,
        req: TestRequest,
        session: &SessionContext,
    ) -> Result<TestReport, EngineError> {
        let ws = self.resolve_workspace(explicit_root)?;
        let req_scopes = confine_scopes(&ws, &req.scopes)?;
        if let Some(since) = req.since.as_deref() {
            crate::policy::validate_snapshot_id(since, crate::policy::SnapshotKind::Test)
                .map_err(|err| {
                    EngineError::new(
                        "invalid_snapshot_id",
                        err,
                        Some(
                            "Use a snapshot_id returned by an earlier `sirius test` (e.g. TEST-clean or TEST-<12 hex>)."
                                .into(),
                        ),
                    )
                })?;
        }
        let config = self.load_config(&ws)?;
        let adapters = self.select_adapters(&ws, &config, req.lang.as_ref())?;

        let mut changed_files = if req.affected_only {
            git_changed_files_for_workspace(&ws).map_err(|err| {
                EngineError::new(
                    "git_diff_unavailable",
                    err,
                    Some("Run inside a Git worktree or omit --affected.".into()),
                )
            })?
        } else {
            Vec::new()
        };

        if req.affected_only && !req_scopes.is_empty() {
            changed_files.retain(|f| path_matches_scopes(f, &req_scopes));
        }

        let start = Instant::now();
        let opts = TestOptions {
            affected_only: req.affected_only,
            offline: req.offline,
            changed_files,
            scopes: req_scopes.clone(),
            go_race_detector: config.go_race_detector_in_tests,
        };

        let mut passed = 0usize;
        let mut failed = 0usize;
        let mut ignored = 0usize;
        let mut all_failures = Vec::new();
        let mut selected_targets = Vec::new();
        let mut checked_languages = Vec::new();
        let mut raw_log = String::new();
        let mut incomplete_selection = false;
        let mut warnings = Vec::new();

        for adapter in adapters {
            let adapter_lang = adapter.as_adapter().language();
            if !Self::should_run_adapter(&ws, &adapter_lang, req.lang.is_some()) {
                continue;
            }
            if !adapter.supports_op("test") {
                if req.lang.is_some() {
                    return Err(unsupported_operation_error(&adapter_lang, "test"));
                }
                continue;
            }
            checked_languages.push(adapter_lang);
            let out = adapter
                .as_adapter()
                .run_tests(&ws, &opts)
                .map_err(|err| EngineError::new("test_failed", err, None))?;
            passed += out.passed;
            failed += out.failed;
            ignored += out.ignored;
            selected_targets.extend(out.selected_targets);
            all_failures.extend(out.failures);
            raw_log.push_str(&out.raw_log);
            if out.incomplete_selection {
                incomplete_selection = true;
            }
            warnings.extend(out.warnings);
        }

        if !req_scopes.is_empty() && !req.affected_only {
            all_failures.retain(|f| {
                f.file
                    .as_deref()
                    .map(|p| path_matches_scopes(p, &req_scopes))
                    .unwrap_or(true)
            });
        }

        let ctx_key = verification_context_key(
            req.lang.as_ref(),
            &req_scopes,
            req.affected_only.then_some("affected"),
        );
        let ctx_opt = (!ctx_key.is_empty()).then_some(ctx_key.as_str());
        let snapshot_id = compute_test_snapshot_id_with_context(&all_failures, ctx_opt);
        let artifact_ref = save_test_artifact_and_snapshot_for_workspace(
            &ws,
            &snapshot_id,
            ctx_opt,
            &all_failures,
            &raw_log,
        )
        .map_err(|err| EngineError::new("artifact_write_failed", err, None))?;

        let auto_session = if req.since.is_none() && !session.fresh {
            session.session_id.as_deref()
        } else {
            None
        };

        let (delta, display_failures) = if let Some(since_id) = req.since {
            match compute_test_delta_for_workspace(&ws, &since_id, ctx_opt, &all_failures) {
                Ok((d, new_only)) => (Some(d), new_only),
                Err(err) => {
                    let code = if err.starts_with("invalid_snapshot_id:") {
                        "invalid_snapshot_id"
                    } else if err.starts_with("reset_required:") {
                        "reset_required"
                    } else {
                        "snapshot_error"
                    };
                    return Err(EngineError::new(
                        code,
                        err,
                        Some(
                            "Run `sirius test` without --since to establish a fresh snapshot."
                                .into(),
                        ),
                    ));
                }
            }
        } else if let Some(sid) = auto_session {
            let sess = SessionState::load_or_new(&ws.root, sid);
            if let Some(prev_id) = sess.get_test_baseline(&ctx_key) {
                match compute_test_delta_for_workspace(&ws, prev_id, ctx_opt, &all_failures) {
                    Ok((d, new_only)) => (Some(d), new_only),
                    Err(_) => (None, all_failures),
                }
            } else {
                (None, all_failures)
            }
        } else {
            (None, all_failures)
        };

        if let Some(sid) = &session.session_id {
            let mut sess = SessionState::load_or_new(&ws.root, sid);
            sess.set_test_baseline(ctx_key, snapshot_id.clone());
            let _ = sess.save(&ws.root);
        }

        let (status, ok) = if failed > 0 {
            ("failed", false)
        } else if selected_targets.is_empty() {
            if !req_scopes.is_empty() {
                warnings.push(format!(
                    "explicit --scope ({}) matched zero test targets",
                    req_scopes.join(", ")
                ));
                ("no_targets", false)
            } else {
                ("no_targets", true)
            }
        } else if incomplete_selection {
            ("incomplete", true)
        } else {
            ("passed", true)
        };

        let mut report = TestReport {
            ok,
            status: status.to_string(),
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            affected_only: req.affected_only,
            selected_targets,
            languages: checked_languages,
            duration_ms: start.elapsed().as_millis() as u64,
            snapshot_id,
            passed,
            failed,
            ignored,
            delta,
            warnings,
            failures: Vec::new(),
            omissions: Vec::new(),
            artifact_ref,
        };
        let envelope_tokens = estimate_json_tokens(&report);
        let artifact_hint = report.artifact_ref.clone();
        let packed = pack_within_total_budget(
            display_failures,
            req.budget,
            envelope_tokens,
            |f| {
                serde_json::to_string(f)
                    .map(|s| estimate_tokens(&s))
                    .unwrap_or(32)
            },
            |f| f.name.clone(),
            |_| format!("read {artifact_hint}"),
        );
        report.failures = packed.items;
        report.omissions = packed.omissions;
        Ok(report)
    }

    pub fn profile(
        &self,
        explicit_root: Option<&Path>,
        req: ProfileRequest,
    ) -> Result<(ProfileReport, u64), EngineError> {
        let ws = self.resolve_workspace(explicit_root)?;

        if req.action == "init" {
            let cfg_path = ws.root.join(".sirius.toml");
            ws.write_root_file_atomic(".sirius.toml", DEFAULT_SIRIUS_TOML, req.force)
                .map_err(|err| {
                    if err.starts_with("already_exists:") {
                        EngineError::new(
                            "profile_exists",
                            format!("{} already exists", cfg_path.display()),
                            Some("Pass --force to overwrite .sirius.toml.".into()),
                        )
                    } else if err.contains("workspace root") || err.contains("identity changed") {
                        EngineError::new("invalid_root", err, None)
                    } else {
                        EngineError::new("profile_write_failed", err, None)
                    }
                })?;
            let report = ProfileReport {
                ok: true,
                status: "initialized".to_string(),
                contract: PROTOCOL_VERSION.to_string(),
                root: ws.root.display().to_string(),
                action: "init".to_string(),
                config_path: Some(".sirius.toml".to_string()),
                selected_targets: Vec::new(),
                violation_count: 0,
                by_rule: BTreeMap::new(),
                shown_findings: 0,
                used_tokens: 0,
                budget_tokens: req.budget,
                findings: Vec::new(),
                warnings: Vec::new(),
                omissions: Vec::new(),
            };
            return Ok((report, 0));
        }

        if req.action != "check" {
            return Err(EngineError::new(
                "invalid_profile_action",
                format!(
                    "unsupported profile action: {} (expected check or init)",
                    req.action
                ),
                None,
            ));
        }

        validate_package_selection(
            "profile check",
            req.package_only,
            &req.scopes,
            &req.packages,
        )?;
        let req_scopes = confine_scopes(&ws, &req.scopes)?;
        let config = self.load_config(&ws)?;
        let adapters = self.select_adapters(&ws, &config, req.lang.as_ref())?;

        let start = Instant::now();
        let opts = ProfileOptions {
            offline: req.offline,
            config: config.clone(),
            scopes: req_scopes.clone(),
            package_only: req.package_only,
            packages: req.packages,
        };
        let mut findings = Vec::new();
        let mut selected_targets = Vec::new();
        let mut checked_languages = Vec::new();
        for adapter in &adapters {
            let adapter_lang = adapter.as_adapter().language();
            if !Self::should_run_adapter(&ws, &adapter_lang, req.lang.is_some()) {
                continue;
            }
            if !adapter.supports_op("profile") {
                if req.lang.is_some() {
                    return Err(unsupported_operation_error(&adapter_lang, "profile"));
                }
                continue;
            }
            Self::verify_workspace_integrity(&ws)?;
            checked_languages.push(adapter_lang);
            let out = adapter
                .as_adapter()
                .check_profile(&ws, &opts)
                .map_err(|err| EngineError::new("profile_check_failed", err, None))?;
            findings.extend(out.findings);
            selected_targets.extend(out.selected_targets);
        }
        Self::verify_workspace_integrity(&ws)?;
        let warnings: Vec<String> = unmatched_profile_selection(
            &ws,
            &opts,
            &selected_targets,
            &checked_languages,
            &adapters,
        )
        .into_iter()
        .collect();

        if !req_scopes.is_empty() {
            findings.retain(|f| path_matches_scopes(&f.file, &req_scopes));
        }

        let violation_count = findings.len();
        let mut by_rule: BTreeMap<String, usize> = BTreeMap::new();
        for f in &findings {
            *by_rule.entry(f.rule.clone()).or_insert(0) += 1;
        }

        let cfg_path = ws
            .has_rel_regular_file(Path::new(".sirius.toml"))
            .unwrap_or(false)
            .then(|| ".sirius.toml".to_string());

        let status = if checked_languages.is_empty() || !warnings.is_empty() {
            "no_targets"
        } else if violation_count > 0 {
            "failed"
        } else {
            "passed"
        };

        let mut report = ProfileReport {
            ok: status == "passed",
            status: status.to_string(),
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            action: "check".to_string(),
            config_path: cfg_path,
            selected_targets,
            violation_count,
            by_rule,
            shown_findings: 0,
            used_tokens: 0,
            budget_tokens: req.budget,
            findings: Vec::new(),
            warnings,
            omissions: Vec::new(),
        };
        let envelope_tokens = estimate_json_tokens(&report);
        let packed = pack_within_total_budget(
            findings,
            req.budget,
            envelope_tokens,
            |f| {
                serde_json::to_string(f)
                    .map(|s| estimate_tokens(&s))
                    .unwrap_or(28)
            },
            |f| format!("{} {}:{}", f.rule, f.file, f.line.unwrap_or(0)),
            |f| format!("inspect {}:{}", f.file, f.line.unwrap_or(1)),
        );
        report.shown_findings = packed.items.len();
        report.used_tokens = packed.used_tokens;
        report.budget_tokens = packed.budget_tokens;
        report.findings = packed.items;
        report.omissions = packed.omissions;
        Ok((report, start.elapsed().as_millis() as u64))
    }

    pub fn review(
        &self,
        explicit_root: Option<&Path>,
        req: ReviewRequest,
    ) -> Result<ReviewReport, EngineError> {
        validate_package_selection("review", req.package_only, &req.scopes, &req.packages)?;
        let ws = self.resolve_workspace(explicit_root)?;
        let req_scopes = confine_scopes(&ws, &req.scopes)?;
        let config = self.load_config(&ws)?;
        let adapters = self.select_adapters(&ws, &config, req.lang.as_ref())?;
        let extra_extensions = collect_adapter_extensions(&adapters);

        let single_scope = if req_scopes.len() == 1 {
            Some(req_scopes[0].clone())
        } else {
            None
        };
        let start = Instant::now();
        let diff_summary = if ws.git_root.is_some() || req.base.is_some() || req.fail_on_hazards {
            match git_diff_summary_since_for_workspace_with_extensions(
                &ws,
                req.base.as_deref(),
                &extra_extensions,
            ) {
                Ok(d) => Some(d),
                Err(err) => {
                    if req.base.is_some() || req.fail_on_hazards {
                        return Err(EngineError::new(
                            "git_diff_unavailable",
                            err,
                            Some(
                                "Ensure the workspace is a Git repo with at least one commit and valid --base ref."
                                    .into(),
                            ),
                        ));
                    }
                    None
                }
            }
        } else {
            None
        };

        let extra_files: Vec<String> = diff_summary
            .as_ref()
            .map(|d| {
                d.added_lines
                    .keys()
                    .filter(|p| req_scopes.is_empty() || path_matches_scopes(p, &req_scopes))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let trust_opts = TrustOptions {
            scope: single_scope.clone(),
            include_tests: req.include_tests,
            extra_files,
            scan_vendor: req.scan_vendor,
        };
        let profile_opts = ProfileOptions {
            offline: req.offline,
            config: config.clone(),
            scopes: req_scopes.clone(),
            package_only: req.package_only,
            packages: req.packages,
        };
        let holes_opts = HolesOptions {
            scope: single_scope,
            include_tests: req.include_tests,
        };

        let mut trust_findings = Vec::new();
        let mut profile_findings = Vec::new();
        let mut profile_targets = Vec::new();
        let mut holes = Vec::new();
        let mut warnings = Vec::new();
        let mut skipped_symlinks = 0usize;
        let mut excluded_dirs_with_sources = 0usize;
        let mut changed_unscanned_set = BTreeSet::new();
        let mut checked_languages = Vec::new();
        let mut coverage_gaps = Vec::new();

        for adapter in &adapters {
            let adapter_lang = adapter.as_adapter().language();
            if !Self::should_run_adapter(&ws, &adapter_lang, req.lang.is_some()) {
                continue;
            }
            let missing: Vec<&str> = REVIEW_OPS
                .iter()
                .copied()
                .filter(|op| !adapter.supports_op(op))
                .collect();
            if missing.len() == REVIEW_OPS.len() && req.lang.is_some() {
                return Err(EngineError::new(
                    "unsupported_operation",
                    format!(
                        "external adapter '{}' provides none of trust, profile, or holes, which review needs",
                        adapter_lang.as_str()
                    ),
                    Some(format!(
                        "Run `sirius capabilities` or the adapter handshake to see supported operations; review cannot verify {} code.",
                        adapter_lang.as_str()
                    )),
                ));
            }
            if !missing.is_empty() {
                coverage_gaps.push(format!("{}: {}", adapter_lang.as_str(), missing.join(", ")));
            }
            if missing.len() == REVIEW_OPS.len() {
                continue;
            }
            Self::verify_workspace_integrity(&ws)?;
            checked_languages.push(adapter_lang);

            let t_collected = adapter
                .as_adapter()
                .collect_trust(&ws, &trust_opts)
                .map_err(|err| EngineError::new("review_trust_failed", err, None))?;
            trust_findings.extend(t_collected.items);
            warnings.extend(t_collected.warnings);
            skipped_symlinks += t_collected.skipped_symlinks;
            excluded_dirs_with_sources += t_collected.excluded_dirs_with_sources;
            for f in t_collected.changed_unscanned_files {
                changed_unscanned_set.insert(f);
            }

            let profile_out = adapter
                .as_adapter()
                .check_profile(&ws, &profile_opts)
                .map_err(|err| EngineError::new("review_profile_failed", err, None))?;
            profile_findings.extend(profile_out.findings);
            profile_targets.extend(profile_out.selected_targets);

            let h_collected = adapter
                .as_adapter()
                .collect_holes(&ws, &holes_opts)
                .map_err(|err| EngineError::new("review_holes_failed", err, None))?;
            holes.extend(h_collected.items);
            for w in h_collected.warnings {
                if !warnings.contains(&w) {
                    warnings.push(w);
                }
            }
        }
        Self::verify_workspace_integrity(&ws)?;
        warnings.extend(unmatched_profile_selection(
            &ws,
            &profile_opts,
            &profile_targets,
            &checked_languages,
            &adapters,
        ));

        if !req_scopes.is_empty() {
            trust_findings.retain(|f| path_matches_scopes(&f.file, &req_scopes));
            profile_findings.retain(|f| path_matches_scopes(&f.file, &req_scopes));
            holes.retain(|h| path_matches_scopes(&h.file, &req_scopes));
        }

        let mut diff_scoped = false;
        let mut diff_coverage = None;
        let mut added_hazard_count = 0usize;
        let mut existing_hazard_count = 0usize;
        let mut existing_profile_violation_count = 0usize;
        let mut existing_hole_count = 0usize;

        if let Some(diff_summary) = diff_summary {
            diff_scoped = true;
            diff_coverage = Some(compute_diff_language_coverage(
                &diff_summary,
                &req_scopes,
                &checked_languages,
                &adapters,
            ));
            if let Some(w) = diff_coverage.as_ref().and_then(zero_coverage_warning) {
                warnings.push(w);
            }
            let default_lang = checked_languages.first().cloned().unwrap_or(Language::Rust);
            collect_diff_unscanned_hazards(
                &ws,
                &diff_summary,
                &req_scopes,
                &default_lang,
                &mut trust_findings,
                &mut warnings,
                &mut skipped_symlinks,
            );

            let added_map = &diff_summary.added_lines;
            for f in &mut trust_findings {
                let is_added = added_map
                    .get(&f.file)
                    .map(|lines| lines.contains(&f.line))
                    .unwrap_or(false);
                if is_added {
                    f.diff_scope = DiffScope::Added;
                    added_hazard_count += 1;
                } else {
                    f.diff_scope = DiffScope::Existing;
                    existing_hazard_count += 1;
                }
            }
            trust_findings.retain(|f| f.diff_scope == DiffScope::Added);

            if !req.strict_baseline {
                let mut diff_profile = Vec::new();
                for p in profile_findings {
                    let in_diff = match p.line {
                        Some(line) => added_map
                            .get(&p.file)
                            .map(|lines| lines.contains(&line))
                            .unwrap_or(false),
                        // File-level rules (e.g. canonical fmt) apply if the file was touched in the diff.
                        None => added_map.contains_key(&p.file),
                    };
                    if in_diff {
                        diff_profile.push(p);
                    } else {
                        existing_profile_violation_count += 1;
                    }
                }
                profile_findings = diff_profile;

                let mut diff_holes = Vec::new();
                for h in holes {
                    let in_diff = added_map
                        .get(&h.file)
                        .map(|lines| lines.contains(&h.line))
                        .unwrap_or(false);
                    if in_diff {
                        diff_holes.push(h);
                    } else {
                        existing_hole_count += 1;
                    }
                }
                holes = diff_holes;
            }
        } else {
            existing_hazard_count = trust_findings.len();
        }

        trust_findings.sort_by(|a, b| {
            a.category
                .cmp(&b.category)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
        });
        holes.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));

        let mut hazards_by_category: BTreeMap<String, usize> = BTreeMap::new();
        for f in &trust_findings {
            *hazards_by_category
                .entry(f.category.as_str().to_string())
                .or_insert(0) += 1;
        }

        let mut profile_by_rule: BTreeMap<String, usize> = BTreeMap::new();
        for f in &profile_findings {
            *profile_by_rule.entry(f.rule.clone()).or_insert(0) += 1;
        }

        let profile_violation_count = profile_findings.len();
        let hole_count = holes.len();
        let incomplete = !warnings.is_empty();
        let gate_failed = profile_violation_count > 0
            || (req.fail_on_hazards && (added_hazard_count > 0 || incomplete))
            || (req.fail_on_holes && hole_count > 0);
        let status = if gate_failed {
            "failed"
        } else if incomplete {
            "incomplete"
        } else if checked_languages.is_empty() {
            "no_targets"
        } else {
            "passed"
        };
        let ok = status == "passed";
        let changed_unscanned_files: Vec<String> = changed_unscanned_set.into_iter().collect();
        coverage_gaps.sort();

        Ok(ReviewReport {
            ok,
            status: status.to_string(),
            contract: PROTOCOL_VERSION.to_string(),
            root: ws.root.display().to_string(),
            languages: checked_languages,
            base_ref: req.base,
            diff_scoped,
            strict_baseline: req.strict_baseline,
            duration_ms: start.elapsed().as_millis() as u64,
            added_hazard_count,
            existing_hazard_count,
            hazards_by_category,
            hazards: trust_findings,
            profile_targets,
            profile_violation_count,
            existing_profile_violation_count,
            profile_by_rule,
            profile_findings,
            hole_count,
            existing_hole_count,
            holes,
            diff_coverage,
            incomplete,
            skipped_symlinks,
            excluded_dirs_with_sources,
            changed_unscanned_files,
            coverage_gaps,
            warnings,
            advisory_note:
                "Trust hazards are advisory authority signals for human review, not a formal safety proof."
                    .to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{CollectedItems, ImpactResult, RawCheckOutput, RawTestOutput};
    use crate::protocol::{DiagnosticEntry, HoleEntry, TrustFinding};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct MockFailCheckAdapter;

    impl LanguageAdapter for MockFailCheckAdapter {
        fn language(&self) -> Language {
            Language::Rust
        }

        fn doctor_checks(&self, _ws: &WorkspaceRoot) -> Vec<DoctorCheck> {
            Vec::new()
        }

        fn collect_sigs(
            &self,
            _ws: &WorkspaceRoot,
            _opts: &SigsOptions,
        ) -> Result<CollectedItems<SymbolEntry>, String> {
            Ok(CollectedItems::default())
        }

        fn run_check(
            &self,
            _ws: &WorkspaceRoot,
            _opts: &CheckOptions,
        ) -> Result<RawCheckOutput, String> {
            Ok(RawCheckOutput {
                diagnostics: vec![DiagnosticEntry {
                    fingerprint: "fp-inv".to_string(),
                    language: Language::Rust,
                    severity: DiagnosticSeverity::Error,
                    code: Some("cargo_invocation_error".to_string()),
                    file: None,
                    line: None,
                    column: None,
                    message: "missing dependency".to_string(),
                    patches: Vec::new(),
                    provenance: Provenance::CompilerVerified,
                }],
                raw_log: "error: missing dependency\n".to_string(),
                exit_code: Some(101),
                invocation_errors: vec!["missing dependency".to_string()],
                selected_targets: vec!["rust:--workspace".to_string()],
                warnings: Vec::new(),
            })
        }

        fn collect_trust(
            &self,
            _ws: &WorkspaceRoot,
            _opts: &TrustOptions,
        ) -> Result<CollectedItems<TrustFinding>, String> {
            Ok(CollectedItems::default())
        }

        fn analyze_impact(
            &self,
            _ws: &WorkspaceRoot,
            _target: &SymbolEntry,
            _strict: bool,
        ) -> Result<ImpactResult, String> {
            Err("unsupported".to_string())
        }

        fn collect_holes(
            &self,
            _ws: &WorkspaceRoot,
            _opts: &HolesOptions,
        ) -> Result<CollectedItems<HoleEntry>, String> {
            Ok(CollectedItems::default())
        }

        fn run_tests(
            &self,
            _ws: &WorkspaceRoot,
            _opts: &TestOptions,
        ) -> Result<RawTestOutput, String> {
            Ok(RawTestOutput::default())
        }

        fn check_profile(
            &self,
            _ws: &WorkspaceRoot,
            _opts: &ProfileOptions,
        ) -> Result<crate::adapter::RawProfileOutput, String> {
            Ok(Default::default())
        }
    }

    #[test]
    fn engine_classifies_invocation_failure_and_unavailable_adapter() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sirius_engine_unit_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"mock\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        )
        .unwrap();

        let engine = SiriusEngine::new(vec![Box::new(MockFailCheckAdapter)]);
        let report = engine
            .check(
                Some(&dir),
                CheckRequest {
                    scopes: vec!["src/clean.rs".to_string()],
                    ..CheckRequest::default()
                },
                &SessionContext::default(),
            )
            .expect("check report returned");
        assert!(!report.ok);
        assert_eq!(report.status, "invocation_failed");
        assert_eq!(report.invocation_errors, vec!["missing dependency"]);
        assert_eq!(report.error_count, 1);

        let err = engine
            .check(
                Some(&dir),
                CheckRequest {
                    lang: Some(Language::External("nonexistent_lang".to_string())),
                    ..CheckRequest::default()
                },
                &SessionContext::default(),
            )
            .unwrap_err();
        assert_eq!(err.code, "adapter_unavailable");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn semantic_error_uses_language_aware_workspace_unresolved_hints() {
        let rust_err = semantic_error(
            &Language::Rust,
            "impact_failed",
            "workspace_unresolved: missing crate".to_string(),
        );
        assert_eq!(rust_err.code, "workspace_unresolved");
        assert_eq!(rust_err.message, "missing crate");
        assert!(rust_err
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("Cargo") && h.contains("rust-src")));

        let go_err = semantic_error(
            &Language::Go,
            "impact_failed",
            "workspace_unresolved: unexpected".to_string(),
        );
        assert_eq!(go_err.code, "workspace_unresolved");
        assert!(go_err.hint.is_none());

        let ts_err = semantic_error(
            &Language::External("typescript".to_string()),
            "impact_failed",
            "workspace_unresolved: cannot resolve tsconfig extends".to_string(),
        );
        assert_eq!(ts_err.code, "workspace_unresolved");
        assert_eq!(ts_err.message, "cannot resolve tsconfig extends");
        assert_eq!(
            ts_err.hint.as_deref(),
            Some("The typescript adapter could not resolve the workspace; fix its project configuration or dependencies and retry.")
        );

        let other = semantic_error(
            &Language::External("typescript".to_string()),
            "impact_failed",
            "timed out".to_string(),
        );
        assert_eq!(other.code, "impact_failed");
        assert!(other.hint.is_none());
    }

    #[test]
    fn c_cpp_lookup_collapses_matching_header_decl_and_unit_def() {
        let mk = |lang: &str,
                  file: &str,
                  line: usize,
                  qname: &str,
                  name: &str,
                  kind: SymbolKind,
                  vis: Visibility,
                  sig: &str| {
            SymbolEntry {
                id: format!("{file}::{qname}@{line}.0"),
                name: name.to_string(),
                qualified_name: qname.to_string(),
                language: Language::External(lang.to_string()),
                kind,
                visibility: vis,
                file: file.to_string(),
                line,
                signature: sig.to_string(),
                doc: None,
                members: vec![],
                provenance: Provenance::AstOnly,
            }
        };

        // C header declaration + C definition with different param name collapses to header.
        let c_syms = vec![
            mk(
                "c",
                "api.c",
                2,
                "ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int ping(int y)",
            ),
            mk(
                "c",
                "api.h",
                1,
                "ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int ping(int x)",
            ),
        ];
        let picked = select_lookup_symbol(&c_syms, "ping", || Ok(vec![])).expect("collapsed");
        assert_eq!(picked.file, "api.h");

        // C++ namespace header decl (unnamed param + default) + unit def collapses to header.
        let cpp_syms = vec![
            mk(
                "cpp",
                "api.hpp",
                2,
                "lib::ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int ping(const char* = nullptr)",
            ),
            mk(
                "cpp",
                "api.cpp",
                4,
                "lib::ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int lib::ping(const char *s)",
            ),
        ];
        let picked =
            select_lookup_symbol(&cpp_syms, "lib::ping", || Ok(vec![])).expect("collapsed");
        assert_eq!(picked.file, "api.hpp");

        // C++ out-of-line method decl (Method in .hpp) + def (Function in .cpp) collapses to header.
        let method_syms = vec![
            mk(
                "cpp",
                "foo.hpp",
                3,
                "Foo::get",
                "get",
                SymbolKind::Method,
                Visibility::Private,
                "int get(int x) const",
            ),
            mk(
                "cpp",
                "foo.cpp",
                2,
                "Foo::get",
                "get",
                SymbolKind::Function,
                Visibility::Public,
                "int Foo::get(int val) const",
            ),
        ];
        let picked =
            select_lookup_symbol(&method_syms, "Foo::get", || Ok(vec![])).expect("collapsed");
        assert_eq!(picked.file, "foo.hpp");

        // Static function in unit stays ambiguous with header declaration.
        let static_syms = vec![
            mk(
                "c",
                "api.h",
                1,
                "ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int ping(int x)",
            ),
            mk(
                "c",
                "a.c",
                2,
                "ping",
                "ping",
                SymbolKind::Function,
                Visibility::Private,
                "static int ping(int x)",
            ),
        ];
        assert_eq!(
            select_lookup_symbol(&static_syms, "ping", || Ok(vec![]))
                .unwrap_err()
                .code,
            "ambiguous_symbol"
        );

        // Two definitions across two units stay ambiguous.
        let two_defs = vec![
            mk(
                "c",
                "api.h",
                1,
                "ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int ping(int x)",
            ),
            mk(
                "c",
                "prog1.c",
                2,
                "ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int ping(int x)",
            ),
            mk(
                "c",
                "prog2.c",
                2,
                "ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int ping(int x)",
            ),
        ];
        assert_eq!(
            select_lookup_symbol(&two_defs, "ping", || Ok(vec![]))
                .unwrap_err()
                .code,
            "ambiguous_symbol"
        );

        // Overloads (different param types or const qualification) stay ambiguous.
        let overload_syms = vec![
            mk(
                "cpp",
                "api.hpp",
                1,
                "lib::ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int ping(int x)",
            ),
            mk(
                "cpp",
                "api.cpp",
                2,
                "lib::ping",
                "ping",
                SymbolKind::Function,
                Visibility::Public,
                "int lib::ping(double x)",
            ),
        ];
        assert_eq!(
            select_lookup_symbol(&overload_syms, "lib::ping", || Ok(vec![]))
                .unwrap_err()
                .code,
            "ambiguous_symbol"
        );
        let const_overload = vec![
            mk(
                "cpp",
                "foo.hpp",
                1,
                "Foo::get",
                "get",
                SymbolKind::Method,
                Visibility::Public,
                "int get() const",
            ),
            mk(
                "cpp",
                "foo.cpp",
                2,
                "Foo::get",
                "get",
                SymbolKind::Function,
                Visibility::Public,
                "int Foo::get()",
            ),
        ];
        assert_eq!(
            select_lookup_symbol(&const_overload, "Foo::get", || Ok(vec![]))
                .unwrap_err()
                .code,
            "ambiguous_symbol"
        );
        // Unnamed `const Foo` vs `const Bar` must not collapse by stripping `Foo`/`Bar`.
        assert_eq!(
            normalize_c_cpp_param("const Foo"),
            Some(vec!["const".to_string(), "Foo".to_string()])
        );
        assert_eq!(
            normalize_c_cpp_param("const Foo x"),
            Some(vec!["const".to_string(), "Foo".to_string()])
        );
        // Future unknown SymbolKind strings deserialize to SymbolKind::Other.
        let unknown_kind: SymbolKind = serde_json::from_str("\"record_future\"").unwrap();
        assert_eq!(unknown_kind, SymbolKind::Other);
    }
}
