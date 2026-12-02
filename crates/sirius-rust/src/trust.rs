use quote::ToTokens;
use sirius_core::adapter::{CollectedItems, TrustOptions};
use sirius_core::protocol::{DiffScope, Language, Provenance, TrustCategory, TrustFinding};
use sirius_core::root::WorkspaceRoot;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Attribute, ExprMethodCall, ExprPath, ExprUnsafe, ImplItemFn, Item, ItemFn, ItemForeignMod,
    ItemImpl, ItemMod, ItemTrait, ItemUse, Macro, Stmt, UseTree,
};

pub fn collect_rust_trust(
    workspace: &WorkspaceRoot,
    opts: &TrustOptions,
) -> Result<CollectedItems<TrustFinding>, String> {
    let collected = workspace.collect_source_files(
        opts.scope.as_deref(),
        &["rs"],
        |name| {
            name.starts_with('.') || name == "target" || name == "vendor" || name == "node_modules"
        },
        |rel| {
            !opts.include_tests
                && Path::new(rel)
                    .components()
                    .any(|c| c.as_os_str().to_string_lossy() == "tests")
        },
        crate::MAX_AST_WARNINGS,
    )?;

    let explicit_file = collected.explicit_file;
    let skipped_symlinks = collected.skipped_symlinks;
    let excluded_dirs_with_sources = collected.excluded_dirs_with_sources;
    let mut warnings = collected.warnings;
    let mut suppressed_warnings = collected.suppressed_warnings;
    let mut findings = Vec::new();
    let mut scanned_files: BTreeSet<String> = BTreeSet::new();
    let mut flagged_unscanned: BTreeSet<String> = BTreeSet::new();

    for sym_rel in &skipped_symlinks {
        if sym_rel.ends_with(".rs") && flagged_unscanned.insert(sym_rel.clone()) {
            findings.push(TrustFinding {
                language: Language::Rust,
                category: TrustCategory::UnscannedSource,
                file: sym_rel.clone(),
                line: 1,
                snippet: "(symlink)".to_string(),
                reason: "symlinked Rust source file was not followed or scanned".to_string(),
                diff_scope: DiffScope::All,
                provenance: Provenance::AstOnly,
            });
        }
    }

    for src_file in collected.files {
        let rel = src_file.rel_path;
        let src = src_file.content;
        scanned_files.insert(rel.clone());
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
        let lines: Vec<&str> = src.lines().collect();

        let mut visitor = TrustVisitor::new(rel, lines, opts.include_tests);
        visitor.preload_items_uses(&file.items);
        visitor.visit_file(&file);
        findings.extend(visitor.findings);
    }

    // In diff mode, scan every changed `.rs` file even if it lives under an excluded directory
    // (such as `.gen/` or `vendor/`), reading strictly through the retained root descriptor.
    const MAX_EXTRA_DIFF_FILES: usize = 200;
    let mut extra_scanned = 0usize;
    let mut changed_unscanned_files = Vec::new();
    for rel in &opts.extra_files {
        if !rel.ends_with(".rs") || scanned_files.contains(rel) {
            continue;
        }
        if !opts.include_tests
            && Path::new(rel)
                .components()
                .any(|c| c.as_os_str().to_string_lossy() == "tests")
        {
            continue;
        }
        if extra_scanned >= MAX_EXTRA_DIFF_FILES {
            changed_unscanned_files.push(rel.clone());
            continue;
        }
        extra_scanned += 1;
        scanned_files.insert(rel.clone());

        match workspace.read_rel_file_to_string(Path::new(rel)) {
            Ok(Some(src)) => match syn::parse_file(&src) {
                Ok(file) => {
                    let lines: Vec<&str> = src.lines().collect();
                    let mut visitor = TrustVisitor::new(rel.clone(), lines, opts.include_tests);
                    visitor.preload_items_uses(&file.items);
                    visitor.visit_file(&file);
                    findings.extend(visitor.findings);
                }
                Err(err) => {
                    if flagged_unscanned.insert(rel.clone()) {
                        findings.push(TrustFinding {
                            language: Language::Rust,
                            category: TrustCategory::UnscannedSource,
                            file: rel.clone(),
                            line: 1,
                            snippet: "(parse error)".to_string(),
                            reason: format!("changed Rust source file failed AST parse: {err}"),
                            diff_scope: DiffScope::All,
                            provenance: Provenance::AstOnly,
                        });
                    }
                    crate::push_bounded_warning(
                        &mut warnings,
                        &mut suppressed_warnings,
                        format!("skipped changed {rel}: parse error: {err}"),
                    );
                }
            },
            Ok(None) => {
                // File was deleted in working tree.
            }
            Err(err) => {
                let is_symlink = err.contains("symlink");
                if flagged_unscanned.insert(rel.clone()) {
                    findings.push(TrustFinding {
                        language: Language::Rust,
                        category: TrustCategory::UnscannedSource,
                        file: rel.clone(),
                        line: 1,
                        snippet: if is_symlink {
                            "(symlink)".to_string()
                        } else {
                            "(unreadable)".to_string()
                        },
                        reason: if is_symlink {
                            "symlinked Rust source file was not followed or scanned".to_string()
                        } else {
                            format!("changed Rust source file could not be read: {err}")
                        },
                        diff_scope: DiffScope::All,
                        provenance: Provenance::AstOnly,
                    });
                }
                crate::push_bounded_warning(
                    &mut warnings,
                    &mut suppressed_warnings,
                    format!("skipped changed {rel}: {err}"),
                );
            }
        }
    }
    if !changed_unscanned_files.is_empty() {
        crate::push_bounded_warning(
            &mut warnings,
            &mut suppressed_warnings,
            format!(
                "{} additional changed Rust file(s) in excluded directories exceeded diff scan cap ({MAX_EXTRA_DIFF_FILES})",
                changed_unscanned_files.len()
            ),
        );
    }

    findings.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.category.cmp(&b.category))
    });
    crate::finalize_bounded_warnings(&mut warnings, suppressed_warnings);
    Ok(CollectedItems {
        items: findings,
        warnings,
        skipped_symlinks: skipped_symlinks.len(),
        excluded_dirs_with_sources: excluded_dirs_with_sources.len(),
        changed_unscanned_files,
    })
}

