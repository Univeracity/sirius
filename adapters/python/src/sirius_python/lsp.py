"""Run a one-request language server against a private snapshot of the source."""

import json
import os
import queue
import re
import shutil
import subprocess
import tempfile
import threading
import time
from contextlib import contextmanager, nullcontext
from pathlib import Path
from urllib.parse import quote, unquote, urlsplit

from .workspace import segments, test_file

WORK = "/work"
_LINE_BREAK = re.compile(r"\r\n|\r|\n")


def source_lines(text):
    """Split like LSP and Python's tokenizer: only CRLF, CR and LF end a line.

    str.splitlines() also splits on form feeds, U+2028 and other separators,
    which would shift every later line against the server's positions.
    """
    return _LINE_BREAK.split(text)


def uri(rel):
    return "file:///work/" + quote(rel)


def sandbox(snapshot, mounts):
    bwrap = shutil.which("bwrap")
    if not bwrap or not os.path.isabs(bwrap):
        raise ValueError("semantic queries require Linux with bubblewrap installed")
    args = [
        bwrap,
        "--die-with-parent",
        "--unshare-all",
        "--new-session",
        "--clearenv",
        "--ro-bind",
        "/usr",
        "/usr",
        "--tmpfs",
        "/usr/local",
    ]
    # Hide the host's installed Python packages so that imports resolve the same way on
    # every machine. The standard library stays visible.
    for packages in sorted(Path("/usr").glob("lib*/python3*/*-packages")):
        if packages.is_dir() and packages.resolve() == packages:
            args += ["--tmpfs", str(packages)]
    for name in ("lib", "lib64", "bin"):
        path = Path("/") / name
        if path.is_symlink():
            args += ["--symlink", os.readlink(path), str(path)]
        elif path.is_dir():
            args += ["--ro-bind", str(path), str(path)]
    args += [
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
        "--setenv",
        "HOME",
        "/tmp",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--ro-bind",
        str(snapshot),
        WORK,
        "--chdir",
        WORK,
    ]
    for source, dest in mounts:
        args += ["--ro-bind", str(source), dest]
    return args


def probe_sandbox():
    """Verify bubblewrap can mount /proc and execute inside this host environment."""
    with tempfile.TemporaryDirectory(prefix="sirius-bwrap-probe-") as tmp:
        cmd = sandbox(Path(tmp), []) + ["/bin/true"]
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=10, check=False)
        if res.returncode != 0:
            lines = [ln.strip() for ln in (res.stderr or res.stdout or "").splitlines() if ln.strip()]
            detail = lines[0] if lines else f"exit status {res.returncode}"
            raise ValueError(f"bubblewrap sandbox unusable in this environment: {detail}")


class Client:
    def __init__(self, proc, log, settings, deadline):
        self.proc = proc
        self.log = log
        self.settings = settings
        self.deadline = deadline
        self.seq = 0
        # Unbounded queue prevents reader/stdin pipe deadlocks when opening >128 files before the first request.
        self.messages = queue.Queue()
        self.diagnostics = {}
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        try:
            stream = self.proc.stdout
            while True:
                length = None
                while True:
                    line = stream.readline(4096)
                    if not line:
                        raise EOFError("language server exited")
                    if line == b"\r\n":
                        break
                    key, val = line.split(b":", 1)
                    if key.lower() == b"content-length":
                        length = int(val)
                if length is None or not 0 < length <= 32 * 1024 * 1024:
                    raise ValueError("invalid language server frame length")
                payload = stream.read(length)
                if len(payload) != length:
                    raise EOFError("truncated language server frame")
                msg = json.loads(payload)
                if (
                    isinstance(msg, dict)
                    and "method" in msg
                    and "id" not in msg
                    and msg["method"] != "textDocument/publishDiagnostics"
                ):
                    continue
                self.messages.put(msg)
        except (OSError, ValueError, EOFError) as error:
            self.messages.put(error)

    def send(self, **fields):
        data = json.dumps(dict(jsonrpc="2.0", **fields)).encode()
        self.proc.stdin.write(f"Content-Length: {len(data)}\r\n\r\n".encode() + data)
        self.proc.stdin.flush()

    def configuration(self, section):
        # Pyright requests both "python" and "python.analysis". Returning an
        # empty section for the latter disables src/ discovery in the server.
        value = self.settings
        if section:
            for name in section.split("."):
                value = value.get(name, {}) if isinstance(value, dict) else {}
        return value

    def request(self, method, params):
        self.seq += 1
        self.send(id=self.seq, method=method, params=params)
        while True:
            try:
                msg = self.messages.get(timeout=max(0, self.deadline - time.monotonic()))
            except queue.Empty:
                raise ValueError(f"language server timed out on {method}") from None
            if isinstance(msg, Exception):
                self.log.seek(0)
                detail = self.log.read(600).decode(errors="replace").strip()
                raise OSError(f"language server transport failed: {msg} {detail}") from msg
            if "method" not in msg:
                if msg.get("id") != self.seq or "error" in msg or "result" not in msg:
                    raise ValueError(f"invalid or failed {method} response: {str(msg)[:300]}")
                return msg["result"]
            if "id" in msg:
                result = None
                if msg["method"] == "workspace/configuration":
                    result = [self.configuration(item.get("section")) for item in msg["params"]["items"]]
                elif msg["method"] == "workspace/workspaceFolders":
                    result = [{"uri": "file:///work", "name": "workspace"}]
                elif msg["method"] not in {
                    "client/registerCapability",
                    "client/unregisterCapability",
                    "window/workDoneProgress/create",
                }:
                    self.send(id=msg["id"], error={"code": -32601, "message": "unsupported server request"})
                    continue
                self.send(id=msg["id"], result=result)
            elif msg["method"] == "textDocument/publishDiagnostics":
                payload = msg["params"]
                self.diagnostics[payload["uri"]] = payload["diagnostics"]


