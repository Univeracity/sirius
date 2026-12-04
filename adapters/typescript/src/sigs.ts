import ts from "typescript";
import { iterTsSources } from "./fs.js";

export type SymbolKind =
  | "function"
  | "method"
  | "struct"
  | "interface"
  | "type_alias"
  | "enum"
  | "mod"
  | "const"
  | "var";

export type Visibility = "public" | "private";

export interface SymbolEntry {
  id: string;
  name: string;
  qualified_name: string;
  language: "typescript";
  kind: SymbolKind;
  visibility: Visibility;
  file: string;
  line: number;
  signature: string;
  doc?: string;
  members?: string[];
  provenance: "ast_only";
}

export interface CollectSymbolsOptions {
  root: string;
  scope?: string | null;
  includeTests: boolean;
  includeMethods: boolean;
  onlyFile?: string | null;
  scanVendor?: boolean;
  extraFiles?: string[];
}

const printer = ts.createPrinter({
  removeComments: true,
  newLine: ts.NewLineKind.LineFeed,
});

function scriptKindForFile(rel: string): ts.ScriptKind {
  return rel.toLowerCase().endsWith(".tsx")
    ? ts.ScriptKind.TSX
    : ts.ScriptKind.TS;
}

function modulePrefix(rel: string): string {
  const norm = rel.replace(/\\/g, "/");
  return norm.replace(/\.(tsx?|mts|cts)$/i, "").replace(/\//g, ".");
}

function firstDocLine(node: ts.Node, _sourceFile: ts.SourceFile): string | undefined {
  const raw = (node as { jsDoc?: ts.JSDoc[] }).jsDoc;
  if (!raw?.length) {
    return undefined;
  }
  const c = raw[0]!.comment;
  if (c === undefined) {
    return undefined;
  }
  const text = typeof c === "string" ? c : c.map((p) => p.text).join("");
  for (const line of text.split(/\r?\n/)) {
    const s = line.trim();
    if (s) {
      return s.length > 160 ? s.slice(0, 160) : s;
    }
  }
  return undefined;
}

function modifierKinds(node: ts.Node): ts.SyntaxKind[] {
  if (!ts.canHaveModifiers(node)) {
    return [];
  }
  return (node.modifiers ?? []).map((m) => m.kind);
}

function hasExportModifier(node: ts.Node): boolean {
  return modifierKinds(node).includes(ts.SyntaxKind.ExportKeyword);
}

function memberVisibility(node: ts.Node, parentExported: boolean): Visibility {
  const kinds = modifierKinds(node);
  if (
    kinds.includes(ts.SyntaxKind.PrivateKeyword) ||
    kinds.includes(ts.SyntaxKind.ProtectedKeyword)
  ) {
    return "private";
  }
  if (ts.isPropertyDeclaration(node) || ts.isMethodDeclaration(node)) {
    const name = node.name;
    if (name && ts.isPrivateIdentifier(name)) {
      return "private";
    }
  }
  if (kinds.includes(ts.SyntaxKind.PublicKeyword) || kinds.length === 0) {
    return "public";
  }
  return parentExported ? "public" : "private";
}

function declVisibility(node: ts.Node): Visibility {
  return hasExportModifier(node) ? "public" : "private";
}

const SIGNATURE_MAX = 240;

function openBraceStart(node: ts.Node, sourceFile: ts.SourceFile): number | undefined {
  for (const child of node.getChildren()) {
    if (child.kind === ts.SyntaxKind.OpenBraceToken) {
      return child.getStart(sourceFile);
    }
  }
  return undefined;
}

function balanceOpeningParens(s: string): string {
  let depth = 0;
  let lastBalanced = 0;
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (ch === "(") {
      depth++;
    } else if (ch === ")") {
      depth--;
      if (depth === 0) {
        lastBalanced = i + 1;
      }
    }
  }
  if (depth <= 0) {
    return s;
  }
  if (lastBalanced > 0) {
    return s.slice(0, lastBalanced).trimEnd();
  }
  return s.trimEnd();
}

