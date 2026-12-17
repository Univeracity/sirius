"""Resolve Python references with operator-installed Pyright."""

import ast
import io
import json
import os
import re
import runpy
import shutil
import subprocess
import time
import tokenize
import tomllib
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

from . import workspace
from .lsp import WORK, probe_sandbox, references, semantic_result, session, source_lines, uri
from .workspace import collect, segments

# Static lookup and semantic caller contexts must use the same lexical names.
reference = runpy.run_path(str(Path(__file__).with_name("_reference.py")))

SOURCE = (".py", ".pyi")
# Pyright's own defaults when a configuration names no `exclude`.
DEFAULT_EXCLUDE = ["**/node_modules", "**/__pycache__", "**/.*"]
STRICT_INFERENCE = {
    "strictListInference",
    "strictDictionaryInference",
    "strictSetInference",
    "strictParameterNoneValue",
}


def _glob_regex(pattern):
    """Translate a Pyright include/exclude path spec (relative to the root) to a regex.

    `**` spans path segments, `*` and `?` stay within one. A spec also covers
    everything below a directory it matches, as Pyright's do.
    """
    parts = segments(pattern)
    while parts and parts[-1] == "**":
        parts.pop()  # A trailing `**` adds nothing: a spec already covers its subtree.
    if not parts:
        return re.compile(".*")
    out = []
    for i, part in enumerate(parts):
        if part == "**":
            # Zero or more whole segments, each followed by its separator.
            out.append("(?:[^/]+/)*")
            continue
        out.append("".join("[^/]*" if ch == "*" else "[^/]" if ch == "?" else re.escape(ch) for ch in part))
        if i < len(parts) - 1:
            out.append("/")
    regex = "".join(out)
    return re.compile(f"^{regex}(?:/.*)?$")


def project_includes(path, options):
    """The original project selection determines which declarations can be queried."""
    include = options.get("include") or ["."]
    exclude = options.get("exclude", DEFAULT_EXCLUDE)
    return any(_glob_regex(p).match(path) for p in include) and not any(
        _glob_regex(p).match(path) for p in exclude
    )


def pyright_tools(options):
    override = os.environ.get("SIRIUS_PYRIGHT_DIR")
    entry = shutil.which("pyright-langserver")
    package = Path(override) if override else Path(entry).resolve().parent if entry else None
    if package is None or not package.is_absolute() or not (package / "langserver.index.js").is_file():
        raise ValueError("install the Pyright npm package or set SIRIUS_PYRIGHT_DIR to its directory")
    node = shutil.which("node")
    if not node or not os.path.isabs(node):
        raise ValueError("Pyright requires Node.js")
    mounts = [(package.resolve(), "/opt/pyright"), (Path(node).resolve(), "/opt/node")]
    # This directory belongs to the operator, never to the project config.
    # Mount only individual regular stubs, never site-packages or a virtualenv.
    stub_dir = os.environ.get("SIRIUS_PYRIGHT_STUB_DIR")
    if stub_dir:
        root = Path(stub_dir)
        if not root.is_absolute() or root.is_symlink() or not root.is_dir():
            raise ValueError("SIRIUS_PYRIGHT_STUB_DIR must be an absolute directory of .pyi files")
        stubs, warnings = collect(root, lambda path: path.endswith(".pyi"))
        if warnings or not stubs:
            raise ValueError("expected readable regular .pyi files in SIRIUS_PYRIGHT_STUB_DIR")
        # A synthetic package directory keeps dependency lookup behind the
        # workspace. Setting extraPaths here would disable automatic src/ discovery.
        options.update(venvPath="/opt", venv="stubs")
        for path in stubs:
            mounts.append((root / path, f"/opt/stubs/lib/site-packages/{path}"))
    return mounts


