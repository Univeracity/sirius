import fs from "node:fs";
import path from "node:path";
import ts from "typescript";
import {
  isTestTsPath,
  joinUnderRoot,
  parseRelSegments,
  posixRel,
} from "./fs.js";
import {
  makeConfinedCompilerHost,
  makeConfinedParseHost,
  readFileConfined,
  typescriptPathFromRel,
  workspaceDisplayRelFromPath,
  withWorkspacePackagePaths,
  workspaceFsBase,
  workspaceRootAbs,
  type ConfinedHostState,
} from "./host.js";
import {
  buildWorkspaceModuleResolutions,
  expandEntryTarget,
  findNearestTsconfig,
  resolveTsconfigTargets,
} from "./tsconfig.js";
import { compactSignature } from "./sigs.js";

export interface ImpactTarget {
  name: string;
  file: string;
  line: number;
  qualified_name?: string;
  signature?: string;
}

export interface ReferenceDeclaration {
  line: number;
  signature: string;
}

export interface ImpactReference {
  file: string;
  line: number;
  column: number;
  enclosing_symbol: string | null;
  declaration: ReferenceDeclaration | null;
  snippet: string;
  is_test: boolean;
  provenance: "compiler_verified";
}

export interface ImpactSuccess {
  ok: true;
  provenance: "compiler_verified";
  cold_start_ms: number;
  references: ImpactReference[];
  warnings: string[];
}

export interface ImpactFailure {
  ok: false;
  message: string;
}

export type ImpactResult = ImpactSuccess | ImpactFailure;

export interface RunImpactOptions {
  root: string;
  target: ImpactTarget;
  strict_provenance?: boolean;
}

function pathHasNodeModulesSegment(fileName: string): boolean {
  return fileName.replace(/\\/g, "/").split("/").some((s) => s === "node_modules");
}

function sourceFileForRel(
  program: ts.Program,
  root: string,
  rel: string,
): ts.SourceFile | undefined {
  const want = rel.replace(/\\/g, "/");
  for (const sf of program.getSourceFiles()) {
    if (pathHasNodeModulesSegment(sf.fileName)) {
      continue;
    }
    const r = relPathFromAbs(root, sf.fileName);
    if (r === want) {
      return sf;
    }
  }
  return undefined;
}

function isImportReference(token: ts.Node): boolean {
  let cur: ts.Node | undefined = token;
  while (cur) {
    if (
      ts.isImportSpecifier(cur) ||
      ts.isImportClause(cur) ||
      ts.isImportDeclaration(cur) ||
      ts.isNamespaceImport(cur)
    ) {
      return true;
    }
    cur = cur.parent;
  }
  return false;
}

function relPathFromAbs(root: string, absPath: string): string | null {
  return workspaceDisplayRelFromPath(root, absPath);
}

function unresolved(message: string): ImpactFailure {
  return { ok: false, message: `workspace_unresolved: ${message}` };
}

type ParsedTargetResult = { parsed: ts.ParsedCommandLine } | { error: string };

interface WarmTsProject {
  targetRel: string;
  rootNames: string[];
  compilerHost: ts.CompilerHost;
  languageService: ts.LanguageService;
  scriptVersions: Map<string, number>;
}

interface TargetSearchPlan {
  names: Set<string>;
  needsFallback: boolean;
  scannedFiles: Set<string>;
  fileTexts: Map<string, string>;
  parsedAsts: Map<string, ts.SourceFile>;
}

function parseConfigTarget(
  root: string,
  targetRel: string,
  state: ConfinedHostState,
  parsedCache?: Map<string, ParsedTargetResult>,
): ParsedTargetResult {
  const cached = parsedCache?.get(targetRel);
  if (cached) {
    return cached;
  }
  const configTsAbs = typescriptPathFromRel(root, targetRel);
  const stubOpts: ts.CompilerOptions = { noEmit: true };
  const readResult = ts.readConfigFile(configTsAbs, (p) =>
    readFileConfined(root, p, stubOpts, state),
  );
  if (readResult.error) {
    const errRes: ParsedTargetResult = {
      error: ts.flattenDiagnosticMessageText(readResult.error.messageText, "\n"),
    };
    parsedCache?.set(targetRel, errRes);
    return errRes;
  }
  const host = makeConfinedParseHost(root, state, stubOpts);
  const parsed = ts.parseJsonConfigFileContent(
    readResult.config,
    host,
    path.dirname(configTsAbs),
  );
  const okRes: ParsedTargetResult = { parsed };
  parsedCache?.set(targetRel, okRes);
  return okRes;
}

function tsconfigRelFromProjectReference(
  root: string,
  configDirAbs: string,
  ref: ts.ProjectReference,
): string | null {
  const absRef = path.resolve(configDirAbs, ref.path);
  let configPath = absRef;
  if (!configPath.endsWith(".json")) {
    configPath = path.join(absRef, "tsconfig.json");
  }
  return relPathFromAbs(root, configPath);
}

function workspaceReferencedSourceRootNames(
  root: string,
  ownerTsconfigRel: string,
  state: ConfinedHostState,
  parsedCache?: Map<string, ParsedTargetResult>,
): string[] {
  const extra: string[] = [];
  const seen = new Set<string>([ownerTsconfigRel]);
  const stack: string[] = [ownerTsconfigRel];
  while (stack.length > 0) {
    const tsconfigRel = stack.pop()!;
    const parsedOrErr = parseConfigTarget(root, tsconfigRel, state, parsedCache);
    if ("error" in parsedOrErr) {
      continue;
    }
    const configAbs = joinUnderRoot(root, tsconfigRel);
    const configDir = path.dirname(configAbs);
    for (const ref of parsedOrErr.parsed.projectReferences ?? []) {
      const refRel = tsconfigRelFromProjectReference(root, configDir, ref);
      if (!refRel || seen.has(refRel)) {
        continue;
      }
      seen.add(refRel);
      const refParsed = parseConfigTarget(root, refRel, state, parsedCache);
      if ("error" in refParsed) {
        continue;
      }
      for (const fn of refParsed.parsed.fileNames) {
        if (!pathHasNodeModulesSegment(fn)) {
          extra.push(fn);
        }
      }
      stack.push(refRel);
    }
  }
  return extra;
}

