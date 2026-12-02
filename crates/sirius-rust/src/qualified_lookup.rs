use crate::cargo_metadata::read_metadata;
use crate::impact::{file_uri_to_path, find_ident_column_zero};
use crate::sigs::collect_rust_lookup_symbols_at;
use serde_json::Value;
use sirius_core::adapter::SigsOptions;
use sirius_core::protocol::SymbolEntry;
use sirius_core::root::WorkspaceRoot;
use std::collections::BTreeSet;
use std::path::Path;

pub(crate) fn path_segments(query: &str) -> Option<Vec<String>> {
    let path = syn::parse_str::<syn::Path>(query).ok()?;
    path.segments
        .into_iter()
        .map(|segment| {
            matches!(segment.arguments, syn::PathArguments::None).then(|| segment.ident.to_string())
        })
        .collect()
}

pub(crate) fn resolve(
    workspace: &WorkspaceRoot,
    opts: &SigsOptions,
    query: &str,
) -> Result<Vec<SymbolEntry>, String> {
    let Some((crate_name, suffix)) = path_segments(query)
        .filter(|segments| segments.len() >= 2)
        .and_then(|segments| {
            let (name, suffix) = segments.split_first()?;
            Some((name.trim_start_matches("r#").to_owned(), suffix.join("::")))
        })
    else {
        return Ok(Vec::new());
    };
    if workspace.rust_manifest.is_none() {
        return Ok(Vec::new());
    }

    let meta = read_metadata(workspace, true)?;
    let mut roots = BTreeSet::new();
    for package in meta.packages {
        if !meta.workspace_members.contains(&package.id) {
            continue;
        }
        for target in package.targets {
            if target.name == crate_name
                && target.kind.iter().any(|kind| {
                    matches!(
                        kind.as_str(),
                        "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro"
                    )
                })
            {
                if let Ok(rel) = Path::new(&target.src_path).strip_prefix(&workspace.root) {
                    roots.insert(rel.to_string_lossy().into_owned());
                }
            }
        }
    }

    let mut targets = Vec::new();
    for file in roots {
        let probe = format!("crate::{suffix}");
        for location in crate::daemon::query_qualified_definition(workspace, &file, &probe)? {
            for symbol in symbols_at_definition(workspace, opts, &location)? {
                if !targets.contains(&symbol) {
                    targets.push(symbol);
                }
            }
        }
    }
    workspace.verify_unchanged()?;
    Ok(targets)
}

fn symbols_at_definition(
    workspace: &WorkspaceRoot,
    opts: &SigsOptions,
    location: &Value,
) -> Result<Vec<SymbolEntry>, String> {
    let uri = location.get("uri").or_else(|| location.get("targetUri"));
    let range = location
        .get("range")
        .or_else(|| location.get("targetSelectionRange"));
    let Some((path, line, column)) = (|| {
        let path = file_uri_to_path(uri?.as_str()?)?;
        let start = range?.get("start")?;
        let line = usize::try_from(start.get("line")?.as_u64()?)
            .ok()?
            .checked_add(1)?;
        let column = usize::try_from(start.get("character")?.as_u64()?).ok()?;
        Some((path, line, column))
    })() else {
        return Ok(Vec::new());
    };
    let Ok(file) = path
        .strip_prefix("/proc/self/cwd")
        .or_else(|_| path.strip_prefix(&workspace.root))
    else {
        return Ok(Vec::new());
    };
    let Some(file_str) = file.to_str() else {
        return Ok(Vec::new());
    };
    let indexed = collect_rust_lookup_symbols_at(workspace, opts, file_str)?.items;
    if indexed.is_empty() {
        return Ok(Vec::new());
    }
    let Some(source) = workspace.read_rel_file_to_string(file)? else {
        return Ok(Vec::new());
    };
    let Some(source_line) = source.lines().nth(line - 1) else {
        return Ok(Vec::new());
    };
    Ok(indexed
        .into_iter()
        .filter(|symbol| {
            if symbol.line != line {
                return false;
            }
            let name = symbol.name.rsplit("::").next().unwrap_or(&symbol.name);
            find_ident_column_zero(&source, line, name)
                .is_some_and(|col| source_line[..col].encode_utf16().count() == column)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::path_segments;

    #[test]
    fn accepts_only_identifier_segments_in_probe_paths() {
        let segments = path_segments("::actual_api::r#type::call").unwrap();
        assert_eq!(segments, ["actual_api", "r#type", "call"]);
        for invalid in [
            "crate::T::<u8>",
            "crate::x()",
            "crate::x; use crate::y",
            "../crate::x",
        ] {
            assert!(path_segments(invalid).is_none(), "accepted {invalid}");
        }
    }
}
