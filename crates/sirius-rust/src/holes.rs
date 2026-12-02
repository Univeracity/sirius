use quote::ToTokens;
use sirius_core::adapter::{CollectedItems, HolesOptions};
use sirius_core::protocol::{HoleEntry, Language, Provenance};
use sirius_core::root::WorkspaceRoot;
use std::path::Path;
use syn::visit::{self, Visit};
use syn::{Attribute, FnArg, ImplItemFn, ItemFn, ItemMod, Local, Macro, Pat, ReturnType};

pub fn collect_rust_holes(
    workspace: &WorkspaceRoot,
    opts: &HolesOptions,
) -> Result<CollectedItems<HoleEntry>, String> {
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
    let mut warnings = collected.warnings;
    let mut suppressed_warnings = collected.suppressed_warnings;
    let mut holes = Vec::new();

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
        let lines: Vec<&str> = src.lines().collect();
        let mut visitor = HolesVisitor {
            file: rel,
            lines,
            include_tests: opts.include_tests,
            current_fn: None,
            current_ret: None,
            current_locals: Vec::new(),
            local_type_hint: None,
            holes: Vec::new(),
        };
        visitor.visit_file(&file);
        holes.extend(visitor.holes);
    }

    holes.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
    crate::finalize_bounded_warnings(&mut warnings, suppressed_warnings);
    Ok(CollectedItems {
        items: holes,
        warnings,
        ..Default::default()
    })
}

struct HolesVisitor<'a> {
    file: String,
    lines: Vec<&'a str>,
    include_tests: bool,
    current_fn: Option<String>,
    current_ret: Option<String>,
    current_locals: Vec<String>,
    local_type_hint: Option<String>,
    holes: Vec<HoleEntry>,
}

fn has_cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg") && attr.to_token_stream().to_string().contains("test")
    })
}

fn format_return_type(ret: &ReturnType) -> String {
    match ret {
        ReturnType::Default => "()".to_string(),
        ReturnType::Type(_, ty) => ty.to_token_stream().to_string().replace(" ", ""),
    }
}

fn collect_params(inputs: &syn::punctuated::Punctuated<FnArg, syn::token::Comma>) -> Vec<String> {
    let mut out = Vec::new();
    for arg in inputs {
        match arg {
            FnArg::Receiver(r) => out.push(r.to_token_stream().to_string()),
            FnArg::Typed(pt) => {
                let name = pt.pat.to_token_stream().to_string();
                let ty = pt.ty.to_token_stream().to_string().replace(" ", "");
                out.push(format!("{name}: {ty}"));
            }
        }
    }
    out
}

impl<'ast> Visit<'ast> for HolesVisitor<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if !self.include_tests && has_cfg_test(&node.attrs) {
            return;
        }
        visit::visit_item_mod(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if !self.include_tests && has_cfg_test(&node.attrs) {
            return;
        }
        let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
        let prev_ret = self
            .current_ret
            .replace(format_return_type(&node.sig.output));
        let prev_locals =
            std::mem::replace(&mut self.current_locals, collect_params(&node.sig.inputs));
        visit::visit_item_fn(self, node);
        self.current_fn = prev_fn;
        self.current_ret = prev_ret;
        self.current_locals = prev_locals;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if !self.include_tests && has_cfg_test(&node.attrs) {
            return;
        }
        let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
        let prev_ret = self
            .current_ret
            .replace(format_return_type(&node.sig.output));
        let prev_locals =
            std::mem::replace(&mut self.current_locals, collect_params(&node.sig.inputs));
        visit::visit_impl_item_fn(self, node);
        self.current_fn = prev_fn;
        self.current_ret = prev_ret;
        self.current_locals = prev_locals;
    }

    fn visit_local(&mut self, node: &'ast Local) {
        let prev_hint = self.local_type_hint.take();
        if let Pat::Type(pt) = &node.pat {
            let ty = pt.ty.to_token_stream().to_string().replace(" ", "");
            self.local_type_hint = Some(ty.clone());
            let name = pt.pat.to_token_stream().to_string();
            self.current_locals.push(format!("{name}: {ty}"));
        } else {
            let name = node.pat.to_token_stream().to_string();
            if !name.is_empty() && name != "_" {
                self.current_locals.push(name);
            }
        }
        visit::visit_local(self, node);
        self.local_type_hint = prev_hint;
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        if let Some(ident) = node.path.get_ident() {
            let name = ident.to_string();
            if name == "todo" || name == "unimplemented" {
                let line = ident.span().start().line;
                let snippet = self
                    .lines
                    .get(line.saturating_sub(1))
                    .map(|l| l.trim().to_string())
                    .unwrap_or_default();
                let raw_tokens = node.tokens.to_string();
                let hole_name = {
                    let trimmed = raw_tokens.trim().trim_matches('"').trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                };
                let expected_type = self
                    .local_type_hint
                    .clone()
                    .or_else(|| self.current_ret.clone());

                self.holes.push(HoleEntry {
                    language: Language::Rust,
                    file: self.file.clone(),
                    line,
                    kind: format!("{name}_macro"),
                    hole_name,
                    enclosing_symbol: self.current_fn.clone(),
                    expected_type,
                    in_scope_locals: self.current_locals.clone(),
                    snippet,
                    provenance: Provenance::AstOnly,
                });
            }
        }
        visit::visit_macro(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_rust_todo_and_infers_expected_types() {
        let src = r#"
            pub fn compute(a: i32, b: &str) -> Result<String, i32> {
                let parsed: u64 = todo!("parse_b");
                unimplemented!("format_out")
            }
        "#;
        let file = syn::parse_file(src).unwrap();
        let mut visitor = HolesVisitor {
            file: "src/lib.rs".into(),
            lines: src.lines().collect(),
            include_tests: false,
            current_fn: None,
            current_ret: None,
            current_locals: Vec::new(),
            local_type_hint: None,
            holes: Vec::new(),
        };
        visitor.visit_file(&file);

        assert_eq!(visitor.holes.len(), 2);
        assert_eq!(visitor.holes[0].hole_name.as_deref(), Some("parse_b"));
        assert_eq!(visitor.holes[0].expected_type.as_deref(), Some("u64"));
        assert_eq!(visitor.holes[1].hole_name.as_deref(), Some("format_out"));
        assert_eq!(
            visitor.holes[1].expected_type.as_deref(),
            Some("Result<String,i32>")
        );
        assert!(visitor.holes[1]
            .in_scope_locals
            .iter()
            .any(|l| l.starts_with("a:")));
    }
}
