"""Tree-sitter C++ declarations and compiler references in a compilation database."""

import re

from sirius_python.lsp import semantic_result
from sirius_python.workspace import collect, segments, test_file

from . import __version__
from .clang_db import (
    BUILD_UNITS,
    CMAKE_PROBE,
    CPP_UNITS,
    MAX_INDEXERS,
    SANITIZER,
    ClangProfile,
    analyze_clang,
    compile_database as _compile_database,
    doctor_clang,
    index_unit,
    index_units,
    resolve,
)

UNITS = CPP_UNITS
HEADERS = (".h", ".hh", ".hpp", ".hxx", ".ipp", ".inl", ".tpp", ".tcc")
SOURCE = UNITS + HEADERS
# Bare .h headers are shared with C workspaces; activate C++ only on unambiguous C++ files,
# while still routing .h files to an active C++ adapter via detect_extensions.
ACTIVATE_SOURCE = UNITS + tuple(h for h in HEADERS if h != ".h")
CPP_PROFILE = ClangProfile(
    language="cpp",
    units=UNITS,
    headers=HEADERS,
    index_env_vars=("SIRIUS_CPP_INDEX",),
    empty_units_label="no C++ units",
)

__all__ = [
    "BUILD_UNITS",
    "CMAKE_PROBE",
    "CPP_PROFILE",
    "HEADERS",
    "MAX_INDEXERS",
    "SANITIZER",
    "SOURCE",
    "UNITS",
    "analyze",
    "compile_database",
    "handle",
    "index_unit",
    "index_units",
    "is_source",
    "resolve",
    "symbols",
]


def is_source(path):
    return CPP_PROFILE.is_source(path)


def compile_database(raw, root, sources):
    return _compile_database(raw, root, sources, CPP_PROFILE)


