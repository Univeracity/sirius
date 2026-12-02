---
name: sirius
description: Use Sirius (sirius CLI or sirius-mcp) for bounded, compiler- and LSP-verified navigation, cross-file caller impact, causal diagnostic deltas, swarm lane scoping, and diff-scoped PR governance in Rust and Go repositories.
---

# Sirius — Semantic Navigation, Verification & Governance for Rust and Go

Use Sirius to replace noisy repo greps, multi-slice file reads, and full compiler log dumps with compact, provenance-tagged semantic outputs (`sirius.code.v1`).

## When to Use Sirius (and When to Skip It)

**Use Sirius when:**
- Exploring an unfamiliar or large (>5k LOC) Rust or Go repository (`sigs`).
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

# 3. Callers/references only (Rust rust-analyzer LSP or Go go/types)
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
sirius profile check --text

# 7. Single-command PR governance summary (trust --diff + profile + holes)
sirius review --base origin/main --format markdown
```

## Multi-Turn Sessions & Parallel Swarm Lanes

- **CLI session delta cache:** Set `SIRIUS_SESSION=<id>` (or pass `--session <ID>`) to elide unchanged outputs (`unchanged: true`) and auto-chain `check`/`test` `--since` snapshots. Pass `--fresh` whenever you need the full un-elided payload.
- **Swarm lane isolation:** Pass repeatable workspace-relative `--scope <PATH>` (or `SIRIUS_SCOPE=crates/a,crates/b`) on `sigs`, `check`, `test`, `trust`, `holes`, `profile`, and `review` so findings and targets stay restricted to your lane (`check --package-only` and `test --scope` execute package-scoped Cargo/Go runs; `profile check --scope` filters reported findings).
- **Fail-closed statuses & partial AST scans:** If `check` or `test` returns `status: "invocation_failed"`, `status: "incomplete"`, or `status: "no_targets"`, or if `sigs`/`trust`/`holes`/`review` returns `incomplete: true`, do **not** treat it as a complete clean pass—inspect `invocation_errors` / `warnings`.
- **Concurrent edits:** `explain` and `impact` emit `file_sha256` anchors—if a shared file changes mid-flight, re-read before patching.
- **MCP sessions:** Legacy sessions can elide unchanged results per connection. Modern MCP returns full results and supports explicit `since` for `check` and `test`.
- **Broker daemon:** Rust `impact` auto-starts a shared `rust-analyzer` broker when it can reach the socket. Check it with `sirius daemon status --text` from an environment using the same `SIRIUS_DAEMON_SOCK` as the server. An unreachable socket can indicate a shell sandbox restriction.

## Provenance & Trust Rules

Every Sirius result carries an explicit provenance tier—treat each accurately:

| Provenance | Meaning | How to act |
| :--- | :--- | :--- |
| `compiler_verified` | Verified by `cargo`/`go`/Go `go/types` | Ground truth for compiler diagnostics & Go callers |
| `lsp_resolved` | Verified by `rust-analyzer` LSP | Ground truth for Rust cross-file callers |
| `ast_only` | Lexical/AST fallback | Approximate—re-run with `--strict-provenance` or verify manually if completeness is required |
| `advisory` | Pattern-based authority/hazard ledger (`trust`, `review`) | Review signal (`unsafe`, `exec`, `fs`, `net`, `unwrap`), **not** a formal soundness proof |

- **Fail-closed statuses:** If `check` or `test` returns `status: "invocation_failed"`, `status: "incomplete"`, or `status: "no_targets"`, do **not** treat it as a clean pass—inspect `invocation_errors` / `warnings`.
- **Untrusted repositories:** External adapters in workspace `.sirius.toml` are inert by default. Never pass `--trust-workspace-adapters` on untrusted codebases.

## Optional Nushell wrapper (`sirius.nu`)

Agents with [Nushell](https://www.nushell.sh/) 0.108+ may call the skill script beside this file instead of hand-assembling CLI flags:

```bash
nu skills/sirius/sirius.nu sigs --repo . --budget 1500
nu skills/sirius/sirius.nu explain 'my_crate::foo' --repo .
```

Each invocation prints one JSON envelope (`ok`, `command`, `exit_code`, `code`, `data`, `error`, `stderr`) and exits non-zero on fail-closed states. Set `SIRIUS_BIN` when the `sirius` binary is not on `PATH`. The wrapper is optional: MCP, raw `sirius` CLI, and `agent-connect --with-skill` do not require `nu`.

## Troubleshooting & Overrides

- Run `sirius doctor --text` to check `cargo`, `rustc`, `clippy`, `rustfmt`, `rust-analyzer`, `go`, and `sirius-go-helper`.
- If a noninteractive Codex session reports that MCP approval is required, the request stopped before it could reach Sirius. The workspace owner can approve the specific tool for a trusted checkout where toolchain execution is allowed.
- On unusually large or slow Rust workspaces, override the dynamic `rust-analyzer` timeout via `SIRIUS_RA_TIMEOUT_SECS=<seconds>` (or `[rust] ra_timeout_secs = <seconds>` in `.sirius.toml`).
