# Gate 3 Evaluation: Multi-Turn Interactive Sessions & Greenfield Builds

Date: 2026-11-28  
Sirius version: `0.1.0` (`sirius.code.v1`, with Turn 2/3 warm-daemon freshness & transparent session delta cache)  
Runners: `claude 2.1.332` (`claude-sonnet-5-5`) and `codex-cli 0.171.0`  
Harness & raw telemetry: [run_gate3.py](../eval/gate3/run_gate3.py), [claude-gate3.jsonl](../eval/gate3/claude-gate3.jsonl), [codex-gate3.jsonl](../eval/gate3/codex-gate3.jsonl).

## Questions Tested

1. **Multi-Turn Continuity (Turn 1 → Turn 2 → Turn 3):** Do Sirius's upfront discovery wins hold during an ongoing, resumed 3-turn edit → re-verify → review conversation on 110k–119k LOC external open-source agentic repositories (`modelcontextprotocol/rust-sdk` `c78f276` and `mark3labs/mcp-go` `b61be14`)?
2. **Greenfield Development (0 → ~550–750 LOC from scratch):** What is Sirius's actual impact on tokens, speed, and code-quality defects when building brand-new pure-Rust and pure-Go packages from a specification?

---

## Infrastructure Upgrades Shipped Before Gate 3

1. **Warm `rust-analyzer` Daemon Freshness (`crates/sirius-rust/src/daemon.rs`):** Before each `references` query, the daemon detects created/modified/deleted `.rs` and `Cargo.toml` files and notifies `rust-analyzer` via `workspace/didChangeWatchedFiles` + `didOpen`/`didChange`/`didClose`. Verified end-to-end by `end_to_end_warm_daemon_reflects_caller_edits_on_turn2`.
2. **Transparent Session Unchanged-Elision & Partial-Delta Cache (`crates/sirius-core/src/session.rs`):** Enabled automatically per connection in `sirius-mcp` and via `--session <ID>` / `SIRIUS_SESSION` in CLI (with `--fresh` / `fresh: true` escape hatch):
   - Unchanged repeated queries collapse from ~400–1,200 tokens to ~35 tokens (`unchanged: true`).
   - Small edits return compact item-level deltas (`session_delta: true`) when strictly smaller (<80% of full payload).
   - `sirius check` and `sirius test` automatically chain `--since <last_snapshot_id>` across turns without requiring agents to track snapshot IDs manually.
3. **Sandbox-Safe Cache Fallback (discovered during Gate 3 Codex runs):** When `$HOME/.cache/sirius` is read-only inside sandboxed coding agents (e.g., Codex `--sandbox workspace-write`), Sirius now automatically falls back to `std::env::temp_dir()` for daemon sockets, session caches, and embedded `go-helper` builds.

---

## Part A — Live Multi-Turn Interactive Sessions (Turn 1 → Turn 2 → Turn 3)

Each run executes **3 sequential resumed turns inside one persistent conversation** on a fresh `/scratch` clone:
- **Turn 1**: Locate target symbol + callers and add a wrapper function.
- **Turn 2**: Re-verify callers after editing (testing warm daemon freshness + session delta cache) and audit the edited scope.
- **Turn 3**: Run a final pre-PR governance audit on the cumulative `git diff` and emit a structured JSON verdict.

### Per-Turn Breakdown (`raw_cli` → `sirius`)

| Runner | Scenario (LOC) | Pass | Turn 1 Tokens | Turn 2 Tokens | Turn 3 Tokens | 3-Turn Total Tokens | Output Tokens | Total Wall Time |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Claude Sonnet** | `M1-rust` (`rust-sdk` 110k) | PASS / PASS | 81,138 → 137,259 (+69.2%) | 87,876 → **62,300 (-29.1%)** | 60,912 → 72,715 (+19.4%) | 229,926 → 272,274 (+18.4%) | 2,533 → 3,163 | 26.3s → 129.1s* |
| **Claude Sonnet** | `M2-go` (`mcp-go` 119k) | PASS / PASS | 81,823 → 137,975 (+68.6%) | 58,269 → 63,020 (+8.2%) | 60,945 → 68,682 (+12.7%) | 201,037 → 269,677 (+34.1%) | 2,348 → 2,893 | 43.7s → **38.1s (-12.9%)** |
| **Codex CLI** | `M2-go` (`mcp-go` 119k) | PASS / PASS | 195,921 → 225,549 (+15.1%) | 330,173 → **310,122 (-6.1%)** | 406,799 → **369,376 (-9.2%)** | 932,893 → **905,047 (-3.0%)** | 6,968 → **5,654 (-18.9%)** | 100.3s → **85.0s (-15.3%)** |
| **Codex CLI** | `M1-rust` (`rust-sdk` 110k)† | PASS / PASS | 114,784 → 719,017† | 165,947 → 1,041,376† | 247,082 → 1,254,622† | 527,813 → 3,015,015† | 5,423 → 23,561† | 74.8s → 324.3s† |

