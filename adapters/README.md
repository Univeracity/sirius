# Python, C++, C#, and C adapters (`sirius-python`, `sirius-cpp`, `sirius-csharp`, `sirius-c`)

All four preview adapters are available from PyPI. C# and C require Sirius 0.5.0 or newer. Python and C# provide `sigs`, `lookup`, `trust`, `holes`, and `impact`. C++ and C provide `sigs`, `lookup`, and `impact`. All supply declarations to `explain`. Python references carry `lsp_resolved` provenance; C++, C#, and C references carry `compiler_verified`. References may include imports and other uses as well as calls.

## Install from PyPI (Python 3.11+)

```sh
pip install sirius-python   # installs sirius-adapter-python (pure Python, zero dependencies)
pip install sirius-cpp      # installs sirius-adapter-cpp and sirius-cpp-build-index
pip install sirius-csharp   # installs sirius-adapter-csharp and sirius-csharp-build-index
pip install sirius-c        # installs sirius-adapter-c, plus sirius-cpp for its shared helper
```

Verify conformance:

```sh
sirius adapter-test "$(command -v sirius-adapter-python)"
sirius adapter-test "$(command -v sirius-adapter-cpp)"
sirius adapter-test "$(command -v sirius-adapter-csharp)"
sirius adapter-test "$(command -v sirius-adapter-c)"
```

## Run from a checkout

From a Sirius checkout root, in a shell with a dedicated Python virtual environment active:

```sh
python -m pip install -r adapters/cpp/requirements.txt -r adapters/csharp/requirements.txt -r adapters/c/requirements.txt
export PATH="$PWD/adapters/python:$PWD/adapters/cpp:$PWD/adapters/csharp:$PWD/adapters/c:$PATH"
sirius adapter-test "$PWD/adapters/python/sirius-adapter-python"
sirius adapter-test "$PWD/adapters/cpp/sirius-adapter-cpp"
sirius adapter-test "$PWD/adapters/csharp/sirius-adapter-csharp"
sirius adapter-test "$PWD/adapters/c/sirius-adapter-c"
```

For a local wheel installation, run `python -m pip install ./adapters/python ./adapters/cpp ./adapters/c ./adapters/csharp` in a fresh virtual environment. Install them together: each package pins companions of the same version, and earlier releases lack modules that C and C# need.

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

Keep the helper on `PATH` or set `SIRIUS_CPP_INDEX` (or `SIRIUS_C_INDEX` for C) to its absolute path. Static queries work without it. Both C++ and C impact share this helper and require one `compile_commands.json` in the workspace. For CMake, enable `-DCMAKE_EXPORT_COMPILE_COMMANDS=ON` with a generator such as Ninja.
- **C#.** Install a .NET SDK (.NET 8 or newer) with its `Microsoft.NETCore.App.Ref` reference assembly pack. Build the local Roslyn helper once using `sirius-csharp-build-index` (installed by `sirius-csharp`) or `adapters/csharp/build-index.sh` from a trusted checkout. It compiles offline directly against the SDK's bundled `Roslyn/bincore` assemblies with zero NuGet downloads:

```sh
mkdir -p "$HOME/.local/lib/sirius"
export SIRIUS_CSHARP_INDEX="$HOME/.local/lib/sirius/sirius-csharp-index.dll"
sirius-csharp-build-index /usr/lib/dotnet "$SIRIUS_CSHARP_INDEX"
```

  - Static operations (`sigs`, `lookup`, `trust`, `holes`, `explain`) work without a .NET SDK.
  - For external `<PackageReference>` dependencies, set `SIRIUS_CSHARP_REF_DIR` to an absolute, operator-controlled directory of regular `.dll` reference assemblies (no symlinks).

In the target workspace:

