import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { handle } from "../dist/cli.js";
import ts from "typescript";
import {
  fingerprintForDiagnostic,
  runCheck,
} from "../dist/check.js";
import { joinUnderRoot } from "../dist/fs.js";
import {
  readFileConfined,
  type ConfinedHostState,
} from "../dist/host.js";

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



test("in-workspace absolute node_modules symlink is rejected with warning", () => {
  const dir = mkWorkspace();
  try {
    const pkgDir = joinUnderRoot(dir, "packages/pkg");
    fs.mkdirSync(pkgDir, { recursive: true });
    fs.writeFileSync(
      path.join(pkgDir, "index.ts"),
      "export const allowed = 1;\n",
      "utf8",
    );
    fs.mkdirSync(joinUnderRoot(dir, "node_modules"), { recursive: true });
    const nmLink = joinUnderRoot(dir, "node_modules/abs-pkg");
    fs.symlinkSync(pkgDir, nmLink, "dir");
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: {
          strict: true,
          module: "Node16",
          moduleResolution: "Node16",
          allowImportingTsExtensions: true,
        },
        include: ["src"],
      }),
    );
    write(
      dir,
      "src/main.ts",
      'import { allowed } from "abs-pkg/index";\nexport const v = allowed;\n',
    );
    const out = runCheck({ root: dir });
    assert.ok(
      out.warnings.some((w) =>
        w.includes("skipped node_modules symlink escaping the workspace"),
      ),
      `warnings: ${JSON.stringify(out.warnings)}`,
    );
    assert.ok(out.diagnostics.some((d) => d.code === "TS2307"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("pnpm-style node_modules symlink resolves package import", () => {
  const dir = mkWorkspace();
  try {
    const pkgDir = joinUnderRoot(
      dir,
      ".pnpm/pkg@1.0.0/node_modules/@scope/pkg",
    );
    fs.mkdirSync(pkgDir, { recursive: true });
    fs.writeFileSync(
      path.join(pkgDir, "index.ts"),
      "export function pkgFn(): number { return 1; }\n",
      "utf8",
    );
    fs.writeFileSync(
      path.join(pkgDir, "package.json"),
      JSON.stringify({ name: "@scope/pkg", types: "index.ts" }),
      "utf8",
    );
    const nmLink = joinUnderRoot(dir, "node_modules/@scope/pkg");
    fs.mkdirSync(path.dirname(nmLink), { recursive: true });
    const relTarget = path
      .relative(path.dirname(nmLink), pkgDir)
      .split(path.sep)
      .join("/");
    fs.symlinkSync(relTarget, nmLink, "dir");
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: {
          strict: true,
          module: "Node16",
          moduleResolution: "Node16",
          allowImportingTsExtensions: true,
        },
        include: ["src"],
      }),
    );
    write(
      dir,
      "src/main.ts",
      'import { pkgFn } from "@scope/pkg";\nexport const v = pkgFn();\n',
    );
    const out = runCheck({ root: dir });
    assert.equal(
      out.exit_code,
      0,
      out.diagnostics.map((d) => d.message).join("; "),
    );
    assert.ok(!out.diagnostics.some((d) => d.code === "TS2307"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("escaping node_modules symlink warns and surfaces TS2307", () => {
  const outside = fs.mkdtempSync(path.join(os.tmpdir(), "sirius-evil-out-"));
  const dir = mkWorkspace();
  try {
    fs.writeFileSync(
      path.join(outside, "escape.ts"),
      "export const escapedValue = 1;\n",
      "utf8",
    );
    fs.mkdirSync(joinUnderRoot(dir, "node_modules"), { recursive: true });
    const evil = joinUnderRoot(dir, "node_modules/evil");
    fs.symlinkSync(outside, evil, "dir");
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: {
          strict: true,
          module: "Node16",
          moduleResolution: "Node16",
          allowImportingTsExtensions: true,
        },
        include: ["src"],
      }),
    );
    write(
      dir,
      "src/bad.ts",
      'import { escapedValue } from "evil/escape";\nexport const v = escapedValue;\n',
    );
    const out = runCheck({ root: dir });
    assert.ok(
      out.warnings.some((w) =>
        w.includes("skipped node_modules symlink escaping the workspace"),
      ),
      `warnings: ${JSON.stringify(out.warnings)}`,
    );
    assert.ok(out.diagnostics.some((d) => d.code === "TS2307"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
    fs.rmSync(outside, { recursive: true, force: true });
  }
});

function outsideBadTsPath(): string {
  return path.join(
    os.tmpdir(),
    `sirius-outside-bad-${process.pid}-${Date.now()}.ts`,
  );
}

function writeOutsideBadTs(absPath: string): void {
  fs.writeFileSync(absPath, 'export const n: number = "no";\n', "utf8");
}

test("tsconfig files list outside workspace path is not typechecked", () => {
  const outsideBadTs = outsideBadTsPath();
  writeOutsideBadTs(outsideBadTs);
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true },
        files: [outsideBadTs],
      }),
    );
    const out = runCheck({ root: dir });
    assert.ok(
      !out.diagnostics.some(
        (d) => d.code === "TS2322" && d.file === outsideBadTs,
      ),
      `outside file must not be typechecked; diagnostics: ${JSON.stringify(out.diagnostics)}`,
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
    try {
      fs.unlinkSync(outsideBadTs);
    } catch {
      /* ignore */
    }
  }
});

