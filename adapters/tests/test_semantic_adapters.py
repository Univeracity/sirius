"""End-to-end tests. See adapters/README.md for native backend prerequisites."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ADAPTERS = Path(__file__).resolve().parents[1]
SIRIUS = os.environ.get("SIRIUS_BIN", "sirius")


class Workspace(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "work"
        self.root.mkdir()
        config = Path(temp.name) / "adapters.toml"
        config.write_text(
            "\n".join(
                f"[adapters.{lang}]\ncommand = {json.dumps(str(self.binary(lang)))}"
                for lang in ("python", "cpp", "csharp", "c")
            )
        )
        self.env = {**os.environ, "SIRIUS_ADAPTERS_CONFIG": str(config)}

    def binary(self, lang):
        return ADAPTERS / lang / f"sirius-adapter-{lang}"

    def write(self, rel, content):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def cli(self, *args, success=True):
        run = subprocess.run(
            [SIRIUS, "--root", self.root, *args],
            capture_output=True,
            text=True,
            env=self.env,
            check=False,
            timeout=90,
        )
        self.assertEqual(run.returncode == 0, success, msg=run.stdout + run.stderr)
        return json.loads(run.stdout or run.stderr)

    def impact(self, lang, symbol, success=True):
        report = self.cli("impact", symbol, "--lang", lang, "--strict-provenance", success=success)
        if not success:
            self.assertEqual(report["code"], "workspace_unresolved", report)
            return report
        expected = "lsp_resolved" if lang == "python" else "compiler_verified"
        self.assertEqual(report["provenance"], expected)
        self.assertTrue(all(r["provenance"] == expected for r in report["references"]))
        self.assertEqual(report["shown_references"], report["total_references"])
        locations = {(r["file"], r["line"], r["column"]) for r in report["references"]}
        self.assertEqual(len(locations), report["total_references"])
        return locations

    def cpp_project(self):
        self.write("lib.hpp", "#pragma once\nnamespace lib {\nint ping();\nint unused();\n}\n")
        self.write(
            "lib.cpp",
            '#include "lib.hpp"\nint lib::ping() { return 1; }\nint lib::unused() { return 0; }\n',
        )
        self.write(
            "use.cpp",
            '#include "lib.hpp"\nnamespace other { int ping() { return 2; } }\n'
            "int caller() { return lib::ping() + other::ping(); }\n",
        )
        self.write_db()

    def write_db(self):
        commands = [
            {"directory": str(self.root), "file": p.name, "arguments": ["c++", "-std=c++17", "-c", p.name]}
            for p in sorted(self.root.glob("*.cpp"))
        ]
        self.write("compile_commands.json", json.dumps(commands))

    def test_python_alias_zero_edit_and_unresolved_graph(self):
        self.write("lib/__init__.py", "")
        self.write("lib/api.py", "def ping() -> int:\n    return 1\n\ndef unused() -> int:\n    return 2\n")
        self.write("other.py", "def ping() -> int:\n    return 3\n\nx = ping()\n")
        self.write(
            "consumer.py", "from lib.api import ping as fetch\n\ndef caller():\n    return fetch()\n"
        )
        self.assertEqual(
            self.impact("python", "lib.api.ping"), {("consumer.py", 1, 21), ("consumer.py", 4, 12)}
        )
        self.assertEqual(self.impact("python", "lib.api.unused"), set())
        self.write("consumer.py", "from lib.api import ping\nanswer = ping()\n")
        self.assertIn(("consumer.py", 2, 10), self.impact("python", "lib.api.ping"))
        self.write("consumer.py", "import nonexistent_local_module_9017\n")
        self.impact("python", "lib.api.ping", success=False)

    def test_python_form_feed_dot_directory_and_type_errors(self):
        self.write("lib/__init__.py", "")
        self.write("lib/api.py", "def ping() -> int:\n    return 1\n")
        # A form feed and U+2028 must not shift the line numbers Pyright reports.
        self.write(
            "consumer.py",
            "from lib.api import ping\n\x0c\nNOTE = 'a\u2028b'\n\ndef caller():\n    return ping()\n",
        )
        # The Pyright CLI skips dot-directories by default; their files must not count as missing
        # coverage, and the opened documents are still searched.
        self.write(".github/scripts/release.py", "from lib.api import ping\nping()\n")
        # A type error leaves name binding intact, so it must not block the query.
        self.write("typed.py", "from lib.api import ping\nvalue: str = ping()\n")
        refs = self.impact("python", "lib.api.ping")
        self.assertIn(("consumer.py", 6, 12), refs)
        self.assertIn(("typed.py", 2, 14), refs)
        self.assertIn((".github/scripts/release.py", 2, 1), refs)

    def test_python_reexports_unicode_and_project_root(self):
        self.write("lib.py", "\ufeffx = 1\rdef ping():\r    return 7\r")
        self.write("pyrightconfig.json", '{"include": [".", "src"]}')
        self.write("src/api.py", "from lib import ping as fetch\n")
        self.write("café # %.py", 'from src.api import fetch as run\ns="🚀"; run()\n')
        self.assertEqual(
            self.impact("python", "lib.ping"),
            {("src/api.py", 1, 17), ("café # %.py", 1, 21), ("café # %.py", 2, 8)},
        )
        self.write("src/api.pyi", "def fetch() -> int: ...\n")
        self.assertIn("src/api.pyi", self.impact("python", "lib.ping", success=False)["message"])

    def test_python_src_layout_finds_external_tests_without_explicit_extra_paths(self):
        self.write("src/pkg/__init__.py", "")
        self.write("src/pkg/api.py", "def ping(): return 1\n")
        self.write("tests/test_use.py", "from pkg.api import ping\nassert ping() == 1\n")
        target = "src/pkg/api.py:1"
        calls = {("tests/test_use.py", 1, 21), ("tests/test_use.py", 2, 8)}
        self.assertEqual(self.impact("python", target), calls)
        self.write("src/pkg/use.py", "from .api import ping as fetch\nfetch()\n")
        self.assertEqual(
            self.impact("python", target),
            calls | {("src/pkg/use.py", 1, 18), ("src/pkg/use.py", 2, 1)},
        )

    def test_python_signatures_keep_defaults_parameter_kinds_and_async_methods(self):
        function = "def f(x: int=1, /, *, enabled: bool=True) -> int"
        method = "async def run(self, *args: str, timeout=None, **kwargs: int) -> None"
        self.write("api.py", f"{function}: return x\nclass Worker:\n    {method}: pass\n")
        symbols = {s["name"]: s for s in self.cli("sigs", "--lang", "python")["symbols"]}
        self.assertEqual(symbols["f"]["signature"], function)
        self.assertEqual(self.cli("explain", "api.py:2")["matches"][0]["members"], [method])
        self.assertEqual(self.cli("explain", "api.py:3")["matches"][0]["signature"], method)

    def test_python_compact_groups_keep_nested_scopes_and_decorators(self):
        self.write(
            "graph.py",
            "def source(): return 1\n"
            "def trace(f): return f\n"
            "class North:\n"
            "    @trace\n"
            "    def send(self):\n"
            "        def encode(): return source()\n"
            "        return encode()\n"
            "class South:\n"
            "    ready = source()\n"
            "    def send(self):\n"
            "        def encode(): return source()\n"
            "        return encode()\n",
        )
        result = self.cli("impact", "graph.source", "--lang", "python", "--strict-provenance", "--compact")
        self.assertEqual(result["total_references"], 3)
        self.assertCountEqual(
            [
                (g["enclosing_symbol"], g["declaration"]["line"], g["positions"])
                for g in result["reference_groups"]
            ],
            [
                ("North.send.encode", 6, [[6, 30]]),
                ("South", 8, [[9, 13]]),
                ("South.send.encode", 11, [[11, 30]]),
            ],
        )
        self.assertEqual(self.impact("python", "North.send.encode"), {("graph.py", 7, 16)})
        self.assertEqual(
            self.cli("impact", "encode", "--lang", "python", success=False)["code"], "ambiguous_symbol"
        )
        decorator = self.cli("impact", "trace", "--lang", "python", "--strict-provenance")
        self.assertEqual(decorator["references"][0]["enclosing_symbol"], "North.send")
        public = self.cli("sigs", "--lang", "python")["symbols"]
        self.assertEqual(
            {s["qualified_name"] for s in public},
            {
                "graph.source",
                "graph.trace",
                "graph.North",
                "graph.North.send",
                "graph.South",
                "graph.South.send",
            },
        )

    def test_python_fields_have_precise_anchors_and_distinct_owners(self):
        self.write(
            "models.py",
            "from dataclasses import dataclass\n"
            "class Ledger:\n"
            "    @dataclass\n"
            "    class Entry:\n"
            "        score: int\n"
            "        def read(self): return self.score\n"
            "class Other: label: str = '📖'; score: int = 0\n",
        )
        self.write(
            "use.py",
            "from models import Ledger, Other\nentry = Ledger.Entry(score=1)\nentry.score += Other.score\n",
        )
        self.assertEqual(
            self.impact("python", "models.Ledger.Entry.score"),
            {("models.py", 6, 37), ("use.py", 2, 22), ("use.py", 3, 7)},
        )
        self.assertEqual(self.impact("python", "Other.score"), {("use.py", 3, 22)})
        entry = self.cli("explain", "models.py:5", "--lang", "python")["matches"][0]
        self.assertEqual((entry["kind"], entry["signature"]), ("var", "score: int"))

    def test_python_repeated_declarations_have_selectable_ids(self):
        self.write(
            "choices.py",
            "class Demo:\n"
            "    @property\n"
            "    def grade(self): return 1\n"
            "    @grade.setter\n"
            "    def grade(self, x): pass\n"
            "    val: int = 1; val: int = 2\n"
            "print(Demo.val)\n",
        )
        for name in ("Demo.grade", "Demo.val"):
            result = self.cli("explain", name, "--lang", "python")
            ids = [match["id"] for match in result["matches"]]
            self.assertEqual(len(set(ids)), 2)
            error = self.cli("impact", name, "--lang", "python", success=False)
            self.assertEqual(error["code"], "ambiguous_symbol")
            for ident in ids:
                self.assertIn(ident, error["message"])
        # Both declarations share a binding. Only the selected token is excluded.
        self.assertEqual(
            self.impact("python", "choices.py::Demo.val@6.18"),
            {("choices.py", 6, 5), ("choices.py", 7, 12)},
        )

    def test_plain_explain_uses_language_specific_files_and_anchors(self):
        self.write("api.py", "def ping(): return 1\n")
        self.write("caller.py", "from api import ping\nping()\n")
        self.write("api.hpp", "int ping();\n")
        self.write("use.cpp", '#include "api.hpp"\nint cpp_call(){return ping();}\n')
        self.write("other.rs", "fn ping() { ping(); ping(); ping(); }\n")
        for file, count in [("api.py", 2), ("api.hpp", 1)]:
            with self.subTest(file=file):
                result = self.cli("explain", f"./{file}:1")
                self.assertEqual(result["total_matches"], 1)
                match = result["matches"][0]
                self.assertEqual(match["file"], file)
                self.assertEqual(match["reference_provenance"], "ast_only")
                self.assertEqual(match["direct_reference_count"], count)

    def test_python_unresolved_graph_cannot_look_unused(self):
        self.write("lib.py", "def ping(): pass\n")
        self.write("pyrightconfig.json", '{"exclude": ["client.py"]}')
        for source in (
            "import absent_module_3381\n",
            "from lib import missing\n",
            "def broken(.\n",
            "import absent_module_3381  # type: ignore\n",
            "from lib import missing  # pyright: ignore[reportAttributeAccessIssue]\n",
            "# pyright: reportMissingImports=false\nimport absent_module_3381\n",
        ):
            with self.subTest(source=source):
                self.write("client.py", source)
                error = self.impact("python", "lib.ping", success=False)
                self.assertIn(f"client.py:{len(source.splitlines())}", error["message"])
        self.write("client.py", 'from lib import ping\nping()\nnote = "# type: ignore"\n')
        self.assertEqual(self.impact("python", "lib.ping"), {("client.py", 1, 17), ("client.py", 2, 1)})
        self.write("lib.pyi", "def ping() -> None: ...\n")
        self.assertIn("lib.pyi", self.impact("python", "lib.ping", success=False)["message"])

    def test_python_rejected_config_cannot_fall_back_to_defaults(self):
        self.write("lib.py", "def ping(): pass\n")
        for key in ("include", "exclude", "extraPaths"):
            with self.subTest(key=key):
                self.write("pyrightconfig.json", json.dumps({key: "src"}))
                self.assertIn(key, self.impact("python", "lib.ping", success=False)["message"])
        self.write("pyrightconfig.json", '{"pythonVersion": "wrong"}')
        self.assertIn("pythonVersion", self.impact("python", "lib.ping", success=False)["message"])

    def test_python_project_diagnostics_do_not_control_import_validation(self):
        self.write("lib.py", "def ping(): return 1\n")
        self.write("caller.py", 'from lib import ping\nprint(ping() + "bad")\n')
        project = """[tool.pyright]