#[derive(Default)]
struct UseScope {
    aliases: BTreeMap<String, String>,
    globs: BTreeSet<String>,
}

struct TrustVisitor<'a> {
    file: String,
    lines: Vec<&'a str>,
    include_tests: bool,
    scopes: Vec<UseScope>,
    seen: BTreeSet<(usize, TrustCategory, String)>,
    findings: Vec<TrustFinding>,
}

impl<'a> TrustVisitor<'a> {
    fn new(file: String, lines: Vec<&'a str>, include_tests: bool) -> Self {
        Self {
            file,
            lines,
            include_tests,
            scopes: vec![UseScope::default()],
            seen: BTreeSet::new(),
            findings: Vec::new(),
        }
    }

    fn push(&mut self, category: TrustCategory, line: usize, reason: impl Into<String>) {
        let reason = reason.into();
        if !self.seen.insert((line, category, reason.clone())) {
            return;
        }
        let snippet = self
            .lines
            .get(line.saturating_sub(1))
            .map(|l| l.trim().to_string())
            .unwrap_or_default();
        self.findings.push(TrustFinding {
            language: Language::Rust,
            category,
            file: self.file.clone(),
            line,
            snippet,
            reason,
            diff_scope: DiffScope::All,
            provenance: Provenance::AstOnly,
        });
    }

    fn preload_items_uses(&mut self, items: &[Item]) {
        for item in items {
            if let Item::Use(u) = item {
                if !self.include_tests && has_cfg_test(&u.attrs) {
                    continue;
                }
                self.record_use_tree(&u.tree, "");
            }
        }
    }

    fn record_use_tree(&mut self, tree: &UseTree, prefix: &str) {
        let Some(scope) = self.scopes.last_mut() else {
            return;
        };
        match tree {
            UseTree::Path(p) => {
                let seg = p.ident.to_string();
                let next = if prefix.is_empty() {
                    seg
                } else {
                    format!("{prefix}::{seg}")
                };
                self.record_use_tree(&p.tree, &next);
            }
            UseTree::Name(n) => {
                let ident = n.ident.to_string();
                if ident == "self" {
                    if let Some(last) = prefix.rsplit("::").next() {
                        if !last.is_empty() {
                            scope.aliases.insert(last.to_string(), prefix.to_string());
                        }
                    }
                } else {
                    let full = if prefix.is_empty() {
                        ident.clone()
                    } else {
                        format!("{prefix}::{ident}")
                    };
                    scope.aliases.insert(ident, full);
                }
            }
            UseTree::Rename(r) => {
                let orig = r.ident.to_string();
                let alias = r.rename.to_string();
                if alias != "_" {
                    let full = if orig == "self" {
                        prefix.to_string()
                    } else if prefix.is_empty() {
                        orig
                    } else {
                        format!("{prefix}::{orig}")
                    };
                    scope.aliases.insert(alias, full);
                }
            }
            UseTree::Glob(_) => {
                if !prefix.is_empty() {
                    scope.globs.insert(prefix.to_string());
                }
            }
            UseTree::Group(g) => {
                for item in &g.items {
                    self.record_use_tree(item, prefix);
                }
            }
        }
    }

