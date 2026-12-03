import fs from "node:fs";
import path from "node:path";

export const PROTOCOL = "sirius.adapter.v1";
export const ADAPTER_VERSION = "0.1.0";

export const DEFAULT_SKIP_DIRS = new Set([
  "node_modules",
  "dist",
  "build",
  "out",
  ".next",
  ".nuxt",
  ".svelte-kit",
  ".turbo",
  ".cache",
  "coverage",
  ".git",
  ".sirius-artifacts",
  "vendor",
]);

/** Never increment excluded_dirs_with_sources for these directory names. */
export const NEVER_COUNT_EXCLUDED = new Set([
  "node_modules",
  ".git",
  ".sirius-artifacts",
]);

const TS_SUFFIXES = [".ts", ".tsx", ".mts", ".cts"] as const;
const MAX_WARNINGS = 32;

const O_RDONLY = fs.constants.O_RDONLY;
const O_NOFOLLOW = fs.constants.O_NOFOLLOW;
const O_NONBLOCK = fs.constants.O_NONBLOCK;
const OPEN_FLAGS = O_RDONLY | O_NOFOLLOW | O_NONBLOCK;

export function posixRel(segments: string[]): string {
  return segments.join("/");
}

export function parseRelSegments(
  raw: string | null | undefined,
  label = "scope",
): string[] {
  if (raw === null || raw === undefined) {
    return [];
  }
  const trimmed = String(raw).trim();
  if (!trimmed || trimmed === ".") {
    return [];
  }
  if (
    path.isAbsolute(trimmed) ||
    trimmed.startsWith("/") ||
    trimmed.startsWith("\\")
  ) {
    throw new Error(`${label} path must be relative to workspace root: ${raw}`);
  }
  const norm = trimmed.replace(/\\/g, "/");
  const segs: string[] = [];
  for (const seg of norm.split("/")) {
    if (!seg || seg === ".") {
      continue;
    }
    if (seg === "..") {
      throw new Error(
        `${label} path must not contain parent traversal: ${raw}`,
      );
    }
    if (seg.includes("\0")) {
      throw new Error(`${label} path contains NUL byte: ${raw}`);
    }
    segs.push(seg);
  }
  return segs;
}

export function isTsFileName(name: string): boolean {
  const lower = name.toLowerCase();
  return TS_SUFFIXES.some((s) => lower.endsWith(s));
}

export function isTestTsPath(rel: string, fileName: string): boolean {
  const lower = fileName.toLowerCase();
  if (/\.test\.(ts|tsx|mts|cts)$/i.test(lower)) {
    return true;
  }
  if (/\.spec\.(ts|tsx|mts|cts)$/i.test(lower)) {
    return true;
  }
  const norm = rel.replace(/\\/g, "/");
  if (norm.startsWith("tests/") || norm.includes("/tests/")) {
    return true;
  }
  if (norm.startsWith("__tests__/") || norm.includes("/__tests__/")) {
    return true;
  }
  return false;
}

export function shouldSkipDirName(
  name: string,
  scanVendor: boolean,
): boolean {
  if (!name || name === "." || name === "..") {
    return true;
  }
  if (name.startsWith(".")) {
    return true;
  }
  if (name === "vendor" && scanVendor) {
    return false;
  }
  return DEFAULT_SKIP_DIRS.has(name);
}

export class ScanState {
  warnings: string[] = [];
  seenSymlinks = new Set<string>();
  skippedSymlinks = 0;
  excludedDirsWithSources = 0;
  symlinkedTsFiles: string[] = [];
  unreadableTsFiles: string[] = [];

  warn(msg: string): void {
    if (this.warnings.length < MAX_WARNINGS) {
      this.warnings.push(msg);
    }
  }

  recordSymlink(rel: string, isTs: boolean): void {
    const norm = rel.replace(/\\/g, "/");
    if (!this.seenSymlinks.has(norm)) {
      this.seenSymlinks.add(norm);
      this.skippedSymlinks += 1;
    }
    if (isTs && !this.symlinkedTsFiles.includes(norm)) {
      this.symlinkedTsFiles.push(norm);
    }
  }

