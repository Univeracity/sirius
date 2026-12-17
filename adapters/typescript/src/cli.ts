#!/usr/bin/env node
import fs from "node:fs";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import { runCheck } from "./check.js";
import { runImpact, type ImpactTarget } from "./impact.js";
import { ADAPTER_VERSION, PROTOCOL, parseRelSegments } from "./fs.js";
import { collectHoles } from "./holes.js";
import { collectSymbols } from "./sigs.js";
import { collectTrust } from "./trust.js";
import { resolveTsconfigTargets } from "./tsconfig.js";

const HANDSHAKE = {
  ok: true,
  protocol: PROTOCOL,
  language: "typescript",
  version: ADAPTER_VERSION,
  detect_files: ["tsconfig.json"],
  detect_extensions: [".ts", ".tsx", ".mts", ".cts"],
  capabilities: ["sigs", "lookup", "trust", "holes", "check", "impact", "doctor"],
  trust_files: ["package.json"],
} as const;

export type AdapterRequest = {
  op?: string;
  root?: string;
  scope?: string | null;
  include_tests?: boolean;
  file?: string | null;
  extra_files?: unknown;
  scan_vendor?: boolean;
  offline?: boolean;
  scopes?: unknown;
  package_only?: boolean;
  packages?: unknown;
  target?: unknown;
  strict_provenance?: boolean;
};

function validateScopeField(scope: unknown): void {
  if (scope === null || scope === undefined) {
    return;
  }
  if (typeof scope !== "string") {
    throw new Error("scope must be a string or null");
  }
  parseRelSegments(scope, "scope");
}

function validateFileField(file: unknown): void {
  if (file === null || file === undefined) {
    return;
  }
  if (typeof file !== "string") {
    throw new Error("file must be a string or null");
  }
  parseRelSegments(file, "file");
}

function validateExtraFiles(extra: unknown): string[] {
  if (extra === null || extra === undefined) {
    return [];
  }
  if (!Array.isArray(extra)) {
    throw new Error("extra_files must be an array");
  }
  for (const item of extra) {
    if (typeof item !== "string") {
      throw new Error("extra_files must contain only strings");
    }
    parseRelSegments(item, "extra_files");
  }
  return extra;
}

