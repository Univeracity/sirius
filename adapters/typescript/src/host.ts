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
  /** Per-invocation confined file text cache (undefined = missing/rejected). */
  fileTextCache?: Map<string, string | undefined>;
  /** Per-invocation confined directory existence cache. */
  dirExistsCache?: Map<string, boolean>;
  /** Per-invocation confined realpath cache. */
  realpathCache?: Map<string, string>;
  /** Per-invocation TypeScript module resolution cache keyed by tsconfig/options key. */
  moduleResolutionCaches?: Map<string, ts.ModuleResolutionCache>;
}

export const SIRIUS_TYPESCRIPT_WS_ROOT = "/__sirius_ws__";

export function typescriptRootAbs(root: string): string {
  const t = root.trim();
  if (path.isAbsolute(t)) {
    return path.normalize(t);
  }
  return SIRIUS_TYPESCRIPT_WS_ROOT;
}

/** TypeScript host naming root (not used for fs.* syscalls). */
export function workspaceRootAbs(root: string): string {
  return typescriptRootAbs(root);
}

export function workspaceFsBase(root: string): string {
  return joinUnderRoot(root, ".");
}

/** Workspace-relative POSIX path for either a TS virtual path or an on-disk path. */
export function workspaceDisplayRelFromPath(
  root: string,
  pathArg: string,
): string | null {
  const segs = workspaceRelSegmentsFromPath(root, pathArg);
  if (segs === null) {
    return null;
  }
  return segs.length === 0 ? "" : segs.join("/");
}

export function rewriteVirtualWorkspacePaths(
  root: string,
  text: string,
): string {
  const virtual = typescriptRootAbs(root);
  if (virtual === SIRIUS_TYPESCRIPT_WS_ROOT) {
    return text
      .replaceAll(`${SIRIUS_TYPESCRIPT_WS_ROOT}/`, "")
      .replaceAll(SIRIUS_TYPESCRIPT_WS_ROOT, ".");
  }
  const prefix = `${virtual}/`;
  return text.includes(prefix) ? text.replaceAll(prefix, "") : text;
}

function workspaceRelFromFsAbs(root: string, fsAbs: string): string | null {
  const rel = path.relative(workspaceFsBase(root), fsAbs).replace(/\\/g, "/");
  if (relEscapesWorkspace(rel)) {
    return null;
  }
  return rel;
}

export function typescriptPathFromRel(root: string, relPosix: string): string {
  return joinUnderRootAbs(typescriptRootAbs(root), relPosix);
}

