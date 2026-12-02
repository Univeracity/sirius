import { exec as runChild } from "node:child_process";
import { writeFile } from "node:fs/promises";

export function runCommand(cmd: string): void {
  runChild(cmd);
}

export function persist(path: string, body: string): void {
  void writeFile(path, body, "utf8");
}

export function unsafeEval(code: string): unknown {
  return eval(code);
}

export async function fetchRemote(url: string): Promise<unknown> {
  return fetch(url);
}