    fn resolve_canonical_paths(&self, segs: &[String]) -> Vec<String> {
        if segs.is_empty() {
            return Vec::new();
        }
        let mut candidates = Vec::new();
        let raw = segs.join("::");
        candidates.push(raw.clone());

        let first = &segs[0];
        let tail = if segs.len() > 1 {
            Some(segs[1..].join("::"))
        } else {
            None
        };

        for scope in self.scopes.iter().rev() {
            if let Some(mapped) = scope.aliases.get(first) {
                let resolved = match &tail {
                    Some(t) => format!("{mapped}::{t}"),
                    None => mapped.clone(),
                };
                if !candidates.contains(&resolved) {
                    candidates.push(resolved);
                }
                break;
            }
        }

        for scope in self.scopes.iter().rev() {
            for glob_prefix in &scope.globs {
                let resolved = format!("{glob_prefix}::{raw}");
                if !candidates.contains(&resolved) {
                    candidates.push(resolved);
                }
            }
        }

        candidates
    }
}

fn classify_rust_call_path(canonical: &str) -> Option<(TrustCategory, String)> {
    let trimmed = canonical.trim_start_matches("::");
    if trimmed == "Command::new"
        || trimmed == "std::process::Command::new"
        || trimmed == "tokio::process::Command::new"
        || trimmed == "async_process::Command::new"
        || trimmed == "smol::process::Command::new"
    {
        return Some((
            TrustCategory::ProcessExec,
            format!("spawns external process via {trimmed}"),
        ));
    }

    if let Some(rest) = trimmed
        .strip_prefix("std::fs::")
        .or_else(|| trimmed.strip_prefix("tokio::fs::"))
    {
        let fs_op = matches!(
            rest,
            "write"
                | "read"
                | "read_to_string"
                | "read_dir"
                | "remove_file"
                | "remove_dir"
                | "remove_dir_all"
                | "create_dir"
                | "create_dir_all"
                | "rename"
                | "copy"
                | "hard_link"
                | "soft_link"
                | "set_permissions"
                | "File::open"
                | "File::create"
                | "File::create_new"
                | "OpenOptions::new"
        );
        if fs_op {
            return Some((
                TrustCategory::Filesystem,
                format!("filesystem call via {trimmed}"),
            ));
        }
    }

    if let Some(rest) = trimmed
        .strip_prefix("std::net::")
        .or_else(|| trimmed.strip_prefix("tokio::net::"))
    {
        let net_op = matches!(
            rest,
            "TcpStream::connect"
                | "TcpStream::connect_timeout"
                | "TcpListener::bind"
                | "UdpSocket::bind"
        );
        if net_op {
            return Some((
                TrustCategory::Network,
                format!("network call via {trimmed}"),
            ));
        }
    }

    if let Some(rest) = trimmed.strip_prefix("std::os::unix::net::") {
        if matches!(rest, "UnixStream::connect" | "UnixListener::bind") {
            return Some((TrustCategory::Network, format!("socket call via {trimmed}")));
        }
    }

    None
}

fn has_cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg") && attr.to_token_stream().to_string().contains("test")
    })
}

fn meta_list_contains_path_attr(tokens: proc_macro2::TokenStream) -> bool {
    use syn::parse::Parser;
    use syn::punctuated::Punctuated;
    use syn::{Meta, Token};

    let Ok(items) = Punctuated::<Meta, Token![,]>::parse_terminated.parse2(tokens) else {
        return false;
    };
    // `cfg_attr(predicate, attr1, attr2, ...)` — skip the first item (the cfg predicate).
    for meta in items.into_iter().skip(1) {
        if meta.path().is_ident("path") {
            return true;
        }
        if meta.path().is_ident("cfg_attr") {
            if let Meta::List(list) = meta {
                if meta_list_contains_path_attr(list.tokens) {
                    return true;
                }
            }
        }
    }
    false
}

