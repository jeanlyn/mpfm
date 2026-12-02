#!/usr/bin/env bash

if [ -z "${BASH_VERSION:-}" ]; then
  exec bash "$0" "$@"
fi

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
release_workflow="$repo_root/.github/workflows/release.yml"
workflow_readme="$repo_root/.github/workflows/README.md"
release_script="$repo_root/scripts/release.sh"
common_script="$repo_root/scripts/common.sh"
package_script="$repo_root/scripts/package-desktop.sh"
package_ps1="$repo_root/scripts/package-desktop.ps1"
windows_nsi="$repo_root/scripts/windows-installer.nsi"
build_rs="$repo_root/build.rs"

assert_contains() {
  local file="$1"
  local needle="$2"

  if ! grep -Fq -- "$needle" "$file"; then
    echo "Expected $file to contain:" >&2
    echo "$needle" >&2
    exit 1
  fi
}

assert_not_contains() {
  local file="$1"
  local needle="$2"

  if grep -Fq -- "$needle" "$file"; then
    echo "Expected $file not to contain:" >&2
    echo "$needle" >&2
    exit 1
  fi
}

assert_not_line() {
  local file="$1"
  local line="$2"

  if grep -Fxq -- "$line" "$file"; then
    echo "Expected $file not to contain exact line:" >&2
    echo "$line" >&2
    exit 1
  fi
}

ruby - "$release_workflow" <<'RUBY'
require "yaml"

raw = File.read(ARGV.fetch(0))
["pnpm", "setup-node", "tauri-action", "tauri.conf.json", "webview2", "libwebkit2gtk"].each do |legacy|
  abort "Release workflow must not reference legacy token #{legacy}" if raw.downcase.include?(legacy)
end

workflow = YAML.load_file(ARGV.fetch(0))
jobs = workflow.fetch("jobs")

desktop_job = jobs.fetch("build-desktop")
desktop_rows = desktop_job.fetch("strategy").fetch("matrix").fetch("include")
desktop_actual = desktop_rows.map do |row|
  row.values_at("name", "os", "asset_os", "asset_arch", "rust_target", "artifact_ext")
end
desktop_expected = [
  ["macOS Apple Silicon", "macos-latest", "macos", "aarch64", "aarch64-apple-darwin", "dmg"],
  ["macOS Intel", "macos-latest", "macos", "x86_64", "x86_64-apple-darwin", "dmg"],
  ["Linux", "ubuntu-22.04", "linux", "x86_64", "x86_64-unknown-linux-gnu", "tar.gz"],
  ["Windows", "windows-2022", "windows", "x86_64", "x86_64-pc-windows-msvc", "zip"]
]
abort "Desktop release matrix does not match canonical GPUI OS/architecture mapping" unless desktop_actual == desktop_expected

desktop_upload = desktop_job.fetch("steps").find { |step| step["name"] == "Upload desktop artifact" }
expected_desktop_path = 'dist/mpfm-v${{ needs.check-version.outputs.version }}-desktop-${{ matrix.asset_os }}-${{ matrix.asset_arch }}.${{ matrix.artifact_ext }}'
abort "Desktop upload path is not canonical" unless desktop_upload&.dig("with", "path") == expected_desktop_path

win_installer_upload = desktop_job.fetch("steps").find { |step| step["name"] == "Upload Windows desktop installer" }
expected_win_installer_path = 'dist/mpfm-v${{ needs.check-version.outputs.version }}-desktop-${{ matrix.asset_os }}-${{ matrix.asset_arch }}-setup.exe'
abort "Windows installer upload step is missing or not canonical" unless win_installer_upload&.fetch("if", nil) == "runner.os == 'Windows'" && win_installer_upload.dig("with", "path") == expected_win_installer_path

linux_pkg_upload = desktop_job.fetch("steps").find { |step| step["name"] == "Upload Linux desktop installers" }
linux_pkg_path = linux_pkg_upload&.dig("with", "path").to_s
abort "Linux DEB/RPM upload step is missing or incomplete" unless linux_pkg_upload&.fetch("if", nil) == "matrix.asset_os == 'linux'" && linux_pkg_path.include?(".deb") && linux_pkg_path.include?(".rpm")