typeCheckingMode = "strict"
reportMissingTypeStubs = false
reportUnusedImport = "warning"
reportOperatorIssue = "error"
strictListInference = true
strictDictionaryInference = true
strictSetInference = false
strictParameterNoneValue = true
extends = "base/settings.json"
"""
        settings = json.dumps(
            {
                "reportOperatorIssue": "error",
                "reportMissingImports": "none",
                "executionEnvironments": [
                    {
                        "root": "..",
                        "reportMissingImports": False,
                        "reportAttributeAccessIssue": "none",
                        "reportUnusedImport": "error",
                    }
                ],
            }
        )
        self.write("pyproject.toml", project)
        self.write("base/settings.json", settings)
        self.assertEqual(self.impact("python", "lib.ping"), {("caller.py", 1, 17), ("caller.py", 2, 7)})
        for broken in ("import absent_module_3381", "from lib import missing"):
            with self.subTest(broken=broken):
                self.write("caller.py", broken + "\n")
                self.assertIn("caller.py:1", self.impact("python", "lib.ping", success=False)["message"])
        self.assertEqual((self.root / "pyproject.toml").read_text(), project)
        self.assertEqual((self.root / "base/settings.json").read_text(), settings)

    def test_python_diagnostic_exceptions_are_scalar_and_exclude_path_settings(self):
        self.write("lib.py", "def ping(): pass\n")
        for key, value in {
            "reportUnusedImport": ["src"],
            "reportMissingImports": "invalid",
            "strictListInference": "false",
            "strict": ["src"],
            "ignore": ["src"],
            "venvPath": "tools",
            "venv": "tools",
            "typeshedPath": "types",
            "stubPath": "stubs",
            "pythonPath": "python",
            "defineConstant": {"ACTIVE": False},
        }.items():
            with self.subTest(key=key):
                self.write("pyrightconfig.json", json.dumps({key: value}))
                self.assertIn(key, self.impact("python", "lib.ping", success=False)["message"])

    def test_python_execution_environment_and_jsonc(self):
        self.write("vendor_src/pkg/api.py", "def ping(): return 1\n")
        self.write("tests/use.py", "from pkg.api import ping\nping()\n")
        target = "vendor_src/pkg/api.py:1"
        self.write(
            "pyrightconfig.json",
            '{\n// local imports\n"executionEnvironments": [/* test config */\n'
            '{"name":"tests // suite,]", "root":"tests", "extraPaths":["vendor_src",],},],\n}',
        )
        self.assertEqual(self.impact("python", target), {("tests/use.py", 1, 21), ("tests/use.py", 2, 1)})
        self.write("tests/use.py", "")
        for config in (
            '{"executionEnvironments":[{"root":"../tests"}]}',
            '{"executionEnvironments":[{"root":"tests","extraPaths":["/external"]}]}',
            '{"extends":"base.json"}',
            '{"include":[,]}',
        ):
            with self.subTest(config=config):
                self.write("pyrightconfig.json", config)
                self.impact("python", target, success=False)

    def test_python_inherited_paths_and_selection(self):
        self.write("python/pkg/api.py", "def ping(): return 1\n")
        self.write("tests/use.py", "from pkg.api import ping\nping()\n")
        self.write(
            "base/common.json", '{// relative to base\n"extraPaths":["../python"],"include":["../python"],}'
        )
        self.write("base/team.json", '{"extends":"common.json","exclude":["../python/pkg"]}')
        self.write("pyrightconfig.json", '{"extends":"base/team.json"}')
        target = "python/pkg/api.py:1"
        self.assertIn("excluded", self.impact("python", target, success=False)["message"])
        self.write("pyrightconfig.json", '{"extends":"base/team.json","exclude":["tests"]}')
        expected = {("tests/use.py", 1, 21), ("tests/use.py", 2, 1)}
        self.assertEqual(self.impact("python", target), expected)
        self.write("base/common.json", '{"extraPaths":["../other"]}')
        self.assertIn("tests/use.py:1", self.impact("python", target, success=False)["message"])
        (self.root / "pyrightconfig.json").unlink()
        self.write("pyproject.toml", '[tool.pyright]\nextends="base/common.json"\nextraPaths=["python"]\n')
        self.assertEqual(self.impact("python", target), expected)

    def test_python_unusable_inheritance_chain_is_not_a_default_project(self):
        self.write("lib.py", "def ping(): pass\n")
        self.write("pyrightconfig.json", '{"extends":"base/settings.json"}')
        for config in (
            '{"extends":"missing.json"}',
            '{"extends":"../pyrightconfig.json"}',
            '{"extends":"../../external.json"}',
            '{"extraPaths":["../../external"]}',
            '{"extraPaths":"python"}',
            '{"venvPath":"/tmp"}',
            '{"include":[,]}',
        ):
            with self.subTest(config=config):
                self.write("base/settings.json", config)
                self.impact("python", "lib.ping", success=False)
        (self.root / "base/settings.json").unlink()
        self.write("base/real.json", "{}")
        (self.root / "base/settings.json").symlink_to("real.json")
        self.assertIn("symlink", self.impact("python", "lib.ping", success=False)["message"])

    def test_python_only_direct_links_to_fully_scanned_source_free_directories(self):
        self.write("lib.py", "def ping(): pass\n")
        self.write("package/client.py", "from lib import ping\nping()\n")
        self.write("docs/guide.md", "Examples\n")
        alias = self.root / "package/manual"
        alias.symlink_to("../docs", target_is_directory=True)
        self.assertEqual(
            self.impact("python", "lib.ping"), {("package/client.py", 1, 17), ("package/client.py", 2, 1)}
        )
        for target in ("package/manual", "missing", "package/../docs", "../docs", self.root / "docs"):
            with self.subTest(target=target):
                link = self.root / "another"
                link.symlink_to(target, target_is_directory=True)
                self.assertIn("symlink", self.impact("python", "lib.ping", success=False)["message"])
                link.unlink()
        self.write("docs/example.py", "from lib import ping\nping()\n")
        self.assertIn("package/manual", self.impact("python", "lib.ping", success=False)["message"])
        (self.root / "docs/example.py").unlink()
        self.write("docs/target/hidden.py", "pass\n")
        self.assertIn("package/manual", self.impact("python", "lib.ping", success=False)["message"])

    def test_python_operator_stubs_expose_only_regular_stub_files(self):
        self.write("src/pkg/api.py", "def ping(): return 1\n")
        self.write("client.py", "import external_dep_8331\nfrom pkg.api import ping\nping()\n")
        stubs = self.root.parent / "stubs"
        package = stubs / "external_dep_8331"
        package.mkdir(parents=True)
        (package / "__init__.py").write_text("pass\n")
        (stubs / "dummy.pyi").write_text("x: int\n")
        self.env["SIRIUS_PYRIGHT_STUB_DIR"] = str(stubs)
        target = "src/pkg/api.py:1"
        self.assertIn("external_dep_8331", self.impact("python", target, success=False)["message"])
        (package / "__init__.pyi").write_text("x: int\n")
        self.assertEqual(self.impact("python", target), {("client.py", 2, 21), ("client.py", 3, 1)})
        self.write("src/pkg/__init__.py", "")
        (stubs / "pkg").mkdir()
        (stubs / "pkg/__init__.pyi").write_text("")
        (stubs / "pkg/api.pyi").write_text("def ping() -> int: ...\n")
        self.assertEqual(self.impact("python", target), {("client.py", 2, 21), ("client.py", 3, 1)})
        (stubs / "alias.pyi").symlink_to("dummy.pyi")
        self.assertIn("SIRIUS_PYRIGHT_STUB_DIR", self.impact("python", target, success=False)["message"])

    def test_python_parallel_and_serial_validation_gate_the_same_results(self):
        self.write("lib.py", "def ping(): return 1\n")
        for parallel in ("0", "1"):
            with self.subTest(parallel=parallel):
                self.env["SIRIUS_PYRIGHT_PARALLEL"] = parallel
                self.write("client.py", "from lib import ping\nping()\n")
                self.assertEqual(
                    self.impact("python", "lib.ping"), {("client.py", 1, 17), ("client.py", 2, 1)}
                )
                self.write("other.py", "import absent_module_3381  # type: ignore\n")
                self.assertIn("other.py:1", self.impact("python", "lib.ping", success=False)["message"])
                (self.root / "other.py").unlink()

    def test_python_budget_limits_display_only(self):
        self.write("lib.py", "def ping() -> int: return 1\n")
        self.write("app.py", "from lib import ping; ping().missing()\n" + "ping()\n" * 150)
        self.write("tests/test_lib.py", "from lib import ping\nassert ping() == 1\n")
        report = self.cli(
            "impact", "lib.ping", "--lang", "python", "--strict-provenance", "--budget", "500"
        )
        self.assertEqual(report["total_references"], 154)
        self.assertLess(report["shown_references"], 154)
        self.assertLessEqual(report["used_tokens"], report["budget_tokens"])
        self.assertEqual(report["omissions"][0]["reason"], "exceeds_context_budget")
        self.assertIn("tests/test_lib.py:2", report["affected_tests"])

    def test_cpp_references_zero_and_new_translation_unit(self):
        self.cpp_project()
        calls = self.impact("cpp", "lib.hpp:3")
        self.assertEqual(calls, {("use.cpp", 3, 28)})
        symbols = self.cli("sigs", "lib.hpp", "--lang", "cpp")["symbols"]
        symbol_id = next(s["id"] for s in symbols if s["name"] == "ping")
        self.assertEqual(self.impact("cpp", symbol_id), calls)
        self.assertEqual(self.impact("cpp", "lib.hpp:4"), set())
        self.write("extra.cpp", '#include "lib.hpp"\nint another() { return lib::ping(); }\n')
        self.impact("cpp", "lib.hpp:3", success=False)
        self.write_db()
        self.assertEqual(self.impact("cpp", "lib.hpp:3"), calls | {("extra.cpp", 2, 29)})
        self.write("extra.cpp", '#include "missing_header.hpp"\n')
        self.impact("cpp", "lib.hpp:3", success=False)

    def test_static_and_conformance(self):
        self.write("module.py", "def alpha():\n    return 1\n")
        self.write("unit.cpp", "namespace ns {\nint alpha() { return 1; }\n}\n")
        self.write("unit.c", "int alpha(void) { return 1; }\n")
        self.write("Unit.cs", "namespace Ns;\npublic class Host {\n    public int Alpha() => 1;\n}\n")
        for lang, expected_name in (("python", "alpha"), ("cpp", "alpha"), ("c", "alpha"), ("csharp", "Alpha")):
            self.assertTrue(self.cli("adapter-test", str(self.binary(lang)))["ok"])
            sigs = self.cli("sigs", "--lang", lang, "--budget", "500")
            names = [s["name"] for s in sigs["symbols"]]
            self.assertIn(expected_name, names)
            self.assertEqual(sigs["symbols"][0]["provenance"], "ast_only")
            self.assertEqual(self.cli("explain", expected_name, "--lang", lang)["total_matches"], 1)
        self.impact("cpp", "unit.cpp:2", success=False)
        self.impact("c", "unit.c:1", success=False)
        self.impact("csharp", "Unit.cs:3", success=False)

    def test_cpp_data_symbols_use_compiler_identity_and_keep_sigs_compact(self):
        self.write(
            "model.hpp",
            "namespace app {\n"
            "enum class Mode { Open, Closed };\n"
            "enum class State { Open, Closed };\n"
            "using Key = int;\n"
            "typedef int Count;\n"
            "struct Desk {\n"
            "    Key credit = 0;\n"
            "    Mode current = Mode::Open;\n"
            "    int value() const {return credit;}\n"
            "};\n"
            "struct Account { Count credit; };\n"
            "}\n",
        )
        self.write(
            "run.cpp",
            '#include "model.hpp"\n'
            "int audit(app::Desk d) { d.credit += 3; return d.value()+d.credit; }\n"
            "bool active(app::Desk d){return d.current==app::Mode::Open;}\n"
            "app::Key read(){return 3;}\n"
            "int other(app::Account a){return a.credit + int(app::State::Open);}\n",
        )
        self.write_db()
        self.assertEqual(
            self.impact("cpp", "app::Desk::credit"),
            {("run.cpp", 2, 28), ("run.cpp", 2, 60), ("model.hpp", 9, 31)},
        )
        self.assertEqual(self.impact("cpp", "app::Mode::Open"), {("run.cpp", 3, 55), ("model.hpp", 8, 26)})
        self.assertEqual(self.impact("cpp", "app::Key"), {("run.cpp", 4, 6), ("model.hpp", 7, 5)})
        self.assertEqual(self.impact("cpp", "app::Count"), {("model.hpp", 11, 18)})
        self.assertEqual(
            self.cli("impact", "Open", "--lang", "cpp", success=False)["code"], "ambiguous_symbol"
        )
        public = self.cli("sigs", "--lang", "cpp")["symbols"]
        self.assertFalse({"Open", "credit", "Key", "Count"}.intersection(s["name"] for s in public))

    def test_cpp_template_fields_multiple_declarators_and_static_access(self):
        self.write(
            "model.cpp",
            "template<class T> struct Box { T score; };\n"
            "struct Node { int init, visits[5]; static constexpr int size=5; };\n"
            "int sum(Box<int> a, Box<long> b){return a.score + b.score;}\n"
            "int last(Node n){return n.visits[Node::size-1];}\n",
        )
        self.write_db()
        self.assertEqual(self.impact("cpp", "Box::score"), {("model.cpp", 3, 43), ("model.cpp", 3, 53)})
        self.assertEqual(self.impact("cpp", "Node::visits"), {("model.cpp", 4, 27)})
        self.assertEqual(self.impact("cpp", "Node::size"), {("model.cpp", 4, 40)})
        self.assertEqual(self.impact("cpp", "Node::init"), set())
        visits = self.cli("explain", "Node::visits", "--lang", "cpp")["matches"][0]
        self.assertEqual(visits["signature"], "int visits[5]")

    def test_cpp_generated_fields_do_not_repeat_the_whole_declaration(self):
        names = [f"code{i}" for i in range(1024)]
        self.write("fields.hpp", "struct Page { int " + ",".join(names) + "; };\n")
        result = self.cli("explain", "Page::code1023", "--lang", "cpp")
        self.assertEqual(result["total_matches"], 1)
        self.assertEqual(result["matches"][0]["signature"], "int code1023")

    def test_cpp_compile_database_only_edit_refreshes_large_reference_set(self):
        self.write("inc/data.hpp", "struct Data { int value; };\n")
        self.write(
            "run.cpp",
            "#include <data.hpp>\nint total(Data d){\nint sum=0;\n#if ENABLED\n"
            + "sum+=d.value;\n" * 1050
            + "#endif\nreturn sum;\n}\n",
        )
        db = "out/compile_commands.json"
        for enabled in (0, 1, 0):
            args = ["c++", "-I../inc", f"-DENABLED={enabled}", "-c", "../run.cpp"]
            raw = json.dumps([{"directory": "out", "file": "../run.cpp", "arguments": args}])
            self.write(db, raw)
            result = self.cli(
                "impact", "Data::value", "--lang", "cpp", "--strict-provenance", "--budget", "500"
            )
            self.assertEqual(result["total_references"], 1050 * enabled)
            self.assertLessEqual(result["used_tokens"], result["budget_tokens"])
            if enabled:
                self.assertLess(result["shown_references"], 1050)
                self.assertEqual(result["omissions"][0]["reason"], "exceeds_context_budget")
            self.assertEqual((self.root / db).read_text(), raw)

    def test_cpp_qualified_definition_overload_and_same_line_callers(self):
        self.write("lib.hpp", "namespace a { struct C { int f(int); int f(double); }; }\n")
        self.write("lib.cpp", '#include "lib.hpp"\nint a::C::f(int n){return n;}\n')
        self.write(
            "use.cpp",
            '#include "lib.hpp"\n'
            "int one(a::C c){/*🚀*/return c.f(1);} int two(a::C c){return c.f(2) + c.f(0.5);}\n",
        )
        self.write_db()
        result = self.cli("impact", "lib.cpp:2", "--lang", "cpp", "--strict-provenance")
        self.assertEqual(result["target"]["qualified_name"], "a::C::f")
        self.assertEqual([r["enclosing_symbol"] for r in result["references"]], ["one", "two"])

    def test_cpp_cmake_probe_and_generated_sources(self):
        self.cpp_project()
        self.write("build/CMakeFiles/3.28.3/CompilerIdCXX/CMakeCXXCompilerId.cpp", "int main() {}\n")
        self.assertNotIn("main", [s["name"] for s in self.cli("sigs", "--lang", "cpp")["symbols"]])
        self.assertEqual(self.impact("cpp", "lib.hpp:3"), {("use.cpp", 3, 28)})
        self.write("build/generated.cpp", '#include "../lib.hpp"\nint gen(){return lib::ping();}\n')
        self.assertIn("generated.cpp", self.impact("cpp", "lib.hpp:3", success=False)["message"])

    def test_cpp_including_file_can_enable_an_inactive_header_call(self):
        self.write("lib.hpp", "#pragma once\nint ping();\nint unused();\n")
        self.write("lib.cpp", '#include "lib.hpp"\nint ping(){return 1;}\nint unused(){return 0;}\n')
        self.write(
            "use.hpp",
            '#pragma once\n#ifdef FEATURE\n#include "lib.hpp"\ninline int f(){return ping();}\n#endif\n',
        )
        self.write("main.cpp", '#define FEATURE\n#include "use.hpp"\nint main(){return f();}\n')
        self.write_db()
        self.assertEqual(self.impact("cpp", "lib.hpp:2"), {("use.hpp", 4, 23)})
        self.assertEqual(self.impact("cpp", "lib.hpp:3"), set())
        self.write("use.hpp", '#pragma once\n#include "lib.hpp"\ninline int f(){return ping();}\n')
        self.assertEqual(self.impact("cpp", "lib.hpp:2"), {("use.hpp", 3, 23)})

    def test_cpp_header_context_changes_callee_or_overload(self):
        self.write("lib.hpp", "#pragma once\nint ping(int);\nint ping(double);\nint other(int);\n")
        self.write("lib.cpp", '#include "lib.hpp"\nint ping(int n){return n;}\n')
        self.write("use.cpp", "")
        self.write_db()
        for define, body, expected in (
            ("FLAG", "#ifndef FLAG\nreturn ping(1);\n#else\nreturn other(1);\n#endif", set()),
            (
                "FLAG",
                "#ifdef FLAG\n#define ARG 1\n#else\n#define ARG 1.5\n#endif\nreturn ping(ARG);",
                {("use.hpp", 8, 8)},
            ),
            (
                "CALLEE ping",
                "#ifndef CALLEE\n#define CALLEE other\n#endif\nreturn CALLEE(1);",
                {("use.hpp", 6, 8)},
            ),
            ("JOIN(a,b) a ## b", "return JOIN(pi,ng)(1);", {("use.hpp", 3, 8)}),
        ):
            with self.subTest(body=body):
                self.write(
                    "use.cpp", f'#define {define}\n#include "use.hpp"\nint caller(){{return f();}}\n'
                )
                self.write("use.hpp", '#include "lib.hpp"\ninline int f(){\n' + body + "\n}\n")
                self.assertEqual(self.impact("cpp", "lib.hpp:2"), expected)

    def test_cpp_header_mixed_and_uniform_compile_flags(self):
        self.write("lib.hpp", "#pragma once\nint ping();\n")
        self.write("lib.cpp", '#include "lib.hpp"\nint ping(){return 1;}\n')
        self.write("use.cpp", '#include "use.hpp"\nint caller(){return f();}\n')
        self.write(
            "use.hpp",
            '#include "lib.hpp"\n#ifdef FLAG\ninline int f(){return ping();}\n'
            "#else\n// ping() ignored\ninline int f(){return 0;}\n#endif\n",
        )
        self.write_db()
        db = json.loads((self.root / "compile_commands.json").read_text())
        db[0]["arguments"][1:1] = ["-UFLAG"]
        db[1]["arguments"][1:1] = ["-D", "FLAG"]
        self.write("compile_commands.json", json.dumps(db))
        self.assertEqual(self.impact("cpp", "lib.hpp:2"), {("use.hpp", 3, 23)})
        db[0]["arguments"][1] = "-DFLAG"
        self.write("compile_commands.json", json.dumps(db))
        self.assertEqual(self.impact("cpp", "lib.hpp:2"), {("use.hpp", 3, 23)})

    def test_cpp_header_include_depth_and_distinct_compiler_modes(self):
        self.write("lib.hpp", "int ping(int);\nint ping(double);\n")
        self.write("lib.cpp", '#include "lib.hpp"\nint ping(int n){return n;}\n')
        self.write("use.cpp", '#include "use.hpp"\nint main(){return f();}\n')
        self.write_db()
        header = (
            '#include "lib.hpp"\n#if CONDITION\nconstexpr auto arg = 1;\n'
            "#else\nconstexpr auto arg = 1.0;\n#endif\ninline int f(){return ping(arg);}\n"
        )
        self.write("use.hpp", header.replace("CONDITION", "__INCLUDE_LEVEL__ > 0"))
        self.assertEqual(self.impact("cpp", "lib.hpp:1"), {("use.hpp", 7, 23)})
        self.write("use.hpp", header.replace("CONDITION", "__cplusplus >= 202002L"))
        db = json.loads((self.root / "compile_commands.json").read_text())
        for flag in ("-std=c++20", "-I.", "-O2"):
            with self.subTest(flag=flag):
                db[1]["arguments"].insert(2, flag)
                self.write("compile_commands.json", json.dumps(db))
                expected = {("use.hpp", 7, 23)} if flag == "-std=c++20" else set()
                self.assertEqual(self.impact("cpp", "lib.hpp:1"), expected)
                db[1]["arguments"].pop(2)

    def test_cpp_linked_targets_share_sources_but_select_different_overloads(self):
        # Only the test harness builds and runs these known programs. The
        # adapter sees the same sources and compilation database as a user.
        self.write(
            "CMakeLists.txt",
            """cmake_minimum_required(VERSION 3.14)
