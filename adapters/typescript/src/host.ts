import fs from "node:fs";
import path from "node:path";
import ts from "typescript";
import { joinUnderRoot, readRegularFileUtf8 } from "./fs.js";

const O_RDONLY = fs.constants.O_RDONLY;
const O_NOFOLLOW = fs.constants.O_NOFOLLOW;
const OPEN_FLAGS = O_RDONLY | O_NOFOLLOW;
const SYMLINK_HOP_LIMIT = 32;

export interface ConfinedHostState {
  warnings: string[];
  workspaceResolutions?: Map<string, string>;
  /** Parsed SourceFile cache for lib + node_modules declaration files (per invocation). */
  sourceFileCache?: Map<string, ts.SourceFile>;
}

export function workspaceRootAbs(root: string): string {
  return joinUnderRoot(root, ".");
}


export function withWorkspacePackagePaths(
  root: string,
  options: ts.CompilerOptions,
  resolutions: Map<string, string> | undefined,
): ts.CompilerOptions {
  if (!resolutions || resolutions.size === 0) {
    return options;
  }
  const rootAbs = workspaceRootAbs(root);
  const paths: Record<string, string[]> = {
    ...((options.paths ?? {}) as Record<string, string[]>),
  };
  for (const [pkg, abs] of resolutions) {
    const rel = path.relative(rootAbs, abs).split(path.sep).join("/");
    paths[pkg] = [rel];
  }
  const next: ts.CompilerOptions = {
    ...options,
    paths,
    baseUrl: options.baseUrl ?? rootAbs,
  };
  if (!next.allowImportingTsExtensions) {
    const needsTs = [...resolutions.values()].some((p) => /\.tsx?$/i.test(p));
    if (needsTs) {
      next.allowImportingTsExtensions = true;
    }
  }
  return next;
}

export function relEscapesWorkspace(rel: string): boolean {
  return rel === ".." || rel.startsWith("../") || path.isAbsolute(rel);
}

export function assertInsideWorkspace(root: string, absPath: string): void {
  const rootAbs = workspaceRootAbs(root);
  const rel = path.relative(rootAbs, absPath).replace(/\\/g, "/");
  if (relEscapesWorkspace(rel)) {
    throw new Error(`path escapes workspace: ${absPath}`);
  }
}

export function resolveRelFromDir(dirRel: string, ref: string): string {
  const raw = ref.replace(/\\/g, "/").trim();
  if (path.isAbsolute(raw) || raw.startsWith("/") || raw.startsWith("\\")) {
    throw new Error(`absolute path rejected: ${ref}`);
  }
  const segs = dirRel ? dirRel.split("/").filter(Boolean) : [];
  for (const part of raw.split("/")) {
    if (!part || part === ".") {
      continue;
    }
    if (part === "..") {
      if (segs.length === 0) {
        throw new Error(`reference escapes workspace: ${ref}`);
      }
      segs.pop();
      continue;
    }
    if (part.includes("\0")) {
      throw new Error(`invalid path segment: ${ref}`);
    }
    segs.push(part);
  }
  return segs.join("/");
}

function relPosixFromAbs(rootAbs: string, absPath: string): string | null {
  const rel = path.relative(rootAbs, absPath).replace(/\\/g, "/");
  if (relEscapesWorkspace(rel)) {
    return null;
  }
  return rel;
}

function stripLeadingPrivate(absPath: string): string {
  if (absPath.startsWith("/private/")) {
    return absPath.slice("/private".length);
  }
  return absPath;
}

/** Map an absolute path to a workspace-relative POSIX path (macOS /private vs /var, no realpath). */
function relUnderWorkspaceRoot(rootAbs: string, absPath: string): string | null {
  const roots = [rootAbs, stripLeadingPrivate(rootAbs)];
  const paths = [absPath, stripLeadingPrivate(absPath)];
  const seen = new Set<string>();
  for (const root of roots) {
    for (const p of paths) {
      const key = `${root}\0${p}`;
      if (seen.has(key)) {
        continue;
      }
      seen.add(key);
      const rel = relPosixFromAbs(root, p);
      if (rel !== null) {
        return rel;
      }
    }
  }
  return null;
}

