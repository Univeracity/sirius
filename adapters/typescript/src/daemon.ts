import fs from "node:fs";
import net from "node:net";
import path from "node:path";
import {
  DEFAULT_TS_DAEMON_IDLE_SECS,
  DEFAULT_TS_DAEMON_MAX_WORKSPACES,
  MAX_DAEMON_LINE_BYTES,
  captureRootIdentity,
  ensurePrivateSocketDir,
  ensureTsDaemonRunning,
  isTsDaemonDisabledByEnv,
  probeSocketListening,
  queryDaemonImpact,
  queryDaemonLookupIfRunning,
  queryTsDaemonStatus,
  resolveTsDaemonSocketPath,
  stopTsDaemon,
  tsDaemonBuildId,
  type DaemonRequest,
  type TsDaemonStatus,
} from "./daemon-client.js";
import {
  ImpactWorkspaceSession,
  runImpactWithSession,
} from "./impact.js";
import { ADAPTER_VERSION } from "./fs.js";
import { collectSymbols } from "./sigs.js";

export {
  DEFAULT_TS_DAEMON_IDLE_SECS,
  DEFAULT_TS_DAEMON_MAX_WORKSPACES,
  captureRootIdentity,
  ensureTsDaemonRunning,
  isTsDaemonDisabledByEnv,
  queryDaemonImpact,
  queryDaemonLookupIfRunning,
  queryTsDaemonStatus,
  resolveTsDaemonSocketPath,
  stopTsDaemon,
  tsDaemonBuildId,
  type TsDaemonStatus,
};

function verifyRootIdentity(
  rootAbs: string,
  expectedDev: number | undefined,
  expectedIno: number | undefined,
): string | null {
  if (!path.isAbsolute(rootAbs)) {
    return `workspace root must be absolute: ${rootAbs}`;
  }
  const actual = captureRootIdentity(rootAbs);
  if ("error" in actual) {
    return actual.error;
  }
  if (
    typeof expectedDev === "number" &&
    typeof expectedIno === "number" &&
    (actual.dev !== expectedDev || actual.ino !== expectedIno)
  ) {
    return `workspace root ${rootAbs} identity changed (expected dev=${expectedDev} ino=${expectedIno}, got dev=${actual.dev} ino=${actual.ino})`;
  }
  return null;
}

export interface RunDaemonOptions {
  socketPath?: string;
  idleSecs?: number;
  maxWorkspaces?: number;
}