function typescriptPathFromFsAbs(root: string, fsAbs: string): string | null {
  const rel = workspaceRelFromFsAbs(root, fsAbs);
  if (rel === null) {
    return null;
  }
  return typescriptPathFromRel(root, rel);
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
  // `pathsBasePath` is a TypeScript internal option (pinned by impact.test.ts under TS 5.9.3).
  const rawPathsBase = (options as { pathsBasePath?: unknown }).pathsBasePath;
  const existingPathsBase =
    (typeof options.baseUrl === "string" && options.baseUrl.length > 0
      ? options.baseUrl
      : undefined) ??
    (typeof rawPathsBase === "string" && rawPathsBase.length > 0
      ? rawPathsBase
      : undefined);
  const pathsBase = existingPathsBase ?? rootAbs;
  const paths: Record<string, string[]> = {
    ...((options.paths ?? {}) as Record<string, string[]>),
  };
  for (const [pkg, target] of resolutions) {
    if (Object.prototype.hasOwnProperty.call(paths, pkg)) {
      continue;
    }
    let targetAbs: string;
    if (path.isAbsolute(target)) {
      const fromFs = workspaceRelFromFsAbs(root, target);
      targetAbs = fromFs ? typescriptPathFromRel(root, fromFs) : target;
    } else {
      targetAbs = typescriptPathFromRel(root, target);
    }
    let rel = path.relative(pathsBase, targetAbs).replace(/\\/g, "/");
    if (!rel.startsWith(".")) {
      rel = `./${rel}`;
    }
    paths[pkg] = [rel];
  }
  const next: ts.CompilerOptions = {
    ...options,
    paths,
    ...(existingPathsBase ? {} : { pathsBasePath: rootAbs }),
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
  const rel = relUnderWorkspaceRoot(workspaceRootAbs(root), absPath);
  if (rel === null) {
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

export function resolveConfinedPath(
  root: string,
  p: string,
  options: ts.CompilerOptions,
  state: ConfinedHostState,
): string {
  if (isUnderBundledLib(options, p)) {
    return p;
  }
  const cached = state.realpathCache?.get(p);
  if (cached !== undefined) {
    return cached;
  }
  const rootAbs = workspaceRootAbs(root);
  const absPath = path.isAbsolute(p) ? path.normalize(p) : path.join(rootAbs, p);
  const rel = relUnderWorkspaceRoot(rootAbs, absPath);
  if (rel === null) {
    state.realpathCache?.set(p, p);
    return p;
  }
  const resolved = resolveWorkspaceAbsPath(root, absPath, state);
  let out: string;
  if (resolved.kind === "ok") {
    const tsPath = typescriptPathFromFsAbs(root, resolved.absPath);
    out = tsPath !== null ? tsPath : typescriptPathFromRel(root, rel);
  } else {
    out = typescriptPathFromRel(root, rel);
  }
  state.realpathCache?.set(p, out);
  return out;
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

function workspaceRelSegmentsFromPath(
  root: string,
  pathArg: string,
): string[] | null {
  const tsRoot = typescriptRootAbs(root);
  const rel = relUnderWorkspaceRoot(tsRoot, pathArg);
  if (rel !== null) {
    return rel.split("/").filter(Boolean);
  }
  const raw = pathArg.replace(/\\/g, "/");
  if (!path.isAbsolute(raw)) {
    const normalized = path.posix.normalize(raw);
    if (relEscapesWorkspace(normalized)) {
      return null;
    }
    const segs = normalized.split("/").filter((s) => s !== "" && s !== ".");
    if (segs.some((s) => s === "..")) {
      return null;
    }
    return segs;
  }
  const fsRel = workspaceRelFromFsAbs(root, pathArg);
  return fsRel ? fsRel.split("/").filter(Boolean) : null;
}

function pushSkippedSymlinkWorkspace(
  state: ConfinedHostState | undefined,
  relPosix: string,
): void {
  if (!state) {
    return;
  }
  const msg = `skipped symlinked workspace path: ${relPosix}`;
  if (!state.warnings.includes(msg)) {
    state.warnings.push(msg);
  }
}

function readStrictWorkspaceFile(
  root: string,
  pathArg: string,
  state?: ConfinedHostState,
): string | undefined {
  const segs = workspaceRelSegmentsFromPath(root, pathArg);
  if (segs === null) {
    return undefined;
  }
  let cur = workspaceFsBase(root);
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
      pushSkippedSymlinkWorkspace(
        state,
        segs.slice(0, i + 1).join("/"),
      );
      return undefined;
    }
    if (i < segs.length - 1 && !st.isDirectory()) {
      return undefined;
    }
  }
  return readRegularNoFollow(cur);
}

function resolveNodeModulesSymlinkTarget(
  root: string,
  linkParentFsAbs: string,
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
  const wsBase = workspaceFsBase(root);
  const parentRel = path
    .relative(wsBase, linkParentFsAbs)
    .replace(/\\/g, "/");
  if (relEscapesWorkspace(parentRel)) {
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
  const relPosix = stack.join("/");
  const absFs = joinUnderRoot(root, relPosix);
  const inner = workspaceRelFromFsAbs(root, absFs);
  if (inner === null) {
    pushNmEscapeWarning(state, displayRel);
    return { kind: "escaped", displayRel };
  }
  return { kind: "ok", absPath: absFs };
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
  const segs = workspaceRelSegmentsFromPath(root, absPath);
  if (segs === null) {
    return { kind: "missing" };
  }
  const rel = segs.length === 0 ? "" : segs.join("/");
  const displayRel = rel || ".";

  const inNodeModules = hasNodeModulesSegment(rel);
  let queue = [...segs];
  let cur = workspaceFsBase(root);
  let prefixLen = 0;
  let hops = 0;
  while (queue.length > 0) {
    const seg = queue.shift()!;
    prefixLen += 1;
    const next = path.join(cur, seg);
    let st: fs.Stats;
    try {
      st = fs.lstatSync(next);
    } catch {
      return { kind: "missing" };
    }
    if (st.isSymbolicLink()) {
      if (!inNodeModules) {
        pushSkippedSymlinkWorkspace(state, segs.slice(0, prefixLen).join("/"));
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
        root,
        path.dirname(next),
        target,
        state,
        displayRel,
      );
      if (jumped.kind !== "ok") {
        return jumped;
      }
      const injectRel = workspaceRelFromFsAbs(root, jumped.absPath);
      if (injectRel === null) {
        pushNmEscapeWarning(state, displayRel);
        return { kind: "escaped", displayRel };
      }
      const inject = injectRel.split("/").filter(Boolean);
      cur = workspaceFsBase(root);
      queue = [...inject, ...queue];
      continue;
    }
    cur = next;
    if (queue.length > 0 && !st.isDirectory()) {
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
  const cached = state.dirExistsCache?.get(absPath);
  if (cached !== undefined) {
    return cached;
  }
  let exists = false;
  try {
    assertInsideWorkspace(root, absPath);
    const resolved = resolveWorkspaceAbsPath(root, absPath, state);
    if (resolved.kind === "ok") {
      try {
        const st = fs.lstatSync(resolved.absPath);
        exists = st.isDirectory();
      } catch {
        exists = false;
      }
    }
  } catch {
    exists = false;
  }
  state.dirExistsCache?.set(absPath, exists);
  return exists;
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
    const st = fs.lstatSync(resolved.absPath);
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
  const rel = workspaceDisplayRelFromPath(root, absPath);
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
  if (state.fileTextCache?.has(absPath)) {
    return state.fileTextCache.get(absPath);
  }
  let result: string | undefined;
  if (isUnderBundledLib(options, absPath)) {
    result = ts.sys.readFile(absPath);
  } else {
    const segs = workspaceRelSegmentsFromPath(root, absPath);
    if (segs === null) {
      result = undefined;
    } else {
      const rel = segs.join("/");
      if (!hasNodeModulesSegment(rel)) {
        result = readStrictWorkspaceFile(root, absPath, state);
      } else {
        result = readNodeModulesWorkspaceFile(root, absPath, state);
      }
    }
  }
  state.fileTextCache?.set(absPath, result);
  return result;
}

type TypeScriptMatchFilesFn = (
  path: string,
  extensions: readonly string[] | undefined,
  excludes: readonly string[] | undefined,
  includes: readonly string[] | undefined,
  useCaseSensitiveFileNames: boolean,
  currentDirectory: string,
  depth: number | undefined,
  getFileSystemEntries: (
    path: string,
  ) => { files: string[]; directories: string[] },
  realpath: (path: string) => string,
) => string[];

function typescriptMatchFiles(
  ...args: Parameters<TypeScriptMatchFilesFn>
): string[] {
  return (ts as unknown as { matchFiles: TypeScriptMatchFilesFn }).matchFiles(
    ...args,
  );
}

function confinedGetAccessibleFileSystemEntries(
  root: string,
  state: ConfinedHostState,
): (tsPath: string) => { files: string[]; directories: string[] } {
  return (tsPath: string) => {
    const resolved = resolveWorkspaceAbsPath(root, tsPath, state);
    if (resolved.kind !== "ok") {
      return { files: [], directories: [] };
    }
    const dirAbs = resolved.absPath;
    try {
      const st = fs.lstatSync(dirAbs);
      if (!st.isDirectory() || st.isSymbolicLink()) {
        return { files: [], directories: [] };
      }
    } catch {
      return { files: [], directories: [] };
    }

    let names: string[];
    try {
      names = fs.readdirSync(dirAbs);
    } catch {
      return { files: [], directories: [] };
    }

    const files: string[] = [];
    const directories: string[] = [];
    for (const name of names) {
      if (!name || name === "." || name === "..") {
        continue;
      }
      const childFs = path.join(dirAbs, name);
      let childSt: fs.Stats;
      try {
        childSt = fs.lstatSync(childFs);
      } catch {
        continue;
      }
      if (childSt.isSymbolicLink()) {
        const childRel = workspaceDisplayRelFromPath(root, childFs);
        if (childRel !== null) {
          pushSkippedSymlinkWorkspace(state, childRel);
        }
        continue;
      }
      if (childSt.isFile()) {
        files.push(name);
      } else if (childSt.isDirectory()) {
        directories.push(name);
      }
    }
    files.sort();
    directories.sort();
    return { files, directories };
  };
}

export function confinedReadDirectory(
  root: string,
  rootDir: string,
  extensions: readonly string[] | undefined,
  excludes: readonly string[] | undefined,
  includes: readonly string[] | undefined,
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

  const rootAbs = workspaceRootAbs(root);
  const getEntries = confinedGetAccessibleFileSystemEntries(root, state);
  return typescriptMatchFiles(
    rootDir.replace(/\\/g, "/"),
    extensions,
    excludes,
    includes,
    true,
    rootAbs,
    depth,
    getEntries,
    (p: string) => resolveConfinedPath(root, p, options, state),
  );
}

export function makeConfinedParseHost(
  root: string,
  state: ConfinedHostState,
  options: ts.CompilerOptions = { noEmit: true },
): ts.ParseConfigHost {
  const rootAbs = workspaceRootAbs(root);
  return {
    useCaseSensitiveFileNames: true,
    fileExists: (absPath) =>
      confinedFileExists(root, absPath, options, state),
    readFile: (absPath) =>
      readFileConfined(root, absPath, options, state),
    readDirectory: (rootDir, extensions, excludes, include, depth) =>
      confinedReadDirectory(
        root,
        rootDir,
        extensions,
        excludes,
        include,
        depth,
        state,
        options,
      ),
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
  const resolutions = state.workspaceResolutions ?? new Map<string, string>();
  const effectiveOptions = withWorkspacePackagePaths(
    root,
    options,
    resolutions.size > 0 ? resolutions : undefined,
  );
  const base = ts.createCompilerHost(effectiveOptions, true);
  const rootAbs = workspaceRootAbs(root);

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
    const sf =
      scriptKind === undefined
        ? ts.createSourceFile(fileName, text, languageVersion, false)
        : ts.createSourceFile(
            fileName,
            text,
            languageVersion,
            false,
            scriptKind,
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
        include,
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
  const modCache = ts.createModuleResolutionCache(
    rootAbs,
    (f) => f,
    resolveOptions,
  );
  host.resolveModuleNameLiterals = (moduleLiterals, containingFile) => {
    return moduleLiterals.map((literal) => {
      const res = ts.resolveModuleName(
        literal.text,
        containingFile,
        resolveOptions,
        host,
        modCache,
      );
      return { resolvedModule: res.resolvedModule };
    });
  };

  return host as ts.CompilerHost;
}

export function readStrictConfigText(root: string, configRel: string): string {
  const strict = readStrictWorkspaceFile(root, configRel);
  if (strict !== undefined) {
    return strict;
  }
  const state: ConfinedHostState = { warnings: [] };
  const tsAbs = typescriptPathFromRel(root, configRel);
  const nm = readFileConfined(root, tsAbs, { noEmit: true }, state);
  if (nm !== undefined) {
    return nm;
  }
  throw new Error(`cannot read confined config: ${configRel}`);
}

export function strictConfigExists(root: string, configRel: string): boolean {
  const tsAbs = typescriptPathFromRel(root, configRel);
  const state: ConfinedHostState = { warnings: [] };
  return (
    readStrictWorkspaceFile(root, configRel) !== undefined ||
    readFileConfined(root, tsAbs, { noEmit: true }, state) !== undefined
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