function createLanguageServiceProject(
  root: string,
  targetRel: string,
  state: ConfinedHostState,
  documentRegistry: ts.DocumentRegistry,
  parsedCache?: Map<string, ParsedTargetResult>,
): { project: WarmTsProject } | { error: string } {
  const parsedOrErr = parseConfigTarget(root, targetRel, state, parsedCache);
  if ("error" in parsedOrErr) {
    return { error: parsedOrErr.error };
  }
  const { parsed } = parsedOrErr;
  const projectRefs = parsed.projectReferences ?? [];
  const rootNames = [
    ...new Set([
      ...parsed.fileNames,
      ...(projectRefs.length > 0
        ? workspaceReferencedSourceRootNames(root, targetRel, state, parsedCache)
        : []),
    ]),
  ];
  const relaxCompositeForRefs = projectRefs.length > 0;
  const compilerOptions = withWorkspacePackagePaths(
    root,
    {
      ...parsed.options,
      noEmit: true,
      ...(relaxCompositeForRefs
        ? { composite: false, declaration: false }
        : {}),
    },
    state.workspaceResolutions,
  );
  const compilerHost = makeConfinedCompilerHost(root, compilerOptions, state);
  const scriptVersions = new Map<string, number>();
  const rootAbs = workspaceRootAbs(root);

  const lsHost: ts.LanguageServiceHost = {
    getCompilationSettings: () => compilerOptions,
    getScriptFileNames: () => rootNames,
    getScriptVersion: (fileName) => String(scriptVersions.get(fileName) ?? 1),
    getScriptSnapshot: (fileName) => {
      const text = compilerHost.readFile(fileName);
      return text !== undefined ? ts.ScriptSnapshot.fromString(text) : undefined;
    },
    getCurrentDirectory: () => rootAbs,
    getDefaultLibFileName: (opts) => ts.getDefaultLibFilePath(opts),
    fileExists: compilerHost.fileExists,
    readFile: compilerHost.readFile,
    readDirectory: compilerHost.readDirectory,
    directoryExists: compilerHost.directoryExists,
    getDirectories: compilerHost.getDirectories,
    realpath: compilerHost.realpath,
    resolveModuleNameLiterals: compilerHost.resolveModuleNameLiterals
      ? (moduleLiterals, containingFile, redirectedReference, options, containingSourceFile, reusedNames) =>
          compilerHost.resolveModuleNameLiterals!(
            moduleLiterals,
            containingFile,
            redirectedReference,
            options,
            containingSourceFile,
            reusedNames,
          )
      : undefined,
  };

  const languageService = ts.createLanguageService(lsHost, documentRegistry);
  return {
    project: {
      targetRel,
      rootNames,
      compilerHost,
      languageService,
      scriptVersions,
    },
  };
}

function posixDir(rel: string): string {
  const norm = rel.replace(/\\/g, "/");
  const idx = norm.lastIndexOf("/");
  return idx < 0 ? "" : norm.slice(0, idx);
}

function parsedIncludesTargetFile(
  root: string,
  parsed: ts.ParsedCommandLine,
  fileRel: string,
): boolean {
  const want = fileRel.replace(/\\/g, "/");
  return parsed.fileNames.some((fn) => relPathFromAbs(root, fn) === want);
}

function moduleExportNameText(
  node: ts.ModuleExportName | undefined,
): string | undefined {
  if (!node) {
    return undefined;
  }
  if (ts.isIdentifier(node) || ts.isStringLiteral(node)) {
    return node.text;
  }
  return undefined;
}

function unwrapAliasExpression(expr: ts.Expression): ts.Expression {
  let cur = expr;
  while (true) {
    if (
      ts.isParenthesizedExpression(cur) ||
      ts.isAsExpression(cur) ||
      ts.isTypeAssertionExpression(cur) ||
      ts.isSatisfiesExpression(cur) ||
      ts.isNonNullExpression(cur)
    ) {
      cur = cur.expression;
      continue;
    }
    return cur;
  }
}

function hasModifier(node: ts.Node, kind: ts.SyntaxKind): boolean {
  if (!ts.canHaveModifiers(node)) {
    return false;
  }
  return (ts.getModifiers(node) ?? []).some((m) => m.kind === kind);
}

function entityNameRightmostText(name: ts.EntityName): string {
  return ts.isQualifiedName(name) ? name.right.text : name.text;
}

function isModuleExportsExpr(expr: ts.Expression): boolean {
  return (
    ts.isPropertyAccessExpression(expr) &&
    ts.isIdentifier(expr.expression) &&
    expr.expression.text === "module" &&
    expr.name.text === "exports"
  );
}

function isRequireCall(expr: ts.Expression): boolean {
  const unwrapped = unwrapAliasExpression(expr);
  return (
    ts.isCallExpression(unwrapped) &&
    ts.isIdentifier(unwrapped.expression) &&
    unwrapped.expression.text === "require"
  );
}

function isRequireChain(expr: ts.Expression): boolean {
  const unwrapped = unwrapAliasExpression(expr);
  if (isRequireCall(unwrapped)) {
    return true;
  }
  if (
    ts.isPropertyAccessExpression(unwrapped) ||
    ts.isElementAccessExpression(unwrapped)
  ) {
    return isRequireChain(unwrapped.expression);
  }
  return false;
}

function exprDirectlyReferencesAnyName(
  expr: ts.Expression,
  names: ReadonlySet<string>,
): boolean {
  const unwrapped = unwrapAliasExpression(expr);
  if (ts.isIdentifier(unwrapped)) {
    return names.has(unwrapped.text);
  }
  if (ts.isPropertyAccessExpression(unwrapped)) {
    return names.has(unwrapped.name.text);
  }
  if (ts.isElementAccessExpression(unwrapped)) {
    const arg = unwrapped.argumentExpression;
    return !arg || !ts.isStringLiteral(arg) || names.has(arg.text);
  }
  return false;
}