def symbols(rel, source, *, include_data=True):
    import tree_sitter_cpp
    from tree_sitter import Language, Parser

    data = source.encode()
    # In a dual-language header, a conditional extern "C" opening and closing
    # brace live in separate directives. Hide just those wrappers from the AST.
    parsed = data
    if rel.endswith(".h"):
        parsed = re.sub(
            rb'(?m)^[ \t]*#[ \t]*ifdef[ \t]+__cplusplus[ \t]*\r?\n'
            rb'[ \t]*(?:extern[ \t]+"C"[ \t]*\{|\})[ \t]*\r?\n[ \t]*#[ \t]*endif\b',
            lambda m: re.sub(rb"[^\r\n]", b" ", m.group()),
            data,
        )
    tree = Parser(Language(tree_sitter_cpp.language())).parse(parsed)
    entries = []

    def text(node):
        return data[node.start_byte : node.end_byte].decode()

    def add(node, name_node, qualified, kind, private, end, declarator=None):
        line = name_node.start_point.row + 1
        name = text(name_node)
        if name_node.type == "operator_name":
            # Clang's entity name omits spacing before punctuation. Keep the
            # original source spelling in the signature and the token anchor.
            canonical = re.sub(r"^operator\s+(?=[^\w\s])", "operator", name)
            qualified = qualified.removesuffix(name) + canonical
            name = canonical
        declaration = node
        while declaration.parent and declaration.parent.type == "template_declaration":
            declaration = declaration.parent
        signature = data[declaration.start_byte : end].decode()
        if declarator is not None:
            # In "int x, *y, z[3]" each symbol gets the shared type and its own declarator.
            signature = signature.rstrip() + " " + text(declarator)
        entry = {
            "id": f"{rel}::{qualified}@{line}.{name_node.start_point.column}",
            "name": name,
            "qualified_name": qualified,
            "language": "cpp",
            "kind": kind,
            "visibility": "private" if private else "public",
            "file": rel,
            "line": line,
            "signature": " ".join(signature.split()).rstrip(";"),
            "provenance": "ast_only",
        }
        span = (node.start_point, node.end_point)
        entries.append((entry, name_node.start_point.column, span))

    def visit(node, prefix="", private=False, member=False):
        kind = node.type
        name = node.child_by_field_name("name")
        body = node.child_by_field_name("body")
        if kind == "namespace_definition":
            visit(body, prefix + (text(name) + "::" if name else ""), private or name is None)
            return
        if kind in ("alias_declaration", "enumerator"):
            if include_data and name:
                tag = "const" if kind == "enumerator" else "type_alias"
                add(node, name, prefix + text(name), tag, private, node.end_byte)
            return
        if kind in ("struct_specifier", "class_specifier", "union_specifier", "enum_specifier"):
            if name is not None:
                qualified = prefix + text(name)
                add(
                    node,
                    name,
                    qualified,
                    "enum" if kind == "enum_specifier" else "struct",
                    private,
                    body.start_byte if body else node.end_byte,
                )
                if body and (include_data or kind != "enum_specifier"):
                    access_private = kind == "class_specifier"
                    for child in body.named_children:
                        if child.type == "access_specifier":
                            access_private = text(child) != "public"
                        else:
                            visit(child, qualified + "::", private or access_private, True)
            return
        if kind in ("function_definition", "declaration", "field_declaration", "type_definition"):
            static = any(
                c.type == "storage_class_specifier" and text(c) == "static" for c in node.named_children
            )
            declarators = node.children_by_field_name("declarator")
            for outer in declarators:
                decl = outer
                while decl and decl.type in (
                    "pointer_declarator",
                    "reference_declarator",
                    "array_declarator",
                ):
                    inner = decl.child_by_field_name("declarator")
                    if not inner and decl.type == "reference_declarator" and decl.named_children:
                        inner = decl.named_children[-1]
                    decl = inner
                if not decl:
                    continue
                if kind == "type_definition" or (
                    kind == "field_declaration" and decl.type == "field_identifier"
                ):
                    if include_data and decl.type in ("type_identifier", "field_identifier"):
                        tag = "type_alias" if kind == "type_definition" else ("static" if static else "var")
                        add(node, decl, prefix + text(decl), tag, private, declarators[0].start_byte, outer)
                    continue
                if decl.type != "function_declarator":
                    continue
                ident = decl.child_by_field_name("declarator")
                if ident is None:
                    continue
                qualified = prefix + text(ident)
                while ident and ident.type == "qualified_identifier":
                    ident = ident.child_by_field_name("name")
                if ident and ident.type in (
                    "identifier",
                    "field_identifier",
                    "destructor_name",
                    "operator_name",
                ):
                    add(
                        node,
                        ident,
                        qualified,
                        "method" if member else "function",
                        private or (static and not member),
                        body.start_byte if body else node.end_byte,
                    )
            for child in node.named_children:
                if child.type.endswith("_specifier") and child.child_by_field_name("body"):
                    visit(child, prefix, private, member)
            return
        if kind in (
            "translation_unit",
            "declaration_list",
            "template_declaration",
            "linkage_specification",
            "preproc_if",
            "preproc_ifdef",
            "preproc_else",
            "preproc_elif",
        ):
            for child in node.named_children:
                visit(child, prefix, private, member)

    visit(tree.root_node)
    warnings = [f"could not fully parse {rel}"] if tree.root_node.has_error else []
    return entries, warnings


def analyze(request):
    return analyze_clang(request, CPP_PROFILE, symbols, language_label="C++")


def handle(request):
    op = request["op"]
    if op == "handshake":
        return {
            "ok": True,
            "language": "cpp",
            "version": __version__,
            "protocol": "sirius.adapter.v1",
            "detect_extensions": list(SOURCE),
            "activate_extensions": list(ACTIVATE_SOURCE),
            "capabilities": ["sigs", "lookup", "impact", "doctor"],
        }
    if op == "impact":
        return semantic_result(analyze, request)
    if op == "doctor":
        return doctor_clang(request, CPP_PROFILE, language_label="C++")
    if op not in ("sigs", "lookup"):
        return {"ok": False, "message": f"unsupported op: {op}"}
    scope = request.get("scope")
    segments(scope or ".")
    file = request.get("file")
    if file and scope:
        scoped, selected = segments(scope), segments(file)
        if selected[: len(scoped)] != scoped:
            return {"ok": True, "symbols": [], "warnings": []}
    files, warnings = collect(request.get("root", "."), is_source, file or scope)
    result = []
    for path, text in sorted(files.items()):
        if not request.get("include_tests") and test_file(path):
            continue
        entries, errors = symbols(path, text, include_data=op == "lookup")
        warnings.extend(errors)
        result.extend(entry for entry, _, _ in entries)
    return {"ok": True, "symbols": result, "warnings": warnings}
