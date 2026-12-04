import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { handle } from "../dist/cli.js";
import { joinUnderRoot } from "../dist/fs.js";
import { runCheck } from "../dist/check.js";
import { runImpact } from "../dist/impact.js";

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