```sh
sirius sigs --lang python --compact --budget 800
sirius impact package.module.function --lang python --strict-provenance
sirius sigs --lang cpp --compact --budget 800
sirius impact include/widget.hpp:12 --lang cpp --strict-provenance --compact
sirius sigs --lang csharp --compact --budget 800
sirius impact Lib.Tax.Compute --lang csharp --strict-provenance --compact
sirius sigs --lang c --compact --budget 800
sirius impact include/api.h:14 --lang c --strict-provenance --compact
```

Use a qualified name for a nested declaration, such as `graph.North.send.encode` in Python or `app::Mode::Open` in C++. For ambiguous names, use a symbol ID from `explain` or a unique `file:line`. This also works for overloads, separate declarations and definitions, and Python property accessors.

Plain `explain` accepts the same `file:line` anchors. Its `ast_only` count estimates name occurrences in files of the same language. It can include unrelated names and miss aliases. Before changing a signature, use `impact --strict-provenance` or `explain --with-impact --strict-provenance` to resolve references. Check `total_references` and any budget omissions before treating the displayed list as exhaustive.

## Scope of the preview

Static queries read regular files relative to the bound workspace. Python uses the reference adapter's scan rules. Tree-sitter reads C++ syntax across preprocessor branches. Parse warnings mark results incomplete. Both adapters keep `sigs` compact and expose additional declarations to `explain` and `impact`.

Impact takes a fresh, descriptor-read snapshot, mounts it read-only at `/work`, and runs each backend in an isolated filesystem and network namespace. Each process can read the system toolchain under `/usr` (excluding `/usr/local`) and explicitly mounted backend files. It has private temporary storage. Each query includes test sources. The snapshot allows up to 4,096 files with content, 8 MiB per file, and 64 MiB total. Version-control metadata, virtual environments (recognized by `pyvenv.cfg` and an interpreter, or the names `.venv` and `venv`), Python caches, `target` and `node_modules` are excluded.

Unreadable inputs and symlinks cause an unresolved result. Python impact makes one exception for a direct relative link to an in-workspace directory independently scanned in full and containing no Python inputs or project configuration. The scanner never follows the link. C# also accepts a direct link when both the link name and the independently inspected regular file are irrelevant to the scan. C and C++ retain the stricter rule because includes can have arbitrary filenames.

### Python

Project lint preferences do not control semantic impact. The adapter removes boolean or severity-valued `report*` settings and the boolean `strictListInference`, `strictDictionaryInference`, `strictSetInference` and `strictParameterNoneValue` settings from its private copy. This applies to base configurations and execution environments too. Import validation stays enabled. Path lists such as `strict` and `ignore`, project-selected interpreters, virtual environments, stub overrides and `defineConstant` remain unsupported.

Lookup includes nested classes and functions, methods, and simple annotated class fields such as `score: int`. Dynamic attributes assigned only through `self` have no independent field anchor. Impact groups references by their lexical scope and declaration line. Decorator expressions belong to the decorated declaration. Pyright can report other declarations of the same binding, including a property's other accessor.

The preview supports one root Pyright project, JSON with comments and trailing commas, relative extra paths and workspace-relative execution environments. A root `pyrightconfig.json` or `[tool.pyright]` can extend JSON or JSONC files within the workspace. Pyright resolves each file’s relative paths in its original directory. Cycles, missing files, paths outside the workspace and chains longer than 16 configurations fail closed. The project's `include` and `exclude` rules select eligible targets. Pyright validates and searches every staged Python file, including scripts under dot-directories. Both checks use the same snapshot and both must succeed. Diagnostic suppression comments are removed only in the private snapshot. Syntax errors, unresolved imports, unsupported configuration and a sibling `.pyi` shadowing the target or a re-export yield `workspace_unresolved`. Ordinary type mismatches do not block name resolution. Pyright evaluates `sys.platform` checks for the platform it runs on unless the project sets `pythonPlatform`. A project that imports names defined only on another platform can set it to `"All"`. The snapshot does not reproduce a host virtual environment. Results cover statically resolvable references.

### C++