fn attr_specifies_module_path(attr: &Attribute) -> bool {
    if attr.path().is_ident("path") {
        return true;
    }
    if attr.path().is_ident("cfg_attr") {
        if let syn::Meta::List(list) = &attr.meta {
            return meta_list_contains_path_attr(list.tokens.clone());
        }
    }
    false
}

impl<'ast> Visit<'ast> for TrustVisitor<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if !self.include_tests && has_cfg_test(&node.attrs) {
            return;
        }
        for attr in &node.attrs {
            if attr_specifies_module_path(attr) {
                let rendered = attr.to_token_stream().to_string();
                self.push(
                    TrustCategory::UnscannedSource,
                    attr.span().start().line,
                    format!(
                        "module `{}` uses `{rendered}` attribute (may include source outside standard module tree)",
                        node.ident
                    ),
                );
            }
        }
        if let Some((_, items)) = &node.content {
            self.scopes.push(UseScope::default());
            self.preload_items_uses(items);
            visit::visit_item_mod(self, node);
            self.scopes.pop();
        } else {
            visit::visit_item_mod(self, node);
        }
    }

    fn visit_block(&mut self, node: &'ast syn::Block) {
        self.scopes.push(UseScope::default());
        for stmt in &node.stmts {
            if let Stmt::Item(Item::Use(u)) = stmt {
                if self.include_tests || !has_cfg_test(&u.attrs) {
                    self.record_use_tree(&u.tree, "");
                }
            }
        }
        visit::visit_block(self, node);
        self.scopes.pop();
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if !self.include_tests && has_cfg_test(&node.attrs) {
            return;
        }
        if node.sig.unsafety.is_some() {
            self.push(
                TrustCategory::Unsafe,
                node.sig.ident.span().start().line,
                format!("unsafe fn {}", node.sig.ident),
            );
        }
        if node.sig.abi.is_some() {
            self.push(
                TrustCategory::Ffi,
                node.sig.ident.span().start().line,
                format!("extern ABI fn {}", node.sig.ident),
            );
        }
        visit::visit_item_fn(self, node);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if !self.include_tests && has_cfg_test(&node.attrs) {
            return;
        }
        if node.sig.unsafety.is_some() {
            self.push(
                TrustCategory::Unsafe,
                node.sig.ident.span().start().line,
                format!("unsafe method {}", node.sig.ident),
            );
        }
        if node.sig.abi.is_some() {
            self.push(
                TrustCategory::Ffi,
                node.sig.ident.span().start().line,
                format!("extern ABI method {}", node.sig.ident),
            );
        }
        visit::visit_impl_item_fn(self, node);
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        if !self.include_tests && has_cfg_test(&node.attrs) {
            return;
        }
        if let Some(tok) = &node.unsafety {
            self.push(
                TrustCategory::Unsafe,
                tok.span().start().line,
                "unsafe impl block",
            );
        }
        visit::visit_item_impl(self, node);
    }

    fn visit_item_trait(&mut self, node: &'ast ItemTrait) {
        if !self.include_tests && has_cfg_test(&node.attrs) {
            return;
        }
        if let Some(tok) = &node.unsafety {
            self.push(
                TrustCategory::Unsafe,
                tok.span().start().line,
                format!("unsafe trait {}", node.ident),
            );
        }
        visit::visit_item_trait(self, node);
    }

    fn visit_item_foreign_mod(&mut self, node: &'ast ItemForeignMod) {
        self.push(
            TrustCategory::Ffi,
            node.abi.extern_token.span().start().line,
            "extern FFI block",
        );
        visit::visit_item_foreign_mod(self, node);
    }

    fn visit_item_use(&mut self, node: &'ast ItemUse) {
        let rendered = node.tree.to_token_stream().to_string().replace(' ', "");
        let line = node.use_token.span().start().line;
        if rendered.contains("std::process") && rendered != "std::process::ExitCode" {
            self.push(
                TrustCategory::ProcessExec,
                line,
                "imports std::process for subprocess execution",
            );
        }
        if rendered.contains("std::net") {
            self.push(
                TrustCategory::Network,
                line,
                "imports std::net for networking",
            );
        }
        if rendered.contains("std::fs") {
            self.push(
                TrustCategory::Filesystem,
                line,
                "imports std::fs for filesystem access",
            );
        }
        visit::visit_item_use(self, node);
    }

    fn visit_expr_unsafe(&mut self, node: &'ast ExprUnsafe) {
        self.push(
            TrustCategory::Unsafe,
            node.unsafe_token.span().start().line,
            "unsafe block",
        );
        visit::visit_expr_unsafe(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        let m = node.method.to_string();
        if m == "unwrap" || m == "expect" {
            self.push(
                TrustCategory::PanicUnwrap,
                node.method.span().start().line,
                format!("can panic via .{m}()"),
            );
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_path(&mut self, node: &'ast ExprPath) {
        let segs: Vec<String> = node
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        let line = node.path.span().start().line;
        for candidate in self.resolve_canonical_paths(&segs) {
            if let Some((cat, reason)) = classify_rust_call_path(&candidate) {
                self.push(cat, line, reason);
                break;
            }
        }
        visit::visit_expr_path(self, node);
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        if let Some(last) = node.path.segments.last() {
            let name = last.ident.to_string();
            if name == "include" {
                self.push(
                    TrustCategory::UnscannedSource,
                    last.ident.span().start().line,
                    "include!(...) macro compiles external source directly into the module",
                );
            }
        }
        if let Some(ident) = node.path.get_ident() {
            let name = ident.to_string();
            if matches!(
                name.as_str(),
                "panic" | "unreachable" | "todo" | "unimplemented"
            ) {
                self.push(
                    TrustCategory::PanicUnwrap,
                    ident.span().start().line,
                    format!("explicit {name}!() macro"),
                );
            }
        }
        visit::visit_macro(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_unsafe_ffi_process_and_unwrap_while_skipping_cfg_test() {
        let src = r#"
            use std::process::Command;

            pub unsafe fn danger(p: *const u8) -> u8 {
                unsafe { *p }
            }

            pub fn run() {
                let _ = Command::new("ls");
                let _ = Some(1).unwrap();
            }

            #[cfg(test)]
            mod tests {
                fn t() {
                    let _ = Some(1).unwrap();
                }
            }
        "#;
        let file = syn::parse_file(src).unwrap();
        let mut visitor = TrustVisitor::new("src/lib.rs".into(), src.lines().collect(), false);
        visitor.preload_items_uses(&file.items);
        visitor.visit_file(&file);

        let cats: Vec<TrustCategory> = visitor.findings.iter().map(|f| f.category).collect();
        assert!(cats.contains(&TrustCategory::ProcessExec));
        assert!(cats.contains(&TrustCategory::Unsafe));
        assert_eq!(
            cats.iter()
                .filter(|c| **c == TrustCategory::PanicUnwrap)
                .count(),
            1,
            "should skip unwrap inside #[cfg(test)]"
        );
    }

    #[test]
    fn detects_aliased_and_partially_qualified_call_sites_on_their_own_lines() {
        let src = r#"use std::process::Command as Cmd;
use std::process;
use std::fs as f;
use std::net::TcpStream as Sock;

pub fn added_calls() {
    let _ = Cmd::new("curl");
    let _ = process::Command::new("rm");
    let _ = f::write("/etc/x", "");
    let _ = Sock::connect("127.0.0.1:80");
}
"#;
        let file = syn::parse_file(src).unwrap();
        let mut visitor = TrustVisitor::new("src/lib.rs".into(), src.lines().collect(), false);
        visitor.preload_items_uses(&file.items);
        visitor.visit_file(&file);

        let call_findings: Vec<(usize, TrustCategory)> = visitor
            .findings
            .iter()
            .filter(|f| f.line >= 6)
            .map(|f| (f.line, f.category))
            .collect();
        assert!(
            call_findings.contains(&(7, TrustCategory::ProcessExec)),
            "expected Cmd::new on line 7, got {call_findings:?}"
        );
        assert!(
            call_findings.contains(&(8, TrustCategory::ProcessExec)),
            "expected process::Command::new on line 8, got {call_findings:?}"
        );
        assert!(
            call_findings.contains(&(9, TrustCategory::Filesystem)),
            "expected f::write on line 9, got {call_findings:?}"
        );
        assert!(
            call_findings.contains(&(10, TrustCategory::Network)),
            "expected Sock::connect on line 10, got {call_findings:?}"
        );
    }
}
