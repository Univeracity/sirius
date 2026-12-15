"""Build the local Roslyn helper (sirius-csharp-index.dll) from bundled C# sources."""

import subprocess
import sys
import tempfile
from importlib import resources
from pathlib import Path


def _source_files():
    data = resources.files("sirius_csharp").joinpath("data")
    index_cs = data.joinpath("index.cs")
    build_sh = data.joinpath("build-index.sh")
    if index_cs.is_file() and build_sh.is_file():
        return index_cs.read_bytes(), build_sh.read_bytes()
    checkout = Path(__file__).resolve().parents[2]
    return (checkout / "index.cs").read_bytes(), (checkout / "build-index.sh").read_bytes()


def main(argv=None):
    args = sys.argv[1:] if argv is None else list(argv)
    if len(args) != 2 or args[0] in ("-h", "--help"):
        print("usage: sirius-csharp-build-index DOTNET_ROOT OUTPUT_DLL", file=sys.stderr)
        return 0 if args and args[0] in ("-h", "--help") else 2
    index_bytes, build_bytes = _source_files()
    with tempfile.TemporaryDirectory(prefix="sirius-csharp-build-") as tmp:
        stage = Path(tmp)
        (stage / "index.cs").write_bytes(index_bytes)
        script = stage / "build-index.sh"
        script.write_bytes(build_bytes)
        script.chmod(0o755)
        result = subprocess.run(["/bin/sh", str(script), args[0], args[1]], check=False)
        return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
