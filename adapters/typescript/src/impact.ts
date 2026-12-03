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
  workspaceRootAbs,
  withWorkspacePackagePaths,
  type ConfinedHostState,
} from "./host.js";
import {
  buildWorkspaceModuleResolutions,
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
  const rootAbs = workspaceRootAbs(root);
  const rel = path.relative(rootAbs, absPath).replace(/\\/g, "/");
  if (rel === ".." || rel.startsWith("../") || path.isAbsolute(rel)) {
    return null;
  }
  return rel;
}

function unresolved(message: string): ImpactFailure {
  return { ok: false, message: `workspace_unresolved: ${message}` };
}

function parseConfigTarget(
  root: string,
  targetRel: string,
  state: ConfinedHostState,
): { parsed: ts.ParsedCommandLine } | { error: string } {
  const configAbs = joinUnderRoot(root, targetRel);
  const stubOpts: ts.CompilerOptions = { noEmit: true };
  const readResult = ts.readConfigFile(configAbs, (p) =>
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
    path.dirname(configAbs),
  );
  return { parsed };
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
  const compilerOptions = withWorkspacePackagePaths(root, {
    ...parsed.options,
    noEmit: true,
  }, state.workspaceResolutions);
  const compilerHost = makeConfinedCompilerHost(root, compilerOptions, state);
  const program = ts.createProgram({
    rootNames: parsed.fileNames,
    options: compilerOptions,
    host: compilerHost,
    configFileParsingDiagnostics: parsed.errors,
    projectReferences: parsed.projectReferences,
  });
  return { program, compilerHost };
}

interface BuiltProgram {
  program: ts.Program;
  compilerHost: ts.CompilerHost;
  targetRel: string;
}

function buildProgramsForTargets(
  root: string,
  selectedTargets: string[],
  state: ConfinedHostState,
): { programs: BuiltProgram[] } | { error: string } {
  const programs: BuiltProgram[] = [];
  for (const targetRel of selectedTargets) {
    const built = createProgramForConfig(root, targetRel, state);
    if ("error" in built) {
      return { error: `${targetRel}: ${built.error}` };
    }
    programs.push({ ...built, targetRel });
  }
  return { programs };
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

function collectUsageRefsForTargetSymbol(
  program: ts.Program,
  targetCanon: ts.Symbol,
  root: string,
): ts.ReferenceEntry[] {
  const checker = program.getTypeChecker();
  const defs = new Set(targetCanon.declarations ?? []);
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
        if (decl && defs.has(decl)) {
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
  try {
    const st = fs.lstatSync(abs);
    if (st.isSymbolicLink()) {
      return `target file is symlinked: ${rel}`;
    }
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
  };

  const builtAll = buildProgramsForTargets(
    options.root,
    resolved.selected_targets,
    hostState,
  );
  if ("error" in builtAll) {
    return unresolved(builtAll.error);
  }

  const primary = buildProgramContainingFile(
    options.root,
    options.target.file,
    resolved.selected_targets,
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
  let extraWarnings: string[] = [...primary.warnings];

  const programsToSearch =
    resolved.selected_targets.length > 1 ? builtAll.programs : builtAll.programs.filter((p) => {
      const sf = sourceFileForRel(p.program, options.root, options.target.file);
      return sf !== undefined;
    });

  if (programsToSearch.length === 0) {
    return unresolved(
      `target file is not part of any resolved TypeScript program: ${options.target.file}`,
    );
  }

  for (const entry of programsToSearch) {
    const sf = sourceFileForRel(
      entry.program,
      options.root,
      options.target.file,
    );
    if (!sf) {
      continue;
    }
    const ident = locateIdentifierAtLine(
      sf,
      options.target.line,
      options.target.name,
    );
    if (!ident) {
      continue;
    }
    const nonDef = collectNonDefRefs(
      entry.program,
      entry.compilerHost,
      sf,
      ident,
    );
    if (nonDef === undefined) {
      return unresolved(
        `findReferences returned no result for ${options.target.name}`,
      );
    }
    const targetCanon = targetExportSymbol(entry.program, sf, ident);
    const mergedRefs = [...nonDef];
    if (targetCanon) {
      mergedRefs.push(
        ...collectUsageRefsForTargetSymbol(
          entry.program,
          targetCanon,
          options.root,
        ),
      );
    }
    for (const ref of refsToImpact(options.root, entry.program, mergedRefs)) {
      mergeDedupe.set(`${ref.file}:${ref.line}:${ref.column}`, ref);
    }
  }

  if (resolved.selected_targets.length > 1) {
    const rootNames = new Set<string>();
    for (const entry of builtAll.programs) {
      for (const sf of entry.program.getSourceFiles()) {
        if (sf.isDeclarationFile || pathHasNodeModulesSegment(sf.fileName)) {
          continue;
        }
        rootNames.add(sf.fileName);
      }
    }
    if (rootNames.size > 0) {
      const consumerProgram =
        builtAll.programs.find((p) =>
          p.targetRel.includes("apps/") || p.targetRel.includes("packages/"),
        ) ?? builtAll.programs[0]!;
      const unionOptions = {
        ...(consumerProgram?.program.getCompilerOptions() ??
          primary.program.getCompilerOptions()),
        noEmit: true,
      };
      const unionHost = makeConfinedCompilerHost(
        options.root,
        unionOptions,
        hostState,
      );
      const unionProgram = ts.createProgram({
        rootNames: [...rootNames],
        options: unionOptions,
        host: unionHost,
      });
      const unionSf = sourceFileForRel(
        unionProgram,
        options.root,
        options.target.file,
      );
      if (unionSf) {
        const unionIdent = locateIdentifierAtLine(
          unionSf,
          options.target.line,
          options.target.name,
        );
        if (unionIdent) {
          const unionRefs = collectNonDefRefs(
            unionProgram,
            unionHost,
            unionSf,
            unionIdent,
          );
          if (unionRefs) {
            for (const ref of refsToImpact(
              options.root,
              unionProgram,
              unionRefs,
            )) {
              mergeDedupe.set(`${ref.file}:${ref.line}:${ref.column}`, ref);
            }
          }
        }
      }
    }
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