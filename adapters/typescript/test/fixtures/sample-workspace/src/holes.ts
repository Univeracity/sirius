declare function todo(msg: string): never;

// sirius:hole
export function work(n: number): string {
  // TODO: backlog only — must not be a hole
  if (n < 0) {
    throw new Error("TODO: finish negative branch");
  }
  todo("wire later");
  return String(n);
}