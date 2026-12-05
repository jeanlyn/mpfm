# 多协议文件管理器 (MPFM)

**🇨🇳 中文** | [🇺🇸 English](README.md)

基于 [Apache OpenDAL™](https://opendal.apache.org/) 与 [GPUI Kit](https://gpui-kit.com/) 全栈纯 Rust 构建的跨平台多协议文件管理器，提供原生 GPU 加速桌面端和独立命令行工具（`main_cli`）两种使用方式。

![MPFM 桌面端界面](image/mpfm_main_zh.png)

## 📋 功能特点

- 🌐 **多协议支持**：支持本地文件系统（`fs`）、S3 兼容对象存储（AWS S3 / MinIO / Cloudflare R2 / 阿里云 OSS / 腾讯云 COS / Ceph 等）及 FTP / FTPS
- ⚡ **全栈纯 Rust 原生 GPU 渲染**：基于 [GPUI Kit](https://gpui-kit.com/)（Zed GPUI + GPUI Component）直接渲染，彻底移除 Tauri、WebView 与 Node.js 运行时依赖
- 💽 **本地卷挂载（直接在 Finder / 资源管理器中使用远端文件）**：
  - 全自研纯 Rust 跨平台挂载后端，无需安装 macFUSE / WinFsp 等第三方内核驱动：
    - **macOS**：纯 Rust 异步 NFSv3 / MOUNTv3 Loopback（默认挂载至 `~/MPFM/<名称>`）
    - **Linux**：纯 Rust FUSE3（`/dev/fuse` + `fusermount3`）
    - **Windows**：纯 Rust HTTP/1.1 WebDAV Loopback + `net use` 盘符映射（全流式 `PUT`，无 64 MiB 上限）
  - **数据安全优先**：默认**只读（RO）**挂载，按需开启**读写（RW）**；自动过滤系统垃圾文件（`.DS_Store`、`._*`、`Thumbs.db`）、macOS NFD → NFC 文件名规范化、拒绝非空目录 `rmdir`、支持 `If-Match` 原子乐观锁与 `.conflict-*` 冲突副本保护、持久化写回清单（`spool-manifest.json`）防止异常退出丢数据、安全弹出前自动排空全部活跃上传
  - **三级 VFS 缓存架构**：L1 元数据与负缓存、L2 分块磁盘 LRU 缓存（带自适应顺序预读）、L3 异步写回暂存队列（大文件 `8 MiB × 4` 并发分片回写与字节级进度上报）
- 🚀 **大文件高吞吐传输与非阻塞多任务队列**：
  - 直传支持 `8 MiB × 4` 并发分片上传、`4 MiB × 4` 并发 Range 下载与 `.mpfm-dl.meta` 断点续传、文件夹 3 路并发上传
  - 右下角**非阻塞多任务传输队列** + 顶部栏交互式状态胶囊：传输大文件期间可自由切换标签页、浏览目录与并行发起新任务
  - 支持 EWMA 平滑瞬时速率与剩余时间（ETA）、上传/下载双向随时取消、下载完成后一键「在 Finder / 文件管理器中显示」
- 🍎 **macOS 原生菜单栏与系统托盘集成**：
  - 完整 macOS 顶部应用菜单栏（MPFM / 文件 / 编辑 / 连接 / 视图 / 窗口 / 帮助）、Dock 菜单与快捷键（`⌘K` 命令面板、`⌘N` / `⌘U` / `⌘R` / `⌘F` / `⌘B` / `⌘,` / `⌘W` 等）
  - 右上角状态栏图标（`gpui-tray`）：实时显示传输与挂载同步百分比、已挂载卷快捷打开/安全弹出、按分组快速唤起连接、活跃外部编辑会话控制、关闭窗口驻留菜单栏
- 📁 **完整文件管理能力**：多标签页、面包屑与路径编辑、智能分页、目录搜索、单文件/批量（含逐项冲突处理）/文件夹上传、系统拖拽上传、单文件/ZIP 批量下载、跨连接拖拽复制、多格式预览（文本/JSON/代码/图片缩放旋转/Excel/CSV/Word/PDF）、外部编辑器会话与冲突解决、内置版本检查更新
- 🔄 **配置共享与旧版无损迁移**：桌面端与 `main_cli` 共用 `~/.config/mpfm/connections.json`（Unix 下自动设为 `0600` 仅当前用户可读）；首次启动会自动无损兼容迁移早期版本的旧配置数据

## 🏗️ 项目架构

### 整体结构

```text
mpfm/
├── src/                        # 全栈纯 Rust 源码
│   ├── main.rs                 # GPUI 桌面应用入口
│   ├── main_cli.rs             # 命令行工具入口 (main_cli)
│   ├── gui/                    # GPUI Kit 桌面界面、菜单栏与托盘
│   │   ├── mod.rs              # 应用启动、Tokio 桥接、窗口生命周期与优雅退出
│   │   ├── app_view.rs         # 主窗口布局、TitleBar、命令面板与非阻塞传输队列
│   │   ├── menu_bar.rs         # macOS 原生应用菜单栏、Dock 菜单与系统托盘 (gpui-tray)
│   │   ├── sidebar.rs          # 连接管理、分组拖拽、S3 桶切换、挂载状态与导入导出
│   │   ├── file_manager.rs     # 多标签文件浏览器、多任务传输、拖拽与外部编辑会话
│   │   ├── mount_dialog.rs     # 挂载选项弹窗与实时挂载活动面板
│   │   ├── preview.rs          # 纯 Rust 多格式预览解析引擎
│   │   ├── preview_modal.rs    # 文件预览弹窗 UI
│   │   ├── settings_dialog.rs  # 语言、外观主题、挂载缓存、编辑器与诊断设置
│   │   ├── updater_ui.rs       # 内置检查更新与升级 UI
│   │   ├── i18n.rs             # 中英文双语本地化
│   │   ├── models.rs           # 视图状态、传输队列（EWMA/ETA）与数据模型
│   │   └── actions.rs          # 全局 GPUI Actions
│   ├── mount/                  # 纯 Rust 跨平台本地挂载引擎
│   │   ├── mod.rs              # MountManager 生命周期管理、崩溃恢复与归属校验
│   │   ├── types.rs            # 挂载状态、指标与活跃分片上传进度
│   │   ├── protocol_profile.rs # 各协议并发度与能力配置
│   │   ├── vfs/                # VFS 核心、Inode 表、NFC/垃圾文件过滤、L2 读缓存与 L3 写回队列
│   │   └── backend/            # NFSv3 Loopback (macOS)、FUSE3 (Linux)、WebDAV Loopback (Windows)
│   ├── commands/               # 桌面端与 CLI 共享的异步业务服务层
│   ├── cli/                    # Clap 命令行子命令定义与执行器
│   ├── core/                   # FileManager（分片/Range）、连接配置、挂载配置、编辑会话与更新器
│   ├── protocols/              # OpenDAL 协议适配器 (fs / s3 / ftp)
│   └── utils/                  # 日志、诊断报告与 S3 桶列表
├── scripts/                    # 构建、检查、打包与发版脚本
└── Cargo.toml                  # Rust 项目与 Feature 配置
```

### 技术栈

- [GPUI Kit](https://gpui-kit.com/)（`gpui-kit` / `gpui-component`）— 原生 GPU 加速桌面 UI 框架与组件库
- [gpui-tray](https://crates.io/crates/gpui-tray) — 原生 macOS 状态栏与跨平台系统托盘集成
- [Apache OpenDAL™](https://opendal.apache.org/) — 统一多协议存储访问层
- [Tokio](https://tokio.rs/) — 异步运行时，驱动并发传输及本地 NFS/FUSE/WebDAV 服务
- [Clap](https://clap.rs/) — 命令行参数解析

## 🚀 快速开始

### 环境要求

- 最新版 Rust stable 工具链（建议通过 `rustup update stable` 保持最新）

### 启动应用

#### 方式 1：GPUI 桌面端（推荐）

```bash
cargo run --bin multi-protocol-file-manager
```

#### 方式 2：命令行模式

```bash
# 查看全部命令帮助
cargo run --bin main_cli -- --help

# 或仅编译/运行无桌面依赖的纯 CLI 版本
cargo run --no-default-features --features cli --bin main_cli -- --help
```

## 💻 使用指南

### 桌面端操作

1. **启动应用**：运行 `cargo run --bin multi-protocol-file-manager`（或直接打开打包安装的应用）
2. **添加连接**：在左侧栏点击「添加连接」，支持 `FS`、`S3`、`FTP` 协议
3. **浏览与传输**：多标签页浏览远端文件，支持拖拽上传与单/批量下载，在右下角非阻塞队列中查看速率/ETA、取消任务或一键在 Finder 中定位；随时按 `⌘K` 打开快捷命令面板
4. **本地挂载**：在左侧连接列表点击连接旁的硬盘图标即可一键以**只读模式**挂载到本地并在 Finder / 资源管理器中打开；如需写入可在「挂载选项」中按需开启读写模式

### 命令行操作

#### 连接管理

```bash
# 添加本地文件系统连接
cargo run --bin main_cli -- connection add -n "本地目录" -t fs -c '{"root_dir":"/tmp/mpfm"}'

# 添加 S3 连接
cargo run --bin main_cli -- connection add -n "MyS3" -t s3 -c '{"bucket":"my-bucket","region":"us-east-1","access_key":"...","secret_key":"..."}'

# 列出所有连接
cargo run --bin main_cli -- connection list

# 查看连接详情
cargo run --bin main_cli -- connection show <connection-id>

# 删除连接
cargo run --bin main_cli -- connection remove <connection-id>
```

#### 文件操作

```bash
# 列出文件和目录
cargo run --bin main_cli -- ls -c <connection-id> [path]

# 上传文件（大文件自动启用并发分片）
cargo run --bin main_cli -- upload -c <connection-id> <local-path> <remote-path>

# 下载文件（大文件自动启用并发 Range 与断点续传）
cargo run --bin main_cli -- download -c <connection-id> <remote-path> <local-path>

# 使用内联协议配置直接下载（无需预先保存连接）
cargo run --bin main_cli -- download -t ftp --config '{"host":"ftp.example.com","port":"21","username":"demo","password":"secret"}' /remote/file.tar.gz ./file.tar.gz

# 删除文件或目录（加 -r 递归删除目录）
cargo run --bin main_cli -- rm -c <connection-id> <path> [-r]

# 创建目录
cargo run --bin main_cli -- mkdir -c <connection-id> <path>

# 查看文件元信息
cargo run --bin main_cli -- stat -c <connection-id> <path>
```

#### 本地挂载命令

```bash
# 将连接挂载到本地（默认只读，按 Ctrl-C 安全弹出）
cargo run --bin main_cli -- mount -c <connection-id>

# 开启读写模式并指定远端子前缀与自定义本地挂载路径
cargo run --bin main_cli -- mount -c <connection-id> --read-write --prefix /datasets -p ~/MPFM/datasets

# 查看当前活跃与已保存的挂载
cargo run --bin main_cli -- mount list

# 安全弹出挂载点（被占用时可加 -f 强制弹出）
cargo run --bin main_cli -- umount <connection-id-or-mount-path> [-f]
```

## 🔧 支持的协议

### 当前支持

- ✅ **本地文件系统 (`fs`)**：本地磁盘文件操作
- ✅ **S3 协议 (`s3`)**：AWS S3、MinIO、Cloudflare R2、阿里云 OSS、腾讯云 COS、Ceph 等 S3 兼容对象存储
- ✅ **FTP / FTPS (`ftp`)**：标准文件传输协议

### 计划支持

- 🔄 SFTP
- 🔄 WebDAV（作为远端存储源）
- 🔄 Azure Blob Storage
- 🔄 Google Cloud Storage

## 🔨 构建与发版

```bash
# 运行格式、Clippy 与工作流检查
bash ./scripts/check.sh

# 本地运行完整发布前检查、单测与 Release 构建
bash ./scripts/build-release.sh

# 仅构建桌面端（追加 --package 可生成平台安装包）
bash ./scripts/build-desktop.sh --package

# 仅构建无 GUI 依赖的独立 CLI
bash ./scripts/build-cli.sh
```

构建产物位置：
- GPUI 桌面端可执行文件：`target/release/multi-protocol-file-manager`（平台安装包由 `scripts/package-desktop.sh` / `scripts/package-desktop.ps1` 生成）
- CLI 工具：`target/release/main_cli`

### GitHub 自动发版

```bash
# 一键更新版本、打 tag 并推送触发 CI 发版
bash ./scripts/release.sh 0.6.1

# 仅演练不真正创建 tag / push
bash ./scripts/release.sh --dry-run 0.6.1
```

推送 `v*` tag 后，`.github/workflows/release.yml` 会自动执行：
- 构建 macOS（`.dmg`）、Linux（`.deb`、`.rpm` 与便携版 `.tar.gz`）和 Windows（NSIS `-setup.exe` + 便携版 `.zip`）GPUI 桌面安装包
- 同时构建独立 `main_cli` 压缩包与 `SHA256SUMS.txt` 并附加到同一个 Release

## 🐛 故障排除

### 常见问题

1. **权限问题**：确保对目标目录与挂载目录（默认 `~/MPFM/`）具备读写权限
2. **连接失败**：检查网络连通性、Endpoint 地址、凭据及代理/防火墙配置
3. **macOS 打开提示“已损坏”**：如系统 Gatekeeper 拦截，运行 `sudo xattr -r -d com.apple.quarantine /Applications/mpfm.app` 即可解除隔离属性
4. **安全弹出提示目录正被占用**：请先关闭占用该挂载目录的 Finder 窗口或终端会话后重试，必要时使用界面或 CLI 的强制弹出选项

### 日志与诊断

应用会自动将运行日志写入本地文件（同时输出到 stderr）：

| 平台 | 日志路径 |
|------|---------|
| macOS / Linux | `~/.config/mpfm/logs/mpfm.log` |
| Windows | `%APPDATA%\mpfm\logs\mpfm.log` |

连接配置位于 `~/.config/mpfm/connections.json`（Windows 为 `%APPDATA%\mpfm\connections.json`），Unix 平台默认使用 `0600` 仅属主可读权限保存。

**桌面端导出诊断报告：** 打开「设置」（`⌘,`）→「诊断与日志」→「导出诊断报告」，会生成包含版本、系统信息与最近日志的文本文件，方便附在 GitHub Issue 中排查。

**提高日志详细程度：** 启动前设置环境变量 `RUST_LOG=debug`：

```bash
# 桌面端开发模式
RUST_LOG=debug cargo run --bin multi-protocol-file-manager

# macOS 已安装应用
RUST_LOG=debug /Applications/mpfm.app/Contents/MacOS/mpfm 2>&1 | tee ~/Desktop/mpfm-debug.log

# CLI
RUST_LOG=debug ./main_cli ls -c <id> / 2>&1 | tee mpfm-debug.log
```

提交 Issue 时请附上：操作系统、应用版本、复现步骤、报错原文及诊断报告/日志。**请勿**在日志或配置中泄露 access key、密码等敏感凭据。

### 开发调试命令

```bash
# 检查代码格式
cargo fmt --check

# 严格检查桌面端、测试与 CLI
cargo clippy --all-targets -- -D warnings
cargo clippy --no-default-features --features cli -- -D warnings

# 运行单元测试
cargo test --lib
```

## 📚 相关文档

- [快速入门指南](docs/QUICK_START.md)
- [开发指南](docs/DEVELOPMENT.md)
- [添加新协议指南](docs/ADD_NEW_PROTOCOL.md)
- [FTP 测试说明](tests/FTP_TEST_README.md)

## 🤝 贡献指南

欢迎贡献代码、报告问题或提出改进建议！

1. Fork 本仓库
2. 创建特性分支：`git checkout -b feature/amazing-feature`
3. 提交更改：`git commit -m 'feat: add some amazing feature'`
4. 推送分支：`git push origin feature/amazing-feature`
5. 提交 Pull Request

## 📄 许可证

本项目采用 MIT 许可证 — 查看 [LICENSE](LICENSE) 文件了解详情。

## 🙏 致谢

- [Apache OpenDAL™](https://opendal.apache.org/) — 提供统一的多协议存储访问接口
- [GPUI](https://www.gpui.rs/) 与 [GPUI Kit](https://gpui-kit.com/) — 原生 GPU 加速的 Rust 桌面 UI 框架
- [gpui-tray](https://crates.io/crates/gpui-tray) — 原生 macOS 菜单栏与系统托盘集成
- [Rust 社区](https://www.rust-lang.org/) — 优秀的系统编程语言与工具生态