function scanSourceFileForTargetAliases(
  sf: ts.SourceFile,
  names: Set<string>,
): { changed: boolean; needsFallback: boolean } {
  const parseDiags = (
    sf as ts.SourceFile & { parseDiagnostics?: readonly ts.Diagnostic[] }
  ).parseDiagnostics;
  if (parseDiags && parseDiags.length > 0) {
    return { changed: false, needsFallback: true };
  }

  let changed = false;
  let needsFallback = false;
  const addName = (n: string | undefined): void => {
    if (n && !names.has(n)) {
      names.add(n);
      changed = true;
    }
  };

  const visit = (node: ts.Node): void => {
    if (needsFallback) {
      return;
    }
    if (ts.isImportSpecifier(node)) {
      const orig = moduleExportNameText(node.propertyName) ?? node.name.text;
      if (names.has(orig)) {
        addName(node.name.text);
      }
      return;
    }
    if (ts.isExportSpecifier(node)) {
      const orig =
        moduleExportNameText(node.propertyName) ??
        moduleExportNameText(node.name);
      const alias = moduleExportNameText(node.name);
      if (orig && names.has(orig) && alias) {
        if (alias === "default") {
          needsFallback = true;
        } else {
          addName(alias);
        }
      }
      return;
    }
    // In JS files, `const { a: b } = require(...)` and `const b = require(...).a`
    // (or `require(...)["a"]`) bind `b` as a TypeScript Alias symbol. Scope strictly
    // to `require(...)` initializers so ordinary TS/JS assignments cannot snowball
    // unrelated local variable names across the workspace.
    if (ts.isVariableDeclaration(node) && node.initializer) {
      const init = unwrapAliasExpression(node.initializer);
      if (ts.isObjectBindingPattern(node.name) && isRequireChain(init)) {
        const visitBinding = (pattern: ts.ObjectBindingPattern): void => {
          for (const el of pattern.elements) {
            if (el.propertyName && ts.isIdentifier(el.name)) {
              const prop = el.propertyName;
              const orig =
                ts.isIdentifier(prop) || ts.isStringLiteral(prop)
                  ? prop.text
                  : undefined;
              if (orig && names.has(orig)) {
                addName(el.name.text);
              }
            } else if (ts.isObjectBindingPattern(el.name)) {
              visitBinding(el.name);
            }
          }
        };
        visitBinding(node.name);
      } else if (ts.isIdentifier(node.name)) {
        if (
          ts.isPropertyAccessExpression(init) &&
          isRequireChain(init.expression) &&
          names.has(init.name.text)
        ) {
          addName(node.name.text);
        } else if (
          ts.isElementAccessExpression(init) &&
          isRequireChain(init.expression) &&
          init.argumentExpression &&
          ts.isStringLiteral(init.argumentExpression) &&
          names.has(init.argumentExpression.text)
        ) {
          addName(node.name.text);
        }
      }
    }
    if (ts.isImportEqualsDeclaration(node)) {
      if (
        ts.isEntityName(node.moduleReference) &&
        names.has(entityNameRightmostText(node.moduleReference))
      ) {
        addName(node.name.text);
      }
      return;
    }
    if (ts.isExportAssignment(node)) {
      if (exprDirectlyReferencesAnyName(node.expression, names)) {
        needsFallback = true;
      }
      return;
    }
    if (
      (ts.isFunctionDeclaration(node) ||
        ts.isClassDeclaration(node) ||
        ts.isInterfaceDeclaration(node)) &&
      node.name &&
      names.has(node.name.text) &&
      hasModifier(node, ts.SyntaxKind.ExportKeyword) &&
      hasModifier(node, ts.SyntaxKind.DefaultKeyword)
    ) {
      needsFallback = true;
      return;
    }
    if (
      ts.isBinaryExpression(node) &&
      node.operatorToken.kind === ts.SyntaxKind.EqualsToken
    ) {
      const lhs = unwrapAliasExpression(node.left);
      const rhs = unwrapAliasExpression(node.right);
      if (isModuleExportsExpr(lhs)) {
        if (exprDirectlyReferencesAnyName(rhs, names)) {
          needsFallback = true;
          return;
        }
        if (ts.isObjectLiteralExpression(rhs)) {
          for (const prop of rhs.properties) {
            if (
              ts.isPropertyAssignment(prop) &&
              exprDirectlyReferencesAnyName(prop.initializer, names)
            ) {
              if (
                ts.isIdentifier(prop.name) ||
                ts.isStringLiteral(prop.name)
              ) {
                addName(prop.name.text);
              } else {
                needsFallback = true;
                return;
              }
            }
          }
        }
      } else if (ts.isPropertyAccessExpression(lhs)) {
        const base = unwrapAliasExpression(lhs.expression);
        if (
          ((ts.isIdentifier(base) && base.text === "exports") ||
            isModuleExportsExpr(base)) &&
          exprDirectlyReferencesAnyName(rhs, names)
        ) {
          addName(lhs.name.text);
        }
      }
    }
    ts.forEachChild(node, visit);
  };

  visit(sf);
  return { changed, needsFallback };
}

function textMentionsAnyNameOrUnicodeEscape(
  txt: string,
  names: Iterable<string>,
): boolean {
  if (txt.includes("\\u")) {
    return true;
  }
  for (const n of names) {
    if (n && txt.includes(n)) {
      return true;
    }
  }
  return false;
}

const MAX_ALIAS_CLOSURE_PASSES = 32;

function runAliasClosure(plan: TargetSearchPlan): boolean {
  if (plan.needsFallback) {
    return false;
  }
  const initialSize = plan.names.size;
  let lastChanged = false;

  for (let pass = 0; pass < MAX_ALIAS_CLOSURE_PASSES; pass++) {
    let changed = false;
    const currentNames = [...plan.names];
    for (const [abs, txt] of plan.fileTexts) {
      if (
        !txt.includes("import") &&
        !txt.includes("export") &&
        !txt.includes("require")
      ) {
        continue;
      }
      if (!textMentionsAnyNameOrUnicodeEscape(txt, currentNames)) {
        continue;
      }
      let sf = plan.parsedAsts.get(abs);
      if (!sf) {
        sf = ts.createSourceFile(abs, txt, ts.ScriptTarget.Latest, false);
        plan.parsedAsts.set(abs, sf);
      }
      const res = scanSourceFileForTargetAliases(sf, plan.names);
      if (res.needsFallback) {
        plan.needsFallback = true;
        return true;
      }
      if (res.changed) {
        changed = true;
      }
    }
    lastChanged = changed;
    if (!changed) {
      break;
    }
  }

  if (lastChanged) {
    // Fixed point did not converge within MAX_ALIAS_CLOSURE_PASSES: fail safe.
    plan.needsFallback = true;
    return true;
  }
  return plan.names.size > initialSize;
}

function buildTargetSearchPlan(
  root: string,
  target: ImpactTarget,
  parsedByTarget: Map<string, ts.ParsedCommandLine>,
  state: ConfinedHostState,
  parsedCache?: Map<string, ParsedTargetResult>,
): TargetSearchPlan {
  const stubOpts: ts.CompilerOptions = { noEmit: true };
  const fileTexts = new Map<string, string>();
  const scannedFiles = new Set<string>();

  const ingestFile = (abs: string): void => {
    if (pathHasNodeModulesSegment(abs) || scannedFiles.has(abs)) {
      return;
    }
    if (relPathFromAbs(root, abs) === null) {
      return;
    }
    scannedFiles.add(abs);
    const txt = readFileConfined(root, abs, stubOpts, state);
    if (txt) {
      fileTexts.set(abs, txt);
    }
  };

  for (const [targetRel, parsed] of parsedByTarget) {
    for (const abs of parsed.fileNames) {
      ingestFile(abs);
    }
    if (parsed.projectReferences && parsed.projectReferences.length > 0) {
      for (const abs of workspaceReferencedSourceRootNames(
        root,
        targetRel,
        state,
        parsedCache,
      )) {
        ingestFile(abs);
      }
    }
  }

  const plan: TargetSearchPlan = {
    names: new Set<string>([target.name]),
    needsFallback: false,
    scannedFiles,
    fileTexts,
    parsedAsts: new Map<string, ts.SourceFile>(),
  };
  runAliasClosure(plan);
  return plan;
}

function expandSearchPlanFromProgram(
  plan: TargetSearchPlan,
  program: ts.Program,
  root: string,
): boolean {
  if (plan.needsFallback) {
    return false;
  }
  let addedFiles = false;
  for (const sf of program.getSourceFiles()) {
    if (
      pathHasNodeModulesSegment(sf.fileName) ||
      plan.scannedFiles.has(sf.fileName)
    ) {
      continue;
    }
    if (relPathFromAbs(root, sf.fileName) === null) {
      continue;
    }
    plan.scannedFiles.add(sf.fileName);
    plan.fileTexts.set(sf.fileName, sf.text);
    plan.parsedAsts.set(sf.fileName, sf);
    addedFiles = true;
  }
  if (!addedFiles) {
    return false;
  }
  return runAliasClosure(plan);
}

