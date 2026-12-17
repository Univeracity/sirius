"""Tree-sitter C# static intelligence and sandboxed Roslyn compiler references."""

import json
import os
import re
import shutil
import stat
import subprocess
import time
import xml.etree.ElementTree as ET
from pathlib import Path

from sirius_python.lsp import isolated_snapshot, probe_sandbox, semantic_result, source_lines
from sirius_python.workspace import DIR_FLAGS, MAX_FILE_BYTES, collect, relative_target, segments

from . import __version__

SOURCE = (".cs",)
RAZOR = (".cshtml", ".razor")
EXTRA_SKIP = ("bin", "obj")
TRUST_CONFIG_FILES = (
    "Directory.Build.props",
    "Directory.Build.targets",
    "Directory.Packages.props",
    "nuget.config",
    "NuGet.Config",
)
HOLE_COMMENT = re.compile(r"(?://|/\*)\s*(?:(sirius:hole)|(TODO|FIXME|HACK)\b)(.*)")

SDK_IMPLICIT_USINGS = {
    "Microsoft.NET.Sdk": [
        "System",
        "System.Collections.Generic",
        "System.IO",
        "System.Linq",
        "System.Net.Http",
        "System.Threading",
        "System.Threading.Tasks",
    ],
    "Microsoft.NET.Sdk.Web": [
        "System",
        "System.Collections.Generic",
        "System.IO",
        "System.Linq",
        "System.Net.Http",
        "System.Net.Http.Json",
        "System.Threading",
        "System.Threading.Tasks",
        "Microsoft.AspNetCore.Builder",
        "Microsoft.AspNetCore.Hosting",
        "Microsoft.AspNetCore.Http",
        "Microsoft.AspNetCore.Routing",
        "Microsoft.Extensions.Configuration",
        "Microsoft.Extensions.DependencyInjection",
        "Microsoft.Extensions.Hosting",
        "Microsoft.Extensions.Logging",
    ],
    "Microsoft.NET.Sdk.Razor": [
        "System",
        "System.Collections.Generic",
        "System.IO",
        "System.Linq",
        "System.Net.Http",
        "System.Net.Http.Json",
        "System.Threading",
        "System.Threading.Tasks",
        "Microsoft.AspNetCore.Builder",
        "Microsoft.AspNetCore.Hosting",
        "Microsoft.AspNetCore.Http",
        "Microsoft.AspNetCore.Routing",
        "Microsoft.Extensions.Configuration",
        "Microsoft.Extensions.DependencyInjection",
        "Microsoft.Extensions.Hosting",
        "Microsoft.Extensions.Logging",
    ],
    "Microsoft.NET.Sdk.BlazorWebAssembly": [
        "System",
        "System.Collections.Generic",
        "System.IO",
        "System.Linq",
        "System.Net.Http",
        "System.Net.Http.Json",
        "System.Threading",
        "System.Threading.Tasks",
    ],
    "Microsoft.NET.Sdk.Worker": [
        "System",
        "System.Collections.Generic",
        "System.IO",
        "System.Linq",
        "System.Net.Http",
        "System.Threading",
        "System.Threading.Tasks",
        "Microsoft.Extensions.Configuration",
        "Microsoft.Extensions.DependencyInjection",
        "Microsoft.Extensions.Hosting",
        "Microsoft.Extensions.Logging",
    ],
}
RAZOR_SDKS = {
    "Microsoft.NET.Sdk.Web",
    "Microsoft.NET.Sdk.Razor",
    "Microsoft.NET.Sdk.BlazorWebAssembly",
}

FFI_ATTRIBUTES = {"DllImport", "DllImportAttribute", "LibraryImport", "LibraryImportAttribute"}
NETWORK_TYPES = {
    "HttpClient",
    "WebClient",
    "Socket",
    "TcpClient",
    "TcpListener",
    "UdpClient",
    "WebRequest",
    "HttpWebRequest",
    "HttpListener",
}
FS_STATIC_TYPES = {"File", "Directory"}
FS_NEW_TYPES = {"FileStream", "StreamWriter", "StreamReader"}
EXEC_TYPES = {"Process", "ProcessStartInfo"}
ASSEMBLY_LOADS = {
    ("Assembly", "Load"),
    ("Assembly", "LoadFile"),
    ("Assembly", "LoadFrom"),
    ("Assembly", "UnsafeLoadFrom"),
    ("Activator", "CreateInstanceFrom"),
}
# AssemblyLoadContext instance methods. Their names are distinctive enough without a receiver type.
CONTEXT_LOADS = {
    "LoadFromAssemblyPath",
    "LoadFromNativeImagePath",
    "LoadFromStream",
    "LoadFromAssemblyName",
    "LoadUnmanagedDllFromPath",
}
BUILD_HAZARDS = (
    (
        re.compile(r"<\s*(?:Exec|UsingTask)\b"),
        "MSBuild task or shell execution in project file",
    ),
    (re.compile(r"<\s*Import\b"), "MSBuild import of another build file"),
    (re.compile(r"<\s*Analyzer\b"), "analyzer or source generator loaded by the compiler"),
    (
        re.compile(r"\$\(\s*\[\s*System\.IO\.(?:File|Directory)\s*\]", re.IGNORECASE),
        "MSBuild property function reads the filesystem",
    ),
)


def is_source(path):
    return path.endswith(SOURCE)


def is_test_file(rel):
    p = Path(rel)
    if any(
        part.lower() in {"test", "tests"} or part.lower().endswith((".test", ".tests"))
        for part in p.parts[:-1]
    ):
        return True
    stem = p.stem.lower()
    return stem.startswith("test_") or stem.endswith(("test", "tests", "_test", "_tests"))


def _parse_csharp(source):
    import tree_sitter_c_sharp
    from tree_sitter import Language, Parser

    data = source.encode("utf-8")
    tree = Parser(Language(tree_sitter_c_sharp.language())).parse(data)
    return data, tree


def _modifiers(node, data):
    return [data[c.start_byte : c.end_byte].decode("utf-8") for c in node.children if c.type == "modifier"]


def _visibility(mods, *, in_type=False, in_interface=False):
    mod_set = set(mods)
    if "public" in mod_set:
        return "public"
    if "protected" in mod_set and "private" not in mod_set:
        return "public"
    if "internal" in mod_set:
        return "crate"
    if "private" in mod_set or "file" in mod_set:
        return "private"
    if in_interface:
        return "public"
    return "private" if in_type else "crate"


def _sig_start(node):
    for child in node.named_children:
        if child.type != "attribute_list":
            return child.start_byte
    return node.start_byte


def _char_col(line_bytes, byte_col):
    return len(line_bytes[:byte_col].decode("utf-8", errors="replace")) + 1


def symbols(rel, source, *, include_data=True, class_kind="struct"):
    data, tree = _parse_csharp(source)
    entries = []
    lines_bytes = [line.encode("utf-8") for line in source_lines(source)]

    def text(node):
        return data[node.start_byte : node.end_byte].decode("utf-8")

    def add(node, anchor_node, name, qualified, kind, visibility, sig_text):
        line = anchor_node.start_point.row + 1
        byte_col = anchor_node.start_point.column
        char_col = (
            _char_col(lines_bytes[line - 1], byte_col) if 1 <= line <= len(lines_bytes) else byte_col + 1
        )
        entry = {
            "id": f"{rel}::{qualified}@{line}.{byte_col}",
            "name": name,
            "qualified_name": qualified,
            "language": "csharp",
            "kind": kind,
            "visibility": visibility,
            "file": rel,
            "line": line,
            "signature": " ".join(sig_text.split()).rstrip(";"),
            "provenance": "ast_only",
        }
        span = (node.start_point, node.end_point)
        entries.append((entry, char_col, span))

    def header_before(node, body_types):
        start = _sig_start(node)
        end = node.end_byte
        for child in node.named_children:
            if child.type in body_types:
                end = min(end, child.start_byte)
                break
        return data[start:end].decode("utf-8")

    def visit_children(children, prefix, *, in_type=False, in_interface=False):
        cur_prefix = prefix
        for child in children:
            if child.type == "file_scoped_namespace_declaration":
                ns_name = child.child_by_field_name("name")
                if ns_name:
                    cur_prefix = text(ns_name) + "."
                continue
            visit(child, cur_prefix, in_type=in_type, in_interface=in_interface)

    def visit(node, prefix="", *, in_type=False, in_interface=False):
        kind = node.type
        if kind in ("compilation_unit", "preproc_if", "preproc_elif", "preproc_else"):
            visit_children(node.named_children, prefix, in_type=in_type, in_interface=in_interface)
            return
        if kind == "namespace_declaration":
            ns_name = node.child_by_field_name("name")
            body = node.child_by_field_name("body")
            next_prefix = prefix + (text(ns_name) + "." if ns_name else "")
            if body:
                visit_children(body.named_children, next_prefix)
            return
        if kind in (
            "class_declaration",
            "struct_declaration",
            "record_declaration",
            "interface_declaration",
            "enum_declaration",
        ):
            name_node = node.child_by_field_name("name")
            if name_node is None:
                return
            name = text(name_node)
            qualified = prefix + name
            mods = _modifiers(node, data)
            vis = _visibility(mods, in_type=in_type, in_interface=in_interface)
            is_record_struct = kind == "record_declaration" and any(
                text(c) == "struct" for c in node.children if not c.is_named
            )
            sym_kind = (
                "interface"
                if kind == "interface_declaration"
                else "enum"
                if kind == "enum_declaration"
                else "struct"
                if kind == "struct_declaration" or is_record_struct
                else class_kind
            )
            body = node.child_by_field_name("body")
            sig = header_before(node, {"declaration_list", "enum_member_declaration_list"})
            add(node, name_node, name, qualified, sym_kind, vis, sig)
            if kind == "record_declaration" and include_data:
                params = next((c for c in node.named_children if c.type == "parameter_list"), None)
                if params:
                    for param in params.named_children:
                        if param.type == "parameter":
                            pname = param.child_by_field_name("name")
                            if pname:
                                add(
                                    param,
                                    pname,
                                    text(pname),
                                    f"{qualified}.{text(pname)}",
                                    "var",
                                    "public",
                                    text(param),
                                )
            if body:
                if kind == "enum_declaration":
                    if include_data:
                        for mem in body.named_children:
                            if mem.type == "enum_member_declaration":
                                mname = mem.child_by_field_name("name")
                                if mname:
                                    add(
                                        mem,
                                        mname,
                                        text(mname),
                                        f"{qualified}.{text(mname)}",
                                        "const",
                                        vis,
                                        text(mem).rstrip(","),
                                    )
                else:
                    visit_children(
                        body.named_children,
                        qualified + ".",
                        in_type=True,
                        in_interface=(kind == "interface_declaration"),
                    )
            return
        if kind == "delegate_declaration":
            name_node = node.child_by_field_name("name")
            if name_node is None:
                return
            name = text(name_node)
            vis = _visibility(_modifiers(node, data), in_type=in_type, in_interface=in_interface)
            sig = data[_sig_start(node) : node.end_byte].decode("utf-8")
            add(node, name_node, name, prefix + name, "type_alias", vis, sig)
            return
        if kind in ("method_declaration", "constructor_declaration", "destructor_declaration"):
            name_node = node.child_by_field_name("name")
            if name_node is None:
                return
            name = text(name_node)
            if kind == "destructor_declaration":
                name = "~" + name
            mods = _modifiers(node, data)
            vis = _visibility(mods, in_type=in_type, in_interface=in_interface)
            sig = header_before(node, {"block", "arrow_expression_clause"})
            qualified = prefix + name
            add(node, name_node, name, qualified, "method" if in_type else "function", vis, sig)
            if include_data:
                body = node.child_by_field_name("body")
                if body:
                    _visit_local_functions(body, qualified + ".")
            return
        if kind == "operator_declaration":
            op_node = node.child_by_field_name("operator")
            if op_node is None:
                return
            op_text = text(op_node)
            name = f"operator{op_text}"
            vis = _visibility(_modifiers(node, data), in_type=in_type, in_interface=in_interface)
            sig = header_before(node, {"block", "arrow_expression_clause"})
            add(node, op_node, name, prefix + name, "method", vis, sig)
            return
        if kind == "indexer_declaration":
            this_tok = next((c for c in node.children if c.type == "this"), None)
            if this_tok is None:
                return
            vis = _visibility(_modifiers(node, data), in_type=in_type, in_interface=in_interface)
            sig = header_before(node, {"accessor_list", "arrow_expression_clause"})
            add(node, this_tok, "this[]", prefix + "this[]", "method", vis, sig)
            return
        if kind == "property_declaration":
            name_node = node.child_by_field_name("name")
            if name_node is None:
                return
            name = text(name_node)
            mods = _modifiers(node, data)
            vis = _visibility(mods, in_type=in_type, in_interface=in_interface)
            if not include_data and vis == "private":
                return
            sig = header_before(node, {"accessor_list", "arrow_expression_clause", "equals_value_clause"})
            add(node, name_node, name, prefix + name, "static" if "static" in mods else "var", vis, sig)
            return
        if kind == "event_declaration":
            if not include_data:
                return
            name_node = node.child_by_field_name("name")
            if name_node is None:
                return
            name = text(name_node)
            mods = _modifiers(node, data)
            vis = _visibility(mods, in_type=in_type, in_interface=in_interface)
            sig = header_before(node, {"accessor_list"})
            add(node, name_node, name, prefix + name, "static" if "static" in mods else "var", vis, sig)
            return
        if kind in ("field_declaration", "event_field_declaration"):
            if not include_data:
                return
            mods = _modifiers(node, data)
            vis = _visibility(mods, in_type=in_type, in_interface=in_interface)
            sym_kind = "const" if "const" in mods else "static" if "static" in mods else "var"
            var_decl = next((c for c in node.named_children if c.type == "variable_declaration"), None)
            if var_decl is None:
                return
            type_node = var_decl.child_by_field_name("type")
            prefix_sig = data[_sig_start(node) : type_node.end_byte].decode("utf-8") if type_node else ""
            for declarator in var_decl.named_children:
                if declarator.type == "variable_declarator":
                    dname = declarator.child_by_field_name("name")
                    if dname is None:
                        continue
                    name = text(dname)
                    sig = f"{prefix_sig} {name}".strip()
                    add(declarator, dname, name, prefix + name, sym_kind, vis, sig)
            return
        if kind == "local_function_statement" and include_data:
            name_node = node.child_by_field_name("name")
            if name_node is None:
                return
            name = text(name_node)
            sig = header_before(node, {"block", "arrow_expression_clause"})
            add(node, name_node, name, prefix + name, "function", "private", sig)
            return
        if kind in ("global_statement",):
            for ch in node.named_children:
                if ch.type == "local_function_statement":
                    name_node = ch.child_by_field_name("name")
                    if name_node:
                        name = text(name_node)
                        sig = header_before(ch, {"block", "arrow_expression_clause"})
                        add(ch, name_node, name, prefix + name, "function", "private", sig)
            return

    def _visit_local_functions(body, prefix):
        stack = list(reversed(body.named_children))
        while stack:
            cur = stack.pop()
            if cur.type == "local_function_statement":
                name_node = cur.child_by_field_name("name")
                if name_node:
                    name = text(name_node)
                    sig = header_before(cur, {"block", "arrow_expression_clause"})
                    qualified = prefix + name
                    add(cur, name_node, name, qualified, "function", "private", sig)
                    inner = cur.child_by_field_name("body")
                    if inner:
                        _visit_local_functions(inner, qualified + ".")
                continue
            stack.extend(reversed(cur.named_children))

    visit(tree.root_node)
    warnings = [f"could not fully parse {rel}"] if tree.root_node.has_error else []
    return entries, warnings


