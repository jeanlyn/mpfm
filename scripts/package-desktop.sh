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

Package the compiled GPUI desktop binary into distributable release artifacts:
  - macOS: mpfm.app bundle inside mpfm-v<version>-desktop-macos-<arch>.dmg
  - Linux: mpfm-v<version>-desktop-linux-<arch>.tar.gz (and optionally .deb / .rpm)

Options:
  --os <macos|linux>        Target OS (default: host OS)
  --arch <aarch64|x86_64>   Target architecture (default: host arch)
  --binary <path>           Path to compiled multi-protocol-file-manager binary
  --version <version>       Release version (default: read from Cargo.toml)
  --out-dir <dir>           Output directory (default: dist)
  --formats <list>          Linux only: comma-separated formats from tar.gz,deb,rpm (default: tar.gz)
  --app-only                macOS only: output mpfm.app without building a DMG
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

write_linux_desktop_entry() {
  local dest="$1"
  local exec_path="$2"
  cat > "$dest" <<EOF
[Desktop Entry]
Version=1.0
Name=MPFM
GenericName=Multi-Protocol File Manager
Comment=Multi-Protocol File Manager built on OpenDAL and GPUI
Comment[zh_CN]=基于 OpenDAL 与 GPUI 的多协议文件管理器
Exec=${exec_path}
Icon=mpfm
Terminal=false
Type=Application
Categories=Utility;FileManager;Network;
StartupNotify=true
StartupWMClass=multi-protocol-file-manager
EOF
}

install_linux_icons() {
  local share_root="$1"
  local iconset="${REPO_ROOT}/icons/icon.iconset"
  local fallback_icon="${REPO_ROOT}/icons/icon.png"

  install_icon_size() {
    local size="$1"
    local src="$2"
    if [ -f "$src" ]; then
      mkdir -p "${share_root}/icons/hicolor/${size}/apps"
      cp "$src" "${share_root}/icons/hicolor/${size}/apps/mpfm.png"
      chmod 0644 "${share_root}/icons/hicolor/${size}/apps/mpfm.png"
    fi
  }

  install_icon_size "16x16" "${iconset}/icon_16x16.png"
  install_icon_size "32x32" "${iconset}/icon_32x32.png"
  install_icon_size "64x64" "${iconset}/icon_32x32@2x.png"
  install_icon_size "128x128" "${iconset}/icon_128x128.png"
  install_icon_size "256x256" "${iconset}/icon_256x256.png"
  install_icon_size "512x512" "${iconset}/icon_512x512.png"

  mkdir -p "${share_root}/pixmaps"
  if [ -f "${iconset}/icon_256x256.png" ]; then
    cp "${iconset}/icon_256x256.png" "${share_root}/pixmaps/mpfm.png"
    chmod 0644 "${share_root}/pixmaps/mpfm.png"
  elif [ -f "$fallback_icon" ]; then
    cp "$fallback_icon" "${share_root}/pixmaps/mpfm.png"
    chmod 0644 "${share_root}/pixmaps/mpfm.png"
  fi
}

