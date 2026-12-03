export function sharedPing(): string {
  return "pong";
}

export function localCaller(): string {
  return sharedPing();
}
