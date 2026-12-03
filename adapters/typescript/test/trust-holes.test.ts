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

test("eval() emits a single unsafe finding (no duplicate global handlers)", () => {
  const dir = mk();
  try {
    write(dir, "eval.ts", `eval("1");\nglobalThis.eval("2");\n`);
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { line: number; category: string }[];
    };
    const unsafe = findings.filter((f) => f.category === "unsafe");
    assert.equal(unsafe.filter((f) => f.line === 1).length, 1);
    assert.equal(unsafe.filter((f) => f.line === 2).length, 1);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("eval alias and indirect eval flagged unsafe", () => {
  const dir = mk();
  try {
    write(
      dir,
      "eval-alias.ts",
      `const e = eval;\ne("x");\n(0, eval)("y");\n`,
    );
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { line: number; category: string; reason: string }[];
    };
    const unsafe = findings.filter((f) => f.category === "unsafe");
    assert.ok(unsafe.some((f) => f.line === 2 && f.reason.includes("eval")));
    assert.ok(
      unsafe.some(
        (f) => f.line === 3 && f.reason.includes("indirect eval"),
      ),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("process.binding and process.dlopen flagged unsafe", () => {
  const dir = mk();
  try {
    write(dir, "proc.ts", `process.binding("foo");\nprocess.dlopen("mod.so");\n`);
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { line: number; category: string }[];
    };
    assert.ok(findings.some((f) => f.line === 1 && f.category === "unsafe"));
    assert.ok(findings.some((f) => f.line === 2 && f.category === "unsafe"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("literal dynamic import() treated like static import", () => {
  const dir = mk();
  try {
    write(
      dir,
      "dyn.ts",
      `import('child_process');\nconst cp = await import("node:child_process");\ncp.exec("x");\nconst { exec } = await import('node:child_process');\nexec("y");\n`,
    );
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { line: number; category: string }[];
    };
    assert.ok(findings.some((f) => f.line === 1 && f.category === "process_exec"));
    assert.ok(
      findings.some(
        (f) => (f.line === 3 || f.line === 4) && f.category === "process_exec",
      ),
    );
    assert.ok(findings.some((f) => f.line === 5 && f.category === "process_exec"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("fs.promises mutation via default import alias", () => {
  const dir = mk();
  try {
    write(
      dir,
      "fs.ts",
      `import fs from "fs";\nfs.promises.writeFile("a", "b");\nimport { promises as fsx } from "fs";\nfsx.writeFile("c", "d");\n`,
    );
    const { findings } = collectTrust({ root: dir, includeTests: true }) as {
      findings: { line: number; category: string }[];
    };
    assert.ok(findings.some((f) => f.line === 2 && f.category === "filesystem"));
    assert.ok(findings.some((f) => f.line === 4 && f.category === "filesystem"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("package.json scoped to workspace root vs file scope", () => {
  const dir = mk();
  try {
    write(dir, "package.json", `{"scripts":{"prepare":"echo root"}}\n`);
    write(dir, "sub/package.json", `{"scripts":{"prepare":"echo sub"}}\n`);
    write(dir, "src/a.ts", `export const a = 1;\n`);
    const scoped = collectTrust({
      root: dir,
      scope: "sub",
      includeTests: true,
    }) as { findings: { file: string; category: string }[] };
    assert.ok(
      scoped.findings.some(
        (f) => f.category === "build_config" && f.file === "sub/package.json",
      ),
    );
    assert.ok(
      !scoped.findings.some(
        (f) => f.category === "build_config" && f.file === "package.json",
      ),
    );
    const fileScope = collectTrust({
      root: dir,
      scope: "src/a.ts",
      includeTests: true,
    }) as { findings: { file: string; category: string }[] };
    assert.ok(
      !fileScope.findings.some((f) => f.category === "build_config"),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("extra_files ignores foo-package.json basename", () => {
  const dir = mk();
  try {
    write(
      dir,
      "foo-package.json",
      `{"scripts":{"prepare":"echo should-not-scan"}}\n`,
    );
    const { findings } = collectTrust({
      root: dir,
      includeTests: true,
      extraFiles: ["foo-package.json"],
    }) as { findings: { category: string }[] };
    assert.ok(!findings.some((f) => f.category === "build_config"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("malformed TS adds parse warning to trust response", () => {
  const dir = mk();
  try {
    write(dir, "broken.ts", `export const x = ;\n`);
    const resp = collectTrust({ root: dir, includeTests: true }) as {
      warnings: string[];
    };
    assert.ok(resp.warnings.length > 0);
    assert.ok(resp.warnings.some((w) => w.includes("parse issues")));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("holes: trailing and empty-body sirius:hole once each", () => {
  const dir = mk();
  try {
    write(
      dir,
      "h.ts",
      `function f(): number {
  return 0; // sirius:hole
}
function g() { // sirius:hole
}
`,
    );
    const { holes } = collectHoles({ root: dir, includeTests: true }) as {
      holes: { line: number; kind: string }[];
    };
    const comments = holes.filter((h) => h.kind === "sirius_hole_comment");
    assert.equal(comments.length, 2);
    assert.ok(comments.some((h) => h.line === 2));
    assert.ok(comments.some((h) => h.line === 4 || h.line === 5));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("symlinked root package.json warns without extra_files", () => {
  const dir = mk();
  try {
    write(dir, "real-package.json", `{"scripts":{"prepare":"echo x"}}\n`);
    fs.symlinkSync(
      "real-package.json",
      joinUnderRoot(dir, "package.json"),
    );
    const resp = collectTrust({
      root: dir,
      includeTests: true,
    }) as {
      findings: { category: string; file: string }[];
      warnings: string[];
    };
    assert.ok(
      resp.findings.some(
        (f) => f.category === "unscanned_source" && f.file === "package.json",
      ),
    );
    assert.ok(resp.warnings.length > 0);
    assert.ok(
      resp.warnings.some((w) => w.includes("skipped symlinked package.json")),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("symlinked scoped package.json under directory scope is ingested", () => {
  const dir = mk();
  try {
    write(dir, "real-package.json", `{"scripts":{"prepare":"echo x"}}\n`);
    fs.mkdirSync(joinUnderRoot(dir, "pkg"), { recursive: true });
    fs.symlinkSync(
      "../real-package.json",
      joinUnderRoot(dir, "pkg/package.json"),
    );
    const resp = collectTrust({
      root: dir,
      includeTests: true,
      scope: "pkg",
    }) as {
      findings: { category: string; file: string }[];
      warnings: string[];
    };
    assert.ok(
      resp.findings.some(
        (f) => f.category === "unscanned_source" && f.file === "pkg/package.json",
      ),
    );
    assert.ok(
      resp.warnings.some((w) => w.includes("skipped symlinked package.json")),
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("symlinked root package.json in extra_files records changed_unscanned_files", () => {
  const dir = mk();
  try {
    write(dir, "real-package.json", `{"scripts":{"prepare":"echo x"}}\n`);
    fs.symlinkSync(
      "real-package.json",
      joinUnderRoot(dir, "package.json"),
    );
    const resp = collectTrust({
      root: dir,
      includeTests: true,
      extraFiles: ["package.json"],
    }) as {
      findings: { category: string; file: string }[];
      warnings: string[];
      changed_unscanned_files: string[];
    };
    assert.ok(
      resp.findings.some(
        (f) => f.category === "unscanned_source" && f.file === "package.json",
      ),
    );
    assert.deepEqual(resp.changed_unscanned_files, ["package.json"]);
    assert.ok(resp.warnings.length > 0);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});