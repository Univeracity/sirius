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

Install the executable on `PATH` as **`sirius-adapter-typescript`** (the `package.json` `bin` name):

```bash
npm install -g ./adapters/typescript   # or: npm link in adapters/typescript
ln -sf "$(pwd)/adapters/typescript/dist/cli.js" /somewhere/on/path/sirius-adapter-typescript
chmod +x /somewhere/on/path/sirius-adapter-typescript
```

Sirius resolves `--lang typescript` by executing `sirius-adapter-typescript` from `PATH`.

## Adapter conformance

From the repo root (use an **absolute** path to `dist/cli.js` when `--root` is a fixture tree):

```bash
cargo build -p sirius-cli --locked
./target/debug/sirius adapter-test "$PWD/adapters/typescript/dist/cli.js" \
  --root "$PWD/adapters/typescript/test/fixtures/sample-workspace" --text