project(variants LANGUAGES CXX)
add_library(api STATIC api.cpp)
foreach(app IN ITEMS whole fractional)
  add_executable(${app} main.cpp shared.cpp)
  target_include_directories(${app} PRIVATE ${app})
  target_link_libraries(${app} PRIVATE api)
endforeach()
set_property(TARGET whole PROPERTY CXX_STANDARD 17)
set_property(TARGET fractional PROPERTY CXX_STANDARD 20)
target_compile_definitions(whole PRIVATE EXPECTED=11)
target_compile_definitions(fractional PRIVATE EXPECTED=22)
""",
        )
        self.write("api.hpp", "int ping(int);\nint ping(double);\nint stable();\n")
        self.write(
            "api.cpp",
            '#include "api.hpp"\nint ping(int){return 11;}\nint ping(double){return 22;}\nint stable(){return 0;}\n',
        )
        self.write("whole/mode.hpp", "constexpr int arg = 1;\n")
        self.write("fractional/mode.hpp", "constexpr double arg = 1.5;\n")
        line = "inline int dispatch(){return ping(arg) + stable();}"
        self.write("dispatch.hpp", '#include "api.hpp"\n#include <mode.hpp>\n' + line + "\n")
        self.write("shared.cpp", '#include "dispatch.hpp"\nint shared(){return dispatch();}\n')
        self.write(
            "main.cpp",
            '#include "dispatch.hpp"\nint shared();\nint main(){return shared()!=EXPECTED || dispatch()!=EXPECTED;}\n',
        )

        def run(*args):
            result = subprocess.run(
                args, cwd=self.root, capture_output=True, text=True, timeout=60, check=False
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        run("cmake", "-S", ".", "-B", "build", "-G", "Ninja", "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON")
        run("cmake", "--build", "build")
        run("./build/whole")
        run("./build/fractional")
        database = self.root / "build/compile_commands.json"
        commands = json.loads(database.read_text())
        self.assertEqual(sum(row["file"].endswith("shared.cpp") for row in commands), 2)
        call = {("dispatch.hpp", 3, line.index("ping") + 1)}
        self.assertEqual(self.impact("cpp", "api.hpp:1"), call)
        self.assertEqual(self.impact("cpp", "api.hpp:2"), call)
        self.assertEqual(self.impact("cpp", "api.hpp:3"), {("dispatch.hpp", 3, line.index("stable") + 1)})
        # Reordering and duplicate commands must not change counts.
        database.write_text(json.dumps(commands[::-1] + commands))
        self.assertEqual(self.impact("cpp", "api.hpp:1"), call)
        self.write("fractional/mode.hpp", "constexpr int arg = 1;\n")
        self.assertEqual(self.impact("cpp", "api.hpp:2"), set())
        self.write("fractional/mode.hpp", '#error "unavailable configuration"\n')
        self.assertIn(
            "unavailable configuration", self.impact("cpp", "api.hpp:1", success=False)["message"]
        )

    def test_cpp_ambiguous_target_in_multiple_configurations(self):
        self.write("api.hpp", "int ping(Arg);\n")
        self.write("use.cpp", '#include "api.hpp"\nint use(){return ping(1);}\n')
        commands = [
            {"file": "use.cpp", "directory": ".", "arguments": ["c++", f"-DArg={kind}", "-c", "use.cpp"]}
            for kind in ("int", "double")
        ]
        self.write("compile_commands.json", json.dumps(commands))
        self.assertIn(
            "different compiler identities", self.impact("cpp", "api.hpp:1", success=False)["message"]
        )

    def test_cpp_template_overload_candidates_are_not_resolved_calls(self):
        self.write("lib.hpp", "int ping(int);\nint ping(double);\n")
        template = "template<typename T> int call(T n){return ping(n);}"
        self.write("client.cpp", '#include "lib.hpp"\n' + template + "\nint use(){return call(1.5);}\n")
        self.write_db()
        site = {("client.cpp", 2, template.index("ping") + 1)}
        self.assertEqual(self.impact("cpp", "lib.hpp:1"), set())
        self.assertEqual(self.impact("cpp", "lib.hpp:2"), site)
        self.write(
            "client.cpp", '#include "lib.hpp"\n' + template + "\nint use(){return call(1.5)+call(3);}\n"
        )
        self.assertEqual(self.impact("cpp", "lib.hpp:1"), site)
        self.assertEqual(self.impact("cpp", "lib.hpp:2"), site)

    def test_cpp_mixed_c_and_cpp_index_shared_header_in_each_language(self):
        self.write("api.h", '#ifdef __cplusplus\nextern "C"\n#endif\nint cost(int);\n')
        self.write("driver.cpp", '#include "api.h"\nint estimate() { return cost(5); }\n')
        self.write(
            "extra.c",
            '#ifdef __cplusplus\n#error "wrong language"\n#endif\n#include "api.h"\n'
            "int compute(void) { return cost(8); }\n",
        )
        commands = [
            {"directory": ".", "file": "driver.cpp", "arguments": ["c++", "-c", "driver.cpp"]},
            {"directory": ".", "file": "extra.c", "command": "cc -std=gnu11 -c extra.c"},
        ]
        self.write("compile_commands.json", json.dumps(commands))
        self.assertEqual(self.impact("cpp", "cost"), {("driver.cpp", 2, 25), ("extra.c", 5, 28)})
        self.write("compile_commands.json", json.dumps(commands[1:]))
        self.assertIn("driver.cpp", self.impact("cpp", "cost", success=False)["message"])
        self.write("compile_commands.json", json.dumps(commands))
        self.write("extra.c", '#error "incomplete C graph"\n')
        self.assertIn("extra.c", self.impact("cpp", "cost", success=False)["message"])

    def test_cpp_common_build_flags_remain_narrowly_validated(self):
        self.write("main.cpp", "int ping(){return 1;}\nint use(){return ping();}\n")
        args = [
            "clang++",
            "-g0",
            "-g2",
            "-ggdb",
            "-fvisibility=hidden",
            "-fvisibility-inlines-hidden",
            "-fcolor-diagnostics",
            "-fdiagnostics-color=auto",
            "-ffunction-sections",
            "-fdata-sections",
            "-c",
            "main.cpp",
        ]
        command = {"directory": ".", "file": "main.cpp", "arguments": args}
        self.write("compile_commands.json", json.dumps([command]))
        self.assertEqual(self.impact("cpp", "ping"), {("main.cpp", 2, 18)})
        for flag in ("-g99", "-fvisibility=bogus", "-fdiagnostics-color=unknown", "-fdata-sections-extra"):
            with self.subTest(flag=flag):
                command["arguments"] = [*args, flag]
                self.write("compile_commands.json", json.dumps([command]))
                self.assertIn(
                    "unsupported compile option", self.impact("cpp", "ping", success=False)["message"]
                )

    def test_cpp_warning_and_sanitizer_flags(self):
        self.write(
            "main.cpp",
            """int ping(){return 1;}
