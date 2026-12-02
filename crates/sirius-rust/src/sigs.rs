use quote::ToTokens;
use sirius_core::adapter::{CollectedItems, SigsOptions};
use sirius_core::protocol::{Language, Provenance, SymbolEntry, SymbolKind, Visibility};
use sirius_core::root::WorkspaceRoot;
use std::path::Path;
use syn::{Attribute, Expr, Fields, Item, Lit, Meta, Visibility as SynVis};

pub fn collect_rust_sigs(
    workspace: &WorkspaceRoot,
    opts: &SigsOptions,
) -> Result<CollectedItems<SymbolEntry>, String> {
    collect_rust_symbols(workspace, opts, false)
}

pub(crate) fn collect_rust_lookup_symbols(
    workspace: &WorkspaceRoot,
    opts: &SigsOptions,
) -> Result<CollectedItems<SymbolEntry>, String> {
    collect_rust_symbols(workspace, opts, true)
}

pub(crate) fn collect_rust_lookup_symbols_at(
    workspace: &WorkspaceRoot,
    opts: &SigsOptions,
    file: &str,
) -> Result<CollectedItems<SymbolEntry>, String> {
    let path = Path::new(file);
    if !matches!(path.extension(), Some(ext) if ext == "rs")
        || (!opts.include_tests && is_test_path(path))
        || file
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || path.parent().is_some_and(|parent| {
            parent
                .iter()
                .any(|dir| skip_rust_source_dir(&dir.to_string_lossy()))
        })
    {
        return Ok(CollectedItems::default());
    }
    if !workspace.has_rel_regular_file(path)? {
        return Ok(CollectedItems::default());
    }
    let Some(src) = workspace.read_rel_file_to_string(path)? else {
        return Ok(CollectedItems::default());
    };
    let Ok(ast) = syn::parse_file(&src) else {
        return Ok(CollectedItems::default());
    };
    let mut symbols = Vec::new();
    extract_items(
        &ast.items,
        file,
        &module_prefix_from_rel(file),
        opts.include_tests,
        true,
        &mut symbols,
    );
    Ok(symbols.into())
}

fn skip_rust_source_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "target" | "vendor" | "node_modules")
}

fn collect_rust_symbols(
    workspace: &WorkspaceRoot,
    opts: &SigsOptions,
    include_trait_methods: bool,
) -> Result<CollectedItems<SymbolEntry>, String> {
    let collected = workspace.collect_source_files(
        opts.scope.as_deref(),
        &["rs"],
        skip_rust_source_dir,
        |rel| !opts.include_tests && is_test_path(Path::new(rel)),
        crate::MAX_AST_WARNINGS,
    )?;

    let explicit_file = collected.explicit_file;
    let mut warnings = collected.warnings;
    let mut suppressed_warnings = collected.suppressed_warnings;
    let mut symbols = Vec::new();

    for src_file in collected.files {
        let rel = src_file.rel_path;
        let src = src_file.content;
        let file = match syn::parse_file(&src) {
            Ok(file) => file,
            Err(err) => {
                if explicit_file {
                    return Err(format!("failed to parse Rust AST in {rel}: {err}"));
                }
                crate::push_bounded_warning(
                    &mut warnings,
                    &mut suppressed_warnings,
                    format!("skipped {rel}: parse error: {err}"),
                );
                continue;
            }
        };
        let mod_prefix = module_prefix_from_rel(&rel);
        extract_items(
            &file.items,
            &rel,
            &mod_prefix,
            opts.include_tests,
            include_trait_methods,
            &mut symbols,
        );
    }

    symbols.sort_by(|a, b| {
        a.visibility
            .cmp(&b.visibility)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });

    crate::finalize_bounded_warnings(&mut warnings, suppressed_warnings);
    Ok(CollectedItems {
        items: symbols,
        warnings,
        ..Default::default()
    })
}

fn is_test_path(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str().to_string_lossy() == "tests")
}

fn has_cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        format_tokens(attr).contains("test")
    })
}