def _imports(container, *, global_only=False):
    """Read aliases and static imports in this lexical scope, including conditional arms."""
    for node in container.named_children:
        if node.type in ("preproc_if", "preproc_elif", "preproc_else"):
            yield from _imports(node, global_only=global_only)
        if node.type != "using_directive":
            continue
        tokens = {c.type for c in node.children}
        if global_only != ("global" in tokens):
            continue
        alias = node.child_by_field_name("name")
        if alias is None and "static" not in tokens:
            continue
        target = next((c for c in reversed(node.named_children) if c.type != "comment"), None)
        if target is None:
            continue
        target = target.child_by_field_name("name") or target
        yield (alias.text.decode().lstrip("@") if alias else None, target.text.decode().lstrip("@"))


def _static_candidate(receiver, method):
    # Without a semantic model, do not label every unqualified call as file I/O.
    if receiver in FS_STATIC_TYPES:
        return method.startswith(
            (
                "Read",
                "Write",
                "Append",
                "Open",
                "Copy",
                "Create",
                "Delete",
                "Move",
                "Exists",
                "Get",
                "Set",
                "Enumerate",
                "Replace",
                "Encrypt",
                "Decrypt",
                "Resolve",
                "CreateSymbolicLink",
            )
        )
    if receiver in NETWORK_TYPES:
        return method.startswith(("Create", "Connect", "Send", "Receive", "Listen", "Accept"))
    return True


def _trust_scan_cs(rel, source, globals_=()):
    data, tree = _parse_csharp(source)
    lines = source_lines(source)
    findings = []
    seen = set()

    def text(node):
        return data[node.start_byte : node.end_byte].decode("utf-8")

    def emit(category, line, reason):
        key = (category, line, reason)
        if key in seen:
            return
        seen.add(key)
        snippet = lines[line - 1].strip()[:240] if 1 <= line <= len(lines) else ""
        findings.append(
            {
                "language": "csharp",
                "category": category,
                "file": rel,
                "line": line,
                "snippet": snippet,
                "reason": reason,
                "diff_scope": "all",
                "provenance": "ast_only",
            }
        )

    def imported_type(expr, aliases):
        name = last_ident(expr).lstrip("@")
        return aliases.get(name, name) if expr and expr.type == "identifier" else name

    def last_ident(node):
        if node is None:
            return ""
        if node.type == "identifier":
            return text(node)
        if node.type in ("qualified_name", "member_access_expression"):
            name = node.child_by_field_name("name")
            return text(name) if name else ""
        if node.type == "generic_name":
            for c in node.named_children:
                if c.type == "identifier":
                    return text(c)
        return text(node)

    stack = [(tree.root_node, {}, set())]
    while stack:
        node, aliases, statics = stack.pop()
        ntype = node.type
        if ntype == "compilation_unit" or (
            ntype == "declaration_list" and node.parent.type == "namespace_declaration"
        ):
            aliases, statics = aliases.copy(), statics.copy()
            directives = list(_imports(node))
            if ntype == "compilation_unit":
                directives = [*globals_, *directives]
            for alias, target in directives:
                if alias:
                    aliases[alias] = target
                else:
                    statics.add(target)

        line = node.start_point.row + 1
        if ntype == "modifier":
            tok = text(node)
            if tok == "unsafe":
                emit("unsafe", line, "unsafe modifier")
            elif tok == "extern":
                emit("ffi", line, "extern native declaration")
        elif ntype == "unsafe_statement":
            emit("unsafe", line, "unsafe block")
        elif ntype == "fixed_statement":
            emit("unsafe", line, "fixed pointer pinning statement")
        elif ntype == "stack_alloc_array_creation_expression":
            emit("unsafe", line, "stackalloc unmanaged stack allocation")
        elif ntype == "attribute":
            attr_name = imported_type(node.child_by_field_name("name"), aliases)
            if attr_name in FFI_ATTRIBUTES:
                emit("ffi", line, f"P/Invoke [{attr_name}]")
        elif ntype == "object_creation_expression":
            tname = imported_type(node.child_by_field_name("type"), aliases)
            if tname in EXEC_TYPES:
                emit("process_exec", line, f"new {tname}(...)")
            elif tname in NETWORK_TYPES:
                emit("network", line, f"new {tname}(...)")
            elif tname in FS_NEW_TYPES:
                emit("filesystem", line, f"new {tname}(...)")
        elif ntype == "invocation_expression":
            fn = node.child_by_field_name("function")
            receivers = ()
            if fn and fn.type == "member_access_expression":
                receivers = (imported_type(fn.child_by_field_name("expression"), aliases),)
                mname = last_ident(fn.child_by_field_name("name")).lstrip("@")
            elif fn and fn.type in ("identifier", "generic_name"):
                mname = last_ident(fn).lstrip("@")
                receivers = sorted(t for t in statics if _static_candidate(t, mname))
            if fn and fn.type == "member_access_expression" and mname in CONTEXT_LOADS:
                emit("unsafe", line, f"dynamic assembly loading via {mname}(...)")
            for recv in receivers:
                if (recv, mname) in ASSEMBLY_LOADS:
                    emit("unsafe", line, f"dynamic assembly loading via {recv}.{mname}(...)")
                elif recv == "Process" and mname == "Start":
                    emit("process_exec", line, "Process.Start(...)")
                elif recv == "Marshal" or (recv == "NativeLibrary" and mname.startswith("Load")):
                    emit("ffi", line, f"{recv}.{mname}(...)")
                elif recv == "Unsafe":
                    emit("unsafe", line, f"Unsafe.{mname}(...)")
                elif recv in FS_STATIC_TYPES:
                    emit("filesystem", line, f"{recv}.{mname}(...)")
                elif recv == "Environment" and mname in {"Exit", "FailFast"}:
                    emit("panic_unwrap", line, f"Environment.{mname}(...)")
                elif recv in NETWORK_TYPES:
                    emit("network", line, f"{recv}.{mname}(...)")
        stack.extend((child, aliases, statics) for child in reversed(node.named_children))

    warnings = [f"could not fully parse {rel}"] if tree.root_node.has_error else []
    return findings, warnings


def _trust_scan_build_file(rel, source):
    findings = []
    lines = source_lines(source)
    for idx, line in enumerate(lines, start=1):
        stripped = line.strip()
        for pattern, reason in BUILD_HAZARDS:
            if pattern.search(stripped):
                findings.append(
                    {
                        "language": "csharp",
                        "category": "build_config",
                        "file": rel,
                        "line": idx,
                        "snippet": stripped[:240],
                        "reason": reason,
                        "diff_scope": "all",
                        "provenance": "ast_only",
                    }
                )
    return findings


def _is_trust_build_file(rel):
    name = Path(rel).name
    return rel.endswith((".csproj", ".props", ".targets")) or name in TRUST_CONFIG_FILES


