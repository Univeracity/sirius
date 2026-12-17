#!/usr/bin/env python3
"""
Reference third-party Sirius language adapter for Python (sirius.adapter.v1).

Zero external dependencies: built solely on Python 3's standard library (`ast`,
`json`, `os`, `stat`, `sys`) to demonstrate how contributors can add support for
any language and immediately inherit Sirius's token budgets, session deltas,
`trust --diff --fail-on-hazards`, `review --format markdown`, GitHub Action PR
summaries, MCP `2026-07-28` / legacy tools, and Develish receipts.

Workspace traversal is descriptor-relative on POSIX (`os.open(..., dir_fd=...,
O_DIRECTORY | O_NOFOLLOW)` + `os.stat(..., dir_fd=..., follow_symlinks=False)`
+ `os.open(..., dir_fd=..., O_NOFOLLOW | O_NONBLOCK)` + `os.fstat`), keeping
reads pinned to the bound workspace root descriptor without canonicalizing `"."`
or following swapped parent/leaf symlinks.

Usage:
  1. Place on $PATH as `sirius-adapter-python` (or register in `~/.config/sirius/adapters.toml`
     or `.sirius.toml` with `--trust-workspace-adapters`):
       [adapters.python]
       command = "examples/sirius-adapter-python"
  2. Validate conformance:
       sirius adapter-test examples/sirius-adapter-python --human
  3. Query any Python repo:
       sirius sigs --lang python --human
       sirius trust --lang python --diff --fail-on-hazards --human
       sirius holes --lang python --human
"""

import ast
import json
import os
import re
import stat
import sys
from collections import Counter

PROTOCOL = "sirius.adapter.v1"
VERSION = "0.2.0"
SKIP_DIRS = {".git", ".venv", "venv", "__pycache__", "node_modules", "target", "dist", "build"}
MAX_WARNINGS = 32
SUPPORTS_DIR_FD = (
    (os.open in os.supports_dir_fd)
    and (os.stat in os.supports_dir_fd)
    and (os.stat in os.supports_follow_symlinks)
    and (os.listdir in os.supports_fd)
)


class ScanState:
    def __init__(self) -> None:
        self.warnings: list[str] = []
        self.seen_symlinks: set[str] = set()
        self.skipped_symlinks: int = 0
        self.excluded_dirs_with_sources: int = 0
        self.symlinked_py_files: list[str] = []

    def warn(self, msg: str) -> None:
        if len(self.warnings) < MAX_WARNINGS:
            self.warnings.append(msg)

    def record_symlink(self, rel: str, *, is_py: bool) -> None:
        if rel not in self.seen_symlinks:
            self.seen_symlinks.add(rel)
            self.skipped_symlinks += 1
        if is_py and rel not in self.symlinked_py_files:
            self.symlinked_py_files.append(rel)


def parse_rel_segments(raw: str | None, label: str = "scope") -> list[str]:
    if not raw:
        return []
    trimmed = raw.strip()
    if not trimmed or trimmed == ".":
        return []
    if os.path.isabs(trimmed) or trimmed.startswith(("/", "\\")):
        raise ValueError(f"{label} path must be relative to workspace root: {raw!r}")
    norm = trimmed.replace("\\", "/")
    segs: list[str] = []
    for seg in norm.split("/"):
        if not seg or seg == ".":
            continue
        if seg == "..":
            raise ValueError(f"{label} path must not contain parent traversal: {raw!r}")
        if "\x00" in seg:
            raise ValueError(f"{label} path contains NUL byte: {raw!r}")
        segs.append(seg)
    return segs


def open_dir_fd(name: str, dir_fd: int | None = None, nofollow: bool = True) -> int:
    flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_CLOEXEC", 0)
    if nofollow:
        flags |= getattr(os, "O_NOFOLLOW", 0)
    if dir_fd is None:
        return os.open(name, flags)
    return os.open(name, flags, dir_fd=dir_fd)


