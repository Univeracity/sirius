use crate::artifacts::{bytes_short_sha256, file_short_sha256};
use crate::protocol::{
    ExplainMatch, ImpactRef, ImpactReferenceContext, ImpactReferenceGroup, Language, Provenance,
    SymbolEntry,
};
use crate::root::WorkspaceRoot;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

/// Ranks symbols against a user query (exact ID/name/qualified_name first, then suffix, then substring).
pub fn match_symbols(symbols: &[SymbolEntry], query: &str) -> Vec<SymbolEntry> {
    if source_anchor(query).is_some() {
        return match_lookup_symbols(symbols, query)
            .into_iter()
            .cloned()
            .collect();
    }
    let q_lower = query.to_ascii_lowercase();
    let mut scored: Vec<(u8, SymbolEntry)> = symbols
        .iter()
        .filter_map(|sym| {
            let short = short_leaf_name(&sym.name);
            let rank = if sym.id == query
                || sym.qualified_name == query
                || sym.name == query
                || short == query
            {
                0
            } else if sym.qualified_name.ends_with(&format!("::{query}"))
                || sym.qualified_name.ends_with(&format!(".{query}"))
                || sym.name.ends_with(&format!("::{query}"))
                || sym.name.ends_with(&format!(".{query}"))
            {
                1
            } else if sym.name.eq_ignore_ascii_case(query)
                || short.eq_ignore_ascii_case(query)
                || sym.qualified_name.eq_ignore_ascii_case(query)
            {
                2
            } else if sym.name.to_ascii_lowercase().contains(&q_lower)
                || sym.qualified_name.to_ascii_lowercase().contains(&q_lower)
            {
                3
            } else {
                return None;
            };
            Some((rank, sym.clone()))
        })
        .collect();

    scored.sort_by(|(ra, a), (rb, b)| {
        ra.cmp(rb)
            .then_with(|| a.visibility.cmp(&b.visibility))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });

    scored.into_iter().map(|(_, s)| s).collect()
}

pub(crate) fn source_anchor(query: &str) -> Option<(&str, usize)> {
    let (path, line) = query.rsplit_once(':')?;
    Some((path.strip_prefix("./").unwrap_or(path), line.parse().ok()?))
}

/// Semantic lookup accepts symbol boundaries and source anchors. Discovery can
/// still offer fuzzy suggestions through `match_symbols`.
pub(crate) fn match_lookup_symbols<'a>(
    symbols: &'a [SymbolEntry],
    query: &str,
) -> Vec<&'a SymbolEntry> {
    let rust_suffix = format!("::{query}");
    let go_suffix = format!(".{query}");
    let anchor = source_anchor(query);
    let qualified = query.contains("::") || query.contains('.');
    let mut best_rank = u8::MAX;
    let mut matched = Vec::new();
    for sym in symbols {
        let rank = if sym.id == query || anchor == Some((sym.file.as_str(), sym.line)) {
            0
        } else if sym.qualified_name == query && qualified {
            1
        } else if sym.name == query || (!qualified && short_leaf_name(&sym.name) == query) {
            2
        } else if sym.qualified_name.ends_with(&rust_suffix)
            || sym.qualified_name.ends_with(&go_suffix)
        {
            3
        } else {
            continue;
        };
        if rank < best_rank {
            matched.clear();
            best_rank = rank;
        }
        if rank == best_rank {
            matched.push(sym);
        }
    }
    matched
}

pub(crate) fn group_impact_references(references: Vec<ImpactRef>) -> Vec<ImpactReferenceGroup> {
    let mut grouped: BTreeMap<ImpactReferenceContext, Vec<[usize; 2]>> = BTreeMap::new();
    for reference in references {
        let context = ImpactReferenceContext {
            file: reference.file,
            enclosing_symbol: reference.enclosing_symbol,
            declaration: reference.declaration,
            is_test: reference.is_test,
            provenance: reference.provenance,
        };
        grouped
            .entry(context)
            .or_default()
            .push([reference.line, reference.column]);
    }
    grouped
        .into_iter()
        .map(|(mut context, positions)| {
            // Singleton groups keep a source anchor. Repeated sites share the
            // signature as evidence without copying it into each reference.
            if positions.len() == 1 {
                if let Some(declaration) = &mut context.declaration {
                    declaration.signature.clear();
                }
            }
            ImpactReferenceGroup { context, positions }
        })
        .collect()
}