def _read_extra_file(root, rel):
    parts = segments(rel)
    if not parts:
        raise ValueError(f"invalid workspace-relative path: {rel!r}")
    fd = os.open(root, DIR_FLAGS)
    fds = [fd]
    try:
        for part in parts[:-1]:
            fd = os.open(part, DIR_FLAGS, dir_fd=fd)
            fds.append(fd)
        st = os.stat(parts[-1], dir_fd=fd, follow_symlinks=False)
        if stat.S_ISLNK(st.st_mode):
            return None, "symlink"
        if not stat.S_ISREG(st.st_mode):
            return None, "non-regular"
        leaf = os.open(parts[-1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
        with os.fdopen(leaf, "rb") as stream:
            data = stream.read(MAX_FILE_BYTES + 1)
        if len(data) > MAX_FILE_BYTES:
            return None, "too-large"
        return data.decode("utf-8"), None
    finally:
        for handle in reversed(fds):
            os.close(handle)


def _handle_trust(request):
    root = request.get("root", ".")
    scope = request.get("scope")
    include_tests = bool(request.get("include_tests"))
    scan_vendor = bool(request.get("scan_vendor"))
    extra_files = request.get("extra_files") or []
    segments(scope or ".")

    extra_skip = () if scan_vendor else EXTRA_SKIP
    files, warnings = collect(
        root,
        lambda p: is_source(p) or _is_trust_build_file(p),
        scope,
        extra_skip=extra_skip,
        allow_source_free_links=True,
        allow_non_input_files=True,
    )
    skipped_symlinks = sum(1 for w in warnings if w.startswith("skipped symlink:"))

    # Count excluded bin/obj directories containing .cs files when not scanning vendor/build dirs.
    excluded_dirs_with_sources = 0
    if not scan_vendor and not scope:
        try:
            all_files, _ = collect(root, is_source)
            excluded_dirs = {
                p.split("/")[i]
                for p in all_files
                if p not in files
                for i, part in enumerate(p.split("/")[:-1])
                if part in EXTRA_SKIP
            }
            excluded_dirs_with_sources = len(excluded_dirs)
        except (OSError, ValueError):
            pass

    findings = []
    changed_unscanned = []
    globals_ = []
    for path, source in files.items():
        if is_source(path) and "global" in source:
            _, tree = _parse_csharp(source)
            globals_.extend(_imports(tree.root_node, global_only=True))
    scanned = set()
    for rel, text in sorted(files.items()):
        if not include_tests and is_source(rel) and is_test_file(rel):
            continue
        scanned.add(rel)
        if is_source(rel):
            f, w = _trust_scan_cs(rel, text, globals_)
            findings.extend(f)
            warnings.extend(w)
        else:
            findings.extend(_trust_scan_build_file(rel, text))

    for rel in sorted(set(extra_files)):
        if rel in scanned or not (is_source(rel) or _is_trust_build_file(rel)):
            continue
        try:
            text, problem = _read_extra_file(root, rel)
        except (OSError, UnicodeError, ValueError) as err:
            changed_unscanned.append(rel)
            warnings.append(f"cannot scan changed file {rel}: {err}")
            continue
        if problem == "symlink":
            skipped_symlinks += 1
            changed_unscanned.append(rel)
            findings.append(
                {
                    "language": "csharp",
                    "category": "unscanned_source",
                    "file": rel,
                    "line": 1,
                    "snippet": "",
                    "reason": "symlinked source file not followed",
                    "diff_scope": "all",
                    "provenance": "ast_only",
                }
            )
            continue
        if text is None:
            changed_unscanned.append(rel)
            continue
        scanned.add(rel)
        if is_source(rel):
            f, w = _trust_scan_cs(rel, text, globals_)
            findings.extend(f)
            warnings.extend(w)
        else:
            findings.extend(_trust_scan_build_file(rel, text))

    findings.sort(key=lambda item: (item["file"], item["line"], item["category"], item["reason"]))
    return {
        "ok": True,
        "findings": findings,
        "warnings": warnings,
        "skipped_symlinks": skipped_symlinks,
        "excluded_dirs_with_sources": excluded_dirs_with_sources,
        "changed_unscanned_files": changed_unscanned,
    }


def _holes_in_file(rel, source):
    data, tree = _parse_csharp(source)
    entries, parse_warnings = symbols(rel, source, include_data=True)
    lines = source_lines(source)
    holes = []

    def text(node):
        return data[node.start_byte : node.end_byte].decode("utf-8")

    def enclosing(point):
        for sym, _, (start, end) in reversed(entries):
            if sym["kind"] in {"method", "function", "struct", "class", "interface"} and start <= point < end:
                return sym["qualified_name"]
        return None

    stack = [tree.root_node]
    while stack:
        node = stack.pop()
        if node.type in ("throw_statement", "throw_expression"):
            raw = text(node)
            if "NotImplementedException" in raw:
                line = node.start_point.row + 1
                holes.append(
                    {
                        "language": "csharp",
                        "file": rel,
                        "line": line,
                        "kind": "not_implemented",
                        "enclosing_symbol": enclosing(node.start_point),
                        "snippet": lines[line - 1].strip()[:240] if 1 <= line <= len(lines) else raw[:240],
                        "provenance": "ast_only",
                    }
                )
        elif node.type == "comment":
            raw = text(node)
            match = HOLE_COMMENT.search(raw)
            if match:
                line = node.start_point.row + 1
                tag = match.group(1) or match.group(2)
                note = match.group(3).strip().lstrip(":").rstrip("*/").strip()
                hole = {
                    "language": "csharp",
                    "file": rel,
                    "line": line,
                    "kind": "sirius_hole" if match.group(1) else tag.lower(),
                    "enclosing_symbol": enclosing(node.start_point),
                    "snippet": lines[line - 1].strip()[:240] if 1 <= line <= len(lines) else raw[:240],
                    "provenance": "ast_only",
                }
                if note:
                    hole["hole_name"] = note[:120]
                holes.append(hole)
        stack.extend(reversed(node.children))

    holes.sort(key=lambda h: (h["line"], h["kind"]))
    return holes, parse_warnings


def _handle_holes(request):
    root = request.get("root", ".")
    scope = request.get("scope")
    include_tests = bool(request.get("include_tests"))
    segments(scope or ".")
    files, warnings = collect(
        root,
        is_source,
        scope,
        allow_source_free_links=True,
        allow_non_input_files=True,
        extra_skip=EXTRA_SKIP,
    )
    holes = []
    for rel, text in sorted(files.items()):
        if not include_tests and is_test_file(rel):
            continue
        file_holes, parse_warnings = _holes_in_file(rel, text)
        holes.extend(file_holes)
        warnings.extend(parse_warnings)
    return {"ok": True, "holes": holes, "warnings": warnings}


# ---------------- Safe .csproj parsing & sandboxed Roslyn impact ----------------


def _strip_ns(tag):
    return tag.rsplit("}", 1)[-1] if "}" in tag else tag


def _version_key(name):
    parts = []
    for tok in re.split(r"[.-]", name):
        parts.append((0, int(tok)) if tok.isdigit() else (1, tok))
    return parts


def _locate_dotnet_root():
    override = os.environ.get("SIRIUS_DOTNET_ROOT") or os.environ.get("DOTNET_ROOT")
    if override:
        root = Path(override)
        if not root.is_absolute() or not root.is_dir():
            raise ValueError(f"DOTNET_ROOT is not an absolute directory: {override}")
        return root.resolve()
    dotnet = shutil.which("dotnet")
    if not dotnet:
        raise ValueError("install the .NET SDK or set SIRIUS_DOTNET_ROOT")
    resolved = Path(dotnet).resolve()
    # On Ubuntu/Debian /usr/bin/dotnet symlinks to /usr/lib/dotnet/dotnet;
    # on GitHub Actions /usr/bin/dotnet symlinks to /usr/share/dotnet/dotnet.
    if (resolved.parent / "sdk").is_dir():
        return resolved.parent
    for candidate in (Path("/usr/lib/dotnet"), Path("/usr/share/dotnet")):
        if (candidate / "sdk").is_dir():
            return candidate
    raise ValueError("could not locate .NET SDK root directory; set SIRIUS_DOTNET_ROOT")


def _parse_tfm(tfm):
    cleaned = tfm.strip()
    m = re.fullmatch(r"net(\d+)\.0", cleaned.lower())
    if m:
        major = int(m.group(1))
        if major >= 8 and cleaned == f"net{major}.0":
            return "net", major, 0, f"{major + 4}.0"
    if cleaned == "netstandard2.1":
        return "netstandard", 2, 1, "8.0"
    if cleaned == "netstandard2.0":
        return "netstandard", 2, 0, "7.3"
    raise ValueError(
        f"unsupported TargetFramework '{tfm}' (supported: net8.0+, netstandard2.0, netstandard2.1)"
    )


def _tfm_rank(tfm):
    family, major, minor, _ = _parse_tfm(tfm)
    return (2 if family == "net" else 1), major, minor


def _tfm_compatible(dep_tfm, consumer_tfm):
    dep_family, dep_major, dep_minor, _ = _parse_tfm(dep_tfm)
    con_family, con_major, con_minor, _ = _parse_tfm(consumer_tfm)
    if con_family == "net":
        return dep_family == "netstandard" or (dep_family == "net" and dep_major <= con_major)
    return dep_family == "netstandard" and (dep_major, dep_minor) <= (con_major, con_minor)


def _reference_pack(dotnet_root, name, tfm, *, required=True):
    """Return the newest installed reference assemblies of a shared framework."""
    family, major, minor, _ = _parse_tfm(tfm)
    prefix = f"{major}.{minor}" if family == "netstandard" else f"{major}."
    packs_root = dotnet_root / "packs"
    packs = sorted(
        (p / "ref" / tfm for p in (packs_root / name).glob(f"{prefix}*") if (p / "ref" / tfm).is_dir()),
        key=lambda p: _version_key(p.parents[1].name),
    )
    if not packs:
        if required:
            raise ValueError(f"missing {name} pack for {tfm} under {packs_root}")
        return None
    return packs[-1]


def _select_sdk_and_ref_packs(dotnet_root, tfm, operator_ref_mount=None):
    sdk_dir = dotnet_root / "sdk"
    sdks = sorted(
        (p for p in sdk_dir.iterdir() if p.is_dir() and (p / "Roslyn" / "bincore" / "csc.dll").is_file()),
        key=lambda p: _version_key(p.name),
    )
    if not sdks:
        raise ValueError(f"no .NET SDK with Roslyn found under {sdk_dir}")
    chosen_sdk = sdks[-1]

    family, major, minor, _ = _parse_tfm(tfm)
    if family == "net":
        ref_dirs = [_reference_pack(dotnet_root, "Microsoft.NETCore.App.Ref", tfm)]
        defines = ["NET", f"NET{major}_0"]
        for ver in range(5, major + 1):
            defines.append(f"NET{ver}_0_OR_GREATER")
        defines.append("NETCOREAPP")
        defines.extend(
            f"NETCOREAPP{v}_OR_GREATER" for v in ("1_0", "1_1", "2_0", "2_1", "2_2", "3_0", "3_1")
        )
        return chosen_sdk, ref_dirs, defines

    pack = _reference_pack(dotnet_root, "NETStandard.Library.Ref", tfm, required=False)
    if pack is not None:
        ref_dirs = [pack]
    elif tfm == "netstandard2.0" and operator_ref_mount:
        # netstandard2.0 reference assemblies (e.g. netstandard.dll) come from operator-supplied refs.
        ref_dirs = []
    elif tfm == "netstandard2.0":
        raise ValueError(
            "netstandard2.0 requires reference assemblies via SIRIUS_CSHARP_REF_DIR "
            "(no NETStandard.Library.Ref 2.0 pack installed)"
        )
    else:
        raise ValueError(f"missing NETStandard.Library.Ref pack for {tfm} under {dotnet_root / 'packs'}")

    defines = ["NETSTANDARD", f"NETSTANDARD{major}_{minor}"]
    versions = ["1_0", "1_1", "1_2", "1_3", "1_4", "1_5", "1_6", "2_0"]
    if (major, minor) >= (2, 1):
        versions.append("2_1")
    defines.extend(f"NETSTANDARD{v}_OR_GREATER" for v in versions)
    return chosen_sdk, ref_dirs, defines


# These leaves affect packaging, source provenance or restore bookkeeping.
# Roslyn receives explicit source and reference sets. Never expand these values
# into compiler inputs or evaluate their conditions (including Exists).
_METADATA_PROPERTIES = {
    "Authors",
    "Company",
    "Copyright",
    "Description",
    "Title",
    "Product",
    "Version",
    "VersionPrefix",
    "VersionSuffix",
    "PackageVersion",
    "PackageId",
    "PackageLicenseExpression",
    "PackageLicenseFile",
    "PackageProjectUrl",
    "PackageTags",
    "PackageReadmeFile",
    "PackageIcon",
    "PackageReleaseNotes",
    "PackageRequireLicenseAcceptance",
    "IsPackable",
    "IncludeSymbols",
    "SymbolPackageFormat",
    "RepositoryUrl",
    "RepositoryType",
    "PublishRepositoryUrl",
    "EmbedUntrackedSources",
    "ContinuousIntegrationBuild",
    "RestorePackagesWithLockFile",
    "RestoreLockedMode",
    "ManagePackageVersionsCentrally",
    "CentralPackageTransitivePinningEnabled",
    "CentralPackageFloatingVersionsEnabled",
    "CentralPackageVersionOverrideEnabled",
}


# Item metadata that changes neither which sources compile nor how names bind.
_IGNORED_METADATA = {
    "Compile": {"Link", "Visible"},
    "InternalsVisibleTo": {"Key"},
    "ProjectReference": {"ReferenceOutputAssembly"},
}
_ASSEMBLY_NAME = re.compile(r"\$\((?:AssemblyName|MSBuildProjectName)\)")
_ASSEMBLY_ATTR_PARAM = re.compile(r"^_Parameter([1-9]\d*)(_IsLiteral)?$")


def _parse_operator_properties():
    raw = os.environ.get("SIRIUS_CSHARP_PROPERTIES", "").strip()
    if not raw:
        return {}
    out = {}
    for entry in raw.split(";"):
        entry = entry.strip()
        if not entry:
            continue
        if "=" not in entry:
            raise ValueError(f"invalid SIRIUS_CSHARP_PROPERTIES entry (expected Key=Value): {entry}")
        key, value = entry.split("=", 1)
        key = key.strip()
        value = value.strip()
        if not re.fullmatch(r"[A-Za-z_]\w*", key):
            raise ValueError(f"invalid SIRIUS_CSHARP_PROPERTIES key: {key}")
        if key in ("Configuration", "TargetFramework"):
            raise ValueError(f"SIRIUS_CSHARP_PROPERTIES cannot override {key}")
        if any(x in value for x in ("$(", "@(", "%(")) or re.search(r"%[\da-fA-F]{2}", value):
            raise ValueError(f"unsupported MSBuild expansion in SIRIUS_CSHARP_PROPERTIES for {key}")
        out[key] = value
    return out


def _compiler_nodes(group, tag):
    if tag == "ItemGroup":
        return [
            node
            for node in group
            if not (
                _strip_ns(node.tag) in ("None", "Content")
                and not len(node)
                and node.get("Pack", "").lower() == "true"
            )
        ]

    # A shared literal default such as ProductReleaseVersion can feed both
    # Version and PackageVersion. Limit this exception to a direct use here.
    versions = {
        (node.text or "").strip() for node in group if _strip_ns(node.tag) in ("Version", "PackageVersion")
    }
    nodes = []
    for node in group:
        key = _strip_ns(node.tag)
        if not len(node) and key in _METADATA_PROPERTIES:
            continue
        if (
            not len(node)
            and key.endswith("ReleaseVersion")
            and f"$({key})" in versions
            and node.get("Condition", "").strip() == f"'$({key})' == ''"
            and re.fullmatch(r"\d+(?:\.\d+){1,3}(?:-[\w.-]+)?", (node.text or "").strip())
        ):
            continue
        nodes.append(node)
    return nodes


_PLANNER_REFUSED_PROPERTIES = frozenset({
    "Configuration",
    "CustomBeforeMicrosoftCommonTargets",
    "CustomAfterMicrosoftCommonTargets",
    "DefaultItemExcludes",
    "DefaultExcludesInProjectFolder",
    "DirectoryBuildPropsPath",
    "DirectoryBuildTargetsPath",
    "DirectoryPackagesPropsPath",
    "ImportDirectoryBuildProps",
    "ImportDirectoryBuildTargets",
    "BaseIntermediateOutputPath",
    "IntermediateOutputPath",
    "MSBuildProjectExtensionsPath",
    "TargetFrameworkIdentifier",
    "TargetFrameworkVersion",
    "ImplicitConfigurationDefine",
    "AdditionalOptions",
    "DefineDebug",
    "DefineTrace",
})

_PLANNER_REFUSED_PROPERTIES_LC = frozenset(p.lower() for p in _PLANNER_REFUSED_PROPERTIES)

_CANONICAL_MSBUILD_PROPS = {
    name.lower(): name
    for name in (
        "Configuration",
        "TargetFramework",
        "TargetFrameworks",
        "DefineConstants",
        "LangVersion",
        "Nullable",
        "ImplicitUsings",
        "AllowUnsafeBlocks",
        "EnableDefaultItems",
        "EnableDefaultCompileItems",
        "GenerateAssemblyInfo",
        "GenerateInternalsVisibleToAttributes",
        "ImportDirectoryPackagesProps",
        "DisableImplicitFrameworkDefines",
        "DisableImplicitConfigurationDefines",
        "DisableDiagnosticTracing",
        "DisableTransitiveProjectReferences",
        "DisableImplicitFrameworkReferences",
        "OutputType",
        "RootNamespace",
        "AssemblyName",
        "UseWPF",
        "UseWindowsForms",
    )
}


def _attr_ci(el, name, default=""):
    """Case-insensitive MSBuild XML attribute lookup."""
    want = name.lower()
    for k, v in el.attrib.items():
        if k.lower() == want:
            return v
    return default


def _project_values(layers, configuration, framework="", operator_props=None):
    """Evaluate a small, explicit SDK subset in import order. Never invoke MSBuild."""
    op_props = operator_props or {}
    props = dict(op_props)
    props["Configuration"] = configuration
    props["TargetFramework"] = framework
    allowed_cond_keys = {"TargetFramework", "Configuration"} | set(op_props)
    groups = []

    def enabled(node, rel):
        condition = node.get("Condition", "").strip()
        if any(attr.lower() == "condition" and attr != "Condition" for attr in node.attrib):
            raise ValueError(f"unsupported spelling of Condition in {rel}")
        if not condition:
            return True
        match = re.fullmatch(
            r"""['"]\$\(([A-Za-z_]\w*)\)['"]\s*(==|!=)\s*['"]([\w.-]*)['"]""",
            condition,
        )
        if not match or match.group(1) not in allowed_cond_keys:
            raise ValueError(f"unsupported MSBuild condition in {rel}: {condition}")
        key, op, value = match.groups()
        return (props.get(key, "").casefold() == value.casefold()) == (op == "==")

    def literal(value, rel):
        if any(x in value for x in ("$(", "@(", "%(")) or re.search(r"%[\da-fA-F]{2}", value):
            raise ValueError(f"unsupported MSBuild expansion in {rel}: {value}")
        return value

    for layer in layers:
        rel, root = layer[0], layer[1]
        kind = layer[2] if len(layer) > 2 else ("csproj" if rel.endswith(".csproj") else "props")
        if kind == "csproj":
            # The SDK defaults are imported after Directory.Build.props / Directory.Packages.props
            # and before the project body. A subsequent DefineConstants assignment can replace TRACE.
            props["DefineConstants"] = props.get("DefineConstants", "") + ";TRACE"
        for group in root:
            tag = _strip_ns(group.tag)
            if kind == "build_targets":
                if tag != "PropertyGroup":
                    raise ValueError(f"unsupported MSBuild <{tag}> element in {rel}")
            elif tag not in ("PropertyGroup", "ItemGroup"):
                raise ValueError(f"unsupported MSBuild <{tag}> element in {rel}")
            nodes = _compiler_nodes(group, tag)
            if not nodes:
                continue
            if tag == "ItemGroup":
                groups.append((rel, kind, group, nodes))
                continue
            if not enabled(group, rel):
                continue
            for node in nodes:
                raw_key = _strip_ns(node.tag)
                key = _CANONICAL_MSBUILD_PROPS.get(raw_key.lower(), raw_key)
                if not enabled(node, rel):
                    continue
                if len(node):
                    raise ValueError(f"unsupported nested MSBuild property <{raw_key}> in {rel}")
                if raw_key.lower() in _PLANNER_REFUSED_PROPERTIES_LC:
                    raise ValueError(f"unsupported MSBuild property <{raw_key}> in {rel}")
                value = (node.text or "").strip()
                if key == "ImportDirectoryPackagesProps":
                    if value.lower() not in ("true", "false"):
                        raise ValueError(f"unsupported ImportDirectoryPackagesProps value in {rel}: {value}")
                    props[key] = value.lower()
                    continue
                if key == "DefineConstants":
                    existing_dc = props.get(key, "")
                    value = re.sub(r"\$\(DefineConstants\)", lambda _: existing_dc, value, flags=re.IGNORECASE)
                if key == "TargetFramework" and framework and value != framework:
                    raise ValueError(f"conflicting TargetFramework in {rel}")
                props[key] = literal(value, rel)

    # MSBuild evaluates items after the property pass. An ItemGroup can legally
    # appear before the TargetFramework assignment it tests.
    items = []
    for rel, kind, group, nodes in groups:
        if not enabled(group, rel):
            continue
        for node in nodes:
            key = _strip_ns(node.tag)
            if key in ("None", "Content", "EmbeddedResource", "Folder"):
                enabled(node, rel)
                continue
            if kind == "packages_props" and key == "PackageVersion":
                continue
            if key == "GlobalPackageReference":
                key = "PackageReference"
            try:
                if not enabled(node, rel):
                    continue
            except ValueError:
                # Operator-supplied DLLs replace package selection, so an unknown condition
                # on one package only means that the project may need them.
                if key != "PackageReference":
                    raise
            if key not in (
                "ProjectReference",
                "Compile",
                "Using",
                "PackageReference",
                "Reference",
                "FrameworkReference",
                "InternalsVisibleTo",
                "AssemblyAttribute",
            ):
                raise ValueError(f"unsupported MSBuild item <{key}> in {rel}")
            if key == "AssemblyAttribute":
                attr_spec = _parse_assembly_attribute(node, rel, enabled, literal)
                items.append((key, attr_spec))
                continue
            if key != "PackageReference" and (
                len(node)
                or node.get("ReferenceOutputAssembly", "false").lower() not in ("true", "false")
                or set(node.attrib) - {"Condition", "Include", "Remove"} - _IGNORED_METADATA.get(key, set())
            ):
                raise ValueError(f"unsupported <{key}> metadata in {rel}")
            for attr, value in node.attrib.items():
                if attr != "Condition":
                    if key == "InternalsVisibleTo":
                        # The assembly name is substituted once every property is known.
                        value = _ASSEMBLY_NAME.sub("", value)
                    literal(value, rel)
            # PackageReference can spell Version and other metadata as child
            # elements. Apply the same checks as for the attribute spelling.
            if key == "PackageReference":
                for child in node:
                    if not enabled(child, rel):
                        continue
                    if len(child) or set(child.attrib) - {"Condition"}:
                        raise ValueError(f"unsupported <PackageReference> metadata in {rel}")
                    literal(child.text or "", rel)
            items.append((key, node))
    return props, items


def _project_xml(rel, raw):
    try:
        root = ET.fromstring(raw.lstrip("\ufeff"))
    except ET.ParseError as err:
        raise ValueError(f"malformed XML in {rel}: {err}") from err
    if _strip_ns(root.tag) != "Project":
        raise ValueError(f"expected <Project> root in {rel}")
    return root


def _csproj_glob_regex(pattern):
    parts = [p for p in pattern.replace("\\", "/").split("/") if p not in ("", ".")]
    out = []
    for i, part in enumerate(parts):
        if part == "**":
            out.append("(?:[^/]+/)*")
            continue
        out.append("".join("[^/]*" if ch == "*" else "[^/]" if ch == "?" else re.escape(ch) for ch in part))
        if i < len(parts) - 1:
            out.append("/")
    return re.compile("^" + "".join(out) + "$")


def _relevant_projects(projects, target_file):
    """Select the projects that can name the target, directly or through other projects.

    Every other project compiles to an assembly that has no reference to the target's, so it
    cannot contain a use and its own problems must not block the query.
    """
    by_package = {}
    for path, proj in projects:
        for name in proj["package_ids"]:
            by_package.setdefault(name.casefold(), set()).add(path)
    dependents = {}
    for path, proj in projects:
        deps = set(proj["ref_paths"])
        # A package built from this workspace carries the same assembly.
        for package in proj["packages"]:
            deps |= by_package.get(package.casefold(), set())
        for dep in deps:
            dependents.setdefault(dep, set()).add(path)
    relevant = set()
    pending = [path for path, proj in projects if target_file in proj["files"]]
    while pending:
        path = pending.pop()
        if path not in relevant:
            relevant.add(path)
            pending.extend(dependents.get(path, ()))
    return relevant


def _kebab(name):
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])", "-", name)