function normalizeSignatureHeader(raw: string): string {
  let s = raw.replace(/\s+/g, " ").trim();
  s = s.replace(/\(\s+/g, "(").replace(/\s+\)/g, ")");
  if (s.endsWith(";")) {
    s = s.slice(0, -1).trimEnd();
  }
  if (s.length > SIGNATURE_MAX) {
    s = s.slice(0, SIGNATURE_MAX).trimEnd();
    s = balanceOpeningParens(s);
    if (s.length > SIGNATURE_MAX) {
      s = s.slice(0, SIGNATURE_MAX - 1).trimEnd() + "…";
      s = balanceOpeningParens(s);
    } else if (!s.endsWith("…")) {
      s = s + "…";
    }
  } else {
    s = balanceOpeningParens(s);
  }
  return s;
}

function declarationHeaderEnd(node: ts.Node, sourceFile: ts.SourceFile): number {
  if (ts.isVariableDeclaration(node)) {
    const init = node.initializer;
    if (init && (ts.isArrowFunction(init) || ts.isFunctionExpression(init))) {
      return declarationHeaderEnd(init, sourceFile);
    }
    return node.end;
  }
  if (
    ts.isFunctionDeclaration(node) ||
    ts.isMethodDeclaration(node) ||
    ts.isConstructorDeclaration(node) ||
    ts.isFunctionExpression(node)
  ) {
    const body = node.body;
    if (body) {
      return body.getStart(sourceFile);
    }
    return node.end;
  }
  if (ts.isArrowFunction(node)) {
    if (ts.isBlock(node.body)) {
      return node.body.getStart(sourceFile);
    }
    const gt = node.equalsGreaterThanToken;
    return gt ? gt.getStart(sourceFile) : node.body.getStart(sourceFile);
  }
  if (ts.isGetAccessor(node) || ts.isSetAccessor(node)) {
    if (node.body) {
      return node.body.getStart(sourceFile);
    }
    return node.end;
  }
  if (ts.isMethodSignature(node)) {
    return node.end;
  }
  if (ts.isClassDeclaration(node) || ts.isInterfaceDeclaration(node) || ts.isEnumDeclaration(node)) {
    const brace = openBraceStart(node, sourceFile);
    if (brace !== undefined) {
      return brace;
    }
    return node.end;
  }
  if (ts.isTypeAliasDeclaration(node) || ts.isModuleDeclaration(node)) {
    if (ts.isModuleDeclaration(node) && node.body && ts.isModuleBlock(node.body)) {
      const brace = openBraceStart(node.body, sourceFile);
      if (brace !== undefined) {
        return brace;
      }
      return node.body.getStart(sourceFile);
    }
    return node.end;
  }
  const brace = openBraceStart(node, sourceFile);
  if (brace !== undefined) {
    return brace;
  }
  return node.end;
}

export function compactSignature(node: ts.Node, sourceFile: ts.SourceFile): string {
  const start = node.getStart(sourceFile);
  const end = declarationHeaderEnd(node, sourceFile);
  const raw = sourceFile.text.slice(start, end).trimEnd();
  return normalizeSignatureHeader(raw);
}

function formatMethodMember(node: ts.Node, sourceFile: ts.SourceFile): string {
  if (ts.isConstructorDeclaration(node)) {
    const params = node.parameters
      .map((p) => printer.printNode(ts.EmitHint.Unspecified, p, sourceFile))
      .join(", ");
    return `constructor(${params})`;
  }
  if (ts.isMethodDeclaration(node) || ts.isMethodSignature(node)) {
    return compactSignature(node, sourceFile);
  }
  if (ts.isGetAccessor(node)) {
    return compactSignature(node, sourceFile);
  }
  if (ts.isSetAccessor(node)) {
    return compactSignature(node, sourceFile);
  }
  return compactSignature(node, sourceFile);
}

function isFunctionInitializer(expr: ts.Expression | undefined): boolean {
  if (!expr) {
    return false;
  }
  return ts.isArrowFunction(expr) || ts.isFunctionExpression(expr);
}

function symbolName(name: ts.PropertyName | undefined): string | null {
  if (!name) {
    return null;
  }
  if (ts.isIdentifier(name)) {
    return name.text;
  }
  if (ts.isStringLiteral(name) || ts.isNumericLiteral(name)) {
    return name.text;
  }
  if (ts.isPrivateIdentifier(name)) {
    return name.text;
  }
  return null;
}

interface Ctx {
  file: string;
  module: string;
  prefix: string;
  includeMethods: boolean;
  out: SymbolEntry[];
}