  recordUnreadable(rel: string): void {
    const norm = rel.replace(/\\/g, "/");
    if (!this.unreadableTsFiles.includes(norm)) {
      this.unreadableTsFiles.push(norm);
    }
  }
}

export function normalizeWorkspaceRoot(root: string): string {
  const t = root.trim();
  if (t === "" || t === ".") {
    return process.cwd();
  }
  return path.isAbsolute(t) ? t : path.resolve(t);
}

/** Join under workspace root without calling path.resolve(root). */
export function joinUnderRoot(root: string, relPosix: string): string {
  const base = normalizeWorkspaceRoot(root);
  if (!relPosix || relPosix === ".") {
    return base;
  }
  const segs = relPosix.split("/").filter(Boolean);
  return path.join(base, ...segs);
}

function lstatNoFollow(absPath: string): fs.Stats {
  return fs.lstatSync(absPath);
}

export function openRegularFile(absPath: string): number {
  return fs.openSync(absPath, OPEN_FLAGS);
}

export function isRegularFileFd(fd: number): boolean {
  return fs.fstatSync(fd).isFile();
}

export function readRegularFileUtf8(absPath: string): string {
  const fd = openRegularFile(absPath);
  try {
    if (!isRegularFileFd(fd)) {
      throw new Error("not a regular file");
    }
    return fs.readFileSync(fd, "utf8");
  } finally {
    fs.closeSync(fd);
  }
}

function dirContainsTsSources(
  absDir: string,
  remainingDepth: number,
): boolean {
  if (remainingDepth <= 0) {
    return false;
  }
  let names: string[];
  try {
    names = fs.readdirSync(absDir);
  } catch {
    return false;
  }
  for (const name of names) {
    if (!name || name === "." || name === "..") {
      continue;
    }
    const childAbs = joinUnderRoot(absDir, name);
    let st: fs.Stats;
    try {
      st = lstatNoFollow(childAbs);
    } catch {
      continue;
    }
    if (st.isSymbolicLink()) {
      continue;
    }
    if (st.isFile() && isTsFileName(name)) {
      return true;
    }
    if (st.isDirectory() && remainingDepth > 1 && name !== ".git") {
      if (dirContainsTsSources(childAbs, remainingDepth - 1)) {
        return true;
      }
    }
  }
  return false;
}

export interface WalkOptions {
  root: string;
  scope?: string | null;
  includeTests: boolean;
  scanVendor?: boolean;
  extraFiles?: string[];
  onlyFile?: string | null;
}

export interface WalkedSource {
  rel: string;
  text: string;
}

function* walkDir(
  root: string,
  relPrefix: string,
  absDir: string,
  includeTests: boolean,
  scanVendor: boolean,
  state: ScanState,
  visitedDirInodes: Set<string>,
): Generator<WalkedSource> {
  let names: string[];
  try {
    names = fs.readdirSync(absDir).sort();
  } catch (exc) {
    const loc = relPrefix || ".";
    state.warn(`failed to list directory ${loc}: ${exc}`);
    return;
  }

  for (const name of names) {
    if (!name || name === "." || name === "..") {
      continue;
    }
    if (name.includes("/") || name.includes("\\") || name.includes("\0")) {
      continue;
    }
    const rel = relPrefix ? `${relPrefix}/${name}` : name;
    const abs = joinUnderRoot(root, rel);
    let st: fs.Stats;
    try {
      st = lstatNoFollow(abs);
    } catch (exc) {
      state.warn(`failed to stat ${rel}: ${exc}`);
      continue;
    }

    if (st.isSymbolicLink()) {
      state.recordSymlink(rel, isTsFileName(name));
      continue;
    }

    if (st.isDirectory()) {
      const inodeKey = `${st.dev}:${st.ino}`;
      if (visitedDirInodes.has(inodeKey)) {
        state.recordSymlink(rel, false);
        continue;
      }
      visitedDirInodes.add(inodeKey);

      if (shouldSkipDirName(name, scanVendor)) {
        if (!NEVER_COUNT_EXCLUDED.has(name)) {
          try {
            const stDir = lstatNoFollow(abs);
            if (stDir.isDirectory() && !stDir.isSymbolicLink()) {
              if (dirContainsTsSources(abs, 4)) {
                state.excludedDirsWithSources += 1;
              }
            }
          } catch {
            /* ignore */
          }
        }
        continue;
      }

      yield* walkDir(
        root,
        rel,
        abs,
        includeTests,
        scanVendor,
        state,
        visitedDirInodes,
      );
      continue;
    }

    if (st.isFile() && isTsFileName(name)) {
      if (!includeTests && isTestTsPath(rel, name)) {
        continue;
      }
      try {
        const text = readRegularFileUtf8(abs);
        yield { rel: rel.replace(/\\/g, "/"), text };
      } catch (exc) {
        state.recordUnreadable(rel);
        state.warn(`failed to read ${rel}: ${exc}`);
      }
    }
  }
}

