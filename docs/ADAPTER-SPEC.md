# Sirius External Adapter Specification (`sirius.adapter.v1`)

Sirius supports third-party language adapters as **out-of-process, newline-delimited JSON (NDJSON) executables** over stdin/stdout—so contributors can write adapters in their target language's own ecosystem (e.g., Python using `ast`/`pyright`, TypeScript using the TypeScript Compiler API, C# using Roslyn, Zig using `std.zig.Ast`) with **zero Rust compilation required**.

Every external adapter automatically inherits Sirius's token budgeting, capped omission traces, transparent session delta/unchanged-elision cache, `trust --diff --fail-on-hazards` / `review --format markdown`, GitHub Action PR summaries, `sirius-mcp` tool exposure (`2026-07-28` and legacy stdio protocols with process-group cancellation), compact `impact --compact` grouping, and Develish receipts.

---

## 1. Discovery & Trust Boundary

Sirius separates **operator-trusted** adapter registration from **repository-supplied** configuration so untrusted PR checkouts cannot execute arbitrary binaries:

1. **Convention on `$PATH` (trusted by default):** Any executable named `sirius-adapter-<lang>` (or `sirius-adapter-<lang>.exe` on Windows) on `$PATH` is automatically probed via `handshake`.
2. **Operator config (trusted by default):** Place `[adapters.<lang>]` entries in `~/.config/sirius/adapters.toml` (or `$XDG_CONFIG_HOME/sirius/adapters.toml` or `$SIRIUS_ADAPTERS_CONFIG`).
3. **Repository `.sirius.toml` registration (inert unless explicitly authorized):**
   ```toml
   [adapters.python]
   command = "examples/sirius-adapter-python"
   args = []
   ```
   For security, `[adapters.<lang>]` entries inside a repository's `.sirius.toml` are **never executed** (not even for handshake) unless the operator explicitly opts in with `--trust-workspace-adapters` or `SIRIUS_TRUST_WORKSPACE_ADAPTERS=1`. When authorized, relative `command` paths are resolved against the workspace root descriptor first, then `$PATH`.

Workspace matching (`detect_files` / `detect_extensions`, or the optional narrower `activate_extensions` subset when an extension such as `.h` is shared between C and C++ adapters) is descriptor-confined on Unix and skips symlinks (symlinked marker files or source directories do not trigger auto-matching).

When both C and C++ claim a header, automatic symbol collection merges matching IDs at the same `.h` anchor only when the kind and signature also agree. If neither language has an activation signal, a bare `.h` selects C++ when installed, otherwise C. An explicit `--lang` overrides discovery.

When an invocation is scoped to one or more regular files without an explicit `--lang` (e.g. `sirius sigs src/lib.rs`, `sirius holes src/lib.rs`, anchored `file:line` lookups, or `sirius trust src/lib.rs`), Sirius skips external adapters whose `detect_extensions` and `detect_files` do not match any targeted file. For `trust`, manifest/config files whose extension is not claimed by another adapter (or listed in the optional `trust_files` handshake field, e.g. `["package.json"]`) are still forwarded to active workspace adapters. Directory scopes, unscoped runs, and `trust --diff` / `review` are unchanged. Adapters should still return an empty result (`[]`) rather than an error when asked to scan a valid non-matching regular file.

---

## 2. Wire Protocol (`sirius.adapter.v1`)

Sirius spawns the adapter binary in its own process group (for bounded deadlines via `SIRIUS_SUBPROCESS_TIMEOUT_SECS` and MCP stdio cancellation via `notifications/cancelled`), writes **one JSON object + `\n`** to `stdin`, closes `stdin`, and reads **one JSON object + `\n`** from `stdout`.

### Required Op: `handshake`

Request:
```json
{"op":"handshake"}
```

Response:
```json
{
  "ok": true,
  "protocol": "sirius.adapter.v1",
  "language": "python",
  "version": "0.2.0",
  "detect_files": ["pyproject.toml", "setup.py", "requirements.txt"],
  "detect_extensions": [".py"],
  "capabilities": ["sigs", "lookup", "trust", "holes"]
}
```

