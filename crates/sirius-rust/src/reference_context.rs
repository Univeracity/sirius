use proc_macro2::{LineColumn, Span};
use sirius_core::protocol::ReferenceDeclaration;
use std::path::Path;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Meta, Signature, Token};

struct Scope {
    start: LineColumn,
    end: LineColumn,
    function: Option<String>,
    declaration: Option<ReferenceDeclaration>,
    test: bool,
}

#[derive(Default)]
struct Scopes(Vec<Scope>);

impl Scopes {
    fn push(&mut self, span: Span, signature: Option<&Signature>, attrs: &[Attribute]) {
        self.0.push(Scope {
            start: span.start(),
            end: span.end(),
            function: signature.map(|signature| signature.ident.to_string()),
            declaration: signature.map(|signature| ReferenceDeclaration {
                line: signature.ident.span().start().line,
                signature: crate::sigs::format_tokens(signature),
            }),
            test: attrs.iter().any(|attr| {
                attr.path().is_ident("test")
                    || (attr.path().is_ident("cfg")
                        && attr
                            .parse_args::<Meta>()
                            .is_ok_and(|meta| requires_test(&meta)))
            }),
        });
    }
}

fn requires_test(meta: &Meta) -> bool {
    match meta {
        Meta::Path(path) => path.is_ident("test"),
        Meta::List(list) if list.path.is_ident("all") || list.path.is_ident("any") => {
            let Ok(parts) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            else {
                return false;
            };
            if list.path.is_ident("all") {
                parts.iter().any(requires_test)
            } else {
                !parts.is_empty() && parts.iter().all(requires_test)
            }
        }
        _ => false,
    }
}

impl<'ast> Visit<'ast> for Scopes {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.push(node.span(), Some(&node.sig), &node.attrs);
        visit::visit_item_fn(self, node);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.push(node.span(), Some(&node.sig), &node.attrs);
        visit::visit_impl_item_fn(self, node);
    }

    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        self.push(node.span(), Some(&node.sig), &node.attrs);
        visit::visit_trait_item_fn(self, node);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        self.push(node.span(), None, &node.attrs);
        visit::visit_item_mod(self, node);
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        self.push(node.span(), None, &node.attrs);
        visit::visit_item_impl(self, node);
    }

    fn visit_item_trait(&mut self, node: &'ast syn::ItemTrait) {
        self.push(node.span(), None, &node.attrs);
        visit::visit_item_trait(self, node);
    }

    fn visit_item_const(&mut self, node: &'ast syn::ItemConst) {
        self.push(node.span(), None, &node.attrs);
        visit::visit_item_const(self, node);
    }

    fn visit_file(&mut self, node: &'ast syn::File) {
        self.push(node.span(), None, &node.attrs);
        visit::visit_file(self, node);
    }
}

pub(crate) struct ReferenceSource {
    lines: Vec<String>,
    scopes: Scopes,
    test_path: bool,
}

impl ReferenceSource {
    pub(crate) fn new(path: &str, source: &str) -> Self {
        let mut scopes = Scopes::default();
        if let Ok(ast) = syn::parse_file(source) {
            scopes.visit_file(&ast);
        }
        Self {
            lines: source.lines().map(str::to_owned).collect(),
            scopes,
            test_path: Path::new(path)
                .components()
                .any(|part| part.as_os_str() == "tests"),
        }
    }

    pub(crate) fn line(&self, line: usize) -> &str {
        self.lines
            .get(line.saturating_sub(1))
            .map(String::as_str)
            .unwrap_or("")
    }

    pub(crate) fn context(
        &self,
        line: usize,
        utf16_column: usize,
    ) -> (Option<&str>, Option<&ReferenceDeclaration>, bool) {
        let mut units = 0;
        let column = self
            .line(line)
            .chars()
            .take_while(|ch| {
                units += ch.len_utf16();
                units < utf16_column
            })
            .count();
        let position = LineColumn { line, column };
        let mut test = self.test_path;
        let mut enclosing: Option<&Scope> = None;
        for scope in &self.scopes.0 {
            if position < scope.start || position >= scope.end {
                continue;
            }
            test |= scope.test;
            if scope.function.is_some() && enclosing.map_or(true, |inner| scope.start > inner.start)
            {
                enclosing = Some(scope);
            }
        }
        (
            enclosing.and_then(|scope| scope.function.as_deref()),
            enclosing.and_then(|scope| scope.declaration.as_ref()),
            test,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_scope_membership_for_nested_functions_and_test_modules() {
        let source = ReferenceSource::new(
            "src/lib.rs",
            concat!(
                "#[cfg(test)] mod tests { #[test] fn fixture() { target(); } }\n",
                "fn caller() { fn helper() { target(); } let _ = \"😀\"; target(); }\n",
            ),
        );
        let column = |line, from_end| {
            let text = source.line(line);
            let point = if from_end {
                text.rfind("target").unwrap()
            } else {
                text.find("target").unwrap()
            };
            text[..point].encode_utf16().count() + 1
        };
        let (name, _, test) = source.context(1, column(1, false));
        assert_eq!((name, test), (Some("fixture"), true));
        let (name, _, test) = source.context(2, column(2, false));
        assert_eq!((name, test), (Some("helper"), false));
        let (name, declaration, test) = source.context(2, column(2, true));
        assert_eq!((name, test), (Some("caller"), false));
        assert_eq!(declaration.unwrap().line, 2);
    }
}
