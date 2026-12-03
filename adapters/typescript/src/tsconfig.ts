import fs from "node:fs";
import path from "node:path";
import ts from "typescript";
import {
  joinUnderRoot,
  parseRelSegments,
  posixRel,
  readRegularFileUtf8,
  shouldSkipDirName,
} from "./fs.js";

export const BUNDLED_TYPESCRIPT_VERSION = ts.version;

export type TsconfigFailureReason =
  | "missing_tsconfig"
  | "malformed_json"
  | "unresolvable_extends"
  | "broken_reference"
  | "reference_cycle"
  | "reference_escapes_workspace"
  | "symlinked_tsconfig"
  | "unmatched_packages";

export interface ResolveTsconfigSuccess {
  ok: true;
  selected_targets: string[];
  warnings: string[];
}

export interface ResolveTsconfigFailure {
  ok: false;
  reason: TsconfigFailureReason;
  message: string;
  errors: string[];
}

export type ResolveTsconfigResult = ResolveTsconfigSuccess | ResolveTsconfigFailure;

export interface ResolveTsconfigOptions {
  root: string;
  scopes?: string[];
  packageOnly?: boolean;
  packages?: string[];
}

interface TsconfigJsonShape {
  files?: unknown;
  references?: { path?: string }[];
  extends?: string;
}

export interface PackageTarget {
  dirRel: string;
  name?: string;
  tsconfigRel: string;
}

function posixDir(rel: string): string {
  const norm = rel.replace(/\\/g, "/");
  const idx = norm.lastIndexOf("/");
  if (idx < 0) {
    return "";
  }
  return norm.slice(0, idx);
}

function posixParent(dirRel: string): string {
  if (!dirRel) {
    return "";
  }
  const idx = dirRel.lastIndexOf("/");
  return idx < 0 ? "" : dirRel.slice(0, idx);
}

