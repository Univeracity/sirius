<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/sirius-lockup-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/sirius-lockup-light.svg">
    <img alt="Sirius" src="assets/sirius-lockup-dark.svg" width="460">
  </picture>
</p>

<p align="center">
  <strong>Compact code intelligence for coding agents.</strong>
</p>

<p align="center">
  Bundled Rust and Go intelligence, a TypeScript adapter, and preview adapters for Python, C++, C#, and C through one CLI and MCP contract.
</p>

<p align="center">
  <a href="LICENSE"><img alt="Apache-2.0 license" src="assets/badge-license.svg"></a>
  <a href="https://github.com/Univeracity/sirius/actions/workflows/ci.yml"><img alt="CI status" src="https://github.com/Univeracity/sirius/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://crates.io/crates/sirius-cli"><img alt="Version 0.5.1" src="assets/badge-version.svg"></a>
  <a href="#connect-a-coding-agent"><img alt="MCP 2026-07-28" src="assets/badge-mcp.svg"></a>
  <a href="CHANGELOG.md"><img alt="Status: Alpha" src="assets/badge-status.svg"></a>
</p>

<p align="center">
  <a href="https://univeracity.com/sirius/">Website</a> ·
  <a href="#try-sirius">Try Sirius</a> ·
  <a href="#what-it-looks-like">Examples</a> ·
  <a href="#use-sirius-in-a-repository">Commands</a> ·
  <a href="#connect-a-coding-agent">Agents &amp; MCP</a> ·
  <a href="#review-pull-requests">PR review</a> ·
  <a href="#evidence">Evidence</a> ·
  <a href="#provenance-and-limits">Limits</a> ·
  <a href="#reference">Reference</a>
</p>

---

Sirius gives coding agents API signatures, resolved callers, compiler diagnostics, and diff-scoped PR review signals within a hard token budget. The CLI and local stdio MCP server share the same contract. Rust (`syn`, `cargo`, `rust-analyzer`) and Go (`go/types`, `go vet`, `go test`) support ships in the bundle. The first-party [TypeScript](adapters/typescript/README.md) and [preview adapters](adapters/README.md) use the open [`sirius.adapter.v1`](docs/ADAPTER-SPEC.md) protocol.

## Try Sirius