test("triple-slash reference to outside workspace path is not typechecked", () => {
  const outsideBadTs = outsideBadTsPath();
  writeOutsideBadTs(outsideBadTs);
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true },
        include: ["src"],
      }),
    );
    write(
      dir,
      "src/entry.ts",
      `/// <reference path="${outsideBadTs}" />\nexport const ok = 1;\n`,
    );
    const out = runCheck({ root: dir });
    assert.ok(
      !out.diagnostics.some(
        (d) => d.code === "TS2322" && d.file === outsideBadTs,
      ),
      `outside file must not be typechecked; diagnostics: ${JSON.stringify(out.diagnostics)}`,
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
    try {
      fs.unlinkSync(outsideBadTs);
    } catch {
      /* ignore */
    }
  }
});

test("readFileConfined serves bundled lib and rejects outside workspace", () => {
  const outsideBadTs = outsideBadTsPath();
  writeOutsideBadTs(outsideBadTs);
  const dir = mkWorkspace();
  try {
    const state: ConfinedHostState = { warnings: [] };
    const opts: ts.CompilerOptions = {
      target: ts.ScriptTarget.ES2022,
      noEmit: true,
    };
    const libPath = ts.getDefaultLibFilePath(opts);
    const libText = readFileConfined(dir, libPath, opts, state);
    assert.ok(
      libText !== undefined && libText.length > 0,
      "bundled lib.d.ts must be readable",
    );
    assert.equal(
      readFileConfined(dir, outsideBadTs, opts, state),
      undefined,
      "outside workspace .ts must not be readable",
    );
    const outsideBase = path.basename(outsideBadTs);
    assert.equal(
      readFileConfined(dir, `src/../../${outsideBase}`, opts, state),
      undefined,
      "unnormalized relative traversal via internal .. must be rejected",
    );
    assert.equal(
      readFileConfined(dir, `../${outsideBase}`, opts, state),
      undefined,
      "leading relative traversal must be rejected",
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
    try {
      fs.unlinkSync(outsideBadTs);
    } catch {
      /* ignore */
    }
  }
});

test("runCheck infers TSX script kind for JSX files", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true, jsx: "react", noEmit: true },
        include: ["src"],
      }),
    );
    write(
      dir,
      "src/jsx-globals.d.ts",
      `declare global {
  namespace JSX {
    interface IntrinsicElements {
      div: {};
    }
  }
}
export {};
`,
    );
    write(
      dir,
      "src/El.tsx",
      `const React = { createElement: () => null };
export const el = <div>hi</div>;
`,
    );
    const out = runCheck({ root: dir });
    assert.equal(out.exit_code, 0);
    if (!out.ok) return;
    const codes = out.diagnostics.map((d) => d.code);
    assert.ok(!codes.includes("TS1161"), "expected no TS1161 JSX parse errors");
    assert.ok(!codes.includes("TS2304"), "expected no TS2304 missing JSX intrinsics");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("two-hop node_modules symlink cannot pull outside via triple-slash", () => {
  const dir = mkWorkspace();
  const outside = fs.mkdtempSync(path.join(os.tmpdir(), "sirius-out-"));
  try {
    const outsideDts = path.join(outside, "pkg", "global.d.ts");
    fs.mkdirSync(path.dirname(outsideDts), { recursive: true });
    fs.writeFileSync(
      outsideDts,
      "declare const LEAKED_OUTSIDE: unique symbol;\n",
      "utf8",
    );
    const nmA = joinUnderRoot(dir, "node_modules/a");
    const nmB = joinUnderRoot(dir, "node_modules/b");
    fs.mkdirSync(joinUnderRoot(dir, "node_modules"), { recursive: true });
    fs.symlinkSync(path.dirname(outsideDts), nmB, "dir");
    fs.symlinkSync("./b", nmA, "dir");
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true, noEmit: true },
        include: ["src"],
      }),
    );
    write(
      dir,
      "src/a.ts",
      `/// <reference path="../node_modules/a/pkg/global.d.ts" />\nexport const ok = 1;\n`,
    );
    const out = runCheck({ root: dir });
    assert.ok(
      out.warnings.some((w) => w.includes("escaping the workspace")),
      "expected escape warning for two-hop symlink",
    );
    assert.ok(
      !out.diagnostics.some((d) => String(d.message).includes("LEAKED")),
      "outside types must not be applied",
    );
    const st: ConfinedHostState = { warnings: [] };
    assert.equal(
      readFileConfined(dir, outsideDts, { noEmit: true }, st),
      undefined,
      "outside declaration must not be read",
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
    fs.rmSync(outside, { recursive: true, force: true });
  }
});

