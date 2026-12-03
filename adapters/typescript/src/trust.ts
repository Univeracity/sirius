import fs from "node:fs";
import ts from "typescript";
import {
  isTsFileName,
  iterTsSources,
  joinUnderRoot,
  parseRelSegments,
  posixRel,
  readRegularFileUtf8,
  type ScanState,
} from "./fs.js";

export type TrustCategory =
  | "unsafe"
  | "ffi"
  | "process_exec"
  | "network"
  | "filesystem"
  | "panic_unwrap"
  | "ignored_error"
  | "unscanned_source"
  | "build_config";

export interface TrustFinding {
  language: "typescript";
  category: TrustCategory;
  file: string;
  line: number;
  snippet: string;
  reason: string;
  diff_scope: "existing";
  provenance: "advisory" | "ast_only";
}

export interface CollectTrustOptions {
  root: string;
  scope?: string | null;
  includeTests: boolean;
  extraFiles?: string[];
  scanVendor?: boolean;
}

const LIFECYCLE_KEYS = [
  "preinstall",
  "install",
  "postinstall",
  "prepare",
  "prepublish",
  "prepublishOnly",
  "prepack",
  "postpack",
  "preuninstall",
  "postuninstall",
] as const;

const PROCESS_IMPORT = new Set(["child_process"]);
const PROCESS_CALLS = new Set([
  "exec",
  "execSync",
  "execFile",
  "execFileSync",
  "spawn",
  "spawnSync",
  "fork",
]);

const NETWORK_IMPORT = new Set(["net", "http", "https", "http2", "dgram", "tls"]);
const FS_IMPORT = new Set(["fs", "fs/promises"]);
const FS_MUTATION_PREFIXES = [
  "writeFile",
  "appendFile",
  "rm",
  "unlink",
  "rmdir",
  "mkdir",
  "rename",
  "copyFile",
  "cp",
  "chmod",
  "chown",
  "truncate",
  "createWriteStream",
  "open",
  "write",
];

const VM_IMPORT = new Set(["vm"]);

function isPackageJsonPath(norm: string): boolean {
  return norm === "package.json" || norm.endsWith("/package.json");
}

function normalizedTrustScope(scope: string | null | undefined): string | null | false {
  if (scope === null || scope === undefined) {
    return null;
  }
  const trimmed = scope.trim();
  if (!trimmed || trimmed === ".") {
    return null;
  }
  try {
    return posixRel(parseRelSegments(trimmed, "scope"));
  } catch {
    return false;
  }
}

function shouldScanRootPackageJson(scopeNorm: string | null | false): boolean {
  if (scopeNorm === false) {
    return false;
  }
  if (scopeNorm === null) {
    return true;
  }
  return scopeNorm === "package.json";
}

function packageJsonExists(root: string, rel: string): boolean {
  try {
    const abs = joinUnderRoot(root, rel);
    const st = fs.lstatSync(abs);
    return st.isFile() || st.isSymbolicLink();
  } catch {
    return false;
  }
}

function packageJsonTargetsForScope(
  root: string,
  scope: string | null | undefined,
): string[] {
  const norm = normalizedTrustScope(scope);
  if (norm === false) {
    return [];
  }
  if (shouldScanRootPackageJson(norm)) {
    return ["package.json"];
  }
  if (isPackageJsonPath(norm!)) {
    return [norm!];
  }
  const dirPkg = `${norm}/package.json`;
  if (packageJsonExists(root, dirPkg)) {
    return [dirPkg];
  }
  return [];
}

function scriptKindForFile(rel: string): ts.ScriptKind {
  return rel.toLowerCase().endsWith(".tsx")
    ? ts.ScriptKind.TSX
    : ts.ScriptKind.TS;
}

function stripNodePrefix(spec: string): string {
  return spec.startsWith("node:") ? spec.slice(5) : spec;
}

function lineSnippet(sourceFile: ts.SourceFile, line: number): string {
  const lines = sourceFile.text.split(/\r?\n/);
  return (lines[line - 1] ?? "").trim();
}

