# Multi-Protocol File Manager (MPFM)

[🇨🇳 中文](README_zh.md) | **🇺🇸 English**

A cross-platform multi-protocol file manager based on [Apache OpenDAL™](https://opendal.apache.org/), providing both command-line interface and graphical interface.

![MPFM Desktop UI](image/mpfm_main.png)

## 📋 Features

- 🌐 **Multi-Protocol Support**: Local filesystem (FS), S3-compatible storage (AWS S3 / MinIO / R2 / OSS), and FTP / FTPS
- ⚡ **Native GPU-Accelerated UI**: Built in pure Rust with [GPUI Kit](https://gpui-kit.com/) (Zed GPUI + GPUI Component) — no WebView or Node.js runtime required
- 🍎 **Native macOS Menu Bar Integration**:
  - Full macOS top application menu bar (`MPFM / File / Edit / Connection / View / Window / Help`) & Dock menu with native keyboard shortcuts
  - macOS Status Bar Menu Bar Extra (`gpui-tray`) with live transfer progress & cancel, grouped quick connections, active external edit session controls, and close-to-menu-bar support
- 🔄 **Seamless Data Migration**: Automatically and non-destructively migrates legacy Tauri (`com.mpfm.app`) directory groups, editor settings/registry, and active edit sessions into the unified `mpfm` config/data directory while continuing to share `connections.json` with `main_cli`
- 📁 **Complete File Operations**: Multi-tab browsing, breadcrumb & inline path bar, smart pagination, directory search, single/batch (with per-file conflict resolution)/folder upload, OS drag-and-drop upload, single & batch ZIP download, cross-connection drag-and-drop copy, multi-format preview (Text/JSON/Code/Image/Excel/CSV/Word/PDF), and external editor sessions with conflict resolution
- 🖥️ **Dual Interface**: Native GPUI desktop app + `main_cli` command-line tool

## 🏗️ Project Architecture

### Overall Structure

```
mpfm/
├── 📁 src/                     # Pure Rust source code
│   ├── main.rs                 # GPUI desktop entry point
│   ├── main_cli.rs             # CLI entry point
│   ├── 📁 gui/                 # GPUI Kit UI & macOS Menu Bar
│   ├── 📁 commands/            # Decoupled async service layer
│   ├── 📁 cli/                 # CLI commands & app
│   ├── 📁 core/                # FileManager, connections, edit sessions, data migration (paths.rs)
│   ├── 📁 protocols/           # OpenDAL protocol adapters (fs / s3 / ftp)
│   └── 📁 utils/               # Logger, diagnostics, S3 bucket listing
└── Cargo.toml                  # Rust project configuration
```

### Tech Stack

- [GPUI Kit](https://gpui-kit.com/) (`gpui-kit` / `gpui-component`) - Native GPU-accelerated Rust UI framework
- [gpui-tray](https://crates.io/crates/gpui-tray) - Native macOS menu bar & system tray integration
- [Apache OpenDAL™](https://opendal.apache.org/) - Unified storage access layer
- [Tokio](https://tokio.rs/) - Async runtime
- [Clap](https://clap.rs/) - CLI argument parser

## 🚀 Quick Start

### Prerequisites

- Latest stable Rust toolchain (`rustup update stable`)

### Launch Application

#### Method 1: GPUI Desktop Mode (Recommended)

```bash
cargo run --bin multi-protocol-file-manager
```

#### Method 2: CLI Mode

```bash
cargo run --bin main_cli -- --help
```

This will:
1. Automatically start the frontend development server (React + Vite)
2. Compile and run the Rust backend
3. Open the desktop application window

#### Method 2: CLI Mode

Use command-line tool only:

```bash
# View help
cargo run --bin main_cli -- --help

# View available commands
cargo run --bin main_cli
```

#### Method 3: Frontend Demo Mode

Launch frontend interface only (demo mode with mock data):

```bash
cd ui
pnpm dev
```

Then visit `http://localhost:1420` in your browser

## 💻 Usage Guide

### GUI Operations

1. **Launch Application**: Run `npm run tauri:dev`
2. **Add Connection**: Click "Add Connection" in the left panel
3. **Select Connection**: Choose the storage you want to use from the connection list
4. **File Operations**: Perform file operations in the right file manager

### Command Line Operations

#### Connection Management

```bash
# Add local filesystem connection
cargo run --bin main_cli -- connection add

# Add S3 connection
cargo run --bin main_cli -- connection add

# List all connections
cargo run --bin main_cli -- connection list

# Remove connection
cargo run --bin main_cli -- connection remove <connection-id>
```

#### File Operations

```bash
# List files and directories
cargo run --bin main_cli -- ls --connection <connection-id> [path]

# Upload file
cargo run --bin main_cli -- upload --connection <connection-id> <local-path> <remote-path>

# Download file
cargo run --bin main_cli -- download --connection <connection-id> <remote-path> <local-path>

# Delete file or directory
cargo run --bin main_cli -- rm --connection <connection-id> <path>

# Create directory
cargo run --bin main_cli -- mkdir --connection <connection-id> <path>

# View file information
cargo run --bin main_cli -- stat --connection <connection-id> <path>
```

## 🔧 Supported Protocols

### Currently Supported

- ✅ **Local Filesystem (fs)**: Local disk file operations
- ✅ **S3 Protocol**: AWS S3, MinIO, Ceph, and other S3-compatible storage
- ✅ **FTP Protocal**: File Transfer Protocol

### Planned Support

- 🔄 SFTP
- 🔄 WebDAV
- 🔄 Azure Blob Storage
- 🔄 Google Cloud Storage
- 🔄 Alibaba Cloud OSS
- 🔄 Tencent Cloud COS

## 🔨 Build Release

```bash
# Install root/ui dependencies
pnpm run bootstrap

# Run the shared release checks locally
pnpm run build:release

# One-command release
pnpm run release -- 0.2.4

# Build the desktop bundle only
pnpm run build:desktop

# Build the CLI only
pnpm run build:cli
```

Build artifacts location:
- Tauri application: `target/release/bundle/`
- CLI tool: `target/release/main_cli`

## 🚀 GitHub Release

```bash
# One command release
pnpm run release -- 0.2.4
```

Optional dry run:

```bash
pnpm run release -- --dry-run 0.2.4
```

What happens after pushing `v*` tags:
- `release.yml` builds macOS (`.dmg`), Linux (`.deb`, `.rpm`, and portable `.tar.gz`), and Windows (NSIS installer `-setup.exe` + portable `.zip`) desktop packages
- `release.yml` also attaches the `main_cli` archives and `SHA256SUMS.txt` to the same draft release

## 🐛 Troubleshooting

### Common Issues

1. **Port Conflict**: If you encounter port conflicts, modify the port number in `ui/vite.config.ts`
2. **Permission Issues**: Ensure you have read/write permissions for target directories
3. **Connection Failure**: Check network connectivity and storage service configuration
4. **macOS Installation Failure**: If installation shows "mpfm is damaged and can't be opened", run `sudo xattr -r -d com.apple.quarantine /Applications/mpfm.app` to resolve

### Logging & Diagnostics

The app automatically writes runtime logs to a local file (and stderr):

| Platform | Log path |
|----------|----------|
| macOS / Linux | `~/.config/mpfm/logs/mpfm.log` |
| Windows | `%APPDATA%\mpfm\logs\mpfm.log` |

Connection configs are stored at `~/.config/mpfm/connections.json` (Windows: `%APPDATA%\mpfm\`).

**Export diagnostics (desktop):** Click the settings button (bottom-left) → **Diagnostics & Logs** → **Export Diagnostics**. This saves version info, system details, and the last 500 log lines to a text file you can attach to a GitHub Issue.

**Increase log verbosity:** Set `RUST_LOG=debug` before starting the app.

```bash
# Development
RUST_LOG=debug pnpm run tauri:dev

# macOS installed app
RUST_LOG=debug /Applications/mpfm.app/Contents/MacOS/mpfm 2>&1 | tee ~/Desktop/mpfm-debug.log

# CLI
RUST_LOG=debug ./main_cli ls --connection <id> --path / 2>&1 | tee mpfm-debug.log
```

When reporting issues, include OS, app version, steps to reproduce, on-screen error text, and the diagnostics report or log file. **Do not** share access keys or passwords from configs or logs.

### Development Debugging

```bash
# Enable debug logging (CLI)
RUST_LOG=debug cargo run --bin main_cli

# Enable debug logging (desktop dev)
RUST_LOG=debug pnpm run tauri:dev

# Check code issues
cargo clippy

# Run tests
cargo test
```

## 📚 Documentation

- [Quick Start Guide](docs/QUICK_START.md) - Get started quickly
- [Development Guide](docs/DEVELOPMENT.md) - Detailed development documentation
- [Adding New Protocols](docs/ADD_NEW_PROTOCOL.md) - How to add new protocol support
- [FTP Testing Guide](tests/FTP_TEST_README.md) - FTP protocol testing instructions

## 🤝 Contributing

Welcome to contribute code, report issues, or suggest improvements!

1. Fork the project
2. Create a feature branch: `git checkout -b feature/amazing-feature`
3. Commit your changes: `git commit -m 'Add some amazing feature'`
4. Push to the branch: `git push origin feature/amazing-feature`
5. Submit a Pull Request

Please read our [Development Guide](docs/DEVELOPMENT.md) for coding standards and contribution guidelines.

## 📄 License

This project is licensed under the MIT License - see the [LICENSE](LICENSE) file for details.

## 🙏 Acknowledgments

- [Apache OpenDAL™](https://opendal.apache.org/) - Providing unified storage access interface
- [Tauri](https://tauri.app/) - Modern desktop application development framework
- [Rust Community](https://www.rust-lang.org/) - Excellent systems programming language ecosystem