cli_job = jobs.fetch("build-cli")
cli_rows = cli_job.fetch("strategy").fetch("matrix").fetch("include")
cli_actual = cli_rows.map do |row|
  row.values_at("target", "asset_os", "asset_arch", "archive", "binary_name")
end
cli_expected = [
  ["x86_64-unknown-linux-musl", "linux", "x86_64", "tar.gz", "main_cli"],
  ["aarch64-unknown-linux-musl", "linux", "aarch64", "tar.gz", "main_cli"],
  ["x86_64-apple-darwin", "macos", "x86_64", "tar.gz", "main_cli"],
  ["aarch64-apple-darwin", "macos", "aarch64", "tar.gz", "main_cli"],
  ["x86_64-pc-windows-msvc", "windows", "x86_64", "zip", "main_cli.exe"],
  ["aarch64-pc-windows-msvc", "windows", "aarch64", "zip", "main_cli.exe"]
]
abort "CLI release matrix does not match canonical OS/architecture mapping" unless cli_actual == cli_expected

unix_upload = cli_job.fetch("steps").find { |step| step["name"] == "Upload CLI artifact (Unix)" }
windows_upload = cli_job.fetch("steps").find { |step| step["name"] == "Upload CLI artifact (Windows)" }
abort "Unix CLI upload must only include tar.gz archives" unless unix_upload&.fetch("if", nil) == "runner.os != 'Windows'" && unix_upload.dig("with", "path") == "dist/*.tar.gz"
abort "Windows CLI upload must only include zip archives" unless windows_upload&.fetch("if", nil) == "runner.os == 'Windows'" && windows_upload.dig("with", "path") == "dist/*.zip"

publish_job = jobs.fetch("publish-release")
expected_needs = ["check-version", "release-notes", "build-desktop", "build-cli"]
abort "publish-release must wait for all build jobs" unless publish_job["needs"] == expected_needs
RUBY

assert_contains "$release_workflow" "bash ./scripts/package-desktop.sh"
assert_contains "$release_workflow" '--formats "tar.gz,deb,rpm"'
assert_contains "$release_workflow" "./scripts/package-desktop.ps1"
assert_contains "$release_workflow" "SHA256SUMS.txt"
assert_contains "$release_workflow" 'mpfm-v${VERSION}-cli-${{ matrix.asset_os }}-${{ matrix.asset_arch }}.tar.gz'
assert_contains "$release_workflow" 'mpfm-v$version-cli-${{ matrix.asset_os }}-${{ matrix.asset_arch }}.zip'
assert_contains "$release_workflow" 'path: dist/*.tar.gz'
assert_contains "$release_workflow" 'path: dist/*.zip'
assert_not_line "$release_workflow" "          path: dist/*"

assert_not_contains "$release_script" "package.json"
assert_not_contains "$release_script" "tauri.conf.json"
assert_contains "$release_script" '"Cargo.toml"'
assert_contains "$release_script" '"Cargo.lock"'

assert_not_contains "$common_script" "ensure_min_node"
assert_not_contains "$common_script" "pnpm"
assert_contains "$common_script" "ensure_cargo"

assert_contains "$package_ps1" 'mpfm-v$cleanVersion-desktop-windows-$Arch'
assert_contains "$package_ps1" 'windows-installer.nsi'
assert_contains "$package_ps1" '-setup.exe'
assert_contains "$windows_nsi" 'MUI_ICON'
assert_contains "$windows_nsi" '$DESKTOP\${APP_NAME}.lnk'
assert_contains "$windows_nsi" '$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk'
assert_contains "$build_rs" 'set_icon_with_id("icons/icon.ico", "1")'

assert_contains "$workflow_readme" "macOS Apple Silicon \`dmg\`"
assert_contains "$workflow_readme" "macOS Intel \`dmg\`"
assert_contains "$workflow_readme" "SHA256SUMS.txt"
assert_contains "$workflow_readme" "## FAQ"
assert_contains "$workflow_readme" "xattr -dr com.apple.quarantine /Applications/mpfm.app"
assert_not_contains "$workflow_readme" "tauri.conf.json"
assert_not_contains "$workflow_readme" "WebView2"
assert_not_contains "$workflow_readme" "pnpm run"