# Members that C# constructs call without naming them.
_IMPLICIT_MEMBERS = {
    "Add",
    "AppendFormatted",
    "AppendLiteral",
    "Cast",
    "Count",
    "Current",
    "Deconstruct",
    "Dispose",
    "DisposeAsync",
    "GetAsyncEnumerator",
    "GetAwaiter",
    "GetEnumerator",
    "GetPinnableReference",
    "GetResult",
    "GroupBy",
    "GroupJoin",
    "IsCompleted",
    "Join",
    "Length",
    "MoveNext",
    "MoveNextAsync",
    "OrderBy",
    "OrderByDescending",
    "Select",
    "SelectMany",
    "Slice",
    "ThenBy",
    "ThenByDescending",
    "Where",
}


def _check_razor(files, web_projects, all_projects, name):
    """Refuse to count references when a Razor file might hold one the compiler never sees."""
    if not web_projects:
        return
    razor = sorted(p for p in files if p.endswith(RAZOR))
    if not razor:
        return
    directories = {Path(p).parent: p for p in all_projects}

    def belongs(rel):
        owners = [directories[d] for d in Path(rel).parents if d in directories]
        # A file outside every project directory can still be linked into one.
        return not owners or any(owner in web_projects for owner in owners)

    razor = [p for p in razor if belongs(p)]
    if not razor:
        return
    if name in _IMPLICIT_MEMBERS or not re.fullmatch(r"@?\w+", name):
        raise ValueError(
            f"{razor[0]} may use '{name}' without naming it; Razor files are not analyzed for C# impact"
        )
    # Razor drops these suffixes and spells tag helpers in kebab case.
    plain = name.lstrip("@")
    names = {plain}
    for suffix in ("TagHelper", "ViewComponent", "Attribute", "Async"):
        if plain.endswith(suffix) and plain != suffix:
            names.add(plain[: -len(suffix)])
    names |= {_kebab(n) for n in names}
    mention = re.compile(
        r"(?<!\w)(?:" + "|".join(re.escape(n) for n in sorted(names)) + r")(?!\w)", re.IGNORECASE
    )
    for rel in razor:
        match = mention.search(files[rel])
        if match:
            line = files[rel].count("\n", 0, match.start()) + 1
            raise ValueError(f"{rel}:{line} mentions '{name}'; Razor files are not analyzed for C# impact")


