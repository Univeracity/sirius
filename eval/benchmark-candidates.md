# External benchmark candidates

These public Rust and Go repositories extend the existing MCP-SDK-heavy corpus to search, async runtimes, argument parsing, command routing, HTTP middleware, and time-series storage. GitHub stars are rounded from the December 1, 2026 snapshot. Links in the Pin column identify exact source revisions.

| Repository | Language and GitHub stars | Pin | Proposed task and independent check |
| --- | --- | --- | --- |
| [BurntSushi/ripgrep](https://github.com/BurntSushi/ripgrep) | Rust · 70.6k | [`3e85c6c`](https://github.com/BurntSushi/ripgrep/tree/3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f) | Enumerate production and test references to `grep_searcher::Searcher::search_path`, including callers from other crates. Grade exact repository-relative path, line, and enclosing function. Include the unrelated `SearchWorker::search_path` in the candidate search space. |
| [spf13/cobra](https://github.com/spf13/cobra) | Go · 44.9k | [`adbc881`](https://github.com/spf13/cobra/tree/adbc8813901bba65827259daa8e22ff94ec1f30e) | Trace `(*Command).Find` through execution and shell completion, then add a targeted alias-resolution regression test. Grade exact references, the resulting behavior, and `go test ./...`. |
| [tokio-rs/tokio](https://github.com/tokio-rs/tokio) | Rust · 33.9k | [`bc38d82`](https://github.com/tokio-rs/tokio/tree/bc38d827d2c0745120683e5e6a4e7fa2c4d32f98) | Trace bounded `tokio::sync::mpsc::channel` through its public re-export and find the tests exercising close and capacity behavior. Pin Cargo features and grade production callers, re-exports, and test paths as distinct answer fields. |
| [go-chi/chi](https://github.com/go-chi/chi) | Go · 23.2k | [`c64ed7d`](https://github.com/go-chi/chi/tree/c64ed7d6635f33a8b2feaff7dcfa55677023ac7d) | Follow `RouteContext` from the root package into middleware tests and production code. Change one narrowly specified nested-route behavior. Grade the caller set and run the root and middleware tests independently. |
| [clap-rs/clap](https://github.com/clap-rs/clap) | Rust · 17.0k | [`275db34`](https://github.com/clap-rs/clap/tree/275db34ea9ac56b0f07bba784ab77a535bb492cc) | Follow `Command::try_get_matches_from` across builder and derive-facing APIs. Use a small diagnostic edit and independent tests to measure how macro expansion affects completeness and whether toolchain-supported provenance is available. |
| [prometheus/prometheus](https://github.com/prometheus/prometheus) | Go · 68.1k | [`abe91c0`](https://github.com/prometheus/prometheus/tree/abe91c0c81c627d45b3dba0b0ac70124561fb99a) | Map callers of `labels.NewMatcher` in selected matcher consumers and validate a scoped change with package-level tests. Record build tags and toolchain provenance, then measure cold and warm latency on a larger production repository. |

Start with **ripgrep and Cobra**. Their caller lookups are comparable across languages, and both pins fit the available development toolchains. The initial read-only smoke test below establishes basic parsing and budget accounting.

| Repository | `sigs --budget 1200` estimated tokens | Symbols shown | Provenance |
| --- | ---: | ---: | --- |
| ripgrep | 1,196 | 10 of 2,683 | `ast_only` |
| Cobra | 1,178 | 14 of 344 | `ast_only` |

The first [controlled caller-lookup comparison](external-2026-12/README.md) covers both repositories with five live runs per arm and independent grading.

The [ten-repository coverage report](external-2026-12/expansion.md) includes the tested Tokio, clap, chi, and Prometheus workloads and their pinned results.

The pin declares Rust 1.96 for ripgrep, Rust 1.85 for Tokio and clap, Go 1.15 for Cobra, Go 1.24 for chi, and Go 1.26.10 for Prometheus. Use a matching Go toolchain for both the project and the Sirius Go helper. Before admitting a task, run its independent grader and validate the baseline build in a disposable checkout. Exercise the same feature flags, build tags, and dependency-cache policy in both arms. Keep Prometheus for the scale pass once its package-level preflight is reproducible.

## Comparison design

- Freeze the task prompts and answer keys before running agents. Include at least one exact-set caller task and one edit-and-verify task per language. Ground truth for callers should come from an independent language-server or type-checker query plus manual inspection. Ground truth for edits should come from tests.
- Start with raw shell versus Sirius CLI, using the same model, permissions, starting prompt, and tool allowance for five fresh sessions per task and arm. Randomize arm order. Add a Sirius MCP arm on the same task pairs to measure schema overhead directly.
- Report pass rate and caller precision/recall alongside input, cached input, and output tokens, tool calls, and wall time. Record cold and warm Rust indexing separately. Track language-toolchain fallbacks and keep timed-out or failed runs in the denominator.
- Report paired per-task results, then summarize across repositories and agent hosts. Preserve raw traces, pinned revisions, and toolchain versions with the results, including workloads where Sirius costs tokens or leaves work for the agent.

[Existing external-repository benchmark](../docs/gate2-external-benchmark.md) · [Existing CLI/MCP comparison](../docs/gate4-crossfile-and-mcp-eval.md)