# Smoke-test desktop packaging layout in a temporary directory
tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

mock_bin="$tmp_dir/multi-protocol-file-manager"
printf '#!/bin/sh\necho mpfm\n' > "$mock_bin"
chmod +x "$mock_bin"

bash "$package_script" \
  --os macos \
  --arch aarch64 \
  --version 9.9.9 \
  --binary "$mock_bin" \
  --out-dir "$tmp_dir/out-macos" \
  --app-only >/dev/null

test -x "$tmp_dir/out-macos/mpfm.app/Contents/MacOS/multi-protocol-file-manager"
test -f "$tmp_dir/out-macos/mpfm.app/Contents/Info.plist"
test -f "$tmp_dir/out-macos/mpfm.app/Contents/Resources/icon.icns"
assert_contains "$tmp_dir/out-macos/mpfm.app/Contents/Info.plist" "<string>9.9.9</string>"
assert_contains "$tmp_dir/out-macos/mpfm.app/Contents/Info.plist" "<string>com.mpfm.app</string>"

bash "$package_script" \
  --os linux \
  --arch x86_64 \
  --version 9.9.9 \
  --binary "$mock_bin" \
  --out-dir "$tmp_dir/out-linux" >/dev/null

linux_archive="$tmp_dir/out-linux/mpfm-v9.9.9-desktop-linux-x86_64.tar.gz"
test -f "$linux_archive"
linux_archive_entries="$(tar -tzf "$linux_archive")"
grep -Fq "mpfm-v9.9.9-desktop-linux-x86_64/multi-protocol-file-manager" <<< "$linux_archive_entries"
grep -Fq "mpfm-v9.9.9-desktop-linux-x86_64/mpfm.desktop" <<< "$linux_archive_entries"
grep -Fq "mpfm-v9.9.9-desktop-linux-x86_64/icon.png" <<< "$linux_archive_entries"

if command -v dpkg-deb >/dev/null 2>&1; then
  bash "$package_script" \
    --os linux \
    --arch x86_64 \
    --version 9.9.9 \
    --binary "$mock_bin" \
    --out-dir "$tmp_dir/out-linux-deb" \
    --formats deb >/dev/null

  deb_pkg="$tmp_dir/out-linux-deb/mpfm-v9.9.9-desktop-linux-x86_64.deb"
  test -f "$deb_pkg"
  deb_entries="$(dpkg-deb -c "$deb_pkg")"
  grep -Fq "/usr/bin/multi-protocol-file-manager" <<< "$deb_entries"
  grep -Fq "/usr/bin/mpfm" <<< "$deb_entries"
  grep -Fq "/usr/share/applications/mpfm.desktop" <<< "$deb_entries"
  grep -Fq "/usr/share/icons/hicolor/256x256/apps/mpfm.png" <<< "$deb_entries"
fi

if command -v rpmbuild >/dev/null 2>&1; then
  bash "$package_script" \
    --os linux \
    --arch x86_64 \
    --version 9.9.9 \
    --binary "$mock_bin" \
    --out-dir "$tmp_dir/out-linux-rpm" \
    --formats rpm >/dev/null

  rpm_pkg="$tmp_dir/out-linux-rpm/mpfm-v9.9.9-desktop-linux-x86_64.rpm"
  test -f "$rpm_pkg"
  if command -v rpm >/dev/null 2>&1; then
    rpm_entries="$(rpm -qpl "$rpm_pkg")"
    grep -Fq "/usr/bin/multi-protocol-file-manager" <<< "$rpm_entries"
    grep -Fq "/usr/bin/mpfm" <<< "$rpm_entries"
    grep -Fq "/usr/share/applications/mpfm.desktop" <<< "$rpm_entries"
    grep -Fq "/usr/share/icons/hicolor/256x256/apps/mpfm.png" <<< "$rpm_entries"
  fi
fi

echo "[test-release-workflow] OK"
