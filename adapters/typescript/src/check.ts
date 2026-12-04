import crypto from "node:crypto";
import path from "node:path";
import ts from "typescript";
import { joinUnderRoot } from "./fs.js";
import {
  makeConfinedCompilerHost,
  makeConfinedParseHost,
  readFileConfined,
  rewriteVirtualWorkspacePaths,
  typescriptPathFromRel,
  workspaceDisplayRelFromPath,
  type ConfinedHostState,
} from "./host.js";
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
  return workspaceDisplayRelFromPath(root, absPath);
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
  const message = rewriteVirtualWorkspacePaths(
    root,
    ts.flattenDiagnosticMessageText(diagnostic.messageText, "\n"),
  );
  if (file !== null) {
    file = rewriteVirtualWorkspacePaths(root, file);
  }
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

function formatRawLog(root: string, entries: DiagnosticEntry[]): string {
  return entries
    .map((d) => {
      const loc =
        d.file && d.line
          ? `${d.file}:${d.line}${d.column ? `:${d.column}` : ""}`
          : "(global)";
      return rewriteVirtualWorkspacePaths(
        root,
        `${loc} [${d.code}] ${d.message}`,
      );
    })
    .join("\n");
}

function checkProgramForTarget(
  root: string,
  targetRel: string,
  state: ConfinedHostState,
): { diagnostics: ts.Diagnostic[]; invocationError?: string } {
  const configTsAbs = typescriptPathFromRel(root, targetRel);
  const compilerOptions: ts.CompilerOptions = { noEmit: true };
  const host = makeConfinedParseHost(root, state, compilerOptions);

  const readResult = ts.readConfigFile(configTsAbs, (p) =>
    readFileConfined(root, p, compilerOptions, state),
  );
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
    path.dirname(configTsAbs),
  );

  const programOptions: ts.CompilerOptions = {
    ...parsed.options,
    noEmit: true,
  };

  const compilerHost = makeConfinedCompilerHost(root, programOptions, state);
  const program = ts.createProgram({
    rootNames: parsed.fileNames,
    options: programOptions,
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
  const hostState: ConfinedHostState = { warnings: [], sourceFileCache: new Map() };

  for (const target of resolved.selected_targets) {
    const { diagnostics: tsDiags, invocationError } = checkProgramForTarget(
      options.root,
      target,
      hostState,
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
      raw_log: formatRawLog(options.root, diagnostics),
      exit_code: 1,
      invocation_errors,
      selected_targets: resolved.selected_targets,
      warnings: [...resolved.warnings, ...hostState.warnings],
    };
  }

  const diagnostics = dedupeSorted(collected);
  const hasErrors = diagnostics.some((d) => d.severity === "error");
  return {
    ok: true,
    diagnostics,
    raw_log: formatRawLog(options.root, diagnostics),
    exit_code: hasErrors ? 1 : 0,
    invocation_errors: [],
    selected_targets: resolved.selected_targets,
    warnings: [...resolved.warnings, ...hostState.warnings],
  };
}