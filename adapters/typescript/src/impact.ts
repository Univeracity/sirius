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

function parseConfigTarget(
  root: string,
  targetRel: string,
  state: ConfinedHostState,
): { parsed: ts.ParsedCommandLine } | { error: string } {
  const configTsAbs = typescriptPathFromRel(root, targetRel);
  const stubOpts: ts.CompilerOptions = { noEmit: true };
  const readResult = ts.readConfigFile(configTsAbs, (p) =>
    readFileConfined(root, p, stubOpts, state),
  );
  if (readResult.error) {
    return {
      error: ts.flattenDiagnosticMessageText(readResult.error.messageText, "\n"),
    };
  }
  const host = makeConfinedParseHost(root, state, stubOpts);
  const parsed = ts.parseJsonConfigFileContent(
    readResult.config,
    host,
    path.dirname(configTsAbs),
  );
  return { parsed };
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
): string[] {
  const extra: string[] = [];
  const seen = new Set<string>([ownerTsconfigRel]);
  const stack: string[] = [ownerTsconfigRel];
  while (stack.length > 0) {
    const tsconfigRel = stack.pop()!;
    const parsedOrErr = parseConfigTarget(root, tsconfigRel, state);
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
      const refParsed = parseConfigTarget(root, refRel, state);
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

function createProgramForConfig(
  root: string,
  targetRel: string,
  state: ConfinedHostState,
): { program: ts.Program; compilerHost: ts.CompilerHost } | { error: string } {
  const parsedOrErr = parseConfigTarget(root, targetRel, state);
  if ("error" in parsedOrErr) {
    return { error: parsedOrErr.error };
  }
  const { parsed } = parsedOrErr;
  const projectRefs = parsed.projectReferences ?? [];
  const rootNames = [
    ...new Set([
      ...parsed.fileNames,
      ...(projectRefs.length > 0
        ? workspaceReferencedSourceRootNames(root, targetRel, state)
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
  const program = ts.createProgram({
    rootNames,
    options: compilerOptions,
    host: compilerHost,
    configFileParsingDiagnostics: parsed.errors,
    ...(relaxCompositeForRefs
      ? {}
      : { projectReferences: parsed.projectReferences }),
  });
  return { program, compilerHost };
}

function posixDir(rel: string): string {
  const norm = rel.replace(/\\/g, "/");
  const idx = norm.lastIndexOf("/");
  return idx < 0 ? "" : norm.slice(0, idx);
}

function packageNameForTsconfig(
  root: string,
  tsconfigRel: string,
): string | undefined {
  const dir = posixDir(tsconfigRel);
  const pkgRel = dir ? `${dir}/package.json` : "package.json";
  const text = readFileConfined(
    root,
    typescriptPathFromRel(root, pkgRel),
    { noEmit: true },
    { warnings: [] },
  );
  if (!text) {
    return undefined;
  }
  try {
    const data = JSON.parse(text) as { name?: unknown };
    return typeof data.name === "string" ? data.name : undefined;
  } catch {
    return undefined;
  }
}

function parsedIncludesTargetFile(
  root: string,
  parsed: ts.ParsedCommandLine,
  fileRel: string,
): boolean {
  const want = fileRel.replace(/\\/g, "/");
  return parsed.fileNames.some((fn) => relPathFromAbs(root, fn) === want);
}

function owningPackageNameForTarget(
  root: string,
  targetFileRel: string,
): string | undefined {
  const nearest = findNearestTsconfig(root, targetFileRel);
  if (!nearest.ok) {
    return undefined;
  }
  return packageNameForTsconfig(root, nearest.tsconfigRel);
}

function searchNeedles(
  root: string,
  target: ImpactTarget,
  owningPkgName: string | undefined,
  workspaceResolutions?: Map<string, string>,
): string[] {
  const needles = new Set<string>([target.name]);
  const stem = path.basename(
    target.file,
    path.extname(target.file),
  );
  if (stem) {
    needles.add(stem);
  }
  if (owningPkgName) {
    needles.add(owningPkgName);
  }
  const targetWant = target.file.replace(/\\/g, "/");
  if (workspaceResolutions) {
    for (const [pkgName, abs] of workspaceResolutions) {
      const rel = relPathFromAbs(root, abs);
      if (rel === targetWant) {
        needles.add(pkgName);
      }
    }
  }
  return [...needles];
}

function programMightReferenceTarget(
  root: string,
  parsed: ts.ParsedCommandLine,
  target: ImpactTarget,
  owningPkgName: string | undefined,
  workspaceResolutions?: Map<string, string>,
): boolean {
  if (parsedIncludesTargetFile(root, parsed, target.file)) {
    return true;
  }
  const needles = searchNeedles(
    root,
    target,
    owningPkgName,
    workspaceResolutions,
  );
  const stub: ConfinedHostState = { warnings: [] };
  for (const abs of parsed.fileNames) {
    if (pathHasNodeModulesSegment(abs)) {
      continue;
    }
    const rel = relPathFromAbs(root, abs);
    if (rel === null) {
      continue;
    }
    if (rel === target.file.replace(/\\/g, "/")) {
      return true;
    }
    const text = readFileConfined(root, abs, { noEmit: true }, stub);
    if (!text) {
      continue;
    }
    for (const n of needles) {
      if (!n) {
        continue;
      }
      if (text.includes(n)) {
        return true;
      }
      if (
        text.includes(`"${n}"`) ||
        text.includes(`'${n}'`) ||
        text.includes(`"${n}/`) ||
        text.includes(`'${n}/`)
      ) {
        return true;
      }
    }
  }
  return false;
}

function validateAllSelectedTargets(
  root: string,
  selectedTargets: string[],
  state: ConfinedHostState,
): string | null {
  for (const targetRel of selectedTargets) {
    const parsedOrErr = parseConfigTarget(root, targetRel, state);
    if ("error" in parsedOrErr) {
      return `${targetRel}: ${parsedOrErr.error}`;
    }
    for (const diag of parsedOrErr.parsed.errors) {
      const msg = ts.flattenDiagnosticMessageText(diag.messageText, "\n");
      if (
        msg.includes("No inputs were found in config file") ||
        msg.includes("Unknown compiler option")
      ) {
        continue;
      }
      return `${targetRel}: ${msg}`;
    }
  }
  return null;
}

function buildProgramContainingFile(
  root: string,
  fileRel: string,
  selectedTargets: string[],
  state: ConfinedHostState,
):
  | { program: ts.Program; compilerHost: ts.CompilerHost; warnings: string[] }
  | { error: string } {
  const warnings: string[] = [];
  const nearest = findNearestTsconfig(root, fileRel);
  const ordered = [...selectedTargets].sort((a, b) => {
    if (nearest.ok) {
      if (a === nearest.tsconfigRel) return -1;
      if (b === nearest.tsconfigRel) return 1;
    }
    return a.localeCompare(b);
  });

  for (const targetRel of ordered) {
    const parsedOrErr = parseConfigTarget(root, targetRel, state);
    if ("error" in parsedOrErr) {
      return { error: `${targetRel}: ${parsedOrErr.error}` };
    }
    if (!parsedIncludesTargetFile(root, parsedOrErr.parsed, fileRel)) {
      continue;
    }
    const built = createProgramForConfig(root, targetRel, state);
    if ("error" in built) {
      return { error: `${targetRel}: ${built.error}` };
    }
    const sf = sourceFileForRel(built.program, root, fileRel);
    if (sf) {
      return {
        program: built.program,
        compilerHost: built.compilerHost,
        warnings,
      };
    }
  }

  return {
    error: `target file is not part of any resolved TypeScript program: ${fileRel}`,
  };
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
    const absFile = d.getSourceFile().fileName;
    const start = d.getStart();
    keys.add(`${absFile}:${start}`);
    const rel = relPathFromAbs(root, absFile);
    if (rel) {
      keys.add(`${rel}:${start}`);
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
    const visit = (node: ts.Node): void => {
      if (ts.isIdentifier(node) && !isImportReference(node)) {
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
        }
        const decl = resolved.declarations?.[0];
        const declKey = decl
          ? `${decl.getSourceFile().fileName}:${decl.getStart()}`
          : "";
        const declRel = decl
          ? relPathFromAbs(root, decl.getSourceFile().fileName)
          : null;
        const declRelKey =
          decl && declRel ? `${declRel}:${decl.getStart()}` : "";
        if (
          decl &&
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

function createLanguageServiceFromProgram(
  program: ts.Program,
  compilerHost: ts.CompilerHost,
): ts.LanguageService {
  const host: ts.LanguageServiceHost = {
    getCompilationSettings: () => program.getCompilerOptions(),
    getScriptFileNames: () =>
      program.getSourceFiles().map((sf) => sf.fileName),
    getScriptVersion: () => "0",
    getScriptSnapshot: (fileName) => {
      const sf = program.getSourceFile(fileName);
      return sf ? ts.ScriptSnapshot.fromString(sf.getFullText()) : undefined;
    },
    getCurrentDirectory: () => program.getCurrentDirectory(),
    getDefaultLibFileName: (opts) => ts.getDefaultLibFileName(opts),
    fileExists: compilerHost.fileExists,
    readFile: compilerHost.readFile,
    readDirectory: compilerHost.readDirectory,
    directoryExists: compilerHost.directoryExists,
    getDirectories: compilerHost.getDirectories,
  };
  return ts.createLanguageService(host, ts.createDocumentRegistry());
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

export function runImpact(options: RunImpactOptions): ImpactResult {
  const started = Date.now();

  const fileErr = validateTargetFile(options.root, options.target.file);
  if (fileErr) {
    return unresolved(fileErr);
  }

  const resolved = resolveTsconfigTargets({ root: options.root });
  if (!resolved.ok) {
    return unresolved(resolved.message);
  }

  const hostState: ConfinedHostState = {
    warnings: [],
    workspaceResolutions: buildWorkspaceModuleResolutions(options.root),
    sourceFileCache: new Map(),
  };

  const validateErr = validateAllSelectedTargets(
    options.root,
    resolved.selected_targets,
    hostState,
  );
  if (validateErr) {
    return unresolved(validateErr);
  }

  const nearest = findNearestTsconfig(options.root, options.target.file);
  const owningTsconfig = nearest.ok ? nearest.tsconfigRel : undefined;
  const owningPkgName = owningPackageNameForTarget(
    options.root,
    options.target.file,
  );

  const owningTargets = new Set<string>();
  if (owningTsconfig) {
    let expandedOwning: string[];
    try {
      expandedOwning = expandEntryTarget(options.root, owningTsconfig);
    } catch (exc) {
      return unresolved(exc instanceof Error ? exc.message : String(exc));
    }
    let anyIncluded = false;
    let parsedAny = false;
    for (const candidateRel of expandedOwning) {
      owningTargets.add(candidateRel);
      const owningParsed = parseConfigTarget(
        options.root,
        candidateRel,
        hostState,
      );
      if (!("error" in owningParsed)) {
        parsedAny = true;
        if (
          parsedIncludesTargetFile(
            options.root,
            owningParsed.parsed,
            options.target.file,
          )
        ) {
          anyIncluded = true;
        }
      }
    }
    if (parsedAny && !anyIncluded) {
      return unresolved(
        `target file is not part of any resolved TypeScript program: ${options.target.file}`,
      );
    }
  }

  const parsedByTarget = new Map<string, ts.ParsedCommandLine>();
  const targetsToBuild: string[] = [];
  for (const targetRel of resolved.selected_targets) {
    const parsedOrErr = parseConfigTarget(
      options.root,
      targetRel,
      hostState,
    );
    if ("error" in parsedOrErr) {
      return unresolved(`${targetRel}: ${parsedOrErr.error}`);
    }
    parsedByTarget.set(targetRel, parsedOrErr.parsed);
    const isOwning =
      owningTargets.has(targetRel) &&
      parsedIncludesTargetFile(
        options.root,
        parsedOrErr.parsed,
        options.target.file,
      );
    if (
      isOwning ||
      programMightReferenceTarget(
        options.root,
        parsedOrErr.parsed,
        options.target,
        owningPkgName,
        hostState.workspaceResolutions,
      )
    ) {
      targetsToBuild.push(targetRel);
    }
  }

  const primary = buildProgramContainingFile(
    options.root,
    options.target.file,
    targetsToBuild.length > 0
      ? targetsToBuild
      : resolved.selected_targets,
    hostState,
  );
  if ("error" in primary) {
    return unresolved(primary.error);
  }

  const collectNonDefRefs = (
    program: ts.Program,
    compilerHost: ts.CompilerHost,
    sf: ts.SourceFile,
    symbol: ts.Identifier,
  ): ts.ReferenceEntry[] | undefined => {
    const languageService = createLanguageServiceFromProgram(
      program,
      compilerHost,
    );
    const groups = languageService.findReferences(
      sf.fileName,
      symbol.getStart(sf),
    );
    if (!groups) {
      return undefined;
    }
    const out: ts.ReferenceEntry[] = [];
    for (const group of groups) {
      for (const ref of group.references) {
        if (!ref.isDefinition) {
          out.push(ref);
        }
      }
    }
    return out;
  };

  const mergeDedupe = new Map<string, ImpactReference>();
  const extraWarnings: string[] = [...primary.warnings];

  const orderedSearch =
    targetsToBuild.length > 0
      ? targetsToBuild
      : resolved.selected_targets;
  const primaryTsconfig =
    orderedSearch.find((t) =>
      parsedIncludesTargetFile(
        options.root,
        parsedByTarget.get(t)!,
        options.target.file,
      ),
    ) ?? orderedSearch[0];

  const primarySf = sourceFileForRel(
    primary.program,
    options.root,
    options.target.file,
  );
  if (!primarySf) {
    return unresolved(
      `target file is not part of any resolved TypeScript program: ${options.target.file}`,
    );
  }
  const primaryIdent = locateIdentifierAtLine(
    primarySf,
    options.target.line,
    options.target.name,
  );
  if (!primaryIdent) {
    return unresolved(
      `cannot locate symbol ${options.target.name} at ${options.target.file}:${options.target.line}`,
    );
  }
  const sharedTargetCanon = targetExportSymbol(
    primary.program,
    primarySf,
    primaryIdent,
  );
  const sharedDefNameKeys = sharedTargetCanon
    ? declarationNameKeys(sharedTargetCanon.declarations, options.root)
    : undefined;

  let searchedAny = false;
  for (const targetRel of orderedSearch) {
    const usePrimary =
      primaryTsconfig !== undefined && targetRel === primaryTsconfig;
    const built = usePrimary
      ? {
          program: primary.program,
          compilerHost: primary.compilerHost,
        }
      : createProgramForConfig(options.root, targetRel, hostState);
    if ("error" in built) {
      return unresolved(`${targetRel}: ${built.error}`);
    }
    const sf = sourceFileForRel(
      built.program,
      options.root,
      options.target.file,
    );
    const mergedRefs: ts.ReferenceEntry[] = [];
    if (sf) {
      const ident = locateIdentifierAtLine(
        sf,
        options.target.line,
        options.target.name,
      );
      if (ident) {
        searchedAny = true;
        const nonDef = collectNonDefRefs(
          built.program,
          built.compilerHost,
          sf,
          ident,
        );
        if (nonDef === undefined) {
          return unresolved(
            `findReferences returned no result for ${options.target.name}`,
          );
        }
        mergedRefs.push(
          ...nonDef.filter((ref) =>
            shouldEmitUsageReference(
              built.program,
              ref,
              sharedTargetCanon,
              options.root,
              sharedDefNameKeys,
            ),
          ),
        );
        const targetCanon = targetExportSymbol(built.program, sf, ident);
        if (targetCanon) {
          mergedRefs.push(
            ...collectUsageRefsForTargetSymbol(
              built.program,
              targetCanon,
              options.root,
            ),
          );
        }
      }
    }
    if (mergedRefs.length === 0 && sharedTargetCanon) {
      mergedRefs.push(
        ...collectUsageRefsForTargetSymbol(
          built.program,
          sharedTargetCanon,
          options.root,
        ),
      );
    }
    if (mergedRefs.length === 0) {
      continue;
    }
    for (const ref of refsToImpact(options.root, built.program, mergedRefs)) {
      mergeDedupe.set(`${ref.file}:${ref.line}:${ref.column}`, ref);
    }
  }

  if (!searchedAny) {
    return unresolved(
      `target file is not part of any resolved TypeScript program: ${options.target.file}`,
    );
  }

  if (mergeDedupe.size === 0) {
    const primarySf = sourceFileForRel(
      primary.program,
      options.root,
      options.target.file,
    );
    if (!primarySf) {
      return unresolved(
        `target file is not part of any resolved TypeScript program: ${options.target.file}`,
      );
    }
    const identCheck = locateIdentifierAtLine(
      primarySf,
      options.target.line,
      options.target.name,
    );
    if (!identCheck) {
      return unresolved(
        `cannot locate symbol ${options.target.name} at ${options.target.file}:${options.target.line}`,
      );
    }
  }

  const references = [...mergeDedupe.values()].sort(sortReferences);
  const cold_start_ms = Math.max(0, Date.now() - started);

  return {
    ok: true,
    provenance: "compiler_verified",
    cold_start_ms,
    references,
    warnings: [...resolved.warnings, ...extraWarnings, ...hostState.warnings],
  };
}