declare module "../dist/cli.js" {
  export function handle(req: Record<string, unknown>): Record<string, unknown>;
}

declare module "../dist/fs.js" {
  export function joinUnderRoot(root: string, rel: string): string;
  export function iterTsSources(options: Record<string, unknown>): {
    sources: Iterable<{ rel: string; text: string }>;
    state: { skippedSymlinks: number; excludedDirsWithSources: number; warnings: string[] };
  };
  export function parseRelSegments(
    raw: string | null | undefined,
    label?: string,
  ): string[];
}

declare module "../dist/sigs.js" {
  export interface TestSymbolEntry {
    id: string;
    name: string;
    qualified_name: string;
    language: string;
    kind: string;
    visibility: string;
    file: string;
    line: number;
    signature: string;
    doc?: string;
    members?: string[];
    provenance: string;
  }

  export function collectSymbols(options: Record<string, unknown>): {
    ok: true;
    symbols: TestSymbolEntry[];
    warnings: string[];
  };
}
declare module "../dist/trust.js" {
  export function collectTrust(options: Record<string, unknown>): Record<string, unknown>;
}

declare module "../dist/holes.js" {
  export function collectHoles(options: Record<string, unknown>): Record<string, unknown>;
}
