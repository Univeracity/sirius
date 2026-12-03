# Sirius TypeScript adapter (Phase 1)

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

**Option A — npm global/link (recommended)**

```bash
cd adapters/typescript
npm run build
npm install -g .    # or: npm link
```

**Option B — manual symlink**

```bash
cd adapters/typescript
npm run build
ln -sf "$(pwd)/dist/cli.js" /somewhere/on/path/sirius-adapter-typescript
chmod +x /somewhere/on/path/sirius-adapter-typescript
export PATH="/somewhere/on/path:$PATH"
```

Sirius resolves `--lang typescript` by executing `sirius-adapter-typescript` from `PATH`.

## Adapter conformance

From the repo root (use an **absolute** path to `dist/cli.js` when `--root` is a fixture tree):

```bash
cargo build -p sirius-cli --locked
./target/debug/sirius adapter-test "$PWD/adapters/typescript/dist/cli.js" \
  --root "$PWD/adapters/typescript/test/fixtures/sample-workspace" --text
```

## Phase 1 capabilities

Handshake advertises: `sigs`, `lookup`, `trust`, `holes`.

- **sigs / lookup** — fast AST via bundled `typescript` (`createSourceFile` only; no `tsconfig` / `createProgram`).
- **trust** — advisory hazard categories (`process_exec`, `unsafe`, `network`, `filesystem`, `build_config`, `unscanned_source`, …) with import alias / `require()` binding attribution.
- **holes** — explicit markers (`// sirius:hole`, `throw new Error("TODO…")`, `todo()` / `unimplemented()`), not ordinary `// TODO:` backlog comments.

Fixture workspace: `test/fixtures/sample-workspace/`.

## Trust boundary

The adapter imports **only** its pinned `typescript` dependency from `adapters/typescript/package-lock.json`. It never loads `target_workspace/node_modules/typescript`, so untrusted checkouts cannot substitute the compiler used for read-only AST scans.
