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
const UNSAFE_GLOBALS = new Set(["eval", "Function"]);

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

function isTypeOnlyImport(node: ts.ImportDeclaration): boolean {
  return !!node.importClause?.isTypeOnly;
}

function importModuleSpec(node: ts.ImportDeclaration): string | null {
  if (!ts.isStringLiteral(node.moduleSpecifier)) {
    return null;
  }
  return stripNodePrefix(node.moduleSpecifier.text);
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
      const line = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
      const clause = node.importClause;
      if (clause?.name) {
        addAlias(aliases, clause.name.text, mod);
        void line;
      }
      if (clause?.namedBindings) {
        if (ts.isNamespaceImport(clause.namedBindings)) {
          addAlias(aliases, clause.namedBindings.name.text, mod);
        } else if (ts.isNamedImports(clause.namedBindings)) {
          for (const el of clause.namedBindings.elements) {
            const local = el.name.text;
            const imported = el.propertyName?.text ?? el.name.text;
            addAlias(aliases, local, `${mod}.${imported}`);
          }
        }
      }
    }
    if (ts.isVariableStatement(node)) {
      for (const decl of node.declarationList.declarations) {
        if (
          !decl.initializer ||
          !ts.isCallExpression(decl.initializer) ||
          !ts.isIdentifier(decl.initializer.expression) ||
          decl.initializer.expression.text !== "require"
        ) {
          continue;
        }
        const arg = decl.initializer.arguments[0];
        if (!arg || !ts.isStringLiteral(arg)) {
          continue;
        }
        const mod = stripNodePrefix(arg.text);
        if (ts.isIdentifier(decl.name)) {
          addAlias(aliases, decl.name.text, mod);
        } else if (ts.isObjectBindingPattern(decl.name)) {
          for (const el of decl.name.elements) {
            if (!ts.isBindingElement(el) || !ts.isIdentifier(el.name)) {
              continue;
            }
            const prop = el.propertyName && ts.isIdentifier(el.propertyName)
              ? el.propertyName.text
              : el.name.text;
            addAlias(aliases, el.name.text, `${mod}.${prop}`);
          }
        }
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
  const resolved = resolveDotted(dotted, aliases);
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
  if (resolved === "eval" || resolved === "globalThis.eval") {
    return { category: "unsafe", reason: "dynamic code execution via eval()" };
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
        if (arg && !ts.isStringLiteral(arg)) {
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
      if (ts.isIdentifier(node.expression) && UNSAFE_GLOBALS.has(node.expression.text)) {
        const line =
          sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
        pushFinding(
          findings,
          rel,
          line,
          "unsafe",
          `dynamic code execution via ${node.expression.text}()`,
          lineSnippet(sourceFile, line),
        );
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

    if (
      ts.isPropertyAccessExpression(node) &&
      ts.isIdentifier(node.expression) &&
      node.expression.text === "globalThis" &&
      (node.name.text === "fetch" || node.name.text === "eval")
    ) {
      const parent = node.parent;
      if (parent && ts.isCallExpression(parent) && parent.expression === node) {
        const line =
          sourceFile.getLineAndCharacterOfPosition(parent.getStart(sourceFile)).line + 1;
        const cat = node.name.text === "eval" ? "unsafe" : "network";
        const reason =
          node.name.text === "eval"
            ? "dynamic code execution via globalThis.eval()"
            : "network call via globalThis.fetch()";
        pushFinding(findings, rel, line, cat, reason, lineSnippet(sourceFile, line));
      }
    }

    ts.forEachChild(node, visit);
  };

  visit(sourceFile);
  return parseWarnings;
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
    if (typeof raw !== "string" || !isTsFileName(raw)) {
      continue;
    }
    let norm: string;
    try {
      norm = posixRel(parseRelSegments(raw, "extra_files"));
    } catch {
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
  for (const { rel, text } of sources) {
    scanTsFile(rel, text, findings);
  }

  const walkWarnings = [...state.warnings];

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

  const pkgText = readRelFileText(options.root, "package.json", state);
  if (pkgText) {
    scanPackageJson("package.json", pkgText, findings);
  }

  for (const raw of extraFiles) {
    if (typeof raw !== "string" || !raw.endsWith("package.json")) {
      continue;
    }
    let norm: string;
    try {
      norm = posixRel(parseRelSegments(raw, "extra_files"));
    } catch {
      continue;
    }
    const text = readRelFileText(options.root, raw, state);
    if (text) {
      scanPackageJson(norm, text, findings);
    }
  }

  const changed = changedUnscannedFromExtras(extraFiles, state);

  return {
    ok: true,
    findings: sortFindings(findings),
    warnings: [...new Set(walkWarnings)].slice(0, 32),
    skipped_symlinks: state.skippedSymlinks,
    excluded_dirs_with_sources: state.excludedDirsWithSources,
    changed_unscanned_files: changed,
  };
}