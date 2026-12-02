use crate::budget::estimate_tokens;
use crate::protocol::{
    AttachedSignature, DiagnosticEntry, Language, SymbolEntry, SymbolKind, Visibility,
};
use std::collections::BTreeSet;

/// Extracts compact, deduplicated signatures relevant to the given diagnostics within `max_tokens`.
pub fn attach_relevant_signatures(
    diagnostics: &[DiagnosticEntry],
    symbols: &[SymbolEntry],
    max_tokens: usize,
) -> Vec<AttachedSignature> {
    if diagnostics.is_empty() || symbols.is_empty() || max_tokens == 0 {
        return Vec::new();
    }

    let mut attached = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut used_tokens = 0usize;

    // 1. Attach enclosing symbol for each diagnostic file:line when known.
    let mut enclosing_by_diag: Vec<Option<&SymbolEntry>> = Vec::with_capacity(diagnostics.len());
    for diag in diagnostics {
        let enclosing = match (&diag.file, diag.line) {
            (Some(file), Some(line)) => find_enclosing_symbol(symbols, diag, file, line),
            _ => None,
        };
        if let Some(enc) = enclosing {
            try_attach(
                enc,
                "enclosing_symbol",
                &mut seen_ids,
                &mut used_tokens,
                max_tokens,
                &mut attached,
            );
        }
        enclosing_by_diag.push(enclosing);
    }

    // 2. Attach credible, locality-ranked matches for referenced identifiers in diagnostic messages.
    for (diag, enclosing) in diagnostics.iter().zip(enclosing_by_diag.iter()) {
        let diag_in_test = is_diag_in_test(diag, *enclosing);
        for raw_token in extract_diagnostic_idents(diag) {
            if is_noise_token(&raw_token) {
                continue;
            }
            for sym in select_credible_matches(diag, &raw_token, diag_in_test, symbols) {
                try_attach(
                    sym,
                    "referenced_in_diagnostic",
                    &mut seen_ids,
                    &mut used_tokens,
                    max_tokens,
                    &mut attached,
                );
            }
        }
    }

    attached
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeLimit {
    Unrestricted,
    SameCrate,
    SuperOrSelf,
    SameFileOrDir,
}

fn find_enclosing_symbol<'a>(
    symbols: &'a [SymbolEntry],
    diag: &DiagnosticEntry,
    file: &str,
    line: usize,
) -> Option<&'a SymbolEntry> {
    let norm_file = normalize_path(file);
    symbols
        .iter()
        .filter(|s| {
            s.language == diag.language && normalize_path(&s.file) == norm_file && s.line <= line
        })
        .max_by_key(|s| s.line)
}