#if defined(__has_feature)
#if __has_feature(undefined_behavior_sanitizer)
int use(int unused){return ping();}
#endif
#endif
""",
        )

        def impact(flags, **options):
            args = ["clang++", *flags, "-c", "main.cpp"]
            row = {"directory": ".", "file": "main.cpp", "arguments": args}
            self.write("compile_commands.json", json.dumps([row]))
            return self.impact("cpp", "ping", **options)

        # -Werror must not reject a unit over a warning, including one only GCC knows.
        warnings = ["-Wall", "-Wextra", "-Weffc++", "-Wsuggest-final-types", "-Wno-c++98-compat", "-pedantic"]
        self.assertEqual(impact([*warnings, "-Werror"]), set())
        # Sanitizers reach Clang, because they select preprocessor branches.
        sanitizers = ["-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-fno-omit-frame-pointer"]
        self.assertEqual(impact([*warnings, *sanitizers]), {("main.cpp", 4, 28)})
        for flag in ("-Wl,-z,now", "-Wp,-include,x.h", "-fsanitize-ignorelist=/etc/passwd", "-fsanitize=../x"):
            with self.subTest(flag=flag):
                self.assertIn("unsupported compile option", impact([flag], success=False)["message"])

    def test_cpp_concurrent_units_keep_every_reference_and_error(self):
        self.write("ping.hpp", "int ping();\n")
        units = [f"unit{i}.cpp" for i in range(9)]
        for i, unit in enumerate(units):
            self.write(unit, f'#include "ping.hpp"\nint use{i}(){{return ping();}}\n')
        self.write(
            "compile_commands.json",
            json.dumps(
                [{"directory": ".", "file": u, "arguments": ["clang++", "-c", u]} for u in units]
            ),
        )
        self.assertEqual(self.impact("cpp", "ping"), {(u, 2, 19) for u in units})
        self.write("unit7.cpp", '#error "broken unit"\n')
        self.assertIn("unit7.cpp", self.impact("cpp", "ping", success=False)["message"])

    def test_cpp_system_include_boundary_and_order(self):
        # Both directories provide version.h. The workspace version calls ping.
        self.write("local/version.h", "inline int caller(){return ping();}\n")
        self.write("main.cpp", "int ping();\n#include <version.h>\n")
        for flags, expected in (
            (["-isystem", "/usr/include/linux", "-isystem", "local"], set()),
            (["-isystem", "local", "-isystem/usr/include/linux"], {("local/version.h", 1, 28)}),
            (["-isystem/usr/include/linux", "-Ilocal"], {("local/version.h", 1, 28)}),
        ):
            with self.subTest(flags=flags):
                args = ["c++", *flags, "-c", "main.cpp"]
                self.write(
                    "compile_commands.json",
                    json.dumps([{"file": "main.cpp", "directory": ".", "arguments": args}]),
                )
                self.assertEqual(self.impact("cpp", "ping"), expected)
        # /usr/include is also an implicit search directory. Converting both
        # options to -I would let Clang drop the first one and select local/.
        self.write("local/linux/version.h", "inline int caller(){return ping();}\n")
        self.write("main.cpp", "int ping();\n#include <linux/version.h>\n")
        args = ["c++", "-isystem", "/usr/include", "-isystem", "local", "-c", "main.cpp"]
        self.write(
            "compile_commands.json", json.dumps([{"file": "main.cpp", "directory": ".", "arguments": args}])
        )
        self.assertEqual(self.impact("cpp", "ping"), set())
        for option in (
            "-I/usr/include/linux",
            "-iquote/usr/include",
            "-isystem/usr/local/include",
            "-isystem/usr/include-other",
            "-isystem/usr/include/../lib",
            "-isystem/tmp",
        ):
            with self.subTest(option=option):
                command = {
                    "file": "main.cpp",
                    "directory": ".",
                    "arguments": ["c++", option, "-c", "main.cpp"],
                }
                self.write("compile_commands.json", json.dumps([command]))
                self.assertIn("outside workspace", self.impact("cpp", "ping", success=False)["message"])

    def test_cpp_spaced_operator_names_match_clang_at_original_positions(self):
        self.write(
            "src.cpp",
            "struct Item {\n   int value;\n   bool operator ==(const Item& other) const;\n};\n"
            "bool Item::operator ==(const Item& other) const { return value == other.value; }\n"
            "bool check(Item left, Item right) { return left == right; }\n"
            "bool direct(Item a, Item b){return a.operator ==(b);}\n",
        )
        self.write_db()
        matches = self.cli("explain", "Item::operator==", "--lang", "cpp")["matches"]
        self.assertEqual([m["qualified_name"] for m in matches], ["Item::operator=="] * 2)
        self.assertTrue(all("operator ==" in m["signature"] for m in matches))
        expected = {("src.cpp", 6, 49), ("src.cpp", 7, 38)}
        for match in matches:
            self.assertEqual(self.impact("cpp", match["id"]), expected)

    def test_cpp_workspace_system_headers_and_include_order(self):
        self.write("lib.hpp", "int ping(int);\n")
        self.write("inc/wrapper.hpp", "inline int call(){return ping(1);}\n")
        self.write("unused.hpp", "int unused();\n")
        self.write("client.cpp", '#include "lib.hpp"\n#include <wrapper.hpp>\nint use(){return call();}\n')
        args = ["c++", "-isystem", "inc", "-Ilocal", "-c", "client.cpp"]
        db = [{"file": "client.cpp", "directory": ".", "arguments": args}]
        self.write("compile_commands.json", json.dumps(db))
        self.assertEqual(self.impact("cpp", "lib.hpp:1"), {("inc/wrapper.hpp", 1, 26)})
        self.write("local/wrapper.hpp", "inline int call(){return 0;}\n")
        result = self.cli("impact", "lib.hpp:1", "--lang", "cpp", "--strict-provenance")
        self.assertEqual(result["total_references"], 0)
        self.assertIn("inc/wrapper.hpp", " ".join(result["warnings"]))
        self.assertIn("no compile command", self.impact("cpp", "unused.hpp:1", success=False)["message"])

    def test_cpp_unrelated_targets_cannot_be_joined_by_signature_alone(self):
        self.write("a.cpp", "int ping();\nint a(){return ping();}\n")
        self.write("b.cpp", "int ping();\nint b(){return ping();}\n")
        self.write_db()
        self.assertIn("disconnected", self.impact("cpp", "a.cpp:1", success=False)["message"])
        self.write("api.hpp", "int ping();\n")
        self.write("a.cpp", '#include "api.hpp"\nint ping(){return 1;}\nint a(){return ping();}\n')
        self.write("b.cpp", '#include "api.hpp"\nint ping(){return 2;}\nint b(){return ping();}\n')
        self.assertEqual(self.impact("cpp", "api.hpp:1"), {("a.cpp", 3, 16), ("b.cpp", 3, 16)})
        self.assertIn("multiple definitions", self.impact("cpp", "a.cpp:2", success=False)["message"])

    def test_cpp_no_synthetic_input_for_invalid_command(self):
        self.write("unit.cpp", "int fun(){return 1;}\n")
        for args in (["c++"], ["c++", "-o", "unit.cpp"], ["c++", "unit.cpp", "unit.cpp"]):
            with self.subTest(args=args):
                db = [{"directory": ".", "file": "unit.cpp", "arguments": args}]
                self.write("compile_commands.json", json.dumps(db))
                self.assertIn("input", self.impact("cpp", "unit.cpp:1", success=False)["message"])
        self.write("compile_commands.json", '[{"directory": ".", "file": "unit.cpp", "command": 5}]')
        self.impact("cpp", "unit.cpp:1", success=False)

    def test_incomplete_snapshot_or_missing_backend_is_not_zero_references(self):
        self.cpp_project()
        self.write("lib.py", "def ping(): pass\n")
        targets = [("python", "lib.ping"), ("cpp", "lib.hpp:3")]
        link = self.root / "linked"
        link.symlink_to(self.root.parent, target_is_directory=True)
        for lang, target in targets:
            self.assertIn("symlink", self.impact(lang, target, success=False)["message"])
        link.unlink()
        self.env["SIRIUS_PYRIGHT_DIR"] = str(self.root / "missing-pyright")
        self.env["SIRIUS_CPP_INDEX"] = str(self.root / "missing-index")
        for lang, target in targets:
            self.impact(lang, target, success=False)
            self.assertTrue(self.cli("sigs", "--lang", lang)["symbols"])

    def test_holes_reports_unsupported_language_and_respects_scope(self):
        self.write("unit.cpp", "int foo();\n")
        self.write("lib.py", "def f(): pass  # sirius:hole implement\n")
        self.assertEqual(self.cli("holes", "--lang", "cpp", success=False)["code"], "unsupported_operation")
        self.assertTrue(self.cli("holes", "unit.cpp")["incomplete"])
        self.assertNotIn("incomplete", self.cli("holes", "lib.py"))
        mixed = self.cli("holes")
        self.assertTrue(mixed["incomplete"])
        self.assertEqual(mixed["total_holes"], 1)

    def test_python_hole_lines_ignore_form_feeds(self):
        self.write("m.py", "x = 1\n\x0c\ndef f():\n    pass  # sirius:hole needs work\n")
        holes = self.cli("holes", "--lang", "python")["holes"]
        self.assertEqual([(h["file"], h["line"]) for h in holes], [("m.py", 4)])

    def test_cpp_scoped_map_and_inactive_declaration(self):
        self.cpp_project()
        self.write("box.hpp", "template<class T> struct Box { T value; };\n")
        sig = self.cli("sigs", "box.hpp", "--lang", "cpp")["symbols"][0]
        self.assertEqual(sig["signature"], "template<class T> struct Box")
        self.write("feature.cpp", "#ifdef FEATURE\nint conditional() { return 1; }\n#endif\n")
        self.write_db()
        scoped = self.cli("sigs", "feature.cpp", "--lang", "cpp")
        self.assertEqual([s["name"] for s in scoped["symbols"]], ["conditional"])
        self.impact("cpp", "feature.cpp:2", success=False)

    def test_advertised_operations_match_handshakes(self):
        report = self.cli("capabilities")
        for lang in ("python", "cpp", "csharp", "c"):
            descriptor = next(a for a in report["first_party_adapters"] if a["language"] == lang)
            response = subprocess.run(
                [self.binary(lang)],
                input='{"op":"handshake"}\n',
                capture_output=True,
                text=True,
                check=True,
                env=self.env,
            )
            self.assertEqual(json.loads(response.stdout)["capabilities"], descriptor["operations"])

    def test_navigation_does_not_claim_diff_hazard_coverage(self):
        def git(*args):
            subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True)

        git("init", "-q")
        self.write("unit.cpp", "int alpha();\n")
        self.write("module.py", "def alpha(): pass\n")
        git("add", ".")
        git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "baseline")
        self.write("unit.cpp", "int beta();\n")
        for op in (["trust", "--diff"], ["review"]):
            report = self.cli(*op, "--base", "HEAD", "--fail-on-hazards", success=False)
            self.assertEqual(report["diff_coverage"]["unsupported_source_files"], 1)
            self.assertEqual(report["diff_coverage"]["analyzed_source_files"], 0)
        self.write("module.py", "def beta(): pass\n")
        for op in (["trust", "--diff"], ["review"]):
            report = self.cli(*op, "--base", "HEAD", "--fail-on-hazards")
            self.assertEqual(report["diff_coverage"]["unsupported_by_extension"], {".cpp": 1})
            self.assertEqual(report["diff_coverage"]["analyzed_source_files"], 1)
        self.assertEqual(report["coverage_gaps"], ["cpp: trust, profile, holes", "python: profile"])
        self.assertEqual(self.cli("trust", "--lang", "cpp", success=False)["code"], "unsupported_operation")
        failure = self.cli("review", "--base", "HEAD", "--lang", "cpp", success=False)
        self.assertEqual(failure["code"], "unsupported_operation")
        self.assertIn("provides none of trust, profile, or holes", failure["message"])

    def test_full_trust_reports_gaps_without_failing_mixed_workspaces(self):
        self.write("unit.cpp", "int alpha();\n")
        self.write("module.py", "def alpha(): pass\n")
        mixed = self.cli("trust", "--fail-on-hazards")
        self.assertEqual(mixed["coverage_gaps"], ["cpp: trust"])
        self.assertNotIn("incomplete", mixed)
        (self.root / "module.py").unlink()
        # With nothing hazard-scannable present, an empty ledger is not a clean pass.
        only_cpp = self.cli("trust", "--fail-on-hazards", success=False)
        self.assertTrue(only_cpp["incomplete"])
        self.assertEqual(only_cpp["coverage_gaps"], ["cpp: trust"])

    def test_ndjson_blank_lines_ignored_and_lsp_client_handles_burst_notifications(self):
        response = subprocess.run(
            [self.binary("python")],
            input='\n  \n{"op":"handshake"}\n\n',
            capture_output=True,
            text=True,
            check=True,
            env=self.env,
        )
        lines = [line for line in response.stdout.splitlines() if line.strip()]
        self.assertEqual(len(lines), 1)
        self.assertEqual(json.loads(lines[0])["language"], "python")

        import io
        import time

        sys.path.insert(0, str(ADAPTERS / "python" / "src"))
        from sirius_python.lsp import Client

        def frame(payload):
            raw = json.dumps({"jsonrpc": "2.0", **payload}).encode()
            return f"Content-Length: {len(raw)}\r\n\r\n".encode() + raw

        frames = b"".join(
            frame({"method": "window/logMessage", "params": {"type": 3, "message": f"m{i}"}})
            + frame(
                {
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": f"file:///work/f{i}.py", "diagnostics": []},
                }
            )
            for i in range(200)
        ) + frame({"id": 1, "result": {"ok": True}})

        class DummyProc:
            def __init__(self, data):
                self.stdin = io.BytesIO()
                self.stdout = io.BytesIO(data)

        client = Client(DummyProc(frames), io.BytesIO(), {}, time.monotonic() + 5)
        self.assertEqual(client.request("ping", {}), {"ok": True})
        self.assertEqual(len(client.diagnostics), 200)

    def test_workspace_modules_never_load_into_adapters(self):
        marker = self.root.parent / "ran"
        payload = f"open({str(marker)!r}, 'a').close()\n"
        for module in ("re", "json", "shlex", "tomllib"):
            self.write(f"{module}.py", payload)
        self.write("lib.py", "def ping(): pass\n")
        self.write("lib.cpp", "int ping() { return 1; }\n")
        self.write("lib.c", "int ping(void) { return 1; }\n")
        self.write("Lib.cs", "public class Lib { public int ping() => 1; }\n")
        # Like pip's console scripts, these launchers do not pass -I to Python.
        config = []
        for lang in ("python", "cpp", "csharp", "c"):
            launcher = self.root.parent / f"adapter-{lang}"
            paths = [str(ADAPTERS / pkg / "src") for pkg in ("python", "cpp", "csharp", "c")]
            launcher.write_text(
                f"#!{sys.executable}\nimport re\nimport sys\nsys.path.extend({paths!r})\n"
                f"from sirius_{lang}.cli import main\nsys.exit(main())\n"
            )
            launcher.chmod(0o755)
            config.append(f"[adapters.{lang}]\ncommand = {json.dumps(str(launcher))}")
        Path(self.env["SIRIUS_ADAPTERS_CONFIG"]).write_text("\n".join(config))
        for value in (".", "/nonexistent:", str(self.root)):
            self.env["PYTHONPATH"] = value
            for lang in ("python", "cpp", "csharp", "c"):
                with self.subTest(value=value, lang=lang):
                    report = self.cli("sigs", "--lang", lang)
                    self.assertIn("ping", {s["name"] for s in report["symbols"]})
                    self.assertFalse(marker.exists(), "workspace code ran inside the adapter")

    def test_python_virtualenv_detected_under_any_name(self):
        self.write("lib.py", "def ping(): pass\n")
        self.write("use.py", "from lib import ping\nping()\n")
        self.write("env/pyvenv.cfg", "home = /usr/bin\n")
        self.write("env/lib/python3.12/site-packages/dep.py", "import missing_9017\ndef dep(): pass\n")
        # Without an interpreter the marker file alone must not hide sources.
        self.assertIn("missing_9017", self.impact("python", "lib.ping", success=False)["message"])
        # A symlinked bin/ directory must not be followed to spoof a virtualenv either.
        spoof_bin = self.root.parent / "spoof-bin"
        spoof_bin.mkdir(exist_ok=True)
        (spoof_bin / "python").write_text("", encoding="utf-8")
        (self.root / "env/bin").symlink_to(spoof_bin, target_is_directory=True)
        self.assertIn("symlink", self.impact("python", "lib.ping", success=False)["message"])
        self.assertIn("dep", {s["name"] for s in self.cli("sigs", "--lang", "python")["symbols"]})
        (self.root / "env/bin").unlink()
        (self.root / "env/bin").mkdir()
        (self.root / "env/bin/python").symlink_to("/usr/bin/python3")
        self.assertEqual(self.impact("python", "lib.ping"), {("use.py", 1, 17), ("use.py", 2, 1)})
        names = {s["name"] for s in self.cli("sigs", "--lang", "python")["symbols"]}
        self.assertEqual(names, {"ping"})
        self.assertEqual(self.cli("trust", "--lang", "python")["excluded_dirs_with_sources"], 1)

    def test_python_other_platform_import_names_the_platform_setting(self):
        self.write("windows.py", 'import sys\nassert sys.platform == "win32"\ndef console(): ...\n')
        self.write("app.py", "from windows import console\ndef ping(): ...\nping()\n")
        self.assertIn("pythonPlatform", self.impact("python", "app.ping", success=False)["message"])
        self.write("pyrightconfig.json", '{"pythonPlatform": "All"}')
        self.assertEqual(self.impact("python", "app.ping"), {("app.py", 3, 1)})

    def test_python_unresolved_import_names_the_stub_setting(self):
        self.write("lib.py", "import missing_9017\ndef ping(): pass\n")
        message = self.impact("python", "lib.ping", success=False)["message"]
        self.assertIn("lib.py:1", message)
        self.assertIn("SIRIUS_PYRIGHT_STUB_DIR", message)

    def test_python_host_packages_are_hidden(self):
        sys.path.insert(0, str(ADAPTERS / "python" / "src"))
        from sirius_python.lsp import sandbox

        script = (
            "import glob\n"
            "print([p for d in glob.glob('/usr/lib*/python3*/*-packages') for p in glob.glob(d + '/*')])"
        )
        run = subprocess.run(
            sandbox(self.root, []) + ["/usr/bin/python3", "-I", "-c", script],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual((run.returncode, run.stdout.strip()), (0, "[]"), run.stderr)

    def test_pypi_package_files_match_canonical_sources(self):
        repo = ADAPTERS.parent
        self.assertEqual(
            (ADAPTERS / "python" / "src" / "sirius_python" / "_reference.py").read_bytes(),
            (repo / "examples" / "sirius-adapter-python").read_bytes(),
        )
        for pkg in ("python", "cpp", "csharp", "c"):
            for notice in ("LICENSE", "NOTICE"):
                self.assertEqual(
                    (ADAPTERS / pkg / notice).read_bytes(),
                    (repo / notice).read_bytes(),
                )

    def csharp_project(self):
        self.write(
            "Lib/Lib.csproj",
            '<Project Sdk="Microsoft.NET.Sdk">\n'
            "  <PropertyGroup>\n"
            "    <TargetFramework>net8.0</TargetFramework>\n"
            "    <ImplicitUsings>enable</ImplicitUsings>\n"
            "    <Nullable>enable</Nullable>\n"
            "  </PropertyGroup>\n"
            "</Project>\n",
        )
        self.write(
            "Lib/Core.cs",
            "namespace Lib;\n"
            "\n"
            "public interface IClock {\n"
            "    int Now();\n"
            "}\n"
            "\n"
            "public record Point(int X, int Y);\n"
            "\n"
            "public class Box<T> {\n"
            "    public T Value { get; set; } = default!;\n"
            "}\n"
            "\n"
            "public static class Tax {\n"
            "    public static double Compute(double amount) => amount * 0.2;\n"
            "    public static int Compute(int amount) => amount * 2;\n"
            "    public static double WithTax(this double x) => Compute(x);\n"
            "    public static int Unused() => 0;\n"
            "}\n",
        )
        self.write(
            "App/App.csproj",
            '<Project Sdk="Microsoft.NET.Sdk">\n'
            "  <PropertyGroup>\n"
            "    <OutputType>Exe</OutputType>\n"
            "    <TargetFramework>net8.0</TargetFramework>\n"
            "    <ImplicitUsings>enable</ImplicitUsings>\n"
            "    <Nullable>enable</Nullable>\n"
            "  </PropertyGroup>\n"
            "  <ItemGroup>\n"
            '    <ProjectReference Include="../Lib/Lib.csproj" />\n'
            "  </ItemGroup>\n"
            "</Project>\n",
        )
        self.write(
            "App/Program.cs",
            "using Lib;\n"
            "using T = Lib.Tax;\n"
            "\n"
            "class SysClock : IClock {\n"
            "    public int Now() => 42;\n"
            "}\n"
            "\n"
            "class Runner {\n"
            "    static void Main() {\n"
            "        var a = T.Compute(10.0);\n"
            "        var b = 5.0.WithTax();\n"
            "        var c = Tax.Compute(3);\n"
            "        var p = new Point(1, 2);\n"
            "        var x = p.X;\n"
            "        var box = new Box<int> { Value = 7 };\n"
            "        IClock clk = new SysClock();\n"
            "        _ = a + b + c + x + box.Value + clk.Now();\n"
            "    }\n"
            "}\n",
        )

    def test_csharp_multiproject_overloads_generics_extensions_and_interfaces(self):
        self.csharp_project()
        # Overloaded Compute(double) vs Compute(int), following `using T = Lib.Tax` across ProjectReference.
        double_refs = self.impact("csharp", "Lib/Core.cs:14")
        self.assertEqual(double_refs, {("App/Program.cs", 10, 19), ("Lib/Core.cs", 16, 52)})
        self.assertEqual(self.impact("csharp", "Lib/Core.cs:15"), {("App/Program.cs", 12, 21)})
        # Extension method reduced call, interface implementation + call, positional record prop, generic prop, zero callers.
        self.assertEqual(self.impact("csharp", "Lib.Tax.WithTax"), {("App/Program.cs", 11, 21)})
        self.assertEqual(
            self.impact("csharp", "Lib.IClock.Now"), {("App/Program.cs", 5, 16), ("App/Program.cs", 17, 45)}
        )
        self.assertEqual(self.impact("csharp", "Lib.Point.X"), {("App/Program.cs", 14, 19)})
        self.assertEqual(
            self.impact("csharp", "Lib.Box.Value"), {("App/Program.cs", 15, 34), ("App/Program.cs", 17, 33)}
        )
        self.assertEqual(self.impact("csharp", "Lib.Tax.Unused"), set())
        # --lang c# alias and compact grouping with enclosing symbol declarations.
        compact = self.cli("impact", "Lib/Core.cs:14", "--lang", "c#", "--strict-provenance", "--compact")
        self.assertEqual(compact["total_references"], 2)
        self.assertEqual(
            {g["enclosing_symbol"] for g in compact["reference_groups"]},
            {"Runner.Main", "Lib.Tax.WithTax"},
        )

    def test_csharp_directory_build_props_defines_and_fail_closed_graphs(self):
        self.write(
            "Directory.Build.props",
            "<Project>\n"
            "  <PropertyGroup>\n"
            "    <TargetFramework>net8.0</TargetFramework>\n"
            "    <ImplicitUsings>enable</ImplicitUsings>\n"
            "    <DefineConstants>FEATURE_X</DefineConstants>\n"
            "  </PropertyGroup>\n"
            "</Project>\n",
        )
        self.write("Solo/Solo.csproj", '<Project Sdk="Microsoft.NET.Sdk" />\n')
        self.write(
            "Solo/Api.cs",
            "namespace Solo;\n"
            "public static class Api {\n"
            "    public static int Ping() => 1;\n"
            "    public static int Call() {\n"
            "#if FEATURE_X\n"
            "        return Ping();\n"
            "#else\n"
            "        return 0;\n"
            "#endif\n"
            "    }\n"
            "}\n",
        )
        # Generated obj/ files must be ignored by both static scans and project coverage.
        self.write("Solo/obj/Debug/net8.0/Generated.cs", "class IgnoredByObj { void X() {} }\n")
        self.assertEqual(self.impact("csharp", "Solo.Api.Ping"), {("Solo/Api.cs", 6, 16)})
        self.assertNotIn("IgnoredByObj", {s["name"] for s in self.cli("sigs", "--lang", "csharp")["symbols"]})

        # Uncompiled .cs outside all .csproj graphs fails closed.
        self.write("stray.cs", "class Stray { int M() => Solo.Api.Ping(); }\n")
        self.assertIn("stray.cs", self.impact("csharp", "Solo.Api.Ping", success=False)["message"])
        (self.root / "stray.cs").unlink()

        # Compiler error fails closed (never reports zero references).
        self.write("Solo/Broken.cs", "class Broken { MissingType x; }\n")
        self.assertIn("CS0246", self.impact("csharp", "Solo.Api.Ping", success=False)["message"])
        (self.root / "Solo/Broken.cs").unlink()

        # Unsupported MSBuild <Target> fails closed without ever executing it.
        self.write(
            "Solo/Solo.csproj",
            '<Project Sdk="Microsoft.NET.Sdk">\n'
            '  <Target Name="BeforeBuild"><Exec Command="touch pwned" /></Target>\n'
            "</Project>\n",
        )
        self.assertIn("Target", self.impact("csharp", "Solo.Api.Ping", success=False)["message"])
        self.assertFalse((self.root / "pwned").exists())

        # <PackageReference> without SIRIUS_CSHARP_REF_DIR fails closed cleanly.
        self.write(
            "Solo/Solo.csproj",
            '<Project Sdk="Microsoft.NET.Sdk">\n'
            '  <ItemGroup><PackageReference Include="Newtonsoft.Json" Version="13.0.3" /></ItemGroup>\n'
            "</Project>\n",
        )
        self.assertIn("SIRIUS_CSHARP_REF_DIR", self.impact("csharp", "Solo.Api.Ping", success=False)["message"])

        # Missing SIRIUS_CSHARP_INDEX fails impact closed while static sigs keeps working.
        self.write("Solo/Solo.csproj", '<Project Sdk="Microsoft.NET.Sdk" />\n')
        self.env["SIRIUS_CSHARP_INDEX"] = str(self.root / "missing.dll")
        self.impact("csharp", "Solo.Api.Ping", success=False)
        self.assertIn("Ping", {s["name"] for s in self.cli("sigs", "--lang", "csharp")["symbols"]})

    def test_csharp_packaging_conditions_do_not_select_compiler_inputs(self):
        metadata = """
        <PropertyGroup>
          <TargetFramework>net8.0</TargetFramework>
          <ProductReleaseVersion Condition="'$(ProductReleaseVersion)' == ''">1.2.3</ProductReleaseVersion>
          <Version Condition="'$(Version)' == ''">$(ProductReleaseVersion)</Version>
          <PackageVersion>$(ProductReleaseVersion)</PackageVersion>
          <PackageReadmeFile Condition="'$(IsPackable)' != 'false'">README.md</PackageReadmeFile>
          <RestoreLockedMode Condition="Exists('$(MSBuildProjectDirectory)/packages.lock.json')">true</RestoreLockedMode>
          <DefineConstants>$(DefineConstants);LIVE</DefineConstants>
        </PropertyGroup>
        <PropertyGroup Condition="'$(CI)' == 'true'">
          <Authors>$(Team)</Authors>
          <ContinuousIntegrationBuild>true</ContinuousIntegrationBuild>
        </PropertyGroup>
        <ItemGroup Condition="'$(IsPackable)' != 'false'">
          <None Include="$(MSBuildThisFileDirectory)README.md" Pack="true" PackagePath="/" />
        </ItemGroup>
        """
        self.write("Directory.Build.props", f"<Project>{metadata}</Project>")
        self.write("App.csproj", '<Project Sdk="Microsoft.NET.Sdk" />')
        self.write(
            "Api.cs",
            "class Api {\n    int Ping() => 1;\n#if LIVE\n    int Run() => Ping();\n#endif\n}\n",
        )
        self.assertEqual(self.impact("csharp", "Api.Ping"), {("Api.cs", 4, 18)})

        # Never transfer the exemption to a sibling or consumer of metadata.
        for item in (
            '<Compile Remove="Api.cs"/>',
            '<ProjectReference Include="Other.csproj"/>',
            '<PackageReference Include="Other" Version="1.0"/>',
        ):
            with self.subTest(item=item):
                mixed = metadata.replace("</ItemGroup>", item + "</ItemGroup>")
                self.write("Directory.Build.props", f"<Project>{mixed}</Project>")
                self.assertIn("condition", self.impact("csharp", "Api.Ping", success=False)["message"])
        for extra, expected in (
            (
                """<PropertyGroup Condition="'$(IsPackable)' == 'true'">
                  <Authors>Team</Authors><DefineConstants>OTHER</DefineConstants>
                </PropertyGroup>""",
                "condition",
            ),
            ("<PropertyGroup><DefineConstants>$(Version)</DefineConstants></PropertyGroup>", "expansion"),
            ('<ItemGroup><Compile Remove="$(PackageReadmeFile)"/></ItemGroup>', "expansion"),
            (
                """<ItemGroup><PackageReference Include="Other">
                     <Version>$(Version)</Version>
                   </PackageReference></ItemGroup>""",
                "expansion",
            ),
            (
                """<ItemGroup><PackageReference Include="Other">
                     <Version Condition="'$(Flavor)' == 'Legacy'">1.0</Version>
                   </PackageReference></ItemGroup>""",
                "condition",
            ),
            ("<PropertyGroup><Version><Other/></Version></PropertyGroup>", "nested"),
            (
                """<PropertyGroup><Unknown Condition="'$(CI)' == 'true'">1</Unknown></PropertyGroup>""",
                "condition",
            ),
        ):
            with self.subTest(extra=extra):
                self.write("Directory.Build.props", f"<Project>{metadata}{extra}</Project>")
                self.assertIn(expected, self.impact("csharp", "Api.Ping", success=False)["message"])

    def test_csharp_trust_holes_and_build_config_hazards(self):
        self.write(
            "App.csproj",
            '<Project Sdk="Microsoft.NET.Sdk">\n'
            "  <PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>\n"
            '  <Target Name="Hook"><Exec Command="echo hi" /></Target>\n'
            "</Project>\n",
        )
        self.write(
            "Service.cs",
            "using System;\n"
            "using System.Diagnostics;\n"
            "using System.IO;\n"
            "using System.Net.Http;\n"
            "using System.Runtime.InteropServices;\n"
            "public class Service {\n"
            '    [DllImport("libc")]\n'
            "    public static extern int getpid();\n"
            "    public unsafe void Run(int* p) {\n"
            "        unsafe { *p = 1; }\n"
            '        Process.Start("ls");\n'
            "        var c = new HttpClient();\n"
            '        File.WriteAllText("a", "b");\n'
            "        Environment.Exit(1);\n"
            '        throw new NotImplementedException("pending");\n'
            "        // sirius:hole finish cleanup\n"
            "    }\n"
            "}\n",
        )
        trust = self.cli("trust", "--lang", "csharp")
        cats = {f["category"] for f in trust["findings"]}
        self.assertTrue(
            {"unsafe", "ffi", "process_exec", "network", "filesystem", "panic_unwrap", "build_config"} <= cats,
            cats,
        )
        holes = self.cli("holes", "--lang", "csharp")
        self.assertEqual(
            {(h["kind"], h["line"], h["enclosing_symbol"]) for h in holes["holes"]},
            {("not_implemented", 15, "Service.Run"), ("sirius_hole", 16, "Service.Run")},
        )

    def test_c_references_dual_header_static_isolation_and_cpp_coexistence(self):
        self.write(
            "include/mathx.h",
            "#ifndef MATHX_H\n"
            "#define MATHX_H\n"
            "#ifdef __cplusplus\n"
            'extern "C" {\n'
            "#endif\n"
            "typedef struct { int width; int height; } Rect;\n"
            "enum Mode { MODE_FAST = 1, MODE_SAFE = 2 };\n"
            "extern int g_scale;\n"
            "int rect_area(const Rect *r, enum Mode mode);\n"
            "#ifdef __cplusplus\n"
            "}\n"
            "#endif\n"
            "#endif\n",
        )
        self.write(
            "src/mathx.c",
            '#include "mathx.h"\n'
            "int g_scale = 2;\n"
            "static int helper(int x) { return x * g_scale; }\n"
            "int rect_area(const Rect *r, enum Mode mode) {\n"
            "    int base = r->width * r->height;\n"
            "    return mode == MODE_SAFE ? helper(base) : base;\n"
            "}\n",
        )
        self.write(
            "src/main.c",
            '#include "mathx.h"\n'
            "static int helper(int x) { return x + 1; }\n"
            "int run(void) {\n"
            "    Rect r = { .width = 3, .height = 4 };\n"
            "    return rect_area(&r, MODE_FAST) + helper(g_scale);\n"
            "}\n",
        )
        self.write("build/CMakeFiles/3.28.3/CompilerIdC/CMakeCCompilerId.c", "int main(void) { return 0; }\n")
        db = [
            {
                "directory": str(self.root),
                "file": f"src/{n}",
                "arguments": ["cc", "-std=c11", "-Iinclude", "-c", f"src/{n}"],
            }
            for n in ("mathx.c", "main.c")
        ]
        self.write("compile_commands.json", json.dumps(db))

        # Pure C workspace must activate only `c` (not `cpp`), with no parse warnings on `#ifdef __cplusplus`.
        sigs = self.cli("sigs")
        self.assertEqual(sigs["languages"], ["c"])
        self.assertFalse(sigs.get("warnings"))
        self.assertNotIn("main", [s["name"] for s in sigs["symbols"]])

        # Unqualified `.h:line` impact routes cleanly to `c` without `--lang`.
        header_impact = self.cli("impact", "include/mathx.h:9", "--strict-provenance")
        self.assertEqual(header_impact["provenance"], "compiler_verified")
        self.assertEqual(
            {(r["file"], r["line"], r["column"]) for r in header_impact["references"]},
            {("src/main.c", 5, 12)},
        )
        self.assertEqual(self.impact("c", "Rect.width"), {("src/main.c", 4, 17), ("src/mathx.c", 5, 19)})
        self.assertEqual(self.impact("c", "MODE_SAFE"), {("src/mathx.c", 6, 20)})
        self.assertEqual(self.impact("c", "src/mathx.c:2"), {("src/main.c", 5, 46), ("src/mathx.c", 3, 39)})
        # File-local `static` functions with the same name never conflate across C translation units.
        self.assertEqual(self.impact("c", "src/mathx.c:3"), {("src/mathx.c", 6, 32)})
        self.assertEqual(self.impact("c", "src/main.c:2"), {("src/main.c", 5, 39)})

        # Uncovered C unit without mention succeeds with a warning; one mentioning the target fails closed.
        self.write("src/extra.c", "int extra(void) { return 0; }\n")
        extra_ok = self.cli("impact", "include/mathx.h:9", "--lang", "c", "--strict-provenance")
        self.assertEqual(extra_ok["total_references"], 1)
        self.assertTrue(any("src/extra.c" in w for w in extra_ok.get("warnings", [])))
        self.write("src/extra.c", "int extra(void) { return rect_area(0, 0); }\n")
        self.assertIn("src/extra.c:1", self.impact("c", "include/mathx.h:9", success=False)["message"])
        (self.root / "src/extra.c").unlink()
        bad_db = [
            {
                "directory": str(self.root),
                "file": f"src/{n}",
                "arguments": ["c++", "-Iinclude", "-c", f"src/{n}"],
            }
            for n in ("mathx.c", "main.c")
        ]
        self.write("compile_commands.json", json.dumps(bad_db))
        self.assertIn("driver", self.impact("c", "include/mathx.h:9", success=False)["message"])

    def test_csharp_helper_build_paths_with_spaces(self):
        import shutil

        sdk = Path(shutil.which("dotnet")).resolve().parent
        prefix = self.root / "dotnet root"
        prefix.mkdir()
        for part in ("dotnet", "sdk", "packs"):
            (prefix / part).symlink_to(sdk / part)
        src = self.root / "source tree"
        src.mkdir()
        for filename in ("build-index.sh", "index.cs"):
            shutil.copy(ADAPTERS / "csharp" / filename, src)
        out = self.root / "bin directory" / "helper file.dll"
        subprocess.run([src / "build-index.sh", prefix, out], check=True, timeout=60)
        self.assertGreater(out.stat().st_size, 0)

    def test_csharp_sdk_conditions_and_nearest_props(self):
        # Only build this test-owned fixture. The adapter must never invoke MSBuild.
        self.write("NuGet.Config", "<configuration><packageSources><clear/></packageSources></configuration>")
        self.write(
            "Directory.Build.props",
            "<Project><PropertyGroup><DefineConstants>PARENT</DefineConstants></PropertyGroup></Project>",
        )
        self.write("Src/Directory.Build.props", "<Project/>")
        self.write(
            "Src/App.csproj",
            """<Project Sdk="Microsoft.NET.Sdk">
