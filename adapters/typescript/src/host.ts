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
  const rel = relPosixFromAbs(rootAbs, absPath);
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

/** In-workspace node_modules/: resolve relative symlinks segment-by-segment. */
function readNodeModulesWorkspaceFile(
  root: string,
  absPath: string,
  state: ConfinedHostState,
): string | undefined {
  const rootAbs = workspaceRootAbs(root);
  const rel = relPosixFromAbs(rootAbs, absPath);
  const displayRel = rel ?? absPath;
  const segs = segmentsUnderRoot(rootAbs, absPath);
  if (segs === null || !hasNodeModulesSegment(rel ?? "")) {
    return undefined;
  }

  let cur = rootAbs;
  let hops = 0;
  for (let i = 0; i < segs.length; i++) {
    const seg = segs[i]!;
    const next = path.join(cur, seg);
    let st: fs.Stats;
    try {
      st = fs.lstatSync(next);
    } catch {
      return undefined;
    }
    if (st.isSymbolicLink()) {
      hops += 1;
      if (hops > SYMLINK_HOP_LIMIT) {
        state.warnings.push(
          `skipped node_modules symlink escaping the workspace: ${displayRel}`,
        );
        return undefined;
      }
      let target: string;
      try {
        target = fs.readlinkSync(next);
      } catch {
        return undefined;
      }
      if (path.isAbsolute(target)) {
        state.warnings.push(
          `skipped node_modules symlink escaping the workspace: ${displayRel}`,
        );
        return undefined;
      }
      const resolved = resolveRelativeLink(path.dirname(next), target);
      const rel = relPosixFromAbs(rootAbs, resolved);
      if (rel === null) {
        state.warnings.push(
          `skipped node_modules symlink escaping the workspace: ${displayRel}`,
        );
        return undefined;
      }
      cur = resolved;
      continue;
    }
    cur = next;
    if (i < segs.length - 1 && !st.isDirectory()) {
      return undefined;
    }
  }
  return readRegularNoFollow(cur);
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
  const rootAbs = workspaceRootAbs(root);
  const rel = relPosixFromAbs(rootAbs, absPath);

  const strict = readStrictWorkspaceFile(root, absPath);
  if (strict !== undefined) {
    return strict;
  }

  if (rel !== null && hasNodeModulesSegment(rel)) {
    const nm = readNodeModulesWorkspaceFile(root, absPath, state);
    if (nm !== undefined) {
      return nm;
    }
    return undefined;
  }

  if (isUnderBundledLib(options, absPath)) {
    return ts.sys.readFile(absPath);
  }

  return undefined;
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
  let st: fs.Stats;
  try {
    st = fs.lstatSync(rootDir);
  } catch {
    return [];
  }
  if (st.isSymbolicLink() || !st.isDirectory()) {
    return [];
  }
  if (depth !== undefined && depth <= 0) {
    return [];
  }

  let names: string[];
  try {
    names = fs.readdirSync(rootDir);
  } catch {
    return [];
  }

  const files = mergeExtensions(rootDir, names, extensions);
  if (depth === undefined || depth > 1) {
    const nextDepth = depth === undefined ? undefined : depth - 1;
    for (const name of names) {
      if (!name || name === "." || name === "..") {
        continue;
      }
      const child = path.join(rootDir, name);
      let cst: fs.Stats;
      try {
        cst = fs.lstatSync(child);
      } catch {
        continue;
      }
      if (cst.isSymbolicLink()) {
        continue;
      }
      if (cst.isDirectory()) {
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
      try {
        assertInsideWorkspace(root, rootDir);
        const st = fs.lstatSync(rootDir);
        if (st.isSymbolicLink()) {
          return [];
        }
      } catch {
        return [];
      }
      if (!delegateReadDirectory) {
        return [];
      }
      return [
        ...delegateReadDirectory(rootDir, extensions, excludes, include, depth),
      ];
    },
    directoryExists: (absPath) => {
      try {
        assertInsideWorkspace(root, absPath);
        const st = fs.lstatSync(absPath);
        return !st.isSymbolicLink() && st.isDirectory();
      } catch {
        return false;
      }
    },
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

  const host: ts.CompilerHost = {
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
    directoryExists: (dir) => {
      try {
        assertInsideWorkspace(root, dir);
        const st = fs.lstatSync(dir);
        return !st.isSymbolicLink() && st.isDirectory();
      } catch {
        return false;
      }
    },
    getDirectories: (dir) => {
      try {
        assertInsideWorkspace(root, dir);
        const st = fs.lstatSync(dir);
        if (st.isSymbolicLink() || !st.isDirectory()) {
          return [];
        }
        return fs
          .readdirSync(dir)
          .filter((n) => {
            try {
              const cst = fs.lstatSync(path.join(dir, n));
              return cst.isDirectory() && !cst.isSymbolicLink();
            } catch {
              return false;
            }
          });
      } catch {
        return [];
      }
    },
  };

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

  return host;
}

export function readStrictConfigText(root: string, configRel: string): string {
  const abs = joinUnderRoot(root, configRel);
  const text = readStrictWorkspaceFile(root, abs);
  if (text === undefined) {
    throw new Error(`cannot read confined config: ${configRel}`);
  }
  return text;
}

export function strictConfigExists(root: string, configRel: string): boolean {
  const abs = joinUnderRoot(root, configRel);
  return readStrictWorkspaceFile(root, abs) !== undefined;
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