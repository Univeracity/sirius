---
name: sirius
description: Use Sirius (sirius CLI or sirius-mcp) for bounded, compiler- and LSP-verified navigation, cross-file caller impact, causal diagnostic deltas, swarm lane scoping, and diff-scoped PR governance across bundled Rust and Go, the first-party TypeScript adapter, and sirius.adapter.v1 language plugins.
---

# Sirius — Compact Code Intelligence for Coding Agents

Use Sirius to replace noisy repo greps, multi-slice file reads, and full compiler log dumps with compact, provenance-tagged semantic outputs (`sirius.code.v1`) across bundled Rust and Go intelligence, the first-party TypeScript adapter (`sirius-adapter-typescript`), and external `sirius.adapter.v1` language adapters.

## When to Use Sirius (and When to Skip It)

**Use Sirius when:**
- Exploring an unfamiliar or large (>5k LOC) Rust, Go, or TypeScript repository (`sigs`).
- Finding exact cross-file/cross-package callers or affected tests before changing a symbol (`explain <SYM> --with-impact --strict-provenance` or `impact <SYM>`).
- Iterating on compile/vet/test failures across multiple turns (`check --since <SNAP>` / `test --affected` / `--session <ID>`).
- Working in parallel or in a swarm lane (`--scope <PATH>` / `$SIRIUS_SCOPE` + `file_sha256` freshness checks).
- Running a diff-scoped pre-PR governance check (`review`, `trust --diff`, `profile check`, `holes`).

**Skip Sirius when:**
- Editing 1–2 small files already in context where raw `Read` + `cargo`/`go` is faster and cheaper.
- Building a small greenfield project (<500 LOC) from scratch—run `sirius profile init` once at setup and `sirius review --fail-on-holes` once as a pre-commit gate instead of calling `sigs`/`explain` every turn.

## CLI vs. MCP Selection

- Use the registered `sirius_impact` or `sirius_explain` tool for Rust semantic lookups in sandboxed Codex sessions. On Linux, the stdio server can reach the warm broker when the shell cannot connect to its Unix socket.
- Use a workspace-relative Rust `file:line` when you already know the declaration location. Sirius can resolve Cargo-qualified re-exports when the source index misses.
- Use the CLI for short lookups when shell access includes the required toolchain and broker. In hosts without shell access, use MCP.

## Core Command Recipes

All commands output compact JSON by default; add `--text` (alias: `--human`) for dense plain text (~3–4× more symbols per token than verbose JSON on `sigs`), or `--compact` on `sigs` / `impact` (and MCP `compact: true`) for file- or declaration-grouped JSON.

```bash
# 1. Orient in a codebase or subdirectory (token-budgeted API skeletons)
sirius sigs [SCOPE] --budget 1200 --text

# 2. Inspect a symbol + exact semantic callers & affected tests in one call
sirius explain <SYMBOL> --with-impact --strict-provenance --text

# 3. Callers/references only (Rust rust-analyzer LSP, Go go/types, or TypeScript compiler)
sirius impact <SYMBOL> --compact --strict-provenance --text

# 4. Normalized compile/vet diagnostics with patches + causal deltas
sirius check --text
sirius check --since SNAP-<id> --text
# Fast crate/package-only iteration (skips unrelated sibling workspace crates):
sirius check --scope crates/my-cli --package-only --text   # or: sirius check -p my-cli --text

# 5. Diff-scoped tests (with transitive reverse-dependency traversal)
sirius test --affected --text

# 6. Diff-scoped advisory hazards, typed holes, and dialect profile
sirius trust --diff --base origin/main --text
sirius holes --text
sirius profile check --text            # add -p my-cli to lint one Cargo package (also works with review)

# 7. Single-command PR governance summary (trust --diff + profile + holes)
sirius review --base origin/main --format markdown
```

## Multi-Turn Sessions & Parallel Swarm Lanes