@contextmanager
def isolated_snapshot(files, mounts):
    """Share one immutable snapshot and timeout across all the backend processes."""
    timeout = max(5, min(300, int(os.environ.get("SIRIUS_SUBPROCESS_TIMEOUT_SECS", "60"))))
    deadline = time.monotonic() + timeout - 1
    with tempfile.TemporaryDirectory(prefix="sirius-source-") as directory:
        snapshot = Path(directory)
        for rel, data in files.items():
            path = snapshot.joinpath(*segments(rel))
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(data, encoding="utf-8")
        yield sandbox(snapshot, mounts), deadline


@contextmanager
def session(files, mounts, command, settings=None, validate=None):
    with isolated_snapshot(files, mounts) as (prefix, deadline), tempfile.TemporaryFile() as log:
        # The validator and server share a read-only snapshot and deadline.
        # Validation must finish successfully before a result can leave this context.
        validation = validate(prefix, deadline) if validate else nullcontext()
        with (
            validation,
            subprocess.Popen(
                prefix + command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log
            ) as proc,
        ):
            try:
                client = Client(proc, log, settings or {}, deadline)
                init = client.request(
                    "initialize",
                    {
                        "processId": None,
                        "rootUri": "file:///work",
                        "workspaceFolders": [{"uri": "file:///work", "name": "workspace"}],
                        "capabilities": {
                            "general": {"positionEncodings": ["utf-16"]},
                            "workspace": {"configuration": True},
                        },
                    },
                )
                caps = init["capabilities"]
                if not caps.get("referencesProvider") or caps.get("positionEncoding", "utf-16") != "utf-16":
                    raise ValueError("server lacks compatible reference support")
                client.send(method="initialized", params={})
                if settings:
                    client.send(method="workspace/didChangeConfiguration", params={"settings": settings})
                yield client
                client.request("shutdown", None)
                client.send(method="exit", params=None)
                proc.wait(timeout=2)
            finally:
                proc.kill()


def references(client, files, target_file, line, column, contexts=None):
    locations = client.request(
        "textDocument/references",
        {
            "textDocument": {"uri": uri(target_file)},
            "position": {"line": line, "character": column},
            "context": {"includeDeclaration": False},
        },
    )
    if not isinstance(locations, list):
        raise TypeError("server did not return a reference list")
    found, lines_by_file = {}, {}
    for loc in locations:
        url = urlsplit(loc["uri"])
        path = unquote(url.path)
        if url.scheme != "file" or url.netloc or not path.startswith("/work/"):
            continue  # The public contract counts workspace references only.
        rel = path[len("/work/") :]
        if rel not in files:
            raise ValueError(f"reference to unindexed workspace file: {rel}")
        start = loc["range"]["start"]
        row, col = start["line"], start["character"]
        if (rel, row, col) == (target_file, line, column):
            continue
        if rel not in lines_by_file:
            lines_by_file[rel] = source_lines(files[rel])
        lines = lines_by_file[rel]
        if not 0 <= row < len(lines) or col < 0:
            raise ValueError(f"invalid reference position in {rel}")
        # LSP uses UTF-16, syntax trees use byte offsets and Sirius uses one-based characters.
        encoded = lines[row].encode("utf-16-le")
        if 2 * col > len(encoded):
            raise ValueError(f"invalid reference position in {rel}")
        prefix = encoded[: 2 * col].decode("utf-16-le")
        char_col = len(prefix) + 1
        ref = {
            "file": rel,
            "line": row + 1,
            "column": char_col,
            "snippet": lines[row].strip()[:240],
            "is_test": test_file(rel),
            "provenance": "lsp_resolved",
        }
        if contexts:
            ref.update(contexts(rel, row + 1, len(prefix.encode())))
        found[(rel, row, char_col)] = ref
    return {"ok": True, "provenance": "lsp_resolved", "references": [found[k] for k in sorted(found)]}


def semantic_result(run, request):
    try:
        return run(request)
    except (
        ValueError,
        KeyError,
        TypeError,
        SyntaxError,
        OSError,
        RuntimeError,
        subprocess.SubprocessError,
        IndexError,
    ) as error:
        return {"ok": False, "message": f"workspace_unresolved: {error}"}
