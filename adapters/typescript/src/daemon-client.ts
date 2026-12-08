import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { ADAPTER_VERSION } from "./fs.js";

export const DEFAULT_TS_DAEMON_IDLE_SECS = 300;
export const DEFAULT_TS_DAEMON_MAX_WORKSPACES = 2;
export const MAX_DAEMON_LINE_BYTES = 16 * 1024 * 1024;

export interface TsDaemonStatus {
  ok: true;
  running: boolean;
  pid: number | null;
  socket: string;
  max_workspaces: number;
  active_workspaces: string[];
  version?: string;
  build_id?: string;
  connection_error?: string;
}

export interface DaemonImpactTarget {
  name: string;
  file: string;
  line: number;
  qualified_name?: string;
  signature?: string;
}

export interface DaemonRequest {
  op: "status" | "stop" | "prewarm" | "impact" | "lookup";
  root?: string;
  expected_dev?: number;
  expected_ino?: number;
  target?: DaemonImpactTarget;
  strict_provenance?: boolean;
  scope?: string | null;
  include_tests?: boolean;
  file?: string | null;
  build_id?: string;
}

export interface RootIdentity {
  rootAbs: string;
  dev: number;
  ino: number;
}

export function isTsDaemonDisabledByEnv(): boolean {
  if (process.platform === "win32") {
    return true;
  }
  const noDaemon = (process.env.SIRIUS_NO_DAEMON ?? "").trim().toLowerCase();
  if (noDaemon === "1" || noDaemon === "true" || noDaemon === "yes") {
    return true;
  }
  const tsDaemon = (process.env.SIRIUS_TS_DAEMON ?? "").trim().toLowerCase();
  if (tsDaemon === "0" || tsDaemon === "false" || tsDaemon === "no") {
    return true;
  }
  return false;
}

let cachedBuildId: string | null = null;

/**
 * Identify the adapter code a daemon runs: a hash of the compiled modules beside this
 * file. A daemon whose build differs from the client's (after an upgrade or rebuild)
 * is replaced instead of answering with old code.
 */
export function tsDaemonBuildId(): string {
  if (cachedBuildId !== null) {
    return cachedBuildId;
  }
  const hash = createHash("sha256");
  hash.update(ADAPTER_VERSION);
  try {
    const dir = path.dirname(fileURLToPath(import.meta.url));
    for (const name of fs.readdirSync(dir).filter((n) => n.endsWith(".js")).sort()) {
      hash.update(`\0${name}\0`);
      hash.update(fs.readFileSync(path.join(dir, name)));
    }
  } catch {
    // Fall back to the version alone.
  }
  cachedBuildId = hash.digest("hex").slice(0, 16);
  return cachedBuildId;
}

/**
 * Whether some process is accepting connections on the socket. A daemon busy with a
 * long query cannot answer `status` quickly but is still listening; it must not be
 * treated as dead.
 */
export function probeSocketListening(
  sockPath: string,
  timeoutMs = 1000,
): Promise<"listening" | "absent"> {
  return new Promise((resolve) => {
    const socket = net.createConnection({ path: sockPath });
    let done = false;
    const finish = (val: "listening" | "absent"): void => {
      if (done) {
        return;
      }
      done = true;
      clearTimeout(timer);
      socket.destroy();
      resolve(val);
    };
    const timer = setTimeout(() => finish("listening"), timeoutMs);
    timer.unref();
    socket.on("connect", () => finish("listening"));
    socket.on("error", (err: NodeJS.ErrnoException) => {
      finish(
        err.code === "ECONNREFUSED" || err.code === "ENOENT" ? "absent" : "listening",
      );
    });
  });
}

/** Wall-clock budget for one daemon `impact` call, kept under Sirius's adapter timeout. */
export function daemonImpactTimeoutMs(): number {
  const raw = Number((process.env.SIRIUS_SUBPROCESS_TIMEOUT_SECS ?? "").trim());
  const secs = Number.isFinite(raw) && raw > 0 ? Math.min(300, Math.max(5, raw)) : 60;
  return Math.max(3, secs - 5) * 1000;
}

export class DaemonTimeoutError extends Error {}

export function resolveTsDaemonSocketPath(): string {
  const override = process.env.SIRIUS_TS_DAEMON_SOCKET?.trim();
  if (override) {
    return path.resolve(override);
  }
  const uid = typeof process.getuid === "function" ? process.getuid() : 0;
  const runtimeDir = process.env.XDG_RUNTIME_DIR?.trim();
  const base =
    runtimeDir && path.isAbsolute(runtimeDir) ? runtimeDir : os.tmpdir();
  return path.join(base, `sirius-ts-${uid}`, "ts-daemon.sock");
}

