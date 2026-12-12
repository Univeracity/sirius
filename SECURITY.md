# Security Policy

## Threat Model

Sirius is a local developer and coding-agent tooling layer (`sirius.code.v1`) operating over bundled Rust and Go repositories, the first-party TypeScript adapter (`adapters/typescript`), and external `sirius.adapter.v1` language plugins on Linux and macOS. Its security boundaries are designed around the following adversaries and explicit non-goals.

### In-Scope Adversaries

1. **Malicious repository content authors** — an untrusted repository cloned onto disk containing symlink traps (e.g., `src/notes.rs -> ~/.ssh/id_rsa`), FIFOs/special files, crafted `.sirius.toml` `[adapters.<lang>]` entries, workspace-embedded helper binaries, or option-like Git refs.
   - Read-only AST scans (`sigs`, `explain` without `--with-impact`, `trust`, `holes`) never follow symlinks, never compile or execute repository code, and ignore workspace-defined binaries/adapters. In `trust` and `review`, skipped symlinks and excluded directories containing sources are counted explicitly (`skipped_symlinks`, `excluded_dirs_with_sources`), diff-mode uses config-locked NUL-delimited Git diffing (`-c core.quotePath=false --text --no-ext-diff --no-textconv --no-renames --src-prefix=a/ --dst-prefix=b/`) with C-unquoting, binary-source fallback, and raw-diff cross-checking, scans every changed `.rs`/`.go` file even inside hidden/excluded directories (via descriptor-confined `O_NOFOLLOW` reads; Go `vendor/` changes are listed in `changed_unscanned_files` unless `--scan-vendor` is passed), compares parsed base-vs-head manifest source roots for `Cargo.toml` (`[workspace]` `members`/`default-members`/`exclude`, target `build`/`path` keys, all dependency `path`/`git` tables regardless of TOML key quoting or inline/dotted layout) and `go.mod`/`go.work` (`use`, `replace`, `toolchain` across single-line and block syntax), flags Rust `#[path]`, `#[cfg_attr(..., path = ...)]`, `include!(...)`, newly added excluded/escaping manifest source roots, symlinked sources, assembly files (`.s`/`.S`), and git submodule pointer changes as `unscanned_source`, flags build-configuration changes (`.cargo/config{,.toml}`, `rust-toolchain{,.toml}`, `build.rs`, `Cargo.toml` `git =` deps, `go.work`/`go.work.sum`, `go.mod`/`go.work` `toolchain`/remote `replace`, `.gitattributes` `binary`/`-diff`/`diff=`) as `build_config`, and fails `trust --diff --fail-on-hazards` and `review --fail-on-hazards` closed when hazards appear or changed files cannot be scanned.
   - Git base refs (`--base`) reject leading `-` flags and resolve strictly through `git rev-parse --verify --end-of-options <ref>^{commit}`.
