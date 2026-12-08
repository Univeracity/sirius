#!/usr/bin/env node
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import {
  ensureTsDaemonRunning,
  isTsDaemonDisabledByEnv,
  queryDaemonImpact,
  queryDaemonLookupIfRunning,
  queryTsDaemonStatus,
  stopTsDaemon,
  type DaemonImpactTarget,
} from "./daemon-client.js";
import { ADAPTER_VERSION, PROTOCOL, parseRelSegments } from "./fs.js";

const HANDSHAKE = {
  ok: true,
  protocol: PROTOCOL,
  language: "typescript",
  version: ADAPTER_VERSION,
  detect_files: ["tsconfig.json"],
  detect_extensions: [".ts", ".tsx", ".mts", ".cts"],
  capabilities: ["sigs", "lookup", "trust", "holes", "check", "impact"],
  trust_files: ["package.json"],
} as const;

function parseImpactTargetFast(raw: unknown): DaemonImpactTarget {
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
  return {
    name: t.name,
    file: t.file.replace(/\\/g, "/"),
    line: Math.trunc(t.line),
    qualified_name:
      typeof t.qualified_name === "string" ? t.qualified_name : undefined,
    signature: typeof t.signature === "string" ? t.signature : undefined,
  };
}

function validateOptionalRel(val: unknown, label: string): string | null {
  if (val === null || val === undefined) {
    return null;
  }
  if (typeof val !== "string") {
    throw new Error(`${label} must be a string or null`);
  }
  parseRelSegments(val, label);
  return val;
}

function parsePositiveIntFlag(args: string[], flag: string): number | undefined {
  const idx = args.indexOf(flag);
  if (idx < 0 || idx + 1 >= args.length) {
    return undefined;
  }
  const n = Number(args[idx + 1]);
  return Number.isFinite(n) && n >= 1 ? Math.trunc(n) : undefined;
}

async function runCliFlagCommand(
  args: string[],
  binScriptPath: string,
): Promise<boolean> {
  if (args.includes("--daemon")) {
    const idleSecs = parsePositiveIntFlag(args, "--idle-secs");
    const maxWorkspaces = parsePositiveIntFlag(args, "--max-workspaces");
    const { runTsDaemonServer } = await import("./daemon.js");
    await runTsDaemonServer({ idleSecs, maxWorkspaces });
    return true;
  }
  if (args.includes("--daemon-status")) {
    const st = await queryTsDaemonStatus();
    process.stdout.write(`${JSON.stringify(st)}\n`);
    return true;
  }
  if (args.includes("--daemon-stop")) {
    const stopped = await stopTsDaemon();
    process.stdout.write(`${JSON.stringify({ ok: true, stopped })}\n`);
    return true;
  }
  if (args.includes("--daemon-start")) {
    const idleSecs = parsePositiveIntFlag(args, "--idle-secs");
    await ensureTsDaemonRunning(binScriptPath, undefined, idleSecs);
    const st = await queryTsDaemonStatus();
    process.stdout.write(`${JSON.stringify(st)}\n`);
    return true;
  }
  return false;
}

async function dispatchRequest(
  req: Record<string, unknown>,
  binScriptPath: string,
): Promise<Record<string, unknown>> {
  const op = req.op;
  if (op === "handshake") {
    return { ...HANDSHAKE };
  }
  if (!op || typeof op !== "string") {
    return { ok: false, message: "unsupported op: undefined" };
  }

  const root = typeof req.root === "string" ? req.root : ".";

  if (op === "impact" && !isTsDaemonDisabledByEnv()) {
    try {
      const target = parseImpactTargetFast(req.target);
      const daemonResp = await queryDaemonImpact(
        binScriptPath,
        root,
        target,
        Boolean(req.strict_provenance),
      );
      if (daemonResp !== null) {
        return daemonResp;
      }
    } catch (exc) {
      return { ok: false, message: exc instanceof Error ? exc.message : String(exc) };
    }
  }

  if (op === "lookup" && !isTsDaemonDisabledByEnv()) {
    try {
      const scope = validateOptionalRel(req.scope, "scope");
      const file = validateOptionalRel(req.file, "file");
      const daemonResp = await queryDaemonLookupIfRunning(
        root,
        scope,
        Boolean(req.include_tests),
        file,
      );
      if (daemonResp !== null) {
        return daemonResp;
      }
    } catch (exc) {
      return { ok: false, message: exc instanceof Error ? exc.message : String(exc) };
    }
  }

  const { handle } = await import("./cli.js");
  return handle(req);
}

function main(): void {
  const binScriptPath = fileURLToPath(import.meta.url);
  const cliArgs = process.argv.slice(2);
  if (
    cliArgs.some((a) =>
      ["--daemon", "--daemon-status", "--daemon-stop", "--daemon-start"].includes(
        a,
      ),
    )
  ) {
    void runCliFlagCommand(cliArgs, binScriptPath).catch((exc) => {
      const msg = exc instanceof Error ? exc.message : String(exc);
      process.stderr.write(`sirius-adapter-typescript daemon error: ${msg}\n`);
      process.exitCode = 1;
    });
    return;
  }

  const rl = readline.createInterface({
    input: process.stdin,
    crlfDelay: Infinity,
  });
  let pending = Promise.resolve();
  rl.on("line", (line) => {
    const trimmed = line.trim();
    if (!trimmed) {
      return;
    }
    pending = pending.then(async () => {
      let resp: Record<string, unknown>;
      try {
        const req = JSON.parse(trimmed) as Record<string, unknown>;
        resp = await dispatchRequest(req, binScriptPath);
      } catch (exc) {
        const message = exc instanceof Error ? exc.message : String(exc);
        resp = { ok: false, message };
      }
      process.stdout.write(`${JSON.stringify(resp)}\n`);
    });
  });
}

main();
