"""Tree-sitter C declarations and compiler references via shared libclang compilation DB."""

import re

from sirius_cpp.clang_db import ClangProfile, analyze_clang, compile_database as _compile_database
from sirius_python.lsp import semantic_result
from sirius_python.workspace import collect, segments, test_file

from . import __version__

UNITS = (".c",)
HEADERS = (".h",)
SOURCE = UNITS + HEADERS
# Bare .h headers are shared with C++ workspaces; activate C only when .c units exist,
# while routing .h files to an active C adapter via detect_extensions.
ACTIVATE_SOURCE = UNITS

# Mask simple `#ifdef __cplusplus ... #endif` blocks (commonly `extern "C" {` / `}`)
# byte-for-byte with ASCII spaces so tree-sitter-c parses dual C/C++ headers cleanly
# without shifting any line number or byte column.
_CPLUSPLUS_GUARD = re.compile(
    rb"^[ \t]*#[ \t]*(?:ifdef[ \t]+__cplusplus|if[ \t]+defined[ \t]*\(?[ \t]*__cplusplus[ \t]*\)?)[ \t]*\r?\n"
    rb"(?:(?![ \t]*#[ \t]*(?:if|ifdef|ifndef|else|elif|endif)\b)[^\n]*\n)*"
    rb"[ \t]*#[ \t]*endif\b[^\n]*",
    re.MULTILINE,
)

C_PROFILE = ClangProfile(
    language="c",
    units=UNITS,
    headers=HEADERS,
    index_env_vars=("SIRIUS_C_INDEX", "SIRIUS_CPP_INDEX"),
    empty_units_label="no C units",
)


def is_source(path):
    return C_PROFILE.is_source(path)


def compile_database(raw, root, sources):
    return _compile_database(raw, root, sources, C_PROFILE)


def _mask_cplusplus_guards(data):
    return _CPLUSPLUS_GUARD.sub(lambda m: re.sub(rb"[^\r\n]", b" ", m.group(0)), data)