Alongside named functions, methods and types, lookup covers ordinary data members, named enum values, `using` aliases and simple `typedef` declarations. For a declaration such as `int x, *y, z[3]`, the signature of `z` is `int z[3]`. Each impact query rereads the compilation database, including when only compiler flags changed.

Each discovered `.cc`, `.cpp` and `.cxx` file needs at least one compile command. Each command must name that input exactly once. Sirius skips CMake's versioned `CompilerIdCXX/CMakeCXXCompilerId.cpp` probe. Generated application sources still need commands. In mixed builds, every discovered `.c` unit also needs a command so references to shared declarations remain visible. It requires at least one C++ unit. Standalone C discovery is outside the adapter's scope.

Use the canonical name `operator==` for a declaration spelled `operator ==`. The signature preserves the original spelling. Common debug, diagnostic color, visibility, section and sanitizer flags are accepted. Sanitizers are passed to Clang because they change feature-test macros. Options that only enable warnings or turn them into errors are ignored, since they cannot change name binding. For explicit include paths outside the workspace, the adapter accepts only `-isystem /usr/include` and absolute `-isystem` paths below it. These use the existing read-only mount. Clang retains its normal include search order.

Sirius extracts supported flags from each command and uses libclang to index the source and its included headers, up to four units at a time. It never launches a build command from the database. The same source can be compiled with different definitions, include paths and language standards. Each distinct configuration must parse successfully. Results describe the Clang interpretation of these commands. Compiler-specific extensions, external include paths, additional clangd settings and unsupported flags can yield `workspace_unresolved`.

Impact reports the union of distinct reference locations across the compilation database. A shared inline call appears once even when several translation units include it. A single call site can refer to different overloads in separate targets and appear in both queries. Dependent overloads count when Clang binds an instantiation. Headers outside the compilation graph are reported in warnings.

The adapter matches Clang symbol identities through shared declaration sites. If one anchor has conflicting identities or independent declarations cannot be connected, the query fails closed. A compilation database omits the link step. When different implementations share one declaration, query that declaration for all callers. The adapter cannot assign individual callers to a particular linked implementation. C++ provides navigation only. `trust` and `review` list missing operations under `coverage_gaps`.

C and C++ separately inventory up to 32,768 other regular files with at most 4 MiB of relative path names. This lets Clang evaluate `__has_include` in a large build tree without reading unrelated object files. When Clang includes a fragment such as `steps.inc` or an extensionless header, the adapter reads it through the confined workspace walker and reruns the index with its actual contents. These inputs count toward the content limits across all passes. Exceeding either budget returns `workspace_unresolved`. Keep generated inputs inside the scanned tree.

### C

The C adapter (`sirius-c`) shares the compilation-database parser, flag sanitizer, parallel libclang runner, and `sirius-cpp-index` helper with `sirius-cpp`. It parses `.c` and `.h` files with `tree-sitter-c` (byte-preservingly masking simple `#ifdef __cplusplus ... #endif` `extern "C"` header guards during static extraction) and runs Clang in C mode (`-x c`) on `.c` units.

Pure C and pure C++ workspaces route `.h` to their active adapter. When only headers with the `.h` extension are present, automatic discovery prefers C++ if installed. Use `--lang c` for C-specific parsing. A header-only workspace supports static queries. Semantic queries need a compilation database and a translation unit.

Both adapters index C and C++ callers in mixed builds. Each `.c` file needs a C driver (`cc`, `gcc` or `clang`), excluding CMake’s compiler identification probes. Matching declarations at the same shared header anchor appear once in automatic lookup. Select `--lang c` or `--lang cpp` for a parser-specific view. C lookup includes function-pointer typedefs and fields. C provides navigation only.

### C#

