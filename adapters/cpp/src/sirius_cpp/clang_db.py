"""Shared compilation-database parsing and sandboxed libclang indexing for C and C++."""

import json
import os
import re
import shlex
import shutil
import subprocess
import time
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

from sirius_python.lsp import WORK, isolated_snapshot, probe_sandbox, source_lines
from sirius_python.workspace import MAX_FILES, MAX_SCAN_BYTES, SKIP, collect, test_file

# Both languages index the same compilation graph. Only declaration discovery
# and the minimum required translation unit differ.
CPP_UNITS = (".cc", ".cpp", ".cxx")
BUILD_UNITS = CPP_UNITS + (".c",)
CMAKE_PROBE = re.compile(
    r"(?:^|/)CMakeFiles/\d+(?:\.\d+)+/CompilerId(?:C/CMakeCCompilerId\.c|CXX/CMakeCXXCompilerId\.cpp)$"
)
DRIVER = re.compile(r"(?:c\+\+|g\+\+|clang\+\+|clang|gcc|cc)(?:-[0-9.]+)?")
# Units parse independently. A few at once fit larger projects into the deadline.
MAX_INDEXERS = 4
# Sanitizers change feature-test macros, so Clang needs them. Options naming a file
# (such as -fsanitize-ignorelist) stay unsupported.
SANITIZER = re.compile(r"-f(?:no-)?sanitize(?:-recover|-trap)?(?:=[a-z][\w,-]*)?")
# Codegen, hardening, and sanitizer-instrumentation subflags that cannot change name
# binding and may be GCC-only or unused when passed to Clang.
CODEGEN_DROP = re.compile(
    r"-f(?:no-)?(?:"
    r"stack-clash-protection|stack-protector-explicit|"
    r"plt|strict-aliasing|common|wrapv|trapv|semantic-interposition|"
    r"asynchronous-unwind-tables|unwind-tables|delete-null-pointer-checks|"
    r"merge-all-constants|"
    r"sanitize-address-(?!ignorelist|blacklist)[a-z][\w-]*|"
    r"sanitize-coverage=[a-z][\w,-]*"
    r")"
)
# Target/architecture flags that affect predefined macros or language features.
TARGET_MACHINE = re.compile(
    r"-m(?:32|64|"
    r"(?:arch|tune|cpu|fpu|abi|float-abi|fpmath)=[\w.+-]+|"
    r"(?:no-)?(?:sse[\d.]*|avx[\w]*|fma[\d]*|bmi[\d]*|aes|sha|popcnt|lzcnt|pclmul|"
    r"neon|crc|crypto|sve[\d]*|altivec|vsx|red-zone|soft-float|hard-float|thumb|arm|"
    r"mmx|f16c|rdrnd|rdseed|adx|xsave[\w]*|cx16|movbe|abm|gfni|vaes|vpclmulqdq))"
)
# Strip comments and string/char literals while preserving newlines for exact line numbers.
_C_STRIP = re.compile(
    r'//[^\n]*|/\*[\s\S]*?\*/|"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\'',
)
_INCLUDE_DIRECTIVE = re.compile(r"^[ \t]*#[ \t]*include(?:_next)?[ \t]+(.+?)[ \t]*$", re.MULTILINE)


@dataclass(frozen=True)
class ClangProfile:
    language: str
    units: tuple[str, ...]
    headers: tuple[str, ...]
    index_env_vars: tuple[str, ...]
    empty_units_label: str

    @property
    def source_extensions(self):
        return self.units + self.headers

    def is_source(self, path):
        return path.endswith(self.source_extensions) and not CMAKE_PROBE.search(path)

    def is_snapshot_source(self, path):
        return path.endswith(BUILD_UNITS + self.headers) and not CMAKE_PROBE.search(path)