function* readScopedPath(
  root: string,
  scopeRaw: string,
  includeTests: boolean,
  scanVendor: boolean,
  state: ScanState,
  onlyFile: boolean,
): Generator<WalkedSource> {
  const scopeSegs = parseRelSegments(scopeRaw, "scope");
  if (scopeSegs.length === 0) {
    const rootAbs = joinUnderRoot(root, ".");
    const visited = new Set<string>();
    const rootSt = lstatNoFollow(rootAbs);
    if (rootSt.isDirectory() && !rootSt.isSymbolicLink()) {
      visited.add(`${rootSt.dev}:${rootSt.ino}`);
    }
    yield* walkDir(root, "", rootAbs, includeTests, scanVendor, state, visited);
    return;
  }

  let absCur = joinUnderRoot(root, ".");
  for (let i = 0; i < scopeSegs.length - 1; i++) {
    const seg = scopeSegs[i]!;
    const next = joinUnderRoot(absCur, seg);
    let st: fs.Stats;
    try {
      st = lstatNoFollow(next);
    } catch (exc) {
      throw new Error(
        `scope path escapes workspace or cannot be resolved: ${scopeRaw}`,
      );
    }
    if (st.isSymbolicLink()) {
      throw new Error(`scope path refuses symlink: ${scopeRaw}`);
    }
    if (!st.isDirectory()) {
      throw new Error(
        `scope path escapes workspace or cannot be resolved: ${scopeRaw}`,
      );
    }
    absCur = next;
  }

  const leaf = scopeSegs[scopeSegs.length - 1]!;
  const relPrefix = posixRel(scopeSegs);
  const leafAbs = joinUnderRoot(absCur, leaf);
  let st: fs.Stats;
  try {
    st = lstatNoFollow(leafAbs);
  } catch {
    throw new Error(`scope path cannot be resolved inside workspace: ${scopeRaw}`);
  }
  if (st.isSymbolicLink()) {
    throw new Error(`scope path refuses symlink: ${scopeRaw}`);
  }
  if (st.isDirectory()) {
    const visited = new Set<string>();
    visited.add(`${st.dev}:${st.ino}`);
    yield* walkDir(
      root,
      relPrefix,
      leafAbs,
      includeTests,
      scanVendor,
      state,
      visited,
    );
    return;
  }
  if (st.isFile()) {
    if (!isTsFileName(leaf)) {
      return;
    }
    const text = readRegularFileUtf8(leafAbs);
    yield { rel: relPrefix, text };
    return;
  }
  throw new Error(`scope path is not a regular file or directory: ${scopeRaw}`);
}