build_linux_deb() {
  local bundle_name="$1"
  local deb_arch
  case "$TARGET_ARCH" in
    x86_64) deb_arch="amd64" ;;
    aarch64) deb_arch="arm64" ;;
    *)
      echo "[package-desktop] unsupported deb arch: $TARGET_ARCH" >&2
      exit 1
      ;;
  esac

  if ! command -v dpkg-deb >/dev/null 2>&1; then
    echo "[package-desktop] dpkg-deb is required to build .deb packages" >&2
    exit 1
  fi

  local deb_version="${VERSION/-/\~}"
  local deb_root="${STAGE_DIR}/deb-root"
  mkdir -p \
    "${deb_root}/DEBIAN" \
    "${deb_root}/usr/bin" \
    "${deb_root}/usr/share/applications" \
    "${deb_root}/usr/share/doc/mpfm"

  cp "$BINARY_PATH" "${deb_root}/usr/bin/multi-protocol-file-manager"
  chmod 0755 "${deb_root}/usr/bin/multi-protocol-file-manager"
  ln -s "multi-protocol-file-manager" "${deb_root}/usr/bin/mpfm"

  write_linux_desktop_entry \
    "${deb_root}/usr/share/applications/mpfm.desktop" \
    "/usr/bin/multi-protocol-file-manager %U"
  chmod 0644 "${deb_root}/usr/share/applications/mpfm.desktop"

  install_linux_icons "${deb_root}/usr/share"

  if [ -f "${REPO_ROOT}/LICENSE" ]; then
    cp "${REPO_ROOT}/LICENSE" "${deb_root}/usr/share/doc/mpfm/LICENSE"
    chmod 0644 "${deb_root}/usr/share/doc/mpfm/LICENSE"
  fi
  if [ -f "${REPO_ROOT}/README.md" ]; then
    cp "${REPO_ROOT}/README.md" "${deb_root}/usr/share/doc/mpfm/README.md"
    chmod 0644 "${deb_root}/usr/share/doc/mpfm/README.md"
  fi

  local installed_size_kb
  installed_size_kb="$(du -sk "${deb_root}/usr" | awk '{print $1}')"

  cat > "${deb_root}/DEBIAN/control" <<EOF
Package: mpfm
Version: ${deb_version}
Section: utils
Priority: optional
Architecture: ${deb_arch}
Installed-Size: ${installed_size_kb}
Maintainer: MultiProtocolFileManager <info@example.com>
Homepage: https://github.com/jeanlyn/mpfm
Depends: libc6, libfontconfig1, libfreetype6, libxkbcommon0, libxkbcommon-x11-0, libxcb1, libx11-6
Recommends: libvulkan1, libwayland-client0
Description: Multi-Protocol File Manager built on OpenDAL and GPUI
 MPFM is a native GPU-accelerated desktop file manager supporting S3,
 FTP/FTPS, and local filesystems with inline preview, external editing,
 and cross-connection transfers.
EOF

  cat > "${deb_root}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
EOF
  chmod 0755 "${deb_root}/DEBIAN/postinst"

  cp "${deb_root}/DEBIAN/postinst" "${deb_root}/DEBIAN/postrm"
  chmod 0755 "${deb_root}/DEBIAN/postrm"

  local deb_path="${OUT_DIR}/${bundle_name}.deb"
  rm -f "$deb_path"
  dpkg-deb --root-owner-group --build "$deb_root" "$deb_path" >/dev/null
  echo "[package-desktop] created ${deb_path}"
}

