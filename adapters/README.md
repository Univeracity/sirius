# Python and C++ adapters (`sirius-python`, `sirius-cpp`)

These first-party adapters install from PyPI or run directly from a Sirius source checkout. Python provides `sigs`, `lookup`, `trust`, `holes`, and `impact`. C++ provides `sigs`, `lookup`, and `impact`. Both supply declarations to `explain`. Python references carry `lsp_resolved` provenance and C++ references carry `compiler_verified`. References may include imports and other uses as well as calls.

## Install from PyPI (Python 3.11+)

```sh
pip install sirius-python   # installs sirius-adapter-python (pure Python, zero dependencies)
pip install sirius-cpp      # installs sirius-adapter-cpp and sirius-cpp-build-index
```

Verify conformance:

```sh
sirius adapter-test "$(command -v sirius-adapter-python)"
sirius adapter-test "$(command -v sirius-adapter-cpp)"
```

## Run from a checkout

From a Sirius checkout root, in a shell with a dedicated Python virtual environment active:

```sh
python -m pip install -r adapters/cpp/requirements.txt
export PATH="$PWD/adapters/python:$PWD/adapters/cpp:$PATH"
sirius adapter-test "$PWD/adapters/python/sirius-adapter-python"
sirius adapter-test "$PWD/adapters/cpp/sirius-adapter-cpp"
```

Alternatively, register absolute paths to the launchers in the operator's `adapters.toml`. To select a specific virtual environment regardless of `PATH`, use its absolute Python executable as the command and pass `["-I", "/absolute/path/to/sirius-adapter-cpp"]` as the arguments. Keep the checkout layout intact. Use the CLI built from this revision for capability and hazard-coverage reporting.

For **semantic impact**, use Linux with working unprivileged bubblewrap. Install the applicable backend:

- **Python.** Install Node.js and the Pyright npm package (tested with 1.1.403). Put npm's `pyright-langserver` link on `PATH` or set `SIRIUS_PYRIGHT_DIR` to the absolute installed package directory containing `langserver.index.js`.
  - For dependencies outside the workspace, optionally set `SIRIUS_PYRIGHT_STUB_DIR` to an absolute, operator-controlled directory of matching type stubs. Preserve the import layout, for example `mypackage/__init__.pyi`. Only regular `.pyi` files are mounted in the isolated package directory. Keep this directory free of symlinks. Pyright still searches the project first. Python packages installed on the host, including those from the operating system, are hidden and need stubs here too.
  - Pyright validates the project before starting the language server by default. Set `SIRIUS_PYRIGHT_PARALLEL=1` to run both together. This can reduce cold query latency and nearly double peak memory use.
- **C++.** Install matching Clang and libclang development packages under `/usr`. Build the helper once using `sirius-cpp-build-index` (installed by `sirius-cpp`) or `adapters/cpp/build-index.sh` from a trusted checkout. Choose a prefix with `bin/clang++`, `include/clang-c/Index.h` and `lib/libclang.so`. The build embeds that prefix's absolute `lib` directory in the runtime search path. The libraries and Clang resources must be visible inside the sandbox, which hides `/usr/local`. The command below uses LLVM 18. LLVM 14 also works.

```sh
mkdir -p "$HOME/.local/bin"
export SIRIUS_CPP_INDEX="$HOME/.local/bin/sirius-cpp-index"
sirius-cpp-build-index /usr/lib/llvm-18 "$SIRIUS_CPP_INDEX"
# Or from a checkout:
# adapters/cpp/build-index.sh /usr/lib/llvm-18 "$SIRIUS_CPP_INDEX"
```

Keep the helper on `PATH` or set `SIRIUS_CPP_INDEX` to its absolute path. Static queries work without it. C++ impact requires one `compile_commands.json` in the workspace. For CMake, enable `-DCMAKE_EXPORT_COMPILE_COMMANDS=ON` with a generator such as Ninja.

In the target workspace:

```sh
sirius sigs --lang python --compact --budget 800
sirius impact package.module.function --lang python --strict-provenance
sirius sigs --lang cpp --compact --budget 800
sirius impact include/widget.hpp:12 --lang cpp --strict-provenance --compact
```

Use a qualified name for a nested declaration, such as `graph.North.send.encode` in Python or `app::Mode::Open` in C++. For ambiguous names, use a symbol ID from `explain` or a unique `file:line`. This also works for overloads, separate declarations and definitions, and Python property accessors.

Plain `explain` accepts the same `file:line` anchors. Its `ast_only` count estimates name occurrences in files of the same language. It can include unrelated names and miss aliases. Before changing a signature, use `impact --strict-provenance` or `explain --with-impact --strict-provenance` to resolve references. Check `total_references` and any budget omissions before treating the displayed list as exhaustive.

## Scope of the preview

Static queries read regular files relative to the bound workspace. Python uses the reference adapter's scan rules. Tree-sitter reads C++ syntax across preprocessor branches. Parse warnings mark results incomplete. Both adapters keep `sigs` compact and expose additional declarations to `explain` and `impact`.