def declaration_column(source, target):
    if target.get("kind") == "var":
        items = reference["indexed_declarations"](target["file"], ast.parse(source), nested=True)
        for node, _, kind, _, ident in items:
            if kind == "var" and node.lineno == target["line"] and target["id"] == ident:
                line = source_lines(source)[node.lineno - 1]
                prefix = line.encode()[: node.target.col_offset].decode()
                return len(prefix.encode("utf-16-le")) // 2
        raise ValueError("target field no longer matches its source anchor")
    tokens = tokenize.generate_tokens(io.StringIO(source, newline=None).readline)
    previous = ""
    for token in tokens:
        if (
            token.start[0] == target["line"]
            and token.string == target["name"]
            and previous in ("def", "class")
        ):
            prefix = token.line[: token.start[1]]
            return len(prefix.encode("utf-16-le")) // 2
        previous = token.string
    raise ValueError("target declaration no longer matches its source anchor")


def _json_config(text):
    """Pyright accepts JSON with comments and trailing commas. Preserve quoted paths."""
    string = r'"(?:[^"\\]|\\.)*"'
    comments = re.compile(string + r"|//[^\r\n]*|/\*.*?\*/", re.DOTALL)
    text = comments.sub(lambda m: m[0] if m[0][0] == '"' else " ", text.removeprefix("\ufeff"))
    # Only a value can precede a trailing comma. Keep malformed empty
    # elements such as [,] intact so json.loads rejects them.
    tokens = re.compile(string + r"|,(?=\s*[}\]])")

    def strip_comma(match):
        if match[0] != ",":
            return match[0]
        previous = match.start() - 1
        while previous >= 0 and text[previous].isspace():
            previous -= 1
        return "" if previous >= 0 and text[previous] not in "[{," else ","

    return json.loads(tokens.sub(strip_comma, text))


def _config_path(rel, path):
    if isinstance(path, str) and "\x00" not in path:
        target = workspace.relative_target(rel, path)
        if target is not None:
            return target or "."
    raise ValueError(f"invalid workspace-relative path in {rel}: {path!r}")


def _check_settings(rel, options, supported):
    # Project lint preferences must neither reject a valid graph nor suppress our
    # import checks. Drop them from every staged layer, including environment
    # overrides. Pyright's bare "strict" key is a path list, not a boolean.
    for key in list(options):
        value = options[key]
        if re.fullmatch(r"report[A-Z][a-zA-Z0-9]*", key):
            if not isinstance(value, bool) and value not in ("none", "information", "warning", "error"):
                raise ValueError(f"invalid Pyright diagnostic setting {key} in {rel}")
        elif key in STRICT_INFERENCE:
            if not isinstance(value, bool):
                raise ValueError(f"expected a boolean for Pyright {key} in {rel}")
        else:
            continue
        del options[key]
    unknown = options.keys() - supported
    if unknown:
        raise ValueError("unsupported Pyright configuration: " + ", ".join(sorted(unknown)))
    for key in ("extraPaths", "include", "exclude"):
        if not isinstance(options.get(key, []), list):
            raise TypeError(f"expected an array of paths for Pyright {key}")
        for path in options.get(key, []):
            _config_path(rel, path)
    for key in ("pythonVersion", "pythonPlatform", "name"):
        if key in options and not isinstance(options[key], str):
            raise ValueError(f"expected a string for Pyright {key}")


def _validate_config(rel, options):
    if not isinstance(options, dict):
        raise TypeError(f"expected an object in {rel}")
    supported = {
        "extends",
        "include",
        "exclude",
        "extraPaths",
        "pythonVersion",
        "pythonPlatform",
        "typeCheckingMode",
        "executionEnvironments",
    }
    _check_settings(rel, options, supported)
    options.pop("typeCheckingMode", None)
    environments = options.get("executionEnvironments", [])
    if not isinstance(environments, list):
        raise TypeError("expected an array of Pyright execution environments")
    for env in environments:
        if not isinstance(env, dict) or "root" not in env:
            raise ValueError("each Pyright execution environment requires a root")
        _check_settings(rel, env, {"root", "name", "extraPaths", "pythonVersion", "pythonPlatform"})
        _config_path(rel, env["root"])


