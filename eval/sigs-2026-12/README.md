# `sigs` packing across releases

December 4, 2026 · deterministic, no model · Sirius tags v0.2.0, v0.2.1, v0.2.3 and v0.3.0 · the pinned ripgrep (`3e85c6c`) and Cobra (`adbc881`) checkouts from [the caller-lookup eval](../external-2026-12/tasks.json)

At a ~3,000-token budget, v0.3.0 `sigs --compact` returns **84 ripgrep, 82 ripgrep-searcher and 89 Cobra signatures in 11.6–11.7 KB**. v0.2.0 returned 25, 30 and 34 signatures in 14.4–15.3 KB. That is **3.3–4.2× more signatures per byte of output**. Every shown signature and doc line in all 84 successful runs matched the same binary's full listing exactly. [Per-run results](results.jsonl) · [Runner](run.py)

## Results at a 3,000-token budget

| Case (total symbols) | v0.2.0 default | v0.3.0 default | v0.3.0 `--compact` | Bytes per signature, v0.2.0 → v0.3.0 compact |
| --- | ---: | ---: | ---: | ---: |
| ripgrep, Rust (2,683) | 25 in 14,526 B | 24 in 11,909 B | **84 in 11,670 B** | 581 → 139 (4.2×) |
| ripgrep `crates/searcher` (252) | 30 in 15,334 B | 29 in 11,986 B | **82 in 11,615 B** | 511 → 142 (3.6×) |
| Cobra, Go (344) | 34 in 14,352 B | 32 in 11,809 B | **89 in 11,554 B** | 422 → 130 (3.3×) |

At 700 tokens, v0.3.0 `--compact` shows 14, 19 and 19 signatures in 2.7–2.8 KB, against 6, 7 and 8 from v0.2.0 in 5.2–6.0 KB. The results.jsonl file also covers budgets of 300 and 1,500 tokens.

## How to read it

- **Bytes are the comparison, not reported tokens.** v0.2.0 under-counted its own output, at 4.8–14.8 bytes per reported token (for example, 299 reported tokens for 4,427 bytes). From v0.2.1 on, reported tokens stay at 3.9–4.2 bytes per token. Because of this, v0.2.0's "700-token" output is as large as v0.2.1's ~1,500-token output, and a budget comparison would understate the gain. No independent tokenizer was available offline, so this report uses stdout bytes.
- **The gain arrived in v0.2.1.** That release added `--compact` and made `--budget` count the whole response, including the envelope and omissions ([CHANGELOG](../../CHANGELOG.md)). v0.2.1, v0.2.3 and v0.3.0 produce identical counts and sizes for every case. v0.3.0 didn't change `sigs` packing further.
- **Compact keeps signatures and doc lines, but drops some metadata.** Each entry is `L<line>: <signature>  // <doc>`, grouped by file. It omits each symbol's `id`, `qualified_name`, `kind`, `visibility` and per-symbol provenance, which the default JSON carries.
- **The selection is mostly the same symbols, with more of them.** At 3,000 tokens, v0.2.0's ripgrep selection is an exact prefix of v0.3.0's compact selection. On Cobra, the first 33 symbols match. v0.3.0 then lists the public `CheckErr` ahead of the private helper `tmpl`, which v0.2.0 included.
- v0.2.0 rejects `--compact` with `invalid_argument`. Those 12 rows are recorded as failures.

## Build

Each tag was built in release mode with rustc 1.97.0. Go symbols used the Go 1.22.2 toolchain. SHA-256 of `sirius`: v0.2.0 `efc60ea8…`, v0.2.1 `e33008f7…`, v0.2.3 `43b26f78…`, v0.3.0 `27804cc6…`. Rerun with:

```
python3 eval/sigs-2026-12/run.py <workspace-with-ripgrep-and-cobra> v0.2.0=<bin> v0.2.1=<bin> v0.2.3=<bin> v0.3.0=<bin>
```