function joinUnderRootAbs(rootAbs: string, relPosix: string): string {
  const segs = relPosix.split("/").filter(Boolean);
  return segs.length === 0 ? rootAbs : path.join(rootAbs, ...segs);
}

function resolveConfinedPath(
  root: string,
  p: string,
  options: ts.CompilerOptions,
  state: ConfinedHostState,
): string {
  if (isUnderBundledLib(options, p)) {
    return p;
  }
  const rootAbs = workspaceRootAbs(root);
  const absPath = path.isAbsolute(p) ? path.normalize(p) : path.join(rootAbs, p);
  const rel = relUnderWorkspaceRoot(rootAbs, absPath);
  if (rel === null) {
    return p;
  }
  const resolved = resolveWorkspaceAbsPath(root, absPath, state);
  if (resolved.kind === "ok") {
    const relResolved = relUnderWorkspaceRoot(rootAbs, resolved.absPath);
    if (relResolved !== null) {
      return joinUnderRootAbs(rootAbs, relResolved);
    }
  }
  return joinUnderRootAbs(rootAbs, rel);
}

function hasNodeModulesSegment(relPosix: string): boolean {
  return relPosix.split("/").some((s) => s === "node_modules");
}

function bundledLibDirectory(options: ts.CompilerOptions): string {
  return path.dirname(ts.getDefaultLibFilePath(options));
}

function isUnderBundledLib(options: ts.CompilerOptions, absPath: string): boolean {
  const libDir = bundledLibDirectory(options);
  const rel = path.relative(libDir, absPath);
  if (rel === "") {
    return true;
  }
  return !relEscapesWorkspace(rel.replace(/\\/g, "/"));
}

function readRegularNoFollow(absPath: string): string | undefined {
  try {
    const fd = fs.openSync(absPath, OPEN_FLAGS);
    try {
      if (!fs.fstatSync(fd).isFile()) {
        return undefined;
      }
      return fs.readFileSync(fd, "utf8");
    } finally {
      fs.closeSync(fd);
    }
  } catch {
    return undefined;
  }
}

/** Workspace configs & sources: no symlink in any ancestor segment, O_NOFOLLOW leaf. */
export function segmentsUnderRoot(rootAbs: string, absPath: string): string[] | null {
  const rel = relUnderWorkspaceRoot(rootAbs, absPath);
  if (rel === null) {
    return null;
  }
  return rel ? rel.split("/").filter(Boolean) : [];
}

function readStrictWorkspaceFile(
  root: string,
  absPath: string,
): string | undefined {
  const rootAbs = workspaceRootAbs(root);
  const segs = segmentsUnderRoot(rootAbs, absPath);
  if (segs === null) {
    return undefined;
  }
  let cur = rootAbs;
  for (let i = 0; i < segs.length; i++) {
    const seg = segs[i]!;
    cur = path.join(cur, seg);
    let st: fs.Stats;
    try {
      st = fs.lstatSync(cur);
    } catch {
      return undefined;
    }
    if (st.isSymbolicLink()) {
      return undefined;
    }
    if (i < segs.length - 1 && !st.isDirectory()) {
      return undefined;
    }
  }
  return readRegularNoFollow(cur);
}

function resolveRelativeLink(fromDir: string, linkTarget: string): string {
  return path.resolve(fromDir, linkTarget);
}

