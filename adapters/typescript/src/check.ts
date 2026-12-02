import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import ts from "typescript";
import { joinUnderRoot, readRegularFileUtf8 } from "./fs.js";
import { resolveTsconfigTargets, type ResolveTsconfigResult } from "./tsconfig.js";

export interface RunCheckOptions {
  root: string;
  offline?: boolean;
  scopes?: string[];
  packageOnly?: boolean;
  packages?: string[];
}

export interface DiagnosticEntry {
  fingerprint: string;
  language: "typescript";
  severity: "error" | "warning" | "note";
  code: string;
  file: string | null;
  line: number | null;
  column: number | null;
  message: string;
  patches: [];
  provenance: "compiler_verified";
}

export interface CheckResponse {
  ok: true;
  diagnostics: DiagnosticEntry[];
  raw_log: string;
  exit_code: number;
  invocation_errors: string[];
  selected_targets: string[];
  warnings: string[];
}

function workspaceRootAbs(root: string): string {
  return joinUnderRoot(root, ".");
}

function assertInsideWorkspace(root: string, absPath: string): void {
  const rootAbs = workspaceRootAbs(root);
  const rel = path.relative(rootAbs, absPath);
  if (rel.startsWith("..") || path.isAbsolute(rel)) {
    throw new Error(`path escapes workspace: ${absPath}`);
  }
}

function readConfinedAbs(root: string, absPath: string): string | undefined {
  try {
    assertInsideWorkspace(root, absPath);
    const st = fs.lstatSync(absPath);
    if (st.isSymbolicLink() || !st.isFile()) {
      return undefined;
    }
    return readRegularFileUtf8(absPath);
  } catch {
    return undefined;
  }
}

function makeConfinedParseHost(root: string): ts.ParseConfigHost {
  const rootAbs = workspaceRootAbs(root);
  return {
    useCaseSensitiveFileNames: true,
    fileExists: (absPath) => readConfinedAbs(root, absPath) !== undefined,
    readFile: (absPath) => readConfinedAbs(root, absPath),
    readDirectory: (rootDir, extensions, excludes, include, depth) => {
      try {
        assertInsideWorkspace(root, rootDir);
      } catch {
        return [];
      }
      const base = ts.createCompilerHost({ noEmit: true }, true);
      const readDirectory = base.readDirectory;
      if (!readDirectory) {
        return [];
      }
      return [...readDirectory(rootDir, extensions, excludes, include, depth)];
    },
  };
}

function makeCompilerHost(
  root: string,
  options: ts.CompilerOptions,
): ts.CompilerHost {
  const host = ts.createCompilerHost(options, true);
  const rootAbs = workspaceRootAbs(root);
  return {
    ...host,
    getCurrentDirectory: () => rootAbs,
    fileExists: (fileName) =>
      readConfinedAbs(root, fileName) !== undefined || host.fileExists(fileName),
    readFile: (fileName) =>
      readConfinedAbs(root, fileName) ?? host.readFile(fileName),
    readDirectory: (rootDir, extensions, excludes, include, depth) => {
      try {
        assertInsideWorkspace(root, rootDir);
        const st = fs.lstatSync(rootDir);
        if (st.isSymbolicLink()) {
          return [];
        }
      } catch {
        return [];
      }
      const readDirectory = host.readDirectory;
      if (!readDirectory) {
        return [];
      }
      return readDirectory(rootDir, extensions, excludes, include, depth);
    },
  };
}

function severityFromCategory(
  category: ts.DiagnosticCategory,
): "error" | "warning" | "note" {
  if (category === ts.DiagnosticCategory.Error) {
    return "error";
  }
  if (category === ts.DiagnosticCategory.Warning) {
    return "warning";
  }
  return "note";
}

function relPathFromAbs(root: string, absPath: string): string | null {
  const rootAbs = workspaceRootAbs(root);
  const rel = path.relative(rootAbs, absPath).replace(/\\/g, "/");
  if (rel.startsWith("..") || path.isAbsolute(rel)) {
    return null;
  }
  return rel;
}

export function fingerprintForDiagnostic(
  file: string | null,
  line: number | null,
  column: number | null,
  code: string,
  message: string,
): string {
  const fpInput = `${file ?? ""}|${line ?? ""}|${column ?? ""}|${code}|${message}`;
  return crypto.createHash("sha256").update(fpInput).digest("hex");
}

export function diagnosticFromTs(
  root: string,
  diagnostic: ts.Diagnostic,
): DiagnosticEntry {
  let file: string | null = null;
  let line: number | null = null;
  let column: number | null = null;

  if (diagnostic.file) {
    file = relPathFromAbs(root, diagnostic.file.fileName);
    if (file !== null && typeof diagnostic.start === "number") {
      const pos = diagnostic.file.getLineAndCharacterOfPosition(diagnostic.start);
      line = pos.line + 1;
      column = pos.character + 1;
    }
  }

  const codeNum =
    typeof diagnostic.code === "number" ? diagnostic.code : undefined;
  const code = codeNum !== undefined ? `TS${codeNum}` : "TS0";
  const message = ts.flattenDiagnosticMessageText(
    diagnostic.messageText,
    "\n",
  );
  const fingerprint = fingerprintForDiagnostic(
    file,
    line,
    column,
    code,
    message,
  );

  return {
    fingerprint,
    language: "typescript",
    severity: severityFromCategory(diagnostic.category),
    code,
    file,
    line,
    column,
    message,
    patches: [],
    provenance: "compiler_verified",
  };
}