build_linux_rpm() {
  local bundle_name="$1"
  local rpm_arch="$TARGET_ARCH"

  if ! command -v rpmbuild >/dev/null 2>&1; then
    echo "[package-desktop] rpmbuild is required to build .rpm packages" >&2
    exit 1
  fi

  local rpm_version="${VERSION%%-*}"
  local rpm_release="1"
  if [[ "$VERSION" == *-* ]]; then
    local pre="${VERSION#*-}"
    rpm_release="0.${pre//-/.}"
  fi

  local rpm_topdir="${STAGE_DIR}/rpmbuild"
  local payload_root="${STAGE_DIR}/rpm-payload"
  mkdir -p \
    "${rpm_topdir}/BUILD" \
    "${rpm_topdir}/RPMS" \
    "${rpm_topdir}/SOURCES" \
    "${rpm_topdir}/SPECS" \
    "${rpm_topdir}/SRPMS" \
    "${payload_root}/usr/bin" \
    "${payload_root}/usr/share/applications" \
    "${payload_root}/usr/share/doc/mpfm"

  cp "$BINARY_PATH" "${payload_root}/usr/bin/multi-protocol-file-manager"
  chmod 0755 "${payload_root}/usr/bin/multi-protocol-file-manager"
  ln -s "multi-protocol-file-manager" "${payload_root}/usr/bin/mpfm"

  write_linux_desktop_entry \
    "${payload_root}/usr/share/applications/mpfm.desktop" \
    "/usr/bin/multi-protocol-file-manager %U"
  chmod 0644 "${payload_root}/usr/share/applications/mpfm.desktop"

  install_linux_icons "${payload_root}/usr/share"

  if [ -f "${REPO_ROOT}/LICENSE" ]; then
    cp "${REPO_ROOT}/LICENSE" "${payload_root}/usr/share/doc/mpfm/LICENSE"
    chmod 0644 "${payload_root}/usr/share/doc/mpfm/LICENSE"
  fi
  if [ -f "${REPO_ROOT}/README.md" ]; then
    cp "${REPO_ROOT}/README.md" "${payload_root}/usr/share/doc/mpfm/README.md"
    chmod 0644 "${payload_root}/usr/share/doc/mpfm/README.md"
  fi

  local spec_path="${rpm_topdir}/SPECS/mpfm.spec"
  cat > "$spec_path" <<EOF
%global debug_package %{nil}
%global _build_id_links none
%global __strip /bin/true

Name:           mpfm
Version:        ${rpm_version}
Release:        ${rpm_release}
Summary:        Multi-Protocol File Manager built on OpenDAL and GPUI
License:        MIT
URL:            https://github.com/jeanlyn/mpfm
AutoReqProv:    no
Requires:       /bin/sh

%description
MPFM is a native GPU-accelerated desktop file manager supporting S3,
FTP/FTPS, and local filesystems with inline preview, external editing,
and cross-connection transfers.

%install
rm -rf %{buildroot}
mkdir -p %{buildroot}
cp -a "${payload_root}/." %{buildroot}/

%post
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || :
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || :
fi

%postun
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || :
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || :
fi

%files
%defattr(-,root,root,-)
/usr/bin/multi-protocol-file-manager
/usr/bin/mpfm
/usr/share/applications/mpfm.desktop
/usr/share/icons/hicolor/*/apps/mpfm.png
/usr/share/pixmaps/mpfm.png
/usr/share/doc/mpfm/*
EOF

  rpmbuild \
    --target "$rpm_arch" \
    --define "_topdir ${rpm_topdir}" \
    -bb "$spec_path" >/dev/null

  local built_rpm
  built_rpm="$(find "${rpm_topdir}/RPMS" -type f -name '*.rpm' | head -n 1)"
  if [ -z "$built_rpm" ] || [ ! -f "$built_rpm" ]; then
    echo "[package-desktop] rpmbuild did not produce an .rpm file" >&2
    exit 1
  fi

  local rpm_path="${OUT_DIR}/${bundle_name}.rpm"
  rm -f "$rpm_path"
  cp "$built_rpm" "$rpm_path"
  echo "[package-desktop] created ${rpm_path}"
}

TARGET_OS=""
TARGET_ARCH=""
BINARY_PATH=""
VERSION=""
OUT_DIR=""
LINUX_FORMATS="tar.gz"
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
    --formats)
      LINUX_FORMATS="${2:-}"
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
  IFS=',' read -r -a REQUESTED_FORMATS <<< "$LINUX_FORMATS"

  for raw_fmt in "${REQUESTED_FORMATS[@]}"; do
    fmt="$(printf '%s' "$raw_fmt" | tr -d '[:space:]' | tr '[:upper:]' '[:lower:]')"
    case "$fmt" in
      tar.gz|tgz)
        BUNDLE_DIR="${STAGE_DIR}/${BUNDLE_DIR_NAME}"
        rm -rf "$BUNDLE_DIR"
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

        write_linux_desktop_entry \
          "${BUNDLE_DIR}/mpfm.desktop" \
          "multi-protocol-file-manager %U"

        ARCHIVE_PATH="${OUT_DIR}/${BUNDLE_DIR_NAME}.tar.gz"
        tar -C "$STAGE_DIR" -czf "$ARCHIVE_PATH" "$BUNDLE_DIR_NAME"
        echo "[package-desktop] created ${ARCHIVE_PATH}"
        ;;
      deb)
        build_linux_deb "$BUNDLE_DIR_NAME"
        ;;
      rpm)
        build_linux_rpm "$BUNDLE_DIR_NAME"
        ;;
      "")
        ;;
      *)
        echo "[package-desktop] unsupported Linux package format: $raw_fmt (expected tar.gz, deb, rpm)" >&2
        exit 1
        ;;
    esac
  done
  exit 0
fi
