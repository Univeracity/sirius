# Caller lookup on ripgrep and Cobra

December 1, 2026 · Codex CLI 0.171.0 · `gpt-6.2-sol`, medium reasoning · five fresh sessions per task and arm

On one exact-set Cobra method lookup, Sirius CLI used **28.7% fewer median total tokens** and cut median tool calls in half. On one exact-set ripgrep method lookup, median total tokens fell **2.7%**, **mean** total tokens rose **8.0%**, and median wall time rose **29.7%**. All 20 controlled runs returned the correct definition and full caller set. [Per-run metrics](results.jsonl) · [Pinned tasks and answer keys](tasks.json)

## Controlled comparison

| Task | Arm | Exact passes | Median total tokens (range) | Median cached input | Median output tokens | Median tool calls | Median wall time |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Cobra `(*Command).Find` | Raw shell | 5/5 | 77,871 (54,566–95,797) | 55,424 | 753 | 6 | 23.1 s |
| Cobra `(*Command).Find` | Sirius CLI | 5/5 | 55,504 (55,295–73,919) | 35,072 | 521 | 3 | 18.1 s |
| ripgrep `Searcher::search_path` | Raw shell | 5/5 | 76,913 (56,767–78,399) | 51,328 | 472 | 6 | 18.6 s |
| ripgrep `Searcher::search_path` | Sirius CLI | 5/5 | 74,807 (73,962–96,239) | 52,608 | 466 | 6 | 24.1 s |

Total tokens are recorded input plus output. Cached input is already included in the input count. Each Sirius session got a successful semantic result with the requested provenance. The models could verify that result with shell tools. The four ripgrep call sites were in two files, while the 11 Cobra call sites were spread across four production and test files. These are two read-only lookup tasks on one model. [Independent grading and setup](preflight.md)

The Rust dependency cache was populated and a broker was prewarmed on the host. The live Codex runs each reported 5.2–5.4 seconds of analyzer work. A sandbox replay reproduced the one-shot timings and got a permission error connecting to the host broker, so the live Rust result represents cold analyzer lookups. Separate direct host measurements returned all four callers in 5.45 seconds on a cold index and 0.23 seconds end to end on a warm index. Model-level wall time includes verification and shared execution overhead across up to four concurrent sessions. [Trace and code analysis](ripgrep-analysis.md)

## Pilot and environment effects

The first 20 runs also all passed. Trace review showed that some login shells moved out of their target checkouts, particularly in the Cobra comparison, and one Sirius session could not find its Go companion. The controlled rerun disabled login shells for both arms, set the checkout explicitly, and pinned the Go helper. The pilot Cobra median savings were 51.0%, compared with 28.7% after those corrections. [Pilot run metrics](pilot-results.jsonl)

During preflight, incomplete offline Cargo metadata produced a strict-provenance Sirius result with zero references and `lsp_resolved`. After fetching the locked dependencies, both Sirius and the independent Rust oracle found all four references. The live result tables use the complete dependency cache. [Preflight details](preflight.md)

## Build and artifacts

The Sirius 0.1.0 binary came from the local working tree at base commit `3d86efdfdfda75f8bcc274b45eb7e4cf1d85f301`. Its SHA-256 is `c954fda9b7b29a0aba68d633d0cc6cb69d64247d055620044f6997c6ccec16a5`. The Go helper was built with Go 1.22.2 and has SHA-256 `e142649356b67ee07c1457abde29954258c120fdc1e8450d830e4b590ab0f217`. The run machine retains the exact binaries, CLI source diff, and raw Codex traces under its local agent artifacts. [Runner](run.py) · [Output schema](answer-schema.json)