def read_regular_text_at(name: str, dir_fd: int | None = None) -> str:
    flags = (
        os.O_RDONLY
        | getattr(os, "O_NOFOLLOW", 0)
        | getattr(os, "O_NONBLOCK", 0)
        | getattr(os, "O_CLOEXEC", 0)
    )
    fd = os.open(name, flags) if dir_fd is None else os.open(name, flags, dir_fd=dir_fd)
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise OSError("not a regular file")
        with os.fdopen(fd, "r", encoding="utf-8-sig") as fh:
            fd = -1
            return fh.read()
    finally:
        if fd >= 0:
            os.close(fd)


def is_test_py(rel: str, name: str) -> bool:
    return (
        name.startswith("test_")
        or name.endswith("_test.py")
        or rel.startswith("tests/")
        or "/tests/" in rel
    )


def is_virtualenv(name: str, dir_fd: int) -> bool:
    """Recognize a virtual environment by its contents, whatever its directory is called.

    Require a regular pyvenv.cfg and a real bin/Scripts directory containing an interpreter,
    so neither a stray pyvenv.cfg nor a symlinked bin/ directory can exclude a source directory.
    """
    try:
        fd = open_dir_fd(name, dir_fd=dir_fd, nofollow=True)
    except OSError:
        return False
    try:
        if not stat.S_ISREG(os.stat("pyvenv.cfg", dir_fd=fd, follow_symlinks=False).st_mode):
            return False
        for subdir, exe in (("bin", "python"), ("Scripts", "python.exe")):
            try:
                sub_fd = open_dir_fd(subdir, dir_fd=fd, nofollow=True)
            except OSError:
                continue
            try:
                os.stat(exe, dir_fd=sub_fd, follow_symlinks=False)
                return True
            except OSError:
                continue
            finally:
                os.close(sub_fd)
        return False
    except OSError:
        return False
    finally:
        os.close(fd)


def _dir_fd_contains_py(dir_fd: int, remaining_depth: int = 4) -> bool:
    if remaining_depth <= 0:
        return False
    try:
        names = os.listdir(dir_fd)
    except OSError:
        return False
    for name in names:
        if not name or name in (".", ".."):
            continue
        try:
            st = os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
        except OSError:
            continue
        if stat.S_ISLNK(st.st_mode):
            continue
        if stat.S_ISREG(st.st_mode) and name.endswith(".py"):
            return True
        if stat.S_ISDIR(st.st_mode) and remaining_depth > 1 and name != ".git":
            try:
                child_fd = open_dir_fd(name, dir_fd=dir_fd, nofollow=True)
            except OSError:
                continue
            try:
                if _dir_fd_contains_py(child_fd, remaining_depth - 1):
                    return True
            finally:
                os.close(child_fd)
    return False


def _walk_py_dir_fd(dir_fd: int, rel_prefix: str, include_tests: bool, state: ScanState):
    try:
        names = sorted(os.listdir(dir_fd))
    except OSError as exc:
        loc = rel_prefix or "."
        state.warn(f"failed to list directory {loc}: {exc}")
        return
    for name in names:
        if not name or name in (".", "..") or "/" in name or "\\" in name or "\x00" in name:
            continue
        rel = f"{rel_prefix}/{name}" if rel_prefix else name
        try:
            st = os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
        except OSError as exc:
            state.warn(f"failed to stat {rel}: {exc}")
            continue
        if stat.S_ISLNK(st.st_mode):
            state.record_symlink(rel, is_py=name.endswith(".py"))
            continue
        if stat.S_ISDIR(st.st_mode):
            if name.startswith(".") or name in SKIP_DIRS or is_virtualenv(name, dir_fd):
                if name != ".git":
                    try:
                        excluded_fd = open_dir_fd(name, dir_fd=dir_fd, nofollow=True)
                    except OSError:
                        continue
                    try:
                        if _dir_fd_contains_py(excluded_fd):
                            state.excluded_dirs_with_sources += 1
                    finally:
                        os.close(excluded_fd)
                continue
            try:
                child_fd = open_dir_fd(name, dir_fd=dir_fd, nofollow=True)
            except OSError as exc:
                state.warn(f"failed to open directory {rel}: {exc}")
                continue
            try:
                yield from _walk_py_dir_fd(child_fd, rel, include_tests, state)
            finally:
                os.close(child_fd)
        elif stat.S_ISREG(st.st_mode):
            if not name.endswith(".py"):
                continue
            if not include_tests and is_test_py(rel, name):
                continue
            try:
                src = read_regular_text_at(name, dir_fd=dir_fd)
            except (OSError, UnicodeDecodeError) as exc:
                state.warn(f"failed to read {rel}: {exc}")
                continue
            yield (rel, src)


