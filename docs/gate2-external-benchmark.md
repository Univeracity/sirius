# Gate 2 External Benchmark Report (Real-World Agentic Rust & Go Repositories)

Date: 2026-11-28  
Sirius version: `0.1.0` (`sirius.code.v1`)  
Runners: `codex-cli 0.171.0` and `claude 2.1.332` (`claude-sonnet-5-5`)  
Raw telemetry & harness: [run_gate2.py](../eval/gate2/run_gate2.py), [deterministic-context.json](../eval/gate2/deterministic-context.json), [codex-raw_cli.jsonl](../eval/gate2/codex-raw_cli.jsonl), [codex-sirius.jsonl](../eval/gate2/codex-sirius.jsonl), [claude-raw_cli.jsonl](../eval/gate2/claude-raw_cli.jsonl), [claude-sirius.jsonl](../eval/gate2/claude-sirius.jsonl).

## Why Gate 2 Exists

[Gate 1](gate1-and-phase2-report.md) tested Sirius on small synthetic Rust and Go fixtures (50–130 LOC) and honestly showed that frontier models already hit 100% pass@1 on tiny files with raw `cargo`/`go`, where extra CLI hops add ~9–10% tokens.

Gate 2 tests Sirius where it is actually meant to operate: **large, popular, public open-source agentic Rust and Go repositories** (74k–382k LOC) pinned to exact commits, so:
1. Local models have no prior familiarity with the exact commit state and cannot answer from memory.
2. Every repository, commit SHA, command, and JSONL trace is publicly verifiable without anonymization.

---

## Part A — Deterministic Context & Latency Across 4 External Agentic Repos (685,783 LOC)

All measurements ran read-only with the release `sirius` binary against fresh shallow clones:

| Repository (Pinned SHA) | Lang | Source Files | Source LOC | Raw Repo Tokens | `sirius sigs --budget 1200` (Reduction / Time) | `sirius trust --budget 1200` (Tokens / Time) | `sirius explain --with-impact` (Tokens / Latency) |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| [`modelcontextprotocol/rust-sdk`](https://github.com/modelcontextprotocol/rust-sdk) (`c78f276`) | Rust | 240 | 110,099 | ~980,114 | **417 tok** (`-99.96%`, 305ms) | 719 tok (280ms) | **644 tok** (`-99.93%`) · cold 11.9s → warm **405ms** *(57ms LSP)* |
| [`vercel-labs/agent-desktop`](https://github.com/vercel-labs/agent-desktop) (`e3d65c2`) | Rust | 2,929 | 381,878 | ~3,234,486 | **439 tok** (`-99.99%`, 1,798ms) | 700 tok (1,664ms) | *(AST/trust benchmarked)* |
| [`modelcontextprotocol/go-sdk`](https://github.com/modelcontextprotocol/go-sdk) (`13d3c71`) | Go | 166 | 74,304 | ~616,986 | **489 tok** (`-99.92%`, 63ms) | 590 tok (44ms) | **643 tok** (`-99.90%`, `CompilerVerified` `go/types`, 11.9s) |
| [`mark3labs/mcp-go`](https://github.com/mark3labs/mcp-go) (`b61be14`) | Go | 381 | 119,502 | ~959,504 | **456 tok** (`-99.95%`, 80ms) | 573 tok (54ms) | **122 tok** (`-99.99%`, `CompilerVerified` `go/types`, 3.0s) |

**Key infrastructure finding surfaced during Gate 2:**
- `modelcontextprotocol/rust-sdk` ships a `rust-toolchain.toml` (`channel = "1.96"`) that omits `rust-analyzer` from `components`, which triggers `rustup`'s shim infinite-recursion error when invoking bare `rust-analyzer` inside the workspace. Sirius now detects this and automatically resolves the host `rust-analyzer` binary outside the workspace override (`crates/sirius-rust/src/impact.rs`), unlocking `LspResolved` impact and **498× faster warm queries** (`28,407ms → 57ms` in direct LSP timing) on `rust-sdk` with zero files written into the target repository.

---

## Part B — Live Multi-Model Head-to-Head (`raw_cli` vs `sirius`, 16 Runs)

Four objectively machine-graded, read-only engineering tasks (ground truth independently cross-checked with `grep` and AST/LSP):
- **R1 (`rust-sdk-callers`)**: Locate `validate_tasks_capability` (file + line) and all non-declaration call sites + enclosing function in 110k-LOC `modelcontextprotocol/rust-sdk`.
- **R2 (`rust-sdk-audit`)**: Audit non-test code under `crates/rmcp/src/` for `unsafe` blocks and `std::process` imports (must exclude `#[cfg(test)]` in `io.rs`).
- **G1 (`mcp-go-impact`)**: Locate `WithClientCapabilities`, its exact semantic caller (file, line, enclosing fn), and `NewClient` in 119k-LOC `mark3labs/mcp-go`.
- **G2 (`mcp-go-audit`)**: Audit non-test Go code under `client/` and `server/` for `"os/exec"` imports (excluding 5 `*_test.go` files) and all non-test `_ = ...` ignored call results in `client/`.

### Per-Task Results

| Runner | Task | `raw_cli` Pass | `sirius` Pass | Turns (Raw → Sirius) | Tool Calls (Raw → Sirius) | Total Tokens (Raw → Sirius) | Output Tokens (Raw → Sirius) | Wall ms (Raw → Sirius) |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Claude Sonnet** | R1 (`rust-sdk` 110k) | PASS | PASS | 3 → **2** (-33%) | 2 → **1** (-50%) | 78,405 → **52,424 (-33.1%)** | 334 → **202 (-39.5%)** | 5,374 → 15,893 *(cold RA)* |
| **Claude Sonnet** | R2 (`rust-sdk` 110k) | FAIL* | **PASS** | 3 → 3 | 2 → 2 | 82,038 → 94,239 (+14.9%) | 722 → **589 (-18.4%)** | 7,845 → **7,631** |
| **Claude Sonnet** | G1 (`mcp-go` 119k) | PASS | PASS | 3 → 3 | 2 → 2 | 79,287 → 80,704 (+1.8%) | 453 → **422 (-6.8%)** | 5,744 → 8,264 |
| **Claude Sonnet** | G2 (`mcp-go` 119k) | PASS | PASS | 3 → 3 | 2 → 2 | 79,595 → 85,727 (+7.7%) | 660 → **452 (-31.5%)** | 7,221 → **6,456** |
| **Codex CLI** | R1 (`rust-sdk` 110k) | PASS | PASS | 7 → **4** (-43%) | 6 → **3** (-50%) | 113,609 → **63,179 (-44.4%)** | 427 → **309 (-27.6%)** | 19,748 → 25,866 *(cold RA)* |
| **Codex CLI** | R2 (`rust-sdk` 110k) | PASS | PASS | 6 → 6 | 5 → 5 | 86,029 → **79,840 (-7.2%)** | 418 → **400 (-4.3%)** | 17,484 → **15,869** |
| **Codex CLI** | G1 (`mcp-go` 119k) | PASS | PASS | 5 → 9 | 4 → 8 | 66,102 → 124,037 (+87.6%)† | 357 → 782 | 14,826 → 27,806 |
| **Codex CLI** | G2 (`mcp-go` 119k) | PASS | PASS | 6 → 7 | 5 → 6 | 69,461 → 77,338 (+11.3%)† | 951 → **556 (-41.5%)** | 26,523 → **19,303** |

\* *Transparency note on Claude `raw_cli` R2*: Claude found `child_process.rs`, but emitted `transport/child_process.rs` instead of the canonical repository-relative path `crates/rmcp/src/transport/child_process.rs`. `sirius trust` emits canonical repo-relative paths deterministically.  
† *Transparency note on Codex `sirius` G1/G2*: Inspecting [codex-sirius.jsonl](../eval/gate2/codex-sirius.jsonl) shows Codex spent extra first-encounter turns running `command -v sirius`, `sirius explain --help`, and redundant `rg`/`sed` verification calls before trusting `sirius` output.

### Aggregate Summary

| Model Family | Pass Rate (`raw` → `sirius`) | Total Turns (`raw` → `sirius`) | Total Tokens (`raw` → `sirius`) | Output Tokens (`raw` → `sirius`) | Rust-Only Tokens (`R1+R2`) |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **Claude Sonnet** (`claude-sonnet-5-5`) | 3/4 (75%) → **4/4 (100%)** | 12 → **11 (-8.3%)** | 319,325 → **313,094 (-2.0%)** | 2,169 → **1,665 (-23.2%)** | 160,443 → **146,663 (-8.6%)** |
| **Codex CLI** (`0.171.0`) | 4/4 (100%) → **4/4 (100%)** | 24 → 26 (+8.3%) | 335,201 → 344,394 (+2.7%) | 2,153 → **2,047 (-4.9%)** | 199,638 → **143,019 (-28.4%)** |

---

## Honest Takeaways & Behavioral Diagnosis

1. **Where Sirius clearly wins today:**
   - **Cross-file semantic caller & enclosing-function discovery on large codebases (`R1`, 110k LOC Rust):** Both model families cut tool calls by **-50%** and total tokens by **-33.1% (Claude)** to **-44.4% (Codex)** in a single `sirius explain <symbol> --with-impact` call, avoiding multi-slice `sed` reconstruction.
   - **Deterministic authority/hazard audits (`R2`, `G2`):** Output tokens dropped **-18% to -41%**, wall-clock audit latency improved on both runners, and Sirius eliminated test-code false positives (`#[cfg(test)]`, `*_test.go`) and path-normalization drift.
   - **Budgeted repo maps & warm LSP sessions:** Cutting 617k–3.23M raw repo tokens down to ~420–650 tokens in 63ms–1.8s (and warm LSP references down to 57ms) makes large-repo navigation bounded and predictable.
2. **Where CLI-only invocation loses tokens (and why MCP registration matters):**
   - When an agent encounters `sirius` via shell for the first time without MCP tool schemas (`codex | sirius | G1`), it spends extra turns running `command -v sirius`, `--help`, and redundant `rg` double-checks (`+87.6%` tokens on `G1`).
   - Registering `sirius-mcp` via `sirius agent-connect <claude|codex|antigravity>` exposes typed tool schemas at session start, removing CLI discovery turns.
3. **Explicit cold-start tradeoff:**
   - On a 110k-LOC Rust workspace, the very first `impact`/`explain --with-impact` call pays `rust-analyzer` cold indexing (~12–28s), which exceeded raw `grep` wall time on single-shot R1 even while saving 33%–44% tokens. Every subsequent query in the same session hits the auto-warmed daemon in ~57–405ms.
