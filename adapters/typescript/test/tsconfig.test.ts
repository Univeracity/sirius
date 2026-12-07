import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { joinUnderRoot } from "../dist/fs.js";
import {
  BUNDLED_TYPESCRIPT_VERSION,
  findNearestTsconfig,
  resolveTsconfigTargets,
} from "../dist/tsconfig.js";

function mkWorkspace(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "sirius-ts-g0-"));
}

function write(root: string, rel: string, content: string): void {
  const abs = joinUnderRoot(root, rel);
  fs.mkdirSync(path.dirname(abs), { recursive: true });
  fs.writeFileSync(abs, content, "utf8");
}

test("single root tsconfig resolves as selected target", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.selected_targets, ["tsconfig.json"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("nearest tsconfig for nested source file", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "packages/a/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    write(dir, "packages/a/src/foo.ts", "export const x = 1;\n");
    const nearest = findNearestTsconfig(dir, "packages/a/src/foo.ts");
    assert.equal(nearest.ok, true);
    if (!nearest.ok) return;
    assert.equal(nearest.tsconfigRel, "packages/a/tsconfig.json");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("solution-style references expand to package tsconfigs", () => {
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
      JSON.stringify({ compilerOptions: { composite: true }, include: ["src"] }),
    );
    write(
      dir,
      "packages/b/tsconfig.json",
      JSON.stringify({ compilerOptions: { composite: true }, include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.selected_targets, [
      "packages/a/tsconfig.json",
      "packages/b/tsconfig.json",
    ]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("solution reference cycle fails closed", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ files: [], references: [{ path: "./packages/a" }] }),
    );
    write(
      dir,
      "packages/a/tsconfig.json",
      JSON.stringify({ files: [], references: [{ path: "../b" }] }),
    );
    write(
      dir,
      "packages/b/tsconfig.json",
      JSON.stringify({ files: [], references: [{ path: "../a" }] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.equal(out.reason, "reference_cycle");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("package name and directory path selection", () => {
  const dir = mkWorkspace();
  try {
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
      "packages/b/package.json",
      JSON.stringify({ name: "@scope/b" }),
    );
    write(
      dir,
      "packages/b/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        files: [],
        references: [{ path: "./packages/a" }, { path: "./packages/b" }],
      }),
    );
    const byName = resolveTsconfigTargets({
      root: dir,
      packages: ["@scope/a"],
    });
    assert.equal(byName.ok, true);
    if (!byName.ok) return;
    assert.deepEqual(byName.selected_targets, ["packages/a/tsconfig.json"]);

    const byPath = resolveTsconfigTargets({
      root: dir,
      packages: ["packages/b"],
    });
    assert.equal(byPath.ok, true);
    if (!byPath.ok) return;
    assert.deepEqual(byPath.selected_targets, ["packages/b/tsconfig.json"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("scope filtering limits selected targets", () => {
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
      JSON.stringify({ include: ["src"] }),
    );
    write(
      dir,
      "packages/b/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir, scopes: ["packages/a"] });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.selected_targets, ["packages/a/tsconfig.json"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("TypeScript version mismatch emits advisory warning", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "package.json",
      JSON.stringify({
        devDependencies: { typescript: "5.4.2" },
      }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(
      out.warnings.some((w) => w.includes(BUNDLED_TYPESCRIPT_VERSION)),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("missing root tsconfig fails closed", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "src/foo.ts", "export const x = 1;\n");
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.equal(out.reason, "missing_tsconfig");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("malformed tsconfig JSON fails closed", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "tsconfig.json", "{ not-json");
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.equal(out.reason, "malformed_json");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("unresolvable extends fails closed", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ extends: "./missing.json", include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.equal(out.reason, "unresolvable_extends");
    assert.match(
      out.message,
      /^unresolvable extends in tsconfig\.json: cannot resolve \.\/missing\.json$/,
      `unexpected message: ${out.message}`,
    );
    assert.ok(
      !out.message.startsWith("Error: unresolvable extends in"),
      "must not nest Error: before extends prefix",
    );
    assert.equal(
      (out.message.match(/unresolvable extends in/g) ?? []).length,
      1,
      "extends error prefix must not be double-wrapped",
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("escaping project reference fails closed", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ files: [], references: [{ path: "../outside" }] }),
    );
    write(
      dir,
      "outside/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.ok(
      out.reason === "broken_reference" ||
        out.reason === "reference_escapes_workspace",
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("symlinked tsconfig is rejected", () => {
  const dir = mkWorkspace();
  try {
    const real = joinUnderRoot(dir, "real.json");
    fs.writeFileSync(
      real,
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
      "utf8",
    );
    const link = joinUnderRoot(dir, "tsconfig.json");
    fs.symlinkSync(real, link);
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.equal(out.reason, "symlinked_tsconfig");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("unmatched requested packages fail closed", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    const out = resolveTsconfigTargets({
      root: dir,
      packages: ["@missing/pkg"],
    });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.equal(out.reason, "unmatched_packages");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("package_only limits solution targets to package roots", () => {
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
      JSON.stringify({ name: "a" }),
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
    const out = resolveTsconfigTargets({ root: dir, packageOnly: true });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.selected_targets, ["packages/a/tsconfig.json"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("explicit referenced tsconfig file path is accepted", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        files: [],
        references: [{ path: "./packages/a/tsconfig.build.json" }],
      }),
    );
    write(
      dir,
      "packages/a/tsconfig.build.json",
      JSON.stringify({ include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.selected_targets, ["packages/a/tsconfig.build.json"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("npm workspaces union root slice tsconfig with package tsconfigs", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "package.json",
      JSON.stringify({
        private: true,
        workspaces: { packages: ["apps/*", "packages/*"] },
      }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true, noEmit: true },
        include: ["e2e"],
      }),
    );
    write(
      dir,
      "apps/web/package.json",
      JSON.stringify({ name: "@acme/web" }),
    );
    write(
      dir,
      "apps/web/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    write(
      dir,
      "packages/core/package.json",
      JSON.stringify({ name: "@acme/core" }),
    );
    write(
      dir,
      "packages/core/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(out.selected_targets.includes("tsconfig.json"));
    assert.ok(out.selected_targets.includes("apps/web/tsconfig.json"));
    assert.ok(out.selected_targets.includes("packages/core/tsconfig.json"));
    const scoped = resolveTsconfigTargets({
      root: dir,
      scopes: ["apps/web"],
    });
    assert.equal(scoped.ok, true);
    if (!scoped.ok) return;
    assert.ok(!scoped.selected_targets.includes("packages/core/tsconfig.json"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("root . resolves scoped @org/cfg/base extends via package exports", () => {
  const dir = mkWorkspace();
  const prev = process.cwd();
  try {
    process.chdir(dir);
    write(
      dir,
      "node_modules/@org/cfg/package.json",
      JSON.stringify({
        name: "@org/cfg",
        exports: { "./base": "./tsconfig/base.json" },
      }),
    );
    write(
      dir,
      "node_modules/@org/cfg/tsconfig/base.json",
      JSON.stringify({ compilerOptions: { strict: true } }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ extends: "@org/cfg/base", include: ["src"] }),
    );
    write(dir, "src/a.ts", "export const a = 1;\n");
    const out = resolveTsconfigTargets({ root: "." });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.selected_targets, ["tsconfig.json"]);
  } finally {
    process.chdir(prev);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("resolves bare scoped @org/tsconfig extends and string exports shorthand", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "node_modules/@org/tsconfig/package.json",
      JSON.stringify({
        name: "@org/tsconfig",
        exports: "./tsconfig.json",
      }),
    );
    write(
      dir,
      "node_modules/@org/tsconfig/tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true } }),
    );
    write(
      dir,
      "node_modules/@org/custom/package.json",
      JSON.stringify({
        name: "@org/custom",
        exports: "./configs/base.json",
      }),
    );
    write(
      dir,
      "node_modules/@org/custom/configs/base.json",
      JSON.stringify({ compilerOptions: { strict: true } }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        extends: ["@org/tsconfig", "@org/custom"],
        include: ["src"],
      }),
    );
    write(dir, "src/a.ts", "export const a = 1;\n");
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.selected_targets, ["tsconfig.json"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("rejects package exports string shorthand escaping workspace", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "node_modules/@org/evil/package.json",
      JSON.stringify({
        name: "@org/evil",
        exports: "../../../../outside.json",
      }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ extends: "@org/evil", include: ["src"] }),
    );
    write(dir, "src/a.ts", "export const a = 1;\n");
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.equal(out.reason, "unresolvable_extends");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("pnpm-workspace.yaml discovers package tsconfigs when no root tsconfig exists", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "root", private: true }));
    write(
      dir,
      "packages/core/package.json",
      JSON.stringify({ name: "@acme/core" }),
    );
    write(
      dir,
      "packages/core/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    write(
      dir,
      "packages/client/package.json",
      JSON.stringify({ name: "@acme/client" }),
    );
    write(
      dir,
      "packages/client/tsconfig.json",
      JSON.stringify({ include: ["src"] }),
    );
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.selected_targets, [
      "packages/client/tsconfig.json",
      "packages/core/tsconfig.json",
    ]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("bare package extends prefers exports over tsconfig.json and honors package.json tsconfig field", () => {
  const dir = mkWorkspace();
  try {
    // Package with BOTH exports -> ./exported.json (which extends a broken target) and a valid tsconfig.json:
    // TypeScript resolves exports first, so our validator must follow ./exported.json, not tsconfig.json.
    write(
      dir,
      "node_modules/@org/precedence/package.json",
      JSON.stringify({
        name: "@org/precedence",
        exports: "./exported.json",
      }),
    );
    write(
      dir,
      "node_modules/@org/precedence/tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true } }),
    );
    write(
      dir,
      "node_modules/@org/precedence/exported.json",
      JSON.stringify({ extends: "./missing-base.json" }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ extends: "@org/precedence", include: ["src"] }),
    );
    write(dir, "src/a.ts", "export const a = 1;\n");
    const precedenceOut = resolveTsconfigTargets({ root: dir });
    assert.equal(precedenceOut.ok, false);
    if (!precedenceOut.ok) {
      assert.equal(precedenceOut.reason, "unresolvable_extends");
    }

    // Package relying on the package.json `tsconfig` field (no exports, no tsconfig.json at pkg root).
    write(
      dir,
      "node_modules/@org/tsconfig-field/package.json",
      JSON.stringify({
        name: "@org/tsconfig-field",
        tsconfig: "./custom/base.json",
      }),
    );
    write(
      dir,
      "node_modules/@org/tsconfig-field/custom/base.json",
      JSON.stringify({ compilerOptions: { strict: true } }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ extends: "@org/tsconfig-field", include: ["src"] }),
    );
    const fieldOut = resolveTsconfigTargets({ root: dir });
    assert.equal(fieldOut.ok, true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
test("bare extends never resolves to a file beside the config, as TypeScript", () => {
  const dir = mkWorkspace();
  try {
    // A sibling `base.json` must not satisfy `extends: "base"`: TypeScript resolves
    // a bare specifier only as a package, so the adapter must fail closed here.
    write(dir, "base.json", JSON.stringify({ compilerOptions: { strict: true } }));
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ extends: "base", include: ["src"] }),
    );
    write(dir, "src/a.ts", "export const a = 1;\n");
    const out = resolveTsconfigTargets({ root: dir });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.match(out.message, /cannot resolve base/);

    write(dir, "tsconfig.json", JSON.stringify({ extends: "./base", include: ["src"] }));
    const relative = resolveTsconfigTargets({ root: dir });
    assert.equal(relative.ok, true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