\* *Claude `M1-rust` wall time*: Turn 1 paid initial `rust-analyzer` cold indexing on 110k LOC (~83s total turn); Turn 2 dropped to 11.2s with **-29.1% fewer tokens** (`87,876 → 62,300`); Turn 3 ran full-workspace `sirius review` (invoking `cargo clippy` on 110k LOC: 34.8s).  
† *Codex `M1-rust` sandbox anomaly*: Under `codex exec --sandbox workspace-write`, `$HOME/.cache/sirius` was read-only, blocking daemon socket and session file writes and causing Codex to spend 36 tool calls on Turn 1 recovering. Fixed immediately after this run via automatic `temp_dir()` cache fallback.

### Multi-Turn Verdict (Honest Reading)
- **Turn 2 and Turn 3 DO improve relative to Turn 1 once the warm daemon & session cache are active:**
  - On **Codex `M2-go`** (119k LOC), tokens crossed over cleanly across turns: **+15.1% (T1) → -6.1% (T2) → -9.2% (T3)**, ending **-3.0% total tokens**, **-18.9% output tokens**, and **-15.3% wall time**.
  - On **Claude `M1-rust`** (110k LOC), **Turn 2 tokens dropped -29.1%** (`87,876 → 62,300`) and internal tool turns dropped `3 → 2` after editing `server.rs`.
  - On **Claude `M2-go`** (119k LOC), total wall time dropped **-12.9%** (`43.7s → 38.1s`) and Turn 3 review ran in `6.6s` vs `9.0s`.
- **Where overhead still comes from:** On Turn 1 of an *edit* task (unlike read-only Gate 2), the agent still has to `Read` the target file before calling `Edit`, so calling `sirius explain` via Bash before `Read` adds an extra round-trip on Claude (`6` internal turns vs `3` on Turn 1). When the task stays localized to 1–2 files already in context, that Turn 1 round-trip outweighs small Turn 2 savings on Claude unless `sirius` is invoked over MCP (zero CLI wrapper overhead) or the edit fans out across 5+ files.

---

## Part B — Live Greenfield Development (0 → ~520–757 LOC From Scratch)

Each agent built a fresh, dependency-free library crate/module (`token_bucket_gf` in Rust; `jobqueue` in Go) from an empty manifest, then BOTH arms were independently audited with `cargo test --offline` / `go test -race ./...`, `sirius profile check`, `sirius holes`, and `sirius trust`.

| Runner | Task | Arm | Tests Pass | LOC Written | Profile Violations | Advisory Hazards (`trust`) | Open Holes | Total Tokens | Wall Time |
| :--- | :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Claude Sonnet** | `GF-Rust` | `raw_cli` | PASS | 666 | 0 | **2 (`panic_unwrap`)** | 0 | 176,903 | 74.5s |
| **Claude Sonnet** | `GF-Rust` | `sirius` | PASS | 702 | 0 | **0** | 0 | 292,952 (+65.6%) | 90.3s |
| **Claude Sonnet** | `GF-Go` | `raw_cli` | PASS | 757 | 0 | 0 | 0 | 230,557 | 95.0s |
| **Claude Sonnet** | `GF-Go` | `sirius` | PASS | 697 | 0 | 0 | 0 | 288,185 (+25.0%) | **84.1s (-11.5%)** |
| **Codex CLI** | `GF-Rust` | `raw_cli` | PASS | 545 | 0 | 0 | 0 | 393,058 | 219.0s |
| **Codex CLI** | `GF-Rust` | `sirius` | PASS | 520 | 0 | 0 | 0 | **357,645 (-9.0%)** | 222.1s |
| **Codex CLI** | `GF-Go` | `raw_cli` | PASS* | 612 | 0 | 0 | 0 | *(timeout at 300s)* | 300.0s* |
| **Codex CLI** | `GF-Go` | `sirius` | PASS* | 621 | 0 | 0 | 0 | *(timeout at 300s)* | 300.0s* |

\* *Both Codex `GF-Go` arms produced complete, passing `go test -race ./...` packages with 0 profile violations and 0 holes right at the 300s turn cap before emitting their final summary.*

### Greenfield Verdict (Honest Reading)
1. **Frontier models already write clean 500–750 LOC greenfield Rust & Go when explicitly asked for "production-grade" code:** All 8 greenfield builds passed tests with `0` dialect profile violations and `0` open holes—though on Claude `GF-Rust`, `raw_cli` still left **2 non-test `panic_unwrap` advisory hazards** that the `sirius` arm eliminated (`0` hazards).
2. **Token impact is mixed on greenfield <1k LOC:** Codex `GF-Rust` **saved -9.0% tokens** with Sirius (`393k → 358k`) at parity wall time, and Claude `GF-Go` ran **-11.5% faster** (`95s → 84s`), while Claude `GF-Rust` and `GF-Go` spent **+25% to +66% more tokens** due to running 4 separate Sirius CLI verification commands (`profile init`, `check`, `test`, `review`) on a single-file crate already in context.
3. **Practical guidance for users:** On greenfield projects under ~1,500 LOC, use Sirius selectively as a **single final pre-commit gate** (`sirius profile init` once + `sirius review --fail-on-holes` at the end) rather than running `sigs`/`check`/`test` on every intermediate edit. Use the full semantic navigation suite (`sigs`, `explain --with-impact`, warm daemon, session deltas) once the codebase grows beyond a few thousand lines or spans multiple agent sessions.
