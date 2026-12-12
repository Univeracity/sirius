# sirius-python

First-party Python language adapter (`sirius.adapter.v1`) for [Sirius](https://github.com/Univeracity/sirius).

Provides `sigs`, `lookup`, `trust`, `holes`, and `impact` (`lsp_resolved` via Pyright), and supplies declarations to `explain`.

## Install

```sh
pip install sirius-python
```

This installs `sirius-adapter-python` onto `PATH` with zero third-party Python dependencies. Verify conformance with:

```sh
sirius adapter-test "$(command -v sirius-adapter-python)"
```

## Semantic `impact` backend (Linux)

Static operations (`sigs`, `lookup`, `trust`, `holes`, `explain`) work out of the box on Linux and macOS.

For **semantic `impact`**, use Linux with unprivileged `bubblewrap` (`bwrap`), Node.js, and the Pyright npm package (tested with `pyright@1.1.403`):

- Put `pyright-langserver` on `PATH` or set `SIRIUS_PYRIGHT_DIR` to the absolute installed Pyright package directory containing `langserver.index.js`.
- Optionally set `SIRIUS_PYRIGHT_STUB_DIR` to an absolute, operator-controlled directory of regular `.pyi` type stubs.
- Optionally set `SIRIUS_PYRIGHT_PARALLEL=1` to run project validation concurrently with the language server.

See [adapters/README.md](https://github.com/Univeracity/sirius/blob/main/adapters/README.md) in the Sirius repository for full configuration, isolation, and verification details.

## License

Apache-2.0. See `LICENSE` and `NOTICE`.