fn select_credible_matches<'a>(
    diag: &DiagnosticEntry,
    raw_token: &str,
    diag_in_test: bool,
    symbols: &'a [SymbolEntry],
) -> Vec<&'a SymbolEntry> {
    let (scope_limit, token) = classify_scope_and_token(&diag.message, raw_token);
    if token.is_empty() || is_noise_token(token) {
        return Vec::new();
    }

    let is_qualified = token.contains("::") || token.contains('.');
    let diag_file = diag.file.as_deref().map(normalize_path);

    if is_qualified {
        let suffix_colon = format!("::{token}");
        let suffix_dot = format!(".{token}");
        let mut ranked: Vec<(u8, u8, &'a SymbolEntry)> = Vec::new();

        for sym in symbols {
            if sym.language != diag.language {
                continue;
            }
            let tier = locality_tier(diag_file.as_deref(), &sym.file);
            if !within_scope_limit(scope_limit, tier) {
                continue;
            }
            if is_test_symbol(sym) && (!diag_in_test || tier > 2) {
                continue;
            }
            let match_rank = if sym.qualified_name == token {
                0
            } else if sym.name == token {
                1
            } else if sym.qualified_name.ends_with(&suffix_colon)
                || sym.qualified_name.ends_with(&suffix_dot)
            {
                2
            } else {
                continue;
            };
            ranked.push((tier, match_rank, sym));
        }

        return pick_best_unambiguous(ranked, 2);
    }

    // Unqualified bare identifier: rank strictly by locality and avoid noisy method/cross-crate guesses.
    let explicit_method_diag = is_method_lookup_diagnostic(&diag.message, token);
    let mut ranked: Vec<(u8, u8, &'a SymbolEntry)> = Vec::new();

    for sym in symbols {
        if sym.language != diag.language {
            continue;
        }
        let tier = locality_tier(diag_file.as_deref(), &sym.file);
        if !within_scope_limit(scope_limit, tier) {
            continue;
        }

        let is_exact_item = sym.name == token && sym.kind != SymbolKind::Method;
        let is_method_leaf = sym.kind == SymbolKind::Method && symbol_leaf(&sym.name) == token;

        let match_rank = if is_exact_item {
            0
        } else if is_method_leaf && explicit_method_diag && tier <= 3 {
            1
        } else {
            continue;
        };

        if is_test_symbol(sym) {
            // Only attach test symbols from the same file/directory when the diagnostic is in a test.
            if !diag_in_test || tier > 1 {
                continue;
            }
        }

        if tier >= 4 {
            // Across crates, only consider public standalone symbols (never private/test/methods).
            if sym.visibility != Visibility::Public || match_rank != 0 {
                continue;
            }
        }

        ranked.push((tier, match_rank, sym));
    }

    if ranked.is_empty() {
        return Vec::new();
    }

    let best_tier = ranked.iter().map(|(t, _, _)| *t).min().unwrap_or(u8::MAX);
    let max_allowed = if best_tier == 0 { 2 } else { 1 };
    pick_best_unambiguous(ranked, max_allowed)
}

fn pick_best_unambiguous<'a>(
    ranked: Vec<(u8, u8, &'a SymbolEntry)>,
    max_allowed: usize,
) -> Vec<&'a SymbolEntry> {
    let Some(best_key) = ranked.iter().map(|(t, m, _)| (*t, *m)).min() else {
        return Vec::new();
    };
    let best: Vec<&'a SymbolEntry> = ranked
        .into_iter()
        .filter(|(t, m, _)| (*t, *m) == best_key)
        .map(|(_, _, s)| s)
        .collect();
    if best.len() > max_allowed {
        // Ambiguous match — omit rather than attaching unrelated same-name symbols.
        return Vec::new();
    }
    best
}

fn classify_scope_and_token<'a>(msg: &str, raw_token: &'a str) -> (ScopeLimit, &'a str) {
    if let Some(rest) = raw_token.strip_prefix("self::") {
        return (ScopeLimit::SameFileOrDir, rest);
    }
    if let Some(rest) = raw_token.strip_prefix("super::") {
        return (ScopeLimit::SuperOrSelf, rest);
    }
    if let Some(rest) = raw_token.strip_prefix("crate::") {
        return (ScopeLimit::SameCrate, rest);
    }
    if msg.contains("in `self`") {
        return (ScopeLimit::SameFileOrDir, raw_token);
    }
    if msg.contains("in `super`") {
        return (ScopeLimit::SuperOrSelf, raw_token);
    }
    if msg.contains("in `crate`") {
        return (ScopeLimit::SameCrate, raw_token);
    }
    (ScopeLimit::Unrestricted, raw_token)
}

fn within_scope_limit(limit: ScopeLimit, tier: u8) -> bool {
    match limit {
        ScopeLimit::Unrestricted => true,
        ScopeLimit::SameCrate => tier <= 3,
        ScopeLimit::SuperOrSelf => tier <= 2,
        ScopeLimit::SameFileOrDir => tier <= 1,
    }
}

fn locality_tier(diag_file: Option<&str>, sym_file: &str) -> u8 {
    let Some(diag_norm) = diag_file else {
        return 4;
    };
    let sym_norm = normalize_path(sym_file);
    if sym_norm == diag_norm {
        return 0;
    }
    let diag_dir = parent_dir(diag_norm);
    let sym_dir = parent_dir(&sym_norm);
    if !diag_dir.is_empty() && sym_dir == diag_dir {
        return 1;
    }
    let diag_crate = crate_root_prefix(diag_norm);
    let sym_crate = crate_root_prefix(&sym_norm);
    if diag_crate == sym_crate {
        let diag_parent = parent_dir(diag_dir);
        if !diag_parent.is_empty() && sym_dir == diag_parent {
            return 2;
        }
        return 3;
    }
    4
}

