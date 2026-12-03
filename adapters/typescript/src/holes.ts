import ts from "typescript";
import { iterTsSources } from "./fs.js";

export interface HoleEntry {
  language: "typescript";
  file: string;
  line: number;
  kind: string;
  hole_name?: string;
  enclosing_symbol?: string;
  expected_type?: string;
  in_scope_locals: string[];
  snippet: string;
  provenance: "ast_only";
}

export interface CollectHolesOptions {
  root: string;
  scope?: string | null;
  includeTests: boolean;
  scanVendor?: boolean;
  extraFiles?: string[];
}

const TODO_ERROR = /^(TODO|FIXME|Not implemented|unimplemented)/i;

function scriptKindForFile(rel: string): ts.ScriptKind {
  return rel.toLowerCase().endsWith(".tsx")
    ? ts.ScriptKind.TSX
    : ts.ScriptKind.TS;
}

function lineSnippet(sourceFile: ts.SourceFile, line: number): string {
  const lines = sourceFile.text.split(/\r?\n/);
  return (lines[line - 1] ?? "").trim();
}

function symbolFromNode(node: ts.Node): { name: string; retType?: string; locals: string[] } | null {
  let cur: ts.Node | undefined = node;
  while (cur) {
    if (ts.isFunctionDeclaration(cur) && cur.name) {
      const locals = cur.parameters
        .map((p) => (ts.isIdentifier(p.name) ? p.name.text : null))
        .filter((x): x is string => !!x);
      const retType = cur.type ? cur.type.getText() : undefined;
      return { name: cur.name.text, retType, locals };
    }
    if (ts.isMethodDeclaration(cur) && ts.isIdentifier(cur.name)) {
      const locals = cur.parameters
        .map((p) => (ts.isIdentifier(p.name) ? p.name.text : null))
        .filter((x): x is string => !!x);
      const retType = cur.type ? cur.type.getText() : undefined;
      const cls = cur.parent && ts.isClassDeclaration(cur.parent) && cur.parent.name
        ? cur.parent.name.text
        : undefined;
      return { name: cls ? `${cls}.${cur.name.text}` : cur.name.text, retType, locals };
    }
    if (ts.isArrowFunction(cur)) {
      const locals = cur.parameters
        .map((p) => (ts.isIdentifier(p.name) ? p.name.text : null))
        .filter((x): x is string => !!x);
      const retType = cur.type ? cur.type.getText() : undefined;
      return { name: "arrow", retType, locals };
    }
    cur = cur.parent;
  }
  return null;
}

function emitSiriusHoleComment(
  sourceFile: ts.SourceFile,
  rel: string,
  holes: HoleEntry[],
  raw: string,
  pos: number,
): void {
  const trimmed = raw.trim();
  const isLine = trimmed.startsWith("//");
  const isBlock = trimmed.startsWith("/*");
  if (!isLine && !isBlock) {
    return;
  }
  const body = isLine
    ? trimmed.slice(2).trim()
    : trimmed.replace(/^\/\*+|\*+\/$/g, "").trim();
  if (body.includes("TODO:") && !body.includes("sirius:hole")) {
    return;
  }
  if (body === "sirius:hole" || body.startsWith("sirius:hole ")) {
    const line = sourceFile.getLineAndCharacterOfPosition(pos).line + 1;
    holes.push({
      language: "typescript",
      file: rel,
      line,
      kind: "sirius_hole_comment",
      hole_name: "sirius:hole",
      in_scope_locals: [],
      snippet: isLine ? `// ${body}` : `/* ${body} */`,
      provenance: "ast_only",
    });
  }
}

