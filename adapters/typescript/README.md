# Sirius TypeScript adapter

Standalone `sirius.adapter.v1` npm package for TypeScript / TSX / MTS / CTS workspaces. The Sirius Rust CLI stays Node-free; only this directory uses Node 20+.

## Setup

```bash
cd adapters/typescript
npm ci --ignore-scripts
npm run build
npm test
```

`npm test` compiles unit tests to `dist-test/` (Node 20 LTS compatible) and runs `node --test`.

## Discovery

Install the executable on `PATH` as **`sirius-adapter-typescript`** (the `package.json` `bin` name).

**Option A — npm (recommended)**

```bash
npm install -g sirius-typescript
```

**Option B — local checkout (`npm install -g .` / `npm link`)**

```bash
cd adapters/typescript
npm ci --ignore-scripts
npm run build
npm install -g .    # or: npm link
```

**Option C — manual symlink**

```bash
cd adapters/typescript
npm run build
ln -sf "$(pwd)/dist/bin.js" /somewhere/on/path/sirius-adapter-typescript
chmod +x /somewhere/on/path/sirius-adapter-typescript
export PATH="/somewhere/on/path:$PATH"
```

Sirius resolves `--lang typescript` by executing `sirius-adapter-typescript` from `PATH` (without `--trust-workspace-adapters` unless you explicitly trust workspace-local adapter binaries).

## Adapter conformance

From the repo root (use an **absolute** path to `dist/bin.js` when `--root` is a fixture tree):

```bash
cargo build -p sirius-cli --locked
./target/debug/sirius adapter-test "$PWD/adapters/typescript/dist/bin.js" \
  --root "$PWD/adapters/typescript/test/fixtures/sample-workspace" --text
```

Fixture workspaces:

- `test/fixtures/sample-workspace/` — single-package tree (Phase 1 + 2)
- `test/fixtures/solution-workspace/` — npm `workspaces` monorepo whose root `tsconfig.json` only covers an `e2e/` slice; package `tsconfig.json` files under `apps/*` and `packages/*` are unioned automatically for `check` and `impact`

## Capabilities

Handshake advertises: `sigs`, `lookup`, `trust`, `holes`, `check`, `impact`.

### Phase 1 (AST)

- **sigs / lookup** — fast AST via bundled `typescript` (`createSourceFile` only; no `tsconfig` / `createProgram`).
- **trust** — advisory hazard categories with import alias / `require()` binding attribution.
- **holes** — explicit markers (`// sirius:hole`, `throw new Error("TODO…")`, …), not ordinary `// TODO:` backlog comments.

### Phase 2 (compiler)

- **check** — bundled `ts.createProgram` (`noEmit`) over resolved `tsconfig` target(s); emits `compiler_verified` diagnostics with deterministic fingerprints, `selected_targets`, and `invocation_errors` / `ts_invocation_error` when config resolution fails (never a false-clean pass).
- **impact** — bundled `ts.createLanguageService` + `findReferences` with a shared `ts.DocumentRegistry`, and an auto-warm per-user Unix-socket daemon (`sirius daemon status|stop`; bypass with `--no-daemon` or `SIRIUS_TS_DAEMON=0`). Programs and files are pruned using a TypeScript AST fixed-point alias closure (`import { a as b }`, `export { a as b }`, `import alias = Ns.a`, string-literal module export names, CommonJS `exports` bindings, and JS `const { a: b } = require(...)` / `require(...).a` aliases), and automatically fall back to searching all workspace programs when the target (or an alias) is default-exported, `export =`'d, or hits syntax errors. On every warm query the daemon re-expands each `tsconfig`'s file list and checks the fingerprints of configs and of every workspace file its programs loaded, so edits, added or removed files and broken `tsconfig.json` changes take effect immediately (edits under `node_modules` do not; use `sirius daemon stop` after reinstalling dependencies). A daemon from another adapter build is replaced, and a daemon busy with another query is never replaced: the client runs cold instead. Emits `compiler_verified` references with `enclosing_symbol` and optional `declaration` grouping for `--compact`; `cold_start_ms` on the adapter payload. On missing/broken config or a symbol outside every resolved program, returns `{ ok: false, message: "workspace_unresolved: …" }` (exact prefix) for Sirius `code: "workspace_unresolved"` under `--strict-provenance`.

