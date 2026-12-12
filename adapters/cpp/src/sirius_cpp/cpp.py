"""Tree-sitter C++ declarations and compiler references in a compilation database."""

import json
import os
import re
import shlex
import shutil
import subprocess
import time
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from sirius_python.lsp import WORK, isolated_snapshot, semantic_result, source_lines
from sirius_python.workspace import collect, segments, test_file

from . import __version__

UNITS = (".cc", ".cpp", ".cxx")
BUILD_UNITS = UNITS + (".c",)
HEADERS = (".h", ".hh", ".hpp", ".hxx", ".ipp", ".inl", ".tpp", ".tcc")
SOURCE = UNITS + HEADERS
# CMake emits this configure-time probe next to the compilation database.
# Generated application sources under build/ still need their own commands.
CMAKE_PROBE = re.compile(r"(?:^|/)CMakeFiles/\d+(?:\.\d+)+/CompilerIdCXX/CMakeCXXCompilerId\.cpp$")


# Units parse independently. A few at once fit larger projects into the deadline.
MAX_INDEXERS = 4
# Sanitizers change feature-test macros, so Clang needs them. Options naming a file
# (such as -fsanitize-ignorelist) stay unsupported.
SANITIZER = re.compile(r"-f(?:no-)?sanitize(?:-recover|-trap)?(?:=[a-z][\w,-]*)?")


def is_source(path):
    return path.endswith(SOURCE) and not CMAKE_PROBE.search(path)


def symbols(rel, source, *, include_data=True):
    import tree_sitter_cpp
    from tree_sitter import Language, Parser

    data = source.encode()
    tree = Parser(Language(tree_sitter_cpp.language())).parse(data)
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


def compile_database(raw, root, sources):
    # The host pathname is used only to translate absolute strings in the DB.
    # All actual reads use the pinned root; Clang sees only /work and its toolchain.
    label = os.path.abspath(root)

    def mapped(path, base):
        absolute = os.path.normpath(os.path.join(base, path))
        if os.path.commonpath([label, absolute]) != label:
            raise ValueError(f"compile database path outside workspace: {path}")
        return os.path.relpath(absolute, label)

    def operand(flags, flag):
        value = next(flags, None)
        if value is None:
            raise ValueError(f"missing compilation database operand for {flag}")
        return value

    commands, covered = set(), set()
    rows = json.loads(raw)
    if not isinstance(rows, list):
        raise TypeError("expected an array of compilation commands")
    for row in rows:
        directory = os.path.normpath(os.path.join(label, row["directory"]))
        unit = mapped(row["file"], directory)
        if unit not in sources or not unit.endswith(BUILD_UNITS):
            raise ValueError(f"unsupported or absent compilation unit: {unit}")
        if "arguments" in row:
            args = row["arguments"]
        elif isinstance(row.get("command"), str):
            args = shlex.split(row["command"])
        else:
            raise TypeError(f"expected compiler arguments or a command string for {unit}")
        if not isinstance(args, list) or not all(isinstance(arg, str) for arg in args):
            raise ValueError(f"expected a list of compiler arguments for {unit}")
        driver = Path(args[0]).name if args else ""
        if not re.fullmatch(r"(?:c\+\+|g\+\+|clang\+\+|clang|gcc|cc)(?:-[0-9.]+)?", driver):
            raise ValueError(f"unsupported compiler driver for {unit}")
        normalized = []
        # The helper uses clang++ as its driver. C callers of shared declarations
        # need C parsing and language linkage, even in a mostly C++ project.
        if unit.endswith(".c") and "++" not in driver:
            normalized.extend(["-x", "c"])
        workspace_system_headers = False
        flags = iter(args[1:])
        inputs = 0

        for arg in flags:
            if arg in ("-o", "-MF", "-MT", "-MQ"):
                operand(flags, arg)
            elif arg in (
                "-c",
                "-MD",
                "-MMD",
                "-MP",
                "-pipe",
                "-fcolor-diagnostics",
                "-fno-color-diagnostics",
                "-pedantic",
                "-pedantic-errors",
                "-w",
            ) or re.fullmatch(r"-g(?:gdb)?[0-3]?|-fdiagnostics-color=(?:always|auto|never)", arg):
                continue
            elif arg.startswith(("-I", "-iquote", "-isystem")):
                option = next(key for key in ("-I", "-iquote", "-isystem") if arg.startswith(key))
                value = arg[len(option) :] or operand(flags, arg)
                if (
                    option == "-isystem"
                    and (value == "/usr/include" or value.startswith("/usr/include/"))
                    and ".." not in value.split("/")
                    and os.path.commonpath([label, value]) != label
                ):
                    # Only the existing read-only system tree. Never add a host mount.
                    path = os.path.normpath(value)
                else:
                    path = os.path.normpath(os.path.join(WORK, mapped(value, directory)))
                    if option == "-isystem":
                        workspace_system_headers = True
                normalized.extend([option, path])
            elif arg.startswith(("-D", "-U")):
                value = operand(flags, arg) if len(arg) == 2 else arg[2:]
                name = re.match(r"\w+", value)
                if not name:
                    raise ValueError(f"invalid macro option for {unit}")
                normalized.extend([arg[:2], value])
            elif re.fullmatch(r"-W(?!no-)[\w=+-]+", arg):
                # Warnings never affect name binding. Forwarding these could only reject a unit,
                # through -Werror or a warning that Clang doesn't know.
                continue
            elif re.fullmatch(r"-Wno-[\w=+-]+|-O[0-3szg]|-Ofast|-std=[\w+]+", arg) or SANITIZER.fullmatch(arg) or arg in (
                "-pthread",
                "-fPIC",
                "-fpic",
                "-fPIE",
                "-fpie",
                "-fno-exceptions",
                "-fno-rtti",
                "-fomit-frame-pointer",
                "-fno-omit-frame-pointer",
                "-fvisibility=default",
                "-fvisibility=hidden",
                "-fvisibility=protected",
                "-fvisibility-inlines-hidden",
                "-ffunction-sections",
                "-fdata-sections",
            ):
                normalized.append(arg)
            elif not arg.startswith("-") and mapped(arg, directory) == unit:
                inputs += 1
            else:
                raise ValueError(f"unsupported compile option for {unit}: {arg}")
        if inputs != 1:
            raise ValueError(f"expected exactly one compiler input matching {unit}")
        if workspace_system_headers:
            # libclang skips references in system headers. Override classification
            # for this unit without changing search order or Clang's de-duplication
            # of built-in include paths. The helper only reports workspace sites.
            normalized.append("--no-system-header-prefix=")
        commands.add((unit, tuple(normalized)))
        covered.add(unit)
    missing = sorted(p for p in sources if p.endswith(UNITS) and p not in covered)
    if not any(p.endswith(UNITS) for p in covered) or missing:
        raise ValueError("incomplete compilation database: " + (", ".join(missing[:3]) or "no C++ units"))
    return sorted(commands)


