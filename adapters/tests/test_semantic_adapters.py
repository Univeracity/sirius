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
                for lang in ("python", "cpp")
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
        expected = "compiler_verified" if lang == "cpp" else "lsp_resolved"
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
        self.assertEqual({s["name"] for s in public}, {"source", "trace", "North", "South"})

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
        for lang in ("python", "cpp"):
            self.assertTrue(self.cli("adapter-test", str(self.binary(lang)))["ok"])
            sigs = self.cli("sigs", "--lang", lang, "--budget", "500")
            self.assertEqual([s["name"] for s in sigs["symbols"]], ["alpha"])
            self.assertEqual(sigs["symbols"][0]["provenance"], "ast_only")
            self.assertEqual(self.cli("explain", "alpha", "--lang", lang)["total_matches"], 1)
        self.impact("cpp", "unit.cpp:2", success=False)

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
        for lang in ("python", "cpp"):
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
        # Like pip's console scripts, these launchers do not pass -I to Python.
        config = []
        for lang in ("python", "cpp"):
            launcher = self.root.parent / f"adapter-{lang}"
            paths = [str(ADAPTERS / pkg / "src") for pkg in ("python", "cpp")]
            launcher.write_text(
                f"#!{sys.executable}\nimport re\nimport sys\nsys.path.extend({paths!r})\n"
                f"from sirius_{lang}.cli import main\nsys.exit(main())\n"
            )
            launcher.chmod(0o755)
            config.append(f"[adapters.{lang}]\ncommand = {json.dumps(str(launcher))}")
        Path(self.env["SIRIUS_ADAPTERS_CONFIG"]).write_text("\n".join(config))
        for value in (".", "/nonexistent:", str(self.root)):
            self.env["PYTHONPATH"] = value
            for lang in ("python", "cpp"):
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
        for pkg in ("python", "cpp"):
            for notice in ("LICENSE", "NOTICE"):
                self.assertEqual(
                    (ADAPTERS / pkg / notice).read_bytes(),
                    (repo / notice).read_bytes(),
                )


if __name__ == "__main__":
    unittest.main()
