#!/usr/bin/env node
import fs from "node:fs";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import { ADAPTER_VERSION, PROTOCOL, parseRelSegments } from "./fs.js";
import { collectHoles } from "./holes.js";
import { collectSymbols } from "./sigs.js";
import { collectTrust } from "./trust.js";

const HANDSHAKE = {
  ok: true,
  protocol: PROTOCOL,
  language: "typescript",
  version: ADAPTER_VERSION,
  detect_files: ["tsconfig.json"],
  detect_extensions: [".ts", ".tsx", ".mts", ".cts"],
  capabilities: ["sigs", "lookup", "trust", "holes"],
} as const;

export type AdapterRequest = {
  op?: string;
  root?: string;
  scope?: string | null;
  include_tests?: boolean;
  file?: string | null;
  extra_files?: unknown;
  scan_vendor?: boolean;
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
      const onlyFile =
        typeof req.file === "string" ? req.file : req.file === null ? null : null;
      if (onlyFile !== null) {
        validateFileField(onlyFile);
      }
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