2. **Prompt-injected coding agents calling `sirius-mcp`** — an agent attempting to escape the workspace via per-call `root`, `--scope`, `--base`, or `--since` arguments, or attempting to trigger silent code execution through a tool labeled read-only.
   - `sirius-mcp` confines calls to its launch directory by default, and refuses overly broad implicit launch directories (the filesystem root `/` or the user's home directory) at startup. `--root <DIR>` or `SIRIUS_ROOT` selects an explicit boundary. Per-call roots that resolve outside it fail with `root_outside_workspace`. An unrestricted server requires the explicit `--allow-any-root` startup flag, which conflicts with either root setting.
   - All `--scope` / `scope` arguments reject absolute paths, `..` traversal, control characters, and symlink escapes (`invalid_scope`).
   - All `--since` snapshot IDs are validated against strict typed patterns (`SNAP-*` / `TEST-*`) before invoking any toolchain or opening snapshot files.
   - Tools that invoke project toolchains (`sirius_impact`, `sirius_explain`, `sirius_check`, `sirius_test`, `sirius_profile`, `sirius_review`) are annotated `readOnlyHint: false` in `sirius-mcp`.
3. **Other local users on a shared multi-user host** — unprivileged local users attempting `/tmp` directory squatting, cache poisoning, or connecting to another user's `rust-analyzer` broker daemon.
   - Cache, session, and broker socket directories live under `~/.cache/sirius/` (or `$XDG_CACHE_HOME/sirius/`) with private `0700` per-user `$TMPDIR/sirius-uid-<uid>/` fallbacks; foreign-owned, symlinked, or group/world-writable directories and cached helper binaries are refused.
   - The broker socket (`ra-broker.sock`) is bound `0600`, clients verify socket ownership before connecting, and servers verify peer UID on accept (`SO_PEERCRED` on Linux, `getpeereid` on macOS/BSDs).

### Explicitly Out of Scope (Non-Goals)

1. **A concurrent local process with write access to your workspace during execution.** Commands that invoke project toolchains (`check`, `test`, `profile check`, `review`, `impact`, `explain --with-impact`) run `cargo`, `go`, `rust-analyzer`, and `go list -export`, which execute arbitrary repository build scripts, proc-macros, and tests. Any local process that can mutate your workspace mid-run can already execute code via the repository itself. Sirius is not an OS container, mount namespace, or sandbox for untrusted builds—**only run build, test, review, and semantic impact commands on repositories you trust**.
2. **Formal soundness proofs, whole-program call-graph reachability, or runtime sandboxing.** `sirius trust` surfaces advisory authority and hazard signals (`unsafe`, FFI, subprocesses, network, filesystem, panics/unwraps, ignored Go errors, cgo, `unscanned_source`, `build_config`) attributed **per added line** to assist human and agent review; it does not prove memory safety or prevent malicious code from executing. Because attribution is per line, a PR that only calls an already-existing wrapper function or `macro_rules!` defined in baseline code reports `new_hazards=0` by design—read `new_hazards=0` as "no new hazard syntax introduced on added lines," not "no pre-existing authority reachable."

---

## Command Trust Levels & Workspace Executables

| Command group | Executes repo code? | Safe on untrusted repo? |
| :--- | :--- | :--- |
| `capabilities`, `doctor`, `sigs`, `explain` *(without `--with-impact`)*, `trust`, `holes` | No | Yes (read-only AST/file scans; symlinks skipped) |
| `impact`, `explain --with-impact` | **Yes** (`rust-analyzer` build scripts/proc-macros unless `SIRIUS_RA_DISABLE_BUILD_SCRIPTS=1`; `go list -export`) | **No** — trusted repos only |
| `check`, `test`, `profile check`, `review` | **Yes** (`cargo`, `go`, tests, clippy, vet — honors repo build config such as `.cargo/config.toml`, `rust-toolchain.toml`, `build.rs`, `go.mod`/`go.work` `toolchain`) | **No** — trusted repos only; on untrusted fork PRs, run read-only `sirius trust --diff --fail-on-hazards --format markdown` instead of `sirius review` (the default under `.github/actions/sirius-review` `mode: auto` + `fail-on-hazards: auto`). Prefer `pull_request`; under `pull_request_target`, the action forces read-only `trust` and refuses `mode: review`, and later steps in the same job must still never build or execute an untrusted PR checkout |

- **Workspace-defined executables are untrusted by default:**
  - `sirius-go-helper` is resolved only from operator-trusted sources (`SIRIUS_GO_HELPER`, sibling binary, `$PATH`, or Sirius's embedded Go helper compiled into the user cache). Sirius never executes a `go-helper/sirius-go-helper` binary inside a target workspace.
  - External `sirius.adapter.v1` plugins are auto-discovered only from `$PATH` (`sirius-adapter-<lang>`) and `~/.config/sirius/adapters.toml` (`$SIRIUS_ADAPTERS_CONFIG`). Repository `.sirius.toml` `[adapters.<lang>]` entries remain inert unless explicitly authorized via `--trust-workspace-adapters` or `SIRIUS_TRUST_WORKSPACE_ADAPTERS=1` (and `.github/actions/sirius-review` sets `SIRIUS_TRUST_WORKSPACE_ADAPTERS=0`).
  - Adapters start in the workspace directory, so Sirius removes `PYTHONPATH` entries that are empty, relative, inside the workspace, or a parent of it. Workspace modules therefore cannot shadow a Python adapter's imports through that variable.

For low-level Unix implementation details (descriptor-confined traversal, `fchdir` subprocess binding, `rust-analyzer` LSP URI pinning, bounded subprocess `poll(2)` I/O, and `sirius-go-helper` manifest verification), see [docs/SECURITY-INTERNALS.md](docs/SECURITY-INTERNALS.md).

---

## Reporting a Vulnerability

Please do **not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately via GitHub Security Advisories on this repository or directly to the repository maintainer with:

1. A clear description of the vulnerability and affected component (`sirius-cli`, `sirius-rust`, `sirius-go`, `go-helper`, `sirius-mcp`, or `sirius daemon`).
2. Minimal reproduction steps or a proof-of-concept workspace.
3. Any suggested remediation or mitigation.

We aim to acknowledge reports within 72 hours and coordinate a fix before public disclosure.