function qualified(module: string, prefix: string, name: string): string {
  if (prefix) {
    return `${module}.${prefix}.${name}`;
  }
  return `${module}.${name}`;
}

function pushSymbol(
  ctx: Ctx,
  name: string,
  kind: SymbolKind,
  visibility: Visibility,
  node: ts.Node,
  sourceFile: ts.SourceFile,
  members?: string[],
): void {
  const qn = qualified(ctx.module, ctx.prefix, name);
  const entry: SymbolEntry = {
    id: `${ctx.file}::${qn}`,
    name,
    qualified_name: qn,
    language: "typescript",
    kind,
    visibility,
    file: ctx.file,
    line: sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1,
    signature: compactSignature(node, sourceFile),
    provenance: "ast_only",
  };
  const doc = firstDocLine(node, sourceFile);
  if (doc) {
    entry.doc = doc;
  }
  if (members && members.length > 0) {
    entry.members = members;
  }
  ctx.out.push(entry);
}

function collectClassMembers(
  node: ts.ClassDeclaration,
  sourceFile: ts.SourceFile,
  exported: boolean,
): string[] {
  const members: string[] = [];
  for (const member of node.members) {
    if (
      ts.isMethodDeclaration(member) ||
      ts.isConstructorDeclaration(member) ||
      ts.isGetAccessor(member) ||
      ts.isSetAccessor(member)
    ) {
      members.push(formatMethodMember(member, sourceFile));
    }
  }
  return members;
}

function emitClassMembers(
  ctx: Ctx,
  className: string,
  node: ts.ClassDeclaration,
  sourceFile: ts.SourceFile,
  exported: boolean,
): void {
  if (!ctx.includeMethods) {
    return;
  }
  for (const member of node.members) {
    const mname = symbolName(
      ts.isConstructorDeclaration(member) ? undefined : member.name,
    );
    if (ts.isConstructorDeclaration(member)) {
      pushSymbol(
        { ...ctx, prefix: ctx.prefix ? `${ctx.prefix}.${className}` : className },
        "constructor",
        "method",
        memberVisibility(member, exported),
        member,
        sourceFile,
      );
      continue;
    }
    if (!mname) {
      continue;
    }
    if (
      ts.isMethodDeclaration(member) ||
      ts.isGetAccessor(member) ||
      ts.isSetAccessor(member)
    ) {
      pushSymbol(
        { ...ctx, prefix: ctx.prefix ? `${ctx.prefix}.${className}` : className },
        mname,
        "method",
        memberVisibility(member, exported),
        member,
        sourceFile,
      );
    }
  }
}

function visitStatement(
  stmt: ts.Statement,
  ctx: Ctx,
  sourceFile: ts.SourceFile,
): void {
  if (ts.isFunctionDeclaration(stmt) && stmt.name) {
    pushSymbol(ctx, stmt.name.text, "function", declVisibility(stmt), stmt, sourceFile);
    return;
  }
  if (ts.isClassDeclaration(stmt) && stmt.name) {
    const exported = hasExportModifier(stmt);
    const members = collectClassMembers(stmt, sourceFile, exported);
    pushSymbol(
      ctx,
      stmt.name.text,
      "struct",
      declVisibility(stmt),
      stmt,
      sourceFile,
      members,
    );
    emitClassMembers(ctx, stmt.name.text, stmt, sourceFile, exported);
    return;
  }
  if (ts.isInterfaceDeclaration(stmt)) {
    pushSymbol(ctx, stmt.name.text, "interface", declVisibility(stmt), stmt, sourceFile);
    if (ctx.includeMethods) {
      for (const member of stmt.members) {
        if (ts.isMethodSignature(member) && ts.isIdentifier(member.name)) {
          pushSymbol(
            { ...ctx, prefix: ctx.prefix ? `${ctx.prefix}.${stmt.name.text}` : stmt.name.text },
            member.name.text,
            "method",
            "public",
            member,
            sourceFile,
          );
        }
      }
    }
    return;
  }
  if (ts.isTypeAliasDeclaration(stmt)) {
    pushSymbol(ctx, stmt.name.text, "type_alias", declVisibility(stmt), stmt, sourceFile);
    return;
  }
  if (ts.isEnumDeclaration(stmt)) {
    pushSymbol(ctx, stmt.name.text, "enum", declVisibility(stmt), stmt, sourceFile);
    return;
  }
  if (ts.isModuleDeclaration(stmt) && stmt.name) {
    const name = stmt.name.getText(sourceFile);
    pushSymbol(ctx, name, "mod", declVisibility(stmt), stmt, sourceFile);
    if (stmt.body && ts.isModuleBlock(stmt.body)) {
      const childCtx: Ctx = {
        ...ctx,
        prefix: ctx.prefix ? `${ctx.prefix}.${name}` : name,
      };
      for (const inner of stmt.body.statements) {
        visitStatement(inner, childCtx, sourceFile);
      }
    }
    return;
  }
  if (ts.isVariableStatement(stmt)) {
    const vis = declVisibility(stmt);
    const flags = stmt.declarationList.flags;
    for (const decl of stmt.declarationList.declarations) {
      if (!ts.isIdentifier(decl.name)) {
        continue;
      }
      const n = decl.name.text;
      if (isFunctionInitializer(decl.initializer)) {
        pushSymbol(ctx, n, "function", vis, decl, sourceFile);
      } else if (flags & ts.NodeFlags.Const) {
        pushSymbol(ctx, n, "const", vis, decl, sourceFile);
      } else {
        pushSymbol(ctx, n, "var", vis, decl, sourceFile);
      }
    }
  }
}

