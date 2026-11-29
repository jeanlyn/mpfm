#!/usr/bin/env bash

if [ -z "${BASH_VERSION:-}" ]; then
  exec bash "$0" "$@"
fi

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "${SCRIPT_DIR}/common.sh"

setup_repo_env
cd "$REPO_ROOT"

if [ "${1:-}" = "--" ]; then
  shift
fi

PACKAGE=0
CARGO_ARGS=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --package)
      PACKAGE=1
      shift
      ;;
    *)
      CARGO_ARGS+=("$1")
      shift
      ;;
  esac
done

echo "[build-desktop] cargo build --release --bin multi-protocol-file-manager"
if [ "${#CARGO_ARGS[@]}" -gt 0 ]; then
  cargo build --release --bin multi-protocol-file-manager "${CARGO_ARGS[@]}"
else
  cargo build --release --bin multi-protocol-file-manager
fi

if [ "$PACKAGE" -eq 1 ]; then
  echo "[build-desktop] packaging desktop release artifact"
  bash "${SCRIPT_DIR}/package-desktop.sh"
fi