def _nearest_file(csproj, filename, files):
    for parent in Path(csproj).parents:
        rel = (parent / filename).as_posix()
        if rel in files:
            return rel
    return None


def _parse_assembly_attribute(node, rel, enabled, literal):
    inc = node.get("Include", "").strip()
    if not re.fullmatch(r"[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*", inc):
        raise ValueError(f"unsupported <AssemblyAttribute> type '{inc}' in {rel}")
    params = {}
    literals = {}

    def record(key, value):
        m = _ASSEMBLY_ATTR_PARAM.fullmatch(key)
        if not m:
            raise ValueError(f"unsupported <AssemblyAttribute> metadata in {rel}")
        value = literal(value, rel)
        idx = int(m.group(1))
        if m.group(2):
            val = value.strip().lower()
            if val not in ("true", "false"):
                raise ValueError(f"unsupported <AssemblyAttribute> {key} value in {rel}: {value}")
            if idx in literals:
                raise ValueError(f"duplicate <AssemblyAttribute> {key} in {rel}")
            literals[idx] = val == "true"
        else:
            if idx in params:
                raise ValueError(f"duplicate <AssemblyAttribute> {key} in {rel}")
            params[idx] = value

    for attr, value in node.attrib.items():
        if attr in ("Condition", "Include"):
            continue
        record(attr, value)
    for child in node:
        if not enabled(child, rel):
            continue
        if len(child) or set(child.attrib) - {"Condition"}:
            raise ValueError(f"unsupported <AssemblyAttribute> metadata in {rel}")
        record(_strip_ns(child.tag), child.text or "")

    indices = sorted(params)
    if indices and indices != list(range(1, len(indices) + 1)):
        raise ValueError(f"non-contiguous <AssemblyAttribute> parameters in {rel}")
    if any(idx not in params for idx in literals):
        raise ValueError(f"<AssemblyAttribute> _IsLiteral without matching parameter in {rel}")
    return {
        "type": inc,
        "params": [{"value": params[i], "is_literal": literals.get(i, False)} for i in indices],
    }


_BENIGN_NUGET_TEST_PACKAGES = frozenset({
    "microsoft.net.test.sdk",
    "microsoft.testplatform.testhost",
    "microsoft.testplatform.objectmodel",
    "microsoft.codecoverage",
    "coverlet.collector",
    "coverlet.msbuild",
    "xunit.core",
    "xunit.runner.visualstudio",
    "xunit.v3.core",
    "xunit.v3.runner.inproc.console",
    "nunit",
    "nunit3testadapter",
    "mstest.testadapter",
    "mstest.testframework",
    "mstest.sdk",
})

# Well-known SDK/test/linker packages whose build plumbing uses custom MSBuild tasks
# or dynamic variable imports without altering user C# compiler semantics.
# Even for these packages, if the imported file exists in the local NuGet cache it is
# still inspected for hard compiler-input overrides (DefineConstants, Compile, etc.).
_BENIGN_NUGET_INFRA_PACKAGES = _BENIGN_NUGET_TEST_PACKAGES | frozenset({
    "microsoft.net.illink.tasks",
    "microsoft.aspnetcore.mvc.testing",
})

_HARD_COMPILER_INPUT_PROPERTIES = _PLANNER_REFUSED_PROPERTIES | frozenset({
    "DefineConstants",
    "DisableImplicitFrameworkDefines",
    "DisableImplicitConfigurationDefines",
    "DisableDiagnosticTracing",
    "DisableImplicitFrameworkReferences",
    "UseWPF",
    "UseWindowsForms",
    "ImportDirectoryPackagesProps",
    "LangVersion",
    "Nullable",
    "ImplicitUsings",
    "AllowUnsafeBlocks",
    "EnableDefaultCompileItems",
    "EnableDefaultItems",
    "GenerateAssemblyInfo",
    "GenerateInternalsVisibleToAttributes",
    "TargetFramework",
    "TargetFrameworks",
    "RootNamespace",
    "AssemblyName",
    "CheckForOverflowUnderflow",
    "Deterministic",
    "Features",
})

_HARD_COMPILER_INPUT_PROPERTIES_LC = frozenset(
    p.lower() for p in _HARD_COMPILER_INPUT_PROPERTIES
)

_VISIBILITY_ASSEMBLY_ATTRIBUTES = (
    "internalsvisibleto",
    "typeforwardedto",
    "ignoresaccesschecksto",
)

# Microsoft.WindowsDesktop.App is conditionally referenced by packages such as
# System.Reactive for WPF/WinForms; if a project actually requires WindowsDesktop
# types without the reference pack, the Roslyn helper fails closed on CS0246.
_ALLOWED_FRAMEWORK_REFERENCES_LC = frozenset({
    "microsoft.aspnetcore.app",
    "microsoft.netcore.app",
    "microsoft.windowsdesktop.app",
})

# Only pure diagnostic tasks are allowed in non-infra <Target> blocks; every task's
# <Output> children are also checked for hard compiler inputs.
_BENIGN_TARGET_TASKS_LC = frozenset({
    "warning",
    "error",
    "message",
})

_HARD_COMPILER_INPUT_ITEMS_LC = frozenset({
    "compile",
    "using",
    "additionalfiles",
    "internalsvisibleto",
    "projectreference",
    "packagereference",
})

_OUTPUT_REFUSED_ITEMS_LC = _HARD_COMPILER_INPUT_ITEMS_LC | frozenset({
    "analyzer",
    "assemblyattribute",
    "reference",
    "frameworkreference",
})


def _parse_nuget_package_import(imported):
    """Parse `$(NuGetPackageRoot)<pkg>/<ver>/build.../<file>.(props|targets)` safely."""
    prefix = "$(nugetpackageroot)"
    if not imported.lower().startswith(prefix):
        return None
    rest = imported[len(prefix) :].replace("\\", "/")
    parts = rest.split("/")
    if len(parts) < 4:
        return None
    for seg in parts:
        if not seg or seg in (".", "..") or "$" in seg or "\x00" in seg:
            return None
    if not parts[-1].lower().endswith((".props", ".targets")):
        return None
    build_dir = parts[2].lower()
    if build_dir not in ("build", "buildtransitive", "buildmultitargeting"):
        return None
    return parts[0].lower(), parts


def _resolve_confined_package_path(pkg_root, current_dir, raw_project):
    """Resolve a relative `<Import Project="...">` strictly inside `pkg_root` without symlinks."""
    proj = raw_project.strip()
    if not proj:
        return None
    ms_dir = "$(msbuildthisfiledirectory)"
    if proj.lower().startswith(ms_dir):
        proj = proj[len(ms_dir) :]
    if "$" in proj or "\x00" in proj:
        return None
    norm = proj.replace("\\", "/")
    if norm.startswith("/") or (len(norm) >= 2 and norm[1] == ":"):
        return None
    try:
        candidate = (current_dir / norm).resolve()
        pkg_resolved = pkg_root.resolve()
        rel = candidate.relative_to(pkg_resolved)
    except (OSError, ValueError):
        return None
    cur = pkg_resolved
    for seg in rel.parts:
        cur = cur / seg
        if cur.is_symlink():
            return None
    return cur if cur.is_file() else None


def _check_item_group_for_compiler_inputs(
    item_group, *, pkg_id, pkg_root, current_dir, in_test_sdk_program_target
):
    """Return an error reason if an `<ItemGroup>` modifies compiler inputs, else None."""
    for item in item_group:
        raw_tag = _strip_ns(item.tag)
        tag = raw_tag.lower()
        if tag == "analyzer":
            # Removing an analyzer (e.g. Microsoft.Extensions.* multi-targeting/opt-out) is benign;
            # adding an analyzer/source generator is not.
            if _attr_ci(item, "Include") or _attr_ci(item, "Update"):
                return "adds <Analyzer> source generator"
            continue
        if tag == "assemblyattribute":
            inc = _attr_ci(item, "Include")
            if any(marker in inc.lower() for marker in _VISIBILITY_ASSEMBLY_ATTRIBUTES):
                return f"adds visibility-affecting <AssemblyAttribute Include={inc!r}>"
            continue
        if tag == "reference":
            if _attr_ci(item, "Remove") or _attr_ci(item, "Update"):
                return "modifies <Reference> items"
            inc = _attr_ci(item, "Include").strip()
            parts = [p.strip() for p in inc.split(";") if p.strip()]
            if not parts or any(
                _resolve_confined_package_path(pkg_root, current_dir, p) is None for p in parts
            ):
                return f"adds external <Reference Include={inc!r}>"
            continue
        if tag == "frameworkreference":
            if _attr_ci(item, "Remove") or _attr_ci(item, "Update"):
                return "modifies <FrameworkReference> items"
            inc = _attr_ci(item, "Include").strip()
            parts = [p.strip() for p in inc.split(";") if p.strip()]
            if not parts or any(p.lower() not in _ALLOWED_FRAMEWORK_REFERENCES_LC for p in parts):
                return f"adds unsupported <FrameworkReference Include={inc!r}>"
            continue
        if tag == "compile" and in_test_sdk_program_target:
            # Microsoft.NET.Test.Sdk's GenerateProgramFile target only adds a dummy Main entry point.
            continue
        if tag in _HARD_COMPILER_INPUT_ITEMS_LC:
            return f"alters compiler/build input <{raw_tag}>"
    return None


def _check_task_outputs_for_compiler_inputs(task_el, task_tag):
    """Refuse any task `<Output>` that assigns a compiler-input property or item."""
    for desc in task_el.iter():
        if desc is task_el or _strip_ns(desc.tag).lower() != "output":
            continue
        prop_name = _attr_ci(desc, "PropertyName").strip()
        if prop_name.lower() in _HARD_COMPILER_INPUT_PROPERTIES_LC:
            return f"task <{task_tag}> writes compiler/build property <{prop_name}> via <Output>"
        item_name = _attr_ci(desc, "ItemName").strip()
        if item_name.lower() in _OUTPUT_REFUSED_ITEMS_LC:
            return f"task <{task_tag}> writes compiler/build item <{item_name}> via <Output>"
    return None


def _check_property_group_for_compiler_inputs(prop_group):
    """Return an error reason if a `<PropertyGroup>` overrides compiler inputs, else None."""
    for prop in prop_group:
        raw_tag = _strip_ns(prop.tag)
        if raw_tag.lower() in _HARD_COMPILER_INPUT_PROPERTIES_LC:
            return f"alters compiler/build input <{raw_tag}>"
    return None


