# External corpus expansion

December 1, 2026 · Ten pinned external repositories with recorded Sirius results

## Repository coverage

| Repository | Pin | Sirius workload and evidence |
| --- | --- | --- |
| modelcontextprotocol/rust-sdk | `c78f276` | API map, semantic lookup, and graded live agent tasks. [Evaluation](../../docs/gate2-external-benchmark.md) |
| vercel-labs/agent-desktop | `e3d65c2` | Read-only API map and trust scan. [Evaluation](../../docs/gate2-external-benchmark.md) |
| modelcontextprotocol/go-sdk | `13d3c71` | API map and compiler-backed lookup. [Evaluation](../../docs/gate2-external-benchmark.md) |
| mark3labs/mcp-go | `b61be14` | Graded lookup, audit, and edit verification via CLI and MCP. [Evaluation](../../docs/gate4-crossfile-and-mcp-eval.md) |
| BurntSushi/ripgrep | `3e85c6c` | Graded caller lookup and an independent 73-position oracle for `Match::start`. [Evaluation](README.md) · [Analysis](ripgrep-analysis.md) |
| spf13/cobra | `adbc881` | Graded caller lookup with an independent Go type-checker oracle. [Evaluation](README.md) |
| tokio-rs/tokio | `bc38d82` | Strict lookup of bounded MPSC `channel` at `tokio/src/sync/mpsc/bounded.rs:159`. The full report matched all 156 file and line positions from a direct `rust-analyzer` query. Upstream `sync_mpsc` passed 107 tests under Cargo `--features full`. |
| clap-rs/clap | `275db34` | Strict `Command::try_get_matches_from` lookup. The full report matched 722 direct analyzer positions when both runs enabled build scripts and proc macros. Upstream `clap_builder` passed 83 library tests. |
| go-chi/chi | `c64ed7d` | Strict `RouteContext` lookup found ten compiler-verified sites in build-visible packages, including test callers. Source inspection matched all ten. The Go toolchain excludes the `_examples` directory from this query. The root package and middleware tests passed. |
| prometheus/prometheus | `abe91c0` | Offline, package-scoped `sirius check` selected `go:./model/labels` and passed with zero errors. `go test ./model/labels` also passed on that pin. |

The four new checkouts used the full SHAs listed in the [candidate and task notes](../benchmark-candidates.md). Rust tests used Rust and `rust-analyzer` 1.97.0. Tokio's checkout has no committed lockfile, so its generated evaluation lockfile is represented by SHA-256 `2dde5f46e6fdb77356687f94ca251913e4f015410334d48a58aa18dd09d44b14`. Chi and Prometheus used Go 1.26.10, and the helper used for Chi was built with the same version. Analyzer reference checks used the compiled workspace configuration for their oracle runs. Upstream test feature flags and scoped verification are stated separately.

## Changes driven by these checks

- Semantic lookup accepts an exact name, an unambiguous qualified suffix, a symbol ID, or a workspace-relative `file:line`. Ambiguity returns the candidate IDs. Rust trait methods are independently addressable, while API map output keeps trait members grouped under their trait.
- Rust reference attribution uses syntax spans for the nearest enclosing function and for test-module membership. Each referenced file is read and parsed once per query. Semantic `explain` also skips the preliminary lexical reference scan.
- `impact --compact` and MCP `sirius_impact` with `compact: true` group one-based line and column pairs by source context. Single references retain a declaration line where available, and repeated references share one signature. Compact reports carry affected file and test counts.
- The Chi failure identified missing exports for dependencies used only by tests. Sirius now requests those compiler exports and filters synthetic test build packages while identifying the source packages to inspect.
- A broken Rust workspace returned a false empty result in the initial broker and one-shot probes. A reported analyzer workspace error now takes precedence over the reference response, so strict lookups fail and the normal mode can label a syntax fallback.

## Compact report measurements

The release build produced a nonempty `sigs --budget 1200` result for every pinned repository. All ten stayed within the estimated item budget and reported complete reads. The [machine-readable results](expansion-results.json) record the full revisions, API map counts, release binary fingerprint, and reference-packing samples.

Five warm repetitions alternated flat and compact reports on each lookup. Each pair of full-budget reports had the same reference positions, including columns. At the ordinary 1,500-token item budget, all five lookups showed at least as many positions in compact mode:

