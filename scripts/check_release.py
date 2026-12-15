"""Validate local Sirius package metadata without building, running or publishing packages."""

import argparse
import ast
import json
import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# Each companion provides APIs used directly by the matching adapter.
COMPANIONS = {"python": None, "cpp": "python", "csharp": "python", "c": "cpp"}


def check_release(root, tag=None):
    def text(path):
        return (root / path).read_text(encoding="utf-8")

    def expect(source, actual, expected):
        if actual != expected:
            raise ValueError(f"{source}: expected {expected!r}, found {actual!r}")

    def identical(canonical, copy):
        if (root / canonical).read_bytes() != (root / copy).read_bytes():
            raise ValueError(f"{copy} differs from {canonical}")

    workspace = tomllib.loads(text("Cargo.toml"))["workspace"]
    version = workspace["package"]["version"]
    if tag is not None:
        expect("release tag", tag, f"v{version}")

    locked = tomllib.loads(text("Cargo.lock"))["package"]
    for member in workspace["members"]:
        manifest = f"{member}/Cargo.toml"
        package = tomllib.loads(text(manifest))["package"]
        expect(manifest, package["version"], {"workspace": True})
        name = package["name"]
        versions = [p["version"] for p in locked if p["name"] == name and "source" not in p]
        expect(f"Cargo.lock ({name})", versions, [version])
    for name, dep in workspace["dependencies"].items():
        if isinstance(dep, dict) and "path" in dep:
            expect(f"Cargo.toml ({name})", dep.get("version"), version)

    for path, key in (
        ("go-helper/main.go", "helperVersion"),
        ("adapters/typescript/src/fs.ts", "export const ADAPTER_VERSION"),
    ):
        declarations = re.findall(rf'^[ \t]*{key}\s*=\s*"([^"]+)"', text(path), re.MULTILINE)
        expect(path, declarations, [version])

    ts = "adapters/typescript"
    lock = json.loads(text(f"{ts}/package-lock.json"))
    for source, data in (
        ("package.json", json.loads(text(f"{ts}/package.json"))),
        ("package-lock.json", lock),
        ("package-lock.json root package", lock["packages"][""]),
    ):
        expect(f"{ts}/{source} name", data["name"], "sirius-typescript")
        expect(f"{ts}/{source} version", data["version"], version)

    for lang, companion in COMPANIONS.items():
        manifest = f"adapters/{lang}/pyproject.toml"
        project = tomllib.loads(text(manifest))["project"]
        expect(manifest, project["name"], f"sirius-{lang}")
        expect(manifest, project["version"], version)
        pins = [d for d in project.get("dependencies", []) if re.match(r"(?i)\s*sirius[-_.]", d)]
        expect(f"{manifest} companions", pins, [f"sirius-{companion}=={version}"] if companion else [])
        init = f"adapters/{lang}/src/sirius_{lang}/__init__.py"
        values = [
            ast.literal_eval(node.value)
            for node in ast.parse(text(init), filename=init).body
            if isinstance(node, ast.Assign)
            and any(isinstance(target, ast.Name) and target.id == "__version__" for target in node.targets)
        ]
        expect(init, values, [version])

    for lang in (*COMPANIONS, "typescript"):
        for name in ("LICENSE", "NOTICE"):
            identical(name, f"adapters/{lang}/{name}")
    identical("examples/sirius-adapter-python", "adapters/python/src/sirius_python/_reference.py")

    badge = "assets/badge-version.svg"
    expect(badge, set(re.findall(r"\d+\.\d+\.\d+(?:-[\w.-]+)?", text(badge))), {version})
    expect("README.md badge", re.findall(r'alt="Version ([^"]+)"', text("README.md")), [version])
    return version


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", help="also check a tag name, including the v prefix")
    try:
        checked = check_release(ROOT, parser.parse_args().tag)
    except (KeyError, OSError, SyntaxError, ValueError) as error:
        parser.exit(1, f"Release preflight failed: {error}\n")
    print(f"Sirius {checked} package metadata and canonical copies match.")