fn module_prefix_from_rel(rel: &str) -> String {
    let trimmed = rel.trim_end_matches(".rs");
    let parts: Vec<&str> = trimmed
        .split('/')
        .filter(|p| !p.is_empty() && *p != "crates" && *p != "src" && *p != "lib" && *p != "mod")
        .collect();
    parts.join("::").replace('-', "_")
}

fn extract_items(
    items: &[Item],
    rel: &str,
    mod_prefix: &str,
    include_tests: bool,
    include_trait_methods: bool,
    out: &mut Vec<SymbolEntry>,
) {
    for item in items {
        match item {
            Item::Fn(f) => {
                if !include_tests && has_cfg_test(&f.attrs) {
                    continue;
                }
                let name = f.sig.ident.to_string();
                let vis = map_vis(&f.vis);
                let vis_prefix = vis_str(&f.vis);
                let sig = format!("{vis_prefix}{}", format_tokens(&f.sig));
                out.push(SymbolEntry {
                    id: format!("{rel}::{name}"),
                    qualified_name: qualify(mod_prefix, &name),
                    name,
                    language: Language::Rust,
                    kind: SymbolKind::Function,
                    visibility: vis,
                    file: rel.to_string(),
                    line: f.sig.ident.span().start().line,
                    signature: sig,
                    doc: first_doc_line(&f.attrs),
                    members: Vec::new(),
                    provenance: Provenance::AstOnly,
                });
            }
            Item::Struct(s) => {
                if !include_tests && has_cfg_test(&s.attrs) {
                    continue;
                }
                let name = s.ident.to_string();
                let vis = map_vis(&s.vis);
                let generics = format_tokens(&s.generics);
                let sig = format!("{}struct {name}{generics}", vis_str(&s.vis));
                let members = extract_fields(&s.fields);
                out.push(SymbolEntry {
                    id: format!("{rel}::{name}"),
                    qualified_name: qualify(mod_prefix, &name),
                    name,
                    language: Language::Rust,
                    kind: SymbolKind::Struct,
                    visibility: vis,
                    file: rel.to_string(),
                    line: s.ident.span().start().line,
                    signature: sig,
                    doc: first_doc_line(&s.attrs),
                    members,
                    provenance: Provenance::AstOnly,
                });
            }
            Item::Enum(e) => {
                if !include_tests && has_cfg_test(&e.attrs) {
                    continue;
                }
                let name = e.ident.to_string();
                let vis = map_vis(&e.vis);
                let generics = format_tokens(&e.generics);
                let sig = format!("{}enum {name}{generics}", vis_str(&e.vis));
                let members = e
                    .variants
                    .iter()
                    .map(|v| {
                        let vname = v.ident.to_string();
                        match &v.fields {
                            Fields::Unit => vname,
                            Fields::Unnamed(_) => format!("{vname}{}", format_tokens(&v.fields)),
                            Fields::Named(_) => format!("{vname} {}", format_tokens(&v.fields)),
                        }
                    })
                    .collect();
                out.push(SymbolEntry {
                    id: format!("{rel}::{name}"),
                    qualified_name: qualify(mod_prefix, &name),
                    name,
                    language: Language::Rust,
                    kind: SymbolKind::Enum,
                    visibility: vis,
                    file: rel.to_string(),
                    line: e.ident.span().start().line,
                    signature: sig,
                    doc: first_doc_line(&e.attrs),
                    members,
                    provenance: Provenance::AstOnly,
                });
            }
            Item::Trait(t) => {
                if !include_tests && has_cfg_test(&t.attrs) {
                    continue;
                }
                let name = t.ident.to_string();
                let vis = map_vis(&t.vis);
                let generics = format_tokens(&t.generics);
                let supertraits = if t.supertraits.is_empty() {
                    String::new()
                } else {
                    format!(": {}", format_tokens(&t.supertraits))
                };
                let sig = format!("{}trait {name}{generics}{supertraits}", vis_str(&t.vis));
                let members = t
                    .items
                    .iter()
                    .filter_map(|ti| match ti {
                        syn::TraitItem::Fn(m) => Some(format_tokens(&m.sig)),
                        syn::TraitItem::Type(ty) => Some(format!("type {}", ty.ident)),
                        syn::TraitItem::Const(c) => {
                            Some(format!("const {}: {}", c.ident, format_tokens(&c.ty)))
                        }
                        _ => None,
                    })
                    .collect();
                if include_trait_methods {
                    for member in &t.items {
                        let syn::TraitItem::Fn(method) = member else {
                            continue;
                        };
                        if !include_tests && has_cfg_test(&method.attrs) {
                            continue;
                        }
                        let method_name = format!("{name}::{}", method.sig.ident);
                        out.push(SymbolEntry {
                            id: format!("{rel}::{method_name}"),
                            qualified_name: qualify(mod_prefix, &method_name),
                            name: method_name,
                            language: Language::Rust,
                            kind: SymbolKind::Method,
                            visibility: vis,
                            file: rel.to_string(),
                            line: method.sig.ident.span().start().line,
                            signature: format!("{sig} {{ {} }}", format_tokens(&method.sig)),
                            doc: first_doc_line(&method.attrs),
                            members: Vec::new(),
                            provenance: Provenance::AstOnly,
                        });
                    }
                }
                out.push(SymbolEntry {
                    id: format!("{rel}::{name}"),
                    qualified_name: qualify(mod_prefix, &name),
                    name,
                    language: Language::Rust,
                    kind: SymbolKind::Trait,
                    visibility: vis,
                    file: rel.to_string(),
                    line: t.ident.span().start().line,
                    signature: sig,
                    doc: first_doc_line(&t.attrs),
                    members,
                    provenance: Provenance::AstOnly,
                });
            }
            Item::Type(ty) => {
                let name = ty.ident.to_string();
                let vis = map_vis(&ty.vis);
                let sig = format!(
                    "{}type {}{} = {}",
                    vis_str(&ty.vis),
                    name,
                    format_tokens(&ty.generics),
                    format_tokens(&ty.ty)
                );
                out.push(SymbolEntry {
                    id: format!("{rel}::{name}"),
                    qualified_name: qualify(mod_prefix, &name),
                    name,
                    language: Language::Rust,
                    kind: SymbolKind::TypeAlias,
                    visibility: vis,
                    file: rel.to_string(),
                    line: ty.ident.span().start().line,
                    signature: sig,
                    doc: first_doc_line(&ty.attrs),
                    members: Vec::new(),
                    provenance: Provenance::AstOnly,
                });
            }
            Item::Const(c) => {
                let name = c.ident.to_string();
                let vis = map_vis(&c.vis);
                let sig = format!(
                    "{}const {}: {}",
                    vis_str(&c.vis),
                    name,
                    format_tokens(&c.ty)
                );
                out.push(SymbolEntry {
                    id: format!("{rel}::{name}"),
                    qualified_name: qualify(mod_prefix, &name),
                    name,
                    language: Language::Rust,
                    kind: SymbolKind::Const,
                    visibility: vis,
                    file: rel.to_string(),
                    line: c.ident.span().start().line,
                    signature: sig,
                    doc: first_doc_line(&c.attrs),
                    members: Vec::new(),
                    provenance: Provenance::AstOnly,
                });
            }
            Item::Static(st) => {
                let name = st.ident.to_string();
                let vis = map_vis(&st.vis);
                let sig = format!(
                    "{}static {}: {}",
                    vis_str(&st.vis),
                    name,
                    format_tokens(&st.ty)
                );
                out.push(SymbolEntry {
                    id: format!("{rel}::{name}"),
                    qualified_name: qualify(mod_prefix, &name),
                    name,
                    language: Language::Rust,
                    kind: SymbolKind::Static,
                    visibility: vis,
                    file: rel.to_string(),
                    line: st.ident.span().start().line,
                    signature: sig,
                    doc: first_doc_line(&st.attrs),
                    members: Vec::new(),
                    provenance: Provenance::AstOnly,
                });
            }
            Item::Impl(imp) => {
                if !include_tests && has_cfg_test(&imp.attrs) {
                    continue;
                }
                let self_ty = format_tokens(&imp.self_ty);
                let trait_prefix = imp
                    .trait_
                    .as_ref()
                    .map(|(_, path, _)| format!("{} for ", format_tokens(path)))
                    .unwrap_or_default();
                let is_trait_impl = imp.trait_.is_some();

                for impl_item in &imp.items {
                    if let syn::ImplItem::Fn(m) = impl_item {
                        let mname = m.sig.ident.to_string();
                        let vis = if is_trait_impl {
                            Visibility::Public
                        } else {
                            map_vis(&m.vis)
                        };
                        let name = format!("{self_ty}::{mname}");
                        let sig = format!(
                            "impl {trait_prefix}{self_ty} {{ {}{} }}",
                            vis_str(&m.vis),
                            format_tokens(&m.sig)
                        );
                        out.push(SymbolEntry {
                            id: format!("{rel}::{name}"),
                            qualified_name: qualify(mod_prefix, &name),
                            name,
                            language: Language::Rust,
                            kind: SymbolKind::Method,
                            visibility: vis,
                            file: rel.to_string(),
                            line: m.sig.ident.span().start().line,
                            signature: sig,
                            doc: first_doc_line(&m.attrs),
                            members: Vec::new(),
                            provenance: Provenance::AstOnly,
                        });
                    }
                }
            }
            Item::Mod(m) => {
                if !include_tests && has_cfg_test(&m.attrs) {
                    continue;
                }
                if let Some((_, inner)) = &m.content {
                    let sub_prefix = qualify(mod_prefix, &m.ident.to_string());
                    extract_items(
                        inner,
                        rel,
                        &sub_prefix,
                        include_tests,
                        include_trait_methods,
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

fn extract_fields(fields: &Fields) -> Vec<String> {
    match fields {
        Fields::Named(named) => named
            .named
            .iter()
            .map(|f| {
                let ident = f
                    .ident
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                format!("{}{ident}: {}", vis_str(&f.vis), format_tokens(&f.ty))
            })
            .collect(),
        Fields::Unnamed(unnamed) => unnamed
            .unnamed
            .iter()
            .enumerate()
            .map(|(i, f)| format!("{}{i}: {}", vis_str(&f.vis), format_tokens(&f.ty)))
            .collect(),
        Fields::Unit => Vec::new(),
    }
}

fn qualify(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}::{name}")
    }
}

fn map_vis(vis: &SynVis) -> Visibility {
    match vis {
        SynVis::Public(_) => Visibility::Public,
        SynVis::Restricted(_) => Visibility::Crate,
        SynVis::Inherited => Visibility::Private,
    }
}

fn vis_str(vis: &SynVis) -> String {
    match vis {
        SynVis::Public(_) => "pub ".to_string(),
        SynVis::Restricted(_) => format!("{} ", format_tokens(vis)),
        SynVis::Inherited => String::new(),
    }
}

fn first_doc_line(attrs: &[Attribute]) -> Option<String> {
    for attr in attrs {
        if !attr.path().is_ident("doc") {
            continue;
        }
        if let Meta::NameValue(nv) = &attr.meta {
            if let Expr::Lit(expr_lit) = &nv.value {
                if let Lit::Str(lit_str) = &expr_lit.lit {
                    let line = lit_str.value().trim().to_string();
                    if !line.is_empty() {
                        return Some(line);
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn format_tokens<T: ToTokens>(node: &T) -> String {
    let raw = node.to_token_stream().to_string();
    normalize_rust_tokens(&raw)
}

fn normalize_rust_tokens(raw: &str) -> String {
    let mut s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    for (from, to) in [
        (" :: ", "::"),
        (" , ", ", "),
        (" ,", ","),
        (" : ", ": "),
        (" < ", "<"),
        (" <", "<"),
        ("< ", "<"),
        (" >", ">"),
        (" ( ", "("),
        (" (", "("),
        ("( ", "("),
        (" )", ")"),
        ("& ", "&"),
        (" ;", ";"),
        (" . ", "."),
        (" [", "["),
        ("[ ", "["),
        (" ]", "]"),
        ("->", " -> "),
    ] {
        s = s.replace(from, to);
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn anchored_lookup_matches_the_workspace_scan_and_respects_excluded_paths() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let root = std::env::temp_dir().join(format!("sirius_anchor_{}", stamp.as_nanos()));
        for dir in ["src", "vendor", "tests"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"anchor\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "pub trait Target { fn scan(&self); }\n",
        )
        .unwrap();
        fs::write(root.join("src/other.rs"), "pub fn scan() {}\n").unwrap();
        fs::write(root.join("vendor/other.rs"), "pub fn scan() {}\n").unwrap();
        fs::write(root.join("tests/other.rs"), "pub fn scan() {}\n").unwrap();
        std::os::unix::fs::symlink("other.rs", root.join("src/link.rs")).unwrap();
        let ws = sirius_core::root::discover_root(Some(&root), &root).unwrap();
        let opts = SigsOptions::default();

        let broad: Vec<_> = collect_rust_lookup_symbols(&ws, &opts)
            .unwrap()
            .items
            .into_iter()
            .filter(|symbol| symbol.file == "src/lib.rs")
            .collect();
        let anchored = collect_rust_lookup_symbols_at(&ws, &opts, "src/lib.rs")
            .unwrap()
            .items;
        assert_eq!(anchored, broad);
        assert!(anchored.iter().any(|symbol| symbol.name == "Target::scan"));
        for excluded in [
            "vendor/other.rs",
            "tests/other.rs",
            "src/link.rs",
            "../other.rs",
        ] {
            assert!(collect_rust_lookup_symbols_at(&ws, &opts, excluded)
                .unwrap()
                .items
                .is_empty());
        }
        let tests = SigsOptions {
            include_tests: true,
            ..opts
        };
        assert_eq!(
            collect_rust_lookup_symbols_at(&ws, &tests, "tests/other.rs")
                .unwrap()
                .items
                .len(),
            1
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trait_methods_are_addressable_without_expanding_api_maps() {
        let file = syn::parse_file("pub trait Matcher { fn find_at(&self); }").unwrap();
        let mut symbols = Vec::new();
        extract_items(
            &file.items,
            "src/lib.rs",
            "demo",
            false,
            false,
            &mut symbols,
        );
        assert_eq!(symbols.len(), 1);
        symbols.clear();
        extract_items(&file.items, "src/lib.rs", "demo", false, true, &mut symbols);
        assert!(symbols.iter().any(|symbol| {
            symbol.id == "src/lib.rs::Matcher::find_at" && symbol.kind == SymbolKind::Method
        }));
    }

    #[test]
    fn extracts_rust_items_and_doc_lines() {
        let src = r#"
            /// Primary widget config.
            pub struct Config {
                pub rate: f64,
                name: String,
            }

            impl Config {
                /// Calculates tax.
                pub fn tax(&self, amount: f64) -> f64 {
                    amount * self.rate
                }
            }

            fn helper() {}
        "#;
        let file = syn::parse_file(src).unwrap();
        let mut out = Vec::new();
        extract_items(&file.items, "src/lib.rs", "demo", false, false, &mut out);

        assert_eq!(out.len(), 3);
        assert_eq!(out[0].name, "Config");
        assert_eq!(out[0].kind, SymbolKind::Struct);
        assert_eq!(out[0].doc.as_deref(), Some("Primary widget config."));
        assert_eq!(out[0].members.len(), 2);

        assert_eq!(out[1].name, "Config::tax");
        assert_eq!(out[1].kind, SymbolKind::Method);
        assert_eq!(out[1].visibility, Visibility::Public);
        assert!(out[1]
            .signature
            .contains("fn tax(&self, amount: f64) -> f64"));

        assert_eq!(out[2].name, "helper");
        assert_eq!(out[2].visibility, Visibility::Private);

        assert_eq!(
            normalize_rust_tokens("pub fn serve ( root : & Path ) -> Result < () >"),
            "pub fn serve(root: &Path) -> Result<()>"
        );
    }
}