def _read_rel_py_at_root(
    root_fd: int,
    rel_path: str,
    state: ScanState,
    *,
    label: str = "extra_files",
    strict: bool = False,
) -> tuple[str, str] | None:
    try:
        segs = parse_rel_segments(rel_path, label=label)
    except ValueError as exc:
        if strict:
            raise
        state.warn(f"skipping invalid {label} path {rel_path!r}: {exc}")
        return None
    if not segs:
        return None
    norm = "/".join(segs)
    if not segs[-1].endswith(".py"):
        return None

    cur_fd = root_fd
    owned = False
    try:
        for seg in segs[:-1]:
            try:
                st = os.stat(seg, dir_fd=cur_fd, follow_symlinks=False)
            except FileNotFoundError:
                return None
            except OSError as exc:
                if strict:
                    raise ValueError(f"cannot access {norm!r}: {exc}") from exc
                state.warn(f"failed to stat parent of {norm}: {exc}")
                return None
            if stat.S_ISLNK(st.st_mode):
                state.record_symlink(norm, is_py=True)
                state.warn(f"skipped {norm}: refusing symlinked parent directory")
                return None
            try:
                next_fd = open_dir_fd(seg, dir_fd=cur_fd, nofollow=True)
            except OSError as exc:
                if strict:
                    raise ValueError(f"cannot open parent of {norm!r}: {exc}") from exc
                state.warn(f"failed to open parent of {norm}: {exc}")
                return None
            if owned:
                os.close(cur_fd)
            cur_fd = next_fd
            owned = True

        leaf = segs[-1]
        try:
            st = os.stat(leaf, dir_fd=cur_fd, follow_symlinks=False)
        except FileNotFoundError:
            return None
        except OSError as exc:
            if strict:
                raise ValueError(f"cannot stat {norm!r}: {exc}") from exc
            state.warn(f"failed to stat {norm}: {exc}")
            return None
        if stat.S_ISLNK(st.st_mode):
            state.record_symlink(norm, is_py=True)
            state.warn(f"skipped {norm}: refusing symlinked source file")
            return None
        if not stat.S_ISREG(st.st_mode):
            return None
        try:
            src = read_regular_text_at(leaf, dir_fd=cur_fd)
        except (OSError, UnicodeDecodeError) as exc:
            if strict:
                raise ValueError(f"cannot read {norm!r}: {exc}") from exc
            state.warn(f"failed to read {norm}: {exc}")
            return None
        return (norm, src)
    finally:
        if owned:
            os.close(cur_fd)


