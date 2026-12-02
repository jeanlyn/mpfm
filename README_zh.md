# 多协议文件管理器 (MPFM)

**🇨🇳 中文** | [🇺🇸 English](README.md)

基于 [Apache OpenDAL™](https://opendal.apache.org/) 的跨平台多协议文件管理器，提供命令行界面和图形界面两种使用方式。

![MPFM 桌面端界面](image/mpfm_main_zh.png)

## 📋 功能特点

- 🌐 **多协议支持**：支持本地文件系统 (FS)、S3 兼容存储（AWS S3 / MinIO / R2 / OSS 等）、FTP / FTPS
- ⚡ **原生 GPU 渲染**：基于 [GPUI Kit](https://gpui-kit.com/)（Zed GPUI + GPUI Component）全栈纯 Rust 构建，告别 WebView 与 Node.js 依赖
- 🍎 **macOS Menu Bar 深度集成**：
  - 原生顶部应用菜单栏（MPFM / 文件 / 编辑 / 连接 / 视图 / 窗口 / 帮助）与标准快捷键（`⌘N` / `⌘U` / `⌘R` / `⌘F` / `⌘B` / `⌘,` / `⌘W` 等）
  - 右上角状态栏图标（Menu Bar Extra）：显示实时传输进度与取消入口、按分组快速唤起连接、正在编辑的外部编辑会话快捷上传、关闭窗口驻留菜单栏
- 🔄 **无损数据迁移**：首次启动自动从旧版 Tauri（`com.mpfm.app`）无损复制连接分组、编辑器配置与活跃编辑会话到统一 `mpfm` 目录，与 `main_cli` 共享 `connections.json`
- 📁 **完整文件操作**：多标签页、面包屑与路径编辑、智能分页、目录搜索、单文件/批量（含冲突逐项处理）/文件夹上传、拖拽上传、单文件/ZIP 批量下载、跨连接拖拽复制、多格式预览（文本/JSON/代码/图片缩放旋转/Excel/CSV/Word/PDF）、外部编辑器会话与冲突解决
- 🖥️ **双界面模式**：提供 GPUI 桌面应用和 `main_cli` 命令行工具

## 🏗️ 项目架构

### 整体结构

```
mpfm/
├── 📁 src/                     # 全栈 Rust 源码
│   ├── main.rs                 # GPUI 桌面应用入口
│   ├── main_cli.rs             # 命令行界面入口
│   ├── 📁 gui/                 # GPUI Kit 桌面界面与 macOS Menu Bar
│   │   ├── mod.rs              # 应用启动、Tokio 桥接、窗口生命周期与快捷键
│   │   ├── app_view.rs         # 主窗口布局、TitleBar、StatusBar 与传输/冲突弹窗
│   │   ├── menu_bar.rs         # macOS 原生应用菜单栏 + Dock 菜单 + 状态栏图标 (gpui-tray)
│   │   ├── sidebar.rs          # 连接管理、分组拖拽、S3 桶切换与导入导出
│   │   ├── file_manager.rs     # 多标签文件浏览器、上传/下载/拖拽/外部编辑会话
│   │   ├── preview.rs          # 纯 Rust 多格式预览解析引擎
│   │   ├── preview_modal.rs    # 文件预览弹窗 UI
│   │   ├── settings_dialog.rs  # 语言、外观主题、菜单栏、编辑器与诊断设置
│   │   ├── i18n.rs             # 中英文双语本地化
│   │   ├── models.rs           # 视图状态与数据模型
│   │   └── actions.rs          # 全局 GPUI Actions
│   ├── 📁 commands/            # 解耦后的异步业务服务层
│   ├── 📁 cli/                 # 命令行界面模块
│   ├── 📁 core/                # 核心文件管理、连接配置、编辑会话与数据迁移 (paths.rs)
│   ├── 📁 protocols/           # OpenDAL 协议适配器 (fs / s3 / ftp)
│   └── 📁 utils/               # 日志、诊断报告、S3 桶列表
└── Cargo.toml                  # Rust 项目配置
```

### 技术栈

- [GPUI Kit](https://gpui-kit.com/) (`gpui-kit` / `gpui-component`) - 原生 GPU 加速桌面 UI 框架与组件库
- [gpui-tray](https://crates.io/crates/gpui-tray) - 原生 macOS 状态栏 / 系统托盘集成
- [Apache OpenDAL™](https://opendal.apache.org/) - 统一存储访问层
- [Tokio](https://tokio.rs/) - 异步运行时
- [Clap](https://clap.rs/) - 命令行参数解析

## 🚀 快速开始

### 环境要求

- Rust stable（支持 Rust 2024 edition，建议通过 `rustup update stable` 保持最新）

### 启动应用

#### 方法1：GPUI 桌面模式（推荐）

```bash
cargo run --bin multi-protocol-file-manager
```

#### 方法2：命令行模式

```bash
# 查看帮助
cargo run --bin main_cli -- --help

# 查看可用命令
cargo run --bin main_cli
```

## 💻 使用指南

### 图形界面操作

1. **启动应用**：运行 `npm run tauri:dev`
2. **添加连接**：在左侧面板点击"添加连接"
3. **选择连接**：从连接列表中选择要使用的存储
4. **文件操作**：在右侧文件管理器中进行文件操作

### 命令行操作

#### 连接管理

```bash
# 添加本地文件系统连接
cargo run --bin main_cli -- connection add

# 添加 S3 连接
cargo run --bin main_cli -- connection add

# 列出所有连接
cargo run --bin main_cli -- connection list

# 删除连接
cargo run --bin main_cli -- connection remove <connection-id>
```

#### 文件操作

```bash
# 列出文件和目录
cargo run --bin main_cli -- ls --connection <connection-id> [path]

# 上传文件
cargo run --bin main_cli -- upload --connection <connection-id> <local-path> <remote-path>

# 下载文件
cargo run --bin main_cli -- download --connection <connection-id> <remote-path> <local-path>

# 删除文件或目录
cargo run --bin main_cli -- rm --connection <connection-id> <path>

# 创建目录
cargo run --bin main_cli -- mkdir --connection <connection-id> <path>

# 查看文件信息
cargo run --bin main_cli -- stat --connection <connection-id> <path>
```

## 🔧 支持的协议

### 当前支持

- ✅ **本地文件系统 (fs)**：本地磁盘文件操作
- ✅ **S3 协议**：AWS S3、MinIO、Ceph 等 S3 兼容存储

### 计划支持

- 🔄 SFTP
- 🔄 FTP
- 🔄 WebDAV
- 🔄 Azure Blob Storage
- 🔄 Google Cloud Storage
- 🔄 阿里云 OSS
- 🔄 腾讯云 COS

## 🔨 构建发布版本

```bash
# 安装 root/ui 依赖
pnpm run bootstrap

# 本地跑一遍发布前检查、测试和构建
pnpm run build:release

# 一键发版
pnpm run release -- 0.2.4

# 只构建桌面端
pnpm run build:desktop

# 只构建 CLI
pnpm run build:cli
```

构建产物位置：
- Tauri 应用：`target/release/bundle/`
- CLI 工具：`target/release/main_cli`

## 🚀 GitHub 发版

```bash
# 一键发版
pnpm run release -- 0.2.4
```

如果只想先演练但不真正 push / tag：

```bash
pnpm run release -- --dry-run 0.2.4
```

推送 `v*` tag 后会发生：
- `release.yml` 自动构建 macOS（`.dmg`）、Linux（`.deb`、`.rpm` 与便携版 `.tar.gz`）和 Windows（NSIS 安装程序 `-setup.exe` + 便携版 `.zip`）桌面安装包
- `release.yml` 同时会把 `main_cli` 压缩包与 `SHA256SUMS.txt` 附加到同一个 draft release

## 🐛 故障排除

### 常见问题

1. **端口冲突**：如果遇到端口占用，修改 `ui/vite.config.ts` 中的端口号
2. **权限问题**：确保对目标目录有读写权限
3. **连接失败**：检查网络连接和存储服务配置
4. **mac安装失败**: 安装提示, "mpfm"已损坏， 无法打开，你应该将它移到废纸篓。运行`sudo xattr -r -d com.apple.quarantine  /Applications/mpfm.app`解决。

### 日志与诊断

应用会自动将运行日志写入本地文件（同时输出到 stderr）：

| 平台 | 日志路径 |
|------|---------|
| macOS / Linux | `~/.config/mpfm/logs/mpfm.log` |
| Windows | `%APPDATA%\mpfm\logs\mpfm.log` |

连接配置位于 `~/.config/mpfm/connections.json`（Windows 为 `%APPDATA%\mpfm\`）。

**桌面版导出诊断报告：** 点击左下角设置按钮 →「诊断与日志」→「导出诊断报告」，会生成包含版本、系统信息和最近 500 行日志的文本文件，可直接附在 GitHub Issue 中。

**提高日志详细程度：** 设置环境变量 `RUST_LOG=debug` 后启动应用。

```bash
# 开发模式
RUST_LOG=debug pnpm run tauri:dev

# macOS 已安装应用
RUST_LOG=debug /Applications/mpfm.app/Contents/MacOS/mpfm 2>&1 | tee ~/Desktop/mpfm-debug.log

# CLI
RUST_LOG=debug ./main_cli ls --connection <id> --path / 2>&1 | tee mpfm-debug.log
```

提交 Issue 时请附上：操作系统、应用版本、复现步骤、界面报错原文、诊断报告或日志文件。**请勿**在日志或配置中包含 access key、密码等敏感信息。

### 开发调试

```bash
# 启用调试日志（CLI）
RUST_LOG=debug cargo run --bin main_cli

# 启用调试日志（桌面开发）
RUST_LOG=debug pnpm run tauri:dev

# 检查代码问题
cargo clippy

# 运行测试
cargo test
```

## 🤝 贡献指南

欢迎贡献代码、报告问题或提出改进建议！

1. Fork 项目
2. 创建特性分支：`git checkout -b feature/amazing-feature`
3. 提交更改：`git commit -m 'Add some amazing feature'`
4. 推送分支：`git push origin feature/amazing-feature`
5. 提交 Pull Request

## 📄 许可证

本项目采用 MIT 许可证 - 查看 [LICENSE](LICENSE) 文件了解详情。

## 🙏 致谢

- [Apache OpenDAL™](https://opendal.apache.org/) - 提供统一的存储访问接口
- [Tauri](https://tauri.app/) - 现代化的桌面应用开发框架
- [Rust 社区](https://www.rust-lang.org/) - 优秀的系统编程语言生态