function resolveNodeModulesSymlinkTarget(
  rootAbs: string,
  linkParentAbs: string,
  linkTarget: string,
  state: ConfinedHostState,
  displayRel: string,
): WorkspacePathResolution {
  const norm = linkTarget.replace(/\\/g, "/").trim();
  if (
    path.isAbsolute(norm) ||
    norm.startsWith("/") ||
    norm.startsWith("\\")
  ) {
    pushNmEscapeWarning(state, displayRel);
    return { kind: "escaped", displayRel };
  }
  const parentRel = relPosixFromAbs(rootAbs, linkParentAbs);
  if (parentRel === null) {
    pushNmEscapeWarning(state, displayRel);
    return { kind: "escaped", displayRel };
  }
  const stack = parentRel ? parentRel.split("/").filter(Boolean) : [];
  for (const part of norm.split("/")) {
    if (!part || part === ".") {
      continue;
    }
    if (part === "..") {
      if (stack.length === 0) {
        pushNmEscapeWarning(state, displayRel);
        return { kind: "escaped", displayRel };
      }
      stack.pop();
      continue;
    }
    stack.push(part);
  }
  const abs =
    stack.length === 0 ? rootAbs : path.join(rootAbs, ...stack);
  const inner = relPosixFromAbs(rootAbs, abs);
  if (inner === null) {
    pushNmEscapeWarning(state, displayRel);
    return { kind: "escaped", displayRel };
  }
  return { kind: "ok", absPath: abs };
}

function isCachedDeclarationFile(fileName: string): boolean {
  const norm = fileName.replace(/\\/g, "/");
  if (hasNodeModulesSegment(norm) && norm.endsWith(".d.ts")) {
    return true;
  }
  if (norm.includes("/typescript/lib/") && norm.endsWith(".d.ts")) {
    return true;
  }
  return false;
}

function pushNmEscapeWarning(
  state: ConfinedHostState,
  displayRel: string,
): void {
  const msg = `skipped node_modules symlink escaping the workspace: ${displayRel}`;
  if (!state.warnings.includes(msg)) {
    state.warnings.push(msg);
  }
}

type WorkspacePathResolution =
  | { kind: "ok"; absPath: string }
  | { kind: "missing" }
  | { kind: "escaped"; displayRel: string };

function resolveWorkspaceAbsPath(
  root: string,
  absPath: string,
  state: ConfinedHostState,
): WorkspacePathResolution {
  const rootAbs = workspaceRootAbs(root);
  const rel = relUnderWorkspaceRoot(rootAbs, absPath);
  const displayRel = rel ?? absPath;
  const segs = segmentsUnderRoot(rootAbs, absPath);
  if (segs === null) {
    if (rel !== null && hasNodeModulesSegment(rel)) {
      pushNmEscapeWarning(state, displayRel);
      return { kind: "escaped", displayRel };
    }
    return { kind: "missing" };
  }

  const inNodeModules = hasNodeModulesSegment(rel ?? "");
  let cur = rootAbs;
  let hops = 0;
  for (let i = 0; i < segs.length; i++) {
    const seg = segs[i]!;
    const next = path.join(cur, seg);
    let st: fs.Stats;
    try {
      st = fs.lstatSync(next);
    } catch {
      return { kind: "missing" };
    }
    if (st.isSymbolicLink()) {
      if (!inNodeModules) {
        return { kind: "missing" };
      }
      hops += 1;
      if (hops > SYMLINK_HOP_LIMIT) {
        pushNmEscapeWarning(state, displayRel);
        return { kind: "escaped", displayRel };
      }
      let target: string;
      try {
        target = fs.readlinkSync(next);
      } catch {
        return { kind: "missing" };
      }
      const jumped = resolveNodeModulesSymlinkTarget(
        rootAbs,
        path.dirname(next),
        target,
        state,
        displayRel,
      );
      if (jumped.kind !== "ok") {
        return jumped;
      }
      cur = jumped.absPath;
      continue;
    }
    cur = next;
    if (i < segs.length - 1 && !st.isDirectory()) {
      return { kind: "missing" };
    }
  }
  return { kind: "ok", absPath: cur };
}