def iter_py_sources(
    root: str,
    scope: str | None,
    include_tests: bool,
    state: ScanState,
    extra_files: list[str] | None = None,
    only_file: str | None = None,
):
    if not SUPPORTS_DIR_FD:
        raise OSError("platform does not support descriptor-relative dir_fd traversal")

    seen: set[str] = set()
    # Pin the bound root directory once without canonicalizing `.`.
    root_fd = open_dir_fd(root, dir_fd=None, nofollow=False)
    try:
        if only_file:
            found = _read_rel_py_at_root(root_fd, only_file, state, label="file", strict=False)
            if found is not None:
                yield found
            return

        scope_segs = parse_rel_segments(scope, label="scope")
        if not scope_segs:
            for rel, src in _walk_py_dir_fd(root_fd, "", include_tests, state):
                seen.add(rel)
                yield (rel, src)
        else:
            cur_fd = root_fd
            owned = False
            try:
                for seg in scope_segs[:-1]:
                    try:
                        next_fd = open_dir_fd(seg, dir_fd=cur_fd, nofollow=True)
                    except OSError as exc:
                        raise ValueError(
                            f"scope path escapes workspace or cannot be resolved: {scope!r}"
                        ) from exc
                    if owned:
                        os.close(cur_fd)
                    cur_fd = next_fd
                    owned = True

                leaf = scope_segs[-1]
                rel_prefix = "/".join(scope_segs)
                try:
                    st = os.stat(leaf, dir_fd=cur_fd, follow_symlinks=False)
                except OSError as exc:
                    raise ValueError(
                        f"scope path cannot be resolved inside workspace: {scope!r}"
                    ) from exc
                if stat.S_ISLNK(st.st_mode):
                    raise ValueError(f"scope path refuses symlink: {scope!r}")
                if stat.S_ISDIR(st.st_mode):
                    try:
                        scope_fd = open_dir_fd(leaf, dir_fd=cur_fd, nofollow=True)
                    except OSError as exc:
                        raise ValueError(f"failed to open scope directory {scope!r}") from exc
                    try:
                        for rel, src in _walk_py_dir_fd(
                            scope_fd, rel_prefix, include_tests, state
                        ):
                            seen.add(rel)
                            yield (rel, src)
                    finally:
                        os.close(scope_fd)
                elif stat.S_ISREG(st.st_mode):
                    if leaf.endswith(".py"):
                        src = read_regular_text_at(leaf, dir_fd=cur_fd)
                        seen.add(rel_prefix)
                        yield (rel_prefix, src)
                else:
                    raise ValueError(
                        f"scope path is not a regular file or directory: {scope!r}"
                    )
            finally:
                if owned:
                    os.close(cur_fd)

        # Scan diff-changed extra_files (e.g. under excluded dirs like `.gen/`) without
        # following symlinks.
        for raw_extra in extra_files or []:
            if not isinstance(raw_extra, str) or not raw_extra.endswith(".py"):
                continue
            segs = parse_rel_segments(raw_extra, label="extra_files")
            norm = "/".join(segs)
            if not norm or norm in seen:
                continue
            if not include_tests and is_test_py(norm, segs[-1]):
                continue
            found = _read_rel_py_at_root(root_fd, norm, state, strict=False)
            if found is not None:
                seen.add(found[0])
                yield found
    finally:
        os.close(root_fd)


def first_doc_line(node) -> str | None:
    doc = ast.get_docstring(node)
    if not doc:
        return None
    for line in doc.splitlines():
        s = line.strip()
        if s:
            return s[:160]
    return None


def function_signature(node: ast.FunctionDef | ast.AsyncFunctionDef) -> str:
    prefix = "async def" if isinstance(node, ast.AsyncFunctionDef) else "def"
    params = ", ".join(ast.unparse(p) for p in getattr(node, "type_params", ()))
    generics = f"[{params}]" if params else ""
    ret = f" -> {ast.unparse(node.returns)}" if node.returns else ""
    return f"{prefix} {node.name}{generics}({ast.unparse(node.args)}){ret}"


FUNCTIONS = (ast.FunctionDef, ast.AsyncFunctionDef)


def declarations(tree: ast.Module, *, nested: bool):
    """Yield lexical names in source order. Control flow introduces no new scope."""

    def walk(parent, prefix="", in_class=False, local=False):
        for node in ast.iter_child_nodes(parent):
            if isinstance(node, FUNCTIONS):
                name, kind = node.name, "method" if in_class else "function"
            elif isinstance(node, ast.ClassDef):
                name, kind = node.name, "class"
            elif nested and in_class and isinstance(node, ast.AnnAssign) and node.simple:
                name, kind = node.target.id, "var"
            else:
                if nested and isinstance(node, (ast.stmt, ast.ExceptHandler, ast.match_case)):
                    yield from walk(node, prefix, in_class, local)
                continue
            path = prefix + name
            yield node, path, kind, local
            if kind == "class":
                # Always expose class methods in both `sigs` and `lookup`; nested functions
                # inside functions and annotated fields remain gated on `nested=True`.
                yield from walk(node, path + ".", True, local)
            elif nested and kind != "var":
                yield from walk(node, path + ".", False, True)

    yield from walk(tree)