def _inspect_nuget_package_build_file(rel_parts, *, pkg_id, is_allowlisted_infra):
    """Inspect a NuGet package .props/.targets in the operator's trusted NuGet cache.

    Never trusts `<NuGetPackageRoot>` from the repository's `.nuget.g.props`; only resolves
    under `NUGET_PACKAGES` or `~/.nuget/packages` without following symlinks.
    Returns `(safe, reason, file_found)`.
    """
    cache_env = os.environ.get("NUGET_PACKAGES")
    cache_root = Path(cache_env) if cache_env else (Path.home() / ".nuget" / "packages")
    if not cache_root.is_dir():
        return False, "local NuGet cache unavailable", False
    cur = cache_root.resolve()
    for seg in rel_parts:
        cur = cur / seg
        if cur.is_symlink():
            return False, "symlink in NuGet cache", True
    if not cur.is_file():
        return False, "not found in local NuGet cache", False

    pkg_root = cache_root.resolve() / rel_parts[0] / rel_parts[1]
    visited = set()

    def inspect_file(fpath, label, depth):
        if depth > 8:
            return False, "nested <Import> depth limit exceeded"
        key = str(fpath)
        if key in visited:
            return True, ""
        visited.add(key)
        try:
            st = fpath.stat()
            if st.st_size > MAX_FILE_BYTES:
                return False, "file too large to inspect"
            raw = fpath.read_text(encoding="utf-8")
        except OSError as err:
            return False, f"unreadable: {err}"
        try:
            xml_root = _project_xml(label, raw)
        except ValueError as err:
            return False, str(err)

        def inspect_container(container):
            for el in container:
                raw_tag = _strip_ns(el.tag)
                tag = raw_tag.lower()
                if tag == "propertygroup":
                    err = _check_property_group_for_compiler_inputs(el)
                    if err:
                        return False, err
                elif tag == "itemgroup":
                    err = _check_item_group_for_compiler_inputs(
                        el,
                        pkg_id=pkg_id,
                        pkg_root=pkg_root,
                        current_dir=fpath.parent,
                        in_test_sdk_program_target=False,
                    )
                    if err:
                        return False, err
                elif tag == "importgroup":
                    ok, err = inspect_container(el)
                    if not ok:
                        return False, err
                elif tag == "choose":
                    for branch in el:
                        if _strip_ns(branch.tag).lower() in ("when", "otherwise"):
                            ok, err = inspect_container(branch)
                            if not ok:
                                return False, err
                elif tag == "import":
                    proj_attr = _attr_ci(el, "Project").strip()
                    resolved = _resolve_confined_package_path(pkg_root, fpath.parent, proj_attr)
                    if resolved is not None:
                        ok, err = inspect_file(resolved, str(resolved.relative_to(pkg_root)), depth + 1)
                        if not ok:
                            return False, err
                    elif is_allowlisted_infra and "$" in proj_attr:
                        # Known SDK/test infra packages use dynamic hook imports (e.g. $(_Xunit_ImportPropsFile)).
                        continue
                    else:
                        return False, f"alters compiler/build input <Import Project={proj_attr!r}>"
                elif tag == "target":
                    tname = _attr_ci(el, "Name").strip()
                    in_test_sdk_prog = (
                        pkg_id == "microsoft.net.test.sdk" and tname.lower() == "generateprogramfile"
                    )
                    for child in el:
                        raw_ctag = _strip_ns(child.tag)
                        ctag = raw_ctag.lower()
                        if ctag == "propertygroup":
                            err = _check_property_group_for_compiler_inputs(child)
                            if err:
                                return False, err
                        elif ctag == "itemgroup":
                            err = _check_item_group_for_compiler_inputs(
                                child,
                                pkg_id=pkg_id,
                                pkg_root=pkg_root,
                                current_dir=fpath.parent,
                                in_test_sdk_program_target=in_test_sdk_prog,
                            )
                            if err:
                                return False, err
                        elif ctag in _BENIGN_TARGET_TASKS_LC or is_allowlisted_infra:
                            err = _check_task_outputs_for_compiler_inputs(child, raw_ctag)
                            if err:
                                return False, err
                            continue
                        else:
                            return False, f"executes build task <{raw_ctag}> in <Target Name={tname!r}>"
                elif tag == "usingtask":
                    if not is_allowlisted_infra:
                        return False, "declares custom <UsingTask>"
                elif tag in ("itemdefinitiongroup", "projectextensions"):
                    continue
                else:
                    return False, f"alters compiler/build input <{raw_tag}>"
            return True, ""

        return inspect_container(xml_root)

    safe, reason = inspect_file(cur, "/".join(rel_parts), 0)
    return safe, reason, True


def _check_nuget_generated_files(root_dir, csproj, has_packages, warnings):
    """Fail closed if restored NuGet props/targets import compiler-affecting package build files; warn if unrestored."""
    root_path = Path(root_dir).resolve()
    rel_parent = Path(csproj).parent
    cur = root_path
    parts = list(rel_parent.parts) if rel_parent != Path(".") else []
    for part in parts + ["obj"]:
        cur = cur / part
        if cur.is_symlink():
            raise ValueError(f"symlinked intermediate directory while checking NuGet files for {csproj}")
        if not cur.is_dir():
            if has_packages:
                warnings.append(
                    f"{csproj} declares <PackageReference> without restored obj/{Path(csproj).name}.nuget.g.props; "
                    "package build props/targets were not verified"
                )
            return

    found_any = False
    for suffix in (".nuget.g.props", ".nuget.g.targets"):
        fname = Path(csproj).name + suffix
        fpath = cur / fname
        rel_display = (rel_parent / "obj" / fname).as_posix()
        if fpath.is_symlink():
            raise ValueError(f"symlinked NuGet generated file: {rel_display}")
        if not fpath.is_file():
            continue
        found_any = True
        try:
            st = fpath.stat()
            if st.st_size > MAX_FILE_BYTES:
                raise ValueError(f"NuGet generated file too large to inspect: {rel_display}")
            raw = fpath.read_text(encoding="utf-8")
        except OSError as err:
            raise ValueError(f"cannot read NuGet generated file {rel_display}: {err}") from err
        xml_root = _project_xml(rel_display, raw)
        for el in xml_root.iter():
            if _strip_ns(el.tag).lower() == "import":
                imported = _attr_ci(el, "Project").strip()
                parsed = _parse_nuget_package_import(imported)
                if parsed is not None:
                    pkg_id, rel_parts = parsed
                    is_infra = pkg_id in _BENIGN_NUGET_INFRA_PACKAGES
                    safe, reason, file_found = _inspect_nuget_package_build_file(
                        rel_parts, pkg_id=pkg_id, is_allowlisted_infra=is_infra
                    )
                    if safe:
                        continue
                    # For standard test packages, allow only when the local NuGet cache does not
                    # contain the file (e.g. offline/synthetic CI checkouts); if the file IS present
                    # on disk and tripped a compiler-input check, always fail closed.
                    if not file_found and pkg_id in _BENIGN_NUGET_TEST_PACKAGES:
                        continue
                    detail = f" ({reason})" if reason else ""
                else:
                    detail = ""
                raise ValueError(
                    f"{csproj} imports NuGet package build file via {rel_display}: {imported or '(unknown)'}{detail}"
                )
    if has_packages and not found_any:
        warnings.append(
            f"{csproj} declares <PackageReference> without restored obj/{Path(csproj).name}.nuget.g.props; "
            "package build props/targets were not verified"
        )


def _conservative_eval_set(files, csproj_paths, cs_files, target_file):
    """Conservatively determine which projects must be strictly evaluated before full planning.

    Scans raw XML ignoring MSBuild conditions so an unrelated unsupported project cannot
    block queries about code it cannot reference, while any project that could own or
    reference the target (or has unparseable XML) stays in the strict evaluation set.
    """
    csproj_set = set(csproj_paths)
    scan = {}
    for csproj in csproj_paths:
        parent = Path(csproj).parent
        prefix = "" if parent == Path(".") else parent.as_posix() + "/"
        local = {p[len(prefix) :]: p for p in cs_files if p.startswith(prefix)}
        layer_files = [csproj]
        for extra in (
            _nearest_file(csproj, "Directory.Build.props", files),
            _nearest_file(csproj, "Directory.Packages.props", files),
            f"{csproj}.user" if f"{csproj}.user" in files else None,
            _nearest_file(csproj, "Directory.Build.targets", files),
        ):
            if extra:
                layer_files.append(extra)

        uncertain = False
        roots = []
        for rel in layer_files:
            try:
                roots.append(_project_xml(rel, files[rel]))
            except ValueError:
                uncertain = True
                break

        if uncertain:
            scan[csproj] = {
                "uncertain": True,
                "owned_cs": set(cs_files),
                "covered_cs": set(),
                "ref_paths": set(csproj_paths),
                "packages": set(),
                "package_ids": {Path(csproj).stem},
                "refs_all": True,
                "id_wildcard": True,
            }
            continue

        defaults_disabled = False
        ref_paths = set()
        packages = set()
        package_ids = {Path(csproj).stem}
        owned_cs = set(local.values())
        covered_inc = set()
        covered_rem = set()
        has_dynamic_compile = False
        refs_all = False
        id_wildcard = False

        for xml_root in roots:
            for group in xml_root:
                gtag = _strip_ns(group.tag)
                group_cond = bool(group.get("Condition", "").strip())
                if gtag == "PropertyGroup":
                    for node in group:
                        key = _strip_ns(node.tag)
                        val = (node.text or "").strip()
                        node_cond = group_cond or bool(node.get("Condition", "").strip())
                        if key in ("EnableDefaultItems", "EnableDefaultCompileItems"):
                            if not node_cond and val.lower() == "false":
                                defaults_disabled = True
                        elif key in ("AssemblyName", "PackageId") and val:
                            if "$(" in val or "@(" in val:
                                id_wildcard = True
                            else:
                                package_ids.add(val)
                elif gtag == "ItemGroup":
                    for node in group:
                        key = _strip_ns(node.tag)
                        node_cond = group_cond or bool(node.get("Condition", "").strip())
                        inc = node.get("Include", "").strip()
                        rem = node.get("Remove", "").strip()
                        if key == "ProjectReference":
                            if not inc or "$(" in inc or "@(" in inc:
                                refs_all = True
                            else:
                                for part in inc.split(";"):
                                    part = part.strip()
                                    if not part:
                                        continue
                                    resolved = relative_target(csproj, part.replace("\\", "/"))
                                    if resolved in csproj_set:
                                        ref_paths.add(resolved)
                                    else:
                                        refs_all = True
                        elif key in ("PackageReference", "GlobalPackageReference"):
                            raw_pkgs = inc or node.get("Update", "").strip()
                            if "$(" in raw_pkgs or "@(" in raw_pkgs:
                                refs_all = True
                            else:
                                for pkg in raw_pkgs.split(";"):
                                    pkg = pkg.strip()
                                    if pkg:
                                        packages.add(pkg)
                        elif key == "Compile":
                            if inc:
                                if "$(" in inc or "@(" in inc:
                                    has_dynamic_compile = True
                                else:
                                    for pat in inc.replace("\\", "/").split(";"):
                                        pat = pat.strip()
                                        if not pat:
                                            continue
                                        if "*" in pat or "?" in pat:
                                            if ".." in pat.split("/") or pat.startswith("/"):
                                                has_dynamic_compile = True
                                            else:
                                                rx = _csproj_glob_regex(pat)
                                                matches = {p for k, p in local.items() if rx.match(k)}
                                                owned_cs.update(matches)
                                                if not node_cond:
                                                    covered_inc.update(matches)
                                        else:
                                            path = relative_target(csproj, pat)
                                            if path:
                                                owned_cs.add(path)
                                                if not node_cond:
                                                    covered_inc.add(path)
                            if rem and not node_cond and "$(" not in rem and "@(" not in rem:
                                for pat in rem.replace("\\", "/").split(";"):
                                    pat = pat.strip()
                                    if not pat:
                                        continue
                                    if "*" in pat or "?" in pat:
                                        if ".." not in pat.split("/") and not pat.startswith("/"):
                                            rx = _csproj_glob_regex(pat)
                                            covered_rem.update(p for k, p in local.items() if rx.match(k))
                                    else:
                                        path = relative_target(csproj, pat)
                                        if path:
                                            covered_rem.add(path)
                elif gtag == "Import":
                    # An explicit <Import> could bring in ProjectReferences or Compile items;
                    # treat conservatively as potentially relevant so strict evaluation catches it.
                    refs_all = True
                    has_dynamic_compile = True

        covered_cs = ((set() if defaults_disabled else set(local.values())) | covered_inc) - covered_rem
        if has_dynamic_compile:
            owned_cs = set(cs_files)
        scan[csproj] = {
            "uncertain": False,
            "owned_cs": owned_cs,
            "covered_cs": covered_cs,
            "ref_paths": ref_paths,
            "packages": packages,
            "package_ids": package_ids,
            "refs_all": refs_all,
            "id_wildcard": id_wildcard,
        }

    by_package = {}
    wildcard_ids = set()
    for path, info in scan.items():
        if info["id_wildcard"]:
            wildcard_ids.add(path)
        for name in info["package_ids"]:
            by_package.setdefault(name.casefold(), set()).add(path)

    dependents = {}
    forward = {}
    for path, info in scan.items():
        deps = set(info["ref_paths"])
        if info["refs_all"]:
            deps = set(csproj_paths)
        else:
            for pkg in info["packages"]:
                deps |= by_package.get(pkg.casefold(), set())
            if info["packages"]:
                deps |= wildcard_ids
        forward[path] = deps
        for dep in deps:
            dependents.setdefault(dep, set()).add(path)

    relevant = set()
    pending = [p for p, info in scan.items() if info["uncertain"] or target_file in info["owned_cs"]]
    while pending:
        p = pending.pop()
        if p not in relevant:
            relevant.add(p)
            pending.extend(dependents.get(p, ()))

    # Also include transitive forward ProjectReference dependencies needed to compile relevant projects.
    eval_set = set()
    f_pending = list(relevant)
    while f_pending:
        p = f_pending.pop()
        if p not in eval_set:
            eval_set.add(p)
            f_pending.extend(scan[p]["ref_paths"])
    return eval_set, scan


