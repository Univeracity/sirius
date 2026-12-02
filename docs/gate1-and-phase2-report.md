# Sirius Gate 1 Evaluation & Phase 2 Residual Failure Taxonomy

Date: Nov 28, 2026  
Scope: Mode A Agent Tooling Layer for Rust & Go (`sirius.code.v1`)  
Companions: [design-v0.2.md](design-v0.2.md), [eval/phase1-tooling-benchmark.md](../eval/phase1-tooling-benchmark.md), [eval/gate1-report.md](../eval/gate1-report.md)

---

## 1. Executive Verdict (Serving Truth Over Vanity)

We executed all Phase 1 & Phase 2 deliverables and ran **32 live head-to-head agent runs** across two distinct frontier model families (**Codex CLI `0.171.0`** and **Claude Code `claude-sonnet-5-5`**) on 8 stratified Rust + Go tasks, plus a **10k-LOC real-workspace scale probe** and a **deterministic context/latency benchmark** across all 8 fixtures and Sirius itself.

**Bottom line:**
1. **Gate 1's ≥20% token-reduction bar was NOT met on tiny 50–130 LOC pilot fixtures.** Both frontier models already hit **100% pass@1 (32/32)** on the small pilot suite, and prompting agents to invoke `sirius` *on top of* reading 3–6 small files increased tokens by **+8.9% to +10.5%** and added tool turns.
2. **The scale-crossover hypothesis is empirically confirmed:**
   - Deterministically, on Sirius's own codebase (**8,124 LOC / 62,754 raw source tokens**), `sirius sigs --human` cuts API-discovery context by **98.5%** (`942` tokens in `151 ms`), `sirius impact` cuts caller-discovery context by **99.1%** (`595` tokens), and the warm `rust-analyzer` daemon (`sirius daemon start`) cuts Rust `LspResolved` `impact` latency **105×** (`4,521 ms → 43 ms`).
   - Live on a 10k-LOC cross-crate probe, `sirius` + warm daemon reduced agent turns **6 → 5 (-16.7%)** at parity cost (`$0.115` vs `$0.113`) while providing LSP-verified caller resolution rather than regex grep.
3. **Strategic conclusion on the original v0.1 thesis:** Frontier Rust & Go coding performance is already at ceiling on small-to-medium tasks because of massive pretraining and RL exposure. **Pivoting away from a standalone LLVM-free language was definitively the right call.** Sirius's strongest defensible value is **deterministic governance & scale-oriented semantic tooling** (`trust --diff`, `profile check`, `check/test --since` + Develish receipts, warm `impact`, and budgeted `sigs` on ≥10k LOC codebases)—not replacing `Read`/`cargo`/`go` on tiny repos.

---

## 2. Gate 1 Live Multi-Model Results (32 Runs, 8 Stratified Pilot Tasks)

Tasks (1 Rust + 1 Go from each of the 4 categories in [eval/pilot-suite.json](../eval/pilot-suite.json)):
`rs-refactor-01`, `rs-repair-04`, `rs-conc-01`, `rs-trust-01`, `go-refactor-01`, `go-repair-04`, `go-conc-01`, `go-trust-01`.

Full per-task table: [eval/gate1-report.md](../eval/gate1-report.md). Raw JSONL logs: `eval/gate1/*.jsonl`.

| Runner | Model | Arm | Pass@1 | Avg Uncached In | Avg Cached In | Avg Out | Avg Turns/Steps | Avg Wall | Avg Cost |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| `claude` | `claude-sonnet-5-5` | `raw_cli` | 8/8 (100%) | 17,445 | 90,311 | 1,897 | 4.0 | 15.3s | $0.098 |
| `claude` | `claude-sonnet-5-5` | `sirius` | 8/8 (100%) | 18,993 (+8.9%) | 103,053 (+14.1%) | 2,217 (+16.9%) | 4.4 | 20.6s | $0.108 |
| `codex` | `codex-cli 0.171.0` | `raw_cli` | 8/8 (100%) | 29,354 | 179,040 | 2,102 | 14.0 | 60.6s | n/a |
| `codex` | `codex-cli 0.171.0` | `sirius` | 8/8 (100%) | 32,431 (+10.5%) | 202,816 (+13.3%) | 2,558 (+21.7%) | 19.5 | 72.0s | n/a |

### Why `sirius` lost on tiny 50–130 LOC fixtures
1. **Tiny raw baseline:** All 8 fixtures are only 51–133 LOC (~272–855 raw source tokens total). Reading every file raw costs less than 1% of a single turn's system prompt (~16k–20k tokens).
2. **Additive tool-call tax:** In the `sirius` arm, agents ran `sirius sigs` / `impact` / `check` / `trust --diff` (Codex averaged **7.5 `sirius` calls per task**!) *and still* read all files to edit and ran `cargo test` / `go test`. Each extra tool turn resends the entire conversation context.
3. **Cold `rust-analyzer` latency (fixed in Phase 2):** Gate 1 ran against the frozen Phase 1 binary (on-demand `rust-analyzer`: ~3.3–3.8 s per `sirius impact` call). That directly accounts for most of the +5.3 s wall-time delta on Claude Rust runs.

---

## 3. Scale-Crossover & Warm Daemon Evidence (~8k–10k LOC)