export async function runTsDaemonServer(
  opts: RunDaemonOptions = {},
): Promise<void> {
  const sockPath = opts.socketPath ?? resolveTsDaemonSocketPath();
  const idleSecs = Math.max(
    5,
    opts.idleSecs ??
      Number(
        process.env.SIRIUS_TS_DAEMON_IDLE_SECS || DEFAULT_TS_DAEMON_IDLE_SECS,
      ),
  );
  const maxWorkspaces = Math.max(
    1,
    opts.maxWorkspaces ??
      Number(
        process.env.SIRIUS_TS_DAEMON_MAX_WORKSPACES ||
          DEFAULT_TS_DAEMON_MAX_WORKSPACES,
      ),
  );

  const dirErr = ensurePrivateSocketDir(sockPath);
  if (dirErr) {
    throw new Error(dirErr);
  }

  if (fs.existsSync(sockPath)) {
    // Another daemon is listening (possibly busy with a long query): leave it alone.
    if ((await probeSocketListening(sockPath)) === "listening") {
      return;
    }
    const lstat = fs.lstatSync(sockPath);
    if (!lstat.isSocket()) {
      throw new Error(`refusing to overwrite non-socket path: ${sockPath}`);
    }
    fs.unlinkSync(sockPath);
  }

  const buildId = tsDaemonBuildId();
  // Inode of the socket this daemon created; it never unlinks a socket it does not own.
  let ownSocketIno: bigint | null = null;
  const ownsSocket = (): boolean => {
    if (ownSocketIno === null) {
      return false;
    }
    try {
      const st = fs.lstatSync(sockPath, { bigint: true });
      return st.isSocket() && st.ino === ownSocketIno;
    } catch {
      return false;
    }
  };

  const sessions = new Map<string, ImpactWorkspaceSession>();

  const evictWorkspace = (rootAbs: string): void => {
    const existing = sessions.get(rootAbs);
    if (existing) {
      existing.dispose();
      sessions.delete(rootAbs);
    }
  };

  const getOrCreateSession = (rootAbs: string): ImpactWorkspaceSession => {
    const existing = sessions.get(rootAbs);
    if (existing) {
      sessions.delete(rootAbs);
      sessions.set(rootAbs, existing);
      return existing;
    }
    while (sessions.size >= maxWorkspaces) {
      const oldestKey = sessions.keys().next().value;
      if (oldestKey !== undefined) {
        evictWorkspace(oldestKey);
      } else {
        break;
      }
    }
    const created = new ImpactWorkspaceSession(rootAbs);
    sessions.set(rootAbs, created);
    return created;
  };

  let shuttingDown = false;
  let idleTimer: NodeJS.Timeout | null = null;
  let ownershipTimer: NodeJS.Timeout | null = null;
  let server: net.Server;

  const cleanupAndExit = (): void => {
    if (shuttingDown) {
      return;
    }
    shuttingDown = true;
    if (idleTimer) {
      clearTimeout(idleTimer);
      idleTimer = null;
    }
    if (ownershipTimer) {
      clearInterval(ownershipTimer);
      ownershipTimer = null;
    }
    for (const sess of sessions.values()) {
      sess.dispose();
    }
    sessions.clear();
    const removeSocket = ownsSocket();
    server.close(() => {
      try {
        if (removeSocket && ownsSocket()) {
          fs.unlinkSync(sockPath);
        }
      } catch {
        // ignore
      }
    });
  };

  const resetIdleTimer = (): void => {
    if (idleTimer) {
      clearTimeout(idleTimer);
    }
    idleTimer = setTimeout(() => {
      cleanupAndExit();
    }, idleSecs * 1000);
  };

  const handleRequest = (
    req: DaemonRequest,
  ): { resp: Record<string, unknown>; stopAfter?: boolean } => {
    resetIdleTimer();
    if (req.op === "status") {
      return {
        resp: {
          ok: true,
          running: true,
          pid: process.pid,
          socket: sockPath,
          max_workspaces: maxWorkspaces,
          active_workspaces: [...sessions.keys()],
          version: ADAPTER_VERSION,
          build_id: buildId,
        },
      };
    }
    if (req.op === "stop") {
      return {
        resp: { ok: true, stopped: true },
        stopAfter: true,
      };
    }
    if (
      (req.op === "lookup" || req.op === "impact" || req.op === "prewarm") &&
      typeof req.build_id === "string" &&
      req.build_id !== buildId
    ) {
      return {
        resp: {
          ok: false,
          daemon_build_mismatch: true,
          message: `TS daemon build ${buildId} does not match client build ${req.build_id}`,
        },
      };
    }
    if (req.op === "lookup") {
      if (typeof req.root !== "string" || !req.root) {
        return { resp: { ok: false, message: "missing workspace root" } };
      }
      const idErr = verifyRootIdentity(
        req.root,
        req.expected_dev,
        req.expected_ino,
      );
      if (idErr) {
        evictWorkspace(req.root);
        return { resp: { ok: false, message: idErr } };
      }
      const { symbols, warnings } = collectSymbols({
        root: req.root,
        scope: req.scope ?? null,
        includeTests: Boolean(req.include_tests),
        includeMethods: true,
        onlyFile: req.file ?? null,
      });
      return { resp: { ok: true, symbols, warnings } };
    }
    if (req.op === "prewarm" || req.op === "impact") {
      if (typeof req.root !== "string" || !req.root) {
        return {
          resp: {
            ok: false,
            message: "workspace_unresolved: missing workspace root",
          },
        };
      }
      const idErr = verifyRootIdentity(
        req.root,
        req.expected_dev,
        req.expected_ino,
      );
      if (idErr) {
        evictWorkspace(req.root);
        return {
          resp: { ok: false, message: `workspace_unresolved: ${idErr}` },
        };
      }
      const session = getOrCreateSession(req.root);
      if (req.op === "prewarm") {
        const t0 = Date.now();
        const readyErr = session.ensureReady();
        if (readyErr) {
          evictWorkspace(req.root);
          return {
            resp: { ok: false, message: `workspace_unresolved: ${readyErr}` },
          };
        }
        return {
          resp: {
            ok: true,
            root: req.root,
            targets: session.selectedTargets.length,
            warm_ms: Date.now() - t0,
          },
        };
      }
      if (!req.target) {
        return {
          resp: { ok: false, message: "target is required for impact" },
        };
      }
      const result = runImpactWithSession(session, req.target);
      return { resp: { ...result } };
    }
    return {
      resp: {
        ok: false,
        message: `unsupported daemon op: ${String((req as { op?: unknown }).op)}`,
      },
    };
  };

  server = net.createServer((conn) => {
    let buf = "";
    // A client that timed out may close before its reply is written; never crash on it.
    conn.on("error", () => {});
    conn.on("data", (chunk: Buffer) => {
      buf += chunk.toString("utf8");
      if (Buffer.byteLength(buf, "utf8") > MAX_DAEMON_LINE_BYTES) {
        conn.end(
          `${JSON.stringify({ ok: false, message: "request too large" })}\n`,
        );
        return;
      }
      let nl = buf.indexOf("\n");
      while (nl >= 0) {
        const line = buf.slice(0, nl).trim();
        buf = buf.slice(nl + 1);
        if (line) {
          let result: { resp: Record<string, unknown>; stopAfter?: boolean };
          try {
            const req = JSON.parse(line) as DaemonRequest;
            result = handleRequest(req);
          } catch (exc) {
            result = {
              resp: {
                ok: false,
                message: exc instanceof Error ? exc.message : String(exc),
              },
            };
          }
          if (conn.destroyed || !conn.writable) {
            if (result.stopAfter) {
              cleanupAndExit();
            }
            nl = buf.indexOf("\n");
            continue;
          }
          conn.write(`${JSON.stringify(result.resp)}\n`, "utf8", () => {
            if (result.stopAfter) {
              conn.end();
              cleanupAndExit();
            }
          });
        }
        nl = buf.indexOf("\n");
      }
    });
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(sockPath, () => {
      server.removeListener("error", reject);
      try {
        fs.chmodSync(sockPath, 0o600);
      } catch {
        // ignore
      }
      try {
        ownSocketIno = fs.lstatSync(sockPath, { bigint: true }).ino;
      } catch (exc) {
        server.close();
        reject(exc);
        return;
      }
      resolve();
    });
  });

  resetIdleTimer();
  // If the socket path was removed or taken over, nobody can reach this daemon: exit.
  ownershipTimer = setInterval(() => {
    if (!ownsSocket()) {
      cleanupAndExit();
    }
  }, 5000);
  ownershipTimer.unref();

  const onSig = (): void => {
    cleanupAndExit();
  };
  process.on("SIGTERM", onSig);
  process.on("SIGINT", onSig);

  await new Promise<void>((resolve) => {
    server.once("close", () => {
      process.removeListener("SIGTERM", onSig);
      process.removeListener("SIGINT", onSig);
      resolve();
    });
  });
}