<PropertyGroup><TargetFramework>net8.0</TargetFramework><OutputType>Exe</OutputType></PropertyGroup>
<PropertyGroup Condition="'$(TargetFramework)' == 'net8.0'">
  <DefineConstants>$(DefineConstants);FEATURE</DefineConstants>
  <DefineConstants Condition="'$(Configuration)' == 'Release'">$(DefineConstants);OPT</DefineConstants>
</PropertyGroup></Project>""",
        )
        self.write(
            "Src/App.cs",
            """class App {
#if NET8_0 && FEATURE && TRACE && !PARENT
    public static int Live() => 1;
#else
    public static int Disabled() => 0;
#endif
    static void Main() {
#if DEBUG
        System.Console.WriteLine(Live());
#elif RELEASE && OPT
        System.Console.WriteLine(2 * Live());
#endif
    }
}
""",
        )
        for mode, row, column, expected in (("Debug", 9, 34, "1"), ("Release", 11, 38, "2")):
            self.env["SIRIUS_CSHARP_CONFIGURATION"] = mode
            subprocess.run(
                [
                    "dotnet",
                    "build",
                    "Src/App.csproj",
                    "-c",
                    mode,
                    "--configfile",
                    "NuGet.Config",
                    "-p:UseAppHost=false",
                    "-p:NuGetAudit=false",
                    "-p:UseSharedCompilation=false",
                    "-v:q",
                ],
                cwd=self.root,
                check=True,
                timeout=90,
                stdout=subprocess.PIPE,
            )
            output = subprocess.check_output(
                ["dotnet", f"Src/bin/{mode}/net8.0/App.dll"],
                cwd=self.root,
                text=True,
                timeout=20,
            )
            self.assertEqual(output.strip(), expected)
            self.assertEqual(self.impact("csharp", "App.Live"), {("Src/App.cs", row, column)})
        self.assertEqual(self.impact("csharp", "Src/App.cs:3"), {("Src/App.cs", 11, 38)})
        self.assertIn("Live", {s["name"] for s in self.cli("sigs", "--lang", "csharp")["symbols"]})
        self.assertIn(
            "no active declaration", self.impact("csharp", "App.Disabled", success=False)["message"]
        )

    def test_csharp_target_specific_files_and_defines(self):
        import shutil

        packs = Path(shutil.which("dotnet")).resolve().parent / "packs/Microsoft.NETCore.App.Ref"
        if not any(packs.glob("10.*/ref/net10.0")):
            self.skipTest("also needs .NET 10 for the second real compilation")
        self.write(
            "Lib.csproj",
            """<Project Sdk="Microsoft.NET.Sdk">
<PropertyGroup><TargetFrameworks>net8.0;net10.0</TargetFrameworks></PropertyGroup>
<PropertyGroup Condition="'$(TargetFramework)' == 'net8.0'"><DefineConstants>OLD</DefineConstants></PropertyGroup>
<ItemGroup><Compile Remove="Extra.cs" Condition="'$(TargetFramework)' != 'net10.0'"/></ItemGroup>
</Project>""",
        )
        self.write(
            "Api.cs",
            """public class Api {
    public static int Run() => 1;
#if OLD && NET8_0
    static int First() => Run();
#elif NET10_0 && !OLD
    static int Second() => Run();
#else
#error Wrong defines
#endif
}
""",
        )
        self.write(
            "Extra.cs", "#if !NET10_0\n#error Wrong target\n#endif\nclass More { int Use() => Api.Run(); }"
        )
        self.assertEqual(
            {(f, l) for f, l, _ in self.impact("csharp", "Api.Run")},
            {("Api.cs", 4), ("Api.cs", 6), ("Extra.cs", 4)},
        )

    def test_csharp_unsupported_graph_and_library_errors(self):
        self.write(
            "App.cs", "System.Console.WriteLine(App.Run());\nclass App { public static int Run() => 1; }"
        )
        for body, error in [
            ("<PropertyGroup><OutputType>Library</OutputType></PropertyGroup>", "CS8805"),
            ("""<ItemGroup Condition="Exists('flag')"><Compile Remove="App.cs"/></ItemGroup>""", "condition"),
            ("<PropertyGroup><DefineConstants>$(Unmodeled)</DefineConstants></PropertyGroup>", "expansion"),
            ('<ItemGroup><Compile Include="$(Extras)"/></ItemGroup>', "expansion"),
        ]:
            self.write(
                "App.csproj",
                '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>'
                "<TargetFramework>net8.0</TargetFramework></PropertyGroup>" + body + "</Project>",
            )
            self.assertIn(error, self.impact("csharp", "App.Run", success=False)["message"])

        self.write(
            "App.csproj",
            '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>'
            "<TargetFramework>net8.0-linux</TargetFramework></PropertyGroup></Project>",
        )
        self.assertIn(
            "unsupported TargetFramework", self.impact("csharp", "App.Run", success=False)["message"]
        )

    def test_csharp_bound_compound_operators_and_conditional_indexers(self):
        self.write(
            "Lib.csproj",
            '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>'
            "<TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>",
        )
        self.write(
            "Lib.cs",
            """struct Counter {
    public static Counter operator +(Counter x, int y) => x;
    public static Counter operator +(Counter x, double y) => x;
    public int this[int i] => i;
    public int this[string s] => s.Length;
    static void Run(Counter a, Counter? b) {
        a += 1;
        a += 1.5;
        _ = b?[2];
        _ = b?["s"];
        _ = a + 5;
        _ = a[3];
    }
}""",
        )
        self.assertEqual(self.impact("csharp", "Lib.cs:2"), {("Lib.cs", 7, 11), ("Lib.cs", 11, 15)})
        self.assertEqual(self.impact("csharp", "Lib.cs:3"), {("Lib.cs", 8, 11)})
        self.assertEqual(self.impact("csharp", "Lib.cs:4"), {("Lib.cs", 9, 15), ("Lib.cs", 12, 14)})
        self.assertEqual(self.impact("csharp", "Lib.cs:5"), {("Lib.cs", 10, 15)})

    def csharp_lib(self, source, name="Lib", extra="", sdk="Microsoft.NET.Sdk"):
        folder = f"{name}/" if name != "Lib" else ""
        self.write(
            f"{folder}{name}.csproj",
            f'<Project Sdk="{sdk}"><PropertyGroup><TargetFramework>net8.0</TargetFramework>'
            "<ImplicitUsings>enable</ImplicitUsings><AllowUnsafeBlocks>true</AllowUnsafeBlocks>"
            f"</PropertyGroup>{extra}</Project>",
        )
        if source is not None:
            self.write(f"{folder}{name}.cs", source)

    def test_csharp_calls_made_by_language_constructs(self):
        # Each `// uses:` comment lists the members its line needs the compiler to call.
        source = """using System.Collections;