| Measurement | Raw Baseline | Sirius | Delta |
|---|---:|---:|---|
| API discovery on `sirius-self` (8,124 LOC) | 62,754 tok (full source) | **942 tok** (`sigs --human`, 151 ms) / **4,700 tok** (`sigs` JSON) | **-98.5%** / **-92.5%** |
| Caller impact on `sirius-self` (`pack_with_budget`) | 62,754 tok (full scan) | **595 tok** (`LspResolved`, 7/7 refs) | **-99.1%** |
| Rust `impact` (`WorkspaceRoot`, 15 files / 54 refs) | 4,521 ms (on-demand cold RA) | **43 ms** (`sirius daemon start` warm RA) | **105× faster** |
| Live 10k-LOC Claude Sonnet probe (`pack_with_budget` audit + test) | 6 turns, $0.1127, 21.2s | **5 turns**, $0.1152, 21.6s | **-16.7% turns** (parity cost) |

---

## 4. Phase 2 Deliverables Completed

All Phase 2 items from [design-v0.2.md §5.3 & §8](design-v0.2.md#L99-L108) are shipped and verified:
- **`sirius holes`:** Rust `todo!()`/`unimplemented!()` (with local `let x: T` & enclosing return-type inference) and Go zero-dependency `panic("todo")`, `// sirius:hole`, and local generic `todo[T]` holes.
- **`sirius test [--affected]`:** Diff-scoped Rust crate & Go package routing (`-race -json` for Go), bounded failure excerpts, `.sirius-artifacts/` raw logs, causal `--since <snapshot-id>` deltas, and `--format develish-tool-result` receipts.
- **`sirius profile [init|check]`:** Writes `.sirius.toml` and enforces canonical formatting (`rustfmt`/`gofmt`), strict non-test Rust Clippy (`unwrap_used`, `expect_used`, `wildcard_imports`), and Go AST rules (`no init() side effects`, `no ignored call results`). Dogfooding immediately surfaced 5 discarded error returns in `go-helper` (fixed → `0 violations PASS`) and 3 `.unwrap()` calls in `daemon.rs` (fixed).
- **`sirius daemon [start|stop]`:** Idle-timed per-workspace Unix-socket `rust-analyzer` daemon with transparent fallback to on-demand spawn (4,521 ms → 43 ms).
- **`sirius-mcp`:** Stdio JSON-RPC 2.0 MCP server exposing all 10 `sirius.code.v1` tools over exact CLI semantics.
- **`scripts/install-local.sh`:** Builds release `sirius`, `sirius-mcp`, and `sirius-go-helper` and symlinks them into `~/.local/bin`.

---

## 5. Residual Failure Taxonomy (Rust & Go Under Frontier Agents)

Even with mature Rust/Go compilers and Sirius tooling, empirical observation across the 32 live runs, our dogfooding sessions, and `sirius profile` audits highlights **five residual failure/friction classes** where agents still stumble or need guardrails:

| Residual Class | Language | Observed Manifestation | Can Tooling Fix It? |
|---|---|---|---|
| **1. Scope creep vs. literal prompt compliance** | Both | In dry-run `rs-repair-01` (fix `parser.rs` in a crate with 3 broken files), Claude fixed only `parser.rs` and failed `cargo test`, while Codex silently fixed out-of-scope files. | **Partially** — explicit scope verification & Develish owned-files reconciliation catch drift; not a language-syntax issue. |
| **2. Silent panic / ignored-error regressions** | Both | Agents readily write `.unwrap()` / `.expect()` in Rust or `_ = fn()` in Go even in non-test library code unless explicitly audited. (Sirius's own `profile check` caught both in our codebase!) | **Yes — `sirius trust --diff` + `sirius profile check`** solve this deterministically in CI/review without a new language. |
| **3. Cross-boundary JSON / wire contract drift** | Polyglot (Rust↔Go) | Go's `nil` slice marshaling to JSON `null` broke Rust's `serde` `Vec<T>` deserialization on empty results (`go-billing`), and Go 1.22's `vet: ` prefix broke naive error parsing. | **Yes — contract tests + schema validation**; language design wouldn't prevent inter-process schema bugs. |
| **4. Over-eager tool invocation on small repos** | Agent UX | When prompted to "use `sirius`", Codex made 5–10 redundant calls on 60-LOC repos, inflating turns and cached tokens. | **Yes — guidance & thresholds**: recommend `sirius sigs`/`impact` only on repos >1k LOC or cross-crate/cross-package queries, and keep `trust --diff` / `profile check` / `check --since` for verification gates. |
| **5. Cold LSP indexing latency in Rust** | Rust | `rust-analyzer` takes 3.3–4.7 s cold even on small workspaces (vs. Go's 80–160 ms `go/types`). | **Yes — solved in Phase 2** via `sirius daemon start` (43 ms warm queries). |

### Final Verdict on Standalone Language (v0.1) & Phase 3 (Zig / Mode B)
- **Standalone language:** **Do not pursue.** Zero observed failure modes in our 32-run multi-model evaluation required a new language or custom LLVM-free compiler to solve; every real friction point was addressable via tooling, diff-scoped guardrails, or prompt/eval scoping.
- **Phase 3 (Zig adapter / Mode B polyglot bridges):** **Keep deferred.** Hold until Sirius is actively used on large (10k–100k+ LOC) Rust and Go repositories and real user demand justifies maintaining a Zig adapter.
