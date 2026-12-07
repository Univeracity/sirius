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
import {
  hasNodeModulesInConfigRel,
  parsePackageJsonObject,
  parseTsconfigJsonObject,
  readFileConfined,
  typescriptPathFromRel,
  workspaceFsBase,
  readStrictConfigText,
  resolveRelFromDir,
  strictConfigExists,
  type ConfinedHostState,
} from "./host.js";

const STUB_COMPILER_OPTIONS: ts.CompilerOptions = { noEmit: true };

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
  extends?: string | string[];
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

function confinedRegularFileExists(root: string, rel: string): boolean {
  try {
    const abs = joinUnderRoot(root, rel);
    const st = fs.lstatSync(abs);
    return st.isFile() || st.isSymbolicLink();
  } catch {
    return false;
  }
}

function confinedConfigExists(root: string, configRel: string): boolean {
  return strictConfigExists(root, configRel);
}

function readConfinedConfigText(root: string, configRel: string): string {
  return readStrictConfigText(root, configRel);
}

function readPackageJsonText(root: string, pkgRel: string): string {
  const segs = pkgRel.split("/").filter(Boolean);
  let cur = joinUnderRoot(root, ".");
  for (let i = 0; i < segs.length; i++) {
    const seg = segs[i]!;
    cur = path.join(cur, seg);
    let st: fs.Stats;
    try {
      st = fs.lstatSync(cur);
    } catch {
      throw new Error(`cannot read package.json: ${pkgRel}`);
    }
    if (st.isSymbolicLink()) {
      throw new Error(`symlinked package.json rejected: ${pkgRel}`);
    }
    if (i < segs.length - 1 && !st.isDirectory()) {
      throw new Error(`cannot read package.json: ${pkgRel}`);
    }
  }
  return readStrictConfigText(root, pkgRel);
}

function tsconfigCandidateRels(baseRel: string): string[] {
  const norm = baseRel.replace(/\\/g, "/");
  if (norm.endsWith(".json")) {
    return [norm];
  }
  return [...new Set([`${norm}.json`, `${norm}/tsconfig.json`])];
}

function firstExistingTsconfigRel(
  root: string,
  baseRels: string[],
): string | undefined {
  for (const base of baseRels) {
    for (const cand of tsconfigCandidateRels(base)) {
      if (confinedConfigExists(root, cand)) {
        return cand;
      }
    }
  }
  return undefined;
}

function exportTargetToRel(
  exportValue: unknown,
  pkgRootRel: string,
): string[] {
  if (typeof exportValue === "string") {
    const t = exportValue.trim();
    if (!t) {
      return [];
    }
    try {
      return [resolveRelFromDir(pkgRootRel, t)];
    } catch {
      return [];
    }
  }
  if (
    exportValue &&
    typeof exportValue === "object" &&
    !Array.isArray(exportValue)
  ) {
    const obj = exportValue as Record<string, unknown>;
    const out: string[] = [];
    for (const key of ["types", "import", "default", "require"]) {
      const v = obj[key];
      if (typeof v === "string" && v.trim()) {
        out.push(...exportTargetToRel(v, pkgRootRel));
      }
    }
    return out;
  }
  return [];
}