def project_config(root, files):
    """Stage the original inheritance chain so Pyright resolves each base's own paths."""
    configs = {}
    for rel, content in files.items():
        if Path(rel).name == "pyproject.toml":
            tool = tomllib.loads(content).get("tool", {})
            if not isinstance(tool, dict):
                raise ValueError(f"expected a tool table in {rel}")
            if "pyright" in tool:
                configs[rel] = tool["pyright"]
        elif Path(rel).name == "pyrightconfig.json":
            configs[rel] = _json_config(content)
    rel = "pyrightconfig.json" if "pyrightconfig.json" in configs else "pyproject.toml"
    options = current = configs.get(rel, {})
    inherited, selection = {}, {}
    seen = set()
    size = None
    while True:
        _validate_config(rel, current)
        if seen:
            inherited[rel] = json.dumps(current)
        seen.add(rel)
        # The nearest explicit selection wins. The analysis snapshot later
        # widens it to find callers outside the target's project selection.
        for key in ("include", "exclude"):
            if key in current and key not in selection:
                selection[key] = [_config_path(rel, path) for path in current[key]]
        if "extends" not in current:
            break
        rel = _config_path(rel, current["extends"])
        if rel in seen or len(seen) >= 16:
            raise ValueError(f"cyclic or too deep Pyright inheritance at {rel}")
        if not rel.endswith((".json", ".jsonc")) or workspace.SKIP.intersection(segments(rel)):
            raise ValueError(f"expected a workspace JSON base configuration: {rel}")
        if rel not in files:
            if size is None:
                size = sum(len(s.encode()) for s in files.values())
            extra, _ = collect(root, lambda _: True, rel, file_only=True)
            size += len(extra[rel].encode())
            if len(files) >= workspace.MAX_FILES or size > workspace.MAX_SCAN_BYTES:
                raise ValueError("source snapshot limit reached while reading Pyright settings")
            files.update(extra)
        current = _json_config(files[rel])
    for path in configs:
        if "/" in path and path not in inherited:
            raise ValueError(f"expected one root Pyright configuration: {path}")

    # References follow name binding, which type errors do not break, so only an
    # unresolved import graph (and syntax) gates the result: turn type checking off.
    options["typeCheckingMode"] = "off"
    options["reportMissingImports"] = "error"
    # Pyright assigns unresolved names in "from x import y" to this broader rule.
    options["reportAttributeAccessIssue"] = "warning"
    return options, inherited, selection


def _analysis_text(text):
    """A diagnostic suppression cannot establish that an import resolved."""
    directive = re.compile(r"#\s*(?:pyright\s*:|type\s*:\s*ignore\b)", re.IGNORECASE)
    if not directive.search(text):
        return text
    lines = source_lines(text)
    try:
        for token in tokenize.generate_tokens(io.StringIO(text, newline=None).readline):
            if token.type == tokenize.COMMENT and directive.search(token.string):
                row, column = token.start
                lines[row - 1] = lines[row - 1][:column]
    except tokenize.TokenError as error:
        raise ValueError(f"invalid Python source: {error}") from error
    return "\n".join(lines)