On Linux or macOS, install from [crates.io](https://crates.io/crates/sirius-cli) (requires stable Rust; add `rust-analyzer` + `rust-src` for Rust semantic lookups and Go 1.22+ for Go workspaces) or grab prebuilt archives from [GitHub Releases](https://github.com/Univeracity/sirius/releases):

```bash
cargo install sirius-cli sirius-mcp --locked   # or: cargo binstall sirius-cli
sirius demo
```

For Linux on ARM64 (including an ARM Linux VM on Apple Silicon), use the GNU/Linux target `aarch64-unknown-linux-gnu`. Build from source with the command above when your release has no matching archive. Run the Linux binaries inside the VM and use `aarch64-apple-darwin` on the macOS host.

`sirius-cli` installs `sirius`; `sirius-mcp` installs the optional MCP server (Node-free). `sirius demo` creates a temporary Rust and Go workspace and runs a compact API map, a compiler-verified caller lookup, and a review report (pass `--keep` to inspect the workspace).

For **TypeScript** workspaces (Node 20+), install the first-party [`sirius-typescript`](https://www.npmjs.com/package/sirius-typescript) package (places `sirius-adapter-typescript` on your `PATH`; see [adapters/typescript/README.md](adapters/typescript/README.md) for source builds):

```bash
npm install -g sirius-typescript
```

For **Python**, **C++**, **C#** and **C** workspaces (Python 3.11+), install the first-party [`sirius-python`](https://pypi.org/project/sirius-python/), [`sirius-cpp`](https://pypi.org/project/sirius-cpp/), [`sirius-csharp`](https://pypi.org/project/sirius-csharp/) or [`sirius-c`](https://pypi.org/project/sirius-c/) preview packages from PyPI (see [adapters/README.md](adapters/README.md) for Linux `bwrap` semantic `impact` backend setup and source checkouts):

```bash
pip install sirius-python   # zero-dependency Python adapter (sigs, lookup, trust, holes, impact)
pip install sirius-cpp      # C++ adapter (sigs, lookup, impact; includes sirius-cpp-build-index)
pip install sirius-csharp   # C# adapter (sigs, lookup, trust, holes, impact; includes sirius-csharp-build-index)
pip install sirius-c        # C adapter (sigs, lookup, impact; installs sirius-cpp for its shared helper)
```

The C# and C adapters require Sirius 0.5.1 or newer. Semantic `impact` for C++, C# and C also needs a locally built libclang or Roslyn helper.

<details>
<summary>Install from a checkout and toolchain notes</summary>

From a Sirius checkout (installs `sirius`, `sirius-mcp`, and `sirius-go-helper` into `~/.local/bin` and adds `rust-analyzer` and `rust-src` via `rustup` when needed):

```bash
bash scripts/install-local.sh
```

Or install individual crates from a checkout:

```bash
cargo install --path crates/sirius-cli --locked
cargo install --path crates/sirius-mcp --locked
```

With a Cargo or binary install, provide `rust-analyzer` and `rust-src` separately (for example `rustup component add rust-analyzer rust-src`) for Rust semantic lookups. For Go, Sirius builds its bundled helper on demand when not already on `PATH`. Use a Go toolchain that supports the target repository, including when building the helper used for type checking.

</details>

## What it looks like

Compact, compiler-verified Go caller lookup on `spf13/cobra`:

```text
$ sirius impact Command.Find --lang go --strict-provenance --compact --text
sirius impact cobra.Command.Find (command.go:757) [CompilerVerified] refs=11/11 files=4 tests=2
  command.go Command.ExecuteC [1123:23]
  command.go Command.InitDefaultHelpCmd [1276:27, 1294:27]
  command_test.go [test] TestFind [2866:32]
  completions.go Command.InitDefaultCompletionCmd [792:29]
  completions.go Command.getCompletions [343:38]
  completions.go Command.initCompleteCmd [297:22]
  completions_test.go [test] TestDefaultCompletionCmd [2549:32, 2563:32, 2579:32, 2594:28]
```

Token-budgeted Rust API map on `BurntSushi/ripgrep`:

```text
$ sirius --scope crates/searcher/src/searcher sigs --budget 700 --lang rust --text
sirius sigs (7/119 symbols, ~690/700 tokens) [root: ~/src/ripgrep]

crates/searcher/src/searcher/mmap.rs:
  L13: pub struct MmapChoice  // Controls the strategy used for determining when to use memory maps.
  L22: impl Default for MmapChoice { fn default() -> MmapChoice }
  L49: impl MmapChoice { pub unsafe fn auto() -> MmapChoice }  // Use memory maps when they are believed to be advantageous.
  L54: impl MmapChoice { pub fn never() -> MmapChoice }  // Never use memory maps, no matter what. This is the default.

crates/searcher/src/searcher/mod.rs:
  L55: pub struct BinaryDetection  // The behavior of binary detection while searching.
  L62: impl BinaryDetection { pub fn none() -> BinaryDetection }  // No binary detection is performed. Data reported by the searcher may
  L127: pub struct Encoding  // An encoding to use when searching.

Omitted 112 symbol(s) due to budget. Narrow with a path scope or `sirius explain <symbol>`.
```

Compiler-verified TypeScript caller lookup on `adapters/typescript` (via `sirius-typescript`):

```text
$ sirius -r . impact readFileConfined --lang typescript --compact --strict-provenance --text
sirius impact src.host.readFileConfined (src/host.ts:563) [CompilerVerified latency=1412ms] refs=11/11 files=4 tests=0
  src/check.ts readResult [196:5]
  src/host.ts confinedFileExists [559:5]
  src/host.ts host [787:7]
  src/host.ts makeConfinedParseHost [711:7]
  src/host.ts nm [854:14]
  src/host.ts strictConfigExists [866:5]
  src/host.ts text [754:18]
  src/impact.ts readResult [126:5]
  src/impact.ts text [248:16]
  src/impact.ts text [342:18]
  src/tsconfig.ts text [210:16]
```

## Use Sirius in a repository

| Need | Command |
| --- | --- |
| Map the public API within a token budget | `sirius sigs --budget 1200 --text` *(or `--compact` for grouped JSON)* |
| Find a symbol and its resolved callers | `sirius explain SYMBOL --with-impact --strict-provenance --text` |
| Pack repeated reference locations into one response | `sirius impact SYMBOL --compact --strict-provenance` |
| Check an edit and see which diagnostics changed | `sirius check --text`, then `sirius check --since SNAPSHOT_ID --text` |
| Find and run tests affected by a diff | `sirius test --affected --text` |
| Review new hazards, policy violations, and unfinished code | `sirius review --base origin/main --format markdown` |

Commands emit compact JSON by default with total-response token budgeting and a single summary omission entry when truncated. Pass `--text` (alias: `--human`) for dense plain text suited to both agents with shell access and terminals, or `--compact` on `sigs` / `impact` (and MCP `compact: true`) for file- or declaration-grouped JSON. `review` and `trust` also support `--format markdown`.

<details>
<summary>Scopes, project rules, and repeat queries</summary>

- Semantic lookup accepts an exact symbol, an unambiguous qualified suffix, a symbol ID, or a workspace-relative `file:line`. With `impact --compact`, `reference_groups` contains one-based `[line, column]` positions by file and enclosing declaration (`sirius_impact` with `compact: true` over MCP). With `sigs --compact`, `files` groups signature lines by file (`sirius_sigs` with `compact: true` over MCP).
- When you know the Rust definition location, use `file:line` to identify the declaration directly. Sirius still resolves references across the workspace.
- For a Rust semantic lookup that misses the source index, Sirius can resolve Cargo-qualified library paths such as `grep::searcher::Searcher::search_path` through re-exports in the analyzer's active configuration. The definition must map back to a source declaration in the workspace.
- Use repeatable workspace-relative `--scope` arguments to focus on paths. `check --package-only` narrows compiler invocations to the selected packages. Regular Rust `check` covers the workspace, and scoped `profile check` and `review` still run workspace-level format and lint checks before filtering findings. Add `--package-only` or `-p <crate>` to limit those checks to the selected Cargo packages. The report lists the packages covered.
- Run `sirius profile init` to create `.sirius.toml` and `sirius profile check` to check its rules. Rules cover formatting and patterns such as Rust panics and ignored Go call results. `sirius holes` finds markers such as `todo!()`, `unimplemented!()`, and `// sirius:hole`.
- Use `--session ID` for CLI query deltas and `--fresh` to request the full report. Legacy MCP connections automatically use a per-connection query cache. With modern MCP, queries return full reports and `check` and `test` accept explicit `since` snapshot IDs.
- Rust caller lookups reuse a warm `rust-analyzer` broker when available. The first lookup can wait for indexing. Use `sirius daemon status --text` to check it or `--no-daemon` for one-shot lookups.

</details>

## Connect a coding agent

Sirius supports Claude Code, Codex CLI, Grok Build, and Antigravity over stdio MCP. For Claude Code, Codex CLI, or Antigravity, preview registration with `sirius agent-connect HOST --dry-run`, using `claude`, `codex`, or `antigravity` for `HOST`.

Run `sirius agent-connect HOST` to register MCP. Add `--with-skill` to install the [Sirius agent skill](skills/sirius/SKILL.md) alongside it, or use `--skill-only` for shell use. Check the result with `sirius agent-status --text` and open a fresh session to load it. For Nushell-based skill harnesses, [Hedronite/bezel](https://github.com/Hedronite/bezel/tree/main/.agents/skills/sirius) also maintains a community `sirius.nu` skill wrapper.

For Grok Build's Terminal UI, run the following from a trusted workspace with `sirius-mcp` on your `PATH`:

```bash
grok mcp add --scope project sirius -- "$(command -v sirius-mcp)" --root "$PWD"
grok --trust mcp doctor sirius
```

For Grok Build's Agents Window, `sirius agent-connect cursor` writes the `.cursor/mcp.json` registration it reads. [Terminal UI MCP setup](https://docs.grok.com/build/features/mcp-servers) · [Agents Window MCP setup](https://docs.grok.com/build/agents-window/mcp)

<details>
<summary>Manual MCP setup and protocol choices</summary>

Configure your client to launch `sirius-mcp` over stdio. The server confines tool calls to its launch directory by default, and refuses overly broad implicit launch directories (`/` or your home directory) at startup. Set `--root /path/to/workspace` or `SIRIUS_ROOT` if the client launches it from another directory. Relative tool roots are resolved within that boundary. Use `--allow-any-root` for an explicitly unrestricted registration. The server exposes 11 tools on both MCP `2026-07-28` and the legacy initialization path (`2024-11-05` through `2025-11-25`).

For Codex CLI `0.171.0`, the standard registration works with the legacy protocol. To opt into `2026-07-28`, add the feature and the server-specific environment setting to your Codex configuration. A trusted project's `.codex/config.toml` can scope the configuration to that project:

```toml
[features]
mcp_2026_07_28 = true

[mcp_servers.sirius]
command = "sirius-mcp"
args = ["--root", "/path/to/workspace"]

[mcp_servers.sirius.env]
CODEX_MCP_PROTOCOL_VERSION = "2026-07-28"
```

Use the absolute binary path if Codex cannot find `sirius-mcp` on its launch `PATH`. To check a project-level Codex registration, run `codex mcp get sirius --json` from the project root. [Codex MCP configuration](https://developers.openai.com/codex/mcp) · [MCP stdio transport](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio)

Under the Linux Codex shell sandbox, use the registered `sirius_impact` or `sirius_explain` with impact enabled for repeated Rust semantic lookups. The stdio server can reuse the Rust analyzer broker for its configured workspace. To give that server a dedicated broker, set `SIRIUS_DAEMON_SOCK` in its environment table to an absolute socket path in an owner-only directory. [Broker replay and measurements](eval/external-2026-12/ripgrep-analysis.md#warm-lookups-through-codex)

Codex can require approval for semantic lookups because they can run workspace toolchains. If a noninteractive run reports that MCP approval is required, the call stopped before reaching Sirius. For a trusted checkout, approve the specific tool for that run with `codex exec -c 'mcp_servers.sirius.tools.sirius_impact.approval_mode="approve"' …`. [Codex MCP tool approvals](https://developers.openai.com/codex/mcp)

To share the warm index across separate Codex sessions, run `sirius daemon start` from a host terminal for the same workspace and keep it running while the sessions use it. Use the same `SIRIUS_DAEMON_SOCK` in the host terminal and the MCP server if you configured one. Run `sirius daemon status --text` in that terminal to see whether the broker is reachable and which workspaces it hosts.

</details>

## Review pull requests

Use [the GitHub Action](.github/actions/sirius-review/action.yml) to put findings in the job summary. On trusted checkouts, Sirius combines a diff-scoped authority scan, project rules, and typed holes. On untrusted fork PRs, the default action runs the read-only authority scan and fails on newly detected hazards or incomplete coverage.

<details>
<summary>GitHub Actions example and trust boundaries</summary>

In a `pull_request` workflow, check out enough history to resolve the PR base. Pin the action and CLI install to a release tag (such as `v0.4.3`) or commit SHA from `Univeracity/sirius`:

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 0

- name: Install Sirius
  run: cargo install --locked --git https://github.com/Univeracity/sirius --tag v0.4.3 sirius-cli

- name: Review pull request
  uses: Univeracity/sirius/.github/actions/sirius-review@v0.4.3
  with:
    base-ref: ${{ github.event.pull_request.base.sha }}
    fail-on-holes: "true"
```

The runner needs the relevant language toolchains for full reviews. The action defaults to `mode: auto` and `fail-on-hazards: auto`. It uses the read-only `trust` mode for forks and `pull_request_target`, and it rejects an explicit `mode: review` under `pull_request_target`. Keep any later steps in that job from building or executing an untrusted checkout.

In other CI systems, run `sirius review --base BASE_REF --format markdown` on trusted code. For untrusted code, use `sirius trust --diff --base BASE_REF --fail-on-hazards --format markdown`. See [SECURITY.md](SECURITY.md) for the full trust model.

</details>

## Evidence

On one Cobra caller lookup, Codex CLI with Sirius used **28.7% fewer median total tokens** (77,871 → 55,504) and needed three median tool calls instead of six. Each workflow ran five times, and every run returned the exact caller set. [Cobra benchmark and run data](eval/external-2026-12/README.md)

<details>
<summary>Results across repositories, tasks, and transports</summary>

- **Ripgrep caller lookup.** Across five runs per workflow, median total tokens fell 2.7%, mean token use rose 8.0%, and median wall time rose 29.7%. The shell sandbox prevented broker reuse, so each Sirius lookup paid for indexing. Every run returned the exact caller set. [Ripgrep benchmark](eval/external-2026-12/README.md)
- **Rust MCP SDK pilot.** On one cross-file lookup, Sirius CLI used 44% fewer total tokens with Codex CLI and 33% fewer with Claude Sonnet. Each model ran once per workflow. Both agents answered correctly with half as many tool calls, and cold indexing added wall time. [Pilot and raw traces](docs/gate2-external-benchmark.md)
- **Warm compact MCP.** In three pairs of Codex sessions with a shared warm broker, flat and compact ripgrep reports returned all 73 positions. The compact report used 46% fewer bytes and median total model tokens fell 34% for this task, including cached input. [Warm MCP pilot](eval/external-2026-12/expansion.md#live-codex-comparison-on-ripgrep)
- **External coverage.** Sirius produced budgeted API maps on ten pinned Rust and Go repositories. The expanded tests include exact reference comparisons on Tokio and clap, compiler-verified lookup on chi, and a package-scoped Prometheus check. [Repository evidence](eval/external-2026-12/expansion.md)
- **Go edit and verification.** Both arms passed the independent grader on the Codex `mcp-go` task. Sirius CLI used about 10% fewer total tokens and 16 tool calls versus 20 for the raw shell. Each arm ran once. [Cross-file lookup and MCP evaluation](docs/gate4-crossfile-and-mcp-eval.md)
- **API maps.** With a budget of 1,200, the estimated token count of a `sigs` result ranged from 417 to 489 across four pinned Rust and Go repositories. These are estimates for the selected API entries. [Output sizes and latency](docs/gate2-external-benchmark.md#part-a--deterministic-context--latency-across-4-external-agentic-repos-685783-loc)
- **Compact `sigs` packing (`v0.2.0` → `v0.3.0`).** On pinned ripgrep, `crates/searcher`, and Cobra checkouts at a 3,000-token budget, `v0.3.0` `sigs --compact` returned 84, 82, and 89 signatures in 11.6–11.7 KB versus 25, 30, and 34 in 14.4–15.3 KB from `v0.2.0` (**3.3–4.2×** more signatures per byte, deterministic across 84 successful runs with zero signature or doc mismatches). [Packing benchmark and run data](eval/sigs-2026-12/README.md)
- **MCP overhead.** All six live MCP runs in the cross-file comparison passed the independent grader. The 11 tool schemas added about 2.5k–3.5k prompt tokens per turn in that setup, mostly served from cache. For short lookups with shell access, the CLI used fewer total input tokens in these runs. [MCP comparison](docs/gate4-crossfile-and-mcp-eval.md)
- **Small edits and longer sessions.** On 50–130 line fixtures both arms already passed on the first attempt. Additional Sirius calls raised token usage by about 9–10%. Multi-turn and greenfield results varied by task, model, and turn. [Small-fixture comparison](docs/gate1-and-phase2-report.md) · [Multi-turn and greenfield comparison](docs/gate3-multiturn-and-greenfield.md)

The live comparisons used author-defined tasks with one to five runs per task, arm, and model. The reports include per-run telemetry and show cases with higher token use, toolchain fallbacks, and cold-start costs. Total token counts and model billing can differ because providers price cached input and output differently.

</details>

## Provenance and limits

Findings carry a provenance tier where applicable. Use `--strict-provenance` when a caller result must be backed by `rust-analyzer`, Go type checking, or the TypeScript compiler. `check`, `test`, `profile check`, `review`, `impact`, and `explain --with-impact` may run project toolchains or code. Use them on trusted workspaces.

- `lsp_resolved` and `compiler_verified` report results from `rust-analyzer`, Go type checking, and the TypeScript compiler, respectively, for semantic lookups. `ast_only` marks syntax-derived findings. `advisory` marks findings that merit review.
- When Cargo cannot resolve a Rust workspace's dependency graph (or an adapter cannot construct a complete project graph, such as a missing or broken `tsconfig.json`), strict reference lookups return `workspace_unresolved`. A non-strict lookup of an identified declaration falls back to syntax and includes the failure in its warnings.
- `trust` reports added lines with signals such as unsafe code, subprocess execution, build-configuration changes, or unscanned source. A zero count means the scan found no new hazard syntax in its coverage. Existing wrappers and macros can still carry authority.
- Reports disclose unreadable and unscanned files. Gated `trust` and `review` fail when required scan coverage is incomplete.
- Rust and Go are bundled; TypeScript is provided as a first-party `sirius.adapter.v1` package (`adapters/typescript`), and additional languages can be added through the same protocol. Each adapter analyzes its own language; cross-language FFI call graphs are outside the supported scope. Linux and macOS are supported today.

## Reference

| Topic | Document |
| --- | --- |
| Engine and output contract (`sirius.code.v1`) | [docs/design-v0.2.md](docs/design-v0.2.md) |
| External language adapter specification (`sirius.adapter.v1`) | [docs/ADAPTER-SPEC.md](docs/ADAPTER-SPEC.md) |
| First-party TypeScript adapter | [adapters/typescript/README.md](adapters/typescript/README.md) |
| Security policy and supported use | [SECURITY.md](SECURITY.md) |
| Security internals and confinement | [docs/SECURITY-INTERNALS.md](docs/SECURITY-INTERNALS.md) |
| Agent skill | [skills/sirius/SKILL.md](skills/sirius/SKILL.md) |
| Community Nushell skill wrapper (Bezel) | [Hedronite/bezel](https://github.com/Hedronite/bezel/tree/main/.agents/skills/sirius) |
| Contributing guide | [CONTRIBUTING.md](CONTRIBUTING.md) |
| Release history | [CHANGELOG.md](CHANGELOG.md) |

## License

Sirius is licensed under [Apache License 2.0](LICENSE). Attribution notices are in [NOTICE](NOTICE).

---

<p align="center">
  A <a href="https://univeracity.com">Univeracity</a> project ·
  <a href="https://univeracity.com/sirius/">univeracity.com/sirius</a>
</p>
