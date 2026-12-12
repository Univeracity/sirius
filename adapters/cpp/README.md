# sirius-cpp

First-party C++ language adapter (`sirius.adapter.v1`) for [Sirius](https://github.com/Univeracity/sirius).

Provides `sigs`, `lookup`, and `impact` (`compiler_verified` via libclang), and supplies declarations to `explain`.

## Install

```sh
pip install sirius-cpp
```

This installs `sirius-adapter-cpp` and `sirius-cpp-build-index` onto `PATH` (along with `sirius-python`, `tree-sitter`, and `tree-sitter-cpp`). Verify conformance with:

```sh
sirius adapter-test "$(command -v sirius-adapter-cpp)"
```

## Semantic `impact` backend (Linux)

Static operations (`sigs`, `lookup`, `explain`) work out of the box on Linux and macOS.

For **semantic `impact`**, use Linux with unprivileged `bubblewrap` (`bwrap`) and matching Clang + libclang development packages under `/usr` (LLVM 14 or LLVM 18). Build the local helper once:

```sh
mkdir -p "$HOME/.local/bin"
sirius-cpp-build-index /usr/lib/llvm-18 "$HOME/.local/bin/sirius-cpp-index"
```

Keep `sirius-cpp-index` on `PATH` or set `SIRIUS_CPP_INDEX` to its absolute path. C++ impact requires one `compile_commands.json` in the workspace (for CMake, pass `-DCMAKE_EXPORT_COMPILE_COMMANDS=ON`).

See [adapters/README.md](https://github.com/Univeracity/sirius/blob/main/adapters/README.md) in the Sirius repository for full compilation-database, isolation, and verification details.

## License

Apache-2.0. See `LICENSE` and `NOTICE`.