def index_unit(prefix, deadline, command, name):
    unit, flags = command
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise ValueError(f"C++ indexing timed out before {unit}")
    result = subprocess.run(
        prefix + ["/opt/sirius-cpp-index", name, *flags, "-c", f"{WORK}/{unit}"],
        capture_output=True,
        timeout=remaining,
        check=False,
    )
    # libclang can report a recoverable parse error and still emit a partial
    # index. Only accept a complete stream from a successful invocation.
    if result.returncode or not result.stdout.endswith(b"OK\0"):
        error = result.stderr.decode(errors="replace").strip()[:500]
        raise ValueError(f"could not index {unit}: {error or 'incomplete compiler index'}")
    fields = result.stdout.split(b"\0")[:-2]
    if len(fields) % 5:
        raise ValueError(f"invalid compiler index for {unit}")
    for i in range(0, len(fields), 5):
        kind, usr, path, row, col = fields[i : i + 5]
        path = os.path.normpath(path.decode())
        if not path.startswith(WORK + "/") or (
            kind != b"I" and (kind not in (b"D", b"F", b"R") or not usr)
        ):
            raise ValueError(f"invalid compiler record for {unit}")
        yield kind, usr, (path[len(WORK) + 1 :], int(row), int(col))


def index_units(prefix, deadline, commands, name):
    """Index units concurrently and yield their records in command order."""
    executor = ThreadPoolExecutor(max_workers=min(MAX_INDEXERS, len(commands), os.cpu_count() or 1))
    try:
        yield from executor.map(lambda c: list(index_unit(prefix, deadline, c, name)), commands)
    finally:
        executor.shutdown(cancel_futures=True)