- `capabilities` may be **partial** (any non-empty subset of `"sigs"`, `"lookup"`, `"resolve_qualified"`, `"trust"`, `"holes"`, `"impact"`, `"doctor"`, `"check"`, `"test"`, `"profile"`). Sirius never reports an unadvertised op as a clean pass: `lookup` falls back to `sigs`, `resolve_qualified` falls back to an empty list, and `doctor` is only invoked for active adapters that advertise `"doctor"` in `capabilities`; for `check`, `test`, and `profile` an explicit `--lang <adapter>` request fails with `unsupported_operation`, and without `--lang` the adapter is skipped (it does not appear in the report's `languages`); `impact` on a symbol owned by an adapter without `impact` fails with an error naming the missing capability.
- **Unknown ops must fail closed** with `{"ok":false,"message":"unsupported op: ..."}` (exit code 0 or nonzero).
- **All new request and response fields are additive and backwards-compatible**: existing `sirius.adapter.v1` adapters that omit optional response fields (`warnings`, `skipped_symlinks`, `excluded_dirs_with_sources`, `changed_unscanned_files`, `exit_code`, `invocation_errors`, `selected_targets`, `incomplete_selection`, `declaration`) continue to work via serde defaults.

### Optional Ops

A navigation-only adapter contributes its source extensions to discovery. Hazard coverage in `trust --diff` and `review` is credited only to adapters providing `trust`. An explicit `trust --lang` request requires that capability, and `review --lang` requires at least one of `trust`, `profile` or `holes`. Without `--lang`, each operation an active adapter lacks is listed in the report's `coverage_gaps` (for example `"cpp: trust"`). Gaps are informational, except that a full `trust` in which no active language provides `trust` is `incomplete`.

Standalone `holes --lang` returns `unsupported_operation` if the selected adapter lacks `holes`. Without a language filter, `holes` retains results from supported adapters and marks the report `incomplete` with a warning for each in-scope adapter lacking that capability.

| Op | Request Fields | Response Fields |
| :--- | :--- | :--- |
| `sigs` | `root`, `scope` (`string\|null`), `include_tests` (`bool`), optional `supports_class_kind` (`bool`) | `{"ok":true,"symbols":[SymbolEntry...],"warnings":[]}` (never `null`, use `[]`) |
| `lookup` | `root`, `scope` (`string\|null`), `include_tests` (`bool`), `file` (`string\|null`), optional `supports_class_kind` (`bool`) | `{"ok":true,"symbols":[SymbolEntry...],"warnings":[]}` — richer symbol index for `explain`/`impact` (e.g. methods, nested symbols); when `file` is non-null, may restrict scanning to that workspace-relative file |
| `resolve_qualified` | `root`, `scope` (`string\|null`), `include_tests` (`bool`), `query` (`string`) | `{"ok":true,"symbols":[SymbolEntry...]}` — optional semantic fallback for `impact`/`explain --with-impact` when a qualified query (e.g. re-export path) misses the syntax index |
| `trust` | `root`, `scope` (`string\|null`), `include_tests` (`bool`), `extra_files` (`[string]`), `scan_vendor` (`bool`) | `{"ok":true,"findings":[TrustFinding...],"warnings":[],"skipped_symlinks":0,"excluded_dirs_with_sources":0,"changed_unscanned_files":[]}` |
| `holes` | `root`, `scope` (`string\|null`), `include_tests` (`bool`) | `{"ok":true,"holes":[HoleEntry...],"warnings":[]}` |
| `impact` | `root`, `target` (`SymbolEntry`), `strict_provenance` (`bool`) | `{"ok":true,"provenance":"compiler_verified\|lsp_resolved\|ast_only","cold_start_ms":null,"references":[ImpactRef...],"warnings":[]}` |
| `doctor` | `root` | `{"ok":true,"impact_ready":true,"workspace_resolved":true,"summary":"...","hint":"..."}` — optional workspace/prerequisite readiness probe invoked by `sirius doctor` only when the adapter is active and advertises `"doctor"` in `capabilities` |
| `check` | `root`, `offline` (`bool`), `scopes` (`[string]`), `package_only` (`bool`), `packages` (`[string]`) | `{"ok":true,"diagnostics":[DiagnosticEntry...],"raw_log":"...","exit_code":0,"invocation_errors":[],"selected_targets":[],"warnings":[]}` |
| `test` | `root`, `affected_only` (`bool`), `offline` (`bool`), `changed_files` (`[string]`), `scopes` (`[string]`) | `{"ok":true,"selected_targets":[],"passed":0,"failed":0,"ignored":0,"failures":[],"raw_log":"","incomplete_selection":false,"warnings":[]}` |
| `profile` | `root`, `offline` (`bool`), `canonical_format` (`bool`) | `{"ok":true,"findings":[ProfileFinding...]}` |

#### Key Field Semantics

- **`supports_class_kind` & `SymbolKind` forward/backward compatibility:** Newer Sirius cores pass `"supports_class_kind": true` on `sigs` and `lookup` requests and decode unrecognized `SymbolKind` values via a catch-all (`"other"`). Adapters that distinguish classes from structs should emit `"class"` only when `supports_class_kind` is truthy and emit `"struct"` otherwise so they remain backward-compatible with older released Sirius binaries (`<= 0.5.1`).
- **`doctor` readiness probe (`impact_ready`, `workspace_resolved`, `summary`, `hint`):** When an active adapter advertises `"doctor"`, `sirius doctor` sends `{"op":"doctor","root":"."}` to verify both impact prerequisites (e.g., index helper binary, language server, sandbox) and workspace resolution (e.g., `tsconfig.json`, `compile_commands.json`, `.csproj`). Returning `impact_ready: false` or `workspace_resolved: false` (or `ok: false`) surfaces a failing `external_adapter_<lang>_impact` check with `summary` and optional `hint`.

- **`warnings` & fail-closed `incomplete` reporting:** Whenever a directory walk in `sigs`, `lookup`, `trust`, or `holes` cannot read or parse a file/directory, append a concise diagnostic to `warnings` instead of silently skipping it. Sirius marks the report `incomplete: true` and fails gated `trust --fail-on-hazards` and `review` closed. Explicitly scoped unreadable single files or invalid/escaping `scope` paths (e.g. `../outside`, absolute paths, symlinks) must return `{"ok":false,"message":"..."}`.
- **`trust` diff coverage (`extra_files`, `skipped_symlinks`, `unscanned_source`, `build_config`):**
  - In `trust --diff` / `review`, Sirius passes all diff-changed workspace-relative paths in `extra_files` so adapters can scan changed source files even inside normally excluded directories (such as `.gen/`) using descriptor-confined `O_NOFOLLOW` reads.
  - Adapters should report `skipped_symlinks`, `excluded_dirs_with_sources`, and `changed_unscanned_files`, and may emit `category: "unscanned_source"` (e.g. symlinked source files) or `"build_config"` in addition to `"unsafe"`, `"ffi"`, `"process_exec"`, `"network"`, `"filesystem"`, `"panic_unwrap"`, and `"ignored_error"`.
  - Attribute hazards to call-site lines (resolving import aliases) as well as imports so new calls using pre-existing baseline imports are caught under `trust --diff`.
- **`impact` & compact grouping (`--compact`):** Each `ImpactRef` accepts `file`, `line`, `column` (1-based or 0-based; defaults to `0`), `enclosing_symbol`, optional `declaration: {"line": 12, "signature": "..."}`, `snippet`, `is_test`, and `provenance`. Providing `enclosing_symbol` and `declaration` lets `sirius impact --compact` group multiple references in the same function into compact `[line, column]` position lists.
- **`workspace_unresolved: ` error prefix (`impact`, `resolve_qualified`):** When an adapter cannot construct a complete project/dependency graph (for example, a missing or broken `tsconfig.json`, unresolvable `extends`, or a target outside every resolved program), return `{"ok":false,"message":"workspace_unresolved: <detail>"}`. Sirius strips the prefix and surfaces structured error code `"workspace_unresolved"` with a language-aware hint naming the adapter language instead of returning a generic `"impact_failed"` error.
- **`test` selection fallback (`incomplete_selection`):** Set `incomplete_selection: true` only when the adapter could not narrow `affected_only` / `scopes` to the exact affected targets and ran a **broader** set instead (for example, the full suite because the dependency graph was unavailable), and explain why in `warnings`. Sirius reports this as `status: "incomplete"` with `ok: true`, so it must never mean that fewer tests ran than were requested; report that as a failure (`ok: false`) instead.
- **`check` targeted execution & invocation errors:** When `package_only` is `true` or `packages` is non-empty, populate `selected_targets` with the resolved targets; if the underlying linter/compiler fails to run (not normal diagnostic failures), populate `invocation_errors` (and optional fileless diagnostics with code ending in `_invocation_error`) so Sirius classifies `status: "invocation_failed"` instead of false-clean `"passed"`.

### Relative-Root Capability Contract

For workspace-bound invocations on Unix, Sirius pins the adapter's initial working directory via `fchdir(2)` on its retained workspace directory descriptor, clears `PWD`, and passes `"root": "."` in the JSON request payload.

Compliant adapters **must** treat `root` as a relative capability:
1. Keep all workspace file traversal, file reads/writes, and child tool executions (`check`, `test`, `profile`, `impact`) **relative to `root` (`"."`)** using descriptor-relative directory traversal (`openat` / Python `os.open(..., dir_fd=..., O_DIRECTORY | O_NOFOLLOW)` + `O_NOFOLLOW | O_NONBLOCK` leaf reads, as demonstrated in [examples/sirius-adapter-python](../examples/sirius-adapter-python)) so swapped parent or leaf symlinks cannot escape the workspace.
2. **Do not canonicalize `root`** (for example, avoid `Path(root).resolve()`, `os.path.realpath(root)`, or `os.Getwd()` followed by pathname-based reads or subprocess execution), because converting `"."` back into a mutable host pathname drops the retained-directory capability if a concurrent actor replaces the workspace pathname.
3. Return workspace-relative POSIX paths (e.g., `pkg/app.py`, not `./pkg/app.py` or `/abs/path/pkg/app.py`).

> **Security boundary note:** Sirius verifies workspace root identity before and after adapter calls, but does not wrap external adapter processes in an OS mount namespace or brokered VFS. Root-swap and descendant-symlink confinement for external adapters therefore depends on operator-trusted adapters preserving the relative-root capability above.

### Provenance Contract

Adapters **must** report honest provenance values (`"compiler_verified"`, `"lsp_resolved"`, `"ast_only"`, or `"advisory"`). When `--strict-provenance` is requested on `impact`, Sirius refuses `"ast_only"` / `"advisory"` fallbacks even if the adapter returned `ok: true`.

---

## 3. Conformance Testing

Validate any adapter binary's **protocol, schema, determinism, scope confinement, and relative-root acceptance** in <1 second with Sirius's built-in conformance suite:

```bash
sirius adapter-test ./examples/sirius-adapter-python --human
```

`sirius adapter-test` verifies:
1. Valid `handshake` (`ok: true`, `protocol == "sirius.adapter.v1"`, non-empty language/version).
2. Fail-closed error JSON for unknown ops (`ok: false` + non-empty `message`).
3. Valid capability names (`sigs`, `lookup`, `resolve_qualified`, `trust`, `holes`, `impact`, `doctor`, `check`, `test`, `profile`).
4. Relative-root capability acceptance (`"root": "."` inside an `fchdir`-bound directory with `PWD` unset).
5. Parent-directory scope traversal rejection (`"scope": "../__sirius_outside_escape__"` fails closed).
6. Schema conformance and determinism across every advertised capability (`sigs` tested twice for deterministic ordering, plus `lookup`, `trust`, `holes`, `check`, `test`, `profile` when advertised).

> **Scope of `adapter-test`:** `sirius adapter-test` is a **protocol, schema, and determinism conformance check**—it verifies that an adapter accepts `"root": "."` and rejects `..` scopes, not that an adapter is immune to concurrent filesystem races (such as mid-scan root or parent-directory symlink swaps). Adapter authors should test descriptor-relative confinement directly for their implementation.

See [examples/sirius-adapter-python](../examples/sirius-adapter-python) for a complete, zero-dependency, `dir_fd`-confined reference starter adapter.
