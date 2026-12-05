# Multi-Protocol File Manager (MPFM)

[🇨🇳 中文](README_zh.md) | **🇺🇸 English**

A cross-platform, pure-Rust multi-protocol file manager built on [Apache OpenDAL™](https://opendal.apache.org/) and [GPUI Kit](https://gpui-kit.com/), providing both a native GPU-accelerated desktop application and a standalone CLI (`main_cli`).

![MPFM Desktop UI](image/mpfm_main.png)

## 📋 Features

- 🌐 **Multi-Protocol Support**: Local filesystem (`fs`), S3-compatible object storage (AWS S3 / MinIO / Cloudflare R2 / Aliyun OSS / Tencent COS / Ceph), and FTP / FTPS
- ⚡ **Pure-Rust GPU-Accelerated Desktop UI**: Built directly with [GPUI Kit](https://gpui-kit.com/) (Zed GPUI + GPUI Component) — no Tauri, no WebView, and no Node.js runtime required
- 💽 **Local Drive Mounting (Finder / Explorer / File Manager)**:
  - Mount remote S3 or FTP connections as native local directories or drive letters — zero third-party kernel driver installs required:
    - **macOS**: Pure-Rust async NFSv3 / MOUNTv3 loopback (`~/MPFM/<name>`)
    - **Linux**: Pure-Rust FUSE3 over `/dev/fuse` + `fusermount3`
    - **Windows**: Pure-Rust HTTP/1.1 WebDAV loopback + `net use` drive mapping (full streaming `PUT`, no 64 MiB cap)
  - **Safety-First Defaults**: Read-only (`RO`) by default with on-demand Read-Write (`RW`), OS junk filtering (`.DS_Store`, `._*`, `Thumbs.db`), macOS NFD → NFC normalization, non-empty `rmdir` protection, atomic `If-Match` conflict copies, persistent write-back spool manifest for crash recovery, and safe eject draining active uploads
  - **3-Tier VFS Cache**: L1 metadata & negative cache, L2 chunked LRU disk cache with adaptive sequential read-ahead, and L3 write-back spool with concurrent multipart uploads and live byte-level progress
- 🚀 **High-Throughput Large File Transfers & Non-Blocking Queue**:
  - Concurrent multipart uploads (`8 MiB × 4`), concurrent Range downloads (`4 MiB × 4`) with `.mpfm-dl.meta` resumable checkpoints, and 3-way concurrent folder uploads
  - Non-blocking bottom-right multi-task transfer dock & interactive TitleBar pill — browse directories, switch tabs, and queue multiple transfers concurrently
  - Smooth EWMA instantaneous speed & ETA, cancellation for both uploads and downloads, and one-click **Reveal in Finder / File Manager** for completed downloads
- 🍎 **Native macOS Menu Bar & System Tray Integration**:
  - Full macOS top application menu bar (`MPFM / File / Edit / Connection / View / Window / Help`) & Dock menu with native keyboard shortcuts (`⌘K` Command Palette, `⌘N`, `⌘U`, `⌘R`, `⌘F`, `⌘B`, `⌘,`, `⌘W`, etc.)
  - Status Bar Menu Bar Extra (`gpui-tray`) showing live transfer & mount sync percentages, mounted volume reveal/eject controls, grouped quick connections, active external edit sessions, and close-to-menu-bar support
- 📁 **Complete File Operations**: Multi-tab browsing, breadcrumb & inline path bar, smart pagination, directory search, single/batch (with per-file conflict resolution)/folder upload, OS drag-and-drop upload, single & batch ZIP download, cross-connection drag-and-drop copy, multi-format preview (Text/JSON/Code/Image/Excel/CSV/Word/PDF), external editor sessions with conflict resolution, and in-app updates
- 🔄 **Unified Config & Seamless Legacy Migration**: Desktop app and `main_cli` share `~/.config/mpfm/connections.json` (with `0600` private permissions on Unix); legacy config data from earlier v0.x installs is migrated automatically and non-destructively on first launch

## 🏗️ Project Architecture

### Directory Structure

```text
mpfm/
├── src/                        # 100% Rust source code
│   ├── main.rs                 # GPUI desktop entry point
│   ├── main_cli.rs             # CLI entry point (main_cli)
│   ├── gui/                    # GPUI Kit UI, Menu Bar & Tray
│   │   ├── mod.rs              # App startup, Tokio bridge, window lifecycle & graceful quit
│   │   ├── app_view.rs         # Main layout, TitleBar, Command Palette & non-blocking transfer dock
│   │   ├── menu_bar.rs         # Native macOS app menus, Dock menu & system tray (gpui-tray)
│   │   ├── sidebar.rs          # Connections, groups, S3 bucket switcher, mount badges & import/export
│   │   ├── file_manager.rs     # Multi-tab browser, multi-task transfers, drag-and-drop & edit sessions
│   │   ├── mount_dialog.rs     # Mount options dialog & live Mount Activity Popover
│   │   ├── preview.rs          # Pure-Rust multi-format preview parser
│   │   ├── preview_modal.rs    # File preview modal UI
│   │   ├── settings_dialog.rs  # Language, theme, mount cache, editors & diagnostics settings
│   │   ├── updater_ui.rs       # In-app update check & installer UI
│   │   ├── i18n.rs             # English / Chinese localization
│   │   ├── models.rs           # View state, transfer queue (EWMA/ETA) & data models
│   │   └── actions.rs          # Global GPUI actions
│   ├── mount/                  # Pure-Rust cross-platform local mount engine
│   │   ├── mod.rs              # MountManager, crash recovery & ownership tracking
│   │   ├── types.rs            # Mount status, metrics & active upload progress
│   │   ├── protocol_profile.rs # Per-protocol concurrency & capability profiles
│   │   ├── vfs/                # VFS core, inode table, NFC/noise filter, L2 read cache & L3 write spool
│   │   └── backend/            # NFSv3 loopback (macOS), FUSE3 (Linux), WebDAV loopback (Windows)
│   ├── commands/               # Async service layer shared by GUI & CLI
│   ├── cli/                    # Clap CLI subcommands & runner
│   ├── core/                   # FileManager (multipart/Range), connections, mount config, edit sessions & updater
│   ├── protocols/              # OpenDAL protocol adapters (fs / s3 / ftp)
│   └── utils/                  # Logger, diagnostics & S3 bucket listing
├── scripts/                    # Build, check, package & release shell scripts
└── Cargo.toml                  # Rust crate & feature configuration
```

### Tech Stack

- [GPUI Kit](https://gpui-kit.com/) (`gpui-kit` / `gpui-component`) — Native GPU-accelerated Rust UI framework
- [gpui-tray](https://crates.io/crates/gpui-tray) — Native macOS menu bar & cross-platform system tray integration
- [Apache OpenDAL™](https://opendal.apache.org/) — Unified multi-protocol storage access layer
- [Tokio](https://tokio.rs/) — Async runtime powering transfers and loopback NFS/FUSE/WebDAV servers
- [Clap](https://clap.rs/) — Command-line argument parser

## 🚀 Quick Start

### Prerequisites

- Latest stable Rust toolchain (`rustup update stable`)

### Launch Application

#### Option 1: GPUI Desktop App (Recommended)

```bash
cargo run --bin multi-protocol-file-manager
```

#### Option 2: CLI Mode

```bash
# View help
cargo run --bin main_cli -- --help

# Or build/run CLI without desktop GUI dependencies
cargo run --no-default-features --features cli --bin main_cli -- --help
```

## 💻 Usage Guide

### Desktop Operations

1. **Launch Application**: Run `cargo run --bin multi-protocol-file-manager` (or open the packaged app)
2. **Add Connection**: Click **Add Connection** in the left sidebar (supports `FS`, `S3`, `FTP`)
3. **Browse & Transfer**: Open connections in tabs, drag-and-drop files or folders, monitor concurrent transfers in the bottom-right non-blocking transfer dock, or press `⌘K` for the Command Palette
4. **Mount Locally**: Click the drive icon next to any S3/FTP connection in the sidebar to mount it read-only into Finder / Explorer (toggle Read-Write mode anytime in **Mount Options**)

### Command Line Operations

#### Connection Management

```bash
# Add a local filesystem connection
cargo run --bin main_cli -- connection add -n "Local" -t fs -c '{"root_dir":"/tmp/mpfm"}'

# Add an S3 connection
cargo run --bin main_cli -- connection add -n "MyS3" -t s3 -c '{"bucket":"my-bucket","region":"us-east-1","access_key":"...","secret_key":"..."}'

# List all connections
cargo run --bin main_cli -- connection list

# Show connection details
cargo run --bin main_cli -- connection show <connection-id>

# Remove a connection
cargo run --bin main_cli -- connection remove <connection-id>
```

#### File Operations

```bash
# List files and directories
cargo run --bin main_cli -- ls -c <connection-id> [path]

# Upload a file (auto multipart for large files)
cargo run --bin main_cli -- upload -c <connection-id> <local-path> <remote-path>

# Download a file (auto concurrent Range + resume for large files)
cargo run --bin main_cli -- download -c <connection-id> <remote-path> <local-path>

# Download directly with inline protocol config (no saved connection needed)
cargo run --bin main_cli -- download -t ftp --config '{"host":"ftp.example.com","port":"21","username":"demo","password":"secret"}' /remote/file.tar.gz ./file.tar.gz

# Delete a file or directory (-r for recursive)
cargo run --bin main_cli -- rm -c <connection-id> <path> [-r]

# Create a directory
cargo run --bin main_cli -- mkdir -c <connection-id> <path>

# View file metadata
cargo run --bin main_cli -- stat -c <connection-id> <path>
```

#### Local Mounting via CLI

```bash
# Mount a saved connection locally (read-only by default, Ctrl-C to safely eject)
cargo run --bin main_cli -- mount -c <connection-id>

# Mount in read-write mode at a custom path or sub-prefix
cargo run --bin main_cli -- mount -c <connection-id> --read-write --prefix /datasets -p ~/MPFM/datasets

# List active and saved mounts
cargo run --bin main_cli -- mount list

# Safely eject a mount (use -f to force if busy)
cargo run --bin main_cli -- umount <connection-id-or-mount-path> [-f]
```

## 🔧 Supported Protocols

### Currently Supported

- ✅ **Local Filesystem (`fs`)**: Local disk file operations
- ✅ **S3 Protocol (`s3`)**: AWS S3, MinIO, Cloudflare R2, Aliyun OSS, Tencent COS, Ceph, and other S3-compatible services
- ✅ **FTP / FTPS (`ftp`)**: File Transfer Protocol

### Planned Support

- 🔄 SFTP
- 🔄 WebDAV (as remote storage backend)
- 🔄 Azure Blob Storage
- 🔄 Google Cloud Storage

## 🔨 Build & Release

```bash
# Run format, clippy & workflow checks
bash ./scripts/check.sh

# Run full local release verification, tests & release builds
bash ./scripts/build-release.sh

# Build desktop binary only (add --package to build platform installer)
bash ./scripts/build-desktop.sh --package

# Build standalone CLI only (no desktop dependencies)
bash ./scripts/build-cli.sh
```

Build artifact locations:
- Desktop binary: `target/release/multi-protocol-file-manager` (platform packages via `scripts/package-desktop.sh` / `scripts/package-desktop.ps1`)
- CLI binary: `target/release/main_cli`

### GitHub Release

```bash
# Create & push a versioned release tag
bash ./scripts/release.sh 0.6.1

# Dry run without pushing or tagging
bash ./scripts/release.sh --dry-run 0.6.1
```

Pushing a `v*` tag triggers `.github/workflows/release.yml`:
- Builds macOS (`.dmg`), Linux (`.deb`, `.rpm`, portable `.tar.gz`), and Windows (NSIS `-setup.exe` + portable `.zip`) GPUI desktop packages
- Builds and attaches standalone `main_cli` archives and `SHA256SUMS.txt` to the release

## 🐛 Troubleshooting

### Common Issues

1. **Permission Issues**: Ensure you have read/write permissions for target directories and mount points; default mount points are created under `~/MPFM/`
2. **Connection Failure**: Check network connectivity, endpoint URL, credentials, and firewall/proxy settings
3. **macOS Gatekeeper Warning**: If macOS says `"mpfm" is damaged and can't be opened`, run `sudo xattr -r -d com.apple.quarantine /Applications/mpfm.app`
4. **Busy Volume on Eject**: Close Finder windows or terminal shells inside the mounted folder before safe eject, or use the force eject option if needed

### Logging & Diagnostics

The app automatically writes runtime logs to a local file (and stderr):

| Platform | Log path |
|----------|----------|
| macOS / Linux | `~/.config/mpfm/logs/mpfm.log` |
| Windows | `%APPDATA%\mpfm\logs\mpfm.log` |

Connection configs are stored at `~/.config/mpfm/connections.json` (Windows: `%APPDATA%\mpfm\connections.json`) with owner-only (`0600`) permissions on Unix.

**Export diagnostics (desktop):** Open **Settings** (`⌘,`) → **Diagnostics & Logs** → **Export Diagnostics**. This generates a sanitized report with version info, system details, and recent log lines suitable for GitHub Issues.

**Increase log verbosity:** Set `RUST_LOG=debug` before launching:

```bash
# Desktop development
RUST_LOG=debug cargo run --bin multi-protocol-file-manager

# macOS installed app
RUST_LOG=debug /Applications/mpfm.app/Contents/MacOS/mpfm 2>&1 | tee ~/Desktop/mpfm-debug.log

# CLI
RUST_LOG=debug ./main_cli ls -c <id> / 2>&1 | tee mpfm-debug.log
```

When reporting issues, include OS, app version, steps to reproduce, on-screen error text, and the diagnostics report or log file. **Do not** share access keys or passwords.

### Development Commands

```bash
# Check formatting
cargo fmt --check

# Lint desktop + tests + CLI with warnings denied
cargo clippy --all-targets -- -D warnings
cargo clippy --no-default-features --features cli -- -D warnings

# Run unit tests
cargo test --lib
```

## 📚 Documentation

- [Quick Start Guide](docs/QUICK_START.md) — Get started quickly
- [Development Guide](docs/DEVELOPMENT.md) — Detailed development documentation
- [Adding New Protocols](docs/ADD_NEW_PROTOCOL.md) — How to add new protocol support
- [FTP Testing Guide](tests/FTP_TEST_README.md) — FTP protocol testing instructions

## 🤝 Contributing

Contributions, issue reports, and feature suggestions are welcome!

1. Fork the repository
2. Create a feature branch: `git checkout -b feature/amazing-feature`
3. Commit your changes: `git commit -m 'feat: add some amazing feature'`
4. Push to the branch: `git push origin feature/amazing-feature`
5. Open a Pull Request

## 📄 License

This project is licensed under the MIT License — see the [LICENSE](LICENSE) file for details.

## 🙏 Acknowledgments

- [Apache OpenDAL™](https://opendal.apache.org/) — Unified multi-protocol storage access layer
- [GPUI](https://www.gpui.rs/) & [GPUI Kit](https://gpui-kit.com/) — Native GPU-accelerated Rust UI framework
- [gpui-tray](https://crates.io/crates/gpui-tray) — Native macOS menu bar and system tray integration
- [Rust Community](https://www.rust-lang.org/) — Systems programming ecosystem
