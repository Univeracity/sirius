"""Build the local libclang helper (sirius-cpp-index) from bundled C++ sources."""

import subprocess
import sys
import tempfile
from importlib import resources
from pathlib import Path


def _source_files():
    data = resources.files("sirius_cpp").joinpath("data")
    index_cpp = data.joinpath("index.cpp")
    build_sh = data.joinpath("build-index.sh")
    if index_cpp.is_file() and build_sh.is_file():
        return index_cpp.read_bytes(), build_sh.read_bytes()
    checkout = Path(__file__).resolve().parents[2]
    return (checkout / "index.cpp").read_bytes(), (checkout / "build-index.sh").read_bytes()


def main(argv=None):
    args = sys.argv[1:] if argv is None else list(argv)
    if len(args) != 2 or args[0] in ("-h", "--help"):
        print("usage: sirius-cpp-build-index LLVM_PREFIX OUTPUT", file=sys.stderr)
        return 0 if args and args[0] in ("-h", "--help") else 2
    index_bytes, build_bytes = _source_files()
    with tempfile.TemporaryDirectory(prefix="sirius-cpp-build-") as tmp:
        stage = Path(tmp)
        (stage / "index.cpp").write_bytes(index_bytes)
        script = stage / "build-index.sh"
        script.write_bytes(build_bytes)
        script.chmod(0o755)
        result = subprocess.run(["/bin/sh", str(script), args[0], args[1]], check=False)
        return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