def resolve(commands, sources, entry, anchor, helper):
    """Join each active spelling to its compiler identity across all configurations."""
    declarations = defaultdict(set)
    definitions = defaultdict(set)
    references = defaultdict(set)
    sites = defaultdict(lambda: defaultdict(set))
    included = set()
    with isolated_snapshot(sources, [(helper, "/opt/sirius-cpp-index")]) as (prefix, deadline):
        for number, records in enumerate(index_units(prefix, deadline, commands, entry["name"])):
            for kind, usr, site in records:
                if site[0] not in sources:
                    raise ValueError(f"compiler indexed an unknown file: {site[0]}")
                if kind == b"I":
                    included.add(site[0])
                elif kind == b"R":
                    references[usr].add(site)
                    # Keep a reference-only unit visible to the connectivity check.
                    sites[usr].setdefault(number, set())
                else:
                    declarations[site].add(usr)
                    sites[usr][number].add(site)
                    if kind == b"F":
                        definitions[usr].add(site)

    identities = declarations[anchor]
    if not identities:
        raise ValueError("no compile command activates the selected declaration")
    if len(identities) != 1:
        raise ValueError("the selected declaration has different compiler identities across build targets")
    usr = next(iter(identities))
    if anchor in definitions[usr] and len(definitions[usr]) > 1:
        raise ValueError("multiple definitions across build targets. Select the shared declaration instead")

    # Two unrelated targets can reuse a qualified name and signature. Require
    # shared physical declarations to connect their translation units.
    reachable = {anchor}
    units = defaultdict(list)
    for number, group in sites[usr].items():
        for site in group:
            units[site].append(number)
    pending = [anchor]
    while pending:
        for number in units[pending.pop()]:
            for site in sites[usr].pop(number, ()):
                if site not in reachable:
                    reachable.add(site)
                    pending.append(site)
    if sites[usr]:
        raise ValueError("disconnected declarations share a compiler identity across build targets")

    return references[usr] - reachable, included


def analyze(request):
    root = request.get("root", ".")
    files, warnings = collect(
        root,
        lambda p: (
            is_source(p)
            or p.endswith(".c")
            or Path(p).name in {"compile_commands.json", ".clangd", "compile_flags.txt"}
        ),
    )
    if warnings:
        raise ValueError(warnings[0])
    sources = {p: text for p, text in files.items() if p.endswith(SOURCE + (".c",))}
    dbs = [p for p in files if Path(p).name == "compile_commands.json"]
    if len(dbs) != 1 or any(Path(p).name in {".clangd", "compile_flags.txt"} for p in files):
        raise ValueError("expected one compile_commands.json and no additional clangd configuration")
    commands = compile_database(files[dbs[0]], root, sources)
    target = request["target"]
    rel = target["file"]
    entries, _ = symbols(rel, sources[rel])
    matches = [(entry, col) for entry, col, _ in entries if entry["id"] == target["id"]]
    if len(matches) != 1:
        raise ValueError("target declaration no longer matches its source anchor")
    entry, column = matches[0]
    # Tree-sitter and the compiler both use byte columns. Convert to one-based
    # Unicode character columns only when building the protocol response.
    anchor = (rel, entry["line"], column + 1)
    binary = os.environ.get("SIRIUS_CPP_INDEX") or shutil.which("sirius-cpp-index")
    if not binary or not os.path.isabs(binary) or not os.access(binary, os.X_OK):
        raise ValueError("build sirius-cpp-index and set SIRIUS_CPP_INDEX to its absolute path")
    locations, included = resolve(commands, sources, entry, anchor, Path(binary).resolve())
    unused = sorted(p for p in sources if p.endswith(HEADERS) and p not in included)
    if unused:
        warnings.append(f"{len(unused)} header(s) outside the compilation graph: " + ", ".join(unused[:3]))
    contexts = {rel: entries}
    lines = {}
    refs = []
    for path, row, col in sorted(locations):
        if path not in lines:
            lines[path] = source_lines(sources[path])
        if not 1 <= row <= len(lines[path]):
            raise ValueError(f"invalid compiler reference line in {path}")
        line = lines[path][row - 1]
        if not 1 <= col <= len(line.encode()) + 1:
            raise ValueError(f"invalid compiler reference column in {path}")
        ref = {
            "file": path,
            "line": row,
            "column": len(line.encode()[: col - 1].decode()) + 1,
            "is_test": test_file(path),
            "snippet": line.strip()[:240],
            "provenance": "compiler_verified",
        }
        if path not in contexts:
            contexts[path], _ = symbols(path, sources[path])
        point = (row - 1, col - 1)
        for symbol, _, (start, end) in reversed(contexts[path]):
            if symbol["kind"] in {"method", "function", "struct", "enum"} and start <= point < end:
                ref["enclosing_symbol"] = symbol["qualified_name"]
                ref["declaration"] = {"line": symbol["line"], "signature": symbol["signature"]}
                break
        refs.append(ref)
    return {"ok": True, "references": refs, "provenance": "compiler_verified", "warnings": warnings}


def handle(request):
    op = request["op"]
    if op == "handshake":
        return {
            "ok": True,
            "language": "cpp",
            "version": __version__,
            "protocol": "sirius.adapter.v1",
            "detect_extensions": list(SOURCE),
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
