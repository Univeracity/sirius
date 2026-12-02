import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { handle } from "../dist/cli.js";
import { collectHoles } from "../dist/holes.js";
import { collectTrust } from "../dist/trust.js";
import { joinUnderRoot } from "../dist/fs.js";

function mk(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "sirius-g2-"));
}

function write(root: string, rel: string, body: string): void {
  const abs = joinUnderRoot(root, rel);
  fs.mkdirSync(path.dirname(abs), { recursive: true });
  fs.writeFileSync(abs, body, "utf8");
}

test("trust process_exec import and aliased call-site", () => {
  const dir = mk();
  try {
    write(
      dir,
      "spawn.ts",
      `import { exec as run } from "node:child_process";\nrun("echo hi");\n`,
    );
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { category: string; line: number; file: string }[];
    };
    const cats = findings.map((f) => f.category);
    assert.ok(cats.includes("process_exec"));
    const call = findings.find((f) => f.file === "spawn.ts" && f.line === 2);
    assert.ok(call && call.category === "process_exec");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("trust unsafe dynamic import and require vs static", () => {
  const dir = mk();
  try {
    write(
      dir,
      "dyn.ts",
      `const m = "pkg";\nimport(m);\nrequire(m);\nimport("./ok.js");\nrequire("node:path");\n`,
    );
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { category: string; reason: string; line: number }[];
    };
    assert.ok(
      findings.some(
        (f) => f.line === 2 && f.category === "unsafe" && f.reason.includes("import"),
      ),
    );
    assert.ok(
      findings.some(
        (f) => f.line === 3 && f.category === "unsafe" && f.reason.includes("require"),
      ),
    );
    assert.ok(!findings.some((f) => f.line === 4));
    assert.ok(!findings.some((f) => f.line === 5 && f.category === "unsafe"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("trust network node: prefix and fetch", () => {
  const dir = mk();
  try {
    write(
      dir,
      "net.ts",
      `import "node:http";\nfetch("/");\nnew WebSocket("wss://x");\n`,
    );
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { category: string; file: string; line: number }[];
    };
    assert.ok(findings.some((f) => f.category === "network" && f.line === 1));
    assert.ok(findings.some((f) => f.line === 2 && f.category === "network"));
    assert.ok(findings.some((f) => f.line === 3 && f.category === "network"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("trust filesystem write via destructure", () => {
  const dir = mk();
  try {
    write(
      dir,
      "fsmut.ts",
      `import { writeFile as save } from "node:fs/promises";\nsave("a.txt", "x");\n`,
    );
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { category: string; line: number }[];
    };
    assert.ok(findings.some((f) => f.category === "filesystem" && f.line === 1));
    assert.ok(findings.some((f) => f.category === "filesystem" && f.line === 2));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("import type is not a hazard", () => {
  const dir = mk();
  try {
    write(dir, "types.ts", `import type { Stats } from "node:fs";\nexport type T = Stats;\n`);
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { category: string }[];
    };
    assert.equal(findings.length, 0);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("build_config from root and extra package.json", () => {
  const dir = mk();
  try {
    write(
      dir,
      "package.json",
      `{"scripts":{"prepare":"echo root","version":"1.0.0"}}\n`,
    );
    write(
      dir,
      "pkg/package.json",
      `{"scripts":{"postinstall":"echo nested"}}\n`,
    );
    const { findings } = collectTrust({
      root: dir,
      includeTests: true,
      extraFiles: ["pkg/package.json"],
    }) as { findings: { category: string; file: string; line: number }[] };
    const build = findings.filter((f) => f.category === "build_config");
    assert.ok(build.some((f) => f.file === "package.json" && f.line === 1));
    assert.ok(build.some((f) => f.file === "pkg/package.json"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("extra_files .gen TS and unscanned_source symlink + changed", () => {
  const dir = mk();
  try {
    write(dir, "main.ts", `import "node:tls";\n`);
    write(dir, ".gen/extra.ts", `import "node:net";\n`);
    write(dir, "link-src.ts", `import "node:dgram";\n`);
    fs.symlinkSync("link-src.ts", joinUnderRoot(dir, "linked.ts"));
    const { findings, changed_unscanned_files } = collectTrust({
      root: dir,
      includeTests: true,
      extraFiles: [".gen/extra.ts", "linked.ts"],
    }) as {
      findings: { category: string; file: string }[];
      changed_unscanned_files: string[];
    };
    assert.ok(findings.some((f) => f.file === ".gen/extra.ts" && f.category === "network"));
    assert.ok(
      findings.some((f) => f.category === "unscanned_source" && f.file === "linked.ts"),
    );
    assert.deepEqual(changed_unscanned_files, ["linked.ts"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("unreadable ts in walk yields unscanned_source finding and warning", () => {
  const dir = mk();
  const unreadable = joinUnderRoot(dir, "src/unreadable.ts");
  try {
    write(dir, "src/ok.ts", `export {};\n`);
    fs.mkdirSync(path.dirname(unreadable), { recursive: true });
    fs.writeFileSync(unreadable, `import "node:tls";\n`, "utf8");
    fs.chmodSync(unreadable, 0o000);
    const resp = handle({ op: "trust", root: dir });
    assert.equal(resp.ok, true);
    const findings = resp.findings as { category: string; file: string }[];
    const warnings = resp.warnings as string[];
    assert.ok(
      findings.some(
        (f) =>
          f.category === "unscanned_source" && f.file === "src/unreadable.ts",
      ),
    );
    assert.ok(warnings.some((w) => w.includes("unreadable.ts")));
  } finally {
    try {
      fs.chmodSync(unreadable, 0o644);
    } catch {
      /* ignore */
    }
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("mode 000 extra file warning after walk drain", () => {
  const dir = mk();
  const secret = joinUnderRoot(dir, "src/secret.ts");
  try {
    write(dir, "ok.ts", `export {};\n`);
    fs.mkdirSync(path.dirname(secret), { recursive: true });
    fs.writeFileSync(secret, `import "node:tls";\n`, "utf8");
    fs.chmodSync(secret, 0o000);
    const resp = handle({
      op: "trust",
      root: dir,
      extra_files: ["src/secret.ts"],
    });
    assert.equal(resp.ok, true);
    const warnings = resp.warnings as string[];
    assert.ok(warnings.some((w) => w.includes("secret.ts")));
  } finally {
    try {
      fs.chmodSync(secret, 0o644);
    } catch {
      /* ignore */
    }
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("holes positive markers and todo throw/call", () => {
  const dir = mk();
  try {
    write(
      dir,
      "holes.ts",
      `// sirius:hole\n/* sirius:hole */\nfunction f(): void {\n  throw new Error("TODO: wire");\n  todo("later");\n}\n`,
    );
    const { holes } = collectHoles({ root: dir, includeTests: true }) as {
      holes: { kind: string; line: number }[];
    };
    assert.ok(holes.length >= 3);
    assert.ok(holes.some((h) => h.kind === "sirius_hole_comment"));
    assert.ok(holes.some((h) => h.kind === "todo_error_throw"));
    assert.ok(holes.some((h) => h.kind === "todo_call"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("plain // TODO: comment produces zero holes", () => {
  const dir = mk();
  try {
    write(dir, "todo.ts", `// TODO: backlog only\nexport const x = 1;\n`);
    const { holes } = collectHoles({ root: dir, includeTests: true }) as {
      holes: unknown[];
    };
    assert.deepEqual(holes, []);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("trust findings deterministic sort", () => {
  const dir = mk();
  try {
    write(dir, "a.ts", `import "node:tls";\nimport "node:net";\n`);
    const a = collectTrust({ root: dir, includeTests: true }) as { findings: unknown[] };
    const b = collectTrust({ root: dir, includeTests: true }) as { findings: unknown[] };
    assert.deepEqual(a.findings, b.findings);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});