Resolution notes:

- **Solution-style** roots (`files: []` + `references`) expand transitively with cycle and workspace-boundary checks.
- **npm workspaces** (`package.json` `workspaces`) union in discovered package `tsconfig.json` files when the root config covers only a slice (for example root `include` scoped to `e2e/` while apps live under `apps/*`). Scoped `sirius check --scope …` still limits to the nearest config for that path without widening to the whole workspace.
- **Version mismatch** — if the workspace declares a `typescript` version in `package.json` that does not match the adapter’s bundled compiler, a warning is attached (the adapter never loads `node_modules/typescript` from the workspace).

## Sirius CLI usage (Phase 2)

From a TypeScript repo root (adapter on `PATH`):

```bash
sirius check --lang typescript -r .
sirius check --lang typescript -r . --scope apps/demo
sirius impact CopyButton --lang typescript --compact --strict-provenance -r .
sirius explain EffectStage --with-impact --strict-provenance --lang typescript -r .
```

`workspace_unresolved` means the adapter could not place the symbol in any resolved program (missing `tsconfig`, broken graph, or path outside selected targets). Fix config coverage or pass `--scope` to the package that owns the file.

## Latency (measured on Apple Silicon macOS, PATH symlink adapter, `--no-daemon`)

Bench repo: **TypeScript/TSX monorepo** (~470+ `.ts`/`.tsx` sources, npm/Bun workspaces). Fresh git clone under `/tmp` on the same class of host.

**Without `node_modules`:** full-workspace `sirius check --lang typescript -r .` fails closed (`invocation_failed` / `workspace_unresolved`) when a discovered `tsconfig` uses package `extends` that are not present locally (for example `astro/tsconfigs/strict` on the site app). Scoped checks still run: `sirius check --lang typescript -r . --scope apps/catalog` selects that package `tsconfig` and reports ordinary compiler diagnostics (missing workspace packages are expected until install).

**After workspace install** (`bun install --ignore-scripts` when the repo ships `bun.lock`; otherwise `npm ci --ignore-scripts` when an npm lockfile is present): package `extends` resolve under confined `node_modules/` (including relative pnpm-style symlinks). `sirius adapter-test` on the repo root reports **0 invocation errors** for `check`.

Three consecutive cold CLI runs on the installed tree:

| Op | Run | Wall ms (CLI) | Adapter ms |
| --- | --- | ---: | ---: |
| `check --lang typescript -r .` | 1 | 26310 | 25025 (`duration_ms`) |
| `check --lang typescript -r .` | 2 | 26320 | 25035 |
| `check --lang typescript -r .` | 3 | 26560 | 25279 |
| `impact CopyButton` (`--scope apps/catalog`) | 1 | 21260 | 19748 (`cold_start_ms`) |
| `impact CopyButton` | 2 | 21430 | 20057 |
| `impact CopyButton` | 3 | 21490 | 20100 |
| `impact EffectStage` (`--scope apps/catalog`) | 1 | 21080 | 19713 |
| `impact EffectStage` | 2 | 20680 | 19280 |
| `impact EffectStage` | 3 | 20430 | 19074 |
| `impact createRandom` (`--scope packages/core`) | 1 | 27100 | 25734 |
| `impact createRandom` | 2 | 27410 | 26028 |
| `impact createRandom` | 3 | 27120 | 25746 |

Each impact target returned `compiler_verified` reference groups with the expected caller counts on the installed tree.

**Daemon recommendation:** Full-workspace `check` materializes every workspace `tsconfig` target (~25s adapter time on this tree after install). Prefer `--scope apps/…` or `--scope packages/…` when iterating; reserve full-workspace `check` for CI-style sweeps. There is still no cross-invoke TypeScript program cache; repeated impact on large roots is dominated by multi-target program construction (sequential programs with shared `.d.ts` `SourceFile` cache within one invocation).

## Trust boundary
The adapter imports **only** its pinned `typescript` dependency from `adapters/typescript/package-lock.json`. It never loads `target_workspace/node_modules/typescript`, so untrusted checkouts cannot substitute the compiler used for read-only scans or semantic ops.
