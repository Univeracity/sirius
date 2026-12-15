"""Exercise all three Linux binaries from an isolated install directory."""

import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("arch", choices=("x86_64", "aarch64"))
    args = parser.parse_args()
    directory = args.directory.resolve()
    for exe in ("sirius", "sirius-mcp", "sirius-go-helper"):
        with (directory / exe).open("rb") as f:
            header = f.read(20)
        machine = int.from_bytes(header[18:20], "little")
        if header[:6] != b"\x7fELF\x02\x01" or machine != {"x86_64": 62, "aarch64": 183}[args.arch]:
            raise RuntimeError(f"{exe} is not a Linux {args.arch} ELF64 executable")

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "go.mod").write_text("module example.invalid/demo\n\ngo 1.22\n")
        (root / "demo.go").write_text("package demo\nfunc BundleProbe() {}\n")
        env = {**os.environ, "HOME": tmp, "PATH": "/usr/bin:/bin", "SIRIUS_ADAPTERS_CONFIG": "/dev/null"}
        env.pop("SIRIUS_GO_HELPER", None)

        def run(exe, *argv, request=None):
            output = subprocess.check_output(
                [directory / exe, *argv],
                input=json.dumps(request) + "\n" if request else None,
                text=True,
                cwd=root,
                env=env,
                timeout=30,
            )
            return json.loads(output)

        helper = run("sirius-go-helper", request={"op": "handshake"})
        sigs = run("sirius", "--lang", "go", "sigs")
        server = run(
            "sirius-mcp",
            "--root",
            tmp,
            request={
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-03-26"},
            },
        )["result"]["serverInfo"]
        if not helper["ok"] or not sigs["ok"] or "BundleProbe" not in {s["name"] for s in sigs["symbols"]}:
            raise RuntimeError("Go companion or end-to-end signature query failed")
        if not helper["protocol"] == sigs["contract"] == server["contract"]:
            raise RuntimeError("inconsistent Sirius protocol versions")
        cli = subprocess.check_output(
            [directory / "sirius", "--version"], text=True, cwd=root, env=env, timeout=10
        ).split()[1]
        if not helper["version"] == cli == server["version"]:
            raise RuntimeError(
                f"version mismatch: CLI {cli}, Go {helper['version']}, MCP {server['version']}"
            )
        print(f"Linux {args.arch} CLI, Go companion and MCP {cli} smoke checks passed")


if __name__ == "__main__":
    main()
