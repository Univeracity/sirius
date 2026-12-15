"""Exercise the release gate with deliberately inconsistent local metadata."""

import shutil
import tempfile
import unittest
from pathlib import Path

from check_release import ROOT, check_release


class ReleasePreflight(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.root = Path(temp.name)
        for pattern in (
            "Cargo.toml",
            "Cargo.lock",
            "crates/*/Cargo.toml",
            "go-helper/main.go",
            "adapters/typescript/package*.json",
            "adapters/typescript/src/fs.ts",
            "adapters/*/pyproject.toml",
            "adapters/*/src/sirius_*/__init__.py",
            "LICENSE",
            "NOTICE",
            "adapters/*/LICENSE",
            "adapters/*/NOTICE",
            "examples/sirius-adapter-python",
            "adapters/python/src/sirius_python/_reference.py",
            "README.md",
            "assets/badge-version.svg",
        ):
            for source in ROOT.glob(pattern):
                dest = cls.root / source.relative_to(ROOT)
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source, dest)
        cls.version = check_release(cls.root)

    def drift(self, name, before, after):
        path = self.root / name
        original = path.read_text(encoding="utf-8")
        self.assertIn(before, original)
        try:
            path.write_text(original.replace(before, after, 1), encoding="utf-8")
            with self.assertRaises(ValueError) as caught:
                check_release(self.root)
            self.assertIn(name, str(caught.exception))
        finally:
            path.write_text(original, encoding="utf-8")

    def test_tag(self):
        self.assertEqual(check_release(self.root, f"v{self.version}"), self.version)
        for tag in (self.version, "v0.0.0-wrong", ""):
            with self.subTest(tag=tag), self.assertRaisesRegex(ValueError, "release tag"):
                check_release(self.root, tag)

    def test_lockfiles_and_runtime_versions(self):
        for path in (
            "go-helper/main.go",
            "adapters/typescript/package.json",
            "adapters/typescript/src/fs.ts",
            "adapters/typescript/package-lock.json",
            "adapters/csharp/pyproject.toml",
            "adapters/c/src/sirius_c/__init__.py",
            "README.md",
            "assets/badge-version.svg",
        ):
            with self.subTest(path=path):
                self.drift(path, self.version, "0.0.0")
        self.drift(
            "Cargo.lock",
            f'name = "sirius-cli"\nversion = "{self.version}"',
            'name = "sirius-cli"\nversion = "0.0.0"',
        )
        self.drift(
            "Cargo.toml", f'sirius-core = {{ version = "{self.version}"', 'sirius-core = { version = "0.0.0"'
        )

    def test_companion_pins(self):
        for lang, dep in (("c", "cpp"), ("cpp", "python"), ("csharp", "python")):
            with self.subTest(lang=lang):
                self.drift(f"adapters/{lang}/pyproject.toml", f"sirius-{dep}==", f"sirius-{dep}>=")

    def test_canonical_copies(self):
        for copy in (
            "adapters/c/NOTICE",
            "adapters/typescript/LICENSE",
            "adapters/python/src/sirius_python/_reference.py",
        ):
            with self.subTest(copy=copy):
                self.drift(copy, "\n", "\n\n")


if __name__ == "__main__":
    unittest.main()