function packagesField(value: unknown): string[] {
  if (value === null || value === undefined) {
    return [];
  }
  if (!Array.isArray(value)) {
    throw new Error("packages must be an array");
  }
  const out: string[] = [];
  for (const item of value) {
    if (typeof item !== "string") {
      throw new Error("packages must contain only strings");
    }
    const trimmed = item.trim();
    if (!trimmed) {
      continue;
    }
    if (
      trimmed.includes("/") &&
      !trimmed.startsWith("@") &&
      !trimmed.includes(":")
    ) {
      parseRelSegments(trimmed.replace(/^\.\//, ""), "packages");
    }
    out.push(trimmed);
  }
  return out;
}

function parseImpactTarget(raw: unknown): ImpactTarget {
  if (!raw || typeof raw !== "object") {
    throw new Error("target must be an object");
  }
  const t = raw as Record<string, unknown>;
  if (typeof t.name !== "string" || !t.name) {
    throw new Error("target.name is required");
  }
  if (typeof t.file !== "string" || !t.file) {
    throw new Error("target.file is required");
  }
  if (typeof t.line !== "number" || !Number.isFinite(t.line) || t.line < 1) {
    throw new Error("target.line must be a positive number");
  }
  parseRelSegments(t.file, "target.file");
  const file = t.file.replace(/\\/g, "/");
  return {
    name: t.name,
    file,
    line: Math.trunc(t.line),
    qualified_name:
      typeof t.qualified_name === "string" ? t.qualified_name : undefined,
    signature: typeof t.signature === "string" ? t.signature : undefined,
  };
}

function stringArrayField(value: unknown, label: string): string[] {
  if (value === null || value === undefined) {
    return [];
  }
  if (!Array.isArray(value)) {
    throw new Error(`${label} must be an array`);
  }
  for (const item of value) {
    if (typeof item !== "string") {
      throw new Error(`${label} must contain only strings`);
    }
    parseRelSegments(item, label);
  }
  return value;
}

export function handle(req: AdapterRequest): Record<string, unknown> {
  const op = req.op;
  if (op === "handshake") {
    return { ...HANDSHAKE };
  }
  if (!op || typeof op !== "string") {
    return { ok: false, message: "unsupported op: undefined" };
  }

  try {
    const root = typeof req.root === "string" ? req.root : ".";
    const includeTests = Boolean(req.include_tests);

    if (op === "sigs") {
      validateScopeField(req.scope);
      const { symbols, warnings } = collectSymbols({
        root,
        scope: req.scope ?? null,
        includeTests,
        includeMethods: false,
        onlyFile: null,
      });
      return { ok: true, symbols, warnings };
    }
    if (op === "lookup") {
      validateScopeField(req.scope);
      validateFileField(req.file);
      const onlyFile = typeof req.file === "string" ? req.file : null;
      const { symbols, warnings } = collectSymbols({
        root,
        scope: req.scope ?? null,
        includeTests,
        includeMethods: true,
        onlyFile,
      });
      return { ok: true, symbols, warnings };
    }
    if (op === "trust") {
      validateScopeField(req.scope);
      return collectTrust({
        root,
        scope: req.scope ?? null,
        includeTests,
        extraFiles: validateExtraFiles(req.extra_files),
        scanVendor: Boolean(req.scan_vendor),
      });
    }
    if (op === "holes") {
      validateScopeField(req.scope);
      return collectHoles({
        root,
        scope: req.scope ?? null,
        includeTests,
        scanVendor: Boolean(req.scan_vendor),
      });
    }
    if (op === "check") {
      const packages = packagesField(req.packages);
      return {
        ...runCheck({
          root,
          offline: Boolean(req.offline),
          scopes: stringArrayField(req.scopes, "scopes"),
          packageOnly: Boolean(req.package_only),
          packages,
        }),
      };
    }
    if (op === "doctor") {
      const resolved = resolveTsconfigTargets({
        root,
        scopes: [],
        packageOnly: false,
        packages: [],
      });
      if (!resolved.ok) {
        return {
          ok: true,
          impact_ready: false,
          workspace_resolved: false,
          summary: `TypeScript workspace failed to resolve: ${resolved.message}`,
          hint: "Fix tsconfig.json / extends / project references so TypeScript can resolve the workspace.",
        };
      }
      return {
        ok: true,
        impact_ready: true,
        workspace_resolved: true,
        summary: `TypeScript workspace resolved cleanly (${resolved.selected_targets.length} tsconfig target(s)).`,
      };
    }
    if (op === "impact") {
      const target = parseImpactTarget(req.target);
      return {
        ...runImpact({
          root,
          target,
          strict_provenance: Boolean(req.strict_provenance),
        }),
      };
    }
    return { ok: false, message: `unsupported op: ${op}` };
  } catch (exc) {
    const message = exc instanceof Error ? exc.message : String(exc);
    return { ok: false, message };
  }
}

function main(): void {
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on("line", (line) => {
    const trimmed = line.trim();
    if (!trimmed) {
      return;
    }
    let resp: Record<string, unknown>;
    try {
      const req = JSON.parse(trimmed) as AdapterRequest;
      resp = handle(req);
    } catch (exc) {
      const message = exc instanceof Error ? exc.message : String(exc);
      resp = { ok: false, message };
    }
    process.stdout.write(`${JSON.stringify(resp)}\n`);
  });
}

function isExecutedAsCli(): boolean {
  const modulePath = fileURLToPath(import.meta.url);
  const entry = process.argv[1];
  if (!entry) {
    return false;
  }
  if (entry === modulePath) {
    return true;
  }
  try {
    return fs.realpathSync(entry) === fs.realpathSync(modulePath);
  } catch {
    return false;
  }
}

if (isExecutedAsCli()) {
  main();
}