| Target | Total positions | Positions shown, flat → compact | Median response bytes, flat → compact | Median elapsed ms, flat → compact |
| --- | ---: | ---: | ---: | ---: |
| ripgrep `Match::start` | 73 | 29 → 56 | 9,014 → 8,140 | 322 → 320 |
| Tokio bounded MPSC `channel` | 156 | 29 → 34 | 18,250 → 9,028 | 782 → 790 |
| clap `Command::try_get_matches_from` | 722 | 27 → 59 | 46,525 → 9,228 | 526 → 535 |
| chi `RouteContext` | 10 | 10 → 10 | 2,871 → 2,117 | 285 → 289 |
| Sirius `match_lookup_symbols` | 8 | 8 → 8 | 3,013 → 1,751 | 180 → 182 |

Compact mode reduced the median response bytes in every case and increased budgeted coverage in three. Warm CLI elapsed time stayed close to the flat report. Compact reports keep singleton source anchors and carry counts for affected files and tests. These measurements describe local tool payloads and elapsed time.

The independent [Rust oracle](rust-oracle.py) takes a checkout, a definition file and line, and the identifier. Use `--enable-build-scripts` when matching a build configuration that includes proc-macro expansions, as in the clap comparison. No index warm-up is counted in the medians above. Tests of the broken workspace ran through both the broker and the one-shot client. Both rejected strict lookup after the analyzer reported a workspace load error and returned an explicitly labeled syntax fallback in normal mode.

### Live Codex comparison on ripgrep

Three pairs of fresh Codex CLI 0.171.0 sessions with GPT-6.2 Sol Low used the same host-started broker on the pinned ripgrep checkout. Both arms used the same MCP tool, a 6,000 estimated item-token budget, and a 12,000 tool-output token limit. The only difference in the request was `compact`. Each session called the tool once, and the run order alternated. Every tool report and final answer matched all 73 independent file-and-line positions, including five lines that each contained two positions. Host indexing took 5.34 seconds before the timed runs.

| Median per run | Flat | Compact |
| --- | ---: | ---: |
| MCP report bytes | 16,057 | 8,680 |
| Total model tokens, including cached input | 56,165 | 36,931 |
| Uncached input tokens | 21,916 | 19,701 |
| End-to-end elapsed time | 18.21 s | 15.80 s |

On this task, compact reports were 46% smaller. Median total tokens fell 34% and median uncached input fell 10%. Individual paired elapsed times ranged from 0.20 seconds slower to 4.51 seconds faster in compact mode. The pilot covers one lookup with a single MCP call and cannot establish typical token or latency savings across agent workflows. [Run data](warm-mcp-results.jsonl) · [Replay script](warm-mcp.py)

To replay, generate the oracle with `python3 rust-oracle.py BENCH --file crates/matcher/src/lib.rs --line 94 --identifier start --minimum 73` and save its standard output. Run `python3 warm-mcp.py BENCH/ripgrep OUTPUT --oracle ORACLE --target-dir BENCH/cache/ripgrep-target --broker-dir /tmp` with the release CLI and MCP binaries built. The script checks the pin, tracks broker identity, and grades both the tool output and the final answer as multisets of file-and-line positions.

### Rust lookups by source location

For semantic lookups with a Rust `file:line` query, Sirius now reads the named source file to identify the declaration. The Rust analyzer still resolves references across the workspace. This also applies to `explain --with-impact`.

Seven alternating before-and-after pairs per workspace used identical CLI commands with one shared, prewarmed broker per workspace. The complete JSON reports matched after removing the timing field. [Per-run timings and build hashes](anchor-results.json)

| Workspace | References returned | Median CLI elapsed time |
| --- | ---: | ---: |
| ripgrep | 73 | 296 → 94 ms |
| Tokio | 156 | 748 → 316 ms |
| clap | 722 | 446 → 285 ms |
| Sirius | 8 | 159 → 43 ms |

### Rust lookups by Cargo-qualified path

Sirius can resolve a Cargo library path when the source index misses it. Cargo supplies the library root and rust-analyzer resolves the path under the workspace's active features and macro expansion. For these pinned lookups, the named query and the simultaneous `file:line` query used the same warm broker and returned the same definition and full set of file, line, and column positions. The file-and-line sets also match the independent analyzer results. [Cargo metadata target fields](https://doc.rust-lang.org/cargo/commands/cargo-metadata.html#json-format)

| Qualified lookup | References |
| --- | ---: |
| `grep_searcher::Searcher::search_path` | 4 |
| `grep::searcher::Searcher::search_path` | 4 |
| `tokio::sync::mpsc::channel` | 156 |
| `clap::Command::try_get_matches_from` | 722 |
| `clap_builder::Command::try_get_matches_from` | 722 |

Resolving a new path can take several seconds on a large workspace, even with a warm broker. A source anchor remains the fast route when a definition location is available. Paths must resolve to a declaration the Sirius source index can represent inside the workspace. [Per-query replay results](public-path-results.jsonl)