def _parse_compile_database(raw, root, sources, profile):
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
        if not DRIVER.fullmatch(driver) or (unit.endswith(".c") and "++" in driver):
            raise ValueError(f"unsupported compiler driver for {unit}")
        normalized = []
        # The helper uses clang++ as its driver. C translation units need C parsing
        # and language linkage, both in pure-C projects and mixed C/C++ builds.
        if unit.endswith(".c"):
            normalized.extend(["-x", "c"])
        workspace_system_headers = False
        flags = iter(args[1:])
        inputs = 0

        for arg in flags:
            if arg in ("-o", "-MF", "-MT", "-MQ"):
                operand(flags, arg)
            elif (
                arg
                in (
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
                )
                or re.fullmatch(r"-g(?:gdb)?[0-3]?|-fdiagnostics-color=(?:always|auto|never)", arg)
                or CODEGEN_DROP.fullmatch(arg)
            ):
                continue
            elif arg in ("-include", "-imacros"):
                value = operand(flags, arg)
                rel = mapped(value, directory)
                if SKIP.intersection(Path(rel).parts):
                    raise ValueError(f"include path in excluded directory: {value}")
                normalized.extend([arg, os.path.normpath(os.path.join(WORK, rel))])
            elif arg == "-target":
                value = operand(flags, arg)
                if not re.fullmatch(r"[\w.-]+", value):
                    raise ValueError(f"unsupported target triple for {unit}: {value}")
                normalized.extend([arg, value])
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
                    rel = mapped(value, directory)
                    if SKIP.intersection(Path(rel).parts):
                        raise ValueError(f"include path in excluded directory: {value}")
                    path = os.path.normpath(os.path.join(WORK, rel))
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
            elif (
                re.fullmatch(
                    r"-Wno-[\w=+-]+|-O[0-3szg]|-Ofast|-std=[\w+]+|--target=[\w.-]+|-fcf-protection(?:=(?:full|branch|return|none|check))?",
                    arg,
                )
                or SANITIZER.fullmatch(arg)
                or TARGET_MACHINE.fullmatch(arg)
                or arg
                in (
                    "-pthread",
                    "-nostdinc",
                    "-nostdinc++",
                    "-fPIC",
                    "-fpic",
                    "-fPIE",
                    "-fpie",
                    "-fexceptions",
                    "-fno-exceptions",
                    "-frtti",
                    "-fno-rtti",
                    "-ffast-math",
                    "-fno-fast-math",
                    "-fopenmp",
                    "-fno-openmp",
                    "-fsigned-char",
                    "-funsigned-char",
                    "-fms-extensions",
                    "-fno-ms-extensions",
                    "-fshort-wchar",
                    "-fshort-enums",
                    "-fstrict-enums",
                    "-fblocks",
                    "-fgnu-keywords",
                    "-fno-gnu-keywords",
                    "-fstack-protector",
                    "-fstack-protector-strong",
                    "-fstack-protector-all",
                    "-fno-stack-protector",
                    "-fomit-frame-pointer",
                    "-fno-omit-frame-pointer",
                    "-fvisibility=default",
                    "-fvisibility=hidden",
                    "-fvisibility=protected",
                    "-fvisibility-inlines-hidden",
                    "-ffunction-sections",
                    "-fdata-sections",
                )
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
    missing = sorted(p for p in sources if p.endswith(BUILD_UNITS) and p not in covered)
    if not any(p.endswith(profile.units) for p in covered):
        raise ValueError(
            "incomplete compilation database: " + (", ".join(missing[:3]) or profile.empty_units_label)
        )
    return sorted(commands), missing


def compile_database(raw, root, sources, profile):
    commands, missing = _parse_compile_database(raw, root, sources, profile)
    if missing:
        raise ValueError("incomplete compilation database: " + ", ".join(missing[:3]))
    return commands


class _NeedsInputs(Exception):
    """A discovery pass touched placeholders. No records from it are usable."""


def index_unit(prefix, deadline, command, name, language_label="C++", pending=()):
    unit, flags = command
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise ValueError(f"{language_label} indexing timed out before {unit}")
    result = subprocess.run(
        prefix + ["/opt/sirius-cpp-index", name, *flags, "-c", f"{WORK}/{unit}"],
        capture_output=True,
        timeout=remaining,
        check=False,
    )
    fields = result.stdout.split(b"\0")
    if pending:
        # Even a failed discovery pass can tell us which real inputs to read.
        # Only select paths independently inventoried under the pinned root.
        needed = set()
        for i in range(0, len(fields) - 5, 5):
            if fields[i] == b"I":
                path = os.path.normpath(fields[i + 2].decode())
                if path.startswith(WORK + "/") and path[len(WORK) + 1 :] in pending:
                    needed.add(path[len(WORK) + 1 :])
        if needed:
            raise _NeedsInputs(needed)
    # libclang can report a recoverable parse error and still emit a partial
    # index. Only accept a complete stream from a successful invocation.
    if result.returncode or not result.stdout.endswith(b"OK\0"):
        error = result.stderr.decode(errors="replace").strip()[:500]
        raise ValueError(f"could not index {unit}: {error or 'incomplete compiler index'}")
    fields = fields[:-2]
    if len(fields) % 5:
        raise ValueError(f"invalid compiler index for {unit}")
    for i in range(0, len(fields), 5):
        kind, usr, path, row, col = fields[i : i + 5]
        path = os.path.normpath(path.decode())
        if not path.startswith(WORK + "/") or (kind != b"I" and (kind not in (b"D", b"F", b"R") or not usr)):
            raise ValueError(f"invalid compiler record for {unit}")
        yield kind, usr, (path[len(WORK) + 1 :], int(row), int(col))


def index_units(prefix, deadline, commands, name, language_label="C++", pending=()):
    """Index units concurrently and yield their records in command order."""
    executor = ThreadPoolExecutor(max_workers=min(MAX_INDEXERS, len(commands), os.cpu_count() or 1))
    try:
        futures = [
            executor.submit(lambda c: list(index_unit(prefix, deadline, c, name, language_label, pending)), c)
            for c in commands
        ]
        needed = set()
        for task in futures:
            try:
                yield task.result()
            except _NeedsInputs as exc:
                needed.update(exc.args[0])
        if needed:
            raise _NeedsInputs(needed)
    finally:
        executor.shutdown(cancel_futures=True)


def resolve(commands, sources, entry, anchor, helper, language_label="C++", *, pending=(), until=None):
    """Join each active spelling to its compiler identity across all configurations."""
    declarations = defaultdict(set)
    definitions = defaultdict(set)
    references = defaultdict(set)
    sites = defaultdict(lambda: defaultdict(set))
    included = set()
    # If a compiler ever consumes a placeholder without an inclusion callback,
    # its explicit diagnostic prevents that pass from returning a partial index.
    snapshot = {**dict.fromkeys(pending, "#error unstaged Sirius include\n"), **sources}
    with isolated_snapshot(snapshot, [(helper, "/opt/sirius-cpp-index")]) as (prefix, deadline):
        for number, records in enumerate(
            index_units(
                prefix, min(deadline, until or deadline), commands, entry["name"], language_label, pending
            )
        ):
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


def _locate_helper(profile):
    for var in profile.index_env_vars:
        val = os.environ.get(var)
        if val:
            if not os.path.isabs(val) or not os.access(val, os.X_OK):
                raise ValueError(f"build sirius-cpp-index and set {var} to its absolute path")
            return Path(val).resolve()
    binary = shutil.which("sirius-cpp-index")
    if not binary or not os.path.isabs(binary) or not os.access(binary, os.X_OK):
        primary = profile.index_env_vars[0]
        raise ValueError(f"build sirius-cpp-index and set {primary} to its absolute path")
    return Path(binary).resolve()


def _check_optional_inputs(path, source):
    # A missing ordinary include produces a diagnostic. Existence probes can
    # silently select a fallback for inputs outside the supported snapshot.
    if "__has_include" not in source:
        return
    for probe in re.finditer(r"__has_include(?:_next)?\s*\(\s*([^)]*)\)", source):
        value = probe.group(1).strip()
        if value.isidentifier():
            # Only a simple local macro has an independently checkable path.
            definitions = re.findall(rf"(?m)^[ \t]*#[ \t]*define[ \t]+{re.escape(value)}[ \t]+(.+)$", source)
            if len(definitions) == 1:
                value = definitions[0].strip()
        literal = re.fullmatch(r'"([^"]+)"|<([^>]+)>', value)
        if not literal:
            raise ValueError(f"unsupported optional include expression in {path}: {value}")
        name = literal.group(1) or literal.group(2)
        if SKIP.intersection(Path(name).parts) or os.path.isabs(name):
            raise ValueError(f"optional include outside the supported snapshot in {path}: {name}")


_C_COMMENTS = re.compile(r"//[^\n]*|/\*[\s\S]*?\*/")


def _strip_comments(source):
    return _C_COMMENTS.sub(lambda m: "\n" * m.group(0).count("\n") + " ", source)


def _strip_comments_and_strings(source):
    return _C_STRIP.sub(lambda m: "\n" * m.group(0).count("\n") + " ", source)


def _check_uncompiled_sources(uncompiled, sources, included, pending, name):
    """Fail closed only when an uncompiled translation unit could reference the target."""
    if not uncompiled:
        return
    if not re.fullmatch(r"[A-Za-z_]\w*", name):
        raise ValueError(
            f"uncompiled source {uncompiled[0]} outside compile_commands.json may reference '{name}'"
        )
    mention = re.compile(rf"(?<!\w){re.escape(name)}(?!\w)")
    paste = re.compile(r"##")
    unused_headers = [p for p in sources if p not in included and not p.endswith(BUILD_UNITS)]
    checked = set()
    queue = list(uncompiled)
    while queue:
        path = queue.pop(0)
        if path in checked:
            continue
        checked.add(path)
        raw = sources[path]
        no_comments = _strip_comments(raw)
        code = _strip_comments_and_strings(raw)
        match = mention.search(code)
        if match:
            line = code.count("\n", 0, match.start()) + 1
            raise ValueError(
                f"uncompiled source {path}:{line} mentions '{name}' outside compile_commands.json"
            )
        paste_match = paste.search(code)
        if paste_match:
            line = code.count("\n", 0, paste_match.start()) + 1
            raise ValueError(
                f"uncompiled source {path}:{line} uses token pasting (##) outside compile_commands.json"
            )
        for inc in _INCLUDE_DIRECTIVE.finditer(no_comments):
            expr = inc.group(1).strip()
            lit = re.fullmatch(r'"([^"]+)"|<([^>]+)>', expr)
            line = no_comments.count("\n", 0, inc.start()) + 1
            if not lit:
                raise ValueError(
                    f"uncompiled source {path}:{line} uses computed #include outside compile_commands.json"
                )
            inc_name = (lit.group(1) or lit.group(2)).replace("\\", "/")
            if inc_name.endswith(BUILD_UNITS):
                raise ValueError(
                    f"uncompiled source {path}:{line} includes source '{inc_name}' outside compile_commands.json"
                )
            if lit.group(1) and any(p == inc_name or p.endswith("/" + inc_name) for p in pending):
                raise ValueError(
                    f"uncompiled source {path}:{line} includes unstaged file '{inc_name}' outside compile_commands.json"
                )
            # If an uncompiled file includes an unused workspace header, check that header too.
            for hdr in unused_headers:
                if hdr == inc_name or hdr.endswith("/" + inc_name):
                    if hdr not in checked:
                        queue.append(hdr)


def doctor_clang(request, profile, *, language_label="C++"):
    root = request.get("root", ".")
    try:
        _locate_helper(profile)
        probe_sandbox()
        files, warnings = collect(
            root,
            lambda p: Path(p).name in {"compile_commands.json", ".clangd", "compile_flags.txt"},
            allow_non_input_files=True,
        )
        if warnings:
            raise ValueError(warnings[0])
        dbs = sorted(p for p in files if Path(p).name == "compile_commands.json")
        extras = sorted(p for p in files if Path(p).name in {".clangd", "compile_flags.txt"})
        if not dbs:
            raise ValueError(
                "missing compile_commands.json (generate one with CMake -DCMAKE_EXPORT_COMPILE_COMMANDS=ON or bear)"
            )
        if len(dbs) > 1:
            raise ValueError(f"multiple compile_commands.json files found: {', '.join(dbs)}")
        if extras:
            raise ValueError(
                f"unsupported additional clangd configuration alongside compile_commands.json: {', '.join(extras)}"
            )
        return {
            "ok": True,
            "impact_ready": True,
            "workspace_resolved": True,
            "summary": f"{language_label} impact prerequisites (sirius-cpp-index, bubblewrap, {dbs[0]}) verified.",
        }
    except Exception as exc:  # noqa: BLE001
        return {
            "ok": True,
            "impact_ready": False,
            "workspace_resolved": False,
            "summary": f"{language_label} semantic impact unavailable: {exc}",
            "hint": f"Build sirius-cpp-index ({profile.index_env_vars[0]}), ensure working Linux bubblewrap, and provide one compile_commands.json.",
        }


def analyze_clang(request, profile, symbols_fn, *, language_label="C++"):
    root = request.get("root", ".")
    pending = set()
    files, warnings = collect(
        root,
        lambda p: (
            profile.is_snapshot_source(p)
            or Path(p).name in {"compile_commands.json", ".clangd", "compile_flags.txt"}
        ),
        inventory=pending,
    )
    if warnings:
        raise ValueError(warnings[0])
    sources = {p: text for p, text in files.items() if profile.is_snapshot_source(p)}
    dbs = sorted(p for p in files if Path(p).name == "compile_commands.json")
    extras = sorted(p for p in files if Path(p).name in {".clangd", "compile_flags.txt"})
    if not dbs:
        raise ValueError(
            "missing compile_commands.json (generate one with CMake -DCMAKE_EXPORT_COMPILE_COMMANDS=ON or bear)"
        )
    if len(dbs) > 1:
        raise ValueError(f"multiple compile_commands.json files found: {', '.join(dbs)}")
    if extras:
        raise ValueError(
            f"unsupported additional clangd configuration alongside compile_commands.json: {', '.join(extras)}"
        )
    commands, missing_units = _parse_compile_database(files[dbs[0]], root, sources, profile)
    target = request["target"]
    rel = target["file"]
    entries, _ = symbols_fn(rel, sources[rel])
    matches = [(entry, col) for entry, col, _ in entries if entry["id"] == target["id"]]
    if len(matches) != 1:
        raise ValueError("target declaration no longer matches its source anchor")
    entry, column = matches[0]
    # Tree-sitter and the compiler both use byte columns. Convert to one-based
    # Unicode character columns only when building the protocol response.
    anchor = (rel, entry["line"], column + 1)
    helper = _locate_helper(profile)
    # Let Clang decide which extra files matter, including extensionless, macro
    # and nested includes. A successful pass must see every included file in full.
    until = (
        time.monotonic() + max(5, min(300, int(os.environ.get("SIRIUS_SUBPROCESS_TIMEOUT_SECS", "60")))) - 1
    )
    size = sum(len(s.encode()) for s in files.values())
    for path, source in sources.items():
        _check_optional_inputs(path, source)
    sources.update(files)
    while True:
        try:
            locations, included = resolve(
                commands, sources, entry, anchor, helper, language_label, pending=pending, until=until
            )
            break
        except _NeedsInputs as exc:
            # Promotions count against the same cumulative limits as sources,
            # even when discovered over multiple nested inclusion passes.
            if len(sources) + len(exc.args[0]) > MAX_FILES:
                raise ValueError("source snapshot file limit reached while adding included files")
            for path in sorted(exc.args[0]):
                extra, problems = collect(root, lambda p, target=path: p == target, path, file_only=True)
                if problems or path not in extra:
                    raise ValueError(f"cannot snapshot included file: {path}")
                size += len(extra[path].encode())
                if size > MAX_SCAN_BYTES:
                    raise ValueError(f"source snapshot limit reached at {path}")
                _check_optional_inputs(path, extra[path])
                sources.update(extra)
                pending.remove(path)
    uncompiled = [p for p in missing_units if p not in included]
    _check_uncompiled_sources(uncompiled, sources, included, pending, entry["name"])
    if uncompiled:
        warnings.append(
            f"{len(uncompiled)} source(s) outside compile_commands.json (no mention of '{entry['name']}'): "
            + ", ".join(uncompiled[:3])
        )
    unused = sorted(p for p in sources if p.endswith(profile.headers) and p not in included)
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
            contexts[path], _ = symbols_fn(path, sources[path])
        point = (row - 1, col - 1)
        for symbol, _, (start, end) in reversed(contexts[path]):
            if symbol["kind"] in {"method", "function", "struct", "enum"} and start <= point < end:
                ref["enclosing_symbol"] = symbol["qualified_name"]
                ref["declaration"] = {"line": symbol["line"], "signature": symbol["signature"]}
                break
        refs.append(ref)
    return {"ok": True, "references": refs, "provenance": "compiler_verified", "warnings": warnings}