function programMightReferenceTarget(
  root: string,
  targetRel: string,
  parsed: ts.ParsedCommandLine,
  target: ImpactTarget,
  plan: TargetSearchPlan,
  state: ConfinedHostState,
  parsedCache?: Map<string, ParsedTargetResult>,
): boolean {
  if (plan.needsFallback) {
    return true;
  }
  if (parsedIncludesTargetFile(root, parsed, target.file)) {
    return true;
  }
  const stubOpts: ts.CompilerOptions = { noEmit: true };
  const targetWant = target.file.replace(/\\/g, "/");
  const candidateFiles =
    parsed.projectReferences && parsed.projectReferences.length > 0
      ? [
          ...parsed.fileNames,
          ...workspaceReferencedSourceRootNames(
            root,
            targetRel,
            state,
            parsedCache,
          ),
        ]
      : parsed.fileNames;

  for (const abs of candidateFiles) {
    if (pathHasNodeModulesSegment(abs)) {
      continue;
    }
    const rel = relPathFromAbs(root, abs);
    if (rel === null) {
      continue;
    }
    if (rel === targetWant) {
      return true;
    }
    const text =
      plan.fileTexts.get(abs) ?? readFileConfined(root, abs, stubOpts, state);
    if (!text) {
      continue;
    }
    if (textMentionsAnyNameOrUnicodeEscape(text, plan.names)) {
      return true;
    }
  }
  return false;
}

function parseAndValidateSelectedTargets(
  root: string,
  selectedTargets: string[],
  state: ConfinedHostState,
  parsedCache: Map<string, ParsedTargetResult>,
): { parsedByTarget: Map<string, ts.ParsedCommandLine> } | { error: string } {
  const parsedByTarget = new Map<string, ts.ParsedCommandLine>();
  for (const targetRel of selectedTargets) {
    const parsedOrErr = parseConfigTarget(root, targetRel, state, parsedCache);
    if ("error" in parsedOrErr) {
      return { error: `${targetRel}: ${parsedOrErr.error}` };
    }
    for (const diag of parsedOrErr.parsed.errors) {
      const msg = ts.flattenDiagnosticMessageText(diag.messageText, "\n");
      if (
        msg.includes("No inputs were found in config file") ||
        msg.includes("Unknown compiler option")
      ) {
        continue;
      }
      return { error: `${targetRel}: ${msg}` };
    }
    parsedByTarget.set(targetRel, parsedOrErr.parsed);
  }
  return { parsedByTarget };
}

function refsToImpact(
  root: string,
  program: ts.Program,
  refs: ts.ReferenceEntry[],
): ImpactReference[] {
  const out: ImpactReference[] = [];
  const dedupe = new Map<string, ImpactReference>();
  for (const ref of refs) {
    const absFile = ref.fileName;
    if (isExternalReference(root, absFile)) {
      continue;
    }
    const relFile = relPathFromAbs(root, absFile);
    if (!relFile) {
      continue;
    }
    const sf =
      program.getSourceFile(absFile) ??
      sourceFileForRel(program, root, relFile);
    if (!sf) {
      continue;
    }
    const span = ref.textSpan;
    const startPos = span.start;
    const startLc = sf.getLineAndCharacterOfPosition(startPos);
    const line = startLc.line + 1;
    const column = startLc.character + 1;
    const key = `${relFile}:${line}:${column}`;
    if (dedupe.has(key)) {
      continue;
    }
    const token = tokenAtPosition(sf, startPos);
    if (isImportReference(token)) {
      continue;
    }
    const encDecl = enclosingDeclaration(token, sf);
    const encName = enclosingSymbolName(encDecl, sf);
    const declaration =
      encDecl && !ts.isSourceFile(encDecl)
        ? {
            line:
              sf.getLineAndCharacterOfPosition(encDecl.getStart(sf)).line + 1,
            signature: compactSignature(encDecl, sf),
          }
        : null;
    const fileName = path.posix.basename(relFile);
    dedupe.set(key, {
      file: relFile,
      line,
      column,
      enclosing_symbol: encName,
      declaration,
      snippet: lineSnippet(sf, line),
      is_test: isTestTsPath(relFile, fileName),
      provenance: "compiler_verified",
    });
  }
  return [...dedupe.values()].sort(sortReferences);
}

function tokenAtPosition(sourceFile: ts.SourceFile, position: number): ts.Node {
  let token: ts.Node = sourceFile;
  outer: while (true) {
    for (const child of token.getChildren(sourceFile)) {
      if (position >= child.getStart(sourceFile) && position < child.getEnd()) {
        token = child;
        continue outer;
      }
    }
    return token;
  }
}


function targetExportSymbol(
  program: ts.Program,
  targetSf: ts.SourceFile,
  ident: ts.Identifier,
): ts.Symbol | undefined {
  const checker = program.getTypeChecker();
  const sym = checker.getSymbolAtLocation(ident);
  if (!sym) {
    return undefined;
  }
  return sym.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(sym) : sym;
}

function declarationMatchKeys(
  decls: ts.Declaration[] | undefined,
  root: string,
): Set<string> {
  const keys = new Set<string>();
  for (const d of decls ?? []) {
    const sf = d.getSourceFile();
    const absFile = sf.fileName;
    const start = d.getStart(sf);
    const end = d.getEnd();
    const span = `${d.kind}:${start}:${end}`;
    keys.add(`${absFile}:${span}`);
    const rel = relPathFromAbs(root, absFile);
    if (rel) {
      keys.add(`${rel}:${span}`);
    }
  }
  return keys;
}

function declarationNameKeys(
  decls: ts.Declaration[] | undefined,
  root: string,
): Set<string> {
  const keys = new Set<string>();
  const addNode = (id: ts.Node | undefined): void => {
    if (!id) {
      return;
    }
    const sf = id.getSourceFile();
    const absFile = sf.fileName;
    const start = id.getStart(sf);
    keys.add(`${absFile}:${start}`);
    const rel = relPathFromAbs(root, absFile);
    if (rel) {
      keys.add(`${rel}:${start}`);
    }
  };
  for (const decl of decls ?? []) {
    if (ts.isExportSpecifier(decl) && decl.propertyName) {
      addNode(decl.propertyName);
    }
    const nameNode = (decl as { name?: ts.Identifier }).name;
    if (nameNode) {
      addNode(nameNode);
    }
  }
  return keys;
}

function isDeclarationNameIdentifier(
  node: ts.Identifier,
  targetCanon: ts.Symbol,
  root: string,
  precomputedKeys?: Set<string>,
): boolean {
  const keys =
    precomputedKeys ?? declarationNameKeys(targetCanon.declarations, root);
  const sf = node.getSourceFile();
  const start = node.getStart(sf);
  if (keys.has(`${sf.fileName}:${start}`)) {
    return true;
  }
  const rel = relPathFromAbs(root, sf.fileName);
  return rel !== null && keys.has(`${rel}:${start}`);
}

