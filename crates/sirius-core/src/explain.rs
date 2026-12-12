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
            sources.push(f.content);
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
                file_sha256,
            }
        })
        .collect()
}

pub fn attach_reference_counts(root: &Path, matches: Vec<SymbolEntry>) -> Vec<ExplainMatch> {
    if matches.is_empty() {
        return Vec::new();
    }

    let sources = load_workspace_sources(root);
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
}