function invocationDiagnostic(message: string): DiagnosticEntry {
  const code = "ts_invocation_error";
  return {
    fingerprint: fingerprintForDiagnostic(null, null, null, code, message),
    language: "typescript",
    severity: "error",
    code,
    file: null,
    line: null,
    column: null,
    message,
    patches: [],
    provenance: "compiler_verified",
  };
}

function sortDiagnostics(a: DiagnosticEntry, b: DiagnosticEntry): number {
  const fa = a.file ?? "";
  const fb = b.file ?? "";
  if (fa !== fb) {
    return fa.localeCompare(fb);
  }
  const la = a.line ?? 0;
  const lb = b.line ?? 0;
  if (la !== lb) {
    return la - lb;
  }
  const ca = a.column ?? 0;
  const cb = b.column ?? 0;
  if (ca !== cb) {
    return ca - cb;
  }
  const codeCmp = a.code.localeCompare(b.code);
  if (codeCmp !== 0) {
    return codeCmp;
  }
  return a.fingerprint.localeCompare(b.fingerprint);
}

function dedupeSorted(entries: DiagnosticEntry[]): DiagnosticEntry[] {
  const byFp = new Map<string, DiagnosticEntry>();
  for (const e of entries) {
    byFp.set(e.fingerprint, e);
  }
  return [...byFp.values()].sort(sortDiagnostics);
}

function formatRawLog(entries: DiagnosticEntry[]): string {
  return entries
    .map((d) => {
      const loc =
        d.file && d.line
          ? `${d.file}:${d.line}${d.column ? `:${d.column}` : ""}`
          : "(global)";
      return `${loc} [${d.code}] ${d.message}`;
    })
    .join("\n");
}

function checkProgramForTarget(
  root: string,
  targetRel: string,
): { diagnostics: ts.Diagnostic[]; invocationError?: string } {
  const configAbs = joinUnderRoot(root, targetRel);
  const host = makeConfinedParseHost(root);

  const readResult = ts.readConfigFile(configAbs, (p) => readConfinedAbs(root, p));
  if (readResult.error) {
    return {
      diagnostics: [],
      invocationError: ts.flattenDiagnosticMessageText(
        readResult.error.messageText,
        "\n",
      ),
    };
  }

  const parsed = ts.parseJsonConfigFileContent(
    readResult.config,
    host,
    path.dirname(configAbs),
  );

  const compilerOptions: ts.CompilerOptions = {
    ...parsed.options,
    noEmit: true,
  };

  const compilerHost = makeCompilerHost(root, compilerOptions);
  const program = ts.createProgram({
    rootNames: parsed.fileNames,
    options: compilerOptions,
    host: compilerHost,
    configFileParsingDiagnostics: parsed.errors,
    projectReferences: parsed.projectReferences,
  });

  return { diagnostics: [...ts.getPreEmitDiagnostics(program)] };
}

function invocationResponse(
  resolved: ResolveTsconfigResult & { ok: false },
): CheckResponse {
  const invocation_errors =
    resolved.errors.length > 0 ? resolved.errors : [resolved.message];
  const message = invocation_errors.join("; ");
  const diagnostics = [invocationDiagnostic(message)];
  return {
    ok: true,
    diagnostics,
    raw_log: message,
    exit_code: 1,
    invocation_errors,
    selected_targets: [],
    warnings: [],
  };
}

export function runCheck(options: RunCheckOptions): CheckResponse {
  const resolved = resolveTsconfigTargets({
    root: options.root,
    scopes: options.scopes,
    packageOnly: options.packageOnly,
    packages: options.packages,
  });

  if (!resolved.ok) {
    return invocationResponse(resolved);
  }

  const invocation_errors: string[] = [];
  const collected: DiagnosticEntry[] = [];

  for (const target of resolved.selected_targets) {
    const { diagnostics: tsDiags, invocationError } = checkProgramForTarget(
      options.root,
      target,
    );
    if (invocationError) {
      invocation_errors.push(`${target}: ${invocationError}`);
      continue;
    }
    for (const d of tsDiags) {
      collected.push(diagnosticFromTs(options.root, d));
    }
  }

  if (invocation_errors.length > 0) {
    const message = invocation_errors.join("; ");
    const diagnostics = dedupeSorted([
      invocationDiagnostic(message),
      ...collected,
    ]);
    return {
      ok: true,
      diagnostics,
      raw_log: formatRawLog(diagnostics),
      exit_code: 1,
      invocation_errors,
      selected_targets: resolved.selected_targets,
      warnings: resolved.warnings,
    };
  }

  const diagnostics = dedupeSorted(collected);
  const hasErrors = diagnostics.some((d) => d.severity === "error");
  return {
    ok: true,
    diagnostics,
    raw_log: formatRawLog(diagnostics),
    exit_code: hasErrors ? 1 : 0,
    invocation_errors: [],
    selected_targets: resolved.selected_targets,
    warnings: resolved.warnings,
  };
}