export function confinedDirectoryExists(
  root: string,
  absPath: string,
  state: ConfinedHostState,
): boolean {
  try {
    assertInsideWorkspace(root, absPath);
  } catch {
    return false;
  }
  const resolved = resolveWorkspaceAbsPath(root, absPath, state);
  if (resolved.kind !== "ok") {
    return false;
  }
  try {
    const st = fs.statSync(resolved.absPath);
    return st.isDirectory();
  } catch {
    return false;
  }
}

export function confinedGetDirectories(
  root: string,
  absDir: string,
  state: ConfinedHostState,
): string[] {
  try {
    assertInsideWorkspace(root, absDir);
  } catch {
    return [];
  }
  const resolved = resolveWorkspaceAbsPath(root, absDir, state);
  if (resolved.kind !== "ok") {
    return [];
  }
  try {
    const st = fs.statSync(resolved.absPath);
    if (!st.isDirectory()) {
      return [];
    }
    const names = fs.readdirSync(resolved.absPath);
    const out: string[] = [];
    for (const name of names) {
      const child = path.join(resolved.absPath, name);
      if (confinedDirectoryExists(root, child, state)) {
        out.push(name);
      }
    }
    return out;
  } catch {
    return [];
  }
}

function readNodeModulesWorkspaceFile(
  root: string,
  absPath: string,
  state: ConfinedHostState,
): string | undefined {
  const rootAbs = workspaceRootAbs(root);
  const rel = relUnderWorkspaceRoot(rootAbs, absPath);
  if (rel === null || !hasNodeModulesSegment(rel)) {
    return undefined;
  }
  const resolved = resolveWorkspaceAbsPath(root, absPath, state);
  if (resolved.kind !== "ok") {
    return undefined;
  }
  return readRegularNoFollow(resolved.absPath);
}

export function confinedFileExists(
  root: string,
  absPath: string,
  options: ts.CompilerOptions,
  state: ConfinedHostState,
): boolean {
  return (
    readFileConfined(root, absPath, options, state) !== undefined
  );
}

export function readFileConfined(
  root: string,
  absPath: string,
  options: ts.CompilerOptions,
  state: ConfinedHostState,
): string | undefined {
  if (isUnderBundledLib(options, absPath)) {
    return ts.sys.readFile(absPath);
  }

  const rootAbs = workspaceRootAbs(root);
  const rel = relUnderWorkspaceRoot(rootAbs, absPath);
  if (rel === null) {
    return undefined;
  }

  if (!hasNodeModulesSegment(rel)) {
    return readStrictWorkspaceFile(root, absPath);
  }

  return readNodeModulesWorkspaceFile(root, absPath, state);
}

function mergeExtensions(
  dir: string,
  names: string[],
  extensions?: readonly string[],
): string[] {
  if (!extensions || extensions.length === 0) {
    return names.map((n) => path.join(dir, n));
  }
  const out: string[] = [];
  for (const name of names) {
    if (extensions.some((ext) => name.endsWith(ext))) {
      out.push(path.join(dir, name));
    }
  }
  return out;
}

export function confinedReadDirectory(
  root: string,
  rootDir: string,
  extensions: readonly string[] | undefined,
  _excludes: readonly string[] | undefined,
  depth: number | undefined,
  state: ConfinedHostState,
  options: ts.CompilerOptions,
): string[] {
  try {
    assertInsideWorkspace(root, rootDir);
  } catch {
    return [];
  }
  const resolved = resolveWorkspaceAbsPath(root, rootDir, state);
  if (resolved.kind !== "ok") {
    return [];
  }
  const dirAbs = resolved.absPath;
  try {
    const st = fs.statSync(dirAbs);
    if (!st.isDirectory()) {
      return [];
    }
  } catch {
    return [];
  }
  if (depth !== undefined && depth <= 0) {
    return [];
  }

  let names: string[];
  try {
    names = fs.readdirSync(dirAbs);
  } catch {
    return [];
  }

  const files = mergeExtensions(dirAbs, names, extensions);
  if (depth === undefined || depth > 1) {
    const nextDepth = depth === undefined ? undefined : depth - 1;
    for (const name of names) {
      if (!name || name === "." || name === "..") {
        continue;
      }
      const child = path.join(dirAbs, name);
      if (!confinedDirectoryExists(root, child, state)) {
        continue;
      }
      files.push(
        ...confinedReadDirectory(
          root,
          child,
          extensions,
          _excludes,
          nextDepth,
          state,
          options,
        ),
      );
    }
  }
  return files;
}