- **CLI session delta cache:** Set `SIRIUS_SESSION=<id>` (or pass `--session <ID>`) to elide unchanged outputs (`unchanged: true`) and auto-chain `check`/`test` `--since` snapshots. Pass `--fresh` whenever you need the full un-elided payload.
- **Swarm lane isolation:** Pass repeatable workspace-relative `--scope <PATH>` (or `SIRIUS_SCOPE=crates/a,crates/b`) on `sigs`, `check`, `test`, `trust`, `holes`, `profile`, and `review` so findings and targets stay restricted to your lane (`check --package-only` and `test --scope` execute package-scoped Cargo/Go runs; `profile check --scope` and `review --scope` filter reported findings after a workspace-wide Rust lint; add `--package-only` or `-p <crate>` to lint only those Cargo packages).
- **Partial AST scans:** If `sigs`/`trust`/`holes`/`review` returns `incomplete: true`, some files could not be read or parsed—do **not** treat it as a complete clean pass; inspect `warnings`. For `check`/`test` statuses, see **Fail-closed statuses** below.
- **Concurrent edits:** `explain` and `impact` emit `file_sha256` anchors—if a shared file changes mid-flight, re-read before patching.
- **MCP sessions:** Legacy sessions can elide unchanged results per connection. Modern MCP returns full results and supports explicit `since` for `check` and `test`.
- **Broker daemon:** Rust `impact` auto-starts a shared `rust-analyzer` broker when it can reach the socket. Check it with `sirius daemon status --text` from an environment using the same `SIRIUS_DAEMON_SOCK` as the server. An unreachable socket can indicate a shell sandbox restriction.

## Provenance & Trust Rules

Every Sirius result carries an explicit provenance tier—treat each accurately:

| Provenance | Meaning | How to act |
| :--- | :--- | :--- |
| `compiler_verified` | Verified by `cargo`/`go`, Go `go/types`, or the TypeScript compiler | Ground truth for compiler diagnostics & Go/TypeScript callers |
| `lsp_resolved` | Verified by `rust-analyzer` LSP | Ground truth for Rust cross-file callers |
| `ast_only` | Lexical/AST fallback | Approximate—re-run with `--strict-provenance` or verify manually if completeness is required |
| `advisory` | Pattern-based authority/hazard ledger (`trust`, `review`) | Review signal (`unsafe`, `exec`, `fs`, `net`, `unwrap`), **not** a formal soundness proof |

- **Fail-closed statuses:** For `check` and `test`, `ok` and the exit code are the verdict; `status` says why.
  - `check` `status: "invocation_failed"` (the compiler or linter could not run, *or* its output could not be fully parsed—e.g. drifted `cargo`/`go vet -json` output or a failed vet analyzer) or `"no_targets"` (nothing matched): `ok: false`, non-zero exit. Not a clean pass—inspect `invocation_errors` / `warnings`. `invocation_failed` takes precedence over `failed`, so `diagnostics` may still contain real compiler errors to fix.
  - `test` `status: "no_targets"` with an explicit `--scope`: `ok: false`, non-zero exit—the scope matched no tests.
  - `test` `status: "no_targets"` without `--scope` (e.g. `--affected` when no source files changed): `ok: true`—there was nothing to run.
  - `test` `status: "incomplete"`: `ok: true`—the affected/scoped selection could not be narrowed (dependency graph unavailable), so a broader suite ran and passed. Check `warnings` for the cause.
  - `code: "unsupported_operation"` (error, non-zero exit): you passed `--lang` for an external adapter that does not advertise that operation (e.g. TypeScript `test` / `profile`, C++ `trust`). Without `--lang` such adapters are skipped, so they never count as a clean pass. `sirius capabilities` lists each first-party adapter's operations (`sirius-typescript` on npm; `sirius-python` and `sirius-cpp` on PyPI).
- **Coverage gaps:** `trust` and `review` list `coverage_gaps` such as `"cpp: trust"` or `"python: profile"`: a language is present but its adapter lacks that operation, so those files were not scanned for it. This does not fail the gate on its own. A full `trust` where no present language can be hazard-scanned is `incomplete: true`.
- **Diff coverage:** `trust --diff` and `review` report `diff_coverage` (`analyzed_source_files`, `unsupported_source_files`, `unsupported_by_extension`). If no changed source file matched an active language, the result is `incomplete: true` (`review` `status: "incomplete"`, `ok: false`)—those changes were not scanned at all.
- **Untrusted repositories:** External adapters in workspace `.sirius.toml` are inert by default. Never pass `--trust-workspace-adapters` on untrusted codebases.

## Troubleshooting & Overrides

- Run `sirius doctor --text` to check `cargo`, `rustc`, `clippy`, `rustfmt`, `rust-analyzer`, `go`, and `sirius-go-helper`.
- If a noninteractive Codex session reports that MCP approval is required, the request stopped before it could reach Sirius. The workspace owner can approve the specific tool for a trusted checkout where toolchain execution is allowed.
- On unusually large or slow Rust workspaces, override the dynamic `rust-analyzer` timeout via `SIRIUS_RA_TIMEOUT_SECS=<seconds>` (or `[rust] ra_timeout_secs = <seconds>` in `.sirius.toml`).