export function ensurePrivateSocketDir(sockPath: string): string | null {
  const dir = path.dirname(sockPath);
  try {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    const st = fs.lstatSync(dir);
    if (st.isSymbolicLink() || !st.isDirectory()) {
      return `unsafe socket directory (not a real directory): ${dir}`;
    }
    if (typeof process.getuid === "function" && st.uid !== process.getuid()) {
      return `unsafe socket directory owner: ${dir}`;
    }
    if ((st.mode & 0o077) !== 0) {
      fs.chmodSync(dir, 0o700);
      const st2 = fs.lstatSync(dir);
      if ((st2.mode & 0o077) !== 0) {
        return `unsafe socket directory permissions: ${dir}`;
      }
    }
    return null;
  } catch (exc) {
    return exc instanceof Error ? exc.message : String(exc);
  }
}

export function captureRootIdentity(
  root: string,
): RootIdentity | { error: string } {
  const rootAbs = path.resolve(root);
  try {
    const st = fs.lstatSync(rootAbs);
    if (st.isSymbolicLink() || !st.isDirectory()) {
      return { error: `workspace root is not a real directory: ${rootAbs}` };
    }
    return {
      rootAbs,
      dev: Number(st.dev),
      ino: Number(st.ino),
    };
  } catch (exc) {
    return {
      error: `cannot stat workspace root ${rootAbs}: ${exc instanceof Error ? exc.message : String(exc)}`,
    };
  }
}

export function sendSocketRequest<T>(
  sockPath: string,
  req: DaemonRequest,
  timeoutMs: number,
): Promise<T> {
  return new Promise((resolve, reject) => {
    const socket = net.createConnection({ path: sockPath });
    let settled = false;
    let buf = "";

    const finish = (err: Error | null, val?: T): void => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timer);
      socket.destroy();
      if (err) {
        reject(err);
      } else {
        resolve(val as T);
      }
    };

    const timer = setTimeout(() => {
      finish(new DaemonTimeoutError(`TS daemon request timed out after ${timeoutMs}ms`));
    }, timeoutMs);
    timer.unref();

    socket.on("connect", () => {
      socket.write(`${JSON.stringify(req)}\n`, "utf8");
    });

    socket.on("data", (chunk: Buffer) => {
      buf += chunk.toString("utf8");
      if (Buffer.byteLength(buf, "utf8") > MAX_DAEMON_LINE_BYTES) {
        finish(new Error("TS daemon response exceeded size limit"));
        return;
      }
      const nl = buf.indexOf("\n");
      if (nl >= 0) {
        const line = buf.slice(0, nl).trim();
        try {
          finish(null, JSON.parse(line) as T);
        } catch (exc) {
          finish(
            new Error(
              `invalid JSON from TS daemon: ${exc instanceof Error ? exc.message : String(exc)}`,
            ),
          );
        }
      }
    });

    socket.on("error", (err) => {
      finish(err);
    });

    socket.on("end", () => {
      if (!settled) {
        const line = buf.trim();
        if (line) {
          try {
            finish(null, JSON.parse(line) as T);
            return;
          } catch {
            // fall through
          }
        }
        finish(new Error("TS daemon closed connection without response"));
      }
    });
  });
}

export async function queryTsDaemonStatus(
  sockPath: string = resolveTsDaemonSocketPath(),
): Promise<TsDaemonStatus> {
  if (!fs.existsSync(sockPath)) {
    return {
      ok: true,
      running: false,
      pid: null,
      socket: sockPath,
      max_workspaces: DEFAULT_TS_DAEMON_MAX_WORKSPACES,
      active_workspaces: [],
    };
  }
  try {
    const resp = await sendSocketRequest<TsDaemonStatus>(
      sockPath,
      { op: "status" },
      2000,
    );
    return {
      ok: true,
      running: Boolean(resp.running),
      pid: typeof resp.pid === "number" ? resp.pid : null,
      socket: resp.socket || sockPath,
      max_workspaces:
        typeof resp.max_workspaces === "number"
          ? resp.max_workspaces
          : DEFAULT_TS_DAEMON_MAX_WORKSPACES,
      active_workspaces: Array.isArray(resp.active_workspaces)
        ? resp.active_workspaces
        : [],
      ...(typeof resp.version === "string" ? { version: resp.version } : {}),
      ...(typeof resp.build_id === "string" ? { build_id: resp.build_id } : {}),
    };
  } catch (exc) {
    return {
      ok: true,
      running: false,
      pid: null,
      socket: sockPath,
      max_workspaces: DEFAULT_TS_DAEMON_MAX_WORKSPACES,
      active_workspaces: [],
      connection_error: exc instanceof Error ? exc.message : String(exc),
    };
  }
}

export async function stopTsDaemon(
  sockPath: string = resolveTsDaemonSocketPath(),
): Promise<boolean> {
  if (!fs.existsSync(sockPath)) {
    return false;
  }
  try {
    const resp = await sendSocketRequest<{ ok?: boolean; stopped?: boolean }>(
      sockPath,
      { op: "stop" },
      3000,
    );
    return Boolean(resp.ok && resp.stopped);
  } catch {
    try {
      const st = fs.lstatSync(sockPath);
      if (st.isSocket()) {
        fs.unlinkSync(sockPath);
      }
    } catch {
      // ignore
    }
    return false;
  }
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitUntilNotListening(sockPath: string, ms: number): Promise<boolean> {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (!fs.existsSync(sockPath) || (await probeSocketListening(sockPath)) === "absent") {
      return true;
    }
    await sleep(50);
  }
  return false;
}