function isRenamedExportAliasIdentifier(node: ts.Identifier): boolean {
  const parent = node.parent;
  if (!parent || !ts.isExportSpecifier(parent)) {
    return false;
  }
  const named = parent.parent;
  if (!named || !ts.isNamedExports(named)) {
    return false;
  }
  const exportDecl = named.parent;
  if (!exportDecl || !ts.isExportDeclaration(exportDecl)) {
    return false;
  }
  return Boolean(parent.propertyName && node === parent.name);
}

function shouldEmitUsageReference(
  program: ts.Program,
  ref: ts.ReferenceEntry,
  targetCanon: ts.Symbol | undefined,
  root: string,
  defNameKeys?: Set<string>,
): boolean {
  if (!targetCanon) {
    return true;
  }
  const sf = program.getSourceFile(ref.fileName);
  if (!sf) {
    return true;
  }
  // Ensure parent pointers are bound on SourceFiles created with setParentNodes=false.
  program.getTypeChecker();
  const token = tokenAtPosition(sf, ref.textSpan.start);
  if (!ts.isIdentifier(token)) {
    return true;
  }
  if (isDeclarationNameIdentifier(token, targetCanon, root, defNameKeys)) {
    return false;
  }
  if (isRenamedExportAliasIdentifier(token)) {
    return false;
  }
  return true;
}

