# GitHub Actions CI/CD 配置

本项目为纯 Rust 构建（桌面端基于 **GPUI Kit**，命令行基于 `main_cli`），采用 `tag-first` 发版方式：日常提交走 [ci.yml](./ci.yml)，正式发版通过推送 `v*` tag 触发 [release.yml](./release.yml)，在同一个 GitHub Draft Release 中统一产出全平台桌面端、CLI 安装包以及 `SHA256SUMS.txt` 校验文件。

## 工作流程说明

### 1. CI Pipeline (`ci.yml`)

**触发条件：**
- 所有分支的提交（排除纯文档变更）
- 向 `master` / `develop` 分支发起的 PR（不做路径过滤，保证每个 PR 都会生成必需状态检查）

**作业说明：**
- `Basic Checks`（Ubuntu）：校验 `rustfmt` 格式、全特性编译（桌面端 + CLI）、CLI 独立特性编译（`--no-default-features --features cli`）以及 CI/发版脚本测试。
- `Full Tests`（Ubuntu，仅 `master` / `develop` 和 PR）：执行 `bash ./scripts/check.sh`、完整构建与 `cargo test --all-features`。
- `macOS Check`（macOS，仅 `master` / `develop` 和 PR）：在 macOS 上运行 `cargo clippy --all-targets --all-features -- -D warnings` 与单元测试，确保 macOS 原生菜单栏、Dock 图标与 GPUI 渲染代码无平台回归。
- `CI Gate`：汇总 `Basic Checks`、`Full Tests` 和 `macOS Check`；任一任务失败、取消或跳过都会使门禁失败。

**特点：**
- 纯 Rust 工具链，无需 Node.js / pnpm / 前端构建步骤。
- 同一 PR 或分支的新提交自动取消旧 CI，节省 runner 资源。

### 个人项目推荐的 `master` 保护

在 GitHub 仓库中创建名为 `master-pr-ci` 的 active branch ruleset，并设置：
- 目标分支：`master`
- 要求通过 Pull Request 合并，required approvals 可设为 `0`
- 要求状态检查 `CI Gate` 成功，并要求分支在合并前更新到最新 `master`
- 禁止 force push 和删除分支
- 为 Repository administrator 保留 bypass 作为紧急恢复通道

### 2. 正式发布 (`release.yml`)

**触发条件：**
- 推送 `v*` tag，例如 `v0.4.0`
- 手动 `workflow_dispatch`，并指定已有 tag

**流水线阶段：**
1. `check-version`：通过 `bash ./scripts/release-version.sh --expect-tag <tag>` 校验 tag 与 `Cargo.toml` 版本一致。
2. `release-notes`：通过 `bash ./scripts/release-notes.sh` 按 Conventional Commit 自动生成分组 Release Notes 与安装 FAQ。
3. `build-desktop`：并行构建并打包全平台 GPUI 原生桌面应用：
   - macOS Apple Silicon `dmg`（内含 `mpfm.app` 与 `/Applications` 快捷链接，带 ad-hoc 签名）
   - macOS Intel `dmg`
   - Linux x86_64 `deb`（Debian/Ubuntu）、`rpm`（Fedora/RHEL/Rocky/openSUSE）与 `tar.gz`（通用便携包，内置 `mpfm.desktop` 与多尺寸图标）
   - Windows x86_64 `setup.exe`（NSIS 安装程序，内置应用图标、开始菜单/桌面快捷方式与系统卸载项）与 `zip`（便携包）
4. `build-cli`：并行构建 6 个目标平台的 `main_cli` 压缩包：
   - `x86_64-unknown-linux-musl`
   - `aarch64-unknown-linux-musl`
   - `x86_64-apple-darwin`
   - `aarch64-apple-darwin`
   - `x86_64-pc-windows-msvc`
   - `aarch64-pc-windows-msvc`
5. `publish-release`：汇总全部桌面端与 CLI 产物，自动生成 `SHA256SUMS.txt`，一次性发布至同一个 GitHub Draft Release（避免并发写入 Release 的竞态问题）。

**制品命名规范：**

所有下载产物统一采用 `mpfm-v{version}-{type}-{os}-{arch}.{extension}`，例如：
- `mpfm-v0.4.0-desktop-macos-aarch64.dmg`
- `mpfm-v0.4.0-desktop-macos-x86_64.dmg`
- `mpfm-v0.4.0-desktop-linux-x86_64.deb`
- `mpfm-v0.4.0-desktop-linux-x86_64.rpm`
- `mpfm-v0.4.0-desktop-linux-x86_64.tar.gz`
- `mpfm-v0.4.0-desktop-windows-x86_64-setup.exe`
- `mpfm-v0.4.0-desktop-windows-x86_64.zip`
- `mpfm-v0.4.0-cli-windows-x86_64.zip`
- `SHA256SUMS.txt`

## 推荐发版方式

一键自动发版（需在干净的 `master` 分支上执行）：

```bash
bash ./scripts/release.sh 0.4.1
```

它会自动完成：
1. 更新 `Cargo.toml` 与 `Cargo.lock` 版本号
2. 校验版本元数据一致性
3. 执行本地检查、单元测试、CLI 构建与桌面端 Release 构建
4. 提交 `chore: release <version>` 并推送 `master`
5. 创建并推送 `v<version>` tag 触发 GitHub Actions 发布

演练但不真正 commit / push / tag：

```bash
bash ./scripts/release.sh --dry-run 0.4.1
```

## FAQ

### macOS 安装时报错怎么办？

如果打开 DMG 中的应用时看到“无法验证开发者”“已损坏，无法打开”或类似 Gatekeeper 提示：

1. 确认安装包来自本仓库 GitHub Release 页面，并可用 `SHA256SUMS.txt` 校验完整性。
2. 先尝试在“系统设置 > 隐私与安全性”中点击“仍要打开”。
3. 如果仍然打不开，将 `mpfm.app` 拖入 `/Applications` 后执行：

```bash
xattr -dr com.apple.quarantine /Applications/mpfm.app
```

然后重新打开应用。

### 发版后 Release Notes 会自动更新吗？

会。`release.yml` 会根据当前 `v*` tag 与上一个 `v*` tag 之间的 Conventional Commit 自动生成分组 Release Notes，附带安装 FAQ，并直接写入 Draft Release。

## 本地脚本入口

```bash
bash ./scripts/bootstrap.sh             # 拉取 Rust 依赖缓存
bash ./scripts/check.sh                 # rustfmt + clippy + CLI 特性检查 + 工作流测试
bash ./scripts/fix.sh                   # 自动格式化与 clippy 修复
bash ./scripts/set-version.sh 0.4.1     # 更新 Cargo.toml 与 Cargo.lock 版本号
bash ./scripts/release-version.sh       # 读取并校验版本元数据
bash ./scripts/build-cli.sh             # 构建 Release CLI
bash ./scripts/build-desktop.sh         # 构建 Release 桌面端二进制
bash ./scripts/build-desktop.sh --package # 构建并打包当前平台桌面端安装包（macOS 生成 .dmg）
bash ./scripts/build-release.sh         # 发版前一键检查 + 测试 + 构建
bash ./scripts/release.sh 0.4.1         # 一键发版
bash ./scripts/install-git-hooks.sh     # 安装本地 pre-push 检查钩子
```
