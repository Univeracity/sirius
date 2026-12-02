#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="${1:-$HOME/.local/bin}"

mkdir -p "$BIN_DIR"

if ! (cd "$ROOT_DIR" && rust-analyzer --version >/dev/null 2>&1); then
  if command -v rustup >/dev/null 2>&1; then
    echo "Installing rust-analyzer for the active Rust toolchain..."
    if ! (cd "$ROOT_DIR" && rustup component add rust-analyzer); then
      echo "Could not install rust-analyzer. A working rust-analyzer is required for Rust semantic lookups." >&2
    fi
  else
    echo "Install rust-analyzer through your Rust distribution to enable Rust semantic lookups." >&2
  fi
fi

echo "Building sirius-go-helper..."
(cd "$ROOT_DIR/go-helper" && go build -o "$ROOT_DIR/go-helper/sirius-go-helper" .)

echo "Building sirius and sirius-mcp (release)..."
if ! (cd "$ROOT_DIR" && cargo build --release --offline --bin sirius --bin sirius-mcp); then
  echo "Offline cargo cache incomplete; retrying online..."
  (cd "$ROOT_DIR" && cargo build --release --bin sirius --bin sirius-mcp)
fi

ln -sf "$ROOT_DIR/target/release/sirius" "$BIN_DIR/sirius"
ln -sf "$ROOT_DIR/target/release/sirius-mcp" "$BIN_DIR/sirius-mcp"
ln -sf "$ROOT_DIR/go-helper/sirius-go-helper" "$BIN_DIR/sirius-go-helper"

echo "Installed symlinks into $BIN_DIR:"
ls -l "$BIN_DIR/sirius" "$BIN_DIR/sirius-mcp" "$BIN_DIR/sirius-go-helper"