function pushFinding(
  out: TrustFinding[],
  file: string,
  line: number,
  category: TrustCategory,
  reason: string,
  snippet: string,
  provenance: "advisory" | "ast_only" = "advisory",
): void {
  out.push({
    language: "typescript",
    category,
    file,
    line,
    snippet: snippet.trim(),
    reason,
    diff_scope: "existing",
    provenance,
  });
}

type AliasMap = Map<string, string>;

function addAlias(map: AliasMap, local: string, target: string): void {
  map.set(local, target);
}

function resolveDotted(name: string, aliases: AliasMap): string {
  const parts = name.split(".");
  const head = parts[0]!;
  const resolvedHead = aliases.get(head) ?? head;
  if (parts.length === 1) {
    return resolvedHead;
  }
  return [resolvedHead, ...parts.slice(1)].join(".");
}

function normalizeFsPromiseCallee(dotted: string, aliases: AliasMap): string {
  let resolved = resolveDotted(dotted, aliases);
  if (resolved.startsWith("fs.promises.")) {
    return resolved.replace(/^fs\.promises\./, "fs/promises.");
  }
  const parts = resolved.split(".");
  if (parts.length >= 3 && parts[1] === "promises") {
    const head = aliases.get(parts[0]!) ?? parts[0]!;
    if (head === "fs") {
      return `fs/promises.${parts.slice(2).join(".")}`;
    }
  }
  return resolved;
}

function exprName(expr: ts.Expression): string | null {
  if (ts.isIdentifier(expr)) {
    return expr.text;
  }
  if (ts.isPropertyAccessExpression(expr)) {
    const left = exprName(expr.expression);
    return left ? `${left}.${expr.name.text}` : expr.name.text;
  }
  if (ts.isElementAccessExpression(expr) && ts.isStringLiteral(expr.argumentExpression)) {
    const left = exprName(expr.expression);
    return left ? `${left}.${expr.argumentExpression.text}` : null;
  }
  return null;
}

function isIndirectEvalCall(expr: ts.Expression): boolean {
  if (!ts.isParenthesizedExpression(expr)) {
    return false;
  }
  const inner = expr.expression;
  if (
    !ts.isBinaryExpression(inner) ||
    inner.operatorToken.kind !== ts.SyntaxKind.CommaToken
  ) {
    return false;
  }
  const right = inner.right;
  return ts.isIdentifier(right) && right.text === "eval";
}

function isTypeOnlyImport(node: ts.ImportDeclaration): boolean {
  return !!node.importClause?.isTypeOnly;
}

function importModuleSpec(node: ts.ImportDeclaration): string | null {
  if (!ts.isStringLiteral(node.moduleSpecifier)) {
    return null;
  }
  return stripNodePrefix(node.moduleSpecifier.text);
}

function bindImportSpecifiers(
  aliases: AliasMap,
  mod: string,
  clause: ts.ImportClause | undefined,
): void {
  if (clause?.name) {
    addAlias(aliases, clause.name.text, mod);
  }
  if (clause?.namedBindings) {
    if (ts.isNamespaceImport(clause.namedBindings)) {
      addAlias(aliases, clause.namedBindings.name.text, mod);
    } else if (ts.isNamedImports(clause.namedBindings)) {
      for (const el of clause.namedBindings.elements) {
        const local = el.name.text;
        const imported = el.propertyName?.text ?? el.name.text;
        if (mod === "fs" && imported === "promises") {
          addAlias(aliases, local, "fs/promises");
        } else {
          addAlias(aliases, local, `${mod}.${imported}`);
        }
      }
    }
  }
}