def symbols(rel, source, *, include_data=True):
    import tree_sitter_c
    from tree_sitter import Language, Parser

    raw_data = source.encode("utf-8")
    parse_data = _mask_cplusplus_guards(raw_data)
    tree = Parser(Language(tree_sitter_c.language())).parse(parse_data)
    entries = []

    def text(node):
        return raw_data[node.start_byte : node.end_byte].decode("utf-8")

    def add(node, name_node, qualified, kind, private, end, declarator=None):
        line = name_node.start_point.row + 1
        name = text(name_node)
        signature = raw_data[node.start_byte : end].decode("utf-8")
        if declarator is not None:
            signature = signature.rstrip() + " " + text(declarator)
        entry = {
            "id": f"{rel}::{qualified}@{line}.{name_node.start_point.column}",
            "name": name,
            "qualified_name": qualified,
            "language": "c",
            "kind": kind,
            "visibility": "private" if private else "public",
            "file": rel,
            "line": line,
            "signature": " ".join(signature.split()).rstrip(";"),
            "provenance": "ast_only",
        }
        span = (node.start_point, node.end_point)
        entries.append((entry, name_node.start_point.column, span))

    def unwrap_declarator(outer, *, stop_at_function=False):
        decl = outer
        while decl and decl.type in (
            "function_declarator",
            "pointer_declarator",
            "array_declarator",
            "parenthesized_declarator",
            "init_declarator",
        ):
            if stop_at_function and decl.type == "function_declarator":
                break
            inner = decl.child_by_field_name("declarator")
            if inner is None and decl.type == "parenthesized_declarator" and decl.named_children:
                inner = decl.named_children[0]
            decl = inner
        return decl

    def visit_members(specifier, owner_name):
        body = specifier.child_by_field_name("body")
        if not body or not include_data:
            return
        if specifier.type == "enum_specifier":
            for child in body.named_children:
                if child.type == "enumerator":
                    ename = child.child_by_field_name("name")
                    if ename:
                        # C enum constants live in the enclosing C scope, not scoped under the enum tag.
                        add(child, ename, text(ename), "const", False, child.end_byte)
            return
        field_prefix = f"{owner_name}." if owner_name else ""
        for child in body.named_children:
            if child.type == "field_declaration":
                declarators = child.children_by_field_name("declarator")
                for outer in declarators:
                    decl = unwrap_declarator(outer)
                    if decl and decl.type == "field_identifier":
                        add(
                            child,
                            decl,
                            field_prefix + text(decl),
                            "var",
                            False,
                            declarators[0].start_byte,
                            outer,
                        )

    def visit(node):
        kind = node.type
        if kind in ("struct_specifier", "union_specifier", "enum_specifier"):
            name = node.child_by_field_name("name")
            body = node.child_by_field_name("body")
            if name is not None:
                tag_name = text(name)
                add(
                    node,
                    name,
                    tag_name,
                    "enum" if kind == "enum_specifier" else "struct",
                    False,
                    body.start_byte if body else node.end_byte,
                )
                visit_members(node, tag_name)
            elif body is not None:
                visit_members(node, "")
            return

        if kind == "type_definition":
            type_node = node.child_by_field_name("type")
            declarators = node.children_by_field_name("declarator")
            is_anon_agg = (
                type_node is not None
                and type_node.type in ("struct_specifier", "union_specifier", "enum_specifier")
                and type_node.child_by_field_name("name") is None
                and type_node.child_by_field_name("body") is not None
            )
            if (
                type_node is not None
                and type_node.type
                in (
                    "struct_specifier",
                    "union_specifier",
                    "enum_specifier",
                )
                and type_node.child_by_field_name("name") is not None
            ):
                visit(type_node)

            first_alias = None
            for outer in declarators:
                decl = unwrap_declarator(outer)
                if decl and decl.type == "type_identifier":
                    alias = text(decl)
                    if first_alias is None:
                        first_alias = alias
                    if is_anon_agg:
                        sym_kind = "enum" if type_node.type == "enum_specifier" else "struct"
                        body = type_node.child_by_field_name("body")
                        sig = f"typedef {type_node.type.removesuffix('_specifier')} {alias}"
                        entry = {
                            "id": f"{rel}::{alias}@{decl.start_point.row + 1}.{decl.start_point.column}",
                            "name": alias,
                            "qualified_name": alias,
                            "language": "c",
                            "kind": sym_kind,
                            "visibility": "public",
                            "file": rel,
                            "line": decl.start_point.row + 1,
                            "signature": sig,
                            "provenance": "ast_only",
                        }
                        entries.append((entry, decl.start_point.column, (node.start_point, node.end_point)))
                    elif include_data:
                        end = declarators[0].start_byte
                        if type_node is not None and type_node.child_by_field_name("body") is not None:
                            body_start = type_node.child_by_field_name("body").start_byte
                            sig = (
                                raw_data[node.start_byte : body_start].decode("utf-8").rstrip()
                                + " "
                                + text(outer)
                            )
                            entry = {
                                "id": f"{rel}::{alias}@{decl.start_point.row + 1}.{decl.start_point.column}",
                                "name": alias,
                                "qualified_name": alias,
                                "language": "c",
                                "kind": "type_alias",
                                "visibility": "public",
                                "file": rel,
                                "line": decl.start_point.row + 1,
                                "signature": " ".join(sig.split()).rstrip(";"),
                                "provenance": "ast_only",
                            }
                            entries.append(
                                (entry, decl.start_point.column, (node.start_point, node.end_point))
                            )
                        else:
                            add(node, decl, alias, "type_alias", False, end, outer)
            if is_anon_agg:
                visit_members(type_node, first_alias or "")
            return

        if kind in ("function_definition", "declaration"):
            static = any(
                c.type == "storage_class_specifier" and text(c) == "static" for c in node.named_children
            )
            body = node.child_by_field_name("body")
            declarators = node.children_by_field_name("declarator")
            for outer in declarators:
                decl = unwrap_declarator(outer, stop_at_function=True)
                if not decl:
                    continue
                if decl.type == "function_declarator":
                    ident = unwrap_declarator(decl.child_by_field_name("declarator"))
                    if ident and ident.type == "identifier":
                        add(
                            node,
                            ident,
                            text(ident),
                            "function",
                            static,
                            body.start_byte if body else node.end_byte,
                        )
                elif include_data and kind == "declaration" and decl.type == "identifier":
                    sym_kind = "static" if static else "var"
                    add(node, decl, text(decl), sym_kind, static, declarators[0].start_byte, outer)
            for child in node.named_children:
                if child.type in (
                    "struct_specifier",
                    "union_specifier",
                    "enum_specifier",
                ) and child.child_by_field_name("body"):
                    visit(child)
            return

        if kind in (
            "translation_unit",
            "preproc_if",
            "preproc_ifdef",
            "preproc_else",
            "preproc_elif",
        ):
            for child in node.named_children:
                visit(child)

    visit(tree.root_node)
    warnings = [f"could not fully parse {rel}"] if tree.root_node.has_error else []
    return entries, warnings


def analyze(request):
    return analyze_clang(request, C_PROFILE, symbols, language_label="C")


def handle(request):
    op = request["op"]
    if op == "handshake":
        return {
            "ok": True,
            "language": "c",
            "version": __version__,
            "protocol": "sirius.adapter.v1",
            "detect_extensions": list(SOURCE),
            "activate_extensions": list(ACTIVATE_SOURCE),
            "capabilities": ["sigs", "lookup", "impact"],
        }
    if op == "impact":
        return semantic_result(analyze, request)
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
