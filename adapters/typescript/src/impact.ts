import fs from "node:fs";
import path from "node:path";
import ts from "typescript";
import {
  isTestTsPath,
  joinUnderRoot,
  parseRelSegments,
  posixRel,
  readRegularFileUtf8,
} from "./fs.js";
import { findNearestTsconfig, resolveTsconfigTargets } from "./tsconfig.js";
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

function sourceFileForRel(
  program: ts.Program,
  root: string,
  rel: string,
): ts.SourceFile | undefined {
  const want = rel.replace(/\\/g, "/");
  for (const sf of program.getSourceFiles()) {
    if (sf.fileName.includes("node_modules")) {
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
  if (rel.startsWith("..") || path.isAbsolute(rel)) {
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
): { parsed: ts.ParsedCommandLine } | { error: string } {
  const configAbs = joinUnderRoot(root, targetRel);
  const readResult = ts.readConfigFile(configAbs, (p) => readConfinedAbs(root, p));
  if (readResult.error) {
    return {
      error: ts.flattenDiagnosticMessageText(readResult.error.messageText, "\n"),
    };
  }
  const host = makeConfinedParseHost(root);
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
): { program: ts.Program; compilerHost: ts.CompilerHost } | { error: string } {
  const parsedOrErr = parseConfigTarget(root, targetRel);
  if ("error" in parsedOrErr) {
    return { error: parsedOrErr.error };
  }
  const { parsed } = parsedOrErr;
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
  return { program, compilerHost };
}

function buildUnionProgram(
  root: string,
  selectedTargets: string[],
):
  | { program: ts.Program; compilerHost: ts.CompilerHost; warnings: string[] }
  | { error: string } {
  const rootNames = new Set<string>();
  let options: ts.CompilerOptions = { noEmit: true };
  const warnings: string[] = [];

  for (const targetRel of selectedTargets) {
    const built = createProgramForConfig(root, targetRel);
    if ("error" in built) {
      warnings.push(`${targetRel}: ${built.error}`);
      continue;
    }
    for (const sf of built.program.getSourceFiles()) {
      if (sf.isDeclarationFile || sf.fileName.includes("node_modules")) {
        continue;
      }
      rootNames.add(sf.fileName);
    }
    options = { ...options, ...built.program.getCompilerOptions(), noEmit: true };
  }

  if (rootNames.size === 0) {
    return { error: "no source files in resolved tsconfig targets" };
  }

  const compilerHost = makeCompilerHost(root, options);
  const program = ts.createProgram({
    rootNames: [...rootNames],
    options,
    host: compilerHost,
  });

  return { program, compilerHost, warnings };
}

function buildProgramContainingFile(
  root: string,
  fileRel: string,
  selectedTargets: string[],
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
    const built = createProgramForConfig(root, targetRel);
    if ("error" in built) {
      warnings.push(`${targetRel}: ${built.error}`);
      continue;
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
    const id = declaredNameNode(node);
    if (id && id.text === name) {
      const pos = id.getStart(sourceFile);
      const { line } = sourceFile.getLineAndCharacterOfPosition(pos);
      if (line + 1 === line1) {
        found = id;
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
      return cur;
    }
    if (ts.isFunctionExpression(cur)) {
      return cur;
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
  if (ts.isMethodDeclaration(decl) && ts.isIdentifier(decl.name)) {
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
  if (norm.includes("/node_modules/")) {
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

  const primary = buildProgramContainingFile(
    options.root,
    options.target.file,
    resolved.selected_targets,
  );
  if ("error" in primary) {
    return unresolved(primary.error);
  }

  let built = primary;
  let targetSf = sourceFileForRel(
    built.program,
    options.root,
    options.target.file,
  );
  if (!targetSf) {
    return unresolved(
      `target file is not part of any resolved TypeScript program: ${options.target.file}`,
    );
  }

  let ident = locateIdentifierAtLine(
    targetSf,
    options.target.line,
    options.target.name,
  );
  if (!ident) {
    return unresolved(
      `cannot locate symbol ${options.target.name} at ${options.target.file}:${options.target.line}`,
    );
  }

  const collectReferences = (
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

  let nonDefRefs = collectReferences(
    built.program,
    built.compilerHost,
    targetSf,
    ident,
  );
  if (nonDefRefs === undefined) {
    return unresolved(
      `findReferences returned no result for ${options.target.name}`,
    );
  }

  if (nonDefRefs.length === 0) {
    const union = buildUnionProgram(options.root, resolved.selected_targets);
    if (!("error" in union)) {
      const unionSf = sourceFileForRel(
        union.program,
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
          const unionRefs = collectReferences(
            union.program,
            union.compilerHost,
            unionSf,
            unionIdent,
          );
          if (unionRefs && unionRefs.length > 0) {
            built = {
              program: union.program,
              compilerHost: union.compilerHost,
              warnings: [...primary.warnings, ...union.warnings],
            };
            targetSf = unionSf;
            ident = unionIdent;
            nonDefRefs = unionRefs;
          }
        }
      }
    }
  }

  const languageService = createLanguageServiceFromProgram(
    built.program,
    built.compilerHost,
  );
  const rawRefs = languageService.findReferences(
    targetSf.fileName,
    ident.getStart(targetSf),
  );
  if (!rawRefs) {
    return unresolved(
      `findReferences returned no result for ${options.target.name}`,
    );
  }

  const dedupe = new Map<string, ImpactReference>();

  for (const group of rawRefs) {
    for (const ref of group.references) {
      if (ref.isDefinition) {
        continue;
      }
      const absFile = ref.fileName;
      if (isExternalReference(options.root, absFile)) {
        continue;
      }
      const relFile = relPathFromAbs(options.root, absFile);
      if (!relFile) {
        continue;
      }
      const relFromAbs = relPathFromAbs(options.root, absFile);
      if (!relFromAbs) {
        continue;
      }
      const sf =
        built.program.getSourceFile(absFile) ??
        sourceFileForRel(built.program, options.root, relFromAbs);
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
  }

  const references = [...dedupe.values()].sort(sortReferences);
  const cold_start_ms = Math.max(0, Date.now() - started);

  return {
    ok: true,
    provenance: "compiler_verified",
    cold_start_ms,
    references,
    warnings: [...resolved.warnings, ...built.warnings],
  };
}