function readExtraFile(
  root: string,
  rawExtra: string,
  includeTests: boolean,
  state: ScanState,
  strict: boolean,
  applyIncludeTestsFilter = true,
): WalkedSource | null {
  let segs: string[];
  try {
    segs = parseRelSegments(rawExtra, "extra_files");
  } catch (exc) {
    if (strict) {
      throw exc;
    }
    state.warn(`skipping invalid extra_files path ${JSON.stringify(rawExtra)}: ${exc}`);
    return null;
  }
  if (segs.length === 0) {
    return null;
  }
  const norm = posixRel(segs);
  if (!isTsFileName(segs[segs.length - 1]!)) {
    return null;
  }
  if (
    applyIncludeTestsFilter &&
    !includeTests &&
    isTestTsPath(norm, segs[segs.length - 1]!)
  ) {
    return null;
  }

  let absCur = joinUnderRoot(root, ".");
  for (let i = 0; i < segs.length - 1; i++) {
    const seg = segs[i]!;
    const next = joinUnderRoot(absCur, seg);
    let st: fs.Stats;
    try {
      st = lstatNoFollow(next);
    } catch (exc) {
      if (strict) {
        throw new Error(`cannot access ${JSON.stringify(norm)}: ${exc}`);
      }
      state.warn(`failed to stat parent of ${norm}: ${exc}`);
      return null;
    }
    if (st.isSymbolicLink()) {
      state.recordSymlink(norm, true);
      state.warn(`skipped ${norm}: refusing symlinked parent directory`);
      return null;
    }
    if (!st.isDirectory()) {
      return null;
    }
    absCur = next;
  }

  const leaf = segs[segs.length - 1]!;
  const leafAbs = joinUnderRoot(absCur, leaf);
  let st: fs.Stats;
  try {
    st = lstatNoFollow(leafAbs);
  } catch (exc) {
    if (strict) {
      throw new Error(`cannot stat ${JSON.stringify(norm)}: ${exc}`);
    }
    state.warn(`failed to stat ${norm}: ${exc}`);
    return null;
  }
  if (st.isSymbolicLink()) {
    state.recordSymlink(norm, true);
    state.warn(`skipped ${norm}: refusing symlinked source file`);
    return null;
  }
  if (!st.isFile()) {
    return null;
  }
  try {
    const text = readRegularFileUtf8(leafAbs);
    return { rel: norm, text };
  } catch (exc) {
    if (strict) {
      throw new Error(`cannot read ${JSON.stringify(norm)}: ${exc}`);
    }
    state.recordUnreadable(norm);
    state.warn(`failed to read ${norm}: ${exc}`);
    return null;
  }
}

export function iterTsSources(options: WalkOptions): {
  sources: Generator<WalkedSource>;
  state: ScanState;
} {
  const root = options.root || ".";
  const state = new ScanState();
  const scanVendor = Boolean(options.scanVendor);
  const includeTests = Boolean(options.includeTests);
  const extraFiles = Array.isArray(options.extraFiles) ? options.extraFiles : [];

  function* gen(): Generator<WalkedSource> {
    const seen = new Set<string>();

    if (options.onlyFile) {
      try {
        parseRelSegments(options.onlyFile, "file");
      } catch (exc) {
        throw exc;
      }
      const found = readExtraFile(
        root,
        options.onlyFile,
        includeTests,
        state,
        true,
        false,
      );
      if (found) {
        seen.add(found.rel);
        yield found;
      }
      return;
    }

    const scope = options.scope ?? null;
    if (scope !== null && scope !== undefined) {
      try {
        parseRelSegments(scope, "scope");
      } catch (exc) {
        throw exc;
      }
    }

    try {
      for (const item of readScopedPath(
        root,
        scope ?? "",
        includeTests,
        scanVendor,
        state,
        false,
      )) {
        seen.add(item.rel);
        yield item;
      }
    } catch (exc) {
      throw exc;
    }

    for (const raw of extraFiles) {
      if (typeof raw !== "string" || !isTsFileName(raw)) {
        continue;
      }
      const found = readExtraFile(root, raw, includeTests, state, false);
      if (found && !seen.has(found.rel)) {
        seen.add(found.rel);
        yield found;
      }
    }
  }

  return { sources: gen(), state };
}