def indexed_declarations(rel, tree, *, nested):
    """Keep existing IDs for unique names and distinguish repeated declarations."""
    items = list(declarations(tree, nested=nested))
    counts = Counter(path for _, path, _, _ in items)
    for node, path, kind, local in items:
        ident = f"{rel}::{path}"
        if counts[path] > 1:
            ident += f"@{node.lineno}.{node.col_offset}"
        yield node, path, kind, local, ident


def declaration_signature(node) -> str:
    if isinstance(node, ast.AnnAssign):
        return f"{node.target.id}: {ast.unparse(node.annotation)}"
    if isinstance(node, ast.ClassDef):
        bases = ", ".join(ast.unparse(b) for b in node.bases)
        return f"class {node.name}({bases})" if bases else f"class {node.name}"
    return function_signature(node)


def _extract_symbols_from_tree(
    rel: str, tree: ast.Module, include_methods: bool, class_kind: str = "struct"
) -> list[dict]:
    symbols = []
    mod = rel[:-3].replace("/", ".")
    for node, path, kind, local, ident in indexed_declarations(rel, tree, nested=include_methods):
        name = path.rsplit(".", 1)[-1]
        out_kind = class_kind if kind == "class" else kind
        members = []
        if isinstance(node, ast.ClassDef):
            members = [function_signature(item) for item in node.body if isinstance(item, FUNCTIONS)]
        symbols.append(
            {
                "id": ident,
                "name": name,
                "qualified_name": f"{mod}.{path}",
                "language": "python",
                "kind": out_kind,
                "visibility": "private" if local or name.startswith("_") else "public",
                "file": rel,
                "line": node.lineno,
                "signature": declaration_signature(node),
                "doc": None if kind == "var" else first_doc_line(node),
                "members": members,
                "provenance": "ast_only",
            }
        )
    return symbols


def collect_sigs(
    root: str,
    scope: str | None,
    include_tests: bool,
    *,
    include_methods: bool = False,
    only_file: str | None = None,
    class_kind: str = "struct",
) -> tuple[list[dict], list[str]]:
    state = ScanState()
    symbols: list[dict] = []
    for rel, src in iter_py_sources(
        root, scope, include_tests, state, only_file=only_file
    ):
        try:
            tree = ast.parse(src, filename=rel)
        except SyntaxError as exc:
            state.warn(f"failed to parse {rel}: {exc.msg} (line {exc.lineno})")
            continue
        symbols.extend(
            _extract_symbols_from_tree(
                rel, tree, include_methods=include_methods, class_kind=class_kind
            )
        )
    symbols.sort(key=lambda s: (s["file"], s["line"], s["name"]))
    return symbols, state.warnings


def _resolve_dotted_call(func: ast.AST, aliases: dict[str, str]) -> str | None:
    parts: list[str] = []
    cur = func
    while isinstance(cur, ast.Attribute):
        parts.append(cur.attr)
        cur = cur.value
    if not isinstance(cur, ast.Name):
        return None
    parts.append(cur.id)
    parts.reverse()
    head = parts[0]
    if head in aliases:
        resolved_head = aliases[head]
        return ".".join([resolved_head, *parts[1:]]) if len(parts) > 1 else resolved_head
    return ".".join(parts)



_LINE_BREAK = re.compile(r"\r\n|\r|\n")


def source_lines(src: str) -> list[str]:
    """Split only on CRLF, CR and LF, as Python's tokenizer does; splitlines() also splits on form feeds."""
    return _LINE_BREAK.split(src)