def _build_project_plan(files, dotnet_root, operator_ref_mount, target_file, target_name, root_dir, warnings):
    configuration = os.environ.get("SIRIUS_CSHARP_CONFIGURATION", "Debug")
    if configuration not in ("Debug", "Release"):
        raise ValueError("SIRIUS_CSHARP_CONFIGURATION must be Debug or Release")
    operator_props = _parse_operator_properties()
    csproj_paths = sorted(p for p in files if p.endswith(".csproj"))
    if not csproj_paths:
        raise ValueError("expected at least one .csproj file for C# semantic impact")

    cs_files = sorted(p for p in files if is_source(p))
    eval_set, scan = _conservative_eval_set(files, csproj_paths, cs_files, target_file)

    projects = {}
    names = {}
    chosen_sdk = None
    for csproj in csproj_paths:
        if csproj not in eval_set:
            continue
        root = _project_xml(csproj, files[csproj])
        sdk_name = root.get("Sdk", "").strip()
        if sdk_name not in SDK_IMPLICIT_USINGS:
            raise ValueError(f"unsupported .NET SDK '{sdk_name}' in {csproj}")

        layers = []
        build_props = _nearest_file(csproj, "Directory.Build.props", files)
        import_packages_props = True
        if build_props:
            bp_xml = _project_xml(build_props, files[build_props])
            layers.append((build_props, bp_xml, "build_props"))
            bp_props, _ = _project_values([(build_props, bp_xml, "build_props")], configuration, "", operator_props)
            if bp_props.get("ImportDirectoryPackagesProps") == "false":
                import_packages_props = False

        if import_packages_props:
            pkg_props = _nearest_file(csproj, "Directory.Packages.props", files)
            if pkg_props:
                layers.append((pkg_props, _project_xml(pkg_props, files[pkg_props]), "packages_props"))

        layers.append((csproj, root, "csproj"))

        user_file = f"{csproj}.user"
        if user_file in files:
            layers.append((user_file, _project_xml(user_file, files[user_file]), "user"))

        build_targets = _nearest_file(csproj, "Directory.Build.targets", files)
        if build_targets:
            layers.append((build_targets, _project_xml(build_targets, files[build_targets]), "build_targets"))

        outer, _ = _project_values(layers, configuration, "", operator_props)
        multi = outer.get("TargetFrameworks")
        if multi and outer.get("TargetFramework"):
            raise ValueError(f"conflicting target frameworks in {csproj}")
        raw = multi or outer.get("TargetFramework", "")
        tfms = list(dict.fromkeys(t.strip() for t in raw.split(";") if t.strip()))
        if not tfms or (not multi and len(tfms) != 1):
            raise ValueError(f"missing or invalid TargetFramework in {csproj}")

        project_has_packages = False
        for tfm in tfms:
            props, items = _project_values(layers, configuration, tfm if multi else "", operator_props)
            if props.get("TargetFrameworks") != multi or props["TargetFramework"] != tfm:
                raise ValueError(f"unstable target framework in {csproj}")
            chosen_sdk, ref_dirs, defines = _select_sdk_and_ref_packs(dotnet_root, tfm, operator_ref_mount)
            _, _, _, default_lang_version = _parse_tfm(tfm)
            if props.get("DisableImplicitFrameworkDefines", "").lower() == "true":
                defines = []
            if props.get("DisableImplicitConfigurationDefines", "").lower() != "true":
                defines.append(configuration.upper())
            defines.extend(s for s in re.split(r"[;,\s]+", props["DefineConstants"]) if s)
            if props.get("DisableDiagnosticTracing", "").lower() == "true":
                defines = [s for s in defines if s != "TRACE"]
            if any(not re.fullmatch(r"[A-Za-z_]\w*", s) for s in defines):
                raise ValueError(f"invalid DefineConstants in {csproj}")

            parent = Path(csproj).parent
            prefix = "" if parent == Path(".") else parent.as_posix() + "/"
            local = {p[len(prefix) :]: p for p in cs_files if p.startswith(prefix)}
            defaults = all(
                props.get(k, "true").lower() != "false"
                for k in ("EnableDefaultItems", "EnableDefaultCompileItems")
            )
            selected = set(local.values()) if defaults else set()
            refs = []
            usings = []
            packages = []
            friends = []
            assembly_attrs = []
            web = sdk_name in ("Microsoft.NET.Sdk.Web", "Microsoft.NET.Sdk.Razor")
            name = props.get("AssemblyName") or Path(csproj).stem
            if props.get("ImplicitUsings", "").lower() in ("true", "enable"):
                usings.extend(SDK_IMPLICIT_USINGS[sdk_name])
            for tag, node in items:
                if tag == "AssemblyAttribute":
                    assembly_attrs.append(node)
                    continue
                inc = node.get("Include", "").strip()
                rem = node.get("Remove", "").strip()
                if tag == "PackageReference":
                    packages.extend(p.strip() for p in (inc or node.get("Update", "")).split(";") if p.strip())
                elif tag == "Reference":
                    raise ValueError(f"unsupported direct <Reference> in {csproj}")
                elif bool(inc) == bool(rem):
                    raise ValueError(f"unsupported <{tag}> in {csproj}")
                elif tag == "FrameworkReference":
                    if inc not in ("Microsoft.AspNetCore.App", "Microsoft.NETCore.App"):
                        raise ValueError(f"unsupported <FrameworkReference> '{inc or rem}' in {csproj}")
                    web = web or inc == "Microsoft.AspNetCore.App"
                elif tag == "InternalsVisibleTo":
                    if not inc:
                        raise ValueError(f"unsupported <InternalsVisibleTo> in {csproj}")

                    def assembly_name(match, name=name, csproj=csproj):
                        return name if "AssemblyName" in match.group() else Path(csproj).stem

                    friends.extend(
                        f.strip() for f in _ASSEMBLY_NAME.sub(assembly_name, inc).split(";") if f.strip()
                    )
                elif tag == "ProjectReference":
                    path = relative_target(csproj, inc.replace("\\", "/"))
                    if not inc or path not in csproj_paths:
                        raise ValueError(f"unresolved <ProjectReference> '{inc}' in {csproj}")
                    # Build-order references give the compiler no assembly.
                    if node.get("ReferenceOutputAssembly", "").lower() != "false":
                        refs.append(path)
                elif tag == "Using":
                    if inc:
                        usings.append(inc)
                    else:
                        usings = [u for u in usings if u != rem]
                elif tag == "Compile":
                    for pattern in (inc or rem).replace("\\", "/").split(";"):
                        pattern = pattern.strip()
                        if not pattern:
                            continue
                        if "*" in pattern or "?" in pattern:
                            if ".." in pattern.split("/") or pattern.startswith("/"):
                                raise ValueError(f"unsupported Compile glob in {csproj}: {pattern}")
                            rx = _csproj_glob_regex(pattern)
                            matches = {p for key, p in local.items() if rx.match(key)}
                        else:
                            path = relative_target(csproj, pattern)
                            if not path or (inc and path not in cs_files):
                                raise ValueError(
                                    f"missing or unsupported Compile input in {csproj}: {pattern}"
                                )
                            matches = {path}
                        if inc:
                            if selected & matches:
                                raise ValueError(f"duplicate Compile input in {csproj}: {pattern}")
                            selected.update(matches)
                        else:
                            selected.difference_update(matches)

            project_has_packages = project_has_packages or bool(packages)
            if names.setdefault(name, csproj) != csproj:
                raise ValueError(f"duplicate assembly name '{name}' across {names[name]} and {csproj}")
            default_output = (
                "Exe" if sdk_name in ("Microsoft.NET.Sdk.Web", "Microsoft.NET.Sdk.BlazorWebAssembly") else "Library"
            )
            output = props.get("OutputType", default_output).lower()
            if output not in ("exe", "winexe", "library"):
                raise ValueError(f"unsupported OutputType in {csproj}")
            projects[csproj, tfm] = {
                "name": f"{name}@{tfm}",
                "assembly_name": name,
                "files": sorted(selected),
                "ref_paths": refs,
                "packages": packages,
                "package_ids": {name, Path(csproj).stem}
                | {
                    (node.text or "").strip()
                    for layer in layers
                    for node in layer[1].iter()
                    if _strip_ns(node.tag) == "PackageId"
                },
                "razor_sdk": sdk_name in RAZOR_SDKS,
                "web": web,
                "transitive": props.get("DisableTransitiveProjectReferences", "").lower() != "true",
                # The SDK writes these attributes together with the other assembly information.
                "internals_visible_to": []
                if any(
                    props.get(k, "").lower() == "false"
                    for k in ("GenerateAssemblyInfo", "GenerateInternalsVisibleToAttributes")
                )
                else list(dict.fromkeys(friends)),
                "assembly_attributes": []
                if props.get("GenerateAssemblyInfo", "").lower() == "false"
                else assembly_attrs,
                "ref_dirs": ref_dirs,
                "defines": sorted(set(defines)),
                "implicit_usings": list(dict.fromkeys(usings)),
                "nullable": props.get("Nullable", "disable"),
                "allow_unsafe": props.get("AllowUnsafeBlocks", "").lower() == "true",
                "output_kind": "dll" if output == "library" else "exe",
                "lang_version": props.get("LangVersion") or default_lang_version,
            }
        _check_nuget_generated_files(root_dir, csproj, project_has_packages, warnings)

    covered_files = {f for proj in projects.values() for f in proj["files"]} | {
        f for p in csproj_paths if p not in eval_set for f in scan[p]["covered_cs"]
    }
    uncovered = sorted(set(cs_files) - covered_files)
    if uncovered:
        raise ValueError("uncompiled C# source outside all .csproj graphs: " + ", ".join(uncovered[:3]))

    relevant = _relevant_projects([(path, proj) for (path, _), proj in projects.items()], target_file)
    _check_razor(
        files,
        {path for (path, _), proj in projects.items() if path in relevant and proj["razor_sdk"]},
        csproj_paths,
        target_name,
    )

    # Each target can have its own references, files, and preprocessor symbols.
    ordered = []
    visiting = set()
    done = set()

    def nearest(dep, key):
        candidates = [
            (_tfm_rank(t), t) for p, t in projects if p == dep and _tfm_compatible(t, key[1])
        ]
        if not candidates:
            raise ValueError(f"project {dep} has no TargetFramework compatible with {key[1]}")
        return dep, max(candidates)[1]

    def topo(key):
        if key in visiting:
            raise ValueError(f"cyclic <ProjectReference> involving {key[0]}")
        if key in done:
            return
        visiting.add(key)
        proj = projects[key]
        if proj["packages"] and not operator_ref_mount:
            raise ValueError(
                f"{key[0]} declares <PackageReference>; supply operator-trusted "
                "reference DLLs via SIRIUS_CSHARP_REF_DIR"
            )
        for dep in proj["ref_paths"]:
            topo(nearest(dep, key))
        # References flow through projects. As in a NuGet restore, pick every target
        # framework for the project being compiled, not for the one in between.
        reached = {}
        pending = [nearest(dep, key) for dep in proj["ref_paths"]]
        web = proj["web"]
        while pending:
            dep = pending.pop(0)
            if dep in reached:
                continue
            topo(dep)
            reached[dep] = projects[dep]["name"]
            web = web or projects[dep]["web"]
            pending.extend(nearest(p, key) for p in projects[dep]["ref_paths"])
        direct = {nearest(dep, key) for dep in proj["ref_paths"]}
        proj["references"] = [n for dep, n in reached.items() if proj["transitive"] or dep in direct]
        if web:
            proj["ref_dirs"].append(_reference_pack(dotnet_root, "Microsoft.AspNetCore.App.Ref", key[1]))
        visiting.remove(key)
        done.add(key)
        ordered.append(proj)

    for key in projects:
        if key[0] in relevant:
            topo(key)
    if not ordered or chosen_sdk is None:
        raise ValueError(f"no active declaration: no project compiles {target_file}")
    internal = ("ref_paths", "packages", "package_ids", "razor_sdk", "web", "transitive")
    return chosen_sdk, [{k: v for k, v in proj.items() if k not in internal} for proj in ordered]


