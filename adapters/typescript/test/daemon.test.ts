import test from "node:test";
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  queryTsDaemonStatus,
  stopTsDaemon,
  tsDaemonBuildId,
} from "../dist/daemon.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CLI_PATH = path.resolve(__dirname, "..", "dist", "bin.js");

function mkWorkspace(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "sirius-ts-daemon-ws-"));
}

function mkSockPath(): { dir: string; sock: string } {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "sirius-ts-sock-"));
  fs.chmodSync(dir, 0o700);
  return { dir, sock: path.join(dir, "ts-daemon.sock") };
}

function write(dir: string, rel: string, content: string): void {
  const full = path.join(dir, rel);
  fs.mkdirSync(path.dirname(full), { recursive: true });
  fs.writeFileSync(full, content, "utf8");
}

function runCliRequest(
  req: Record<string, unknown>,
  env: Record<string, string>,
  cwd?: string,
): Record<string, unknown> {
  const proc = spawnSync(process.execPath, [CLI_PATH], {
    input: `${JSON.stringify(req)}\n`,
    encoding: "utf8",
    cwd,
    env: { ...process.env, ...env },
    timeout: 30_000,
  });
  assert.equal(
    proc.status,
    0,
    `cli exited ${proc.status}: stderr=${proc.stderr} stdout=${proc.stdout}`,
  );
  const line = proc.stdout
    .split(/\r?\n/)
    .find((l) => l.trim().length > 0);
  assert.ok(line, `expected JSON line on stdout, got: ${proc.stdout}`);
  return JSON.parse(line) as Record<string, unknown>;
}

test("warm TS daemon auto-spawns, reflects edits & new files, fails closed on broken tsconfig, and stops cleanly", async () => {
  if (process.platform === "win32") {
    return;
  }
  const ws = mkWorkspace();
  const { dir: sockDir, sock } = mkSockPath();
  const env = {
    SIRIUS_TS_DAEMON_SOCKET: sock,
    SIRIUS_NO_DAEMON: "0",
    SIRIUS_TS_DAEMON: "1",
  };

  try {
    write(
      ws,
      "tsconfig.json",
      JSON.stringify({
        compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler" },
        include: ["src"],
      }),
    );
    write(ws, "src/lib.ts", "export function greet(name: string): string {\n  return `hi ${name}`;\n}\n");
    write(ws, "src/app.ts", 'import { greet } from "./lib";\nexport const a = greet("world");\n');

    // 1. SIRIUS_NO_DAEMON=1 runs cold and never spawns a daemon.
    const coldResp = runCliRequest(
      {
        op: "impact",
        root: ".",
        target: { name: "greet", file: "src/lib.ts", line: 1 },
        strict_provenance: true,
      },
      { SIRIUS_TS_DAEMON_SOCKET: sock, SIRIUS_NO_DAEMON: "1" },
      ws,
    );
    assert.equal(coldResp.ok, true);
    assert.equal((coldResp.references as unknown[]).length, 1);
    const stBefore = await queryTsDaemonStatus(sock);
    assert.equal(stBefore.running, false);

    // 2. Warm call auto-spawns daemon and returns exact caller.
    const warm1 = runCliRequest(
      {
        op: "impact",
        root: ".",
        target: { name: "greet", file: "src/lib.ts", line: 1 },
        strict_provenance: true,
      },
      env,
      ws,
    );
    assert.equal(warm1.ok, true);
    assert.equal(warm1.provenance, "compiler_verified");
    assert.equal((warm1.references as unknown[]).length, 1);

    const stActive = await queryTsDaemonStatus(sock);
    assert.equal(stActive.running, true);
    assert.ok(stActive.active_workspaces.includes(fs.realpathSync(ws)) || stActive.active_workspaces.includes(ws));

    // 3. In-place edit adds a second call site — warm daemon sees it immediately.
    write(
      ws,
      "src/app.ts",
      'import { greet } from "./lib";\nexport const a = greet("world");\nexport const b = greet("again");\n',
    );
    const warm2 = runCliRequest(
      {
        op: "impact",
        root: ".",
        target: { name: "greet", file: "src/lib.ts", line: 1 },
        strict_provenance: true,
      },
      env,
      ws,
    );
    assert.equal(warm2.ok, true);
    assert.equal((warm2.references as unknown[]).length, 2);

    // 4. Adding a brand-new TS file calling greet — warm daemon sees it immediately.
    write(
      ws,
      "src/extra.ts",
      'import { greet } from "./lib";\nexport const c = greet("newfile");\n',
    );
    const warm3 = runCliRequest(
      {
        op: "impact",
        root: ".",
        target: { name: "greet", file: "src/lib.ts", line: 1 },
        strict_provenance: true,
      },
      env,
      ws,
    );
    assert.equal(warm3.ok, true);
    assert.equal((warm3.references as unknown[]).length, 3);

    // 5. Corrupting tsconfig.json fails closed immediately with workspace_unresolved.
    write(ws, "tsconfig.json", "{ broken json !!!");
    const broken = runCliRequest(
      {
        op: "impact",
        root: ".",
        target: { name: "greet", file: "src/lib.ts", line: 1 },
        strict_provenance: true,
      },
      env,
      ws,
    );
    assert.equal(broken.ok, false);
    assert.match(String(broken.message), /^workspace_unresolved:/);

    // 6. Stop daemon cleanly via CLI flag.
    const stopProc = spawnSync(process.execPath, [CLI_PATH, "--daemon-stop"], {
      encoding: "utf8",
      env,
      timeout: 10_000,
    });
    assert.equal(stopProc.status, 0);
    const stopJson = JSON.parse(stopProc.stdout.trim()) as { ok: boolean; stopped: boolean };
    assert.equal(stopJson.ok, true);
    assert.equal(stopJson.stopped, true);
    const stAfter = await queryTsDaemonStatus(sock);
    assert.equal(stAfter.running, false);
  } finally {
    await stopTsDaemon(sock);
    fs.rmSync(ws, { recursive: true, force: true });
    fs.rmSync(sockDir, { recursive: true, force: true });
  }
});