def collect_trust(
    root: str,
    scope: str | None,
    include_tests: bool,
    extra_files: list[str] | None = None,
) -> dict:
    state = ScanState()
    findings: list[dict] = []
    for rel, src in iter_py_sources(
        root, scope, include_tests, state, extra_files=extra_files
    ):
        try:
            lines = source_lines(src)
            tree = ast.parse(src, filename=rel)
        except SyntaxError as exc:
            state.warn(f"failed to parse {rel}: {exc.msg} (line {exc.lineno})")
            continue

        # Collect module & symbol import aliases for call-site attribution.
        aliases: dict[str, str] = {}
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for a in node.names:
                    local = a.asname or a.name.split(".")[0]
                    aliases[local] = a.name if a.asname else a.name.split(".")[0]
            elif isinstance(node, ast.ImportFrom) and node.module:
                for a in node.names:
                    if a.name == "*":
                        continue
                    local = a.asname or a.name
                    aliases[local] = f"{node.module}.{a.name}"

        for node in ast.walk(tree):
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                names = (
                    [a.name for a in node.names]
                    if isinstance(node, ast.Import)
                    else ([node.module] if node.module else [])
                )
                for mod in names:
                    top = (mod or "").split(".")[0]
                    cat = None
                    reason = ""
                    if top == "subprocess":
                        cat, reason = (
                            "process_exec",
                            'imports "subprocess" for external process execution',
                        )
                    elif top in {"ctypes", "cffi"}:
                        cat, reason = "ffi", f'imports "{top}" for native FFI'
                    elif top in {"socket", "urllib", "http"}:
                        cat, reason = "network", f'imports network module "{top}"'
                    if cat:
                        snippet = (
                            lines[node.lineno - 1].strip()
                            if 0 < node.lineno <= len(lines)
                            else ""
                        )
                        findings.append(
                            {
                                "language": "python",
                                "category": cat,
                                "file": rel,
                                "line": node.lineno,
                                "reason": reason,
                                "snippet": snippet,
                                "diff_scope": "existing",
                                "provenance": "advisory",
                            }
                        )
            elif isinstance(node, ast.Call):
                dotted = _resolve_dotted_call(node.func, aliases)
                if not dotted:
                    continue
                cat = None
                reason = ""
                if dotted in {"eval", "exec", "__import__", "builtins.eval", "builtins.exec"}:
                    cat, reason = "unsafe", f"dynamic code execution via {dotted}()"
                elif dotted.startswith(("pickle.load", "marshal.load")):
                    cat, reason = "unsafe", f"untrusted deserialization via {dotted}()"
                elif (
                    dotted.startswith(("subprocess.", "os.exec", "os.spawn"))
                    or dotted in {"os.system", "os.popen"}
                ):
                    cat, reason = "process_exec", f"process execution call `{dotted}()`"
                elif dotted.startswith(("ctypes.", "cffi.")):
                    cat, reason = "ffi", f"native FFI call `{dotted}()`"
                elif dotted.startswith(("socket.", "urllib.request.", "http.client.")):
                    cat, reason = "network", f"network call `{dotted}()`"
                elif dotted in {
                    "shutil.rmtree",
                    "os.remove",
                    "os.unlink",
                    "os.rmdir",
                    "os.chmod",
                    "os.chown",
                }:
                    cat, reason = "filesystem", f"filesystem mutation call `{dotted}()`"
                if cat:
                    snippet = (
                        lines[node.lineno - 1].strip()
                        if 0 < node.lineno <= len(lines)
                        else ""
                    )
                    findings.append(
                        {
                            "language": "python",
                            "category": cat,
                            "file": rel,
                            "line": node.lineno,
                            "reason": reason,
                            "snippet": snippet,
                            "diff_scope": "existing",
                            "provenance": "advisory",
                        }
                    )

    for sym_rel in sorted(set(state.symlinked_py_files)):
        findings.append(
            {
                "language": "python",
                "category": "unscanned_source",
                "file": sym_rel,
                "line": 1,
                "reason": "symlinked Python source file was skipped and not scanned",
                "snippet": "(symlink)",
                "diff_scope": "existing",
                "provenance": "ast_only",
            }
        )

    findings.sort(key=lambda f: (f["file"], f["line"], f["category"], f["reason"]))
    return {
        "ok": True,
        "findings": findings,
        "warnings": state.warnings,
        "skipped_symlinks": state.skipped_symlinks,
        "excluded_dirs_with_sources": state.excluded_dirs_with_sources,
        "changed_unscanned_files": [],
    }