function collectUsageRefsForTargetSymbol(
  program: ts.Program,
  targetCanon: ts.Symbol,
  root: string,
  filterNames?: ReadonlySet<string>,
): ts.ReferenceEntry[] {
  const checker = program.getTypeChecker();
  const defKeys = declarationMatchKeys(targetCanon.declarations, root);
  const defNameKeys = declarationNameKeys(targetCanon.declarations, root);
  const out: ts.ReferenceEntry[] = [];
  for (const sf of program.getSourceFiles()) {
    if (sf.isDeclarationFile || pathHasNodeModulesSegment(sf.fileName)) {
      continue;
    }
    if (relPathFromAbs(root, sf.fileName) === null) {
      continue;
    }
    if (
      filterNames &&
      !textMentionsAnyNameOrUnicodeEscape(sf.text, filterNames)
    ) {
      continue;
    }
    const visit = (node: ts.Node): void => {
      if (
        ts.isIdentifier(node) &&
        (!filterNames || filterNames.has(node.text)) &&
        !isImportReference(node)
      ) {
        const sym = checker.getSymbolAtLocation(node);
        if (!sym) {
          ts.forEachChild(node, visit);
          return;
        }
        let resolved = sym;
        if (sym.flags & ts.SymbolFlags.Alias) {
          try {
            resolved = checker.getAliasedSymbol(sym);
          } catch {
            resolved = sym;
          }
          // In CommonJS JS, `const x = require("./mod")["prop"]` binds `x` as an alias
          // to the module SourceFile symbol instead of the exported member. Resolve the
          // string-literal property on the module's exports so bracket-require aliases work
          // regardless of declaration byte offset (without conflating `import * as ns`).
          const varDecl = sym.declarations?.find(ts.isVariableDeclaration);
          if (
            varDecl?.initializer &&
            ts.isElementAccessExpression(varDecl.initializer) &&
            ts.isStringLiteralLike(varDecl.initializer.argumentExpression) &&
            resolved.declarations?.some(ts.isSourceFile)
          ) {
            const propName = varDecl.initializer.argumentExpression.text;
            const modExports = checker.getExportsOfModule(resolved);
            const member = modExports.find((m) => m.name === propName);
            if (member) {
              resolved =
                member.flags & ts.SymbolFlags.Alias
                  ? checker.getAliasedSymbol(member)
                  : member;
            }
          }
        }
        const decl = resolved.declarations?.[0];
        if (!decl || ts.isSourceFile(decl)) {
          ts.forEachChild(node, visit);
          return;
        }
        const declSf = decl.getSourceFile();
        const span = `${decl.kind}:${decl.getStart(declSf)}:${decl.getEnd()}`;
        const declKey = `${declSf.fileName}:${span}`;
        const declRel = relPathFromAbs(root, declSf.fileName);
        const declRelKey = declRel ? `${declRel}:${span}` : "";
        if (
          (defKeys.has(declKey) || defKeys.has(declRelKey)) &&
          !isDeclarationNameIdentifier(node, targetCanon, root, defNameKeys) &&
          !isRenamedExportAliasIdentifier(node)
        ) {
          out.push({
            fileName: sf.fileName,
            textSpan: { start: node.getStart(), length: node.getWidth() },
            contextSpan: { start: 0, length: 0 },
            isWriteAccess: false,
            isDefinition: false,
            isInString: false,
          } as unknown as ts.ReferenceEntry);
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(sf);
  }
  return out;
}

function declaredNameNode(node: ts.Node): ts.Identifier | undefined {
  if (
    ts.isFunctionDeclaration(node) ||
    ts.isClassDeclaration(node) ||
    ts.isInterfaceDeclaration(node) ||
    ts.isTypeAliasDeclaration(node) ||
    ts.isEnumDeclaration(node) ||
    ts.isModuleDeclaration(node)
  ) {
    if (node.name && ts.isIdentifier(node.name)) {
      return node.name;
    }
  }
  if (
    ts.isMethodDeclaration(node) ||
    ts.isGetAccessor(node) ||
    ts.isSetAccessor(node) ||
    ts.isPropertyDeclaration(node)
  ) {
    if (node.name && ts.isIdentifier(node.name)) {
      return node.name;
    }
  }
  if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name)) {
    return node.name;
  }
  if (ts.isIdentifier(node)) {
    return node;
  }
  return undefined;
}

function locateIdentifierAtLine(
  sourceFile: ts.SourceFile,
  line1: number,
  name: string,
): ts.Identifier | undefined {
  let found: ts.Identifier | undefined;

  const visit = (node: ts.Node): void => {
    if (found) {
      return;
    }
  const declLike =
      ts.isFunctionDeclaration(node) ||
      ts.isClassDeclaration(node) ||
      ts.isInterfaceDeclaration(node) ||
      ts.isTypeAliasDeclaration(node) ||
      ts.isEnumDeclaration(node) ||
      ts.isMethodDeclaration(node) ||
      ts.isGetAccessor(node) ||
      ts.isSetAccessor(node) ||
      ts.isVariableDeclaration(node);
    if (declLike) {
      const id = declaredNameNode(node);
      if (id && id.text === name) {
        const declPos = node.getStart(sourceFile);
        const idPos = id.getStart(sourceFile);
        const declLine =
          sourceFile.getLineAndCharacterOfPosition(declPos).line + 1;
        const idLine = sourceFile.getLineAndCharacterOfPosition(idPos).line + 1;
        if (declLine === line1 || idLine === line1) {
          found = id;
          return;
        }
      }
    }
    if (ts.isIdentifier(node) && node.text === name) {
      const { line } = sourceFile.getLineAndCharacterOfPosition(
        node.getStart(sourceFile),
      );
      if (line + 1 === line1) {
        found = node;
        return;
      }
    }
    ts.forEachChild(node, visit);
  };

  visit(sourceFile);
  return found;
}

function enclosingDeclaration(
  node: ts.Node,
  sourceFile: ts.SourceFile,
): ts.Node | null {
  let cur: ts.Node | undefined = node.parent;
  while (cur) {
    if (ts.isSourceFile(cur)) {
      return null;
    }
    if (ts.isFunctionDeclaration(cur) && cur.name) {
      return cur;
    }
    if (ts.isMethodDeclaration(cur) || ts.isConstructorDeclaration(cur)) {
      return cur;
    }
    if (ts.isClassDeclaration(cur) && cur.name) {
      return cur;
    }
    if (ts.isInterfaceDeclaration(cur) && cur.name) {
      return cur;
    }
    if (ts.isArrowFunction(cur)) {
      cur = cur.parent;
      continue;
    }
    if (ts.isFunctionExpression(cur)) {
      const parent = cur.parent;
      if (ts.isVariableDeclaration(parent) || ts.isPropertyAssignment(parent)) {
        return cur;
      }
    }
    if (ts.isVariableDeclaration(cur)) {
      return cur;
    }
    cur = cur.parent;
  }
  return null;
}

function enclosingSymbolName(
  decl: ts.Node | null,
  sourceFile: ts.SourceFile,
): string | null {
  if (!decl) {
    return null;
  }
  if (ts.isConstructorDeclaration(decl)) {
    const parent = decl.parent;
    if (parent && ts.isClassDeclaration(parent) && parent.name) {
      return `${parent.name.text}.constructor`;
    }
    return "constructor";
  }
  if (
  (ts.isMethodDeclaration(decl) ||
      ts.isGetAccessor(decl) ||
      ts.isSetAccessor(decl)) &&
    ts.isIdentifier(decl.name)
  ) {
    const parent = decl.parent;
    if (parent && ts.isClassDeclaration(parent) && parent.name) {
      return `${parent.name.text}.${decl.name.text}`;
    }
    return decl.name.text;
  }
  const id = declaredNameNode(decl);
  if (id) {
    return id.text;
  }
  if (ts.isArrowFunction(decl) || ts.isFunctionExpression(decl)) {
    const parent = decl.parent;
    if (ts.isVariableDeclaration(parent) && ts.isIdentifier(parent.name)) {
      return parent.name.text;
    }
  }
  return null;
}

function isExternalReference(root: string, absFile: string): boolean {
  const norm = absFile.replace(/\\/g, "/");
  if (pathHasNodeModulesSegment(norm)) {
    return true;
  }
  const rel = relPathFromAbs(root, absFile);
  if (rel === null) {
    return true;
  }
  return false;
}

function lineSnippet(sourceFile: ts.SourceFile, line1: number): string {
  const lines = sourceFile.getFullText().split(/\r?\n/);
  const raw = lines[line1 - 1] ?? "";
  return raw.trim();
}

function sortReferences(a: ImpactReference, b: ImpactReference): number {
  if (a.file !== b.file) {
    return a.file.localeCompare(b.file);
  }
  if (a.line !== b.line) {
    return a.line - b.line;
  }
  return a.column - b.column;
}

function validateTargetFile(root: string, fileRel: string): string | null {
  let segs: string[];
  try {
    segs = parseRelSegments(fileRel, "target.file");
  } catch (exc) {
    return String(exc);
  }
  const rel = posixRel(segs);
  const abs = joinUnderRoot(root, rel);
  const segsUnder = rel.split("/").filter(Boolean);
  let cur = workspaceFsBase(root);
  for (let i = 0; i < segsUnder.length; i++) {
    const seg = segsUnder[i]!;
    cur = path.join(cur, seg);
    let st: fs.Stats;
    try {
      st = fs.lstatSync(cur);
    } catch {
      return `target file not found: ${rel}`;
    }
    if (st.isSymbolicLink()) {
      return `target file is symlinked: ${rel}`;
    }
    if (i < segsUnder.length - 1 && !st.isDirectory()) {
      return `target file not found: ${rel}`;
    }
  }
  try {
    const st = fs.lstatSync(abs);
    if (!st.isFile()) {
      return `target file is not a regular file: ${rel}`;
    }
  } catch {
    return `target file not found: ${rel}`;
  }
  return null;
}

export class ImpactWorkspaceSession {
  readonly root: string;
  readonly documentRegistry: ts.DocumentRegistry;
  hostState: ConfinedHostState;
  selectedTargets: string[] = [];
  resolveWarnings: string[] = [];
  parsedCache = new Map<string, ParsedTargetResult>();
  parsedByTarget = new Map<string, ts.ParsedCommandLine>();
  projects = new Map<string, WarmTsProject>();
  private initialized = false;
  private configFingerprints = new Map<string, string>();
  private sourceFingerprints = new Map<string, string>();

  constructor(root: string) {
    this.root = root;
    this.documentRegistry = ts.createDocumentRegistry(
      true,
      workspaceRootAbs(root),
    );
    this.hostState = this.freshHostState();
  }

  private freshHostState(): ConfinedHostState {
    return {
      warnings: [],
      workspaceResolutions: buildWorkspaceModuleResolutions(this.root),
      sourceFileCache: new Map(),
      fileTextCache: new Map(),
      dirExistsCache: new Map(),
      realpathCache: new Map(),
    };
  }

  private statFingerprint(relPosix: string): string | null {
    try {
      const abs = joinUnderRoot(this.root, relPosix);
      const st = fs.lstatSync(abs, { bigint: true });
      if (st.isSymbolicLink() || !st.isFile()) {
        return null;
      }
      return `${st.mtimeNs}:${st.size}:${st.ino}`;
    } catch {
      return null;
    }
  }

  private snapshotFingerprints(): void {
    this.configFingerprints.clear();
    this.sourceFingerprints.clear();
    for (const rel of this.selectedTargets) {
      const fp = this.statFingerprint(rel);
      if (fp !== null) {
        this.configFingerprints.set(rel, fp);
      }
      const dir = posixDir(rel);
      const pkgRel = dir ? `${dir}/package.json` : "package.json";
      const pkgFp = this.statFingerprint(pkgRel);
      if (pkgFp !== null) {
        this.configFingerprints.set(pkgRel, pkgFp);
      }
    }
    for (const topCfg of ["package.json", "tsconfig.json", "pnpm-workspace.yaml"]) {
      const fp = this.statFingerprint(topCfg);
      if (fp !== null) {
        this.configFingerprints.set(topCfg, fp);
      }
    }
    for (const parsed of this.parsedByTarget.values()) {
      for (const fn of parsed.fileNames) {
        if (pathHasNodeModulesSegment(fn)) {
          continue;
        }
        const rel = relPathFromAbs(this.root, fn);
        if (rel === null) {
          continue;
        }
        const fp = this.statFingerprint(rel);
        if (fp !== null) {
          this.sourceFingerprints.set(fn, fp);
        }
      }
    }
  }

  reset(): void {
    for (const proj of this.projects.values()) {
      proj.languageService.dispose();
    }
    this.projects.clear();
    this.parsedCache.clear();
    this.parsedByTarget.clear();
    this.selectedTargets = [];
    this.resolveWarnings = [];
    this.configFingerprints.clear();
    this.sourceFingerprints.clear();
    this.membershipSignature = null;
    this.hostState = this.freshHostState();
    this.initialized = false;
  }

  dispose(): void {
    this.reset();
  }

  /**
   * Ensure workspace configs are loaded and incremental file versions reflect disk state.
   * Any config/package change or added/removed source file resets the session cleanly;
   * in-place edits to existing TS files bump only those files' scriptVersions.
   */
  ensureReady(): string | null {
    if (this.initialized) {
      let structuralChange = false;
      for (const [rel, prevFp] of this.configFingerprints) {
        if (this.statFingerprint(rel) !== prevFp) {
          structuralChange = true;
          break;
        }
      }
      if (!structuralChange) {
        // Re-check resolved target list and file membership quickly if any file disappeared
        for (const [fn, prevFp] of this.sourceFingerprints) {
          const rel = relPathFromAbs(this.root, fn);
          if (rel === null) {
            structuralChange = true;
            break;
          }
          const curFp = this.statFingerprint(rel);
          if (curFp === null) {
            structuralChange = true;
            break;
          }
          if (curFp !== prevFp) {
            this.sourceFingerprints.set(fn, curFp);
            this.hostState.fileTextCache?.delete(fn);
            const tsAbs = typescriptPathFromRel(this.root, rel);
            this.hostState.fileTextCache?.delete(tsAbs);
            for (const proj of this.projects.values()) {
              const prevVer = proj.scriptVersions.get(fn) ?? 1;
              proj.scriptVersions.set(fn, prevVer + 1);
              if (tsAbs !== fn) {
                const prevTsVer = proj.scriptVersions.get(tsAbs) ?? 1;
                proj.scriptVersions.set(tsAbs, prevTsVer + 1);
              }
            }
          }
        }
      }
      // Detect added or removed files by expanding each tsconfig's file list again.
      if (
        !structuralChange &&
        this.computeMembershipSignature() !== this.membershipSignature
      ) {
        structuralChange = true;
      }
      if (!structuralChange) {
        return null;
      }
      this.reset();
    }

    const resolved = resolveTsconfigTargets({ root: this.root });
    if (!resolved.ok) {
      return resolved.message;
    }
    this.selectedTargets = resolved.selected_targets;
    this.resolveWarnings = resolved.warnings;

    const validated = parseAndValidateSelectedTargets(
      this.root,
      this.selectedTargets,
      this.hostState,
      this.parsedCache,
    );
    if ("error" in validated) {
      return validated.error;
    }
    this.parsedByTarget = validated.parsedByTarget;
    this.snapshotFingerprints();
    this.membershipSignature = this.computeMembershipSignature();
    this.initialized = true;
    return null;
  }

  private membershipSignature: string | null = null;

  /**
   * Expand every selected tsconfig's file list again, without the session caches, so
   * files added anywhere an `include` glob reaches (including new directories) are
   * noticed. Returns null if any config can no longer be parsed.
   */
  private computeMembershipSignature(): string | null {
    const uncached: ConfinedHostState = {
      warnings: [],
      workspaceResolutions: this.hostState.workspaceResolutions,
    };
    const parts: string[] = [];
    for (const rel of this.selectedTargets) {
      const parsed = parseConfigTarget(this.root, rel, uncached);
      if ("error" in parsed) {
        return null;
      }
      const files = [...parsed.parsed.fileNames];
      if ((parsed.parsed.projectReferences ?? []).length > 0) {
        files.push(...workspaceReferencedSourceRootNames(this.root, rel, uncached));
      }
      parts.push(`${rel}\0${[...new Set(files)].sort().join("\0")}`);
    }
    return parts.join("\n");
  }

  /** Fingerprint every workspace source file a built program loaded, so edits to
   * files reached only through imports also invalidate the warm program. */
  trackProgramFiles(program: ts.Program): void {
    for (const sf of program.getSourceFiles()) {
      const fn = sf.fileName;
      if (this.sourceFingerprints.has(fn) || pathHasNodeModulesSegment(fn)) {
        continue;
      }
      const rel = relPathFromAbs(this.root, fn);
      if (rel === null) {
        continue;
      }
      const fp = this.statFingerprint(rel);
      if (fp !== null) {
        this.sourceFingerprints.set(fn, fp);
      }
    }
  }

  getOrCreateProject(
    targetRel: string,
  ): { project: WarmTsProject } | { error: string } {
    const existing = this.projects.get(targetRel);
    if (existing) {
      return { project: existing };
    }
    const created = createLanguageServiceProject(
      this.root,
      targetRel,
      this.hostState,
      this.documentRegistry,
      this.parsedCache,
    );
    if ("error" in created) {
      return created;
    }
    this.projects.set(targetRel, created.project);
    return created;
  }

  loadedTargets(): string[] {
    return [...this.projects.keys()].sort();
  }
}

function unresolvedTargetNotInProgram(file: string): ImpactResult {
  if (file.endsWith(".d.ts") || pathHasNodeModulesSegment(file)) {
    return unresolved(
      `external dependency or declaration file outside workspace sources: ${file} (Sirius impact only resolves workspace declarations)`,
    );
  }
  return unresolved(
    `target file is not part of any resolved TypeScript program: ${file}`,
  );
}

export function runImpactWithSession(
  session: ImpactWorkspaceSession,
  target: ImpactTarget,
): ImpactResult {
  const started = Date.now();
  const root = session.root;

  const fileErr = validateTargetFile(root, target.file);
  if (fileErr) {
    return unresolved(fileErr);
  }

  const readyErr = session.ensureReady();
  if (readyErr) {
    return unresolved(readyErr);
  }

  const hostState = session.hostState;
  const parsedByTarget = session.parsedByTarget;
  const nearest = findNearestTsconfig(root, target.file);
  const owningTsconfig = nearest.ok ? nearest.tsconfigRel : undefined;

  const owningTargets = new Set<string>();
  if (owningTsconfig) {
    let expandedOwning: string[];
    try {
      expandedOwning = expandEntryTarget(root, owningTsconfig);
    } catch (exc) {
      return unresolved(exc instanceof Error ? exc.message : String(exc));
    }
    let anyIncluded = false;
    let parsedAny = false;
    for (const candidateRel of expandedOwning) {
      owningTargets.add(candidateRel);
      const owningParsed = parseConfigTarget(
        root,
        candidateRel,
        hostState,
        session.parsedCache,
      );
      if (!("error" in owningParsed)) {
        parsedAny = true;
        if (parsedIncludesTargetFile(root, owningParsed.parsed, target.file)) {
          anyIncluded = true;
        }
      }
    }
    if (parsedAny && !anyIncluded) {
      return unresolvedTargetNotInProgram(target.file);
    }
  }

  const searchPlan = buildTargetSearchPlan(
    root,
    target,
    parsedByTarget,
    hostState,
    session.parsedCache,
  );

  const targetsToBuild: string[] = [];
  for (const targetRel of session.selectedTargets) {
    const parsed = parsedByTarget.get(targetRel);
    if (!parsed) {
      continue;
    }
    const isOwning =
      owningTargets.has(targetRel) &&
      parsedIncludesTargetFile(root, parsed, target.file);
    if (
      isOwning ||
      programMightReferenceTarget(
        root,
        targetRel,
        parsed,
        target,
        searchPlan,
        hostState,
        session.parsedCache,
      )
    ) {
      targetsToBuild.push(targetRel);
    }
  }

  const searchQueue =
    targetsToBuild.length > 0 ? [...targetsToBuild] : [...session.selectedTargets];
  const queuedTargets = new Set<string>(searchQueue);
  const enqueueNewlyMatchingTargets = (): void => {
    for (const targetRel of session.selectedTargets) {
      if (queuedTargets.has(targetRel)) {
        continue;
      }
      const parsed = parsedByTarget.get(targetRel);
      if (!parsed) {
        continue;
      }
      if (
        programMightReferenceTarget(
          root,
          targetRel,
          parsed,
          target,
          searchPlan,
          hostState,
          session.parsedCache,
        )
      ) {
        queuedTargets.add(targetRel);
        searchQueue.push(targetRel);
      }
    }
  };

  // Pick the primary tsconfig containing the target file (preferring nearest tsconfig).
  const primaryCandidates = [...searchQueue].sort((a, b) => {
    if (owningTsconfig) {
      if (a === owningTsconfig) return -1;
      if (b === owningTsconfig) return 1;
    }
    return a.localeCompare(b);
  });

  let primaryProject: WarmTsProject | undefined;
  let primaryProgram: ts.Program | undefined;
  let primarySf: ts.SourceFile | undefined;
  for (const candRel of primaryCandidates) {
    const parsed = parsedByTarget.get(candRel);
    if (!parsed || !parsedIncludesTargetFile(root, parsed, target.file)) {
      continue;
    }
    const res = session.getOrCreateProject(candRel);
    if ("error" in res) {
      return unresolved(`${candRel}: ${res.error}`);
    }
    const prog = res.project.languageService.getProgram();
    if (!prog) {
      return unresolved(`${candRel}: failed to build TypeScript program`);
    }
    session.trackProgramFiles(prog);
    if (expandSearchPlanFromProgram(searchPlan, prog, root)) {
      enqueueNewlyMatchingTargets();
    }
    const sf = sourceFileForRel(prog, root, target.file);
    if (sf) {
      primaryProject = res.project;
      primaryProgram = prog;
      primarySf = sf;
      break;
    }
  }

  if (!primaryProject || !primaryProgram || !primarySf) {
    return unresolvedTargetNotInProgram(target.file);
  }

  const primaryIdent = locateIdentifierAtLine(
    primarySf,
    target.line,
    target.name,
  );
  if (!primaryIdent) {
    return unresolved(
      `cannot locate symbol ${target.name} at ${target.file}:${target.line}`,
    );
  }
  const sharedTargetCanon = targetExportSymbol(
    primaryProgram,
    primarySf,
    primaryIdent,
  );
  const sharedDefNameKeys = sharedTargetCanon
    ? declarationNameKeys(sharedTargetCanon.declarations, root)
    : undefined;

  const mergeDedupe = new Map<string, ImpactReference>();
  const visitedPrograms: Array<{
    program: ts.Program;
    targetCanon: ts.Symbol;
  }> = [];
  let searchedAny = false;

  for (let qi = 0; qi < searchQueue.length; qi++) {
    const targetRel = searchQueue[qi]!;
    const projRes =
      targetRel === primaryProject.targetRel
        ? { project: primaryProject }
        : session.getOrCreateProject(targetRel);
    if ("error" in projRes) {
      return unresolved(`${targetRel}: ${projRes.error}`);
    }
    const proj = projRes.project;
    const program =
      proj === primaryProject
        ? primaryProgram
        : proj.languageService.getProgram();
    if (!program) {
      return unresolved(`${targetRel}: failed to build TypeScript program`);
    }
    session.trackProgramFiles(program);
    if (expandSearchPlanFromProgram(searchPlan, program, root)) {
      enqueueNewlyMatchingTargets();
      // Re-scan previously visited programs if the alias set widened or fell back.
      const expandedFilter = searchPlan.needsFallback
        ? undefined
        : searchPlan.names;
      for (const prev of visitedPrograms) {
        const extraRefs = collectUsageRefsForTargetSymbol(
          prev.program,
          prev.targetCanon,
          root,
          expandedFilter,
        );
        for (const ref of refsToImpact(root, prev.program, extraRefs)) {
          mergeDedupe.set(`${ref.file}:${ref.line}:${ref.column}`, ref);
        }
      }
    }
    const filterNames = searchPlan.needsFallback
      ? undefined
      : searchPlan.names;
    const sf = sourceFileForRel(program, root, target.file);
    const mergedRefs: ts.ReferenceEntry[] = [];
    let collectedCanon: ts.Symbol | undefined;
    if (sf) {
      const ident = locateIdentifierAtLine(sf, target.line, target.name);
      if (ident) {
        searchedAny = true;
        const groups = proj.languageService.findReferences(
          sf.fileName,
          ident.getStart(sf),
        );
        if (!groups) {
          return unresolved(
            `findReferences returned no result for ${target.name}`,
          );
        }
        for (const group of groups) {
          for (const ref of group.references) {
            if (
              !ref.isDefinition &&
              shouldEmitUsageReference(
                program,
                ref,
                sharedTargetCanon,
                root,
                sharedDefNameKeys,
              )
            ) {
              mergedRefs.push(ref);
            }
          }
        }
        const targetCanon = targetExportSymbol(program, sf, ident);
        if (targetCanon) {
          collectedCanon = targetCanon;
          mergedRefs.push(
            ...collectUsageRefsForTargetSymbol(
              program,
              targetCanon,
              root,
              filterNames,
            ),
          );
        }
      }
    }
    if (mergedRefs.length === 0 && sharedTargetCanon) {
      collectedCanon = sharedTargetCanon;
      mergedRefs.push(
        ...collectUsageRefsForTargetSymbol(
          program,
          sharedTargetCanon,
          root,
          filterNames,
        ),
      );
    }
    if (collectedCanon) {
      visitedPrograms.push({ program, targetCanon: collectedCanon });
    }
    if (mergedRefs.length === 0) {
      continue;
    }
    for (const ref of refsToImpact(root, program, mergedRefs)) {
      mergeDedupe.set(`${ref.file}:${ref.line}:${ref.column}`, ref);
    }
  }

  if (!searchedAny) {
    return unresolved(
      `target file is not part of any resolved TypeScript program: ${target.file}`,
    );
  }

  const references = [...mergeDedupe.values()].sort(sortReferences);
  const cold_start_ms = Math.max(0, Date.now() - started);

  return {
    ok: true,
    provenance: "compiler_verified",
    cold_start_ms,
    references,
    warnings: [...session.resolveWarnings, ...hostState.warnings],
  };
}

export function runImpact(options: RunImpactOptions): ImpactResult {
  const session = new ImpactWorkspaceSession(options.root);
  try {
    return runImpactWithSession(session, options.target);
  } finally {
    session.dispose();
  }
}