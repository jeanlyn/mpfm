#!/usr/bin/env bash

COMMON_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${COMMON_DIR}/.." && pwd)"

setup_repo_env() {
  export PATH="$HOME/.cargo/bin:/usr/local/bin:/opt/homebrew/bin:$HOME/.local/bin:$PATH"
  ensure_cargo
}

ensure_cargo() {
  if ! command -v cargo >/dev/null 2>&1; then
    echo "[env] cargo is required but was not found in PATH. Install Rust via https://rustup.rs" >&2
    exit 1
  fi
}
