import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { handle } from "../dist/cli.js";
import {
  ADAPTER_VERSION,
  iterTsSources,
  joinUnderRoot,
  parseRelSegments,
} from "../dist/fs.js";

const pkgRoot = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const cliJs = path.join(pkgRoot, "dist", "cli.js");

function mkWorkspace(name: string): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `sirius-ts-g0-${name}-`));
  return dir;
}

function write(relRoot: string, rel: string, content: string): void {
  const abs = joinUnderRoot(relRoot, rel);
  fs.mkdirSync(path.dirname(abs), { recursive: true });
  fs.writeFileSync(abs, content, "utf8");
}

test("handshake matches sirius.adapter.v1 contract", () => {
  const resp = handle({ op: "handshake" });
  assert.equal(resp.ok, true);
  const pkg = JSON.parse(
    fs.readFileSync(path.join(pkgRoot, "package.json"), "utf8"),
  ) as { version: string };
  assert.equal(ADAPTER_VERSION, pkg.version);
  assert.deepEqual(resp, {
    ok: true,
    protocol: "sirius.adapter.v1",
    language: "typescript",
    version: ADAPTER_VERSION,
    detect_files: ["tsconfig.json"],
    detect_extensions: [".ts", ".tsx", ".mts", ".cts"],
    capabilities: ["sigs", "lookup", "trust", "holes", "check", "impact", "doctor"],
    trust_files: ["package.json"],
  });
});

test("unknown op fails closed", () => {
  const resp = handle({ op: "nope", root: "." });
  assert.equal(resp.ok, false);
  assert.equal(resp.message, "unsupported op: nope");
});

test("parseRelSegments rejects parent traversal", () => {
  assert.throws(
    () => parseRelSegments("../outside", "scope"),
    /parent traversal/,
  );
});

