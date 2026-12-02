#!/usr/bin/env node
import readline from "node:readline";
import { ADAPTER_VERSION, PROTOCOL, iterTsSources, parseRelSegments } from "./fs.js";
import { collectSymbols } from "./sigs.js";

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

function runWalk(req: AdapterRequest): {
  state: ReturnType<typeof iterTsSources>["state"];
  warnings: string[];
} {
  const root = typeof req.root === "string" ? req.root : ".";
  const includeTests = Boolean(req.include_tests);
  const scanVendor = Boolean(req.scan_vendor);
  const extraFiles = validateExtraFiles(req.extra_files);
  const onlyFile =
    typeof req.file === "string" ? req.file : req.file === null ? null : undefined;

  validateScopeField(req.scope);
  if (onlyFile !== undefined && onlyFile !== null) {
    validateFileField(onlyFile);
  }

  const { sources, state } = iterTsSources({
    root,
    scope: req.scope ?? null,
    includeTests,
    scanVendor,
    extraFiles,
    onlyFile: onlyFile ?? null,
  });

  for (const _ of sources) {
    /* drain */
  }

  return { state, warnings: [...state.warnings] };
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
      const { state, warnings } = runWalk(req);
      return {
        ok: true,
        findings: [],
        warnings,
        skipped_symlinks: state.skippedSymlinks,
        excluded_dirs_with_sources: state.excludedDirsWithSources,
        changed_unscanned_files: [],
      };
    }
    if (op === "holes") {
      validateScopeField(req.scope);
      const { warnings } = runWalk(req);
      return { ok: true, holes: [], warnings };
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

import { fileURLToPath } from "node:url";

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main();
}