function bindFromDynamicImport(
  aliases: AliasMap,
  mod: string,
  name: ts.BindingName,
): void {
  if (ts.isIdentifier(name)) {
    addAlias(aliases, name.text, mod);
    return;
  }
  if (ts.isObjectBindingPattern(name)) {
    for (const el of name.elements) {
      if (!ts.isBindingElement(el) || !ts.isIdentifier(el.name)) {
        continue;
      }
      const prop = el.propertyName && ts.isIdentifier(el.propertyName)
        ? el.propertyName.text
        : el.name.text;
      if (mod === "fs" && prop === "promises") {
        addAlias(aliases, el.name.text, "fs/promises");
      } else {
        addAlias(aliases, el.name.text, `${mod}.${prop}`);
      }
    }
  }
}

function buildAliases(sourceFile: ts.SourceFile): AliasMap {
  const aliases: AliasMap = new Map();
  const visit = (node: ts.Node): void => {
    if (ts.isImportDeclaration(node) && !isTypeOnlyImport(node)) {
      const mod = importModuleSpec(node);
      if (!mod) {
        ts.forEachChild(node, visit);
        return;
      }
      bindImportSpecifiers(aliases, mod, node.importClause);
    }
    if (ts.isVariableStatement(node)) {
      for (const decl of node.declarationList.declarations) {
        let init = decl.initializer;
        if (init && ts.isAwaitExpression(init)) {
          init = init.expression;
        }
        if (
          init &&
          ts.isCallExpression(init) &&
          init.expression.kind === ts.SyntaxKind.ImportKeyword &&
          init.arguments[0] &&
          ts.isStringLiteral(init.arguments[0])
        ) {
          const mod = stripNodePrefix(init.arguments[0].text);
          bindFromDynamicImport(aliases, mod, decl.name);
          continue;
        }
        if (
          init &&
          ts.isIdentifier(init) &&
          ts.isIdentifier(decl.name) &&
          init.text === "eval"
        ) {
          addAlias(aliases, decl.name.text, "eval");
          continue;
        }
        if (
          !init ||
          !ts.isCallExpression(init) ||
          !ts.isIdentifier(init.expression) ||
          init.expression.text !== "require"
        ) {
          continue;
        }
        const arg = init.arguments[0];
        if (!arg || !ts.isStringLiteral(arg)) {
          continue;
        }
        const mod = stripNodePrefix(arg.text);
        bindFromDynamicImport(aliases, mod, decl.name);
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  return aliases;
}

function importCategory(mod: string): { category: TrustCategory; reason: string } | null {
  const base = mod.split("/")[0]!;
  if (PROCESS_IMPORT.has(base)) {
    return {
      category: "process_exec",
      reason: `imports "${mod}" for external process execution`,
    };
  }
  if (NETWORK_IMPORT.has(base)) {
    return { category: "network", reason: `imports network module "${mod}"` };
  }
  if (FS_IMPORT.has(mod) || base === "fs") {
    return { category: "filesystem", reason: `imports filesystem module "${mod}"` };
  }
  if (VM_IMPORT.has(base)) {
    return { category: "unsafe", reason: `imports VM module "${mod}"` };
  }
  if (base === "ffi" || mod === "ffi-napi") {
    return { category: "ffi", reason: `imports native FFI module "${mod}"` };
  }
  return null;
}

function callCategory(
  dotted: string,
  aliases: AliasMap,
): { category: TrustCategory; reason: string } | null {
  const resolved = normalizeFsPromiseCallee(dotted, aliases);
  const [head, ...rest] = resolved.split(".");
  const method = rest.join(".");

  if (head === "child_process" && PROCESS_CALLS.has(method)) {
    return {
      category: "process_exec",
      reason: `process execution call \`${resolved}()\``,
    };
  }
  if (NETWORK_IMPORT.has(head!) && method) {
    return { category: "network", reason: `network call \`${resolved}()\`` };
  }
  if ((head === "fs" || head === "fs/promises") && method) {
    if (FS_MUTATION_PREFIXES.some((p) => method.startsWith(p))) {
      return { category: "filesystem", reason: `filesystem mutation call \`${resolved}()\`` };
    }
  }
  if (head === "vm" && method) {
    return { category: "unsafe", reason: `VM API call \`${resolved}()\`` };
  }
  const evalResolved = resolveDotted(resolved, aliases);
  if (evalResolved === "eval" || resolved === "globalThis.eval") {
    return { category: "unsafe", reason: "dynamic code execution via eval()" };
  }
  if (head === "process" && (method === "binding" || method === "dlopen")) {
    return {
      category: "unsafe",
      reason: `process native exposure call \`${resolved}()\``,
    };
  }
  if (resolved === "Function" || resolved.startsWith("new Function")) {
    return { category: "unsafe", reason: "dynamic code execution via Function constructor" };
  }
  if (resolved === "fetch" || resolved === "globalThis.fetch") {
    return { category: "network", reason: "network call via fetch()" };
  }
  if (resolved === "WebSocket" || resolved === "globalThis.WebSocket") {
    return { category: "network", reason: "network call via WebSocket constructor" };
  }
  return null;
}

function scanTsFile(rel: string, text: string, findings: TrustFinding[]): string[] {
  const parseWarnings: string[] = [];
  const sourceFile = ts.createSourceFile(
    rel,
    text,
    ts.ScriptTarget.Latest,
    true,
    scriptKindForFile(rel),
  );
  const aliases = buildAliases(sourceFile);
  const parseDiagnostics =
    (
      sourceFile as ts.SourceFile & {
        parseDiagnostics?: readonly ts.Diagnostic[];
      }
    ).parseDiagnostics ?? [];
  if (parseDiagnostics.length > 0) {
    const msg = parseDiagnostics
      .slice(0, 3)
      .map((d: ts.Diagnostic) =>
        ts.flattenDiagnosticMessageText(d.messageText, " "),
      )
      .join("; ");
    parseWarnings.push(`parse issues in ${rel}: ${msg}`);
  }

  const visit = (node: ts.Node): void => {
    if (ts.isImportDeclaration(node) && !isTypeOnlyImport(node)) {
      const mod = importModuleSpec(node);
      if (mod) {
        const hit = importCategory(mod);
        if (hit) {
          const line = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
          pushFinding(
            findings,
            rel,
            line,
            hit.category,
            hit.reason,
            lineSnippet(sourceFile, line),
          );
        }
      }
    }

    if (ts.isCallExpression(node)) {
      if (isIndirectEvalCall(node.expression)) {
        const line =
          sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
        pushFinding(
          findings,
          rel,
          line,
          "unsafe",
          "dynamic code execution via indirect eval()",
          lineSnippet(sourceFile, line),
        );
      }
      const callee = exprName(node.expression);
      if (callee) {
        const hit = callCategory(callee, aliases);
        if (hit) {
          const line =
            sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
          pushFinding(
            findings,
            rel,
            line,
            hit.category,
            hit.reason,
            lineSnippet(sourceFile, line),
          );
        }
      }
      if (node.expression.kind === ts.SyntaxKind.ImportKeyword) {
        const arg = node.arguments[0];
        if (arg && ts.isStringLiteral(arg)) {
          const line =
            sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
          const mod = stripNodePrefix(arg.text);
          const hit = importCategory(mod);
          if (hit) {
            pushFinding(
              findings,
              rel,
              line,
              hit.category,
              hit.reason.replace("imports", "dynamic import() loads"),
              lineSnippet(sourceFile, line),
            );
          }
        } else if (arg && !ts.isStringLiteral(arg)) {
          const line =
            sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
          pushFinding(
            findings,
            rel,
            line,
            "unsafe",
            "non-literal dynamic import(expr)",
            lineSnippet(sourceFile, line),
          );
        }
      } else if (ts.isIdentifier(node.expression) && node.expression.text === "require") {
        const arg = node.arguments[0];
        if (arg && !ts.isStringLiteral(arg)) {
          const line =
            sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
          pushFinding(
            findings,
            rel,
            line,
            "unsafe",
            "non-literal dynamic require(expr)",
            lineSnippet(sourceFile, line),
          );
        } else if (arg && ts.isStringLiteral(arg)) {
          const line =
            sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
          const hit = importCategory(stripNodePrefix(arg.text));
          if (hit) {
            pushFinding(
              findings,
              rel,
              line,
              hit.category,
              hit.reason.replace("imports", "require() loads"),
              lineSnippet(sourceFile, line),
            );
          }
        }
      }
    }

    if (ts.isNewExpression(node)) {
      const callee = exprName(node.expression);
      if (callee === "Function") {
        const line =
          sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
        pushFinding(
          findings,
          rel,
          line,
          "unsafe",
          "dynamic code execution via new Function()",
          lineSnippet(sourceFile, line),
        );
      }
      if (callee === "WebSocket" || resolveDotted(callee ?? "", aliases) === "WebSocket") {
        const line =
          sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
        pushFinding(
          findings,
          rel,
          line,
          "network",
          "network call via new WebSocket()",
          lineSnippet(sourceFile, line),
        );
      }
    }

    ts.forEachChild(node, visit);
  };

  visit(sourceFile);
  return parseWarnings;
}

function recordPackageJsonUnscanned(
  findings: TrustFinding[],
  rel: string,
  reason: string,
): void {
  pushFinding(findings, rel, 1, "unscanned_source", reason, "(package.json)", "ast_only");
}

function readRelFileText(
  root: string,
  relPath: string,
  state: ScanState,
): string | null {
  let segs: string[];
  try {
    segs = parseRelSegments(relPath, "extra_files");
  } catch {
    return null;
  }
  if (!segs.length) {
    return null;
  }
  const norm = posixRel(segs);
  let absCur = joinUnderRoot(root, ".");
  for (let i = 0; i < segs.length - 1; i++) {
    const next = joinUnderRoot(absCur, segs[i]!);
    try {
      const st = fs.lstatSync(next);
      if (st.isSymbolicLink()) {
        state.recordSymlink(norm, false);
        return null;
      }
      if (!st.isDirectory()) {
        return null;
      }
      absCur = next;
    } catch {
      return null;
    }
  }
  const leafAbs = joinUnderRoot(absCur, segs[segs.length - 1]!);
  try {
    const st = fs.lstatSync(leafAbs);
    if (st.isSymbolicLink()) {
      state.recordSymlink(norm, isTsFileName(segs[segs.length - 1]!));
      return null;
    }
    if (!st.isFile()) {
      return null;
    }
    return readRegularFileUtf8(leafAbs);
  } catch {
    state.warn(`failed to read ${norm}`);
    return null;
  }
}

function findJsonKeyLine(text: string, key: string): number {
  const re = new RegExp(`"${key}"\\s*:`);
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    if (re.test(lines[i]!)) {
      return i + 1;
    }
  }
  return 1;
}

function scanPackageJson(
  rel: string,
  text: string,
  findings: TrustFinding[],
): void {
  let data: { scripts?: Record<string, unknown> };
  try {
    data = JSON.parse(text) as { scripts?: Record<string, unknown> };
  } catch {
    return;
  }
  const scripts = data.scripts;
  if (!scripts || typeof scripts !== "object") {
    return;
  }
  for (const key of LIFECYCLE_KEYS) {
    if (scripts[key] !== undefined && scripts[key] !== null && scripts[key] !== "") {
      const line = findJsonKeyLine(text, key);
      const lines = text.split(/\r?\n/);
      const snippet = (lines[line - 1] ?? "").trim() || `"${key}": ...`;
      pushFinding(
        findings,
        rel,
        line,
        "build_config",
        `package.json lifecycle script "${key}"`,
        snippet,
      );
    }
  }
}

function sortFindings(findings: TrustFinding[]): TrustFinding[] {
  return [...findings].sort((a, b) => {
    if (a.file !== b.file) {
      return a.file.localeCompare(b.file);
    }
    if (a.line !== b.line) {
      return a.line - b.line;
    }
    if (a.category !== b.category) {
      return a.category.localeCompare(b.category);
    }
    return a.reason.localeCompare(b.reason);
  });
}

function changedUnscannedFromExtras(
  extraFiles: string[],
  state: ScanState,
): string[] {
  const out = new Set<string>();
  for (const raw of extraFiles) {
    if (typeof raw !== "string") {
      continue;
    }
    let norm: string;
    try {
      norm = posixRel(parseRelSegments(raw, "extra_files"));
    } catch {
      continue;
    }
    if (!isTsFileName(raw) && !isPackageJsonPath(norm)) {
      continue;
    }
    if (state.seenSymlinks.has(norm) || state.symlinkedTsFiles.includes(norm)) {
      out.add(norm);
      continue;
    }
    if (state.warnings.some((w: string) => w.includes(norm) && /failed to (read|stat)/i.test(w))) {
      out.add(norm);
    }
  }
  return [...out].sort();
}

export function collectTrust(
  options: CollectTrustOptions,
): Record<string, unknown> {
  const extraFiles = options.extraFiles ?? [];
  const { sources, state } = iterTsSources({
    root: options.root || ".",
    scope: options.scope ?? null,
    includeTests: options.includeTests,
    scanVendor: Boolean(options.scanVendor),
    extraFiles,
    onlyFile: null,
  });

  const findings: TrustFinding[] = [];
  const parseWarnings: string[] = [];
  for (const { rel, text } of sources) {
    parseWarnings.push(...scanTsFile(rel, text, findings));
  }

  const symlinked = new Set(state.symlinkedTsFiles);
  for (const symRel of [...new Set(state.symlinkedTsFiles)].sort()) {
    pushFinding(
      findings,
      symRel,
      1,
      "unscanned_source",
      "symlinked TypeScript source file was skipped and not scanned",
      "(symlink)",
      "ast_only",
    );
  }

  for (const unreadRel of [...new Set(state.unreadableTsFiles)].sort()) {
    if (symlinked.has(unreadRel)) {
      continue;
    }
    pushFinding(
      findings,
      unreadRel,
      1,
      "unscanned_source",
      "unreadable TypeScript source file could not be read",
      "(unreadable)",
      "ast_only",
    );
  }

  const scannedPackageJson = new Set<string>();
  const ingestPackageJson = (rel: string, fromExtra: boolean): void => {
    if (!isPackageJsonPath(rel) || scannedPackageJson.has(rel)) {
      return;
    }
    scannedPackageJson.add(rel);
    let exists = false;
    try {
      const abs = joinUnderRoot(options.root, rel);
      fs.lstatSync(abs);
      exists = true;
    } catch {
      exists = false;
    }
    if (!exists) {
      return;
    }
    const text = readRelFileText(options.root, rel, state);
    if (text) {
      scanPackageJson(rel, text, findings);
      return;
    }
    const isSym = state.seenSymlinks.has(rel);
    const reason = isSym
      ? "symlinked package.json was skipped and not scanned"
      : "unreadable or non-regular package.json could not be read";
    recordPackageJsonUnscanned(findings, rel, reason);
    if (isSym) {
      state.warn(`skipped symlinked package.json: ${rel}`);
    } else {
      state.warn(`failed to read package.json: ${rel}`);
    }
  };

  for (const rel of packageJsonTargetsForScope(options.root, options.scope)) {
    ingestPackageJson(rel, false);
  }

  for (const raw of extraFiles) {
    if (typeof raw !== "string") {
      continue;
    }
    let norm: string;
    try {
      norm = posixRel(parseRelSegments(raw, "extra_files"));
    } catch {
      continue;
    }
    if (!isPackageJsonPath(norm)) {
      continue;
    }
    ingestPackageJson(norm, true);
  }

  const walkWarnings = [...state.warnings];
  const changed = changedUnscannedFromExtras(extraFiles, state);

  return {
    ok: true,
    findings: sortFindings(findings),
    warnings: [...new Set([...walkWarnings, ...parseWarnings])].slice(0, 32),
    skipped_symlinks: state.skippedSymlinks,
    excluded_dirs_with_sources: state.excludedDirsWithSources,
    changed_unscanned_files: changed,
  };
}