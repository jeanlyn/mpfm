#!/usr/bin/env bash

# If invoked with `sh scripts/install-git-hooks.sh`, re-run under bash.
if [ -z "${BASH_VERSION:-}" ]; then
  exec bash "$0" "$@"
fi

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCRIPT_DIR/common.sh"

repo_root="$REPO_ROOT"
cd "$repo_root"

hooks_dir="$repo_root/.git/hooks"

if [[ ! -d "$hooks_dir" ]]; then
  echo "[hooks] .git/hooks not found. Are you in a git repo?" >&2
  exit 1
fi

cat > "$hooks_dir/pre-push" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# Only run checks if Rust, script, or workflow files changed
while read -r local_ref local_sha remote_ref remote_sha; do
  if [ "$remote_sha" = "0000000000000000000000000000000000000000" ]; then
    range="$local_sha"
  else
    range="$remote_sha..$local_sha"
  fi

  if git diff --name-only "$range" | grep -qE '\.(rs|toml|sh|ps1|yml|yaml)$|^src/|^scripts/|^\.github/'; then
    echo "[hooks] Code/CI changes detected in $range, running checks..."
    bash "$repo_root/scripts/check.sh"
    exit $?
  fi
done

echo "[hooks] No code changes detected, skipping checks."
EOF

chmod +x "$hooks_dir/pre-push"

echo "[hooks] Installed pre-push hook -> scripts/check.sh"
