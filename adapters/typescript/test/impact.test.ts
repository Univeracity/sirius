import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { handle } from "../dist/cli.js";
import { joinUnderRoot } from "../dist/fs.js";
import { runCheck } from "../dist/check.js";
import {
  ImpactWorkspaceSession,
  runImpact,
  runImpactWithSession,
} from "../dist/impact.js";

function fixtureRoot(name: string): string {
  return path.join(import.meta.dirname, "..", "test", "fixtures", name);
}


function mkWorkspace(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "sirius-ts-g2-"));
}

function write(root: string, rel: string, content: string): void {
  const abs = joinUnderRoot(root, rel);
  fs.mkdirSync(path.dirname(abs), { recursive: true });
  fs.writeFileSync(abs, content, "utf8");
}

test("cross-file callers resolve with enclosing_symbol and declaration", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/util.ts", "export function run(): void {}\n");
    write(
      dir,
      "src/main.ts",
      `import { run } from "./util.js";
function bootstrap(): void {
  run();
}
`,
    );
    const out = runImpact({
      root: dir,
      target: { name: "run", file: "src/util.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const callRef = out.references.find(
      (r) => r.file === "src/main.ts" && r.enclosing_symbol === "bootstrap",
    );
    assert.ok(callRef, "expected bootstrap caller in src/main.ts");
    assert.ok(callRef!.declaration?.signature.includes("bootstrap"));
    assert.equal(callRef!.is_test, false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("marks references in test files with is_test", () => {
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
    write(dir, "src/util.ts", "export function run(): void {}\n");
    write(
      dir,
      "src/util.test.ts",
      `import { run } from "./util.js";
test("x", () => run());
`,
    );
    const out = runImpact({
      root: dir,
      target: { name: "run", file: "src/util.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const testRef = out.references.find((r) => r.file === "src/util.test.ts");
    assert.ok(testRef);
    assert.equal(testRef!.is_test, true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("solution-style cross-package callers resolve", () => {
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
        compilerOptions: { composite: true, strict: true, declaration: true },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/b/tsconfig.json",
      JSON.stringify({
        compilerOptions: { composite: true, strict: true },
        include: ["src"],
        references: [{ path: "../a" }],
      }),
    );
    write(dir, "packages/a/src/lib.ts", "export function helper(): void {}\n");
    write(
      dir,
      "packages/b/src/use.ts",
      `import { helper } from "../../a/src/lib.js";
export function invoke(): void {
  helper();
}
`,
    );
    const out = runImpact({
      root: dir,
      target: { name: "helper", file: "packages/a/src/lib.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(
      out.references.some((r) => r.file === "packages/b/src/use.ts"),
      `got refs: ${JSON.stringify(out.references)}`,
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("disambiguates Foo.run vs Bar.run by target line", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(
      dir,
      "src/duo.ts",
      `export class Foo {
  run(): void {}
}
export class Bar {
  run(): void {}
}
export function drive(foo: Foo, bar: Bar): void {
  foo.run();
  bar.run();
}
`,
    );
    const fooLine = 2;
    const out = runImpact({
      root: dir,
      target: { name: "run", file: "src/duo.ts", line: fooLine },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(out.references.length > 0);
    for (const ref of out.references) {
      assert.ok(
        ref.snippet.includes("foo.run") || !ref.snippet.includes("bar.run"),
      );
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("missing tsconfig returns workspace_unresolved prefix", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "src/a.ts", "export const x = 1;\n");
    const out = runImpact({
      root: dir,
      target: { name: "x", file: "src/a.ts", line: 1 },
    });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.ok(out.message.startsWith("workspace_unresolved: "));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("malformed tsconfig returns workspace_unresolved prefix", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "tsconfig.json", "{ nope");
    write(dir, "src/a.ts", "export function a(): void {}\n");
    const out = runImpact({
      root: dir,
      target: { name: "a", file: "src/a.ts", line: 1 },
    });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.ok(out.message.startsWith("workspace_unresolved: "));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("target outside program returns workspace_unresolved", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/in.ts", "export function inScope(): void {}\n");
    write(dir, "orphan/out.ts", "export function orphan(): void {}\n");
    const out = runImpact({
      root: dir,
      target: { name: "orphan", file: "orphan/out.ts", line: 1 },
    });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.ok(out.message.startsWith("workspace_unresolved: "));
    assert.match(out.message, /not part of any resolved/i);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("npm workspaces root slice still resolves app package callers", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "package.json",
      JSON.stringify({
        private: true,
        workspaces: { packages: ["apps/*"] },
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
      JSON.stringify({
        compilerOptions: { strict: true, module: "NodeNext" },
        include: ["src"],
      }),
    );
    write(
      dir,
      "apps/web/src/widget.tsx",
      `export function Widget(): JSX.Element { return <span />; }\n`,
    );
    write(
      dir,
      "apps/web/src/page.tsx",
      `import { Widget } from "./widget.js";
export function Page(): JSX.Element { return <Widget />; }
`,
    );
    const out = runImpact({
      root: dir,
      target: { name: "Widget", file: "apps/web/src/widget.tsx", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const callRef = out.references.find(
      (r) => r.file === "apps/web/src/page.tsx" && r.enclosing_symbol === "Page",
    );
    assert.ok(callRef, "expected Page caller with compiler_verified ref");
    assert.equal(callRef!.provenance, "compiler_verified");
    assert.ok(callRef!.declaration?.signature.includes("Page"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact omits declaration line from references", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/util.ts", "export function run(): void {}\n");
    write(
      dir,
      "src/main.ts",
      `import { run } from "./util.js";
export function caller(): void { run(); }
`,
    );
    const out = runImpact({
      root: dir,
      target: { name: "run", file: "src/util.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(
      !out.references.some((r) => r.file === "src/util.ts" && r.line === 1),
      "declaration line must not appear as a caller reference",
    );
    assert.ok(out.references.some((r) => r.file === "src/main.ts"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("unused exported symbol returns ok with empty references", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/unused.ts", "export function neverCalled(): void {}\n");
    const out = runImpact({
      root: dir,
      target: { name: "neverCalled", file: "src/unused.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(out.references, []);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("renamed re-export keeps propertyName reference and skips alias duplicate", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/shared.ts", "export function sharedPing(): void {}\n");
    write(
      dir,
      "src/index.ts",
      'export { sharedPing as ping } from "./shared.js";\n',
    );
    write(
      dir,
      "src/plain.ts",
      'export { sharedPing } from "./shared.js";\n',
    );
    write(
      dir,
      "src/local.ts",
      'import { sharedPing } from "./shared.js";\nexport { sharedPing as localPing };\n',
    );
    write(
      dir,
      "src/consumer.ts",
      `import { ping } from "./index.js";
export function usePing(): void { ping(); }
`,
    );
    const out = runImpact({
      root: dir,
      target: { name: "sharedPing", file: "src/shared.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const renamedBarrel = out.references.filter(
      (r) => r.file === "src/index.ts",
    );
    assert.equal(
      renamedBarrel.length,
      1,
      "renamed re-export must emit exactly 1 reference (propertyName)",
    );
    assert.equal(renamedBarrel[0]?.column, 10);

    const plainBarrel = out.references.filter(
      (r) => r.file === "src/plain.ts",
    );
    assert.equal(
      plainBarrel.length,
      1,
      "unrenamed re-export must emit 1 reference",
    );

    const localExport = out.references.filter(
      (r) => r.file === "src/local.ts",
    );
    assert.equal(
      localExport.length,
      1,
      "local renamed export must emit exactly 1 reference (propertyName, not alias)",
    );
    assert.equal(localExport[0]?.line, 2);
    assert.equal(localExport[0]?.column, 10);

    assert.ok(out.references.some((r) => r.file === "src/consumer.ts"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("cross-package impact resolves package-name import callers", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "package.json",
      JSON.stringify({
        name: "mono",
        private: true,
        workspaces: ["packages/*", "apps/*"],
      }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        files: [],
        references: [{ path: "./packages/lib" }, { path: "./apps/demo" }],
      }),
    );
    write(
      dir,
      "packages/lib/package.json",
      JSON.stringify({ name: "@fx/lib", version: "0.0.0" }),
    );
    write(
      dir,
      "packages/lib/tsconfig.json",
      JSON.stringify({
        compilerOptions: { composite: true, strict: true, declaration: true },
        include: ["src"],
      }),
    );
    write(dir, "packages/lib/src/shared.ts", "export function sharedPing(): string { return \"pong\"; }\n");
    write(
      dir,
      "packages/lib/src/index.ts",
      'export { sharedPing as ping } from "./shared.js";\n',
    );
    write(
      dir,
      "apps/demo/package.json",
      JSON.stringify({ name: "@fx/demo", version: "0.0.0", dependencies: { "@fx/lib": "*" } }),
    );
    write(
      dir,
      "apps/demo/tsconfig.json",
      JSON.stringify({
        compilerOptions: { composite: true, strict: true },
        include: ["src"],
        references: [{ path: "../../packages/lib" }],
      }),
    );
    write(
      dir,
      "apps/demo/src/a.ts",
      `import { ping } from "@fx/lib";
export function app(): string { return ping(); }
`,
    );
    const out = runImpact({
      root: dir,
      target: { name: "sharedPing", file: "packages/lib/src/shared.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const demoRef = out.references.find((r) => r.file === "apps/demo/src/a.ts");
    assert.ok(demoRef, "expected apps/demo/src/a.ts as compiler_verified caller");
    assert.equal(demoRef!.provenance, "compiler_verified");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("cli handshake advertises impact capability", () => {
  const resp = handle({ op: "handshake" }) as { capabilities?: string[] };
  assert.ok(resp.capabilities?.includes("impact"));
});
test("solution-workspace package-name and local callers", () => {
  const root = fixtureRoot("solution-workspace");
  const out = runImpact({
    root,
    target: { name: "sharedPing", file: "packages/lib/src/shared.ts", line: 1 },
  });
  assert.equal(out.ok, true);
  if (!out.ok) return;
  assert.ok(
    out.references.some((r) => r.file === "apps/demo/src/app.tsx"),
    "package-name consumer caller",
  );
  assert.ok(
    out.references.some(
      (r) => r.file === "packages/lib/src/shared.ts" && r.line > 1,
    ),
    "local caller",
  );
});

test("check and impact accept root .", () => {
  const dir = mkWorkspace();
  try {
    process.chdir(dir);
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
    );
    write(dir, "src/a.ts", "export function dotFn(): void {}\n");
    const check = runCheck({ root: "." });
    assert.equal(check.ok, true);
    const impact = runImpact({
      root: ".",
      target: { name: "dotFn", file: "src/a.ts", line: 1 },
    });
    assert.equal(impact.ok, true);
  } finally {
    process.chdir(os.tmpdir());
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("root . solution-workspace cross-package impact on sharedPing", () => {
  const root = fixtureRoot("solution-workspace");
  const prev = process.cwd();
  try {
    process.chdir(root);
    const out = runImpact({
      root: ".",
      target: { name: "sharedPing", file: "packages/lib/src/shared.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(
      out.references.some((r) => r.file === "apps/demo/src/app.tsx"),
    );
  } finally {
    process.chdir(prev);
  }
});

test("root . cross-package renamed re-export impact reaches demo consumer", () => {
  const dir = mkWorkspace();
  const prev = process.cwd();
  try {
    process.chdir(dir);
    write(
      dir,
      "package.json",
      JSON.stringify({
        name: "mono",
        private: true,
        workspaces: ["packages/*", "apps/*"],
      }),
    );
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        files: [],
        references: [{ path: "./packages/lib" }, { path: "./apps/demo" }],
      }),
    );
    write(
      dir,
      "packages/lib/package.json",
      JSON.stringify({ name: "@fx/lib", version: "0.0.0" }),
    );
    write(
      dir,
      "packages/lib/tsconfig.json",
      JSON.stringify({
        compilerOptions: { composite: true, strict: true, declaration: true },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/lib/src/shared.ts",
      "export function sharedPing(): string { return \"pong\"; }\n",
    );
    write(
      dir,
      "packages/lib/src/index.ts",
      'export { sharedPing as ping } from "./shared.js";\n',
    );
    write(
      dir,
      "apps/demo/package.json",
      JSON.stringify({
        name: "@fx/demo",
        version: "0.0.0",
        dependencies: { "@fx/lib": "*" },
      }),
    );
    write(
      dir,
      "apps/demo/tsconfig.json",
      JSON.stringify({
        compilerOptions: { composite: true, strict: true },
        include: ["src"],
        references: [{ path: "../../packages/lib" }],
      }),
    );
    write(
      dir,
      "apps/demo/src/a.ts",
      `import { ping } from "@fx/lib";\nexport function app(): string { return ping(); }\n`,
    );
    const out = runImpact({
      root: ".",
      target: { name: "sharedPing", file: "packages/lib/src/shared.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(out.references.some((r) => r.file === "apps/demo/src/a.ts"));
  } finally {
    process.chdir(prev);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact resolves targets under root solution-style tsconfig references and fails closed on excluded files", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        files: [],
        references: [
          { path: "./tsconfig.build.json" },
          { path: "./tsconfig.spec.json" },
        ],
      }),
    );
    write(
      dir,
      "tsconfig.build.json",
      JSON.stringify({
        compilerOptions: { composite: true, strict: true, noEmit: false },
        include: ["src/**/*.ts"],
        exclude: ["src/**/*.test.ts", "src/excluded.ts"],
      }),
    );
    write(
      dir,
      "tsconfig.spec.json",
      JSON.stringify({
        compilerOptions: { strict: true, noEmit: true },
        include: ["src/**/*.ts"],
        exclude: ["src/excluded.ts"],
      }),
    );
    write(
      dir,
      "src/helper.ts",
      "export function parseToken(raw: string): string { return raw.trim(); }\n",
    );
    write(
      dir,
      "src/consumer.ts",
      'import { parseToken } from "./helper.js";\nexport function run(x: string): string { return parseToken(x); }\n',
    );
    write(
      dir,
      "src/helper.test.ts",
      'import { parseToken } from "./helper.js";\nexport const tested = parseToken("hi");\n',
    );
    write(
      dir,
      "src/excluded.ts",
      "export function orphan(): number { return 1; }\n",
    );

    const out = runImpact({
      root: dir,
      target: { name: "parseToken", file: "src/helper.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(out.references.some((r) => r.file === "src/consumer.ts"));
    assert.ok(out.references.some((r) => r.file === "src/helper.test.ts" && r.is_test));

    const excluded = runImpact({
      root: dir,
      target: { name: "orphan", file: "src/excluded.ts", line: 1 },
    });
    assert.equal(excluded.ok, false);
    if (excluded.ok) return;
    assert.match(excluded.message, /workspace_unresolved:/);
    assert.match(excluded.message, /not part of any resolved TypeScript program/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact preserves package-relative pathsBasePath for pnpm workspace subpath re-exports", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(
      dir,
      "packages/core/package.json",
      JSON.stringify({ name: "@fx/core", version: "0.0.0" }),
    );
    write(
      dir,
      "packages/core/tsconfig.json",
      JSON.stringify({
        compilerOptions: {
          strict: true,
          module: "ESNext",
          moduleResolution: "Bundler",
        },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/core/src/constants.ts",
      'export const META_KEY = "fx/meta";\n',
    );
    write(
      dir,
      "packages/core/src/internal.ts",
      'export { META_KEY } from "./constants";\n',
    );
    write(
      dir,
      "packages/core/src/index.ts",
      "export const PUBLIC_ONLY = true;\n",
    );

    write(
      dir,
      "packages/consumer/package.json",
      JSON.stringify({
        name: "@fx/consumer",
        version: "0.0.0",
        dependencies: { "@fx/core": "workspace:*" },
      }),
    );
    fs.mkdirSync(path.join(dir, "packages/consumer/node_modules/@fx"), {
      recursive: true,
    });
    fs.symlinkSync(
      "../../../core",
      path.join(dir, "packages/consumer/node_modules/@fx/core"),
      "dir",
    );
    write(
      dir,
      "packages/consumer/tsconfig.json",
      JSON.stringify({
        compilerOptions: {
          strict: true,
          module: "ESNext",
          moduleResolution: "Bundler",
          paths: {
            "@fx/core/internal": ["./node_modules/@fx/core/src/internal.ts"],
          },
        },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/consumer/src/reexport.ts",
      'export { META_KEY } from "@fx/core/internal";\n',
    );
    write(
      dir,
      "packages/consumer/src/use.ts",
      'import { META_KEY } from "./reexport";\nexport const header = { [META_KEY]: "1" };\n',
    );

    const out = runImpact({
      root: dir,
      target: { name: "META_KEY", file: "packages/core/src/constants.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.ok(
      out.references.some((r) => r.file === "packages/consumer/src/use.ts"),
      `expected consumer caller in references, got: ${JSON.stringify(out.references)}`,
    );
    assert.equal(
      out.references.some(
        (r) => r.file === "packages/core/src/constants.ts" && r.line === 1,
      ),
      false,
      `definition line must never leak across multi-program monorepo runs, got: ${JSON.stringify(out.references)}`,
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact omits definition site across multi-tsconfig programs that both load the target file", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(
      dir,
      "packages/core/package.json",
      JSON.stringify({ name: "@fx/core", version: "0.0.0", exports: "./src/index.ts" }),
    );
    write(
      dir,
      "packages/core/tsconfig.json",
      JSON.stringify({
        compilerOptions: {
          strict: true,
          module: "ESNext",
          moduleResolution: "Bundler",
        },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/core/src/auth.ts",
      "export function resourceUrl(input: string): string {\n  return input.trim();\n}\n",
    );
    write(
      dir,
      "packages/core/src/index.ts",
      'export { resourceUrl } from "./auth";\n',
    );

    write(
      dir,
      "packages/client/package.json",
      JSON.stringify({
        name: "@fx/client",
        version: "0.0.0",
        dependencies: { "@fx/core": "workspace:*" },
      }),
    );
    write(
      dir,
      "packages/client/tsconfig.json",
      JSON.stringify({
        compilerOptions: {
          strict: true,
          module: "ESNext",
          moduleResolution: "Bundler",
        },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/client/src/call.ts",
      'import { resourceUrl } from "@fx/core";\nexport const u = resourceUrl("https://example.com");\n',
    );

    const out = runImpact({
      root: dir,
      target: {
        name: "resourceUrl",
        file: "packages/core/src/auth.ts",
        line: 1,
      },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.deepEqual(
      out.references.map((r) => `${r.file}:${r.line}`),
      ["packages/client/src/call.ts:2", "packages/core/src/index.ts:1"],
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact alias-closure pruning preserves chained renamed re-exports and default exports across packages", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(
      dir,
      "packages/core/package.json",
      JSON.stringify({ name: "@fx/core", version: "0.0.0", exports: "./src/index.ts" }),
    );
    write(
      dir,
      "packages/core/tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/core/src/orig.ts",
      "export function alphaCore(): number { return 1; }\nexport default function betaDefault(): number { return 2; }\n",
    );
    write(
      dir,
      "packages/core/src/mid.ts",
      'export { alphaCore as midAlpha } from "./orig";\n',
    );
    write(
      dir,
      "packages/core/src/index.ts",
      'export { midAlpha as finalAlpha } from "./mid";\nexport { default } from "./orig";\n',
    );

    write(
      dir,
      "packages/app/package.json",
      JSON.stringify({ name: "@fx/app", version: "0.0.0", dependencies: { "@fx/core": "workspace:*" } }),
    );
    write(
      dir,
      "packages/app/tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
        include: ["src"],
      }),
    );
    write(
      dir,
      "packages/app/src/use.ts",
      'import totallyDifferentName, { finalAlpha } from "@fx/core";\nexport const sum = finalAlpha() + totallyDifferentName();\n',
    );

    const outAlpha = runImpact({
      root: dir,
      target: { name: "alphaCore", file: "packages/core/src/orig.ts", line: 1 },
    });
    assert.equal(outAlpha.ok, true);
    if (!outAlpha.ok) return;
    assert.ok(
      outAlpha.references.some((r) => r.file === "packages/app/src/use.ts" && r.line === 2),
      `expected chained renamed re-export caller in app, got: ${JSON.stringify(outAlpha.references)}`,
    );

    const outBeta = runImpact({
      root: dir,
      target: { name: "betaDefault", file: "packages/core/src/orig.ts", line: 2 },
    });
    assert.equal(outBeta.ok, true);
    if (!outBeta.ok) return;
    assert.ok(
      outBeta.references.some((r) => r.file === "packages/app/src/use.ts" && r.line === 2),
      `expected default export caller under renamed import in app, got: ${JSON.stringify(outBeta.references)}`,
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact still searches packages that use a name re-exported after an import rename", () => {
  const dir = mkWorkspace();
  try {
    const tsconfig = JSON.stringify({
      compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
      include: ["src"],
    });
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(dir, "packages/core/package.json", JSON.stringify({ name: "@fx/core", version: "0.0.0", exports: "./src/index.ts" }));
    write(dir, "packages/core/tsconfig.json", tsconfig);
    write(dir, "packages/core/src/impl.ts", "export function alphaCore(): number { return 1; }\n");
    write(dir, "packages/core/src/index.ts", 'import { alphaCore as renamed } from "./impl";\nexport { renamed };\n');
    write(dir, "packages/app/package.json", JSON.stringify({ name: "@fx/app", version: "0.0.0", dependencies: { "@fx/core": "workspace:*" } }));
    write(dir, "packages/app/tsconfig.json", tsconfig);
    write(dir, "packages/app/src/use.ts", 'import { renamed } from "@fx/core";\nexport const v = renamed();\n');
    write(dir, "packages/app/src/local.ts", 'import { v } from "./use";\nimport { renamed as again } from "@fx/core";\nexport const w = v + again();\n');

    const out = runImpact({
      root: dir,
      target: { name: "alphaCore", file: "packages/core/src/impl.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const refs = out.references.map((r) => `${r.file}:${r.line}`);
    assert.ok(refs.includes("packages/app/src/use.ts:2"), JSON.stringify(refs));
    assert.ok(refs.includes("packages/app/src/local.ts:3"), JSON.stringify(refs));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact falls back across intermediate packages on multi-hop default re-export", () => {
  const dir = mkWorkspace();
  try {
    const tsconfig = JSON.stringify({
      compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
      include: ["src"],
    });
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(dir, "packages/core/package.json", JSON.stringify({ name: "@fx/core", version: "0.0.0", exports: "./src/index.ts" }));
    write(dir, "packages/core/tsconfig.json", tsconfig);
    write(dir, "packages/core/src/impl.ts", "export function alphaCore(): number { return 1; }\n");
    write(dir, "packages/core/src/index.ts", 'export { alphaCore as default } from "./impl";\n');

    write(dir, "packages/mid/package.json", JSON.stringify({ name: "@fx/mid", version: "0.0.0", exports: "./src/index.ts", dependencies: { "@fx/core": "workspace:*" } }));
    write(dir, "packages/mid/tsconfig.json", tsconfig);
    write(dir, "packages/mid/src/index.ts", 'export { default } from "@fx/core";\n');

    // Note: app mentions neither "alphaCore", nor "impl", nor "@fx/core".
    write(dir, "packages/app/package.json", JSON.stringify({ name: "@fx/app", version: "0.0.0", dependencies: { "@fx/mid": "workspace:*" } }));
    write(dir, "packages/app/tsconfig.json", tsconfig);
    write(dir, "packages/app/src/use.ts", 'import totallyUnrelated from "@fx/mid";\nexport const v = totallyUnrelated();\n');

    const out = runImpact({
      root: dir,
      target: { name: "alphaCore", file: "packages/core/src/impl.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const refs = out.references.map((r) => `${r.file}:${r.line}`);
    assert.ok(refs.includes("packages/app/src/use.ts:2"), JSON.stringify(refs));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact AST alias closure handles string-literal aliases and import-equals aliases", () => {
  const dir = mkWorkspace();
  try {
    const tsconfig = JSON.stringify({
      compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
      include: ["src"],
    });
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(dir, "packages/core/package.json", JSON.stringify({ name: "@fx/core", version: "0.0.0", exports: "./src/index.ts" }));
    write(dir, "packages/core/tsconfig.json", tsconfig);
    write(dir, "packages/core/src/impl.ts", "export function alphaCore(): number { return 1; }\nexport namespace Ns { export function innerFn(): number { return 2; } }\n");
    write(dir, "packages/core/src/index.ts", 'export { alphaCore as "weird-alias" } from "./impl";\nimport { Ns } from "./impl";\nimport eqAlias = Ns.innerFn;\nexport { eqAlias };\n');

    write(dir, "packages/app/package.json", JSON.stringify({ name: "@fx/app", version: "0.0.0", dependencies: { "@fx/core": "workspace:*" } }));
    write(dir, "packages/app/tsconfig.json", tsconfig);
    write(dir, "packages/app/src/use.ts", 'import { "weird-alias" as localAlpha, eqAlias } from "@fx/core";\nexport const a = localAlpha();\nexport const b = eqAlias();\n');

    const outAlpha = runImpact({
      root: dir,
      target: { name: "alphaCore", file: "packages/core/src/impl.ts", line: 1 },
    });
    assert.equal(outAlpha.ok, true);
    if (!outAlpha.ok) return;
    assert.ok(
      outAlpha.references.some((r) => r.file === "packages/app/src/use.ts" && r.line === 2),
      JSON.stringify(outAlpha.references),
    );

    const outInner = runImpact({
      root: dir,
      target: { name: "innerFn", file: "packages/core/src/impl.ts", line: 2 },
    });
    assert.equal(outInner.ok, true);
    if (!outInner.ok) return;
    assert.ok(
      outInner.references.some((r) => r.file === "packages/app/src/use.ts" && r.line === 3),
      JSON.stringify(outInner.references),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact expands alias closure for files imported outside explicit tsconfig files lists", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(dir, "packages/core/package.json", JSON.stringify({ name: "@fx/core", version: "0.0.0", exports: "./src/index.ts" }));
    // Explicitly lists only impl.ts and index.ts — mid.ts is only pulled in via import.
    write(
      dir,
      "packages/core/tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
        files: ["src/impl.ts", "src/index.ts"],
      }),
    );
    write(dir, "packages/core/src/impl.ts", "export function alphaCore(): number { return 1; }\n");
    write(dir, "packages/core/src/mid.ts", 'import { alphaCore as hiddenAlias } from "./impl";\nexport { hiddenAlias };\n');
    write(dir, "packages/core/src/index.ts", 'export * from "./mid";\n');

    write(dir, "packages/app/package.json", JSON.stringify({ name: "@fx/app", version: "0.0.0", dependencies: { "@fx/core": "workspace:*" } }));
    write(
      dir,
      "packages/app/tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
        include: ["src"],
      }),
    );
    write(dir, "packages/app/src/use.ts", 'import { hiddenAlias } from "@fx/core";\nexport const v = hiddenAlias();\n');

    const out = runImpact({
      root: dir,
      target: { name: "alphaCore", file: "packages/core/src/impl.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const refs = out.references.map((r) => `${r.file}:${r.line}`);
    assert.ok(refs.includes("packages/app/src/use.ts:2"), JSON.stringify(refs));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact keeps calls through JS destructured-require and require-property aliases", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { allowJs: true, checkJs: true, module: "CommonJS", moduleResolution: "Node10" },
        include: ["src"],
      }),
    );
    write(dir, "src/impl.js", "function alphaCore() { return 1; }\nmodule.exports = { alphaCore };\n");
    write(
      dir,
      "src/use.js",
      'const { alphaCore: renamed } = require("./impl");\nrenamed();\n',
    );
    write(
      dir,
      "src/prop.js",
      'const viaProp = require("./impl").alphaCore;\nviaProp();\n',
    );
    write(
      dir,
      "src/bracket.js",
      'const viaBracket = require("./impl")["alphaCore"];\nviaBracket();\n',
    );

    const out = runImpact({
      root: dir,
      target: { name: "alphaCore", file: "src/impl.js", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    const refs = out.references.map((r) => `${r.file}:${r.line}:${r.column}`);
    assert.ok(refs.includes("src/use.js:2:1"), JSON.stringify(refs));
    assert.ok(refs.includes("src/prop.js:2:1"), JSON.stringify(refs));
    assert.ok(refs.includes("src/bracket.js:2:1"), JSON.stringify(refs));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact does not widen tsconfig pruning through plain TS variable assignments", () => {
  const dir = mkWorkspace();
  try {
    const tsconfig = JSON.stringify({
      compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
      include: ["src"],
    });
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(dir, "packages/core/package.json", JSON.stringify({ name: "@fx/core", version: "0.0.0", exports: "./src/index.ts" }));
    write(dir, "packages/core/tsconfig.json", tsconfig);
    write(
      dir,
      "packages/core/src/impl.ts",
      "export function alphaCore(): number { return 1; }\nexport function otherHelper(): number { return 2; }\n",
    );
    write(
      dir,
      "packages/core/src/index.ts",
      [
        'import { alphaCore, otherHelper } from "./impl";',
        "export { otherHelper };",
        "export const copyOne = alphaCore;",
        "export const copyTwo = copyOne;",
        "const obj = { alphaCore };",
        "export const { alphaCore: destructuredCopy } = obj;",
        "",
      ].join("\n"),
    );

    // Sibling package mentions copyOne, copyTwo, destructuredCopy, and imports @fx/core,
    // but never mentions alphaCore or any real TypeScript alias of it.
    write(dir, "packages/other/package.json", JSON.stringify({ name: "@fx/other", version: "0.0.0", dependencies: { "@fx/core": "workspace:*" } }));
    write(dir, "packages/other/tsconfig.json", tsconfig);
    write(
      dir,
      "packages/other/src/other.ts",
      'import { otherHelper, copyOne, copyTwo, destructuredCopy } from "@fx/core";\nexport const v = otherHelper() + copyOne() + copyTwo() + destructuredCopy();\n',
    );

    const session = new ImpactWorkspaceSession(dir);
    try {
      const out = runImpactWithSession(session, {
        name: "alphaCore",
        file: "packages/core/src/impl.ts",
        line: 1,
      });
      assert.equal(out.ok, true);
      if (!out.ok) return;
      assert.deepEqual(session.loadedTargets(), ["packages/core/tsconfig.json"]);
      assert.ok(
        out.references.some((r) => r.file === "packages/core/src/index.ts" && r.line === 3),
        JSON.stringify(out.references),
      );
    } finally {
      session.dispose();
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact falls back to searching all programs when a file mentioning the target has syntax errors", () => {
  const dir = mkWorkspace();
  try {
    const tsconfig = JSON.stringify({
      compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
      include: ["src"],
    });
    write(dir, "pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    write(dir, "package.json", JSON.stringify({ name: "mono", private: true }));
    write(dir, "packages/core/package.json", JSON.stringify({ name: "@fx/core", version: "0.0.0", exports: "./src/index.ts" }));
    write(dir, "packages/core/tsconfig.json", tsconfig);
    write(dir, "packages/core/src/impl.ts", "export function alphaCore(): number { return 1; }\n");
    // Malformed syntax in a file that mentions alphaCore triggers the parseDiagnostics fallback.
    write(
      dir,
      "packages/core/src/index.ts",
      'const broken = ;\nexport { alphaCore as renamedAfterSyntaxErr } from "./impl";\n',
    );

    write(dir, "packages/app/package.json", JSON.stringify({ name: "@fx/app", version: "0.0.0", dependencies: { "@fx/core": "workspace:*" } }));
    write(dir, "packages/app/tsconfig.json", tsconfig);
    write(
      dir,
      "packages/app/src/use.ts",
      'import { renamedAfterSyntaxErr } from "@fx/core";\nexport const v = renamedAfterSyntaxErr();\n',
    );

    const session = new ImpactWorkspaceSession(dir);
    try {
      const out = runImpactWithSession(session, {
        name: "alphaCore",
        file: "packages/core/src/impl.ts",
        line: 1,
      });
      assert.equal(out.ok, true);
      if (!out.ok) return;
      assert.deepEqual(session.loadedTargets(), [
        "packages/app/tsconfig.json",
        "packages/core/tsconfig.json",
      ]);
      assert.ok(
        out.references.some((r) => r.file === "packages/app/src/use.ts" && r.line === 2),
        JSON.stringify(out.references),
      );
    } finally {
      session.dispose();
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact on byte-offset-0 default export does not overcount namespace import identifiers", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { target: "ES2022", module: "ESNext", moduleResolution: "Bundler", strict: true },
      }),
    );
    write(
      dir,
      "core.ts",
      "export default function defaultCompute(x: number) { return x * 2; }\nexport function namedCompute(x: number) { return x + 1; }\n",
    );
    write(
      dir,
      "use.ts",
      'import * as ns from "./core";\nexport const a = ns.namedCompute(7) + ns.default(8);\n',
    );
    const out = runImpact({
      root: dir,
      target: { name: "defaultCompute", file: "core.ts", line: 1 },
    });
    assert.equal(out.ok, true);
    if (!out.ok) return;
    assert.equal(out.references.length, 1, JSON.stringify(out.references));
    assert.equal(out.references[0]?.file, "use.ts");
    assert.equal(out.references[0]?.line, 2);
    assert.equal(out.references[0]?.column, 42);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("impact on external .d.ts file reports out-of-scope workspace declaration message", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { target: "ES2022", module: "ESNext", moduleResolution: "Bundler" },
        include: ["src"],
      }),
    );
    write(dir, "src/index.ts", "export const x = 1;\n");
    write(dir, "node_modules/pkg/index.d.ts", "export declare function depFn(): number;\n");
    const out = runImpact({
      root: dir,
      target: { name: "depFn", file: "node_modules/pkg/index.d.ts", line: 1 },
    });
    assert.equal(out.ok, false);
    if (out.ok) return;
    assert.match(out.message, /external dependency or declaration file outside workspace sources/i);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
