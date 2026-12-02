import argparse
import json
import os
import pathlib
import queue
import shutil
import subprocess
import threading
import time
from urllib.parse import unquote, urlsplit

args = argparse.ArgumentParser(description="Query rust-analyzer at a known definition, independently of Sirius")
args.add_argument("bench", type=pathlib.Path)
args.add_argument("--checkout", default="ripgrep")
args.add_argument("--file", default="crates/searcher/src/searcher/mod.rs")
args.add_argument("--line", type=int)
args.add_argument("--identifier", default="search_path")
args.add_argument("--minimum", type=int, default=4)
args.add_argument("--enable-build-scripts", action="store_true")
options = args.parse_args()
bench = options.bench.resolve()
repo = bench / options.checkout
definition = repo / options.file
text = definition.read_text()
line = options.line - 1 if options.line else next(
    number for number, source in enumerate(text.splitlines()) if f"pub fn {options.identifier}" in source
)
prefix = text.splitlines()[line].split(options.identifier, 1)[0]
column = len(prefix.encode("utf-16-le")) // 2
env = dict(os.environ, CARGO_NET_OFFLINE="true")
env.setdefault("CARGO_TARGET_DIR", str(bench / "cache" / f"{options.checkout}-target"))
with (bench / f"{options.checkout}-oracle.stderr").open("wb") as stderr:
    analyzer = shutil.which("rust-analyzer")
    if analyzer is None:
        raise RuntimeError("rust-analyzer must be on PATH")
    proc = subprocess.Popen([analyzer], cwd=repo, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr, env=env)
    messages = queue.Queue()

    def read_messages():
        while True:
            header = proc.stdout.readline()
            if not header:
                return
            headers = {}
            while header.strip():
                name, value = header.decode().split(":", 1)
                headers[name.lower()] = value.strip()
                header = proc.stdout.readline()
            messages.put(json.loads(proc.stdout.read(int(headers["content-length"]))))

    def send(payload):
        encoded = json.dumps({"jsonrpc": "2.0", **payload}).encode()
        proc.stdin.write(f"Content-Length: {len(encoded)}\r\n\r\n".encode() + encoded)
        proc.stdin.flush()

    def reply(message_id):
        while True:
            message = messages.get(timeout=60)
            if message.get("id") == message_id and "method" not in message:
                return message
            if "id" in message and "method" in message:
                send({"id": message["id"], "result": None})

    threading.Thread(target=read_messages, daemon=True).start()
    try:
        send({"id": 1, "method": "initialize", "params": {
            "processId": os.getpid(), "rootUri": repo.as_uri(),
            "capabilities": {}, "workspaceFolders": [{"uri": repo.as_uri(), "name": options.checkout}],
            "initializationOptions": {
                "cargo": {"buildScripts": {"enable": options.enable_build_scripts}},
                "procMacro": {"enable": options.enable_build_scripts},
            },
        }})
        reply(1)
        send({"method": "initialized", "params": {}})
        send({"method": "textDocument/didOpen", "params": {"textDocument": {
            "uri": definition.as_uri(), "languageId": "rust", "version": 1, "text": text,
        }}})
        for round_number in range(2, 48):
            send({"id": round_number, "method": "textDocument/references", "params": {
                "textDocument": {"uri": definition.as_uri()}, "position": {"line": line, "character": column},
                "context": {"includeDeclaration": False},
            }})
            response = reply(round_number)
            if response.get("result") and len(response["result"]) >= options.minimum:
                sites = []
                for reference in response["result"]:
                    path = pathlib.Path(unquote(urlsplit(reference["uri"]).path)).relative_to(repo)
                    line_number = reference["range"]["start"]["line"] + 1
                    sites.append((str(path), line_number))
                print(json.dumps([{"file": file, "line": line} for file, line in sorted(sites)], indent=2))
                break
            time.sleep(2)
        else:
            last_count = len(response.get("result") or [])
            raise RuntimeError(f"independent Rust query found {last_count} positions, expected at least {options.minimum}")
    finally:
        proc.terminate()
        proc.wait(timeout=10)
