# Benchmark setup and verification

The fixture repositories are shallow detached checkouts of the public commits in [tasks.json](tasks.json). Put the checkouts under an expendable directory as `ripgrep/` and `cobra/`. Build Sirius CLI and its Go companion with the same language toolchains used for the benchmark. Keep the answer keys outside the target workspaces.

## Build and check the fixtures

```bash
cargo build --release --locked -p sirius-cli
go -C go-helper build -o sirius-go-helper .
mkdir -p "$bench_dir/cache/"{ripgrep-target,go-build,go-mod}
export CARGO_TARGET_DIR="$bench_dir/cache/ripgrep-target"
export GOCACHE="$bench_dir/cache/go-build"
export GOMODCACHE="$bench_dir/cache/go-mod"
export GOTOOLCHAIN=local
cargo fetch --locked --manifest-path "$bench_dir/ripgrep/Cargo.toml"
cargo test --locked --manifest-path "$bench_dir/ripgrep/Cargo.toml" -p ripgrep -p grep-searcher
go -C "$bench_dir/cobra" test ./...
```

These tests passed with Rust and `rust-analyzer` 1.97.0 and Go 1.22.2. Cargo fetched the entire lockfile before the measured runs. With only the dependencies needed for `cargo test` cached, offline Cargo metadata failed because `cc 1.11.3` was unavailable. At the time, a Sirius strict-provenance call returned `lsp_resolved` and zero references. After the locked dependency fetch, independent `rust-analyzer` and Sirius both found all four callers. Sirius now verifies Cargo dependency resolution for strict lookup and returns `workspace_unresolved` in this case. The offline regression test also covers a warmed analyzer after a manifest change and a genuine zero-reference declaration in a healthy workspace. [Cargo resolution check](../../crates/sirius-rust/src/cargo_metadata.rs#L67) · [Regression test](../../crates/sirius-cli/tests/integration.rs#L110)

## Check the independent answers

```bash
python3 eval/external-2026-12/rust-oracle.py "$bench_dir" |
  diff -u eval/external-2026-12/rust-oracle-sites.json -
diff -u \
  <(jq -S '.["go-cobra-callers"].expected' eval/external-2026-12/tasks.json) \
  <(go run eval/external-2026-12/cobra-oracle.go "$bench_dir/cobra" | jq -S .)
```

The Rust oracle queries `textDocument/references` directly and matches the four file and line pairs. A manual source audit identifies their enclosing functions and filters unrelated methods named `search_path`. The Cobra oracle resolves direct calls through `go/types` over the root package and its same-package tests. It returns the definition and 11 call sites.

## Repeat the live comparison

After the Cargo metadata check, confirm that Sirius returns four references. To measure a warm Rust workflow, verify broker reuse from the same execution environment as the measured calls and record the analyzer timing for each run. A host prewarm can succeed while the Codex workspace sandbox is denied access to the socket. The recorded comparison used a populated Cargo cache and cold analyzer lookups in Codex. [Sandbox replay and analysis](ripgrep-analysis.md)

```bash
install -d -m 0700 "$bench_dir/cache/sirius"
XDG_CACHE_HOME="$bench_dir/cache" CARGO_NET_OFFLINE=true \
  target/release/sirius impact --root "$bench_dir/ripgrep" \
  'Searcher::search_path' --lang rust --strict-provenance

python3 eval/external-2026-12/run.py "$bench_dir" "$output_dir" \
  --go-helper go-helper/sirius-go-helper --workers 4
```

The driver runs Codex CLI in fresh ephemeral sessions, with the checkout as the working directory. It disables login shells, plugins, Apps, and configured MCP servers. It uses a fixed shuffle and the same model, reasoning effort, and JSON answer schema in both arms. The Sirius arm points to the built helper explicitly. The raw shell can use standard search and inspection commands. The Sirius arm can verify tool output using those same commands. The driver logs full turn events under its output directory and grades definitions and caller sets against the independently checked answer keys.