function resolveExtendsViaPackageJson(
  root: string,
  pkgRootRel: string,
  subpath: string,
): string | undefined {
  const state: ConfinedHostState = { warnings: [] };
  const pkgJsonRel = `${pkgRootRel}/package.json`;
  const text = readFileConfined(
    root,
    typescriptPathFromRel(root, pkgJsonRel),
    STUB_COMPILER_OPTIONS,
    state,
  );
  if (!text) {
    return undefined;
  }
  let data: Record<string, unknown>;
  try {
    data = parsePackageJsonObject(text, pkgJsonRel);
  } catch {
    return undefined;
  }
  const exports = data.exports;
  const candidates: string[] = [];
  if (!subpath) {
    if (typeof exports === "string") {
      candidates.push(...exportTargetToRel(exports, pkgRootRel));
    } else if (exports && typeof exports === "object" && !Array.isArray(exports)) {
      const map = exports as Record<string, unknown>;
      if (map["."] !== undefined) {
        candidates.push(...exportTargetToRel(map["."], pkgRootRel));
      } else {
        candidates.push(...exportTargetToRel(map, pkgRootRel));
      }
    }
    if (typeof data.tsconfig === "string" && data.tsconfig.trim()) {
      candidates.push(...exportTargetToRel(data.tsconfig, pkgRootRel));
    }
  } else if (exports && typeof exports === "object" && !Array.isArray(exports)) {
    const keys = [
      `./${subpath}`,
      `./${subpath}.json`,
      `./${subpath}/tsconfig.json`,
    ];
    const map = exports as Record<string, unknown>;
    for (const key of keys) {
      const hit = map[key];
      if (hit !== undefined) {
        candidates.push(...exportTargetToRel(hit, pkgRootRel));
      }
    }
  }
  for (const base of candidates) {
    const found = firstExistingTsconfigRel(root, [base]);
    if (found) {
      return found;
    }
  }
  return undefined;
}

function resolveExtendsRel(
  root: string,
  configRel: string,
  extendsField: string,
): string {
  const configDirRel = posixDir(configRel);
  const normalizedField = extendsField.replace(/\\/g, "/");
  // TypeScript treats only rooted, `./` and `../` specifiers as file paths; any
  // other specifier is a package name and never matches a file beside the config.
  const isPathSpecifier =
    normalizedField.startsWith("/") ||
    normalizedField.startsWith("./") ||
    normalizedField.startsWith("../") ||
    /^[A-Za-z]:\//.test(normalizedField);
  if (isPathSpecifier) {
    const resolvedBase = resolveRelFromDir(configDirRel, extendsField);
    const foundLocal = firstExistingTsconfigRel(root, [resolvedBase]);
    if (foundLocal) {
      return foundLocal;
    }
  } else {
    let pkgName = extendsField;
    let subpath = "";
    if (extendsField.startsWith("@")) {
      const firstSlash = extendsField.indexOf("/");
      if (firstSlash >= 0) {
        const secondSlash = extendsField.indexOf("/", firstSlash + 1);
        if (secondSlash >= 0) {
          pkgName = extendsField.slice(0, secondSlash);
          subpath = extendsField.slice(secondSlash + 1);
        } else {
          pkgName = extendsField;
        }
      }
    } else {
      const slash = extendsField.indexOf("/");
      pkgName = slash >= 0 ? extendsField.slice(0, slash) : extendsField;
      subpath = slash >= 0 ? extendsField.slice(slash + 1) : "";
    }

    const nmRoots = [
      configDirRel
        ? `${configDirRel}/node_modules/${pkgName}`
        : `node_modules/${pkgName}`,
      `node_modules/${pkgName}`,
    ];
    // Match TypeScript's package extends precedence: package.json `exports` / `tsconfig` before direct paths.
    for (const pkgRoot of nmRoots) {
      const viaPkgJson = resolveExtendsViaPackageJson(
        root,
        pkgRoot,
        subpath,
      );
      if (viaPkgJson) {
        return viaPkgJson;
      }
    }
    const directBases = [
      ...nmRoots.map((pkgRoot) =>
        subpath ? `${pkgRoot}/${subpath}` : pkgRoot,
      ),
      configDirRel
        ? `${configDirRel}/node_modules/${extendsField}`
        : `node_modules/${extendsField}`,
    ];
    const foundDirect = firstExistingTsconfigRel(root, directBases);
    if (foundDirect) {
      return foundDirect;
    }
  }
  throw new Error(`cannot resolve ${extendsField}`);
}