Impact takes a fresh, descriptor-read snapshot, mounts it read-only at `/work`, and runs each backend in an isolated filesystem and network namespace. Each process can read the system toolchain under `/usr` (excluding `/usr/local`) and explicitly mounted backend files. It has private temporary storage. Each query includes test sources. The semantic snapshot is limited to 4,096 files, 8 MiB per file, and 64 MiB total. Version-control metadata, virtual environments (recognized by `pyvenv.cfg` and an interpreter, or the names `.venv` and `venv`), Python caches, `target` and `node_modules` are excluded.

Unreadable inputs and symlinks cause an unresolved result. Python impact makes one exception for a direct relative link to an in-workspace directory independently scanned in full and containing no Python inputs or project configuration. The scanner never follows the link. C++ keeps the stricter rule because includes can have arbitrary filenames.

### Python

Project lint preferences do not control semantic impact. The adapter removes boolean or severity-valued `report*` settings and the boolean `strictListInference`, `strictDictionaryInference`, `strictSetInference` and `strictParameterNoneValue` settings from its private copy. This applies to base configurations and execution environments too. Import validation stays enabled. Path lists such as `strict` and `ignore`, project-selected interpreters, virtual environments, stub overrides and `defineConstant` remain unsupported.

Lookup includes nested classes and functions, methods, and simple annotated class fields such as `score: int`. Dynamic attributes assigned only through `self` have no independent field anchor. Impact groups references by their lexical scope and declaration line. Decorator expressions belong to the decorated declaration. Pyright can report other declarations of the same binding, including a property's other accessor.

The preview supports one root Pyright project, JSON with comments and trailing commas, relative extra paths and workspace-relative execution environments. A root `pyrightconfig.json` or `[tool.pyright]` can extend JSON or JSONC files within the workspace. Pyright resolves each file’s relative paths in its original directory. Cycles, missing files, paths outside the workspace and chains longer than 16 configurations fail closed. The project's `include` and `exclude` rules select eligible targets. Pyright validates and searches every staged Python file, including scripts under dot-directories. Both checks use the same snapshot and both must succeed. Diagnostic suppression comments are removed only in the private snapshot. Syntax errors, unresolved imports, unsupported configuration and a sibling `.pyi` shadowing the target or a re-export yield `workspace_unresolved`. Ordinary type mismatches do not block name resolution. Pyright evaluates `sys.platform` checks for the platform it runs on unless the project sets `pythonPlatform`. A project that imports names defined only on another platform can set it to `"All"`. The snapshot does not reproduce a host virtual environment. Results cover statically resolvable references.

### C++

Alongside named functions, methods and types, lookup covers ordinary data members, named enum values, `using` aliases and simple `typedef` declarations. For a declaration such as `int x, *y, z[3]`, the signature of `z` is `int z[3]`. Each impact query rereads the compilation database, including when only compiler flags changed.

Each discovered `.cc`, `.cpp` and `.cxx` file needs at least one compile command. Each command must name that input exactly once. Sirius skips CMake's versioned `CompilerIdCXX/CMakeCXXCompilerId.cpp` probe. Generated application sources still need commands. In mixed builds, the adapter also indexes listed `.c` units so references to shared declarations remain visible. It requires at least one C++ unit. Standalone C discovery is outside the adapter's scope.

Use the canonical name `operator==` for a declaration spelled `operator ==`. The signature preserves the original spelling. Common debug, diagnostic color, visibility, section and sanitizer flags are accepted. Sanitizers are passed to Clang because they change feature-test macros. Options that only enable warnings or turn them into errors are ignored, since they cannot change name binding. For explicit include paths outside the workspace, the adapter accepts only `-isystem /usr/include` and absolute `-isystem` paths below it. These use the existing read-only mount. Clang retains its normal include search order.

Sirius extracts supported flags from each command and uses libclang to index the source and its included headers, up to four units at a time. It never launches a build command from the database. The same source can be compiled with different definitions, include paths and language standards. Each distinct configuration must parse successfully. Results describe the Clang interpretation of these commands. Compiler-specific extensions, external include paths, additional clangd settings and unsupported flags can yield `workspace_unresolved`.

Impact reports the union of distinct reference locations across the compilation database. A shared inline call appears once even when several translation units include it. A single call site can refer to different overloads in separate targets and appear in both queries. Dependent overloads count when Clang binds an instantiation. Headers outside the compilation graph are reported in warnings.

The adapter matches Clang symbol identities through shared declaration sites. If one anchor has conflicting identities or independent declarations cannot be connected, the query fails closed. A compilation database omits the link step. When different implementations share one declaration, query that declaration for all callers. The adapter cannot assign individual callers to a particular linked implementation. C++ provides navigation only. `trust` and `review` list missing operations under `coverage_gaps`.

## Verification

With CMake, Ninja, a C++ compiler and both backends installed, the CLI on `PATH` (or `SIRIUS_BIN` pointing to its absolute path), and the Python environment active:

```sh
python -m unittest discover -v -s adapters/tests
```

The tests run the CLI and real backends. A CMake fixture compiles and runs two executables that bind a shared call to different overloads. They cover renamed imports, shadowing stubs, C++ overloads and generated files, edits between queries, token budgets, legitimate zero-reference targets, incomplete project graphs, missing backends and coverage reporting in mixed workspaces.
