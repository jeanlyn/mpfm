#!/usr/bin/env bash

if [ -z "${BASH_VERSION:-}" ]; then
  exec bash "$0" "$@"
fi

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

usage() {
  cat <<'EOF' >&2
Usage: scripts/package-desktop.sh [options]

Package the compiled GPUI desktop binary into a distributable release artifact:
  - macOS: mpfm.app bundle inside mpfm-v<version>-desktop-macos-<arch>.dmg
  - Linux: mpfm-v<version>-desktop-linux-<arch>.tar.gz

Options:
  --os <macos|linux>       Target OS (default: host OS)
  --arch <aarch64|x86_64>  Target architecture (default: host arch)
  --binary <path>          Path to compiled multi-protocol-file-manager binary
  --version <version>      Release version (default: read from Cargo.toml)
  --out-dir <dir>          Output directory (default: dist)
  --app-only               macOS only: output mpfm.app without building a DMG
EOF
  exit 1
}

normalize_os() {
  case "$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')" in
    darwin|macos|osx) echo "macos" ;;
    linux) echo "linux" ;;
    *)
      echo "[package-desktop] unsupported OS: $1" >&2
      exit 1
      ;;
  esac
}

normalize_arch() {
  case "$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')" in
    arm64|aarch64) echo "aarch64" ;;
    amd64|x86_64|x64) echo "x86_64" ;;
    *)
      echo "[package-desktop] unsupported architecture: $1" >&2
      exit 1
      ;;
  esac
}

TARGET_OS=""
TARGET_ARCH=""
BINARY_PATH=""
VERSION=""
OUT_DIR=""
APP_ONLY=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --os)
      TARGET_OS="${2:-}"
      shift 2
      ;;
    --arch)
      TARGET_ARCH="${2:-}"
      shift 2
      ;;
    --binary)
      BINARY_PATH="${2:-}"
      shift 2
      ;;
    --version)
      VERSION="${2:-}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:-}"
      shift 2
      ;;
    --app-only)
      APP_ONLY=1
      shift
      ;;
    -h|--help)
      usage
      ;;
    *)
      echo "[package-desktop] unknown argument: $1" >&2
      usage
      ;;
  esac
done

if [ -z "$TARGET_OS" ]; then
  TARGET_OS="$(normalize_os "$(uname -s)")"
else
  TARGET_OS="$(normalize_os "$TARGET_OS")"
fi

if [ -z "$TARGET_ARCH" ]; then
  TARGET_ARCH="$(normalize_arch "$(uname -m)")"
else
  TARGET_ARCH="$(normalize_arch "$TARGET_ARCH")"
fi

if [ -z "$VERSION" ]; then
  VERSION="$(bash "$SCRIPT_DIR/release-version.sh")"
fi
VERSION="${VERSION#v}"

if [ -z "$BINARY_PATH" ]; then
  BINARY_PATH="${REPO_ROOT}/target/release/multi-protocol-file-manager"
fi

if [ -z "$OUT_DIR" ]; then
  OUT_DIR="${REPO_ROOT}/dist"
fi

if [ ! -f "$BINARY_PATH" ]; then
  echo "[package-desktop] desktop binary not found: $BINARY_PATH" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

if [ "$TARGET_OS" = "macos" ]; then
  APP_NAME="mpfm.app"
  APP_DIR="${STAGE_DIR}/${APP_NAME}"
  mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"

  cp "$BINARY_PATH" "${APP_DIR}/Contents/MacOS/multi-protocol-file-manager"
  chmod +x "${APP_DIR}/Contents/MacOS/multi-protocol-file-manager"

  if [ -f "${REPO_ROOT}/icons/icon.icns" ]; then
    cp "${REPO_ROOT}/icons/icon.icns" "${APP_DIR}/Contents/Resources/icon.icns"
  fi

  cat > "${APP_DIR}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>MPFM</string>
  <key>CFBundleExecutable</key>
  <string>multi-protocol-file-manager</string>
  <key>CFBundleIconFile</key>
  <string>icon</string>
  <key>CFBundleIdentifier</key>
  <string>com.mpfm.app</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>mpfm</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.utilities</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
</dict>
</plist>
EOF

  if command -v codesign >/dev/null 2>&1; then
    echo "[package-desktop] ad-hoc signing ${APP_NAME}"
    codesign --force --deep --sign - "$APP_DIR"
  fi

  if [ "$APP_ONLY" -eq 1 ]; then
    rm -rf "${OUT_DIR:?}/${APP_NAME}"
    cp -R "$APP_DIR" "${OUT_DIR}/${APP_NAME}"
    echo "[package-desktop] created ${OUT_DIR}/${APP_NAME}"
    exit 0
  fi

  if ! command -v hdiutil >/dev/null 2>&1; then
    echo "[package-desktop] hdiutil is required to build macOS DMG packages" >&2
    exit 1
  fi

  DMG_STAGE="${STAGE_DIR}/dmg"
  mkdir -p "$DMG_STAGE"
  cp -R "$APP_DIR" "${DMG_STAGE}/${APP_NAME}"
  ln -s /Applications "${DMG_STAGE}/Applications"

  DMG_PATH="${OUT_DIR}/mpfm-v${VERSION}-desktop-macos-${TARGET_ARCH}.dmg"
  rm -f "$DMG_PATH"
  echo "[package-desktop] creating ${DMG_PATH}"
  hdiutil create \
    -volname "mpfm ${VERSION}" \
    -srcfolder "$DMG_STAGE" \
    -ov \
    -format UDZO \
    "$DMG_PATH" >/dev/null

  echo "[package-desktop] created ${DMG_PATH}"
  exit 0
fi

if [ "$TARGET_OS" = "linux" ]; then
  BUNDLE_DIR_NAME="mpfm-v${VERSION}-desktop-linux-${TARGET_ARCH}"
  BUNDLE_DIR="${STAGE_DIR}/${BUNDLE_DIR_NAME}"
  mkdir -p "$BUNDLE_DIR"

  cp "$BINARY_PATH" "${BUNDLE_DIR}/multi-protocol-file-manager"
  chmod +x "${BUNDLE_DIR}/multi-protocol-file-manager"

  if [ -f "${REPO_ROOT}/icons/icon.png" ]; then
    cp "${REPO_ROOT}/icons/icon.png" "${BUNDLE_DIR}/icon.png"
  fi
  if [ -f "${REPO_ROOT}/LICENSE" ]; then
    cp "${REPO_ROOT}/LICENSE" "${BUNDLE_DIR}/LICENSE"
  fi
  if [ -f "${REPO_ROOT}/README.md" ]; then
    cp "${REPO_ROOT}/README.md" "${BUNDLE_DIR}/README.md"
  fi

  cat > "${BUNDLE_DIR}/mpfm.desktop" <<EOF
[Desktop Entry]
Name=MPFM
Comment=Multi-Protocol File Manager built on OpenDAL and GPUI
Exec=multi-protocol-file-manager
Icon=mpfm
Terminal=false
Type=Application
Categories=Utility;FileManager;
EOF

  ARCHIVE_PATH="${OUT_DIR}/${BUNDLE_DIR_NAME}.tar.gz"
  tar -C "$STAGE_DIR" -czf "$ARCHIVE_PATH" "$BUNDLE_DIR_NAME"
  echo "[package-desktop] created ${ARCHIVE_PATH}"
  exit 0
fi
