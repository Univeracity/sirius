import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { handle } from "../dist/cli.js";
import { collectSymbols } from "../dist/sigs.js";
import { joinUnderRoot } from "../dist/fs.js";

function mkWorkspace(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "sirius-ts-g1-"));
}

function write(root: string, rel: string, content: string): void {
  const abs = joinUnderRoot(root, rel);
  fs.mkdirSync(path.dirname(abs), { recursive: true });
  fs.writeFileSync(abs, content, "utf8");
}

const KINDS_FIXTURE = `/** Widget type. */
export type Widget = { id: string };

export interface IService {
  run(): void;
}

export enum Color { Red = 1, Blue = 2 }

export namespace util {
  export function helper(): number {
    return 1;
  }
}

export class Example {
  /** Instance method. */
  public greet(name: string): string {
    return name;
  }
  private secret(): void {}
  #hash = 0;
  #seal(): void {}
  constructor(readonly id: string) {}
}

export function topLevel(x: number): number {
  return x;
}

export const arrowFn = (a: string) => a;
const plainConst = 42;
let mutable = 1;
`;

test("extracts all SymbolKind mappings from fixtures", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "lib/sample.ts", KINDS_FIXTURE);
    write(dir, "lib/ui.tsx", "export const JSXEl = () => <span />;\n");
    write(dir, "lib/legacy.mts", "export function fromMts(): void {}\n");
    write(dir, "lib/legacy.cts", "export function fromCts(): void {}\n");

    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: false,
    });
    const kinds = new Set(symbols.map((s) => s.kind));
    assert.ok(kinds.has("function"));
    assert.ok(kinds.has("struct"));
    assert.ok(kinds.has("interface"));
    assert.ok(kinds.has("type_alias"));
    assert.ok(kinds.has("enum"));
    assert.ok(kinds.has("mod"));
    assert.ok(kinds.has("const"));
    assert.ok(!symbols.some((s) => s.kind === ("class" as never)));
    assert.ok(symbols.every((s) => s.language === "typescript"));
    assert.ok(symbols.every((s) => s.provenance === "ast_only"));

    const mts = symbols.find((s) => s.name === "fromMts");
    const cts = symbols.find((s) => s.name === "fromCts");
    const tsx = symbols.find((s) => s.name === "JSXEl");
    assert.ok(mts && mts.kind === "function");
    assert.ok(cts && cts.kind === "function");
    assert.ok(tsx && tsx.kind === "function");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("sigs omits class methods but includes members[]", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "a.ts", KINDS_FIXTURE);
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: false,
    });
    assert.ok(!symbols.some((s) => s.kind === "method"));
    const cls = symbols.find((s) => s.name === "Example");
    assert.ok(cls && cls.kind === "struct");
    assert.ok(cls.members && cls.members.length >= 2);
    assert.ok(cls.members.some((m) => m.includes("greet")));
    assert.ok(cls.members.some((m) => m.startsWith("constructor")));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("lookup includes class methods with visibility", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "a.ts", KINDS_FIXTURE);
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: true,
    });
    const greet = symbols.find((s) => s.name === "greet" && s.kind === "method");
    const secret = symbols.find((s) => s.name === "secret");
    assert.ok(greet && greet.visibility === "public");
    assert.ok(secret && secret.visibility === "private");
    assert.ok(symbols.some((s) => s.name === "helper" && s.kind === "function"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("visibility and JSDoc on exported symbols", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "doc.ts", KINDS_FIXTURE);
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: false,
    });
    const widget = symbols.find((s) => s.name === "Widget");
    assert.ok(widget && widget.visibility === "public");
    assert.equal(widget.doc, "Widget type.");
    const cls = symbols.find((s) => s.name === "Example");
    assert.ok(cls && cls.visibility === "public");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("lookup.file filter restricts to one file", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "one.ts", "export function one(): void {}\n");
    write(dir, "two.ts", "export function two(): void {}\n");
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: true,
      onlyFile: "one.ts",
    });
    assert.deepEqual(
      symbols.map((s) => s.file).sort(),
      ["one.ts"],
    );
    assert.equal(symbols.length, 1);
    assert.equal(symbols[0]!.name, "one");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("lookup rejects escaping file paths fail-closed", () => {
  const dir = mkWorkspace();
  try {
    const resp = handle({
      op: "lookup",
      root: dir,
      file: "../outside.ts",
    });
    assert.equal(resp.ok, false);
    assert.match(String(resp.message), /parent traversal/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("scope filter limits scan", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "pkg/a.ts", "export function a(): void {}\n");
    write(dir, "other/b.ts", "export function b(): void {}\n");
    const { symbols } = collectSymbols({
      root: dir,
      scope: "pkg",
      includeTests: false,
      includeMethods: false,
    });
    assert.ok(symbols.every((s) => s.file.startsWith("pkg/")));
    assert.equal(symbols.length, 1);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("include_tests filters test files", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "main.ts", "export function main(): void {}\n");
    write(dir, "main.test.ts", "export function t(): void {}\n");
    const off = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: false,
    });
    assert.deepEqual(
      off.symbols.map((s) => s.name),
      ["main"],
    );
    const on = collectSymbols({
      root: dir,
      includeTests: true,
      includeMethods: false,
    });
    assert.equal(on.symbols.length, 2);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("deterministic ordering across repeated calls", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "z.ts", "export function z(): void {}\n");
    write(dir, "a.ts", "export function a(): void {}\n");
    const opts = { root: dir, includeTests: false, includeMethods: false };
    const first = collectSymbols(opts);
    const second = collectSymbols(opts);
    assert.deepEqual(first.symbols, second.symbols);
    assert.deepEqual(first.warnings, second.warnings);
    for (let i = 1; i < first.symbols.length; i++) {
      const prev = first.symbols[i - 1]!;
      const cur = first.symbols[i]!;
      const fileCmp = prev.file.localeCompare(cur.file);
      if (fileCmp === 0) {
        assert.ok(prev.line <= cur.line);
        if (prev.line === cur.line) {
          assert.ok(prev.id.localeCompare(cur.id) <= 0);
        }
      } else {
        assert.ok(fileCmp < 0);
      }
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("parse errors produce warnings not crash", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "bad.ts", "export function broken( { }\n");
    const { symbols, warnings } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: false,
    });
    assert.ok(Array.isArray(warnings));
    assert.ok(warnings.length >= 1);
    assert.ok(warnings.some((w) => w.includes("bad.ts")));
    assert.ok(Array.isArray(symbols));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("lookup private identifier uses single leading hash", () => {
  const dir = mkWorkspace();
  try {
    write(dir, "priv.ts", "export class Box { #seal(): void {} }\n");
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: true,
    });
    const seal = symbols.find((s) => s.kind === "method" && s.name.includes("seal"));
    assert.ok(seal, "expected lookup method for #seal");
    assert.equal(seal!.name, "#seal");
    assert.notEqual(seal!.name, "##seal");
    assert.equal(seal!.visibility, "private");
    assert.ok(seal!.qualified_name.endsWith(".#seal"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("mode 000 unreadable file is reported in warnings", () => {
  const dir = mkWorkspace();
  const secret = joinUnderRoot(dir, "src/secret.ts");
  try {
    write(dir, "src/ok.ts", "export function ok(): void {}\n");
    fs.mkdirSync(path.dirname(secret), { recursive: true });
    fs.writeFileSync(secret, "export function secret(): void {}\n", "utf8");
    fs.chmodSync(secret, 0o000);
    const resp = handle({ op: "sigs", root: dir });
    assert.equal(resp.ok, true);
    const warnings = resp.warnings as string[];
    assert.ok(Array.isArray(warnings));
    assert.ok(
      warnings.some((w) => w.includes("secret.ts")),
      `expected unreadable secret.ts in warnings, got: ${JSON.stringify(warnings)}`,
    );
  } finally {
    try {
      fs.chmodSync(secret, 0o644);
    } catch {
      /* ignore cleanup errors */
    }
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
test("multiline exported function signature is collapsed", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "multi.ts",
      `export function multilineFn(
  first: string,
  second: number,
): boolean {
  return true;
}
`,
    );
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: false,
    });
    const sym = symbols.find((s) => s.name === "multilineFn");
    assert.ok(sym, "expected multilineFn");
    assert.match(sym!.signature, /first: string/);
    assert.match(sym!.signature, /second: number/);
    assert.match(sym!.signature, /: boolean/);
    assert.ok(!sym!.signature.includes("\n"));
    assert.ok(!sym!.signature.endsWith("("));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("multiline TSX component props collapse in signature", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "Component.tsx",
      `export function AssetPreview({
  asset,
  label,
}: {
  asset: string;
  label: string;
}): JSX.Element | null {
  return null;
}
`,
    );
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: false,
    });
    const sym = symbols.find((s) => s.name === "AssetPreview");
    assert.ok(sym, "expected AssetPreview");
    assert.match(sym!.signature, /asset/);
    assert.match(sym!.signature, /label/);
    assert.match(sym!.signature, /JSX\.Element \| null/);
    assert.ok(!sym!.signature.includes("\n"));
    assert.ok(!sym!.signature.endsWith("("));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("multiline class method signature is collapsed", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "klass.ts",
      `export class Worker {
  run(
    id: string,
    retries: number,
  ): Promise<void> {
    return Promise.resolve();
  }
}
`,
    );
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: true,
      includeMethods: true,
    });
    const sym = symbols.find((s) => s.kind === "method" && s.name === "run");
    assert.ok(sym, "expected run method");
    assert.match(sym!.signature, /id: string/);
    assert.match(sym!.signature, /retries: number/);
    assert.match(sym!.signature, /Promise<void>/);
    assert.ok(!sym!.signature.includes("\n"));
    assert.ok(!sym!.signature.endsWith("("));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("multiline arrow function signature is collapsed", () => {
  const dir = mkWorkspace();
  try {
    write(
      dir,
      "arrow.ts",
      `export const multilineArrow = (
  x: number,
  y: string,
): void => {};
`,
    );
    const { symbols } = collectSymbols({
      root: dir,
      includeTests: false,
      includeMethods: false,
    });
    const sym = symbols.find((s) => s.name === "multilineArrow");
    assert.ok(sym, "expected multilineArrow");
    assert.match(sym!.signature, /x: number/);
    assert.match(sym!.signature, /y: string/);
    assert.match(sym!.signature, /: void/);
    assert.ok(!sym!.signature.includes("\n"));
    assert.ok(!sym!.signature.endsWith("("));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