test("check diagnostics never expose virtual TypeScript workspace root", () => {
  const dir = mkWorkspace();
  const prev = process.cwd();
  try {
    process.chdir(dir);
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/bad.ts", "export const x: number = \"nope\";\n");
    const out = runCheck({ root: "." });
    const blob = `${out.raw_log}\n${out.diagnostics.map((d) => `${d.file ?? ""}:${d.message}`).join("\n")}`;
    assert.ok(!blob.includes("/__sirius_ws__/"));
  } finally {
    process.chdir(prev);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("check warns when symlinked workspace source is skipped", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/real.ts", "export const ok = 1;\n");
    fs.symlinkSync("real.ts", joinUnderRoot(dir, "src/link.ts"));
    write(dir, "src/use.ts", 'import { ok } from "./link.js";\nexport const v = ok;\n');
    const out = runCheck({ root: dir });
    assert.ok(
      out.warnings.some((w) => w.startsWith("skipped symlinked workspace path:")),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("root . solution-workspace check selects all tsconfigs and surfaces diagnostics", () => {
  const root = path.join(import.meta.dirname, "..", "test", "fixtures", "solution-workspace");
  const prev = process.cwd();
  try {
    process.chdir(root);
    const out = runCheck({ root: "." });
    assert.equal(out.ok, true);
    assert.deepEqual(out.selected_targets.sort(), [
      "apps/demo/tsconfig.json",
      "packages/lib/tsconfig.json",
      "tsconfig.json",
    ]);
    assert.equal(out.diagnostics.length, 5);
    assert.ok(!out.raw_log.includes("/__sirius_ws__/"));
  } finally {
    process.chdir(prev);
  }
});

test("root . solution-workspace check --packages filters demo app", () => {
  const root = path.join(import.meta.dirname, "..", "test", "fixtures", "solution-workspace");
  const prev = process.cwd();
  try {
    process.chdir(root);
    const out = runCheck({ root: ".", packages: ["@fixture/demo"] });
    assert.equal(out.ok, true);
    assert.deepEqual(out.selected_targets, ["apps/demo/tsconfig.json"]);
  } finally {
    process.chdir(prev);
  }
});

test("cli handshake advertises check capability", () => {
  const resp = handle({ op: "handshake" }) as { capabilities?: string[] };
  assert.ok(resp.capabilities?.includes("check"));
  assert.ok(resp.capabilities?.includes("impact"));
});