# Gate 4: Independently Graded Cross-File & Live MCP Evaluation

**Date:** 2026-11-28  
**Sirius revision:** Phase 5 (`SiriusEngine` shared in-process core for `sirius` CLI and `sirius-mcp` with MCP tool annotations, fail-closed checks/adapters, reverse-dep affected tests, and strict provenance)  
**Harness & raw traces:** [eval/gate4/run_gate4.py](../eval/gate4/run_gate4.py) · [eval/gate4/gate4-results.json](../eval/gate4/gate4-results.json)

---

## 1. Methodology & Independent Grading

Gate 4 evaluates **three live arms** head-to-head on two frontier coding agents (**Claude Sonnet `claude-sonnet-4-5`** via `claude -p --output-format json` and **Codex CLI `0.171.0`** via `codex exec --sandbox workspace-write --json`):

1. **`raw_cli`**: Standard shell/file search/compiler tools only (`--strict-mcp-config` with empty MCP servers on Claude; no Sirius MCP on Codex).
2. **`sirius_cli`**: `sirius` CLI on `$PATH` (sharing the singleton multiplexed `rust-analyzer` broker).
3. **`sirius_mcp`**: Live **`sirius-mcp`** stdio JSON-RPC 2.0 MCP server executing `SiriusEngine` in-process (attached via `--mcp-config --strict-mcp-config` on Claude and `-c mcp_servers.sirius.*` on Codex, with standard MCP `readOnlyHint` annotations).

### Independent Ground-Truth Oracles (No Self-Reported Grading)