test("sigs rejects .. scope fail-closed", () => {
  const dir = mkWorkspace("scope-escape");
  try {
    const resp = handle({
      op: "sigs",
      root: dir,
      scope: "../outside",
    });
    assert.equal(resp.ok, false);
    assert.match(String(resp.message), /parent traversal/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("relative root '.' walks without canonicalizing root", () => {
  const dir = mkWorkspace("dot-root");
  try {
    write(dir, "src/a.ts", "export const a = 1;\n");
    const resp = handle({ op: "sigs", root: dir, scope: null });
    assert.equal(resp.ok, true);
    assert.equal((resp.symbols as { name: string }[]).length, 1);
    assert.equal((resp.symbols as { name: string }[])[0]!.name, "a");
    const { sources, state } = iterTsSources({
      root: dir,
      scope: null,
      includeTests: false,
    });
    const rels = [...sources].map((s) => s.rel);
    assert.deepEqual(rels, ["src/a.ts"]);
    assert.equal(state.skippedSymlinks, 0);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("symlinked ts file is skipped and counted", () => {
  const dir = mkWorkspace("symlink-ts");
  try {
    write(dir, "real.ts", "export const x = 1;\n");
    fs.symlinkSync("real.ts", joinUnderRoot(dir, "link.ts"));
    const { sources, state } = iterTsSources({
      root: dir,
      includeTests: false,
    });
    const rels = [...sources].map((s) => s.rel);
    assert.deepEqual(rels, ["real.ts"]);
    assert.equal(state.skippedSymlinks, 1);
    assert.deepEqual(state.symlinkedTsFiles, ["link.ts"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("self-symlink directory loop is skipped safely", () => {
  const dir = mkWorkspace("self-loop");
  try {
    write(dir, "src/ok.ts", "export const v = 1;\n");
    const loopDir = joinUnderRoot(dir, "loop");
    fs.mkdirSync(loopDir);
    fs.symlinkSync("loop", joinUnderRoot(loopDir, "self"));
    const { sources, state } = iterTsSources({
      root: dir,
      includeTests: false,
    });
    const rels = [...sources].map((s) => s.rel);
    assert.deepEqual(rels, ["src/ok.ts"]);
    assert.ok(state.skippedSymlinks >= 1);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("excluded dist/ with ts sources increments counter", () => {
  const dir = mkWorkspace("excluded-dist");
  try {
    write(dir, "src/main.ts", "export const main = 1;\n");
    write(dir, "dist/hidden.ts", "export const hidden = 1;\n");
    const { sources, state } = iterTsSources({ root: dir, includeTests: false });
    for (const _ of sources) {
      /* drain */
    }
    assert.equal(state.excludedDirsWithSources, 1);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("excluded dist counts once; node_modules never counts", () => {
  const dir = mkWorkspace("excluded-rules");
  try {
    write(dir, "app.ts", "export const app = 1;\n");
    write(dir, "dist/x.ts", "export const x = 1;\n");
    write(dir, "node_modules/pkg/index.ts", "export const p = 1;\n");
    const { sources, state } = iterTsSources({ root: dir, includeTests: false });
    for (const _ of sources) {
      /* drain */
    }
    assert.equal(state.excludedDirsWithSources, 1);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("test files excluded unless include_tests", () => {
  const dir = mkWorkspace("tests-filter");
  try {
    write(dir, "lib.ts", "export const lib = 1;\n");
    write(dir, "lib.test.ts", "export const t = 1;\n");
    write(dir, "tests/a.spec.ts", "export const a = 1;\n");
    const without = [...iterTsSources({ root: dir, includeTests: false }).sources].map(
      (s) => s.rel,
    );
    assert.deepEqual(without, ["lib.ts"]);
    const withTests = [...iterTsSources({ root: dir, includeTests: true }).sources].map(
      (s) => s.rel,
    );
    assert.deepEqual(withTests.sort(), ["lib.test.ts", "lib.ts", "tests/a.spec.ts"].sort());
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("workspace paths are POSIX without leading ./", () => {
  const dir = mkWorkspace("posix");
  try {
    write(dir, "src/deep/file.ts", "export const f = 1;\n");
    const rels = [...iterTsSources({ root: dir, includeTests: false }).sources].map(
      (s) => s.rel,
    );
    assert.deepEqual(rels, ["src/deep/file.ts"]);
    for (const rel of rels) {
      assert.ok(!rel.startsWith("./"));
      assert.ok(!rel.includes("\\"));
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("trust returns coverage counters from walk", () => {
  const dir = mkWorkspace("trust-counters");
  try {
    write(dir, "a.ts", "export const a = 1;\n");
    write(dir, "dist/x.ts", "export const x = 1;\n");
    const resp = handle({
      op: "trust",
      root: dir,
      include_tests: false,
      extra_files: [],
      scan_vendor: false,
    });
    assert.equal(resp.ok, true);
    assert.deepEqual(resp.findings, []);
    assert.equal(resp.skipped_symlinks, 0);
    assert.equal(resp.excluded_dirs_with_sources, 1);
    assert.deepEqual(resp.changed_unscanned_files, []);
    assert.deepEqual(resp.warnings, []);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("single-file scope on non-TS path yields empty walk", () => {
  const dir = mkWorkspace("polyglot");
  try {
    write(dir, "Cargo.toml", '[package]\nname = "demo"\n');
    const { sources, state } = iterTsSources({
      root: dir,
      scope: "Cargo.toml",
      includeTests: true,
    });
    const walked = [...sources];
    assert.deepEqual(walked, []);
    assert.equal(state.warnings.length, 0);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("lookup rejects non-string file field", () => {
  const resp = handle({
    op: "lookup",
    root: ".",
    file: 123,
  });
  assert.equal(resp.ok, false);
  assert.match(String(resp.message), /file must be a string/i);
});

test("lookup include_tests false still reads explicit test file", () => {
  const dir = mkWorkspace("lookup-test-file");
  try {
    write(dir, "src/foo.test.ts", `export function fixture(): number { return 1; }\n`);
    const resp = handle({
      op: "lookup",
      root: dir,
      file: "src/foo.test.ts",
      include_tests: false,
    });
    assert.equal(resp.ok, true);
    const symbols = resp.symbols as { name: string }[];
    assert.ok(symbols.some((s) => s.name === "fixture"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("cli NDJSON handshake via dist/cli.js", () => {
  assert.ok(fs.existsSync(cliJs), "dist/cli.js must exist (npm run build)");
  const proc = spawnSync("node", [cliJs], {
    input: `${JSON.stringify({ op: "handshake" })}\n`,
    encoding: "utf8",
  });
  assert.equal(proc.status, 0);
  const line = proc.stdout.trim().split("\n").pop();
  const parsed = JSON.parse(line ?? "{}");
  assert.equal(parsed.language, "typescript");
  assert.equal(parsed.version, ADAPTER_VERSION);
});