pub fn attach_reference_counts_for_workspace(
    ws: &WorkspaceRoot,
    matches: Vec<SymbolEntry>,
) -> Vec<ExplainMatch> {
    attach_adapter_reference_counts(ws, matches, &BTreeMap::new())
}

/// Plain explain uses spelling counts. Include caller-only files using the
/// adapter handshake, and keep names in unrelated languages out of the estimate.
pub(crate) fn attach_adapter_reference_counts(
    ws: &WorkspaceRoot,
    matches: Vec<SymbolEntry>,
    extensions: &BTreeMap<Language, Vec<String>>,
) -> Vec<ExplainMatch> {
    let mut by_language = BTreeMap::<Language, Vec<String>>::new();
    let mut hashes = BTreeMap::new();
    let definitions: BTreeSet<_> = matches.iter().map(|sym| sym.file.as_str()).collect();
    for sym in &matches {
        if by_language.contains_key(&sym.language) {
            continue;
        }
        let suffixes: Vec<&str> = match &sym.language {
            Language::Rust => vec!["rs"],
            Language::Go => vec!["go"],
            Language::External(_) => extensions
                .get(&sym.language)
                .into_iter()
                .flatten()
                .map(|ext| ext.trim_start_matches('.'))
                .chain(
                    matches
                        .iter()
                        .filter(|other| other.language == sym.language)
                        .filter_map(|other| Path::new(&other.file).extension()?.to_str()),
                )
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        };
        let collected = ws
            .collect_source_files(
                None,
                &suffixes,
                |name| {
                    name.starts_with('.')
                        || matches!(
                            name,
                            "target" | "vendor" | "node_modules" | "venv" | "__pycache__"
                        )
                },
                |_| false,
                0,
            )
            .unwrap_or_default();
        let sources = by_language.entry(sym.language.clone()).or_default();
        for f in collected.files {
            if definitions.contains(f.rel_path.as_str()) {
                hashes.insert(f.rel_path, bytes_short_sha256(f.content.as_bytes()));
            }
            sources.push(strip_comments_and_strings(&f.content, &sym.language));
        }
    }

    matches
        .into_iter()
        .map(|sym| {
            let leaf = short_leaf_name(&sym.name);
            let total = count_identifier_occurrences(&by_language[&sym.language], leaf);
            let direct_reference_count =
                total.saturating_sub(usize::from(hashes.contains_key(&sym.file)));
            let file_sha256 = hashes.get(&sym.file).cloned().or_else(|| {
                ws.read_rel_file_to_string(Path::new(&sym.file))
                    .ok()
                    .flatten()
                    .map(|c| bytes_short_sha256(c.as_bytes()))
            });
            ExplainMatch {
                symbol: sym,
                direct_reference_count,
                reference_provenance: Provenance::AstOnly,
                reference_count_kind: Some("lexical_name_occurrences".to_string()),
                file_sha256,
            }
        })
        .collect()
}

pub fn attach_reference_counts(root: &Path, matches: Vec<SymbolEntry>) -> Vec<ExplainMatch> {
    if matches.is_empty() {
        return Vec::new();
    }

    let sources: Vec<String> = load_workspace_sources(root)
        .into_iter()
        .map(|s| strip_comments_and_strings(&s, &Language::Rust))
        .collect();
    matches
        .into_iter()
        .map(|sym| {
            let leaf = short_leaf_name(&sym.name);
            let total = count_identifier_occurrences(&sources, leaf);
            // Subtract 1 for the defining occurrence when present.
            let direct_reference_count = total.saturating_sub(1);
            let file_sha256 = file_short_sha256(&root.join(&sym.file));
            ExplainMatch {
                symbol: sym,
                direct_reference_count,
                reference_provenance: Provenance::AstOnly,
                reference_count_kind: Some("lexical_name_occurrences".to_string()),
                file_sha256,
            }
        })
        .collect()
}