def analyze(request):
    root = request.get("root", ".")
    files, warnings = collect(
        root,
        lambda p: p.endswith(SOURCE) or Path(p).name in {"pyproject.toml", "pyrightconfig.json"},
        allow_source_free_links=True,
    )
    if warnings:
        raise ValueError(warnings[0])
    sources = {p: text.removeprefix("\ufeff") for p, text in files.items() if p.endswith(SOURCE)}
    target = request["target"]
    rel = target["file"]
    options, inherited, selection = project_config(root, files)
    if not project_includes(rel, selection):
        raise ValueError(f"target file is excluded from the Pyright project: {rel}")

    def check_stub(path):
        if path.endswith(".py") and path + "i" in sources:
            raise ValueError(f"imports of {path} can bind to its stub {path}i")

    check_stub(rel)
    # didOpen also searches sources outside include/exclude. Validate that same
    # graph, including dot-directories (an empty exclude restores Pyright defaults).
    options["include"] = ["."]
    options["exclude"] = ["**/__pycache__"]
    tools = pyright_tools(options)
    files = {p: _analysis_text(content) for p, content in sources.items()}
    files.update(inherited)
    files["pyrightconfig.json"] = json.dumps(options)
    column = declaration_column(sources[rel], target)
    settings = {"python": {"analysis": {"diagnosticMode": "workspace", "autoSearchPaths": True}}}

    @contextmanager
    def validate(prefix, deadline):
        def run_batch():
            return subprocess.run(
                prefix + ["/opt/node", "/opt/pyright/index.js", "--outputjson"],
                capture_output=True,
                check=False,
                timeout=max(1, deadline - time.monotonic()),
            )

        # Two live Pyright processes can nearly double peak memory.
        if os.environ.get("SIRIUS_PYRIGHT_PARALLEL") != "1":
            check_report(run_batch())
            yield
            return

        # Only the subprocess runs concurrently. Checking its diagnostics on
        # the calling thread keeps the AST and import indexes single-writer.
        with ThreadPoolExecutor(max_workers=1) as executor:
            batch = executor.submit(run_batch)
            try:
                yield
            finally:
                check_report(batch.result())

    def check_report(result):
        # Pyright may ignore invalid settings and exit successfully after a
        # configuration diagnostic on stderr (e.g. an invalid pythonVersion).
        for line in result.stderr.splitlines():
            if line.startswith(b'Config "'):
                raise ValueError("Pyright configuration rejected: " + line.decode(errors="replace")[:300])
        try:
            report = json.loads(result.stdout)
        except ValueError:
            raise ValueError(
                "Pyright could not load the project: " + result.stderr.decode(errors="replace")[:300]
            )
        for item in report["generalDiagnostics"]:
            if item["severity"] != "error":
                if item.get("rule") != "reportAttributeAccessIssue":
                    continue
                path = Path(item["file"]).relative_to(WORK).as_posix()
                index_source(path)
                pos = item["range"]["start"]
                if (path, pos["line"], pos["character"]) not in import_positions:
                    continue  # Ordinary type errors don't affect the import graph.
            where = ""
            if item.get("file") and item.get("range"):
                path = Path(item["file"]).relative_to(WORK)
                where = f"{path}:{item['range']['start']['line'] + 1}: "
            advice = ""
            if item.get("rule") == "reportMissingImports":
                advice = (
                    ". If this is a third-party package, set SIRIUS_PYRIGHT_STUB_DIR to a directory"
                    " with its .pyi stubs; virtual environments are not searched"
                )
            elif item.get("rule") == "reportAttributeAccessIssue":
                advice = (
                    '. If the name exists only on another platform, set pythonPlatform to "All" in the'
                    " project's Pyright configuration"
                )
            raise ValueError(f"Pyright project validation failed: {where}{item['message']}{advice}")
        if result.returncode or report["summary"]["errorCount"]:
            raise ValueError("Pyright project validation failed: invalid configuration")
        if report["summary"]["filesAnalyzed"] < len(sources):
            raise ValueError("Pyright project selection does not cover the source snapshot")

    spans, aliases, import_positions = {}, {}, set()

    def index_source(path):
        if path in spans:
            return
        lines = source_lines(sources[path])
        spans[path] = []
        tree = ast.parse(sources[path])
        for node, name, kind, _ in reference["declarations"](tree, nested=True):
            if kind == "var":
                continue
            decorators = node.decorator_list
            first = decorators[0] if decorators else node
            start, end = (first.lineno, first.col_offset), (node.end_lineno, node.end_col_offset)
            declaration = {"line": node.lineno, "signature": reference["declaration_signature"](node)}
            spans[path].append((start, end, name, declaration))
        for node in ast.walk(tree):
            if isinstance(node, ast.ImportFrom):
                for alias in node.names:
                    # ast columns are UTF-8 bytes. Pyright reports an import of a
                    # renamed symbol but searches its new local binding separately.
                    start = lines[alias.lineno - 1].encode()[: alias.col_offset].decode()
                    import_positions.add((path, alias.lineno - 1, len(start.encode("utf-16-le")) // 2))
                    key = (path, alias.lineno, len(start) + 1)
                    if alias.asname is None:
                        aliases[key] = None
                        continue
                    end = lines[alias.end_lineno - 1].encode()[: alias.end_col_offset].decode()
                    local = end[: -len(alias.asname)]
                    aliases[key] = (
                        path,
                        alias.end_lineno - 1,
                        len(local.encode("utf-16-le")) // 2,
                    )

    def context(path, line, byte_column):
        index_source(path)
        for first, last, name, declaration in reversed(spans[path]):
            if first <= (line, byte_column) < last:
                return {"enclosing_symbol": name, "declaration": declaration}
        return {}

    with session(
        files,
        tools,
        ["/opt/node", "/opt/pyright/langserver.index.js", "--stdio"],
        settings,
        validate,
    ) as client:
        for path in sources:
            client.send(
                method="textDocument/didOpen",
                params={
                    "textDocument": {
                        "uri": uri(path),
                        "languageId": "python",
                        "version": 1,
                        "text": files[path],
                    }
                },
            )
        row = target["line"] - 1
        declarations = client.request(
            "textDocument/definition",
            {"textDocument": {"uri": uri(rel)}, "position": {"line": row, "character": column}},
        )
        if isinstance(declarations, dict):
            declarations = [declarations]
        if not any(
            d.get("uri", d.get("targetUri")) == uri(rel)
            and d.get("range", d.get("targetSelectionRange", {})).get("start")
            == {"line": row, "character": column}
            for d in declarations or []
        ):
            raise ValueError("Pyright could not confirm the selected declaration")
        pending = [(rel, row, column)]
        searched, found = set(), {}
        while pending:
            anchor = pending.pop()
            if anchor in searched:
                continue
            searched.add(anchor)
            result = references(client, sources, *anchor, context)
            for ref in result["references"]:
                key = (ref["file"], ref["line"], ref["column"])
                found[key] = ref
                if key in aliases:
                    check_stub(ref["file"])  # A re-export may also be shadowed by a stub.
                    if aliases[key] is not None:
                        pending.append(aliases[key])
        return {"ok": True, "provenance": "lsp_resolved", "references": [found[k] for k in sorted(found)]}


def doctor(request):
    root = request.get("root", ".")
    try:
        pyright_tools({})
        probe_sandbox()
        files, warnings = collect(
            root,
            lambda p: Path(p).name in {"pyrightconfig.json", "pyproject.toml"},
        )
        if warnings:
            raise ValueError(warnings[0])
        for rel, text in sorted(files.items()):
            if Path(rel).name == "pyrightconfig.json":
                _json_config(text)
            elif Path(rel).name == "pyproject.toml":
                tomllib.loads(text)
        return {
            "ok": True,
            "impact_ready": True,
            "workspace_resolved": True,
            "summary": "Python impact prerequisites (Pyright, Node.js, bubblewrap) and workspace config verified.",
        }
    except Exception as exc:  # noqa: BLE001
        return {
            "ok": True,
            "impact_ready": False,
            "workspace_resolved": False,
            "summary": f"Python semantic impact unavailable: {exc}",
            "hint": "Ensure Node.js, Pyright (or SIRIUS_PYRIGHT_DIR), and working Linux bubblewrap user namespaces are available.",
        }


def impact(request):
    return semantic_result(analyze, request)
