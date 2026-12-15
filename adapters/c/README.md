# sirius-c

First-party C language adapter (`sirius.adapter.v1`) for [Sirius](https://github.com/Univeracity/sirius).

Provides `sigs`, `lookup`, and `impact` (`compiler_verified` via libclang), and supplies declarations to `explain`. Shares the compilation-database engine and `sirius-cpp-index` libclang helper with [`sirius-cpp`](https://pypi.org/project/sirius-cpp/).

## Install

Requires Python 3.11+ and Sirius 0.5.1 or newer.

```sh
pip install sirius-c
```

This installs `sirius-adapter-c` (and pulls in `sirius-cpp`, `sirius-cpp-build-index`, `sirius-python`, `tree-sitter`, and `tree-sitter-c`). Verify conformance with:

```sh
sirius adapter-test "$(command -v sirius-adapter-c)"
```

## Semantic `impact` backend (Linux)

Static operations (`sigs`, `lookup`, `explain`) work out of the box on Linux and macOS.

For **semantic `impact`**, use Linux with unprivileged `bubblewrap` (`bwrap`) and the shared `sirius-cpp-index` helper built from matching Clang + libclang packages under `/usr` (LLVM 14 or LLVM 18):

```sh
mkdir -p "$HOME/.local/bin"
sirius-cpp-build-index /usr/lib/llvm-18 "$HOME/.local/bin/sirius-cpp-index"
```

Keep `sirius-cpp-index` on `PATH` or set `SIRIUS_C_INDEX` / `SIRIUS_CPP_INDEX` to its absolute path. C impact requires one `compile_commands.json` in the workspace (for CMake, pass `-DCMAKE_EXPORT_COMPILE_COMMANDS=ON`; for Make/Autotools, tools such as `bear -- make` emit a compatible compilation database).

Mixed builds must list every C and C++ translation unit. For a workspace with only `.h` files, pass `--lang c` for static C queries.

See [adapters/README.md](https://github.com/Univeracity/sirius/blob/main/adapters/README.md) in the Sirius repository for full compilation-database, isolation, and verification details.

## License

Apache-2.0. See `LICENSE` and `NOTICE`.