fn short_leaf_name(name: &str) -> &str {
    let after_colon = name.rsplit("::").next().unwrap_or(name);
    after_colon.rsplit('.').next().unwrap_or(after_colon)
}

fn load_workspace_sources(root: &Path) -> Vec<String> {
    let mut texts = Vec::new();
    for entry in WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            if e.file_type().is_dir() {
                return !name.starts_with('.')
                    && name != "target"
                    && name != "vendor"
                    && name != "node_modules";
            }
            true
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry.path().extension().and_then(|e| e.to_str());
        if matches!(ext, Some("rs") | Some("go")) {
            if let Ok(content) = fs::read_to_string(entry.path()) {
                texts.push(content);
            }
        }
    }
    texts
}

/// Strips comments and string literals while replacing them with spaces so
/// lexical identifier occurrence counts never include comments or string text.
/// Preserves interpolated code expressions inside TypeScript `${...}` template
/// literals and Python f-strings (`{...}`).
pub(crate) fn strip_comments_and_strings(src: &str, lang: &Language) -> String {
    let is_python = matches!(lang, Language::External(name) if name == "python");
    let is_rust = matches!(lang, Language::Rust);
    let is_ts = matches!(lang, Language::External(name) if name == "typescript");
    let is_csharp = matches!(lang, Language::External(name) if name == "csharp");
    let is_cpp = matches!(lang, Language::External(name) if name == "cpp");
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(len);
    let mut i = 0;

    let copy_balanced_braces = |bytes: &[u8], i: &mut usize, out: &mut Vec<u8>| {
        let mut depth = 1usize;
        out.push(b' ');
        while *i < bytes.len() && depth > 0 {
            match bytes[*i] {
                b'{' => {
                    depth += 1;
                    out.push(b'{');
                    *i += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth > 0 {
                        out.push(b'}');
                    } else {
                        out.push(b' ');
                    }
                    *i += 1;
                }
                b'"' | b'\'' => {
                    let q = bytes[*i];
                    *i += 1;
                    while *i < bytes.len() && bytes[*i] != b'\n' {
                        if bytes[*i] == b'\\' && *i + 1 < bytes.len() {
                            *i += 2;
                            continue;
                        }
                        if bytes[*i] == q {
                            *i += 1;
                            break;
                        }
                        *i += 1;
                    }
                    out.push(b' ');
                }
                b => {
                    out.push(b);
                    *i += 1;
                }
            }
        }
    };

    while i < len {
        if is_python {
            // Python `#` line comments
            if bytes[i] == b'#' {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                out.push(b' ');
                continue;
            }
            // Detect Python string prefix (f/r/b/u combinations) before a quote
            let mut prefix_end = i;
            let mut is_fstring = false;
            if (i == 0 || !is_ident_byte(bytes[i - 1]))
                && matches!(
                    bytes[i],
                    b'f' | b'F' | b'r' | b'R' | b'b' | b'B' | b'u' | b'U'
                )
            {
                let mut k = i;
                while k < len
                    && k - i < 2
                    && matches!(
                        bytes[k],
                        b'f' | b'F' | b'r' | b'R' | b'b' | b'B' | b'u' | b'U'
                    )
                {
                    if matches!(bytes[k], b'f' | b'F') {
                        is_fstring = true;
                    }
                    k += 1;
                }
                if k < len && (bytes[k] == b'"' || bytes[k] == b'\'') {
                    prefix_end = k;
                } else {
                    is_fstring = false;
                }
            }
            if prefix_end < len && (bytes[prefix_end] == b'"' || bytes[prefix_end] == b'\'') {
                i = prefix_end;
                let q = bytes[i];
                let triple = i + 2 < len && bytes[i + 1] == q && bytes[i + 2] == q;
                i += if triple { 3 } else { 1 };
                while i < len && (triple || bytes[i] != b'\n') {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if is_fstring && bytes[i] == b'{' {
                        if i + 1 < len && bytes[i + 1] == b'{' {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        copy_balanced_braces(bytes, &mut i, &mut out);
                        continue;
                    }
                    if triple {
                        if i + 2 < len && bytes[i] == q && bytes[i + 1] == q && bytes[i + 2] == q {
                            i += 3;
                            break;
                        }
                    } else if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    if bytes[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
                out.push(b' ');
                continue;
            }
            out.push(bytes[i]);
            i += 1;
            continue;
        }

        // C-family / Go / Rust / TypeScript / C#: `//` line comment
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(b' ');
            continue;
        }
        // `/* ... */` block comment (supporting nesting for Rust)
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if is_rust && bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
            }
            out.push(b' ');
            continue;
        }
        // Rust raw strings: `r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`
        if is_rust && (i == 0 || !is_ident_byte(bytes[i - 1])) {
            let mut k = i;
            if k + 1 < len && matches!(bytes[k], b'b' | b'c') && bytes[k + 1] == b'r' {
                k += 1;
            }
            if k < len && bytes[k] == b'r' {
                let mut h = k + 1;
                while h < len && bytes[h] == b'#' {
                    h += 1;
                }
                if h < len && bytes[h] == b'"' {
                    let hashes = h - (k + 1);
                    i = h + 1;
                    while i < len {
                        if bytes[i] == b'"' {
                            let mut matched = 0usize;
                            while matched < hashes
                                && i + 1 + matched < len
                                && bytes[i + 1 + matched] == b'#'
                            {
                                matched += 1;
                            }
                            if matched == hashes {
                                i += 1 + hashes;
                                break;
                            }
                        }
                        if bytes[i] == b'\n' {
                            out.push(b'\n');
                        }
                        i += 1;
                    }
                    out.push(b' ');
                    continue;
                }
            }
        }
        // C++ raw string literals: `R"delim(...)delim"`
        if is_cpp
            && bytes[i] == b'R'
            && i + 1 < len
            && bytes[i + 1] == b'"'
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
        {
            let delim_start = i + 2;
            let mut p = delim_start;
            while p < len && p - delim_start <= 16 && bytes[p] != b'(' && bytes[p] != b'\n' {
                p += 1;
            }
            if p < len && bytes[p] == b'(' {
                let delim = &bytes[delim_start..p];
                i = p + 1;
                while i < len {
                    if bytes[i] == b')'
                        && i + 1 + delim.len() < len
                        && &bytes[i + 1..i + 1 + delim.len()] == delim
                        && bytes[i + 1 + delim.len()] == b'"'
                    {
                        i += 2 + delim.len();
                        break;
                    }
                    if bytes[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
                out.push(b' ');
                continue;
            }
        }
        // C# raw string literals `"""..."""` (3+ quotes) and verbatim strings `@"..."`
        if is_csharp && bytes[i] == b'@' && i + 1 < len && bytes[i + 1] == b'"' {
            i += 2;
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push(b'\n');
                }
                i += 1;
            }
            out.push(b' ');
            continue;
        }
        if is_csharp
            && bytes[i] == b'"'
            && i + 2 < len
            && bytes[i + 1] == b'"'
            && bytes[i + 2] == b'"'
        {
            let mut quotes = 0usize;
            while i + quotes < len && bytes[i + quotes] == b'"' {
                quotes += 1;
            }
            i += quotes;
            while i < len {
                if bytes[i] == b'"' {
                    let mut run = 0usize;
                    while i + run < len && bytes[i + run] == b'"' {
                        run += 1;
                    }
                    if run >= quotes {
                        i += run;
                        break;
                    }
                    i += run;
                    continue;
                }
                if bytes[i] == b'\n' {
                    out.push(b'\n');
                }
                i += 1;
            }
            out.push(b' ');
            continue;
        }
        // Double-quoted strings (multi-line allowed in Rust; single-line otherwise)
        if bytes[i] == b'"' {
            i += 1;
            while i < len && (is_rust || bytes[i] != b'\n') {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push(b'\n');
                }
                i += 1;
            }
            out.push(b' ');
            continue;
        }
        // Backtick raw/template strings (Go / TS — preserve TS `${...}` expressions)
        if bytes[i] == b'`' && !is_rust {
            i += 1;
            while i < len {
                if is_ts && bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if is_ts && bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                    i += 2;
                    copy_balanced_braces(bytes, &mut i, &mut out);
                    continue;
                }
                if bytes[i] == b'`' {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push(b'\n');
                }
                i += 1;
            }
            out.push(b' ');
            continue;
        }
        // Single-quoted strings/chars (skip lifetimes `'a` in Rust!)
        if bytes[i] == b'\'' {
            if is_rust {
                // In Rust, `'a` is a lifetime unless closed on this line like `'x'` or `'\n'`.
                let is_char_lit = (i + 2 < len && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'')
                    || (i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'');
                if !is_char_lit {
                    out.push(bytes[i]);
                    i += 1;
                    continue;
                }
            }
            i += 1;
            while i < len && bytes[i] != b'\n' {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(b' ');
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8(out).unwrap_or_else(|_| src.to_string())
}

pub fn count_identifier_occurrences(sources: &[String], ident: &str) -> usize {
    if ident.is_empty() {
        return 0;
    }
    let bytes = ident.as_bytes();
    let mut count = 0usize;
    for src in sources {
        let sbytes = src.as_bytes();
        let mut pos = 0usize;
        while let Some(idx) = src[pos..].find(ident) {
            let abs = pos + idx;
            let before_ok = abs == 0 || !is_ident_byte(sbytes[abs - 1]);
            let after_idx = abs + bytes.len();
            let after_ok = after_idx >= sbytes.len() || !is_ident_byte(sbytes[after_idx]);
            if before_ok && after_ok {
                count += 1;
            }
            pos = abs + bytes.len();
        }
    }
    count
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Language, SymbolKind, Visibility};

    #[test]
    fn ranks_exact_match_above_substring() {
        let syms = vec![
            SymbolEntry {
                id: "a.rs::pack_with_budget_extra".into(),
                name: "pack_with_budget_extra".into(),
                qualified_name: "core::pack_with_budget_extra".into(),
                language: Language::Rust,
                kind: SymbolKind::Function,
                visibility: Visibility::Public,
                file: "a.rs".into(),
                line: 1,
                signature: "pub fn pack_with_budget_extra()".into(),
                doc: None,
                members: vec![],
                provenance: Provenance::AstOnly,
            },
            SymbolEntry {
                id: "b.rs::pack_with_budget".into(),
                name: "pack_with_budget".into(),
                qualified_name: "core::pack_with_budget".into(),
                language: Language::Rust,
                kind: SymbolKind::Function,
                visibility: Visibility::Public,
                file: "b.rs".into(),
                line: 2,
                signature: "pub fn pack_with_budget()".into(),
                doc: None,
                members: vec![],
                provenance: Provenance::AstOnly,
            },
        ];

        let matched = match_symbols(&syms, "pack_with_budget");
        assert_eq!(matched.len(), 2);
        assert_eq!(matched[0].name, "pack_with_budget");
        let exact = match_lookup_symbols(&syms, "pack_with_budget");
        assert_eq!(exact, vec![&syms[1]]);
        assert!(match_lookup_symbols(&syms, "pack_with").is_empty());
        assert_eq!(match_lookup_symbols(&syms, "b.rs:2"), vec![&syms[1]]);
    }

    #[test]
    fn lookup_exposes_ambiguous_names_and_never_matches_mid_segment() {
        let mut symbols = Vec::new();
        for (file, name, qualified_name) in [
            ("a.rs", "Matcher::find_at", "first::Matcher::find_at"),
            ("b.rs", "Matcher::find_at", "second::Matcher::find_at"),
            (
                "c.rs",
                "RegexMatcher::find_at",
                "regex::RegexMatcher::find_at",
            ),
        ] {
            symbols.push(SymbolEntry {
                id: format!("{file}::{name}"),
                name: name.into(),
                qualified_name: qualified_name.into(),
                language: Language::Rust,
                kind: SymbolKind::Method,
                visibility: Visibility::Public,
                file: file.into(),
                line: 1,
                signature: "fn find_at(&self)".into(),
                doc: None,
                members: Vec::new(),
                provenance: Provenance::AstOnly,
            });
        }
        assert_eq!(
            match_lookup_symbols(&symbols, "Matcher::find_at"),
            vec![&symbols[0], &symbols[1]]
        );
        assert_eq!(
            match_lookup_symbols(&symbols, "second::Matcher::find_at"),
            vec![&symbols[1]]
        );
        assert!(match_lookup_symbols(&symbols[2..], "Matcher::find_at").is_empty());
    }

    #[test]
    fn counts_whole_identifier_boundaries() {
        let srcs = vec!["fn foo() { foo(); foobar(); _foo(); }".to_string()];
        assert_eq!(count_identifier_occurrences(&srcs, "foo"), 2);
    }

    #[test]
    fn strips_comments_and_strings_for_lexical_counts() {
        let rust_src = r#"
// foo in line comment
/* nested /* foo */ foo */
pub fn foo<'a>(s: &'a str) -> &'a str {
    let label = "foo in string";
    let ch = 'f';
    foo(s)
}
"#;
        let rust_clean = strip_comments_and_strings(rust_src, &Language::Rust);
        assert_eq!(count_identifier_occurrences(&[rust_clean], "foo"), 2);

        let go_src = r#"