function extendsFailureReason(exc: unknown): string {
  return String(exc).replace(/^Error:\s*/, "");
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
    raw = parseTsconfigJsonObject(text, configRel) as TsconfigJsonShape;
  } catch (exc) {
    return [String(exc)];
  }

  const extendsField = raw.extends;
  const refs: string[] = [];
  if (typeof extendsField === "string" && extendsField.trim()) {
    refs.push(extendsField.trim());
  } else if (Array.isArray(extendsField)) {
    for (const item of extendsField) {
      if (typeof item === "string" && item.trim()) {
        refs.push(item.trim());
      }
    }
  }
  if (refs.length === 0) {
    return [];
  }

  const errors: string[] = [];
  for (const ext of refs) {
    try {
      const extendsRel = resolveExtendsRel(root, configRel, ext);
      errors.push(...validateExtendsResolvable(root, extendsRel, seen));
    } catch (exc) {
      const msg = extendsFailureReason(exc);
      errors.push(
        msg.includes("unresolvable extends in ")
          ? msg
          : `unresolvable extends in ${configRel}: ${msg}`,
      );
    }
  }
  return errors;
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
  const raw = parseTsconfigJsonObject(rawText, configRel) as TsconfigJsonShape;

  const extendsErrors = validateExtendsResolvable(root, configRel);
  if (extendsErrors.length > 0) {
    throw new Error(extendsErrors[0]);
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

function tsconfigCoversScope(tsconfigRel: string, scopeNorm: string): boolean {
  if (!scopeNorm) {
    return true;
  }
  const dir = posixDir(tsconfigRel);
  if (dir === "") {
    return true;
  }
  return scopeNorm === dir || scopeNorm.startsWith(`${dir}/`);
}

function readPackageJsonName(root: string, dirRel: string): string | undefined {
  const pkgRel = dirRel ? `${dirRel}/package.json` : "package.json";
  if (!confinedRegularFileExists(root, pkgRel)) {
    return undefined;
  }
  try {
    const abs = joinUnderRoot(root, pkgRel);
    const text = readPackageJsonText(root, pkgRel);
    const data = parsePackageJsonObject(text, pkgRel) as { name?: unknown };
    return typeof data.name === "string" ? data.name : undefined;
  } catch {
    return undefined;
  }
}

function discoverPackages(root: string): PackageTarget[] {
  const rootAbs = workspaceFsBase(root);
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
      walk(childRel, joinUnderRoot(root, childRel), visited);
    }
  }

  walk("", rootAbs, new Set());
  return out;
}

function dedupeSort(items: string[]): string[] {
  return [...new Set(items)].sort((a, b) => a.localeCompare(b));
}

function hasPnpmWorkspace(root: string): boolean {
  if (!confinedRegularFileExists(root, "pnpm-workspace.yaml")) {
    return false;
  }
  try {
    const abs = joinUnderRoot(root, "pnpm-workspace.yaml");
    const st = fs.lstatSync(abs);
    if (!st.isFile() || st.isSymbolicLink()) {
      return false;
    }
    const text = readRegularFileUtf8(abs);
    return /^\s*packages\s*:/m.test(text);
  } catch {
    return false;
  }
}