export function makeConfinedParseHost(
  root: string,
  state: ConfinedHostState,
  options: ts.CompilerOptions = { noEmit: true },
): ts.ParseConfigHost {
  const rootAbs = workspaceRootAbs(root);
  const delegateHost = ts.createCompilerHost({ noEmit: true }, true);
  const delegateReadDirectory = delegateHost.readDirectory;
  return {
    useCaseSensitiveFileNames: true,
    fileExists: (absPath) =>
      confinedFileExists(root, absPath, options, state),
    readFile: (absPath) =>
      readFileConfined(root, absPath, options, state),
    readDirectory: (rootDir, extensions, excludes, include, depth) => {
      if (!confinedDirectoryExists(root, rootDir, state)) {
        return [];
      }
      const resolved = resolveWorkspaceAbsPath(root, rootDir, state);
      const dir = resolved.kind === "ok" ? resolved.absPath : rootDir;
      if (!delegateReadDirectory) {
        return [];
      }
      return [
        ...delegateReadDirectory(dir, extensions, excludes, include, depth),
      ];
    },
    directoryExists: (absPath) =>
      confinedDirectoryExists(root, absPath, state),
    getCurrentDirectory: () => rootAbs,
  };
}

export function makeConfinedCompilerHost(
  root: string,
  options: ts.CompilerOptions,
  state: ConfinedHostState,
): ts.CompilerHost {
  const rootAbs = workspaceRootAbs(root);
  const resolutions = state.workspaceResolutions ?? new Map<string, string>();
  const effectiveOptions = withWorkspacePackagePaths(
    root,
    options,
    resolutions.size > 0 ? resolutions : undefined,
  );
  const base = ts.createCompilerHost(effectiveOptions, true);

  const sourceFileFromConfinedRead = (
    fileName: string,
    languageVersionOrOptions: ts.ScriptTarget | ts.CreateSourceFileOptions,
    scriptKind?: ts.ScriptKind,
  ): ts.SourceFile | undefined => {
    if (isCachedDeclarationFile(fileName)) {
      const hit = state.sourceFileCache?.get(fileName);
      if (hit) {
        return hit;
      }
    }
    const text = readFileConfined(root, fileName, effectiveOptions, state);
    if (text === undefined) {
      return undefined;
    }
    const languageVersion =
      typeof languageVersionOrOptions === "number"
        ? languageVersionOrOptions
        : languageVersionOrOptions.languageVersion;
    const resolvedScriptKind = scriptKind ?? ts.ScriptKind.TS;
    const sf = ts.createSourceFile(
      fileName,
      text,
      languageVersion,
      false,
      resolvedScriptKind,
    );
    if (isCachedDeclarationFile(fileName)) {
      if (!state.sourceFileCache) {
        state.sourceFileCache = new Map();
      }
      state.sourceFileCache.set(fileName, sf);
    }
    return sf;
  };

  const host = {
    ...base,
    getCurrentDirectory: () => rootAbs,
    fileExists: (fileName) =>
      confinedFileExists(root, fileName, effectiveOptions, state),
    readFile: (fileName) =>
      readFileConfined(root, fileName, effectiveOptions, state),
    readDirectory: (rootDir, extensions, excludes, include, depth) =>
      confinedReadDirectory(
        root,
        rootDir,
        extensions,
        excludes,
        depth,
        state,
        effectiveOptions,
      ),
    directoryExists: (dir) =>
      confinedDirectoryExists(root, dir, state),
    getDirectories: (dir) => confinedGetDirectories(root, dir, state),
    getSourceFile: (
      fileName,
      languageVersionOrOptions,
      _onError?,
      _shouldCreateNewSourceFile?,
    ) =>
      sourceFileFromConfinedRead(fileName, languageVersionOrOptions),
    createSourceFile: (
      fileName: string,
      languageVersionOrOptions: ts.ScriptTarget | ts.CreateSourceFileOptions,
      scriptKind?: ts.ScriptKind,
    ) =>
      sourceFileFromConfinedRead(fileName, languageVersionOrOptions, scriptKind),
    realpath: (fileName) =>
      resolveConfinedPath(root, fileName, effectiveOptions, state),
  } as ts.CompilerHost;

  if ("getSourceFileByPath" in base) {
    (host as ts.CompilerHost).getSourceFileByPath = (
      fileName: string,
      _path: string,
      languageVersionOrOptions: ts.ScriptTarget | ts.CreateSourceFileOptions,
    ) => sourceFileFromConfinedRead(fileName, languageVersionOrOptions);
  }

  const resolveOptions = withWorkspacePackagePaths(
    root,
    options,
    resolutions.size > 0 ? resolutions : undefined,
  );
  host.resolveModuleNameLiterals = (moduleLiterals, containingFile) => {
    return moduleLiterals.map((literal) => {
      const res = ts.resolveModuleName(
        literal.text,
        containingFile,
        resolveOptions,
        host,
      );
      return { resolvedModule: res.resolvedModule };
    });
  };

  return host as ts.CompilerHost;
}

