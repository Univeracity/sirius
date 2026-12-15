"""Verify that each new adapter works with only its own declared dependencies."""

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path


def check(wheels, sirius, lang, example):
    with tempfile.TemporaryDirectory() as temp:
        base = Path(temp)
        root = base / "workspace"
        root.mkdir()
        (root / f"example.{example[0]}").write_text(example[1])
        env_dir = base / "env"
        subprocess.run([sys.executable, "-m", "venv", env_dir], check=True)
        bin_dir = env_dir / "bin"
        (wheel,) = wheels.glob(f"sirius_{lang}-*.whl")
        subprocess.run(
            [bin_dir / "pip", "install", "--no-index", "--find-links", wheels, wheel],
            check=True,
        )
        subprocess.run([bin_dir / "pip", "check"], check=True)
        adapter = bin_dir / f"sirius-adapter-{lang}"
        handshake = json.loads(
            subprocess.check_output([adapter], input='{"op":"handshake"}\n', text=True, cwd=root)
        )
        if handshake["version"] != wheel.name.split("-")[1]:
            raise RuntimeError(f"{adapter.name} reports a different version from {wheel.name}")
        config = base / "adapters.toml"
        config.write_text(f"[adapters.{lang}]\ncommand = {json.dumps(str(adapter))}\n")
        env = {**os.environ, "SIRIUS_ADAPTERS_CONFIG": str(config)}
        subprocess.run([sirius, "adapter-test", adapter, "--text"], env=env, cwd=root, check=True)
        output = subprocess.check_output([sirius, "--lang", lang, "sigs"], env=env, cwd=root)
        result = json.loads(output)
        if not result["ok"] or "WheelProbe" not in {item["name"] for item in result["symbols"]}:
            raise RuntimeError(result)


if __name__ == "__main__":
    dist, cli = (Path(arg).resolve() for arg in sys.argv[1:])
    check(dist, cli, "python", ("py", "def WheelProbe():\n    return 1\n"))
    check(dist, cli, "cpp", ("cpp", "int WheelProbe() { return 1; }\n"))
    check(dist, cli, "c", ("c", "int WheelProbe(void) { return 1; }\n"))
    check(dist, cli, "csharp", ("cs", "public class WheelProbe {}\n"))
