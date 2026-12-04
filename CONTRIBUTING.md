# Contributing to Sirius

Thank you for your interest in contributing to Sirius.

## Architecture Overview

Sirius is a compact code intelligence layer (`sirius.code.v1`) for coding agents with bundled Rust and Go adapters, a first-party TypeScript adapter (`adapters/typescript`), and the `sirius.adapter.v1` external adapter protocol:

- `crates/sirius-core` — shared protocol types, `SiriusEngine` in-process execution core, `sirius.adapter.v1` external plugin bridge, workspace root discovery, token budgeting, `.sirius.toml` config parsing, atomic multiset snapshot storage, session caching, Git diff parsing, and diagnostic enrichment.
- `crates/sirius-rust` — Rust adapter (`syn` AST extraction, `cargo check`/`test` with reverse-dep traversal, `rust-analyzer` on-demand LSP + singleton multiplexed Unix-socket broker daemon, trust/holes/profile checks).
- `crates/sirius-go` — Go adapter delegating semantic AST/`go/types` queries to `go-helper/sirius-go-helper`, plus `go vet`/`go test` (with reverse-dep traversal)/`gofmt` integration.
- `go-helper` — zero-external-dependency Go companion binary built exclusively on the Go standard library (`go/parser`, `go/ast`, `go/types`, `go/importer`).
- `adapters/typescript` — first-party standalone `sirius.adapter.v1` TypeScript adapter (`sirius-adapter-typescript`, Node 20+) using its own bundled `typescript` compiler for AST (`sigs`, `lookup`, `trust`, `holes`) and semantic (`check`, `impact`) queries.
- `crates/sirius-cli` — `sirius` CLI binary formatting `SiriusEngine` reports and end-to-end integration tests.
- `crates/sirius-mcp` — `sirius-mcp` in-process stdio JSON-RPC 2.0 MCP server executing `SiriusEngine` directly, with stdio e2e integration tests.
- `crates/sirius-eval` — offline benchmark and live-agent evaluation harness.

Design rationale and protocol details live in [docs/design-v0.2.md](docs/design-v0.2.md).

## Prerequisites

- Rust toolchain (`rustc`, `cargo`, `clippy`, `rustfmt`, `rust-analyzer`, and `rust-src`)
- Go 1.22+
- Node 20 LTS+ (only needed when developing or testing `adapters/typescript`)

## Building and Testing

Build the Go companion helper first (required by Go adapter tests and integration tests):

```bash
cd go-helper
go test -v ./...
go build -o sirius-go-helper .
cd ..
```

Run the full Rust verification suite:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

If developing in an offline environment with a populated Cargo cache, add `--offline` to each `cargo` invocation.

## Adding a Language Adapter (`sirius.adapter.v1`)

Third-party languages (Python, TypeScript, C++, C#, etc.) do not require forking Sirius. Implement the NDJSON stdin/stdout protocol documented in [docs/ADAPTER-SPEC.md](docs/ADAPTER-SPEC.md) (see [examples/sirius-adapter-python](examples/sirius-adapter-python) for a pure-stdlib reference), name your executable `sirius-adapter-<lang>` on `$PATH` (or register `[adapters.<lang>]` in `.sirius.toml`), and verify it with:

```bash
sirius adapter-test /path/to/sirius-adapter-<lang> --human
```

## Quality Gates

Every change should satisfy all CI checks before opening a pull request:

1. `cd go-helper && go test ./... && go build -o sirius-go-helper .`
2. `cargo fmt --all --check`
3. `cargo clippy --workspace --all-targets -- -D warnings`
4. `cargo test --workspace`
5. `./target/debug/sirius profile check --human` (must pass with `0` violations against `.sirius.toml`)
6. `./target/debug/sirius adapter-test ./examples/sirius-adapter-python --human`
7. `./target/debug/sirius-eval validate --suite eval/pilot-suite.json`

## Code Standards

- **No `.unwrap()` or `.expect()` in non-test Rust code**: Sirius dogfoods its own `.sirius.toml` dialect profile (`forbid_unwrap_in_non_test = true`, `forbid_expect_in_non_test = true`, `forbid_wildcard_imports = true`). Propagate errors with `?` or structured `SiriusErrorEnvelope` outputs.
- **Explicit provenance**: Never present AST/heuristic fallbacks as compiler- or LSP-verified facts. Always set `Provenance` accurately and honor `--strict-provenance`.
- **Fail closed**: Malformed `.sirius.toml`, invalid flags, missing snapshots (`reset_required`), or helper protocol errors must return structured JSON errors with a nonzero exit code.
- **Minimal dependencies**: Prefer standard library implementations (especially in `go-helper`, which intentionally has zero third-party Go modules).