function scanCommentRanges(
  sourceFile: ts.SourceFile,
  rel: string,
  holes: HoleEntry[],
): void {
  const text = sourceFile.text;
  const seen = new Set<number>();
  const consume = (ranges: ts.CommentRange[] | undefined): void => {
    for (const range of ranges ?? []) {
      if (seen.has(range.pos)) {
        continue;
      }
      seen.add(range.pos);
      emitSiriusHoleComment(
        sourceFile,
        rel,
        holes,
        text.slice(range.pos, range.end),
        range.pos,
      );
    }
  };
  consume(ts.getLeadingCommentRanges(text, 0));
  const visit = (node: ts.Node): void => {
    consume(ts.getLeadingCommentRanges(text, node.getFullStart()));
    consume(ts.getTrailingCommentRanges(text, node.getEnd()));
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);

  const variant = rel.toLowerCase().endsWith(".tsx")
    ? ts.LanguageVariant.JSX
    : ts.LanguageVariant.Standard;
  const scanner = ts.createScanner(
    ts.ScriptTarget.Latest,
    false,
    variant,
    text,
  );
  while (scanner.scan() !== ts.SyntaxKind.EndOfFileToken) {
    if (scanner.getToken() === ts.SyntaxKind.SingleLineCommentTrivia) {
      const pos = scanner.getTokenPos();
      if (seen.has(pos)) {
        continue;
      }
      seen.add(pos);
      emitSiriusHoleComment(
        sourceFile,
        rel,
        holes,
        scanner.getTokenText(),
        pos,
      );
    }
  }
}

function isTodoThrow(node: ts.ThrowStatement): boolean {
  const expr = node.expression;
  if (!expr || !ts.isNewExpression(expr)) {
    return false;
  }
  const callee = exprName(expr.expression);
  if (callee !== "Error") {
    return false;
  }
  const arg0 = expr.arguments?.[0];
  if (!arg0 || !ts.isStringLiteral(arg0)) {
    return false;
  }
  return TODO_ERROR.test(arg0.text);
}

function exprName(expr: ts.Expression): string | null {
  if (ts.isIdentifier(expr)) {
    return expr.text;
  }
  if (ts.isPropertyAccessExpression(expr)) {
    const left = exprName(expr.expression);
    return left ? `${left}.${expr.name.text}` : expr.name.text;
  }
  return null;
}

function collectFromSource(
  rel: string,
  text: string,
  holes: HoleEntry[],
  warnings: string[],
): void {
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

  scanCommentRanges(sourceFile, rel, holes);

  const visit = (node: ts.Node): void => {
    if (ts.isThrowStatement(node) && isTodoThrow(node)) {
      const sym = symbolFromNode(node);
      const line = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
      const arg0 = (node.expression as ts.NewExpression).arguments?.[0] as ts.StringLiteral;
      holes.push({
        language: "typescript",
        file: rel,
        line,
        kind: "todo_error_throw",
        hole_name: arg0.text,
        enclosing_symbol: sym?.name,
        expected_type: sym?.retType,
        in_scope_locals: sym?.locals ?? [],
        snippet: lineSnippet(sourceFile, line),
        provenance: "ast_only",
      });
    }
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression)) {
      const name = node.expression.text;
      if (name === "todo" || name === "unimplemented") {
        const sym = symbolFromNode(node);
        const line =
          sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1;
        holes.push({
          language: "typescript",
          file: rel,
          line,
          kind: `${name}_call`,
          hole_name: name,
          enclosing_symbol: sym?.name,
          expected_type: sym?.retType,
          in_scope_locals: sym?.locals ?? [],
          snippet: lineSnippet(sourceFile, line),
          provenance: "ast_only",
        });
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
}

function sortHoles(holes: HoleEntry[]): HoleEntry[] {
  return [...holes].sort((a, b) => {
    if (a.file !== b.file) {
      return a.file.localeCompare(b.file);
    }
    if (a.line !== b.line) {
      return a.line - b.line;
    }
    return (a.hole_name ?? "").localeCompare(b.hole_name ?? "");
  });
}

export function collectHoles(options: CollectHolesOptions): Record<string, unknown> {
  const { sources, state } = iterTsSources({
    root: options.root || ".",
    scope: options.scope ?? null,
    includeTests: options.includeTests,
    scanVendor: Boolean(options.scanVendor),
    extraFiles: options.extraFiles ?? [],
    onlyFile: null,
  });

  const holes: HoleEntry[] = [];
  const parseWarnings: string[] = [];
  for (const { rel, text } of sources) {
    collectFromSource(rel, text, holes, parseWarnings);
  }

  const warnings = [...state.warnings, ...parseWarnings];
  return {
    ok: true,
    holes: sortHoles(holes),
    warnings: [...new Set(warnings)].slice(0, 32),
  };
}