import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { handle } from "../dist/cli.js";
import {
  fingerprintForDiagnostic,
  runCheck,
} from "../dist/check.js";
import { joinUnderRoot } from "../dist/fs.js";

function mkWorkspace(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "sirius-ts-g1-"));
}

function write(root: string, rel: string, content: string): void {
  const abs = joinUnderRoot(root, rel);
  fs.mkdirSync(path.dirname(abs), { recursive: true });
  fs.writeFileSync(abs, content, "utf8");
}

test("clean workspace passes check with exit_code 0", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true },
        include: ["src/**/*.ts"],
      }),
    );
    write(dir, "src/ok.ts", "export const value: number = 1;\n");
    const out = runCheck({ root: dir });
    assert.equal(out.ok, true);
    assert.equal(out.exit_code, 0);
    assert.equal(out.invocation_errors.length, 0);
    assert.ok(out.diagnostics.every((d) => d.severity !== "error"));
    assert.deepEqual(out.selected_targets, ["tsconfig.json"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("TS2322 type error includes line, col, and stable fingerprint", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/bad.ts", 'const x: number = "nope";\n');
    const out = runCheck({ root: dir });
    assert.equal(out.exit_code, 1);
    const err = out.diagnostics.find(
      (d) => d.code === "TS2322" && d.file === "src/bad.ts",
    );
    assert.ok(err, "expected TS2322 on src/bad.ts");
    assert.equal(err!.line, 1);
    assert.equal(err!.column, 7);
    assert.equal(
      err!.fingerprint,
      fingerprintForDiagnostic(
        "src/bad.ts",
        1,
        7,
        "TS2322",
        err!.message,
      ),
    );
    const again = runCheck({ root: dir });
    const err2 = again.diagnostics.find((d) => d.code === "TS2322");
    assert.equal(err2!.fingerprint, err!.fingerprint);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("solution-style references check multiple packages", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        files: [],
        references: [{ path: "./packages/a" }, { path: "./packages/b" }],
      }),
    );
    write(
      dir,
      "packages/a/tsconfig.json",
      JSON.stringify({
        compilerOptions: { composite: true, strict: true },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/b/tsconfig.json",
      JSON.stringify({
        compilerOptions: { composite: true, strict: true },
        include: ["src"],
      }),
    );
    write(dir, "packages/a/src/a.ts", "export const a = 1;\n");
    write(dir, "packages/b/src/b.ts", 'export const b: number = "bad";\n');
    const out = runCheck({ root: dir });
    assert.equal(out.exit_code, 1);
    assert.deepEqual(out.selected_targets, [
      "packages/a/tsconfig.json",
      "packages/b/tsconfig.json",
    ]);
    assert.ok(
      out.diagnostics.some(
        (d) => d.file === "packages/b/src/b.ts" && d.code === "TS2322",
      ),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("package and scope targeting populate selected_targets", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        files: [],
        references: [{ path: "./packages/a" }, { path: "./packages/b" }],
      }),
    );
    write(
      dir,
      "packages/a/package.json",
      JSON.stringify({ name: "@scope/a" }),
    );
    write(
      dir,
      "packages/a/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    write(
      dir,
      "packages/b/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    write(dir, "packages/a/src/a.ts", "export const a = 1;\n");
    write(dir, "packages/b/src/b.ts", "export const b = 1;\n");
    const byPkg = runCheck({ root: dir, packages: ["@scope/a"] });
    assert.deepEqual(byPkg.selected_targets, ["packages/a/tsconfig.json"]);
    const byScope = runCheck({ root: dir, scopes: ["packages/b"] });
    assert.deepEqual(byScope.selected_targets, ["packages/b/tsconfig.json"]);
    const pkgOnly = runCheck({ root: dir, packageOnly: true });
    assert.deepEqual(pkgOnly.selected_targets, ["packages/a/tsconfig.json"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("missing tsconfig returns invocation_errors and ts_invocation_error", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "src/only.ts", "export const x = 1;\n");
    const out = runCheck({ root: dir });
    assert.equal(out.exit_code, 1);
    assert.ok(out.invocation_errors.length > 0);
    assert.ok(
      out.diagnostics.some(
        (d) => d.code === "ts_invocation_error" && d.file === null,
      ),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("malformed tsconfig returns invocation failure", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "tsconfig.json", "{ invalid");
    const out = runCheck({ root: dir });
    assert.equal(out.exit_code, 1);
    assert.ok(out.invocation_errors.length > 0);
    assert.ok(out.diagnostics.some((d) => d.code === "ts_invocation_error"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("unmatched packages fail closed via invocation", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    write(dir, "src/a.ts", "export const a = 1;\n");
    const out = runCheck({ root: dir, packages: ["@missing/pkg"] });
    assert.equal(out.exit_code, 1);
    assert.ok(out.invocation_errors.length > 0);
    assert.ok(out.diagnostics.some((d) => d.code === "ts_invocation_error"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("TypeScript version mismatch warning is forwarded", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "package.json",
      JSON.stringify({ devDependencies: { typescript: "5.4.2" } }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    write(dir, "src/a.ts", "export const a = 1;\n");
    const out = runCheck({ root: dir });
    assert.equal(out.exit_code, 0);
    assert.ok(out.warnings.some((w) => w.includes("differs from bundled")));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("cli handshake advertises check capability", () => {
  const resp = handle({ op: "handshake" }) as { capabilities?: string[] };
  assert.ok(resp.capabilities?.includes("check"));
  assert.ok(!resp.capabilities?.includes("impact"));
});