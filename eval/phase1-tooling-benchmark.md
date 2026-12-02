# Phase 1 Deterministic Tooling Benchmark

Pilot suite: **32 tasks** (16 Rust, 16 Go) across **8 fixtures**, plus Sirius's own codebase (`sirius-self`) as a medium-scale Rust+Go reference.

> [!NOTE]
> This report measures deterministic **context size (estimated tokens)** and **wall-clock latency** of `sirius` commands vs. reading full source files / raw compiler output. Live multi-model LLM `pass@1` and tokens-to-green Gate 1 runs require external model execution via `sirius-eval run --runner-cmd ...`.

## Results Table

| Workspace | Lang | Files | LOC | Raw Source (tok) | `sigs --human` (tok / ms) | `sigs` JSON (tok) | `check` JSON (tok / ms) | `impact` (tok / ms / prov / refs) | `trust` (tok / ms) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `go-billing` | go | 6 | 133 | 750 | 316 / 5ms | 1089 | 82 / 86ms | 288 / 161ms / `compiler_verified` / 2 | 87 / 4ms |
| `go-concurrency` | go | 4 | 60 | 288 | 178 / 5ms | 527 | 82 / 79ms | 353 / 127ms / `compiler_verified` / 4 | 87 / 4ms |
| `go-repair` | go | 3 | 59 | 284 | 164 / 4ms | 511 | 198 / 79ms | 200 / 80ms / `compiler_verified` / 1 | 87 / 4ms |
| `go-trust` | go | 4 | 51 | 272 | 161 / 4ms | 406 | 82 / 77ms | 226 / 113ms / `compiler_verified` / 1 | 415 / 4ms |
| `rust-billing` | rust | 6 | 129 | 855 | 291 / 5ms | 1071 | 82 / 24ms | 294 / 3721ms / `lsp_resolved` / 3 | 87 / 4ms |
| `rust-concurrency` | rust | 4 | 111 | 720 | 256 / 5ms | 815 | 82 / 23ms | 385 / 3309ms / `lsp_resolved` / 5 | 397 / 5ms |
| `rust-repair` | rust | 4 | 56 | 399 | 214 / 4ms | 642 | 802 / 109ms | 221 / 3263ms / `lsp_resolved` / 1 | 87 / 3ms |
| `rust-trust` | rust | 4 | 81 | 519 | 284 / 5ms | 942 | 82 / 24ms | 376 / 3274ms / `lsp_resolved` / 5 | 303 / 4ms |
| `sirius (self, crates+go)` | rust+go | 25 | 8124 | 62754 | 942 / 151ms | 4700 | 77 / 150ms | 595 / 4713ms / `lsp_resolved` / 7 | 2117 / 148ms |

## Key Empirical Observations

1. **Scale crossover matters (honest finding):** On tiny 70–130 LOC pilot fixtures, reading all raw source files costs ~300–650 tokens, so verbose JSON envelopes (`sigs` JSON) can actually exceed reading raw files directly—whereas `--human` (`sigs --human`) stays well below raw source size.
2. **At real repo scale (`sirius-self`, 8124 LOC, 62754 tokens raw):** `sirius sigs --human` cuts API-discovery context by **98.5%** (942 vs 62754 tokens in 151ms), and `sirius impact` locates exact cross-crate callers in **595 tokens** (**99.1%** smaller than scanning source).
3. **Latency split (`rust-analyzer` vs `go/types`):** Go `impact` (`compiler_verified` via `go/types`) resolves cross-package references in **tens to hundreds of milliseconds**, whereas on-demand `rust-analyzer` (`lsp_resolved`) incurs a cold-start cost of **~4713ms** on `sirius-self` (~2–4.5s across fixtures). This directly informs whether a warm per-workspace `rust-analyzer` daemon should be added after Gate 1.
4. **Next step for Gate 1:** Wire a live multi-model runner via `sirius-eval run --suite eval/pilot-suite.json --arm <raw_cli|sirius> --model <name> --runner-cmd <cmd> --out <results.jsonl>` across ≥2 model families to measure `pass@1`, total tokens-to-green, and repair turns.