// foo in comment
/* foo in block */
func foo() string {
    a := "foo"
    b := `foo raw`
    return foo()
}
"#;
        let go_clean = strip_comments_and_strings(go_src, &Language::Go);
        assert_eq!(count_identifier_occurrences(&[go_clean], "foo"), 2);

        let py_src = "# foo comment\ndef foo():\n    doc = \"\"\"foo in docstring\"\"\"\n    s = 'foo'\n    f = f\"foo {foo()} {{foo}}\"\n    return foo()\n";
        let py_clean = strip_comments_and_strings(py_src, &Language::External("python".into()));
        assert_eq!(count_identifier_occurrences(&[py_clean], "foo"), 3);

        let rust_raw = "fn foo() { let a = r#\"foo\nfoo\"#; let b = \"multi\nfoo\"; foo(); }";
        let rust_raw_clean = strip_comments_and_strings(rust_raw, &Language::Rust);
        assert_eq!(count_identifier_occurrences(&[rust_raw_clean], "foo"), 2);

        let ts_tpl = "function foo() { return `foo ${foo()}`; }";
        let ts_clean = strip_comments_and_strings(ts_tpl, &Language::External("typescript".into()));
        assert_eq!(count_identifier_occurrences(&[ts_clean], "foo"), 2);

        let cs_raw =
            "class C { void foo() { var a = @\"foo\nfoo\"; var b = \"\"\"\nfoo\n\"\"\"; foo(); } }";
        let cs_clean = strip_comments_and_strings(cs_raw, &Language::External("csharp".into()));
        assert_eq!(count_identifier_occurrences(&[cs_clean], "foo"), 2);

        let cpp_raw = "void foo() { const char* s = R\"tag(foo\nfoo)tag\"; foo(); }";
        let cpp_clean = strip_comments_and_strings(cpp_raw, &Language::External("cpp".into()));
        assert_eq!(count_identifier_occurrences(&[cpp_clean], "foo"), 2);
    }
}