test("warm TS daemon enforces LRU max_workspaces eviction", async () => {
  if (process.platform === "win32") {
    return;
  }
  const wsA = mkWorkspace();
  const wsB = mkWorkspace();
  const { dir: sockDir, sock } = mkSockPath();
  const env = {
    SIRIUS_TS_DAEMON_SOCKET: sock,
    SIRIUS_TS_DAEMON_MAX_WORKSPACES: "1",
    SIRIUS_NO_DAEMON: "0",
  };
  try {
    for (const ws of [wsA, wsB]) {
      write(
        ws,
        "tsconfig.json",
        JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }),
      );
      write(ws, "src/lib.ts", "export function ping(): number { return 1; }\n");
      write(ws, "src/use.ts", 'import { ping } from "./lib";\nexport const x = ping();\n');
    }
    const rA = runCliRequest(
      { op: "impact", root: wsA, target: { name: "ping", file: "src/lib.ts", line: 1 }, strict_provenance: true },
      env,
    );
    assert.equal(rA.ok, true);
    const rB = runCliRequest(
      { op: "impact", root: wsB, target: { name: "ping", file: "src/lib.ts", line: 1 }, strict_provenance: true },
      env,
    );
    assert.equal(rB.ok, true);
    const st = await queryTsDaemonStatus(sock);
    assert.equal(st.running, true);
    assert.equal(st.max_workspaces, 1);
    assert.equal(st.active_workspaces.length, 1);
    assert.equal(st.active_workspaces[0], path.resolve(wsB));
  } finally {
    await stopTsDaemon(sock);
    fs.rmSync(wsA, { recursive: true, force: true });
    fs.rmSync(wsB, { recursive: true, force: true });
    fs.rmSync(sockDir, { recursive: true, force: true });
  }
});

function runCliRequestAsync(
  req: Record<string, unknown>,
  env: Record<string, string>,
): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [CLI_PATH], {
      env: { ...process.env, ...env },
      stdio: ["pipe", "pipe", "pipe"],
    });
    let out = "";
    child.stdout.on("data", (c: Buffer) => {
      out += c.toString("utf8");
    });
    child.on("error", reject);
    child.on("close", () => {
      const line = out.split(/\r?\n/).find((l) => l.trim().length > 0);
      if (!line) {
        reject(new Error(`no response from cli: ${out}`));
        return;
      }
      resolve(JSON.parse(line) as Record<string, unknown>);
    });
    child.stdin.end(`${JSON.stringify(req)}\n`);
  });
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

function writePingWorkspace(ws: string): void {
  write(ws, "tsconfig.json", JSON.stringify({ compilerOptions: { strict: true }, include: ["src"] }));
  write(ws, "src/a/lib.ts", "export function ping(): number { return 1; }\n");
}

