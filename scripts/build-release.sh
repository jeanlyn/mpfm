#!/usr/bin/env bash

if [ -z "${BASH_VERSION:-}" ]; then
  exec bash "$0" "$@"
fi

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "${script_dir}/common.sh"

setup_repo_env
cd "$REPO_ROOT"

PACKAGE_DESKTOP=0
for arg in "$@"; do
  case "$arg" in
    --package)
      PACKAGE_DESKTOP=1
      ;;
    --)
      ;;
    *)
      echo "Unknown argument: $arg" >&2
      echo "Usage: scripts/build-release.sh [--package]" >&2
      exit 1
      ;;
  esac
done

echo "[build-release] verify version metadata"
bash "${script_dir}/release-version.sh" >/dev/null

echo "[build-release] run checks"
bash "${script_dir}/check.sh"

echo "[build-release] run cargo tests"
cargo test --all-features --verbose

echo "[build-release] build CLI"
bash "${script_dir}/build-cli.sh"

echo "[build-release] build GPUI desktop binary"
if [ "$PACKAGE_DESKTOP" -eq 1 ]; then
  bash "${script_dir}/build-desktop.sh" --package
else
  bash "${script_dir}/build-desktop.sh"
fi

echo "[build-release] done"