fn normalize_path(raw: &str) -> String {
    raw.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn parent_dir(norm_path: &str) -> &str {
    match norm_path.rfind('/') {
        Some(idx) => &norm_path[..idx],
        None => "",
    }
}

fn crate_root_prefix(norm_path: &str) -> &str {
    if let Some(idx) = norm_path.find("/src/") {
        return &norm_path[..idx];
    }
    if let Some(idx) = norm_path.find("/tests/") {
        return &norm_path[..idx];
    }
    if norm_path.starts_with("src/") || norm_path.starts_with("tests/") {
        return "";
    }
    let mut parts = norm_path.split('/');
    if let (Some(first), Some(second)) = (parts.next(), parts.next()) {
        if matches!(first, "crates" | "packages" | "libs" | "apps") {
            let prefix_len = first.len() + 1 + second.len();
            return &norm_path[..prefix_len];
        }
    }
    parent_dir(norm_path)
}

fn symbol_leaf(name: &str) -> &str {
    name.rsplit("::")
        .next()
        .unwrap_or(name)
        .rsplit('.')
        .next()
        .unwrap_or(name)
}

fn is_test_symbol(sym: &SymbolEntry) -> bool {
    let q = sym.qualified_name.as_str();
    if q.contains("::tests::")
        || q.contains("::test::")
        || q.ends_with("::tests")
        || q.ends_with("::test")
    {
        return true;
    }
    is_test_file(&sym.file)
}

fn is_test_file(file: &str) -> bool {
    let norm = normalize_path(file);
    norm.starts_with("tests/")
        || norm.contains("/tests/")
        || norm.ends_with("_test.go")
        || norm.ends_with("_test.rs")
}

fn is_diag_in_test(diag: &DiagnosticEntry, enclosing: Option<&SymbolEntry>) -> bool {
    if diag.file.as_deref().map(is_test_file).unwrap_or(false) {
        return true;
    }
    enclosing.map(is_test_symbol).unwrap_or(false)
}

fn is_method_lookup_diagnostic(msg: &str, token: &str) -> bool {
    msg.contains(&format!("no method named `{token}`"))
        || msg.contains(&format!("has no field or method {token}"))
        || msg.contains(&format!("missing method {token}"))
}

fn is_noise_token(token: &str) -> bool {
    matches!(
        token,
        "super"
            | "self"
            | "Self"
            | "crate"
            | "pub"
            | "fn"
            | "mod"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "type"
            | "let"
            | "mut"
            | "ref"
            | "use"
            | "where"
            | "async"
            | "await"
            | "move"
            | "bool"
            | "str"
            | "char"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "uintptr"
            | "float32"
            | "float64"
            | "string"
            | "byte"
            | "rune"
            | "error"
            | "any"
            | "nil"
            | "true"
            | "false"
            | "Ok"
            | "Err"
            | "Some"
            | "None"
            | "Result"
            | "Option"
            | "Vec"
            | "String"
    )
}

fn extract_diagnostic_idents(diag: &DiagnosticEntry) -> Vec<String> {
    let mut out = extract_backticked_idents(&diag.message);
    if diag.language == Language::Go {
        for tok in extract_go_diagnostic_idents(&diag.message) {
            if !out.contains(&tok) {
                out.push(tok);
            }
        }
    }
    out
}

/// Extracts symbol/type tokens from structured Go compiler and `go vet` diagnostic phrasings
/// (Go diagnostics rarely enclose identifiers in backticks).
fn extract_go_diagnostic_idents(msg: &str) -> Vec<String> {
    const PREFIXES: &[&str] = &[
        "undefined: ",
        "in argument to ",
        "in call to ",
        "call of ",
        "has no field or method ",
        "does not implement ",
        "missing method ",
        "variable of type ",
        "value of type ",
        "cannot use type ",
        "type ",
        " as ",
    ];

    let mut out = Vec::new();
    for prefix in PREFIXES {
        let mut rest = msg;
        while let Some(idx) = rest.find(prefix) {
            let after = &rest[idx + prefix.len()..];
            if let Some(tok) = take_go_ident_token(after) {
                // For generic `" as "` / `"type "`, require structured Go type-error context
                // (`value in` or `has no field or method`) to avoid grabbing prose words.
                let allowed = match *prefix {
                    " as " => after.contains(" value in ") || after.contains(" type "),
                    "type " => after.contains(" has no field or method "),
                    _ => true,
                };
                if allowed && !out.iter().any(|existing| existing == tok) {
                    out.push(tok.to_string());
                }
            }
            rest = after;
        }
    }
    out
}

fn take_go_ident_token(raw: &str) -> Option<&str> {
    let mut s = raw.trim_start();
    loop {
        if let Some(rest) = s.strip_prefix('*') {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('&') {
            s = rest;
        } else if let Some(rest) = s.strip_prefix("[]") {
            s = rest;
        } else {
            break;
        }
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .unwrap_or(s.len());
    let candidate = s[..end].trim_end_matches('.');
    if candidate.is_empty() || candidate.len() > 80 {
        return None;
    }
    let first = candidate.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    Some(candidate)
}

fn extract_backticked_idents(msg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = msg;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let candidate = after[..end].trim();
        if !candidate.is_empty() && candidate.len() <= 80 && !candidate.contains(' ') {
            out.push(candidate.to_string());
        }
        rest = &after[end + 1..];
    }
    out
}

fn try_attach(
    sym: &SymbolEntry,
    reason: &str,
    seen_ids: &mut BTreeSet<String>,
    used_tokens: &mut usize,
    max_tokens: usize,
    out: &mut Vec<AttachedSignature>,
) {
    if seen_ids.contains(&sym.id) {
        return;
    }
    let cost = estimate_tokens(&sym.signature) + estimate_tokens(&sym.qualified_name) + 8;
    if used_tokens.saturating_add(cost) > max_tokens {
        return;
    }
    seen_ids.insert(sym.id.clone());
    *used_tokens += cost;
    out.push(AttachedSignature {
        symbol: sym.qualified_name.clone(),
        file: sym.file.clone(),
        line: sym.line,
        signature: sym.signature.clone(),
        reason: reason.to_string(),
        provenance: sym.provenance,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{DiagnosticSeverity, Language, Provenance};

    fn make_sym(
        file: &str,
        line: usize,
        name: &str,
        qualified_name: &str,
        kind: SymbolKind,
        visibility: Visibility,
        signature: &str,
    ) -> SymbolEntry {
        SymbolEntry {
            id: format!("{file}::{name}"),
            name: name.into(),
            qualified_name: qualified_name.into(),
            language: Language::Rust,
            kind,
            visibility,
            file: file.into(),
            line,
            signature: signature.into(),
            doc: None,
            members: vec![],
            provenance: Provenance::AstOnly,
        }
    }

    #[test]
    fn attaches_backticked_and_enclosing_signatures() {
        let syms = vec![
            make_sym(
                "src/lib.rs",
                5,
                "compute",
                "demo::compute",
                SymbolKind::Function,
                Visibility::Public,
                "pub fn compute(x: i32) -> i32",
            ),
            make_sym(
                "src/lib.rs",
                1,
                "Config",
                "demo::Config",
                SymbolKind::Struct,
                Visibility::Public,
                "pub struct Config",
            ),
        ];
        let diags = vec![DiagnosticEntry {
            fingerprint: "abc".into(),
            language: Language::Rust,
            severity: DiagnosticSeverity::Error,
            code: Some("E0308".into()),
            file: Some("src/lib.rs".into()),
            line: Some(8),
            column: Some(5),
            message: "expected `Config`, found `i32`".into(),
            patches: vec![],
            provenance: Provenance::CompilerVerified,
        }];

        let attached = attach_relevant_signatures(&diags, &syms, 400);
        assert_eq!(attached.len(), 2);
        assert_eq!(attached[0].symbol, "demo::compute");
        assert_eq!(attached[0].reason, "enclosing_symbol");
        assert_eq!(attached[1].symbol, "demo::Config");
        assert_eq!(attached[1].reason, "referenced_in_diagnostic");
    }

    #[test]
    fn omits_unrelated_cross_crate_methods_and_test_symbols_on_super_resolution_errors() {
        // E0433 for `super::render` and `super::theme` in crates/sample-cli/src/treemap/app.rs
        // must NOT attach unrelated sibling UI crate methods or test helpers.
        let syms = vec![
            make_sym(
                "crates/sample-cli/src/treemap/app.rs",
                40,
                "renders_tree",
                "sample_cli::treemap::app::tests::renders_tree",
                SymbolKind::Function,
                Visibility::Private,
                "fn renders_tree()",
            ),
            make_sym(
                "crates/sample-ui/src/view.rs",
                12,
                "SampleView::render",
                "sample_ui::view::SampleView::render",
                SymbolKind::Method,
                Visibility::Public,
                "impl Render for SampleView { fn render(&mut self) }",
            ),
            make_sym(
                "crates/sample-ui/src/ghost.rs",
                18,
                "NoGhost::render",
                "sample_ui::ghost::NoGhost::render",
                SymbolKind::Method,
                Visibility::Public,
                "impl Render for NoGhost { fn render(&mut self) }",
            ),
            make_sym(
                "crates/sample-ui/src/palette.rs",
                90,
                "theme",
                "sample_ui::palette::tests::theme",
                SymbolKind::Function,
                Visibility::Private,
                "fn theme() -> Theme",
            ),
        ];

        let diags = vec![
            DiagnosticEntry {
                fingerprint: "e1".into(),
                language: Language::Rust,
                severity: DiagnosticSeverity::Error,
                code: Some("E0433".into()),
                file: Some("crates/sample-cli/src/treemap/app.rs".into()),
                line: Some(45),
                column: Some(12),
                message: "failed to resolve: could not find `render` in `super`".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
            DiagnosticEntry {
                fingerprint: "e2".into(),
                language: Language::Rust,
                severity: DiagnosticSeverity::Error,
                code: Some("E0433".into()),
                file: Some("crates/sample-cli/src/treemap/app.rs".into()),
                line: Some(46),
                column: Some(12),
                message: "failed to resolve: could not find `theme` in `super`".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
        ];

        let attached = attach_relevant_signatures(&diags, &syms, 500);
        assert_eq!(attached.len(), 1, "only enclosing test should be attached");
        assert_eq!(
            attached[0].symbol,
            "sample_cli::treemap::app::tests::renders_tree"
        );
        assert_eq!(attached[0].reason, "enclosing_symbol");
    }

    #[test]
    fn ranks_same_crate_above_other_crate_and_omits_ambiguous_bare_names() {
        let syms = vec![
            make_sym(
                "crates/cli/src/app.rs",
                10,
                "run_app",
                "cli::app::run_app",
                SymbolKind::Function,
                Visibility::Public,
                "pub fn run_app()",
            ),
            make_sym(
                "crates/cli/src/theme.rs",
                3,
                "Theme",
                "cli::theme::Theme",
                SymbolKind::Struct,
                Visibility::Public,
                "pub struct Theme",
            ),
            make_sym(
                "crates/gpui/src/palette.rs",
                5,
                "Theme",
                "gpui::palette::Theme",
                SymbolKind::Struct,
                Visibility::Public,
                "pub struct Theme",
            ),
            make_sym(
                "crates/other_a/src/lib.rs",
                1,
                "Widget",
                "other_a::Widget",
                SymbolKind::Struct,
                Visibility::Public,
                "pub struct Widget",
            ),
            make_sym(
                "crates/other_b/src/lib.rs",
                1,
                "Widget",
                "other_b::Widget",
                SymbolKind::Struct,
                Visibility::Public,
                "pub struct Widget",
            ),
            make_sym(
                "crates/core/src/lib.rs",
                1,
                "UniqueCoreType",
                "core::UniqueCoreType",
                SymbolKind::Struct,
                Visibility::Public,
                "pub struct UniqueCoreType",
            ),
        ];

        let diags = vec![
            DiagnosticEntry {
                fingerprint: "d1".into(),
                language: Language::Rust,
                severity: DiagnosticSeverity::Error,
                code: Some("E0308".into()),
                file: Some("crates/cli/src/app.rs".into()),
                line: Some(12),
                column: Some(5),
                message: "expected `Theme`, found `Widget`".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
            DiagnosticEntry {
                fingerprint: "d2".into(),
                language: Language::Rust,
                severity: DiagnosticSeverity::Error,
                code: Some("E0308".into()),
                file: Some("crates/cli/src/app.rs".into()),
                line: Some(14),
                column: Some(5),
                message: "expected `UniqueCoreType`, found `other_b::Widget`".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
        ];

        let attached = attach_relevant_signatures(&diags, &syms, 600);
        let names: Vec<&str> = attached.iter().map(|a| a.symbol.as_str()).collect();
        // Same-crate Theme wins over gpui::palette::Theme; bare ambiguous Widget omitted;
        // unique cross-crate public UniqueCoreType and explicit qualified other_b::Widget attached.
        assert!(names.contains(&"cli::app::run_app"));
        assert!(names.contains(&"cli::theme::Theme"));
        assert!(!names.contains(&"gpui::palette::Theme"));
        assert!(!names.contains(&"other_a::Widget"));
        assert!(names.contains(&"core::UniqueCoreType"));
        assert!(names.contains(&"other_b::Widget"));
    }

    #[test]
    fn attaches_credible_go_diagnostic_signatures_and_omits_unrelated_packages() {
        let make_go = |file: &str,
                       line: usize,
                       name: &str,
                       qname: &str,
                       kind: SymbolKind,
                       vis: Visibility,
                       sig: &str| SymbolEntry {
            id: format!("{file}::{name}"),
            name: name.into(),
            qualified_name: qname.into(),
            language: Language::Go,
            kind,
            visibility: vis,
            file: file.into(),
            line,
            signature: sig.into(),
            doc: None,
            members: vec![],
            provenance: Provenance::AstOnly,
        };

        let syms = vec![
            make_go(
                "pkg/cli/app.go",
                10,
                "Run",
                "cli.Run",
                SymbolKind::Function,
                Visibility::Public,
                "func Run()",
            ),
            make_go(
                "pkg/cli/calc.go",
                3,
                "ApplyDiscount",
                "cli.ApplyDiscount",
                SymbolKind::Function,
                Visibility::Public,
                "func ApplyDiscount(cents int) int",
            ),
            make_go(
                "pkg/billing/invoice.go",
                5,
                "Apply",
                "billing.Apply",
                SymbolKind::Function,
                Visibility::Public,
                "func Apply(cents int) int",
            ),
            make_go(
                "pkg/gui/view.go",
                8,
                "SampleView.Render",
                "gui.SampleView.Render",
                SymbolKind::Method,
                Visibility::Public,
                "func (d *SampleView) Render()",
            ),
            make_go(
                "pkg/gui/palette_test.go",
                12,
                "theme",
                "gui.theme",
                SymbolKind::Function,
                Visibility::Private,
                "func theme() int",
            ),
            make_go(
                "pkg/a/w.go",
                1,
                "Widget",
                "a.Widget",
                SymbolKind::Struct,
                Visibility::Public,
                "type Widget struct",
            ),
            make_go(
                "pkg/b/w.go",
                1,
                "Widget",
                "b.Widget",
                SymbolKind::Struct,
                Visibility::Public,
                "type Widget struct",
            ),
        ];

        let diags = vec![
            DiagnosticEntry {
                fingerprint: "g1".into(),
                language: Language::Go,
                severity: DiagnosticSeverity::Error,
                code: None,
                file: Some("pkg/cli/app.go".into()),
                line: Some(12),
                column: Some(5),
                message: "cannot use x (variable of type string) as int value in argument to ApplyDiscount".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
            DiagnosticEntry {
                fingerprint: "g2".into(),
                language: Language::Go,
                severity: DiagnosticSeverity::Error,
                code: None,
                file: Some("pkg/cli/app.go".into()),
                line: Some(13),
                column: Some(5),
                message: "not enough arguments in call to billing.Apply".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
            DiagnosticEntry {
                fingerprint: "g3".into(),
                language: Language::Go,
                severity: DiagnosticSeverity::Error,
                code: None,
                file: Some("pkg/cli/app.go".into()),
                line: Some(14),
                column: Some(5),
                message: "undefined: Render".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
            DiagnosticEntry {
                fingerprint: "g4".into(),
                language: Language::Go,
                severity: DiagnosticSeverity::Error,
                code: None,
                file: Some("pkg/cli/app.go".into()),
                line: Some(15),
                column: Some(5),
                message: "undefined: theme".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
            DiagnosticEntry {
                fingerprint: "g5".into(),
                language: Language::Go,
                severity: DiagnosticSeverity::Error,
                code: None,
                file: Some("pkg/cli/app.go".into()),
                line: Some(16),
                column: Some(5),
                message: "undefined: Widget".into(),
                patches: vec![],
                provenance: Provenance::CompilerVerified,
            },
        ];

        let attached = attach_relevant_signatures(&diags, &syms, 800);
        let names: Vec<&str> = attached.iter().map(|a| a.symbol.as_str()).collect();
        assert!(names.contains(&"cli.Run"));
        assert!(names.contains(&"cli.ApplyDiscount"));
        assert!(names.contains(&"billing.Apply"));
        assert!(!names.contains(&"gui.SampleView.Render"));
        assert!(!names.contains(&"gui.theme"));
        assert!(!names.contains(&"a.Widget"));
        assert!(!names.contains(&"b.Widget"));
    }
}