export function readStrictConfigText(root: string, configRel: string): string {
  const abs = joinUnderRoot(root, configRel);
  const strict = readStrictWorkspaceFile(root, abs);
  if (strict !== undefined) {
    return strict;
  }
  const state: ConfinedHostState = { warnings: [] };
  const nm = readFileConfined(root, abs, { noEmit: true }, state);
  if (nm !== undefined) {
    return nm;
  }
  throw new Error(`cannot read confined config: ${configRel}`);
}

export function strictConfigExists(root: string, configRel: string): boolean {
  const abs = joinUnderRoot(root, configRel);
  const state: ConfinedHostState = { warnings: [] };
  return (
    readStrictWorkspaceFile(root, abs) !== undefined ||
    readFileConfined(root, abs, { noEmit: true }, state) !== undefined
  );
}

export function parseTsconfigJsonObject(
  text: string,
  label: string,
): Record<string, unknown> {
  const parsed = ts.parseConfigFileTextToJson(label, text);
  if (parsed.error) {
    throw new Error(
      `malformed JSON in ${label}: ${ts.flattenDiagnosticMessageText(parsed.error.messageText, " ")}`,
    );
  }
  const data = parsed.config;
  if (data === null || typeof data !== "object" || Array.isArray(data)) {
    throw new Error(`malformed JSON in ${label}: expected object`);
  }
  return data as Record<string, unknown>;
}

export function parsePackageJsonObject(
  text: string,
  label: string,
): Record<string, unknown> {
  let data: unknown;
  try {
    data = JSON.parse(text);
  } catch (exc) {
    throw new Error(`malformed JSON in ${label}: ${exc}`);
  }
  if (data === null || typeof data !== "object" || Array.isArray(data)) {
    throw new Error(`malformed JSON in ${label}: expected object`);
  }
  return data as Record<string, unknown>;
}

/** Config path contains node_modules as a segment (package extends). */
export function hasNodeModulesInConfigRel(rel: string): boolean {
  return hasNodeModulesSegment(rel);
}