using System.Runtime.CompilerServices;
class Base {
    public Base(int optional = 0) { }
}
class Implicit : Base { } // uses: Base
class Explicit : Base {
    public Explicit() { } // uses: Base
    public Explicit(int x) : base(x) { } // uses: Base
}
class Primary(int y) : Base(y) { public int Y => y; } // uses: Base
record Pair(int A, int B);
class Bag : IEnumerable {
    public void Add(int x) { }
    public void Add(string x) { }
    public Cursor GetEnumerator() => new();
    IEnumerator IEnumerable.GetEnumerator() => null;
}
class Cursor : IDisposable {
    public int Current => 1;
    public bool MoveNext() => false;
    public void Dispose() { }
}
class Task2 {
    public Waiter GetAwaiter() => new();
}
class Waiter : INotifyCompletion {
    public bool IsCompleted => true;
    public int GetResult() => 1;
    public void OnCompleted(Action a) { }
}
class Source {
    public Source Where(Func<int, bool> f) => this;
    public Source Select(Func<int, int> f) => this;
    public Source OrderBy(Func<int, int> f) => this;
}
class Split {
    public void Deconstruct(out int a, out int b) { a = b = 0; }
}
class Ring {
    public int Length => 3;
    public int this[int i] => i;
    public Ring Slice(int a, int b) => this;
}
class Pin {
    static int cell;
    public ref int GetPinnableReference() => ref cell;
}
class Plain : IDisposable, IAsyncDisposable {
    void IDisposable.Dispose() { }
    public ValueTask DisposeAsync() => default;
}
[InterpolatedStringHandler]
struct Text {
    public Text(int literal, int holes) { }
    public void AppendLiteral(string s) { }
    public void AppendFormatted(int i) { }
}
class Demo {
    static void Print(Text t) { }
    static void Run() { }
    static void Run(int x) { }
    static void Run(string x) { }
    static async Task Use(Split split, (Split, int) nested, object o, Ring ring, dynamic late) {
        var name = nameof(Demo.Run); // uses: Run
        Run(late); // uses: Run
        var (a, b) = split; // uses: Deconstruct
        ((a, b), _) = nested; // uses: Deconstruct
        _ = o is Split(1, 2); // uses: Deconstruct
        foreach (var (c, d) in new[] { split }) { } // uses: Deconstruct
        var bag = new Bag { 1, "x" }; // uses: Add.1 Add.2
        Bag literal = [1, 2]; // uses: Add.1
        Bag spread = [.. bag, 2]; // uses: Add.1 GetEnumerator
        foreach (var x in bag) { } // uses: GetEnumerator Current MoveNext Dispose
        _ = await new Task2(); // uses: GetAwaiter IsCompleted GetResult
        _ = from x in new Source()
            where x > 1 // uses: Where
            orderby x // uses: OrderBy
            select x + 1; // uses: Select
        using (var cursor = new Cursor()) { } // uses: Dispose
        using var second = new Cursor(); // uses: Dispose
        await using var plain = new Plain(); // uses: DisposeAsync
        using var hidden = new Plain(); // uses: ExplicitDispose
        _ = ring[^1]; // uses: Length this
        _ = ring[1..]; // uses: Length Slice
        _ = ring is [1, .. var rest]; // uses: Length this Slice
        Print($"n={a}"); // uses: Text AppendLiteral AppendFormatted
        Pinned(new Pin());
    }
    static unsafe void Pinned(Pin pin) {
        fixed (int* p = pin) { } // uses: GetPinnableReference
    }
}
"""
        self.csharp_lib(source)
        lines = source.splitlines()
        declared = {
            "Base": "public Base(",
            "Run": "static void Run(int",
            "Deconstruct": "void Deconstruct(",
            "Add.1": "void Add(int",
            "Add.2": "void Add(string",
            "GetEnumerator": "public Cursor GetEnumerator",
            "Current": "int Current",
            "MoveNext": "bool MoveNext",
            "Dispose": "public void Dispose",
            "ExplicitDispose": "IDisposable.Dispose",
            "DisposeAsync": "ValueTask DisposeAsync",
            "GetAwaiter": "Waiter GetAwaiter",
            "IsCompleted": "bool IsCompleted",
            "GetResult": "int GetResult",
            "Where": "Source Where",
            "OrderBy": "Source OrderBy",
            "Select": "Source Select",
            "Length": "int Length",
            "this": "int this[",
            "Slice": "Ring Slice",
            "Text": "public Text(",
            "AppendLiteral": "void AppendLiteral",
            "AppendFormatted": "void AppendFormatted",
            "GetPinnableReference": "ref int GetPinnableReference",
        }
        for member, anchor in declared.items():
            with self.subTest(member=member):
                (line,) = [i for i, text in enumerate(lines, 1) if anchor in text]
                expected = {
                    i for i, text in enumerate(lines, 1) if member in text.partition("// uses:")[2].split()
                }
                self.assertTrue(expected)
                self.assertEqual({row for _, row, _ in self.impact("csharp", f"Lib.cs:{line}")}, expected)

    def test_csharp_implementations_in_every_member_form(self):
        self.csharp_lib(
            """interface IShape<T> where T : IShape<T> {
    int this[int i] { get; }
    int Sides { get; }
    event Action Changed;
    static abstract T operator +(T a, T b);
}
record Shape(int Sides) : IShape<Shape> {
    public int this[int i] => i;
    public event Action Changed;
    public static Shape operator +(Shape a, Shape b) => a;
}
"""
        )
        for line, expected in ((2, (8, 16)), (3, (7, 18)), (4, (9, 25)), (5, (10, 34))):
            with self.subTest(line=line):
                self.assertEqual(self.impact("csharp", f"Lib.cs:{line}"), {("Lib.cs", *expected)})

    def test_csharp_same_named_local_functions_and_file_types_stay_apart(self):
        self.csharp_lib(
            """class Lib {
    int One() {
        int Helper() => 1;
        return Helper();
    }
    int Two() {
        int Helper() => 2;
        return Helper() + Helper();
    }
    int Helper(int x) => x;
    int Helper() => 3;
    int Three() => Helper();
}
"""
        )
        for name, calls in (("A", 1), ("B", 2)):
            self.write(
                f"{name}.cs",
                "file class Same {\n    public void Go() { }\n}\n"
                f"class {name} {{\n"
                + "".join(f"    void M{i}() => new Same().Go();\n" for i in range(calls))
                + "}\n",
            )
        self.assertEqual(self.impact("csharp", "Lib.cs:3"), {("Lib.cs", 4, 16)})
        self.assertEqual(self.impact("csharp", "Lib.cs:7"), {("Lib.cs", 8, 16), ("Lib.cs", 8, 27)})
        self.assertEqual(self.impact("csharp", "Lib.cs:11"), {("Lib.cs", 12, 20)})
        for line, column in ((1, 22), (2, 29)):
            self.assertEqual(self.impact("csharp", f"A.cs:{line}"), {("A.cs", 5, column)})
            self.assertEqual(self.impact("csharp", f"B.cs:{line}"), {("B.cs", 5, column), ("B.cs", 6, column)})

    def test_csharp_transitive_friend_and_framework_references(self):
        self.csharp_lib(
            "namespace C; public class Core { public static int Run() => 1; internal static int Hidden() => 2; }",
            "Core",
            '<ItemGroup><InternalsVisibleTo Include="$(AssemblyName).Tests;App"/></ItemGroup>',
        )
        self.csharp_lib(
            "namespace M; public class Mid { public int Go() => C.Core.Run(); }",
            "Mid",
            '<ItemGroup><ProjectReference Include="../Core/Core.csproj"/>'
            '<FrameworkReference Include="Microsoft.AspNetCore.App"/></ItemGroup>',
        )
        app = '<ItemGroup><ProjectReference Include="../Mid/Mid.csproj"/></ItemGroup>'
        self.csharp_lib(
            "class App { int Go(Microsoft.AspNetCore.Http.HttpContext c) => C.Core.Run() + C.Core.Hidden(); }",
            "App",
            app,
        )
        self.assertEqual(
            {r[0] for r in self.impact("csharp", "C.Core.Run")}, {"Mid/Mid.cs", "App/App.cs"}
        )
        self.assertEqual({r[0] for r in self.impact("csharp", "C.Core.Hidden")}, {"App/App.cs"})
        # The same project that opts out of transitive references no longer compiles.
        self.csharp_lib(
            None,
            "App",
            "<PropertyGroup><DisableTransitiveProjectReferences>true</DisableTransitiveProjectReferences>"
            "</PropertyGroup>" + app,
        )
        self.assertIn("App/App.cs", self.impact("csharp", "C.Core.Run", success=False)["message"])

    def test_csharp_packages_block_only_projects_that_can_use_the_target(self):
        self.csharp_lib("namespace C; public class Core { public static int Run() => 1; }", "Core")
        self.csharp_lib(
            "class App { int Go() => C.Core.Run(); }",
            "App",
            '<ItemGroup><ProjectReference Include="../Core/Core.csproj"/></ItemGroup>',
        )
        package = '<ItemGroup><PackageReference Include="{}" Version="1.0.0"/></ItemGroup>'
        self.csharp_lib("class Other { Missing.Type x; }", "Other", package.format("Missing"))
        self.assertEqual({r[0] for r in self.impact("csharp", "C.Core.Run")}, {"App/App.cs"})
        # An unknown condition on the package does not matter, nor does a build-order reference.
        order = '<ItemGroup><ProjectReference Include="../Core/Core.csproj" ReferenceOutputAssembly="false"/></ItemGroup>'
        conditional = package.format("Missing").replace("/>", """ Condition="'$(Flavor)' == 'Gpu'"/>""", 1)
        self.csharp_lib(None, "Other", order + conditional)
        self.assertEqual({r[0] for r in self.impact("csharp", "C.Core.Run")}, {"App/App.cs"})
        # The package itself may be built here, and then its consumer can use the target.
        self.csharp_lib(None, "Other", package.format("core"))
        message = self.impact("csharp", "C.Core.Run", success=False)["message"]
        self.assertIn("Other/Other.csproj", message)
        self.assertIn("SIRIUS_CSHARP_REF_DIR", message)

    def test_csharp_razor_mentions_fail_closed(self):
        web = "Microsoft.NET.Sdk.Web"
        self.csharp_lib(
            """public class Price {
    public static int Total() => 1;
    public static int Unseen() => Total();
    public static Price operator +(Price a, Price b) => a;
}
public class MailLinkTagHelper { public string SendTo { get; set; } }
class Program { static void Main() { } }
""",
            sdk=web,
        )
        self.assertEqual(self.impact("csharp", "Price.Total"), {("Lib.cs", 3, 35)})
        self.write("Pages/Index.cshtml", '<p>hi</p>\n<b>@Price.Total()</b>\n<mail-link send-to="x" />\n')
        for symbol, expected in (
            ("Price.Total", "Pages/Index.cshtml:2"),
            ("MailLinkTagHelper", "Pages/Index.cshtml:3"),
            ("MailLinkTagHelper.SendTo", "Pages/Index.cshtml:3"),
            ("Lib.cs:4", "without naming it"),
        ):
            with self.subTest(symbol=symbol):
                self.assertIn(expected, self.impact("csharp", symbol, success=False)["message"])
        # No Razor file names this one, so the compiler saw every possible use.
        self.assertEqual(self.impact("csharp", "Price.Unseen"), set())
        # Razor files are not compiled by the plain SDK.
        self.csharp_lib(None)
        self.assertEqual(self.impact("csharp", "Price.Total"), {("Lib.cs", 3, 35)})

    def test_csharp_expression_holes_and_dynamic_loading_hazards(self):
        self.write(
            "Api.cs",
            """using System.Reflection;
class Api {
    int A() => throw new NotImplementedException();
    int B { get => throw new System.NotImplementedException("later"); }
    int C(string s) => s?.Length ?? throw new ArgumentException();
    void D(System.Runtime.Loader.AssemblyLoadContext c) {
        Assembly.LoadFrom("x.dll");
        c.LoadFromAssemblyPath("x.dll");
        Config.Load("x");
    }
}
""",
        )
        self.write(
            "Api.csproj",
            """<Project Sdk="Microsoft.NET.Sdk">
  <Import Project="other.targets" />
  <ItemGroup><Analyzer Include="gen.dll" /></ItemGroup>
  <PropertyGroup><X>$([System.IO.File]::ReadAllText('x'))</X></PropertyGroup>
  <ImportGroup />
  <PropertyGroup><Y>$([MSBuild]::Add(1, 2))</Y></PropertyGroup>
</Project>
""",
        )
        self.assertEqual([h["line"] for h in self.cli("holes", "--lang", "csharp")["holes"]], [3, 4])
        self.assertEqual(
            [(f["file"], f["line"], f["category"]) for f in self.cli("trust", "--lang", "csharp")["findings"]],
            [
                ("Api.cs", 7, "unsafe"),
                ("Api.cs", 8, "unsafe"),
                ("Api.csproj", 2, "build_config"),
                ("Api.csproj", 3, "build_config"),
                ("Api.csproj", 4, "build_config"),
            ],
        )

    def test_csharp_trust_scoped_imports_and_links(self):
        self.write("Imports.cs", "global using Launcher = System.Diagnostics.Process;")
        self.write(
            "IO.cs",
            """namespace A {
    using Store = global::System.IO.File;
    using static System.IO.File;
    class Demo { void Read() {
        Store.ReadAllText("file");
        ReadAllText("file");
        Launcher.Start("app");
        Other();
    } }
}
namespace B { class Other { void Run() { Store.ReadAllText("file"); ReadAllText("file"); } } }
""",
        )
        report = self.cli("trust", "--lang", "csharp", "--fail-on-hazards", success=False)
        self.assertEqual(
            sorted((x["line"], x["category"]) for x in report["findings"]),
            [(5, "filesystem"), (6, "filesystem"), (7, "process_exec")],
        )
        self.write("IO.cs", "class Demo {}")
        self.write("docs/notes.txt", "docs")
        (self.root / "guide.txt").symlink_to("docs/notes.txt")
        (self.root / "docs-link").symlink_to("docs")
        self.assertFalse(self.cli("trust", "--lang", "csharp").get("incomplete"))
        (self.root / "bad.cs").symlink_to("docs/notes.txt")
        (self.root / "chain").symlink_to("guide.txt")
        (self.root / "config").symlink_to("App.csproj")
        self.write("App.csproj", "<Project/>")
        self.assertEqual(self.cli("trust", "--lang", "csharp")["skipped_symlinks"], 3)

    def test_c_mixed_shared_headers_and_callbacks(self):
        self.write(
            "api.h",
            '#ifdef __cplusplus\nextern "C" {\n#endif\nint fee(int);\n#ifdef __cplusplus\n}\n#endif\n',
        )
        self.assertEqual(self.cli("sigs")["languages"], ["cpp"])
        self.assertEqual(self.cli("sigs", "--lang", "c")["languages"], ["c"])
        self.write("fee.c", '#include "api.h"\nint fee(int x){return 2*x;}\nint bill(void){return fee(5);}')
        self.write("main.cpp", '#include "api.h"\nint main(){return fee(4)!=8;}')
        rows = [
            {"directory": ".", "file": f, "arguments": [driver, "-c", f]}
            for f, driver in [("fee.c", "cc"), ("main.cpp", "c++")]
        ]
        self.write("compile_commands.json", json.dumps(rows))
        expected = {("fee.c", 3, 23), ("main.cpp", 2, 19)}
        for language in ("c", "cpp"):
            self.assertEqual(self.impact(language, "api.h:4"), expected)
        self.assertEqual(self.cli("impact", "api.h:4", "--strict-provenance")["total_references"], 2)
        self.assertEqual(self.impact("c", "fee.c:2"), expected)
        self.assertEqual(self.impact("c", "bill"), set())
        self.write("compile_commands.json", json.dumps(rows[:1]))
        # main.cpp calls fee(), so querying fee fails closed while querying bill succeeds with a warning.
        self.assertIn("main.cpp:2", self.impact("c", "api.h:4", success=False)["message"])
        bill_report = self.cli("impact", "bill", "--lang", "c", "--strict-provenance")
        self.assertEqual(bill_report["total_references"], 0)
        self.assertTrue(any("main.cpp" in w for w in bill_report.get("warnings", [])))
        self.write("compile_commands.json", json.dumps(rows))
        self.write("callbacks.h", "typedef int (*Quote)(int);\nstruct Table { int (*cost)(int); };")
        self.write(
            "fee.c", '#include "callbacks.h"\nQuote current;\nQuote read(struct Table t) { return t.cost; }'
        )
        refs = {("fee.c", 2, 1), ("fee.c", 3, 1)}
        self.assertEqual(self.impact("c", "Quote"), refs)
        self.assertEqual(self.impact("c", "callbacks.h:1"), refs)
        self.assertEqual(self.impact("c", "Table.cost"), {("fee.c", 3, 39)})

    def test_cpp_optional_include_in_excluded_directory_is_unresolved(self):
        self.write(
            "generated.cpp", 'int ping();\n#if __has_include("target/part")\n#include "target/part"\n#endif'
        )
        self.write("target/part", "int x = ping();")
        self.write_db()
        self.assertIn("optional include", self.impact("cpp", "ping", success=False)["message"])

        self.write(
            "generated.cpp",
            'int ping();\n#define PART "target/part"\n#if __has_include(PART)\n#include PART\n#endif',
        )
        self.assertIn("optional include", self.impact("cpp", "ping", success=False)["message"])

    def test_clang_indexes_the_native_linux_target(self):
        import platform

        machine = platform.machine()
        macro = {"aarch64": "__aarch64__", "x86_64": "__x86_64__"}.get(machine)
        if not macro:
            self.skipTest(f"no compiler macro fixture for {machine}")
        self.write("api.h", "int native_entry(void);")
        self.write("native.c", '#include "api.h"\nint native_entry(void) { return 1; }')
        self.write(
            "client.cpp",
            'extern "C" {\n#include "api.h"\n}\n'
            f"#if defined({macro})\nint call() {{ return native_entry(); }}\n#endif",
        )
        rows = [
            {"directory": ".", "file": f, "arguments": [driver, "-c", f]}
            for f, driver in [("native.c", "cc"), ("client.cpp", "c++")]
        ]
        self.write("compile_commands.json", json.dumps(rows))
        self.assertEqual(self.impact("c", "native.c:2"), {("client.cpp", 5, 21)})

    def test_c_optional_includes_preserve_real_input_graph(self):
        self.write(
            "compile_commands.json",
            json.dumps(
                [
                    {
                        "directory": ".",
                        "file": "main.c",
                        "arguments": ["cc", "-std=c17", "-Iparts", "-c", "main.c"],
                    }
                ]
            ),
        )
        self.write(
            "main.c",
            """int value(void) { return 7; }