function resolveRelFromDir(dirRel: string, ref: string): string {
  const segs = dirRel ? dirRel.split("/").filter(Boolean) : [];
  for (const part of ref.replace(/\\/g, "/").split("/")) {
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
  return posixRel(segs);
}

function rootAbsFrom(root: string): string {
  return joinUnderRoot(root, ".");
}

function assertInsideWorkspace(rootAbs: string, absPath: string): void {
  const rel = path.relative(rootAbs, absPath);
  if (rel.startsWith("..") || path.isAbsolute(rel)) {
    throw new Error(`path escapes workspace: ${absPath}`);
  }
}

function relFromAbs(rootAbs: string, absPath: string): string {
  assertInsideWorkspace(rootAbs, absPath);
  return path.relative(rootAbs, absPath).replace(/\\/g, "/");
}

function ensureNotSymlink(absPath: string, displayRel: string): void {
  const st = fs.lstatSync(absPath);
  if (st.isSymbolicLink()) {
    throw new Error(`symlinked tsconfig rejected: ${displayRel}`);
  }
}

function confinedRegularFileExists(root: string, rel: string): boolean {
  try {
    const abs = joinUnderRoot(root, rel);
    ensureNotSymlink(abs, rel);
    const st = fs.lstatSync(abs);
    return st.isFile();
  } catch {
    return false;
  }
}

function confinedConfigExists(root: string, configRel: string): boolean {
  return confinedRegularFileExists(root, configRel);
}

function readConfinedConfigText(root: string, configRel: string): string {
  const abs = joinUnderRoot(root, configRel);
  ensureNotSymlink(abs, configRel);
  return readRegularFileUtf8(abs);
}

function parseJsonObject(text: string, label: string): Record<string, unknown> {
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

function readConfinedByAbs(root: string, absPath: string): string | undefined {
  const rootAbs = rootAbsFrom(root);
  try {
    assertInsideWorkspace(rootAbs, absPath);
    ensureNotSymlink(absPath, relFromAbs(rootAbs, absPath));
    if (!fs.lstatSync(absPath).isFile()) {
      return undefined;
    }
    return readRegularFileUtf8(absPath);
  } catch {
    return undefined;
  }
}

function normalizeExtendsTarget(extendsRef: string): string {
  const norm = extendsRef.replace(/\\/g, "/");
  return norm.endsWith(".json") ? norm : `${norm}.json`;
}

function validateExtendsResolvable(
  root: string,
  configRel: string,
  seen = new Set<string>(),
): string[] {
  if (seen.has(configRel)) {
    return [];
  }
  seen.add(configRel);

  let raw: TsconfigJsonShape;
  try {
    const text = readConfinedConfigText(root, configRel);
    raw = parseJsonObject(text, configRel) as TsconfigJsonShape;
  } catch (exc) {
    return [String(exc)];
  }

  const extendsField = raw.extends;
  if (typeof extendsField !== "string" || !extendsField.trim()) {
    return [];
  }

  const configDirRel = posixDir(configRel);
  let extendsRel: string;
  try {
    extendsRel = normalizeExtendsTarget(
      resolveRelFromDir(configDirRel, extendsField),
    );
  } catch (exc) {
    return [`unresolvable extends in ${configRel}: ${exc}`];
  }

  if (!confinedConfigExists(root, extendsRel)) {
    return [
      `unresolvable extends in ${configRel}: cannot resolve ${extendsField}`,
    ];
  }

  return validateExtendsResolvable(root, extendsRel, seen);
}

function isSolutionStyle(cfg: TsconfigJsonShape): boolean {
  return (
    Array.isArray(cfg.files) &&
    cfg.files.length === 0 &&
    Array.isArray(cfg.references) &&
    cfg.references.length > 0
  );
}

function resolveReferenceConfigRel(
  configDirRel: string,
  refPath: string,
): string {
  if (!refPath || typeof refPath !== "string") {
    throw new Error("broken reference: empty path");
  }
  let targetRel = resolveRelFromDir(configDirRel, refPath);
  if (!targetRel.endsWith(".json")) {
    targetRel = targetRel ? `${targetRel}/tsconfig.json` : "tsconfig.json";
  }
  return targetRel;
}

function collectSolutionTargets(
  root: string,
  configRel: string,
  stack: string[],
): string[] {
  if (stack.includes(configRel)) {
    throw new Error(`reference cycle detected at ${configRel}`);
  }
  const nextStack = [...stack, configRel];

  const rawText = readConfinedConfigText(root, configRel);
  const raw = parseJsonObject(rawText, configRel) as TsconfigJsonShape;

  const extendsErrors = validateExtendsResolvable(root, configRel);
  if (extendsErrors.length > 0) {
    throw new Error(`unresolvable extends in ${configRel}: ${extendsErrors[0]}`);
  }

  if (isSolutionStyle(raw)) {
    const out: string[] = [];
    const configDirRel = posixDir(configRel);
    for (const ref of raw.references ?? []) {
      const refPath = ref?.path;
      if (!refPath) {
        throw new Error(`broken reference in ${configRel}: missing path`);
      }
      let targetRel: string;
      try {
        targetRel = resolveReferenceConfigRel(configDirRel, refPath);
      } catch (exc) {
        throw new Error(
          `reference escapes workspace from ${configRel}: ${exc}`,
        );
      }
      if (!confinedConfigExists(root, targetRel)) {
        throw new Error(`broken reference in ${configRel}: missing ${targetRel}`);
      }
      out.push(...collectSolutionTargets(root, targetRel, nextStack));
    }
    if (out.length === 0) {
      throw new Error(`broken reference graph under ${configRel}`);
    }
    return out;
  }

  return [configRel];
}

function normalizeScope(scope: string): string {
  const segs = parseRelSegments(scope, "scope");
  return posixRel(segs);
}

function targetUnderScope(targetRel: string, scopeNorm: string): boolean {
  if (!scopeNorm) {
    return true;
  }
  return targetRel === scopeNorm || targetRel.startsWith(`${scopeNorm}/`);
}

function readPackageJsonName(root: string, dirRel: string): string | undefined {
  const pkgRel = dirRel ? `${dirRel}/package.json` : "package.json";
  if (!confinedRegularFileExists(root, pkgRel)) {
    return undefined;
  }
  try {
    const abs = joinUnderRoot(root, pkgRel);
    const text = readRegularFileUtf8(abs);
    const data = parseJsonObject(text, pkgRel) as { name?: unknown };
    return typeof data.name === "string" ? data.name : undefined;
  } catch {
    return undefined;
  }
}

function discoverPackages(root: string): PackageTarget[] {
  const rootAbs = rootAbsFrom(root);
  const out: PackageTarget[] = [];

  function walk(dirRel: string, absDir: string, visited: Set<string>): void {
    let st: fs.Stats;
    try {
      st = fs.lstatSync(absDir);
    } catch {
      return;
    }
    if (st.isSymbolicLink() || !st.isDirectory()) {
      return;
    }
    const inode = `${st.dev}:${st.ino}`;
    if (visited.has(inode)) {
      return;
    }
    visited.add(inode);

    const tsconfigRel = dirRel ? `${dirRel}/tsconfig.json` : "tsconfig.json";
    if (confinedConfigExists(root, tsconfigRel)) {
      out.push({
        dirRel,
        name: readPackageJsonName(root, dirRel),
        tsconfigRel,
      });
    }

    let names: string[];
    try {
      names = fs.readdirSync(absDir).sort();
    } catch {
      return;
    }
    for (const name of names) {
      if (!name || name === "." || name === "..") {
        continue;
      }
      if (shouldSkipDirName(name, false)) {
        continue;
      }
      const childRel = dirRel ? `${dirRel}/${name}` : name;
      walk(childRel, joinUnderRoot(absDir, name), visited);
    }
  }

  walk("", rootAbs, new Set());
  return out;
}

function dedupeSort(items: string[]): string[] {
  return [...new Set(items)].sort((a, b) => a.localeCompare(b));
}

function hasNpmWorkspaces(root: string): boolean {
  if (!confinedRegularFileExists(root, "package.json")) {
    return false;
  }
  try {
    const abs = joinUnderRoot(root, "package.json");
    const text = readRegularFileUtf8(abs);
    const pkg = parseJsonObject(text, "package.json") as {
      workspaces?: unknown;
    };
    const workspaces = pkg.workspaces;
    if (Array.isArray(workspaces)) {
      return workspaces.length > 0;
    }
    if (workspaces && typeof workspaces === "object" && !Array.isArray(workspaces)) {
      const packages = (workspaces as { packages?: unknown }).packages;
      return Array.isArray(packages) && packages.length > 0;
    }
    return false;
  } catch {
    return false;
  }
}

/** When the root tsconfig covers only a slice (e.g. e2e), union in npm-workspace package tsconfigs. */
function augmentWorkspacePackageTargets(
  root: string,
  targets: string[],
  options: ResolveTsconfigOptions,
): string[] {
  if ((options.scopes ?? []).length > 0) {
    return targets;
  }
  if (options.packageOnly || (options.packages ?? []).length > 0) {
    return targets;
  }
  if (!hasNpmWorkspaces(root)) {
    return targets;
  }
  const discovered = discoverPackages(root).map((p) => p.tsconfigRel);
  return dedupeSort([...targets, ...discovered]);
}

function compileTypeScriptVersionWarning(root: string): string | undefined {
  try {
    if (!confinedRegularFileExists(root, "package.json")) {
      return undefined;
    }
    const abs = joinUnderRoot(root, "package.json");
    const text = readRegularFileUtf8(abs);
    const pkg = parseJsonObject(text, "package.json") as {
      dependencies?: Record<string, string>;
      devDependencies?: Record<string, string>;
    };
    const declared =
      pkg.devDependencies?.typescript ?? pkg.dependencies?.typescript;
    if (!declared) {
      return undefined;
    }
    const bundled = BUNDLED_TYPESCRIPT_VERSION;
    if (declared === bundled || declared.includes(bundled)) {
      return undefined;
    }
    const caret = declared.match(/^\^(\d+)\.(\d+)/);
    if (caret) {
      const [, major, minor] = caret;
      const [bMajor, bMinor] = bundled.split(".");
      if (major === bMajor && minor === bMinor) {
        return undefined;
      }
    }
    return `workspace TypeScript version (${declared}) differs from bundled adapter TypeScript ${bundled}`;
  } catch {
    return undefined;
  }
}

export function findNearestTsconfig(
  root: string,
  relPath: string,
): { ok: true; tsconfigRel: string } | ResolveTsconfigFailure {
  let segs: string[];
  try {
    segs = parseRelSegments(relPath, "file");
  } catch (exc) {
    return {
      ok: false,
      reason: "missing_tsconfig",
      message: String(exc),
      errors: [String(exc)],
    };
  }
  const norm = posixRel(segs);
  let dirRel = posixDir(norm);
  for (;;) {
    const candidate = dirRel ? `${dirRel}/tsconfig.json` : "tsconfig.json";
    if (confinedConfigExists(root, candidate)) {
      return { ok: true, tsconfigRel: candidate };
    }
    if (!dirRel) {
      break;
    }
    dirRel = posixParent(dirRel);
  }
  return {
    ok: false,
    reason: "missing_tsconfig",
    message: `no tsconfig.json found for ${norm}`,
    errors: [`no tsconfig.json found for ${norm}`],
  };
}

function expandEntryTarget(root: string, configRel: string): string[] {
  try {
    readConfinedConfigText(root, configRel);
  } catch (exc) {
    if (String(exc).includes("symlinked tsconfig")) {
      throw Object.assign(new Error(String(exc)), {
        reason: "symlinked_tsconfig" as const,
      });
    }
    throw exc;
  }
  try {
    return dedupeSort(collectSolutionTargets(root, configRel, []));
  } catch (exc) {
    const msg = String(exc);
    if (msg.includes("reference cycle")) {
      throw Object.assign(new Error(msg), {
        reason: "reference_cycle" as const,
      });
    }
    if (msg.includes("escapes workspace")) {
      throw Object.assign(new Error(msg), {
        reason: "reference_escapes_workspace" as const,
      });
    }
    if (msg.includes("unresolvable extends")) {
      throw Object.assign(new Error(msg), {
        reason: "unresolvable_extends" as const,
      });
    }
    if (msg.includes("broken reference") || msg.includes("malformed JSON")) {
      throw Object.assign(new Error(msg), {
        reason: msg.includes("malformed JSON")
          ? ("malformed_json" as const)
          : ("broken_reference" as const),
      });
    }
    throw exc;
  }
}

function filterTargets(
  root: string,
  targets: string[],
  options: ResolveTsconfigOptions,
): string[] {
  let filtered = [...targets];
  const scopeNorms = (options.scopes ?? [])
    .map((s) => {
      try {
        return normalizeScope(s);
      } catch {
        return null;
      }
    })
    .filter((s): s is string => s !== null);

  if (scopeNorms.length > 0) {
    filtered = filtered.filter((t) =>
      scopeNorms.some((scope) => {
        const dir = posixDir(t);
        return (
          targetUnderScope(t, scope) ||
          targetUnderScope(dir, scope) ||
          (scope && t === `${scope}/tsconfig.json`)
        );
      }),
    );
  }

  if (options.packageOnly) {
    filtered = filtered.filter((t) => {
      const dir = posixDir(t);
      const pkgRel = dir ? `${dir}/package.json` : "package.json";
      return confinedRegularFileExists(root, pkgRel);
    });
  }

  const wanted = (options.packages ?? []).map((p) => p.trim()).filter(Boolean);
  if (wanted.length > 0) {
    const packages = discoverPackages(root);
    const byName = new Map<string, string>();
    const byDir = new Map<string, string>();
    for (const p of packages) {
      if (p.name) {
        byName.set(p.name, p.tsconfigRel);
      }
      byDir.set(p.dirRel, p.tsconfigRel);
    }
    const matched = new Set<string>();
    for (const req of wanted) {
      let hit: string | undefined;
      if (byName.has(req)) {
        hit = byName.get(req);
      } else {
        const normReq = req.replace(/\\/g, "/").replace(/^\.\//, "");
        let segs: string[];
        try {
          segs = parseRelSegments(normReq, "packages");
        } catch {
          continue;
        }
        const dirRel = posixRel(segs);
        hit = byDir.get(dirRel);
      }
      if (hit) {
        matched.add(hit);
      }
    }
    if (matched.size === 0) {
      throw Object.assign(
        new Error(`no tsconfig targets matched packages: ${wanted.join(", ")}`),
        { reason: "unmatched_packages" as const },
      );
    }
    filtered = filtered.filter((t) => matched.has(t));
  }

  return dedupeSort(filtered);
}

export function resolveTsconfigTargets(
  options: ResolveTsconfigOptions,
): ResolveTsconfigResult {
  const warnings: string[] = [];
  const versionWarn = compileTypeScriptVersionWarning(options.root);
  if (versionWarn) {
    warnings.push(versionWarn);
  }

  const entryConfigs = new Set<string>();

  const scopes = options.scopes ?? [];
  if (scopes.length > 0) {
    for (const scope of scopes) {
      const norm = normalizeScope(scope);
      const direct = norm ? `${norm}/tsconfig.json` : "tsconfig.json";
      if (confinedConfigExists(options.root, direct)) {
        entryConfigs.add(direct);
        continue;
      }
      const probe = norm ? `${norm}/index.ts` : "index.ts";
      const nearest = findNearestTsconfig(options.root, probe);
      if (nearest.ok) {
        entryConfigs.add(nearest.tsconfigRel);
      }
    }
  } else {
    const rootTs = "tsconfig.json";
    const rootAbs = joinUnderRoot(options.root, rootTs);
    try {
      const st = fs.lstatSync(rootAbs);
      if (st.isSymbolicLink()) {
        return {
          ok: false,
          reason: "symlinked_tsconfig",
          message: `symlinked tsconfig rejected: ${rootTs}`,
          errors: [`symlinked tsconfig rejected: ${rootTs}`],
        };
      }
    } catch {
      /* missing below */
    }
    if (confinedConfigExists(options.root, rootTs)) {
      entryConfigs.add(rootTs);
    }
  }
  if (entryConfigs.size === 0 && (options.scopes ?? []).length === 0) {
    return {
      ok: false,
      reason: "missing_tsconfig",
      message: "no tsconfig.json at workspace root",
      errors: ["no tsconfig.json at workspace root"],
    };
  }

  if (entryConfigs.size === 0) {
    return {
      ok: false,
      reason: "missing_tsconfig",
      message: "no tsconfig.json found for requested scopes",
      errors: ["no tsconfig.json found for requested scopes"],
    };
  }

  try {
    const expanded: string[] = [];
    for (const entry of entryConfigs) {
      expanded.push(...expandEntryTarget(options.root, entry));
    }
    const selected = filterTargets(options.root, dedupeSort(expanded), options);
    if (selected.length === 0) {
      return {
        ok: false,
        reason: "missing_tsconfig",
        message: "no tsconfig targets remained after scope/package filters",
        errors: ["no tsconfig targets remained after scope/package filters"],
      };
    }
    const selected_targets = augmentWorkspacePackageTargets(
      options.root,
      selected,
      options,
    );
    return { ok: true, selected_targets, warnings };
  } catch (exc) {
    const err = exc as Error & { reason?: TsconfigFailureReason };
    let reason = err.reason;
    if (!reason) {
      if (String(err).includes("malformed JSON")) {
        reason = "malformed_json";
      } else if (String(err).includes("symlinked tsconfig")) {
        reason = "symlinked_tsconfig";
      } else {
        reason = "broken_reference";
      }
    }
    return {
      ok: false,
      reason,
      message: err.message || String(err),
      errors: [err.message || String(err)],
    };
  }
}