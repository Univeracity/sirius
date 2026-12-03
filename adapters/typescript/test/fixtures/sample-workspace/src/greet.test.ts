import { greet } from "./index.js";

export function testGreet(): void {
  if (greet("x") !== "hello x") {
    throw new Error("fail");
  }
}