function hasNpmWorkspaces(root: string): boolean {
  if (hasPnpmWorkspace(root)) {
    return true;
  }
  if (!confinedRegularFileExists(root, "package.json")) {
    return false;
  }
  try {
    const text = readPackageJsonText(root, "package.json");
    const pkg = parsePackageJsonObject(text, "package.json") as {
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
    const text = readPackageJsonText(root, "package.json");
    const pkg = parsePackageJsonObject(text, "package.json") as {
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

export function expandEntryTarget(root: string, configRel: string): string[] {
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
    const msg =
      exc instanceof Error ? exc.message : extendsFailureReason(exc);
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
      scopeNorms.some((scope) => tsconfigCoversScope(t, scope)),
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
  const root = options.root.trim() === "" ? "." : options.root;
  const warnings: string[] = [];
  const versionWarn = compileTypeScriptVersionWarning(root);
  if (versionWarn) {
    warnings.push(versionWarn);
  }

  const entryConfigs = new Set<string>();

  const scopes = options.scopes ?? [];
  if (scopes.length > 0) {
    for (const scope of scopes) {
      const norm = normalizeScope(scope);
      const direct = norm ? `${norm}/tsconfig.json` : "tsconfig.json";
      if (confinedConfigExists(root, direct)) {
        entryConfigs.add(direct);
        continue;
      }
      const probe = norm ? `${norm}/index.ts` : "index.ts";
      const nearest = findNearestTsconfig(root, probe);
      if (nearest.ok) {
        entryConfigs.add(nearest.tsconfigRel);
      }
    }
  } else {
    const rootTs = "tsconfig.json";
    const rootAbs = joinUnderRoot(root, rootTs);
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
    if (confinedConfigExists(root, rootTs)) {
      entryConfigs.add(rootTs);
    } else if (hasNpmWorkspaces(root)) {
      for (const pkg of discoverPackages(root)) {
        entryConfigs.add(pkg.tsconfigRel);
      }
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
      expanded.push(...expandEntryTarget(root, entry));
    }
  let union = augmentWorkspacePackageTargets(
    root,
    dedupeSort(expanded),
    options,
  );
  const validated: string[] = [];
  for (const targetRel of union) {
    validated.push(...expandEntryTarget(root, targetRel));
  }
  const selected = filterTargets(
    root,
    dedupeSort(validated),
    options,
  );
    if (selected.length === 0) {
      return {
        ok: false,
        reason: "missing_tsconfig",
        message: "no tsconfig targets remained after scope/package filters",
        errors: ["no tsconfig targets remained after scope/package filters"],
      };
    }
    return { ok: true, selected_targets: selected, warnings };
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

function packageEntrySource(root: string, dirRel: string): string | undefined {
  const pkgRel = dirRel ? `${dirRel}/package.json` : "package.json";
  if (!confinedRegularFileExists(root, pkgRel)) {
    return undefined;
  }
  try {
    const data = parsePackageJsonObject(
      readPackageJsonText(root, pkgRel),
      pkgRel,
    ) as {
      main?: unknown;
      types?: unknown;
      module?: unknown;
      exports?: unknown;
    };
    const candidates: string[] = [];
    const pushIf = (v: unknown) => {
      if (typeof v === "string" && v.trim()) {
        candidates.push(v.trim());
      }
    };
    pushIf(data.types);
    pushIf(data.module);
    pushIf(data.main);
    if (data.exports && typeof data.exports === "object" && data.exports !== null) {
      const exp = data.exports as Record<string, unknown>;
      pushIf(exp.types);
      pushIf(exp.import);
      pushIf(exp.default);
    }
    if (candidates.length === 0) {
      candidates.push("src/index.ts", "index.ts");
    }
    for (const c of candidates) {
      const norm = c.replace(/^\.\//, "");
      let rel: string;
      try {
        rel = resolveRelFromDir(dirRel, norm);
      } catch {
        continue;
      }
      try {
        const abs = joinUnderRoot(root, rel);
        const segs = rel.split("/").filter(Boolean);
        let cur = joinUnderRoot(root, ".");
        for (let i = 0; i < segs.length; i++) {
          const seg = segs[i]!;
          cur = path.join(cur, seg);
          const st = fs.lstatSync(cur);
          if (st.isSymbolicLink()) {
            throw new Error("symlink");
          }
          if (i < segs.length - 1 && !st.isDirectory()) {
            throw new Error("missing");
          }
        }
        const st = fs.lstatSync(abs);
        if (st.isFile() && !st.isSymbolicLink()) {
          return rel;
        }
      } catch {
        /* try next */
      }
    }
  } catch {
    return undefined;
  }
  return undefined;
}

export function buildWorkspaceModuleResolutions(
  root: string,
): Map<string, string> {
  const out = new Map<string, string>();
  for (const pkg of discoverPackages(root)) {
    if (!pkg.name) {
      continue;
    }
    const abs = packageEntrySource(root, pkg.dirRel);
    if (abs) {
      out.set(pkg.name, abs);
    }
  }
  return out;
}