/**
 * Make sure a daemon running this build is listening. Returns false (so the caller
 * runs cold) when the existing daemon is busy, or could not be replaced or started.
 */
export async function ensureTsDaemonRunning(
  binScriptPath: string,
  sockPath: string = resolveTsDaemonSocketPath(),
  idleSecs: number = DEFAULT_TS_DAEMON_IDLE_SECS,
): Promise<boolean> {
  const dirErr = ensurePrivateSocketDir(sockPath);
  if (dirErr) {
    return false;
  }
  const existing = await queryTsDaemonStatus(sockPath);
  if (existing.running) {
    if (existing.build_id === tsDaemonBuildId()) {
      return true;
    }
    // A daemon from another build (older install or rebuild): ask it to stop.
    try {
      await sendSocketRequest(sockPath, { op: "stop" }, 2000);
    } catch {
      // It may be busy; checked below.
    }
    if (!(await waitUntilNotListening(sockPath, 3000))) {
      return false;
    }
  } else if (
    fs.existsSync(sockPath) &&
    (await probeSocketListening(sockPath)) === "listening"
  ) {
    // Busy with another request; never start a second daemon over its socket.
    return false;
  }

  const child = spawn(
    process.execPath,
    [binScriptPath, "--daemon", "--idle-secs", String(idleSecs)],
    {
      detached: true,
      stdio: "ignore",
      env: {
        ...process.env,
        SIRIUS_TS_DAEMON_SOCKET: sockPath,
      },
    },
  );
  child.unref();

  const deadline = Date.now() + 4000;
  while (Date.now() < deadline) {
    await sleep(30);
    const st = await queryTsDaemonStatus(sockPath);
    if (st.running) {
      return st.build_id === tsDaemonBuildId();
    }
  }
  return false;
}

/**
 * Run `impact` on the warm daemon. Returns null when the daemon is unavailable, so
 * the caller runs cold. A daemon that accepted the query but ran out of time returns
 * a failure instead: a cold rerun would not finish inside Sirius's adapter timeout.
 */
export async function queryDaemonImpact(
  binScriptPath: string,
  root: string,
  target: DaemonImpactTarget,
  strictProvenance: boolean,
  timeoutMs: number = daemonImpactTimeoutMs(),
): Promise<Record<string, unknown> | null> {
  if (isTsDaemonDisabledByEnv()) {
    return null;
  }
  const identity = captureRootIdentity(root);
  if ("error" in identity) {
    return null;
  }
  const sockPath = resolveTsDaemonSocketPath();
  const ready = await ensureTsDaemonRunning(binScriptPath, sockPath);
  if (!ready) {
    return null;
  }
  try {
    const resp = await sendSocketRequest<Record<string, unknown>>(
      sockPath,
      {
        op: "impact",
        root: identity.rootAbs,
        expected_dev: identity.dev,
        expected_ino: identity.ino,
        target,
        strict_provenance: strictProvenance,
        build_id: tsDaemonBuildId(),
      },
      timeoutMs,
    );
    return resp.daemon_build_mismatch ? null : resp;
  } catch (exc) {
    if (exc instanceof DaemonTimeoutError) {
      return {
        ok: false,
        message: `TypeScript daemon impact did not finish within ${Math.round(timeoutMs / 1000)}s; rerun with --no-daemon or raise SIRIUS_SUBPROCESS_TIMEOUT_SECS`,
      };
    }
    return null;
  }
}

/**
 * Route `lookup` through an already-running warm TS daemon (without auto-spawning one)
 * so warm `sirius impact` avoids loading the 10 MB TypeScript compiler in the lookup subprocess.
 */
export async function queryDaemonLookupIfRunning(
  root: string,
  scope: string | null,
  includeTests: boolean,
  file: string | null,
  timeoutMs: number = 20_000,
): Promise<Record<string, unknown> | null> {
  if (isTsDaemonDisabledByEnv()) {
    return null;
  }
  const sockPath = resolveTsDaemonSocketPath();
  if (!fs.existsSync(sockPath)) {
    return null;
  }
  const identity = captureRootIdentity(root);
  if ("error" in identity) {
    return null;
  }
  try {
    const resp = await sendSocketRequest<Record<string, unknown>>(
      sockPath,
      {
        op: "lookup",
        root: identity.rootAbs,
        expected_dev: identity.dev,
        expected_ino: identity.ino,
        scope,
        include_tests: includeTests,
        file,
        build_id: tsDaemonBuildId(),
      },
      timeoutMs,
    );
    return resp.daemon_build_mismatch ? null : resp;
  } catch {
    return null;
  }
}