def _sandbox_path_for(host_path, dotnet_root, dotnet_mount):
    if dotnet_mount:
        rel = host_path.relative_to(dotnet_root).as_posix()
        return f"{dotnet_mount}/{rel}"
    return str(host_path)


def _prepare_operator_refs():
    ref_dir = os.environ.get("SIRIUS_CSHARP_REF_DIR")
    if not ref_dir:
        return [], None
    root = Path(ref_dir)
    if not root.is_absolute() or root.is_symlink() or not root.is_dir():
        raise ValueError("SIRIUS_CSHARP_REF_DIR must be an absolute directory of .dll files")
    mounts = []
    dlls = sorted(root.iterdir(), key=lambda p: p.name)
    for item in dlls:
        if item.is_symlink():
            raise ValueError(f"SIRIUS_CSHARP_REF_DIR must not contain symlinks: {item.name}")
        if item.is_file() and item.suffix.lower() == ".dll":
            mounts.append((item, f"/opt/csharp-refs/{item.name}"))
    if not mounts:
        raise ValueError("expected readable regular .dll files in SIRIUS_CSHARP_REF_DIR")
    return mounts, "/opt/csharp-refs"


def analyze(request):
    root = request.get("root", ".")
    files, warnings = collect(
        root,
        lambda p: (
            is_source(p)
            or p.endswith((".csproj", ".csproj.user", *RAZOR))
            or Path(p).name in ("Directory.Build.props", "Directory.Build.targets", "Directory.Packages.props")
        ),
        allow_source_free_links=True,
        allow_non_input_files=True,
        extra_skip=EXTRA_SKIP,
    )
    if warnings:
        raise ValueError(warnings[0])

    helper = os.environ.get("SIRIUS_CSHARP_INDEX") or shutil.which("sirius-csharp-index.dll")
    if not helper or not os.path.isabs(helper) or not os.path.isfile(helper):
        raise ValueError("build sirius-csharp-index.dll and set SIRIUS_CSHARP_INDEX to its absolute path")
    helper_path = Path(helper).resolve()

    dotnet_root = _locate_dotnet_root()
    ref_mounts, operator_ref_mount = _prepare_operator_refs()
    target = request["target"]
    rel = target["file"]
    if rel not in files:
        raise ValueError(f"target file not in workspace snapshot: {rel}")
    entries, _ = symbols(rel, files[rel], include_data=True)
    matches = [(entry, col) for entry, col, _ in entries if entry["id"] == target["id"]]
    if len(matches) != 1:
        raise ValueError("target declaration no longer matches its source anchor")
    entry, char_col = matches[0]
    chosen_sdk, plan_projects = _build_project_plan(
        files, dotnet_root, operator_ref_mount, rel, entry["name"], root, warnings
    )
    line_text = source_lines(files[rel])[entry["line"] - 1]
    utf16_col = len(line_text[: char_col - 1].encode("utf-16-le")) // 2 + 1

    # Mount dotnet_root at /opt/dotnet if it lives outside /usr or under /usr/local.
    dotnet_str = str(dotnet_root)
    under_usr = dotnet_str.startswith("/usr/") and not dotnet_str.startswith("/usr/local/")
    dotnet_mount = None if under_usr else "/opt/dotnet"

    mounts = [(helper_path, "/opt/sirius-csharp-index.dll")] + ref_mounts
    if dotnet_mount:
        mounts.append((dotnet_root, dotnet_mount))

    for proj in plan_projects:
        proj["ref_dirs"] = [_sandbox_path_for(d, dotnet_root, dotnet_mount) for d in proj["ref_dirs"]]
        if operator_ref_mount:
            proj["ref_dirs"].append(operator_ref_mount)

    plan = {
        "target": {
            "file": rel,
            "line": entry["line"],
            "col": utf16_col,
            "name": entry["name"],
        },
        "projects": plan_projects,
    }

    roslyn_dir = _sandbox_path_for(chosen_sdk / "Roslyn" / "bincore", dotnet_root, dotnet_mount)
    dotnet_exe = _sandbox_path_for(dotnet_root / "dotnet", dotnet_root, dotnet_mount)
    env_cmd = [
        "/usr/bin/env",
        "DOTNET_CLI_TELEMETRY_OPTOUT=1",
        "DOTNET_EnableDiagnostics=0",
        f"DOTNET_ROOT={dotnet_mount or dotnet_str}",
        dotnet_exe,
        "exec",
        "--runtimeconfig",
        f"{roslyn_dir}/csc.runtimeconfig.json",
        "--depsfile",
        f"{roslyn_dir}/csc.deps.json",
        "/opt/sirius-csharp-index.dll",
    ]

    sources = {p: text for p, text in files.items() if is_source(p)}
    with isolated_snapshot(sources, mounts) as (prefix, deadline):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise ValueError("C# indexing timed out before Roslyn launch")
        result = subprocess.run(
            prefix + env_cmd,
            input=json.dumps(plan).encode("utf-8"),
            capture_output=True,
            timeout=remaining,
            check=False,
        )

    if result.returncode or not result.stdout.endswith(b"OK\0"):
        error = result.stderr.decode("utf-8", errors="replace").strip()[:600]
        raise ValueError(error or "Roslyn indexer failed")

    fields = result.stdout.split(b"\0")[:-2]
    if len(fields) % 4:
        raise ValueError("invalid Roslyn indexer output stream")

    contexts = {rel: entries}
    lines_by_file = {}
    refs = []
    seen = set()
    for i in range(0, len(fields), 4):
        kind, path_b, row_b, col_b = fields[i : i + 4]
        if kind != b"R":
            raise ValueError("invalid Roslyn record kind")
        path = path_b.decode("utf-8")
        if path not in sources:
            raise ValueError(f"Roslyn returned unknown workspace file: {path}")
        row = int(row_b)
        utf16_c = int(col_b)
        if path not in lines_by_file:
            lines_by_file[path] = source_lines(sources[path])
        file_lines = lines_by_file[path]
        if not 1 <= row <= len(file_lines):
            raise ValueError(f"invalid reference line in {path}")
        line_str = file_lines[row - 1]
        encoded16 = line_str.encode("utf-16-le")
        if not 1 <= utf16_c <= len(encoded16) // 2 + 1:
            raise ValueError(f"invalid reference column in {path}")
        prefix_str = encoded16[: 2 * (utf16_c - 1)].decode("utf-16-le")
        char_c = len(prefix_str) + 1
        key = (path, row, char_c)
        if key in seen:
            continue
        seen.add(key)

        ref = {
            "file": path,
            "line": row,
            "column": char_c,
            "is_test": is_test_file(path),
            "snippet": line_str.strip()[:240],
            "provenance": "compiler_verified",
        }
        if path not in contexts:
            contexts[path], _ = symbols(path, sources[path], include_data=True)
        byte_c = len(prefix_str.encode("utf-8"))
        point = (row - 1, byte_c)
        for sym, _, (start, end) in reversed(contexts[path]):
            if sym["kind"] in {"method", "function", "struct", "class", "interface"} and start <= point < end:
                ref["enclosing_symbol"] = sym["qualified_name"]
                ref["declaration"] = {"line": sym["line"], "signature": sym["signature"]}
                break
        refs.append(ref)

    return {"ok": True, "references": refs, "provenance": "compiler_verified", "warnings": warnings}


def _handle_doctor(request):
    root = request.get("root", ".")
    try:
        helper = os.environ.get("SIRIUS_CSHARP_INDEX") or shutil.which("sirius-csharp-index.dll")
        if not helper or not os.path.isabs(helper) or not os.path.isfile(helper):
            raise ValueError("build sirius-csharp-index.dll and set SIRIUS_CSHARP_INDEX to its absolute path")
        _locate_dotnet_root()
        probe_sandbox()
        files, warnings = collect(
            root,
            lambda p: p.endswith(".csproj"),
            allow_source_free_links=True,
            allow_non_input_files=True,
            extra_skip=EXTRA_SKIP,
        )
        if warnings:
            raise ValueError(warnings[0])
        csprojs = sorted(p for p in files if p.endswith(".csproj"))
        if not csprojs:
            raise ValueError("expected at least one .csproj file for C# semantic impact")
        return {
            "ok": True,
            "impact_ready": True,
            "workspace_resolved": True,
            "summary": f"C# impact prerequisites (.NET SDK, sirius-csharp-index.dll, bubblewrap, {len(csprojs)} .csproj) verified.",
        }
    except Exception as exc:  # noqa: BLE001
        return {
            "ok": True,
            "impact_ready": False,
            "workspace_resolved": False,
            "summary": f"C# semantic impact unavailable: {exc}",
            "hint": "Install the .NET SDK, build sirius-csharp-index.dll (SIRIUS_CSHARP_INDEX), and ensure working Linux bubblewrap.",
        }


def handle(request):
    op = request["op"]
    if op == "handshake":
        return {
            "ok": True,
            "language": "csharp",
            "version": __version__,
            "protocol": "sirius.adapter.v1",
            "detect_extensions": list(SOURCE),
            "trust_files": list(TRUST_CONFIG_FILES),
            "capabilities": ["sigs", "lookup", "trust", "holes", "impact", "doctor"],
        }
    if op == "doctor":
        return _handle_doctor(request)
    if op == "impact":
        return semantic_result(analyze, request)
    if op == "trust":
        return _handle_trust(request)
    if op == "holes":
        return _handle_holes(request)
    if op not in ("sigs", "lookup"):
        return {"ok": False, "message": f"unsupported op: {op}"}
    scope = request.get("scope")
    segments(scope or ".")
    file = request.get("file")
    if file and scope:
        scoped, selected = segments(scope), segments(file)
        if selected[: len(scoped)] != scoped:
            return {"ok": True, "symbols": [], "warnings": []}
    files, warnings = collect(
        request.get("root", "."),
        lambda p: is_source(p) or p.endswith(RAZOR) or p.endswith(".csproj"),
        file or scope,
        allow_source_free_links=True,
        allow_non_input_files=True,
        extra_skip=EXTRA_SKIP,
    )
    razor_files = sorted(p for p in files if p.endswith(RAZOR))
    if razor_files:
        warnings.append(
            f"{len(razor_files)} Razor file(s) (.razor/.cshtml) in scope are not parsed by C# AST {op}: "
            + ", ".join(razor_files[:3])
        )
    analyzer_projs = sorted(
        p for p, text in files.items() if p.endswith(".csproj") and re.search(r"<\s*Analyzer\b", text)
    )
    if analyzer_projs:
        warnings.append(
            f"C# project(s) declare <Analyzer> source generators whose generated symbols are not visible to AST {op}: "
            + ", ".join(analyzer_projs[:3])
        )
    gen_attr_files = sorted(
        p
        for p, text in files.items()
        if is_source(p)
        and re.search(r"\[\s*(?:GeneratedRegex|JsonSerializable|LoggerMessage|LibraryImport)\b", text)
    )
    if gen_attr_files and not analyzer_projs:
        warnings.append(
            f"C# source file(s) use source-generator attributes whose generated symbols are not visible to AST {op}: "
            + ", ".join(gen_attr_files[:3])
        )
    class_kind = "class" if request.get("supports_class_kind") else "struct"
    result = []
    for path, text in sorted(files.items()):
        if not is_source(path):
            continue
        if not request.get("include_tests") and is_test_file(path):
            continue
        entries, errors = symbols(path, text, include_data=op == "lookup", class_kind=class_kind)
        warnings.extend(errors)
        result.extend(entry for entry, _, _ in entries)
    return {"ok": True, "symbols": result, "warnings": warnings}