def collect_holes(root: str, scope: str | None, include_tests: bool) -> tuple[list[dict], list[str]]:
    state = ScanState()
    holes: list[dict] = []
    for rel, src in iter_py_sources(root, scope, include_tests, state):
        lines = source_lines(src)
        for idx, raw_line in enumerate(lines, start=1):
            if "sirius:hole" in raw_line and "#" in raw_line:
                comment_idx = raw_line.find("#")
                if comment_idx >= 0 and "sirius:hole" in raw_line[comment_idx:]:
                    holes.append(
                        {
                            "language": "python",
                            "file": rel,
                            "line": idx,
                            "kind": "sirius_hole_comment",
                            "hole_name": "sirius:hole",
                            "enclosing_symbol": None,
                            "expected_type": None,
                            "in_scope_locals": [],
                            "snippet": raw_line.strip(),
                            "provenance": "ast_only",
                        }
                    )
        try:
            tree = ast.parse(src, filename=rel)
        except SyntaxError as exc:
            state.warn(f"failed to parse {rel}: {exc.msg} (line {exc.lineno})")
            continue
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                ret_ty = ast.unparse(node.returns) if node.returns else None
                for stmt in ast.walk(node):
                    if isinstance(stmt, ast.Raise) and stmt.exc is not None:
                        is_not_impl = (
                            isinstance(stmt.exc, ast.Name)
                            and stmt.exc.id == "NotImplementedError"
                        ) or (
                            isinstance(stmt.exc, ast.Call)
                            and isinstance(stmt.exc.func, ast.Name)
                            and stmt.exc.func.id == "NotImplementedError"
                        )
                        if is_not_impl:
                            snippet = (
                                lines[stmt.lineno - 1].strip()
                                if 0 < stmt.lineno <= len(lines)
                                else ""
                            )
                            holes.append(
                                {
                                    "language": "python",
                                    "file": rel,
                                    "line": stmt.lineno,
                                    "kind": "not_implemented_error",
                                    "hole_name": node.name,
                                    "enclosing_symbol": node.name,
                                    "expected_type": ret_ty,
                                    "in_scope_locals": [a.arg for a in node.args.args],
                                    "snippet": snippet,
                                    "provenance": "ast_only",
                                }
                            )
    holes.sort(key=lambda h: (h["file"], h["line"], h["hole_name"]))
    return holes, state.warnings


def handle(req: dict) -> dict:
    op = req.get("op")
    if op == "handshake":
        return {
            "ok": True,
            "protocol": PROTOCOL,
            "language": "python",
            "version": VERSION,
            "detect_files": ["pyproject.toml", "setup.py", "requirements.txt"],
            "detect_extensions": [".py"],
            "capabilities": ["sigs", "lookup", "trust", "holes"],
        }
    root = str(req.get("root") or ".")
    scope = req.get("scope")
    include_tests = bool(req.get("include_tests", False))
    class_kind = "class" if req.get("supports_class_kind") else "struct"
    if op == "sigs":
        symbols, warnings = collect_sigs(
            root, scope, include_tests, include_methods=False, class_kind=class_kind
        )
        return {"ok": True, "symbols": symbols, "warnings": warnings}
    if op == "lookup":
        only_file = req.get("file") if isinstance(req.get("file"), str) else None
        symbols, warnings = collect_sigs(
            root,
            scope,
            include_tests,
            include_methods=True,
            only_file=only_file,
            class_kind=class_kind,
        )
        return {"ok": True, "symbols": symbols, "warnings": warnings}
    if op == "trust":
        extra_files = req.get("extra_files")
        if not isinstance(extra_files, list):
            extra_files = []
        return collect_trust(root, scope, include_tests, extra_files=extra_files)
    if op == "holes":
        holes, warnings = collect_holes(root, scope, include_tests)
        return {"ok": True, "holes": holes, "warnings": warnings}
    return {"ok": False, "message": f"unsupported op: {op}"}


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
            resp = handle(req)
        except Exception as exc:  # noqa: BLE001 - isolate errors to one NDJSON request
            resp = {"ok": False, "message": str(exc)}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
