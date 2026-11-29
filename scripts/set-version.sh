#!/usr/bin/env bash

if [ -z "${BASH_VERSION:-}" ]; then
  exec bash "$0" "$@"
fi

set -euo pipefail

if [ "${1:-}" = "--" ]; then
  shift
fi

if [ "$#" -ne 1 ]; then
  echo "Usage: $0 <version>" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
version="${1#v}"

python3 - "$REPO_ROOT" "$version" <<'PY'
import pathlib
import re
import sys

repo_root = pathlib.Path(sys.argv[1])
version = sys.argv[2]
if not re.fullmatch(r"\d+\.\d+\.\d+(?:[-.][0-9A-Za-z.-]+)?", version):
    raise SystemExit(f"Invalid version: {version}")

cargo_path = repo_root / "Cargo.toml"
cargo_text = cargo_path.read_text(encoding="utf-8")
cargo_pattern = re.compile(r'(?ms)(^\[package\].*?^version = ")([^"]+)(")')

if not cargo_pattern.search(cargo_text):
    raise SystemExit("Failed to locate [package] version in Cargo.toml")

cargo_text = cargo_pattern.sub(lambda m: f'{m.group(1)}{version}{m.group(3)}', cargo_text, count=1)
cargo_path.write_text(cargo_text, encoding="utf-8")

print(version)
PY

# Keep Cargo.lock package version in sync with Cargo.toml when cargo is available.
if command -v cargo >/dev/null 2>&1; then
  (cd "$REPO_ROOT" && cargo metadata --format-version 1 >/dev/null)
fi