function extractFromSource(
  rel: string,
  text: string,
  includeMethods: boolean,
): { symbols: SymbolEntry[]; warnings: string[] } {
  const warnings: string[] = [];
  const sourceFile = ts.createSourceFile(
    rel,
    text,
    ts.ScriptTarget.Latest,
    true,
    scriptKindForFile(rel),
  );
  const parseDiagnostics =
    (
      sourceFile as ts.SourceFile & {
        parseDiagnostics?: readonly ts.Diagnostic[];
      }
    ).parseDiagnostics ?? [];
  if (parseDiagnostics.length > 0) {
    const msg = parseDiagnostics
      .slice(0, 3)
      .map((d: ts.Diagnostic) =>
        ts.flattenDiagnosticMessageText(d.messageText, " "),
      )
      .join("; ");
    warnings.push(`parse issues in ${rel}: ${msg}`);
  }
  const ctx: Ctx = {
    file: rel.replace(/\\/g, "/"),
    module: modulePrefix(rel),
    prefix: "",
    includeMethods,
    out: [],
  };
  for (const stmt of sourceFile.statements) {
    visitStatement(stmt, ctx, sourceFile);
  }
  return { symbols: ctx.out, warnings };
}

function sortSymbols(symbols: SymbolEntry[]): SymbolEntry[] {
  return [...symbols].sort((a, b) => {
    if (a.file !== b.file) {
      return a.file.localeCompare(b.file);
    }
    if (a.line !== b.line) {
      return a.line - b.line;
    }
    return a.id.localeCompare(b.id);
  });
}

function serializeSymbol(sym: SymbolEntry): SymbolEntry {
  const out: SymbolEntry = { ...sym };
  if (out.members && out.members.length === 0) {
    delete out.members;
  }
  return out;
}

export function collectSymbols(options: CollectSymbolsOptions): {
  ok: true;
  symbols: SymbolEntry[];
  warnings: string[];
} {
  const { sources, state } = iterTsSources({
    root: options.root || ".",
    scope: options.scope ?? null,
    includeTests: options.includeTests,
    scanVendor: Boolean(options.scanVendor),
    extraFiles: options.extraFiles ?? [],
    onlyFile: options.onlyFile ?? null,
  });

  const symbols: SymbolEntry[] = [];
  const parseWarnings: string[] = [];

  for (const { rel, text } of sources) {
    const { symbols: fileSyms, warnings: parseWarn } = extractFromSource(
      rel,
      text,
      options.includeMethods,
    );
    symbols.push(...fileSyms);
    parseWarnings.push(...parseWarn);
  }

  const warnings = [...state.warnings, ...parseWarnings];
  const sorted = sortSymbols(symbols).map(serializeSymbol);
  const uniqWarnings = [...new Set(warnings)].slice(0, 32);
  return { ok: true, symbols: sorted, warnings: uniqWarnings };
}