test("warm TS daemon sees a new file in a new directory", async () => {
  if (process.platform === "win32") {
    return;
  }
  const ws = mkWorkspace();
  const { dir: sockDir, sock } = mkSockPath();
  const env = { SIRIUS_TS_DAEMON_SOCKET: sock, SIRIUS_NO_DAEMON: "0" };
  const req = { op: "impact", root: ws, target: { name: "ping", file: "src/a/lib.ts", line: 1 } };
  try {
    writePingWorkspace(ws);
    const first = runCliRequest(req, env);
    assert.equal(first.ok, true);
    assert.deepEqual(first.references, []);
    assert.equal((await queryTsDaemonStatus(sock)).running, true);

    write(ws, "src/b/use.ts", 'import { ping } from "../a/lib";\nexport const x = ping();\n');
    const second = runCliRequest(req, env);
    assert.equal(second.ok, true);
    assert.deepEqual(
      (second.references as Array<{ file: string; line: number }>).map((r) => `${r.file}:${r.line}`),
      ["src/b/use.ts:2"],
    );
  } finally {
    await stopTsDaemon(sock);
    fs.rmSync(ws, { recursive: true, force: true });
    fs.rmSync(sockDir, { recursive: true, force: true });
  }
});

test("a busy TS daemon keeps its socket: clients run cold instead of starting a second daemon", async () => {
  if (process.platform === "win32") {
    return;
  }
  const ws = mkWorkspace();
  const { dir: sockDir, sock } = mkSockPath();
  const env = { SIRIUS_TS_DAEMON_SOCKET: sock, SIRIUS_NO_DAEMON: "0" };
  writePingWorkspace(ws);
  write(ws, "src/use.ts", 'import { ping } from "./a/lib";\nexport const x = ping();\n');
  const daemon = spawn(process.execPath, [CLI_PATH, "--daemon", "--idle-secs", "60"], {
    env: { ...process.env, ...env },
    stdio: "ignore",
  });
  try {
    for (let i = 0; i < 100 && !(await queryTsDaemonStatus(sock)).running; i++) {
      await sleepMs(30);
    }
    const sockIno = fs.lstatSync(sock).ino;
    daemon.kill("SIGSTOP"); // stands in for a long-running query

    const resp = runCliRequest(
      { op: "impact", root: ws, target: { name: "ping", file: "src/a/lib.ts", line: 1 } },
      env,
    );
    assert.equal(resp.ok, true, JSON.stringify(resp));
    assert.equal((resp.references as unknown[]).length, 1);
    assert.equal(fs.lstatSync(sock).ino, sockIno, "socket must not be replaced");

    daemon.kill("SIGCONT");
    const st = await queryTsDaemonStatus(sock);
    assert.equal(st.running, true);
    assert.equal(st.pid, daemon.pid);
  } finally {
    daemon.kill("SIGCONT");
    await stopTsDaemon(sock);
    fs.rmSync(ws, { recursive: true, force: true });
    fs.rmSync(sockDir, { recursive: true, force: true });
  }
});

test("a TS daemon from another build is replaced", async () => {
  if (process.platform === "win32") {
    return;
  }
  const ws = mkWorkspace();
  const { dir: sockDir, sock } = mkSockPath();
  const env = { SIRIUS_TS_DAEMON_SOCKET: sock, SIRIUS_NO_DAEMON: "0" };
  writePingWorkspace(ws);
  let stopped = false;
  const stale = net.createServer((conn) => {
    conn.on("error", () => {});
    conn.on("data", (chunk: Buffer) => {
      const req = JSON.parse(chunk.toString("utf8").trim()) as { op: string };
      if (req.op === "status") {
        conn.end(`${JSON.stringify({ ok: true, running: true, pid: 1, socket: sock, max_workspaces: 2, active_workspaces: [], build_id: "stale" })}\n`);
      } else if (req.op === "stop") {
        stopped = true;
        conn.end(`${JSON.stringify({ ok: true, stopped: true })}\n`);
        fs.unlinkSync(sock);
        stale.close();
      } else {
        conn.end(`${JSON.stringify({ ok: true, provenance: "compiler_verified", references: [{ file: "stale" }] })}\n`);
      }
    });
  });
  await new Promise<void>((r) => stale.listen(sock, r));
  try {
    const resp = await runCliRequestAsync(
      { op: "impact", root: ws, target: { name: "ping", file: "src/a/lib.ts", line: 1 } },
      env,
    );
    assert.equal(stopped, true, "stale daemon should be asked to stop");
    assert.equal(resp.ok, true);
    assert.deepEqual(resp.references, []);
    const st = await queryTsDaemonStatus(sock);
    assert.equal(st.running, true);
    assert.equal(st.build_id, tsDaemonBuildId());
  } finally {
    stale.close();
    await stopTsDaemon(sock);
    fs.rmSync(ws, { recursive: true, force: true });
    fs.rmSync(sockDir, { recursive: true, force: true });
  }
});