| Task | Public Repo (Pinned SHA) | LOC | Ground Truth & Independent Grader |
| :--- | :--- | :---: | :--- |
| **`X1-rust-callers`** | [`modelcontextprotocol/rust-sdk`](https://github.com/modelcontextprotocol/rust-sdk) (`c78f276`) | 110,099 | Exact definition (`crates/rmcp/src/transport/streamable_http_server/session.rs:90`) + exact set equality (`F1 = 1.0`) against all **4 source files** and **3 test files** referencing trait `SessionManager` (excluding the defining file), independently verified via `git grep`, `rust-analyzer`, and source inspection. Repeated **2x per arm** (`run1`/`run2` for `raw_cli`; explicit **cold** stopped-broker vs **warm** broker for `sirius_cli` and `sirius_mcp`). |
| **`X2-go-edit-and-verify`** | [`mark3labs/mcp-go`](https://github.com/mark3labs/mcp-go) (`b61be14`) | 119,502 | Exact definition (`server/server.go`) + exact caller-file set (`F1 = 1.0`) for `WithToolHandlerMiddleware` + independent verification that `WithNoopToolHandlerMiddleware` exists in `server/server.go`, `TestWithNoopToolHandlerMiddleware` exists in `server/tool_middleware_registration_reentrancy_test.go`, and independent harness execution of `go test -v ./server -run ^TestWithNoopToolHandlerMiddleware$` exits 0 with `--- PASS`. Worktree reset (`git checkout -- . && git clean -fd`) between runs. |

---

## 2. Full Results (18 Independently Graded Live Runs)

### Task `X1-rust-callers` (`rust-sdk`, 110,099 LOC Rust — Cold vs Warm Broker)

| Model | Arm | Phase | Pass | Def OK | Src F1 | Test F1 | Total Tok | Cache Read | Out Tok | Turns / Calls | Wall (ms) | MCP Calls |
| :--- | :--- | :--- | :---: | :---: | :---: | :---: | ---: | ---: | ---: | :---: | ---: | :---: |
| Claude | `raw_cli` | `run1` | **FAIL** | Yes | 0.4706 | 0.2500 | 49,964 | 31,422 | 1,982 | 3 | 22,142 | — |
| Claude | `raw_cli` | `run2` | **FAIL** | Yes | 0.4706 | 0.2500 | 49,923 | 31,422 | 1,954 | 3 | 22,876 | — |
| Claude | `sirius_cli` | `cold` | **PASS** | Yes | **1.0000** | **1.0000** | 79,747 | 50,052 | 1,333 | 3 | 32,542 | — |
| Claude | `sirius_cli` | `warm` | **PASS** | Yes | **1.0000** | **1.0000** | 51,810 | 31,422 | 1,344 | **2** | **19,381** | — |
| Claude | `sirius_mcp` | `cold` | **PASS** | Yes | **1.0000** | **1.0000** | 76,445 | 65,420 | **1,017** | 3 | 28,453 | MCP* |
| Claude | `sirius_mcp` | `warm` | **PASS** | Yes | **1.0000** | **1.0000** | 77,030 | 71,461 | 1,388 | 3 | 22,218 | MCP* |
| Codex | `raw_cli` | `run1` | **PASS** | Yes | 1.0000 | 1.0000 | 43,548 | 34,816 | 420 | 3 | 19,453 | 0 |
| Codex | `raw_cli` | `run2` | **PASS** | Yes | 1.0000 | 1.0000 | 66,266 | 51,584 | 435 | 4 | 16,377 | 0 |
| Codex | `sirius_cli` | `cold` | **PASS** | Yes | 1.0000 | 1.0000 | 67,245 | 51,072 | 447 | 5 | 27,451 | 0 |
| Codex | `sirius_cli` | `warm` | **PASS** | Yes | 1.0000 | 1.0000 | 68,517 | 53,504 | 496 | 4 | 27,731 | 0 |
| Codex | `sirius_mcp` | `cold` | **PASS** | Yes | 1.0000 | 1.0000 | 126,439 | 96,000 | 598 | **3** | 31,076 | 2 (`sirius_explain`, `sirius_impact`) |
| Codex | `sirius_mcp` | `warm` | **PASS** | Yes | 1.0000 | 1.0000 | 104,138 | 87,552 | 728 | **3** | 34,399 | 2 (`sirius_explain`, `sirius_impact`) |

*\*Claude `--output-format json` aggregates turn totals rather than itemizing individual MCP calls; zero `permission_denials` were recorded and both Claude `sirius_mcp` runs returned exact `rust-analyzer` caller sets.*

### Task `X2-go-edit-and-verify` (`mcp-go`, 119,502 LOC Go — Cross-File Lookup + Verified Edit & `go test`)

| Model | Arm | Pass | Def OK | Ref F1 | Fn + Test + `go test` | Total Tok | Cache Read | Out Tok | Turns / Calls | Wall (ms) | MCP Calls |
| :--- | :--- | :---: | :---: | :---: | :---: | ---: | ---: | ---: | :---: | ---: | :---: |
| Claude | `raw_cli` | **PASS** | Yes | 1.0000 | PASS | **213,032** | 194,209 | 3,106 | **10** | **44,544** | — |
| Claude | `sirius_cli` | **PASS** | Yes | 1.0000 | PASS | 312,560 | 290,061 | 3,389 | 14 | 61,669 | — |
| Claude | `sirius_mcp` | **PASS** | Yes | 1.0000 | PASS | 373,966 | 356,260 | 3,493 | 14 | 68,303 | MCP |
| Codex | `raw_cli` | **PASS** | Yes | 1.0000 | PASS | 371,544 | 347,264 | 2,692 | 20 | **78,706** | 0 |
| Codex | `sirius_cli` | **PASS** | Yes | 1.0000 | PASS | **335,147** | 308,480 | **2,400** | **16** | 84,660 | 0 |
| Codex | `sirius_mcp` | **PASS** | Yes | 1.0000 | PASS | 429,904 | 398,336 | 2,483 | 24 | 84,762 | 3 (`sirius_explain` x2, `sirius_impact`) |

---

## 3. Key Findings & Honest Assessment

1. **Exact-Set Semantic Accuracy Beat Lexical Grep on Claude (`X1-rust-callers`):**
   - On `raw_cli`, Claude Sonnet **failed both repeated runs (`0/2`, `src_f1 = 0.4706`, `test_f1 = 0.2500`)** because plain substring grep matched `LocalSessionManager` across 13 example/conformance files and ~24 test files instead of isolating references to trait `SessionManager`.
   - On **`sirius_cli` and `sirius_mcp`, Claude passed 4/4 (100% exact F1 = 1.00 / 1.00)** on both cold and warm runs, with **-31.7% fewer output tokens** (`1,344` vs `1,968` mean `raw_cli`).
   - Codex passed `6/6` on `X1` because Codex applied `\bSessionManager\b` word-boundary regexes on `raw_cli`, avoiding the substring trap that caught Claude.

2. **Warm Broker Effect Separated from Model Variance (`X1-rust-callers`):**
   - On Claude `sirius_cli`, warming the singleton `rust-analyzer` broker cut wall time by **-40.4%** (`32.5s` cold → **`19.4s` warm**, beating `raw_cli`'s `22.5s` mean!) and cut total tokens by **-35.0%** (`79.7k` → `51.8k`, 2 turns vs 3).
   - On Claude `sirius_mcp`, warm broker cut wall time by **-21.9%** (`28.5s` → `22.2s`).
   - On Codex `sirius_mcp`, warm broker cut total tokens by **-17.6%** (`126.4k` → `104.1k`) while holding at 3 turns.

3. **Live `sirius-mcp` Works End-to-End Across Both Claude and Codex — With Clear Protocol Overhead Trade-offs:**
   - **Pass rate:** `sirius_mcp` achieved **6/6 (100%)** independent pass rate across both models and both tasks. Adding standard MCP `annotations` (`readOnlyHint: true`, `destructiveHint: false`) allowed Codex CLI to auto-approve read-only `sirius_*` MCP calls cleanly inside `--sandbox workspace-write`.
   - **Token overhead:** Exposing 11 MCP tool schemas adds ~2.5k–3.5k prompt tokens per turn (~85–95% served from prompt cache in our traces). On short single-task runs, `sirius_mcp` therefore used more total input tokens than `sirius_cli` (`+49%` on Claude `X1` warm, `+52%` on Codex `X1` warm, `+20%–28%` on `X2`). Use **`sirius` CLI** when the agent already has shell access for short queries, and **`sirius-mcp`** for sandboxed/shell-less MCP hosts or long persistent sessions where the cached schema amortizes and in-process session delta/elision kicks in.

4. **Honest Go Toolchain Version Mismatch Observed on `X2-go-edit-and-verify`:**
   - `mcp-go` targets `go 1.25.5` (using Go 1.23–1.25 stdlib APIs like `strings.SplitSeq` and `sync.Map.Clear`), while host `sirius-go-helper` is compiled against Ubuntu's Go `1.22.2`.
   - Because Sirius now **fails closed on `--strict-provenance`** when `go/types` sees type-check errors instead of silently overstating `compiler_verified`, `sirius explain --with-impact --strict-provenance` rejected the Go 1.22 vs 1.25 mismatch on `X2`, causing Claude (`+46.7%` tokens vs `raw_cli`) and Codex (`sirius_mcp`) to spend extra retry turns before falling back to non-strict `sirius impact` (which succeeded with bounded warnings).
   - Even with that retry, **Codex `sirius_cli` still beat `codex raw_cli` on `X2`** by **-9.8% total tokens** (`335k` vs `372k`), **-10.8% output tokens** (`2,400` vs `2,692`), and **-20% tool calls** (`16` vs `20`).
   - **Follow-on improvement identified:** Rebuild or select `sirius-go-helper` using the active `GOTOOLCHAIN` Go version (when `go.mod` requires a newer Go version than the prebuilt binary) so `go/types` achieves `compiler_verified` on Go 1.23–1.26 repos without fallback retries.