The C# adapter (`sirius-csharp`) provides `sigs`, `lookup`, `trust`, `holes`, and `impact` (also accepting `--lang c#`). Static queries use `tree-sitter-c-sharp` and skip `bin/` and `obj/` build output directories. `trust` reports `unsafe`/`fixed`/`stackalloc`, P/Invoke (`[DllImport]`, `[LibraryImport]`, `extern`, `Marshal`, `NativeLibrary`), `Process.Start`/`ProcessStartInfo`, network/filesystem APIs, `Environment.Exit`/`FailFast`, and dynamic assembly loading (`Assembly.Load*`, `AssemblyLoadContext`). In `.csproj`/`.props`/`.targets` files it reports `<Exec>`, `<UsingTask>`, `<Import>`, `<Analyzer>` and property functions that read files. `holes` reports `throw new NotImplementedException(...)` as a statement or an expression, and `TODO`/`FIXME`/`HACK`/`sirius:hole` comments.

Semantic `impact` uses the nearest `Directory.Build.props` and compiles each SDK-style project and target framework separately with Roslyn in the read-only Linux sandbox. **Debug is the default.** Set `SIRIUS_CSHARP_CONFIGURATION=Release` to query Release instead. Use an installed .NET 8 or newer reference pack for each plain framework such as `net8.0` or `net10.0`. Platform-specific targets are unsupported.

References include calls that language constructs make without naming the member: `foreach`, `await`, `using`, deconstruction, collection initializers and expressions, query syntax, index, range and list patterns, `fixed`, interpolated string handlers and implicit base constructors. Each is reported at the construct. `nameof(Type.Method)` counts for every overload, as does a call with a `dynamic` argument for every overload it could reach. Members reached through a `dynamic` receiver, reflection or documentation comments are not reported.

Only projects that compile the target's file, the projects that depend on them, and what those need are compiled. A package or compiler error in an unrelated project doesn't block a query. Every project file must still be readable by the planner. Project references flow transitively unless `DisableTransitiveProjectReferences` is set. `InternalsVisibleTo` items and the `Microsoft.AspNetCore.App` framework reference are supported.

Razor files (`.cshtml`, `.razor`) are not analyzed. If one in a relevant web project mentions the target's name, or the target can be used without naming it (an operator, or `Dispose`), the query returns `workspace_unresolved`. The message points to the Razor file.

The planner supports quoted `==` and `!=` tests of `$(TargetFramework)` and `$(Configuration)`, conditional items and properties, and appending to `$(DefineConstants)`. A project can replace SDK defaults such as `TRACE`. Static signatures include conditional branches. Semantic queries require an active declaration at the exact source position.

The planner skips selected package metadata, source provenance and restore bookkeeping, including conditional version defaults and `None` or `Content` leaves marked `Pack="true"`. It never evaluates their conditions or expands their values. A condition on a group that also selects sources, dependencies or compiler settings must still be supported. Using a package property in a compiler input also requires a supported expansion.

Sirius never runs project MSBuild targets or NuGet restores. Unsupported conditions, expansions, imports, custom targets, unresolved references, orphan sources and compiler errors yield `workspace_unresolved`. Each project must compile with its declared output type. Results combine distinct reference positions across the successfully compiled targets, including bound compound operators and conditional indexer access. Trust checks follow using aliases and static imports within the scanned sources and remain advisory.

## Verification

With CMake, Ninja, a C++ compiler, a .NET SDK (8.0+), and all backends installed, the CLI on `PATH` (or `SIRIUS_BIN` pointing to its absolute path), and the Python environment active:

```sh
python -m unittest discover -v -s adapters/tests
```

The tests run the CLI and real backends. The .NET tests build a test-owned fixture in Debug and Release and compare its active branches with Sirius. Install both .NET 8 and 10 to run the multi-target test. A CMake fixture compiles and runs two executables that bind a shared call to different overloads. They cover renamed imports, shadowing stubs, C++ overloads and generated files, edits between queries, token budgets, legitimate zero-reference targets, incomplete project graphs, missing backends and coverage reporting in mixed workspaces.
