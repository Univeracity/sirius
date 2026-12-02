<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/sirius-lockup-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/sirius-lockup-light.svg">
  <img alt="Sirius" src="assets/sirius-lockup-dark.svg" width="520">
</picture>

**Compact code intelligence for Rust and Go.**

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-0369A1?labelColor=0B1020)](LICENSE) [![Status: Alpha](https://img.shields.io/badge/status-alpha-5CE1FF?labelColor=0B1020)](CHANGELOG.md)

Give coding agents the API signatures, resolved callers, and compiler diagnostics they need to make a change. Sirius compacts that context to reduce token use and works with your existing Rust and Go toolchains through a CLI and a local MCP server.

</div>

## Try Sirius

From a checkout on Linux or macOS, install with stable Rust and Go 1.22 or newer. Put `~/.local/bin` on your `PATH`. The installer uses `rustup` to add `rust-analyzer` when needed.

```bash
bash scripts/install-local.sh
sirius demo
```

The demo creates a temporary Rust and Go workspace and shows a compact API map, a caller lookup, and a review report. Pass `--keep` to keep the demo workspace. Prebuilt archives are published on [GitHub Releases](https://github.com/Univeracity/sirius/releases) starting with `v0.2.0`, or you can install from source as above.

<!-- GitHub gives even table rows a theme-aware background. The empty first row keeps each expanded body in a single shaded cell. -->
<details>
<summary>Install just the binaries you need</summary>

<table width="100%">
<tr></tr>
<tr><td>

From a Sirius checkout:

```bash
cargo install --path crates/sirius-cli --locked
cargo install --path crates/sirius-mcp --locked
```

The first command installs `sirius`. The second installs the optional MCP server. With a direct Cargo install, provide `rust-analyzer` separately for Rust semantic lookups. For Go, Sirius can build its bundled helper on demand. Use a Go toolchain that supports the target repository, including when building the helper used for type checking.

</td></tr>
</table>

</details>

## Use Sirius in a repository

| Need | Command |
| --- | --- |
| Map the public API within a token budget | `sirius sigs --budget 1200 --human` |
| Find a symbol and its resolved callers | `sirius explain SYMBOL --with-impact --strict-provenance --human` |
| Pack repeated reference locations into one response | `sirius impact SYMBOL --compact --strict-provenance` |
| Check an edit and see which diagnostics changed | `sirius check --human`, then `sirius check --since SNAPSHOT_ID --human` |
| Find and run tests affected by a diff | `sirius test --affected --human` |
| Review new hazards, policy violations, and unfinished code | `sirius review --base origin/main --format markdown` |

Commands emit JSON by default. `--human` is for terminal use. `review` and `trust` also support Markdown.

<details>
<summary>Scopes, project rules, and repeat queries</summary>

<table width="100%">
<tr></tr>
<tr><td>

- Semantic lookup accepts an exact symbol, an unambiguous qualified suffix, a symbol ID, or a workspace-relative `file:line`. With `impact --compact`, `reference_groups` contains one-based `[line, column]` positions by file and enclosing declaration. The MCP equivalent is `sirius_impact` with `compact: true`.
- When you know the Rust definition location, use `file:line` to identify the declaration directly. Sirius still resolves references across the workspace.
- For a Rust semantic lookup that misses the source index, Sirius can resolve Cargo-qualified library paths such as `grep::searcher::Searcher::search_path` through re-exports in the analyzer's active configuration. The definition must map back to a source declaration in the workspace.
- Use repeatable workspace-relative `--scope` arguments to focus on paths. `check --package-only` narrows compiler invocations to the selected packages. Regular Rust `check` covers the workspace, and scoped `profile check` still runs workspace-level format and lint checks before filtering findings.
- Run `sirius profile init` to create `.sirius.toml` and `sirius profile check` to check its rules. Rules cover formatting and patterns such as Rust panics and ignored Go call results. `sirius holes` finds markers such as `todo!()`, `unimplemented!()`, and `// sirius:hole`.
- Use `--session ID` for CLI query deltas and `--fresh` to request the full report. Legacy MCP connections automatically use a per-connection query cache. With modern MCP, queries return full reports and `check` and `test` accept explicit `since` snapshot IDs.
- Rust caller lookups reuse a warm `rust-analyzer` broker when available. The first lookup can wait for indexing. Use `sirius daemon status --human` to check it or `--no-daemon` for one-shot lookups.

</td></tr>
</table>

</details>

## Connect a coding agent

Sirius supports Claude Code, Codex CLI, Grok Build, and Antigravity over stdio MCP. For Claude Code, Codex CLI, or Antigravity, preview registration with `sirius agent-connect HOST --dry-run`, using `claude`, `codex`, or `antigravity` for `HOST`.

Run `sirius agent-connect HOST` to register MCP. Add `--with-skill` to install the [Sirius agent skill](skills/sirius/SKILL.md) alongside it, or use `--skill-only` for shell use. Check the result with `sirius agent-status --human` and open a fresh session to load it.

For Grok Build’s Terminal UI, run the following from a trusted workspace with `sirius-mcp` on your `PATH`.

```bash
grok mcp add --scope project sirius -- "$(command -v sirius-mcp)" --root "$PWD"
grok --trust mcp doctor sirius
```

For Grok Build’s Agents Window, `sirius agent-connect cursor` writes the `.cursor/mcp.json` registration it reads. [Terminal UI MCP setup](https://docs.grok.com/build/features/mcp-servers) · [Agents Window MCP setup](https://docs.grok.com/build/agents-window/mcp)

<details>
<summary>Manual MCP setup and protocol choices</summary>

<table width="100%">
<tr></tr>
<tr><td>

Configure your client to launch `sirius-mcp` over stdio. The server confines tool calls to its launch directory by default, and refuses overly broad implicit launch directories (`/` or your home directory) at startup. Set `--root /path/to/workspace` or `SIRIUS_ROOT` if the client launches it from another directory. Relative tool roots are resolved within that boundary. Use `--allow-any-root` for an explicitly unrestricted registration. The server exposes 11 tools on both MCP `2026-07-28` and the legacy initialization path (`2024-11-05` through `2025-11-25`).

For Codex CLI `0.171.0`, the standard registration works with the legacy protocol. To opt into `2026-07-28`, add the feature and the server-specific environment setting to your Codex configuration. A trusted project's `.codex/config.toml` can scope the configuration to that project.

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

To share the warm index across separate Codex sessions, run `sirius daemon start` from a host terminal for the same workspace and keep it running while the sessions use it. Use the same `SIRIUS_DAEMON_SOCK` in the host terminal and the MCP server if you configured one. Run `sirius daemon status --human` in that terminal to see whether the broker is reachable and which workspaces it hosts.

</td></tr>
</table>

</details>

## Review pull requests

Use [the GitHub Action](.github/actions/sirius-review/action.yml) to put findings in the job summary. On trusted checkouts, Sirius combines a diff-scoped authority scan, project rules, and typed holes. On untrusted fork PRs, the default action runs the read-only authority scan and fails on newly detected hazards or incomplete coverage.

<details>
<summary>GitHub Actions example and trust boundaries</summary>

<table width="100%">
<tr></tr>
<tr><td>

In a `pull_request` workflow, check out enough history to resolve the PR base. Pin the action and CLI install to a release tag (such as `v0.2.0`) or commit SHA from `Univeracity/sirius`.

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 0

- name: Install Sirius
  run: cargo install --locked --git https://github.com/Univeracity/sirius --tag v0.2.0 sirius-cli

- name: Review pull request
  uses: Univeracity/sirius/.github/actions/sirius-review@v0.2.0
  with:
    base-ref: ${{ github.event.pull_request.base.sha }}
    fail-on-holes: "true"
```

The runner needs the relevant language toolchains for full reviews. The action defaults to `mode: auto` and `fail-on-hazards: auto`. It uses the read-only `trust` mode for forks and `pull_request_target`, and it rejects an explicit `mode: review` under `pull_request_target`. Keep any later steps in that job from building or executing an untrusted checkout.

In other CI systems, run `sirius review --base BASE_REF --format markdown` on trusted code. For untrusted code, use `sirius trust --diff --base BASE_REF --fail-on-hazards --format markdown`. [Security policy](SECURITY.md)

</td></tr>
</table>

</details>

## Evidence

On one Cobra caller lookup, Codex CLI with Sirius used **28.7% fewer median total tokens** (77,871 → 55,504) and needed three median tool calls instead of six. Each workflow ran five times, and every run returned the exact caller set. [Cobra benchmark and run data](eval/external-2026-12/README.md)

<details>
<summary>Results across repositories, tasks, and transports</summary>

<table width="100%">
<tr></tr>
<tr><td>

- **Ripgrep caller lookup.** Across five runs per workflow, median total tokens fell 2.7%, mean token use rose 8.0%, and median wall time rose 29.7%. The shell sandbox prevented broker reuse, so each Sirius lookup paid for indexing. Every run returned the exact caller set. [Ripgrep benchmark](eval/external-2026-12/README.md)
- **Rust MCP SDK pilot.** On one cross-file lookup, Sirius CLI used 44% fewer total tokens with Codex CLI and 33% fewer with Claude Sonnet. Each model ran once per workflow. Both agents answered correctly with half as many tool calls, and cold indexing added wall time. [Pilot and raw traces](docs/gate2-external-benchmark.md)
- **Warm compact MCP.** In three pairs of Codex sessions with a shared warm broker, flat and compact ripgrep reports returned all 73 positions. The compact report used 46% fewer bytes and median total model tokens fell 34% for this task, including cached input. [Warm MCP pilot](eval/external-2026-12/expansion.md#live-codex-comparison-on-ripgrep)
- **External coverage.** Sirius produced budgeted API maps on ten pinned Rust and Go repositories. The expanded tests include exact reference comparisons on Tokio and clap, compiler-verified lookup on chi, and a package-scoped Prometheus check. [Repository evidence](eval/external-2026-12/expansion.md)
- **Go edit and verification.** Both arms passed the independent grader on the Codex `mcp-go` task. Sirius CLI used about 10% fewer total tokens and 16 tool calls versus 20 for the raw shell. Each arm ran once. [Cross-file lookup and MCP evaluation](docs/gate4-crossfile-and-mcp-eval.md)
- **API maps.** With a budget of 1,200, the estimated token count of a `sigs` result ranged from 417 to 489 across four pinned Rust and Go repositories. These are estimates for the selected API entries. [Output sizes and latency](docs/gate2-external-benchmark.md#part-a--deterministic-context--latency-across-4-external-agentic-repos-685783-loc)
- **MCP overhead.** All six live MCP runs in the cross-file comparison passed the independent grader. The 11 tool schemas added about 2.5k–3.5k prompt tokens per turn in that setup, mostly served from cache. For short lookups with shell access, the CLI used fewer total input tokens in these runs. [MCP comparison](docs/gate4-crossfile-and-mcp-eval.md)
- **Small edits and longer sessions.** On 50–130 line fixtures both arms already passed on the first attempt. Additional Sirius calls raised token usage by about 9–10%. Multi-turn and greenfield results varied by task, model, and turn. [Small-fixture comparison](docs/gate1-and-phase2-report.md) · [Multi-turn and greenfield comparison](docs/gate3-multiturn-and-greenfield.md)

The live comparisons used author-defined tasks with one to five runs per task, arm, and model. The reports include per-run telemetry and show cases with higher token use, toolchain fallbacks, and cold-start costs. Total token counts and model billing can differ because providers price cached input and output differently.

</td></tr>
</table>

</details>

## Provenance and limits

Findings carry a provenance tier where applicable. Use `--strict-provenance` when a caller result must be backed by `rust-analyzer` or Go type checking. `check`, `test`, `profile check`, `review`, `impact`, and `explain --with-impact` may run project toolchains or code. Use them on trusted workspaces.

<details>
<summary>What the reports can establish</summary>

<table width="100%">
<tr></tr>
<tr><td>

- `lsp_resolved` and `compiler_verified` report results from `rust-analyzer` and Go type checking, respectively, for semantic lookups. `ast_only` marks syntax-derived findings. `advisory` marks findings that merit review.
- When Cargo cannot resolve a Rust workspace's dependency graph, strict reference lookups return `workspace_unresolved`. A non-strict lookup of an identified declaration falls back to syntax and includes the Cargo failure in its warnings.
- `trust` reports added lines with signals such as unsafe code, subprocess execution, build-configuration changes, or unscanned source. A zero count means the scan found no new hazard syntax in its coverage. Existing wrappers and macros can still carry authority.
- Reports disclose unreadable and unscanned files. Gated `trust` and `review` fail when required scan coverage is incomplete.
- Additional languages can be added with the external adapter protocol. Rust and Go adapters analyze their own language. Cross-language FFI call graphs are outside the supported scope. [Adapter specification](docs/ADAPTER-SPEC.md) · [Security and supported use](SECURITY.md)

</td></tr>
</table>

</details>

## Reference

[Engine and output contract](docs/design-v0.2.md) · [Adapter specification](docs/ADAPTER-SPEC.md) · [Security internals](docs/SECURITY-INTERNALS.md) · [Contributing](CONTRIBUTING.md) · [Changelog](CHANGELOG.md)

Apache-2.0. [License](LICENSE) · [Notices](NOTICE)