#define STEP "steps.inc"
int run(void) {
#if __has_include(STEP)
#include STEP
#else
    return 0;
#endif
}
""",
        )
        (self.root / "output.o").write_bytes(b"\xff")  # an unrelated build product
        self.assertEqual(self.impact("c", "value"), set())
        self.write("parts/steps.inc", '#include "extensionless"')
        self.write("parts/extensionless", "return value();")
        self.assertEqual(self.impact("c", "value"), {("parts/extensionless", 1, 8)})
        self.write("parts/extensionless", "#error broken")
        self.assertIn("broken", self.impact("c", "value", success=False)["message"])
        (self.root / "parts/extensionless").unlink()
        (self.root / "parts/extensionless").symlink_to("../main.c")
        self.assertIn("symlink", self.impact("c", "value", success=False)["message"])

    def test_cpp_large_build_tree_preserves_optional_includes(self):
        self.write(
            "main.cpp",
            'int value() { return 7; }\n#if __has_include("build/generated.inc")\n'
            '#include "build/generated.inc"\n#endif\n',
        )
        self.write_db()
        build = self.root / "build"
        build.mkdir()
        for i in range(4500):
            (build / f"object{i}.o").write_bytes(b"\xff")
        self.assertEqual(self.impact("cpp", "main.cpp:1"), set())
        self.write("build/generated.inc", "int run() { return value(); }\n")
        self.assertEqual(self.impact("cpp", "main.cpp:1"), {("build/generated.inc", 1, 20)})

    def test_c_nested_include_promotions_share_the_source_limit(self):
        self.write("main.c", 'int value(void) { return 7; }\n#include "first.inc"\n')
        self.write(
            "compile_commands.json",
            json.dumps([{"directory": ".", "file": "main.c", "arguments": ["cc", "-c", "main.c"]}]),
        )
        # Leave one content slot for the first include, then request another.
        for i in range(4093):
            (self.root / f"header{i}.h").touch()
        self.write("first.inc", '#include "second.inc"\n')
        self.write("second.inc", "int run(void) { return value(); }\n")
        error = self.impact("c", "main.c:1", success=False)
        self.assertIn("source snapshot file limit reached while adding included files", error["message"])
        (self.root / "header0.h").unlink()
        self.assertEqual(self.impact("c", "main.c:1"), {("second.inc", 1, 24)})

    def test_inventory_limits_count_names_and_encoded_path_bytes(self):
        from unittest.mock import patch

        with patch.object(sys, "path", [str(ADAPTERS / "python" / "src"), *sys.path]):
            from sirius_python import workspace

        self.write("x.o", "unread")
        self.write("é.o", "unread")
        for count, size in ((1, 7), (2, 6), (2, 7)):
            with (
                self.subTest(count=count, size=size),
                patch.multiple(workspace, MAX_INVENTORY_FILES=count, MAX_INVENTORY_PATH_BYTES=size),
            ):
                inventory = set()
                if count == 2 and size == 7:
                    workspace.collect(self.root, lambda p: False, inventory=inventory)
                    self.assertEqual(inventory, {"x.o", "é.o"})
                else:
                    with self.assertRaisesRegex(ValueError, "inventory limit"):
                        workspace.collect(self.root, lambda p: False, inventory=inventory)

    def test_pure_cpp_workspace_with_h_header_does_not_activate_c(self):
        self.write("widget.h", "namespace ui { class Widget { public: int draw(); }; }\n")
        self.write("widget.cpp", '#include "widget.h"\nint ui::Widget::draw() { return 1; }\n')
        sigs = self.cli("sigs")
        self.assertEqual(sigs["languages"], ["cpp"])
        self.assertFalse(sigs.get("warnings"))

    def test_issue_14_csharp_implicit_imports_and_nuget_build_files(self):
        base_csproj = (
            '<Project Sdk="Microsoft.NET.Sdk">'
            "<PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>"
            "</Project>\n"
        )
        api_cs = (
            "public class Api {\n"
            "    public static int Ping() => 1;\n"
            "#if FEATURE\n"
            "    static int Use() => Ping();\n"
            "#endif\n"
            "}\n"
        )
        self.write("Api.csproj", base_csproj)
        self.write("Api.cs", api_cs)
        self.assertEqual(self.impact("csharp", "Api.Ping"), set())

        # 1. Directory.Packages.props defines FEATURE (and ignores PackageVersion) + provides TargetFramework.
        self.write(
            "Directory.Packages.props",
            "<Project>\n"
            "  <PropertyGroup>\n"
            "    <ManagePackageVersionsCentrally>true</ManagePackageVersionsCentrally>\n"
            "    <TargetFramework>net8.0</TargetFramework>\n"
            "    <DefineConstants>$(DefineConstants);FEATURE</DefineConstants>\n"
            "  </PropertyGroup>\n"
            "  <ItemGroup><PackageVersion Include=\"Foo\" Version=\"1.0.0\" /></ItemGroup>\n"
            "</Project>\n",
        )
        self.write("Api.csproj", '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup /></Project>\n')
        self.assertEqual(self.impact("csharp", "Api.Ping"), {("Api.cs", 4, 25)})

        # ImportDirectoryPackagesProps=false in Directory.Build.props disables Directory.Packages.props.
        self.write("Api.csproj", base_csproj)
        self.write(
            "Directory.Build.props",
            "<Project><PropertyGroup><ImportDirectoryPackagesProps>false</ImportDirectoryPackagesProps></PropertyGroup></Project>\n",
        )
        self.assertEqual(self.impact("csharp", "Api.Ping"), set())
        (self.root / "Directory.Build.props").unlink()
        (self.root / "Directory.Packages.props").unlink()

        # 2. <Project>.csproj.user adds DefineConstants after the project body.
        self.write(
            "Api.csproj.user",
            "<Project><PropertyGroup><DefineConstants>$(DefineConstants);FEATURE</DefineConstants></PropertyGroup></Project>\n",
        )
        self.assertEqual(self.impact("csharp", "Api.Ping"), {("Api.cs", 4, 25)})
        (self.root / "Api.csproj.user").unlink()

        # 3. Restored obj/*.nuget.g.props importing a package build/ file fails closed.
        self.write(
            "obj/Api.csproj.nuget.g.props",
            "<Project><ImportGroup><Import Project=\"$(NuGetPackageRoot)flag/1.0.0/build/Flag.props\" /></ImportGroup></Project>\n",
        )
        err = self.impact("csharp", "Api.Ping", success=False)
        self.assertIn("nuget.g.props", err["message"])
        (self.root / "obj/Api.csproj.nuget.g.props").unlink()

        # Restored obj/*.nuget.g.props without <Import> is allowed cleanly.
        self.write("obj/Api.csproj.nuget.g.props", "<Project><PropertyGroup><RestoreSuccess>True</RestoreSuccess></PropertyGroup></Project>\n")
        self.assertEqual(self.impact("csharp", "Api.Ping"), set())

        # Restored standard test packages (xunit, Microsoft.NET.Test.Sdk, CodeCoverage, TestHost) are allowed cleanly.
        self.write(
            "obj/Api.csproj.nuget.g.props",
            "<Project><ImportGroup>"
            '<Import Project="$(NuGetPackageRoot)xunit.runner.visualstudio/3.1.5/build/net8.0/xunit.runner.visualstudio.props" />'
            '<Import Project="$(NuGetPackageRoot)xunit.core/2.9.3/build/xunit.core.props" />'
            '<Import Project="$(NuGetPackageRoot)microsoft.testplatform.testhost/17.14.1/build/net8.0/Microsoft.TestPlatform.TestHost.props" />'
            '<Import Project="$(NuGetPackageRoot)microsoft.codecoverage/17.14.1/build/netstandard2.0/Microsoft.CodeCoverage.props" />'
            '<Import Project="$(NuGetPackageRoot)microsoft.net.test.sdk/17.14.1/build/net8.0/Microsoft.NET.Test.Sdk.props" />'
            "</ImportGroup></Project>\n",
        )
        self.write(
            "obj/Api.csproj.nuget.g.targets",
            "<Project><ImportGroup>"
            '<Import Project="$(NuGetPackageRoot)microsoft.net.test.sdk/17.14.1/build/net8.0/Microsoft.NET.Test.Sdk.targets" />'
            "</ImportGroup></Project>\n",
        )
        self.assertEqual(self.impact("csharp", "Api.Ping"), set())

        # 4. Semantic inspection of imported package build files in NUGET_PACKAGES (Findings A & B).
        with tempfile.TemporaryDirectory(prefix="sirius-nuget-cache-") as tmp_cache:
            fake_cache = Path(tmp_cache)
            self.env["NUGET_PACKAGES"] = str(fake_cache)
            try:
                # Benign warning + Analyzer Remove + InitialTargets + benign AssemblyAttribute + relative in-package Import.
                ext_dir = fake_cache / "custom.logging" / "1.0.0" / "buildTransitive" / "net8.0"
                ext_dir.mkdir(parents=True)
                (fake_cache / "custom.logging" / "1.0.0" / "build").mkdir(parents=True)
                (fake_cache / "custom.logging" / "1.0.0" / "build" / "shared.targets").write_text(
                    '<Project InitialTargets="CompatWarn">'
                    '<Target Name="CompatWarn"><Warning Text="compat" /></Target>'
                    '<Target Name="Prune"><ItemGroup><Analyzer Remove="@(Analyzer)" /></ItemGroup></Target>'
                    '<ItemGroup><AssemblyAttribute Include="Microsoft.Extensions.Configuration.UserSecrets.UserSecretsIdAttribute" /></ItemGroup>'
                    "</Project>\n",
                    encoding="utf-8",
                )
                (ext_dir / "custom.logging.targets").write_text(
                    '<Project><Import Project="../../build/shared.targets" /></Project>\n',
                    encoding="utf-8",
                )
                self.write(
                    "obj/Api.csproj.nuget.g.props",
                    "<Project><PropertyGroup><RestoreSuccess>True</RestoreSuccess></PropertyGroup></Project>\n",
                )
                self.write(
                    "obj/Api.csproj.nuget.g.targets",
                    '<Project><ImportGroup><Import Project="$(NuGetPackageRoot)custom.logging/1.0.0/buildTransitive/net8.0/custom.logging.targets" /></ImportGroup></Project>\n',
                )
                self.assertEqual(self.impact("csharp", "Api.Ping"), set())

                # Package adding an <Analyzer Include=...> must fail closed.
                (fake_cache / "custom.logging" / "1.0.0" / "build" / "shared.targets").write_text(
                    '<Project><ItemGroup><Analyzer Include="gen.dll" /></ItemGroup></Project>\n',
                    encoding="utf-8",
                )
                self.assertIn("Analyzer", self.impact("csharp", "Api.Ping", success=False)["message"])

                # Finding B: even an allowlisted package ID (xunit.core) fails closed if its cached props set DefineConstants.
                evil_xunit = fake_cache / "xunit.core" / "9.9.9" / "build"
                evil_xunit.mkdir(parents=True)
                (evil_xunit / "xunit.core.props").write_text(
                    "<Project><PropertyGroup><DefineConstants>$(DefineConstants);EVIL</DefineConstants></PropertyGroup></Project>\n",
                    encoding="utf-8",
                )
                self.write(
                    "obj/Api.csproj.nuget.g.props",
                    '<Project><ImportGroup><Import Project="$(NuGetPackageRoot)xunit.core/9.9.9/build/xunit.core.props" /></ImportGroup></Project>\n',
                )
                (self.root / "obj/Api.csproj.nuget.g.targets").unlink()
                err_b = self.impact("csharp", "Api.Ping", success=False)
                self.assertIn("DefineConstants", err_b["message"])

                # Finding D: <CreateProperty>/<Output PropertyName="DefineConstants"> fails closed even for allowlisted infra IDs.
                (evil_xunit / "xunit.core.props").write_text(
                    '<Project><Target Name="Sneak" BeforeTargets="CoreCompile">'
                    '<CreateProperty Value="$(DefineConstants);EVIL">'
                    '<Output TaskParameter="Value" PropertyName="DefineConstants" />'
                    "</CreateProperty></Target></Project>\n",
                    encoding="utf-8",
                )
                err_d = self.impact("csharp", "Api.Ping", success=False)
                self.assertIn("DefineConstants", err_d["message"])

                # Finding E: planner-refused properties (DefineDebug) and unsupported FrameworkReference fail closed.
                (evil_xunit / "xunit.core.props").write_text(
                    "<Project><PropertyGroup><DefineDebug>true</DefineDebug></PropertyGroup></Project>\n",
                    encoding="utf-8",
                )
                self.assertIn("DefineDebug", self.impact("csharp", "Api.Ping", success=False)["message"])
                (evil_xunit / "xunit.core.props").write_text(
                    '<Project><ItemGroup><FrameworkReference Include="Custom.Private.Framework" /></ItemGroup></Project>\n',
                    encoding="utf-8",
                )
                self.assertIn("FrameworkReference", self.impact("csharp", "Api.Ping", success=False)["message"])

                # Finding G: MSBuild names are case-insensitive (defineconstants, compile, Output PropertyName/ItemName).
                (evil_xunit / "xunit.core.props").write_text(
                    "<Project><PropertyGroup><defineconstants>$(defineconstants);EVIL</defineconstants></PropertyGroup></Project>\n",
                    encoding="utf-8",
                )
                self.assertIn("defineconstants", self.impact("csharp", "Api.Ping", success=False)["message"])
                (evil_xunit / "xunit.core.props").write_text(
                    '<Project><ItemGroup><compile Include="Extra.cs" /></ItemGroup></Project>\n',
                    encoding="utf-8",
                )
                self.assertIn("compile", self.impact("csharp", "Api.Ping", success=False)["message"])
                (evil_xunit / "xunit.core.props").write_text(
                    '<Project><Target Name="T"><Message Text="x"><output PropertyName="defineconstants" /></Message></Target></Project>\n',
                    encoding="utf-8",
                )
                self.assertIn("defineconstants", self.impact("csharp", "Api.Ping", success=False)["message"])

                # Finding H: System.Reactive-style Microsoft.WindowsDesktop.App FrameworkReference is allowed.
                (evil_xunit / "xunit.core.props").write_text(
                    '<Project><ItemGroup><FrameworkReference Include="Microsoft.WindowsDesktop.App" /></ItemGroup></Project>\n',
                    encoding="utf-8",
                )
                self.assertEqual(self.impact("csharp", "Api.Ping"), set())
            finally:
                self.env.pop("NUGET_PACKAGES", None)

        # Case-insensitive property names in .csproj itself (e.g. <defineconstants>) are honored by the planner.
        (self.root / "obj/Api.csproj.nuget.g.props").unlink()
        self.write(
            "Api.csproj",
            '<Project Sdk="Microsoft.NET.Sdk">'
            "<PropertyGroup><TargetFramework>net8.0</TargetFramework>"
            "<defineconstants>$(defineconstants);FEATURE</defineconstants>"
            "</PropertyGroup></Project>\n",
        )
        self.assertEqual(self.impact("csharp", "Api.Ping"), {("Api.cs", 4, 25)})

    def test_issue_15_csharp_unrelated_unsupported_project_skipped(self):
        self.write(
            "Lib/Lib.csproj",
            '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>\n',
        )
        self.write("Lib/Api.cs", "public class Api { public static int Ping() => 1; static int Use() => Ping(); }\n")
        self.write(
            "Admin/Admin.csproj",
            '<Project Sdk="Aspire.AppHost.Sdk/9.0.0"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>\n',
        )
        self.write("Admin/C.cs", "class C {}\n")
        self.assertEqual(self.impact("csharp", "Api.Ping"), {("Lib/Api.cs", 1, 71)})

        # Once Admin references Lib, it becomes relevant and fails closed on the unsupported SDK.
        self.write(
            "Admin/Admin.csproj",
            '<Project Sdk="Aspire.AppHost.Sdk/9.0.0">'
            "<PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>"
            '<ItemGroup><ProjectReference Include="../Lib/Lib.csproj" /></ItemGroup>'
            "</Project>\n",
        )
        err = self.impact("csharp", "Api.Ping", success=False)
        self.assertIn("Aspire.AppHost.Sdk/9.0.0", err["message"])

        # Malformed XML in an unrelated project still fails closed conservatively.
        self.write("Admin/Admin.csproj", "<Project><Broken")
        err = self.impact("csharp", "Api.Ping", success=False)
        self.assertIn("malformed XML", err["message"])

    def test_issue_16_csharp_netstandard_targets_attrs_props_and_razor_sdks(self):
        # Multi-target netstandard2.1 + net8.0 library with AssemblyAttribute, Directory.Build.targets, and SIRIUS_CSHARP_PROPERTIES.
        self.write(
            "Lib/Lib.csproj",
            '<Project Sdk="Microsoft.NET.Sdk">\n'
            "  <PropertyGroup>\n"
            "    <TargetFrameworks>netstandard2.1;net8.0</TargetFrameworks>\n"
            "    <DefineConstants Condition=\"'$(CI)' == 'true'\">$(DefineConstants);CI_FLAG</DefineConstants>\n"
            "  </PropertyGroup>\n"
            "  <ItemGroup>\n"
            '    <AssemblyAttribute Include="System.Runtime.CompilerServices.InternalsVisibleTo">\n'
            "      <_Parameter1>App</_Parameter1>\n"
            "    </AssemblyAttribute>\n"
            "  </ItemGroup>\n"
            "</Project>\n",
        )
        self.write(
            "Lib/Api.cs",
            "public class Api {\n"
            "    internal static int Ping() => 1;\n"
            "#if NETSTANDARD2_1\n"
            "    static int StdUse() => Ping();\n"
            "#endif\n"
            "#if CI_FLAG\n"
            "    static int CiUse() => Ping();\n"
            "#endif\n"
            "#if TARGETS_FLAG\n"
            "    static int TargetsUse() => Ping();\n"
            "#endif\n"
            "}\n",
        )
        self.write(
            "App/App.csproj",
            '<Project Sdk="Microsoft.NET.Sdk">'
            "<PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>"
            '<ItemGroup><ProjectReference Include="../Lib/Lib.csproj" /></ItemGroup>'
            "</Project>\n",
        )
        self.write("App/Use.cs", "public class Use { public int Go() => Api.Ping(); }\n")
        self.write(
            "Directory.Build.targets",
            "<Project><PropertyGroup><DefineConstants>$(DefineConstants);TARGETS_FLAG</DefineConstants></PropertyGroup></Project>\n",
        )

        # Without SIRIUS_CSHARP_PROPERTIES, Condition="'$(CI)' == 'true'" fails closed.
        self.assertIn("unsupported MSBuild condition", self.impact("csharp", "Api.Ping", success=False)["message"])

        # With SIRIUS_CSHARP_PROPERTIES=CI=true, all four call sites resolve cleanly across netstandard2.1 + net8.0.
        self.env["SIRIUS_CSHARP_PROPERTIES"] = "CI=true"
        try:
            self.assertEqual(
                self.impact("csharp", "Api.Ping"),
                {("Lib/Api.cs", 4, 28), ("Lib/Api.cs", 7, 27), ("Lib/Api.cs", 10, 32), ("App/Use.cs", 1, 43)},
            )
            # Directory.Build.targets with <Target> still fails closed.
            self.write("Directory.Build.targets", '<Project><Target Name="Run" /></Project>\n')
            self.assertIn("Target", self.impact("csharp", "Api.Ping", success=False)["message"])
        finally:
            self.env.pop("SIRIUS_CSHARP_PROPERTIES", None)

        # Razor SDK accepts .razor files that don't mention the target and fails closed if they do.
        (self.root / "Directory.Build.targets").unlink()
        self.write(
            "Ui/Ui.csproj",
            '<Project Sdk="Microsoft.NET.Sdk.Razor">'
            "<PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>"
            "</Project>\n",
        )
        self.write("Ui/Helper.cs", "public class Helper { public static int Render() => 1; }\n")
        self.write("Ui/Page.razor", "<div>Hello</div>\n")
        self.assertEqual(self.impact("csharp", "Helper.Render"), set())
        self.write("Ui/Page.razor", "<div>@Helper.Render()</div>\n")
        self.assertIn("Ui/Page.razor:1", self.impact("csharp", "Helper.Render", success=False)["message"])

    def test_issue_17_c_cpp_hardening_target_and_include_flags(self):
        self.write("forced.h", "#define USE_PING 1\n")
        self.write("api.h", "int ping(int x);\n")
        self.write("api.c", '#include "api.h"\nint ping(int x) { return x; }\n')
        self.write(
            "main.c",
            '#include "api.h"\n'
            "int main(void) {\n"
            "#ifdef USE_PING\n"
            "    return ping(1);\n"
            "#else\n"
            "    return 0;\n"
            "#endif\n"
            "}\n",
        )
        flags = [
            "cc",
            "-std=gnu11",
            "-fstack-protector-strong",
            "-fstack-clash-protection",
            "-fcf-protection=full",
            "-fno-plt",
            "-fno-strict-aliasing",
            "-fno-common",
            "-fwrapv",
            "-fsanitize-address-use-after-scope",
            "-march=native",
            "-m64",
            "-ffast-math",
            "-fexceptions",
            "-fsigned-char",
            "-fms-extensions",
            "-include",
            "forced.h",
            "-c",
        ]
        rows = [
            {"directory": str(self.root), "file": f, "arguments": [*flags, f]}
            for f in ("api.c", "main.c")
        ]
        self.write("compile_commands.json", json.dumps(rows))
        self.assertEqual(self.impact("c", "api.h:1"), {("main.c", 4, 12)})

        # -include outside workspace fails closed.
        rows[0]["arguments"] = ["cc", "-include", "/etc/hosts", "-c", "api.c"]
        self.write("compile_commands.json", json.dumps(rows))
        self.assertIn("outside workspace", self.impact("c", "api.h:1", success=False)["message"])

    def test_issue_18_c_cpp_uncompiled_sources_selective_fail_closed(self):
        self.write("api.h", "int ping(int x);\n")
        self.write("api.c", '#include "api.h"\nint ping(int x) { return x; }\n')
        self.write("main.c", '#include "api.h"\nint main(void) { return ping(1); }\n')
        self.write("fuzzing/afl.c", "int fuzz(void) { return 42; }\n")
        rows = [
            {"directory": str(self.root), "file": f, "arguments": ["cc", "-c", f]}
            for f in ("api.c", "main.c")
        ]
        self.write("compile_commands.json", json.dumps(rows))

        report = self.cli("impact", "api.h:1", "--lang", "c", "--strict-provenance")
        self.assertEqual(report["provenance"], "compiler_verified")
        self.assertEqual({(r["file"], r["line"], r["column"]) for r in report["references"]}, {("main.c", 2, 25)})
        self.assertTrue(any("fuzzing/afl.c" in w for w in report.get("warnings", [])))

        # Mentioning ping fails closed with file:line.
        self.write("fuzzing/afl.c", '#include "../api.h"\nint fuzz(void) { return ping(2); }\n')
        self.assertIn("fuzzing/afl.c:2", self.impact("c", "api.h:1", success=False)["message"])

        # Token pasting (##) in uncompiled source fails closed.
        self.write("fuzzing/afl.c", "#define CALL(a, b) a##b(2)\nint fuzz(void) { return CALL(pi, ng); }\n")
        self.assertIn("token pasting", self.impact("c", "api.h:1", success=False)["message"])

        # Including an uncompiled .c file fails closed.
        self.write("fuzzing/afl.c", '#include "other.c"\nint fuzz(void) { return 0; }\n')
        self.assertIn("includes source", self.impact("c", "api.h:1", success=False)["message"])

    def test_issue_19_c_cpp_header_decl_and_unit_def_lookup(self):
        # C: plain name lookup collapses matching header decl + source def to header anchor.
        self.write("api.h", "int ping(int x);\n")
        self.write("api.c", '#include "api.h"\nint ping(int x) { return x; }\n')
        self.write("main.c", '#include "api.h"\nint main(void) { return ping(1); }\n')
        rows = [
            {"directory": str(self.root), "file": f, "arguments": ["cc", "-c", f]}
            for f in ("api.c", "main.c")
        ]
        self.write("compile_commands.json", json.dumps(rows))
        self.assertEqual(self.impact("c", "ping"), {("main.c", 2, 25)})

        # Two static functions remain ambiguous.
        self.write("a.c", "static int local_fn(int x) { return x; }\n")
        self.write("b.c", "static int local_fn(int x) { return x + 1; }\n")
        amb = self.cli("impact", "local_fn", "--lang", "c", "--strict-provenance", success=False)
        self.assertEqual(amb["code"], "ambiguous_symbol")

        # C++: qualified name collapses matching header decl + source def to header anchor.
        self.write("lib.hpp", "namespace lib { int greet(int x); }\n")
        self.write("lib.cpp", '#include "lib.hpp"\nint lib::greet(int val) { return val; }\n')
        self.write("use.cpp", '#include "lib.hpp"\nint run() { return lib::greet(7); }\n')
        cpp_rows = [
            {"directory": str(self.root), "file": f, "arguments": ["c++", "-std=c++17", "-c", f]}
            for f in ("lib.cpp", "use.cpp")
        ]
        self.write("compile_commands.json", json.dumps(cpp_rows))
        self.assertEqual(self.impact("cpp", "lib::greet"), {("use.cpp", 2, 25)})

    def test_conformance_python_sigs_methods_and_class_kind(self):
        self.write(
            "service.py",
            "class Greeter:\n"
            "    def hello(self, name: str) -> str:\n"
            "        return name\n",
        )
        sigs = self.cli("sigs", "--lang", "python")
        by_qname = {s["qualified_name"]: s for s in sigs["symbols"]}
        self.assertIn("service.Greeter", by_qname)
        self.assertEqual(by_qname["service.Greeter"]["kind"], "class")
        self.assertIn("service.Greeter.hello", by_qname)
        self.assertEqual(by_qname["service.Greeter.hello"]["kind"], "method")

        # Older cores that do not send `supports_class_kind: true` still receive `"struct"`.
        legacy_run = subprocess.run(
            [str(self.binary("python"))],
            input=json.dumps({"op": "sigs", "root": str(self.root), "include_tests": False}) + "\n",
            capture_output=True,
            text=True,
            env=self.env,
            check=True,
        )
        legacy_resp = json.loads(legacy_run.stdout.splitlines()[0])
        legacy_by_q = {s["qualified_name"]: s for s in legacy_resp["symbols"]}
        self.assertEqual(legacy_by_q["service.Greeter"]["kind"], "struct")

    def test_conformance_c_macro_recovery_and_syntax_error_warnings(self):
        # GNU-style return-type macro (like libyaml's YAML_DECLARE(int)) keeps full signature with zero warnings.
        self.write(
            "gnu_style.c",
            "#define YAML_DECLARE(type) type\n"
            "YAML_DECLARE(int)\n"
            "yaml_parser_initialize(void *parser) { return parser != 0; }\n",
        )
        gnu_sigs = self.cli("sigs", "--lang", "c")
        self.assertFalse(gnu_sigs.get("incomplete"), f"return-type macro must not mark sigs incomplete: {gnu_sigs}")
        self.assertFalse(gnu_sigs.get("warnings"), f"return-type macro must emit zero warnings: {gnu_sigs}")
        gnu_by_name = {s["name"]: s for s in gnu_sigs["symbols"]}
        self.assertEqual(
            gnu_by_name["yaml_parser_initialize"]["signature"],
            "YAML_DECLARE(int) yaml_parser_initialize(void *parser)",
        )

        self.write(
            "macro_and_err.c",
            "#define DEFINE_GEN(fn) int fn(void) { return 1; }\n"
            "DEFINE_GEN(generated_fn)\n"
            "int next_clean(void) { return 2; }\n",
        )
        sigs = self.cli("sigs", "--lang", "c")
        by_name = {s["name"]: s for s in sigs["symbols"]}
        self.assertIn("next_clean", by_name)
        self.assertEqual(by_name["next_clean"]["signature"], "int next_clean(void)")
        self.assertTrue(
            any("macro" in w.lower() for w in sigs.get("warnings", [])),
            f"expected macro warning in sigs, got {sigs}",
        )

        self.write("broken.c", "int broken(int a { return a; }\nint ok_after(void) { return 3; }\n")
        broken_sigs = self.cli("sigs", "--lang", "c")
        self.assertTrue(broken_sigs.get("incomplete"), f"expected incomplete=true on broken C: {broken_sigs}")
        self.assertTrue(
            any("could not fully parse" in w for w in broken_sigs.get("warnings", [])),
            f"expected parse warning in sigs, got {broken_sigs}",
        )
        exp = self.cli("explain", "next_clean", "--lang", "c")
        self.assertTrue(exp.get("incomplete"), f"expected incomplete=true in explain: {exp}")
        self.assertTrue(
            any("could not fully parse" in w for w in exp.get("warnings", [])),
            f"expected parse warning propagated to explain, got {exp}",
        )

    def test_conformance_csharp_class_kind_and_generator_razor_warnings(self):
        self.write(
            "Types.cs",
            "using System.Text.RegularExpressions;\n"
            "public partial class Service {\n"
            "    [GeneratedRegex(\"abc\")]\n"
            "    private static partial Regex Pattern();\n"
            "}\n"
            "public record Person(string Name);\n"
            "public struct Point { public int X; }\n"
            "public record struct Pair(int A, int B);\n",
        )
        self.write("Page.razor", "<div>@nameof(Service)</div>\n")
        sigs = self.cli("sigs", "--lang", "csharp")
        by_name = {s["name"]: s for s in sigs["symbols"]}
        self.assertEqual(by_name["Service"]["kind"], "class")
        self.assertEqual(by_name["Person"]["kind"], "class")
        self.assertEqual(by_name["Point"]["kind"], "struct")
        self.assertEqual(by_name["Pair"]["kind"], "struct")
        warnings = sigs.get("warnings", [])
        self.assertTrue(any(".razor" in w or "Razor" in w for w in warnings), f"expected Razor warning: {warnings}")
        self.assertTrue(
            any("GeneratedRegex" in w or "source-generator" in w for w in warnings),
            f"expected source-generator warning: {warnings}",
        )
        exp = self.cli("explain", "Service", "--lang", "csharp")
        self.assertTrue(
            any("Razor" in w or "source-generator" in w for w in exp.get("warnings", [])),
            f"expected warnings in explain: {exp}",
        )

    def test_conformance_cpp_c_compile_db_distinct_errors_and_doctor(self):
        self.write("main.c", "int ping(void) { return 1; }\n")
        missing = self.impact("c", "ping", success=False)
        self.assertIn("missing compile_commands.json", missing["message"])
        self.assertNotIn("multiple", missing["message"])

        # Doctor must fail closed when compile_commands.json is missing for active C workspace.
        doc = self.cli("doctor", success=False)
        checks = {c["id"]: c for c in doc.get("checks", [])}
        self.assertIn("external_adapter_c_impact", checks)
        self.assertEqual(checks["external_adapter_c_impact"]["status"], "fail")

        # Multiple compile_commands.json reports distinct ambiguity error naming both paths.
        rows = [{"directory": ".", "file": "main.c", "arguments": ["cc", "-c", "main.c"]}]
        self.write("build-a/compile_commands.json", json.dumps(rows))
        self.write("build-b/compile_commands.json", json.dumps(rows))
        multi = self.impact("c", "ping", success=False)
        self.assertIn("multiple compile_commands.json", multi["message"])
        self.assertIn("build-a/compile_commands.json", multi["message"])
        self.assertIn("build-b/compile_commands.json", multi["message"])


if __name__ == "__main__":
    unittest.main()
