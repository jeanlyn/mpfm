use std::cmp::Ordering;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use log::{info, warn};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::core::paths::app_local_data_dir;
use crate::VERSION;

pub const DEFAULT_UPDATE_REPO: &str = "jeanlyn/mpfm";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreIdent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreIdent {
    Numeric(u64),
    AlphaNum(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let cleaned = raw.trim().trim_start_matches(['v', 'V']);
        let without_build = cleaned.split('+').next()?.trim();
        let (core, pre_raw) = match without_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre_raw {
            Some(p) if !p.is_empty() => p
                .split('.')
                .map(|ident| match ident.parse::<u64>() {
                    Ok(n) => PreIdent::Numeric(n),
                    Err(_) => PreIdent::AlphaNum(ident.to_string()),
                })
                .collect(),
            _ => Vec::new(),
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater, // 1.0.0 > 1.0.0-rc.1
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (SemVer::parse(current), SemVer::parse(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseAssetInfo {
    pub name: String,
    pub download_url: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub tag_name: String,
    pub release_name: String,
    pub release_notes: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub asset: Option<ReleaseAssetInfo>,
    pub checksums_url: Option<String>,
}

#[derive(Debug, Clone)]
pub enum UpdateCheckOutcome {
    UpToDate { current_version: String },
    UpdateAvailable(Box<ReleaseUpdateInfo>),
}

#[derive(Debug, Clone)]
pub struct DownloadedUpdate {
    pub file_path: PathBuf,
    pub sha256: String,
    pub verified_checksum: bool,
}

#[derive(Debug, Clone)]
pub enum InstallOutcome {
    /// 更新脚本已接管，主程序退出后将自动完成替换并重启。
    Restarting,
    /// 当前以开发模式或只读目录运行，已打开安装包/所在目录交由用户手动完成安装。
    OpenedInstaller { path: PathBuf, reason: String },
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

pub fn current_platform_target() -> (&'static str, &'static str, &'static str) {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };

    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };

    let ext = match os {
        "macos" => "dmg",
        "windows" => "zip",
        _ => "tar.gz",
    };

    (os, arch, ext)
}

pub fn select_desktop_asset(
    assets: &[ReleaseAssetInfo],
    version: &str,
    os: &str,
    arch: &str,
    ext: &str,
) -> Option<ReleaseAssetInfo> {
    let clean_ver = version.trim_start_matches(['v', 'V']);
    let exact = format!("mpfm-v{clean_ver}-desktop-{os}-{arch}.{ext}");
    if let Some(found) = assets.iter().find(|a| a.name == exact) {
        return Some(found.clone());
    }

    let token = format!("desktop-{os}-{arch}");
    let suffix = format!(".{ext}");
    assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.contains(&token) && lower.ends_with(&suffix)
        })
        .cloned()
}

pub fn select_windows_installer_asset(
    assets: &[ReleaseAssetInfo],
    version: &str,
    arch: &str,
) -> Option<ReleaseAssetInfo> {
    let clean_ver = version.trim_start_matches(['v', 'V']);
    let exact = format!("mpfm-v{clean_ver}-desktop-windows-{arch}-setup.exe");
    if let Some(found) = assets.iter().find(|a| a.name == exact) {
        return Some(found.clone());
    }

    let token = format!("desktop-windows-{arch}");
    assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.contains(&token) && lower.ends_with(".exe")
        })
        .cloned()
}

#[cfg(target_os = "windows")]
fn is_windows_nsis_install() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("uninstall.exe").is_file()))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn detect_linux_system_package_ext() -> Option<&'static str> {
    use std::process::Command;

    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    // 便携解压到可写目录时继续使用 tar.gz 原地热替换
    if dir_is_writable(exe_dir) {
        return None;
    }
    if Command::new("dpkg")
        .arg("-S")
        .arg(&exe)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some("deb");
    }
    if Command::new("rpm")
        .arg("-qf")
        .arg(&exe)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some("rpm");
    }
    None
}

pub fn parse_sha256sums(content: &str, asset_name: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
            && (name == asset_name
                || Path::new(name)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|f| f == asset_name)
                    .unwrap_or(false))
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!("mpfm/{VERSION}"))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {}", e))
}

fn latest_release_api_url() -> String {
    if let Ok(custom) = std::env::var("MPFM_UPDATE_API_URL") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let repo = std::env::var("MPFM_UPDATE_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_UPDATE_REPO.to_string());
    format!("https://api.github.com/repos/{repo}/releases/latest")
}

pub fn updates_cache_dir() -> Result<PathBuf, String> {
    let dir = app_local_data_dir()?.join("updates");
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新缓存目录失败: {}", e))?;
    Ok(dir)
}

/// 检查 GitHub Releases 最新正式版本。
pub async fn check_for_updates() -> Result<UpdateCheckOutcome, String> {
    let client = build_http_client()?;
    let url = latest_release_api_url();
    info!("Checking for updates from {}", url);

    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|e| format!("无法连接更新服务器: {}", e))?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: VERSION.to_string(),
        });
    }

    if !resp.status().is_success() {
        return Err(format!("更新服务器返回错误状态: {}", resp.status()));
    }

    let body = resp
        .text()
        .await
        .map_err(|e| format!("读取版本发布响应失败: {}", e))?;
    let release: GitHubRelease =
        serde_json::from_str(&body).map_err(|e| format!("解析版本发布信息失败: {}", e))?;

    if release.draft {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: VERSION.to_string(),
        });
    }

    let latest_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();

    if !is_newer_version(VERSION, &latest_version) {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: VERSION.to_string(),
        });
    }

    let assets: Vec<ReleaseAssetInfo> = release
        .assets
        .into_iter()
        .map(|a| ReleaseAssetInfo {
            name: a.name,
            download_url: a.browser_download_url,
            size: a.size,
        })
        .collect();

    let (os, arch, ext) = current_platform_target();
    let matched_asset = {
        #[cfg(target_os = "windows")]
        {
            if is_windows_nsis_install() {
                select_windows_installer_asset(&assets, &latest_version, arch)
                    .or_else(|| select_desktop_asset(&assets, &latest_version, os, arch, ext))
            } else {
                select_desktop_asset(&assets, &latest_version, os, arch, ext)
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(pkg_ext) = detect_linux_system_package_ext() {
                select_desktop_asset(&assets, &latest_version, os, arch, pkg_ext)
                    .or_else(|| select_desktop_asset(&assets, &latest_version, os, arch, ext))
            } else {
                select_desktop_asset(&assets, &latest_version, os, arch, ext)
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            select_desktop_asset(&assets, &latest_version, os, arch, ext)
        }
    };
    let checksums_url = assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.download_url.clone());

    let release_name = release
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("mpfm {}", release.tag_name));

    Ok(UpdateCheckOutcome::UpdateAvailable(Box::new(
        ReleaseUpdateInfo {
            current_version: VERSION.to_string(),
            latest_version,
            tag_name: release.tag_name,
            release_name,
            release_notes: release.body.unwrap_or_default(),
            html_url: release.html_url,
            published_at: release.published_at,
            asset: matched_asset,
            checksums_url,
        },
    )))
}

/// 流式下载更新包，实时汇报进度，并在存在 `SHA256SUMS.txt` 时校验 SHA-256 完整性。
pub async fn download_update_asset<F>(
    info: &ReleaseUpdateInfo,
    mut on_progress: F,
) -> Result<DownloadedUpdate, String>
where
    F: FnMut(u64, Option<u64>),
{
    let asset = info
        .asset
        .as_ref()
        .ok_or_else(|| "当前发布版本未包含适用于本平台的桌面端安装包".to_string())?;

    let client = build_http_client()?;
    let expected_sha256 = if let Some(checksum_url) = &info.checksums_url {
        match client.get(checksum_url).send().await {
            Ok(resp) if resp.status().is_success() => resp
                .text()
                .await
                .ok()
                .and_then(|text| parse_sha256sums(&text, &asset.name)),
            Ok(resp) => {
                warn!("获取 SHA256SUMS.txt 失败: {}", resp.status());
                None
            }
            Err(e) => {
                warn!("下载 SHA256SUMS.txt 失败: {}", e);
                None
            }
        }
    } else {
        None
    };

    let updates_dir = updates_cache_dir()?;
    let final_path = updates_dir.join(&asset.name);
    let part_path = updates_dir.join(format!("{}.part", asset.name));

    // 如果本地缓存已存在且 SHA-256 校验通过，直接复用避免重复下载
    if final_path.is_file() {
        if let Some(expected) = &expected_sha256 {
            if let Ok(existing_hash) = compute_file_sha256(&final_path) {
                if existing_hash == *expected {
                    let len = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
                    on_progress(len, Some(len));
                    return Ok(DownloadedUpdate {
                        file_path: final_path,
                        sha256: existing_hash,
                        verified_checksum: true,
                    });
                }
            }
        }
    }

    let mut resp = client
        .get(&asset.download_url)
        .send()
        .await
        .map_err(|e| format!("下载更新包失败: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("下载更新包失败，HTTP 状态: {}", resp.status()));
    }

    let total_size = resp
        .content_length()
        .or_else(|| (asset.size > 0).then_some(asset.size));

    let mut file = fs::File::create(&part_path).map_err(|e| format!("创建临时文件失败: {}", e))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;

    on_progress(0, total_size);

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("读取下载数据流失败: {}", e))?
    {
        file.write_all(&chunk)
            .map_err(|e| format!("写入更新包失败: {}", e))?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        on_progress(downloaded, total_size);
    }

    file.flush()
        .map_err(|e| format!("刷新更新包缓存失败: {}", e))?;
    drop(file);

    let actual_sha256 = hex_lower(&hasher.finalize());
    let verified_checksum = if let Some(expected) = expected_sha256 {
        if actual_sha256 != expected {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "更新包 SHA-256 完整性校验失败（预期 {}，实际 {}）",
                &expected[..12],
                &actual_sha256[..12]
            ));
        }
        true
    } else {
        false
    };

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|e| format!("保存更新包失败: {}", e))?;

    Ok(DownloadedUpdate {
        file_path: final_path,
        sha256: actual_sha256,
        verified_checksum,
    })
}

fn compute_file_sha256(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|e| e.to_string())?;
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".mpfm-write-probe-{}", std::process::id()));
    match fs::File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 根据当前运行平台安装已下载的更新包并在支持热替换时自动重启。
pub fn install_downloaded_update(downloaded: &DownloadedUpdate) -> Result<InstallOutcome, String> {
    #[cfg(target_os = "macos")]
    {
        install_macos_dmg(&downloaded.file_path)
    }

    #[cfg(target_os = "linux")]
    {
        install_linux_tarball(&downloaded.file_path)
    }

    #[cfg(target_os = "windows")]
    {
        if downloaded
            .file_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false)
        {
            install_windows_setup_exe(&downloaded.file_path)
        } else {
            install_windows_zip(&downloaded.file_path)
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(InstallOutcome::OpenedInstaller {
            path: downloaded.file_path.clone(),
            reason: "已下载更新包，请手动完成安装".to_string(),
        })
    }
}

#[cfg(target_os = "macos")]
fn detect_enclosing_macos_app(exe_path: &Path) -> Option<PathBuf> {
    // 典型路径: /Applications/mpfm.app/Contents/MacOS/multi-protocol-file-manager
    let macos_dir = exe_path.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    if app_dir.extension().and_then(|e| e.to_str()) == Some("app") {
        Some(app_dir.to_path_buf())
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn install_macos_dmg(dmg_path: &Path) -> Result<InstallOutcome, String> {
    use std::process::Command;

    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {}", e))?;

    let target_app = detect_enclosing_macos_app(&current_exe);
    let can_replace_in_place = target_app
        .as_ref()
        .and_then(|p| p.parent())
        .map(dir_is_writable)
        .unwrap_or(false);

    if !can_replace_in_place {
        let _ = Command::new("open").arg(dmg_path).spawn();
        return Ok(InstallOutcome::OpenedInstaller {
            path: dmg_path.to_path_buf(),
            reason: "当前未以可写 .app 包方式运行，已为您打开 DMG 安装镜像，请将 mpfm.app 拖入「应用程序」文件夹完成更新。".to_string(),
        });
    }

    let target_app = target_app.unwrap();
    let app_parent = target_app
        .parent()
        .ok_or_else(|| "无法定位应用父目录".to_string())?;
    let updates_dir = updates_cache_dir()?;
    let pid = std::process::id();
    let mount_point = updates_dir.join(format!("mount-{}", pid));
    let _ = fs::create_dir_all(&mount_point);

    let attach_status = Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount_point)
        .arg(dmg_path)
        .status()
        .map_err(|e| format!("挂载 DMG 失败: {}", e))?;

    if !attach_status.success() {
        let _ = fs::remove_dir_all(&mount_point);
        return Err("挂载 DMG 镜像失败，请尝试手动打开安装包".to_string());
    }

    let found_app = find_app_in_dir(&mount_point);
    let Some(source_app) = found_app else {
        let _ = Command::new("hdiutil")
            .args(["detach", "-force"])
            .arg(&mount_point)
            .status();
        let _ = fs::remove_dir_all(&mount_point);
        return Err("DMG 镜像中未找到 .app 应用包".to_string());
    };

    let staging_app = app_parent.join(format!(".mpfm-update-{}.app", pid));
    if staging_app.exists() {
        let _ = fs::remove_dir_all(&staging_app);
    }

    let copy_status = Command::new("ditto")
        .arg(&source_app)
        .arg(&staging_app)
        .status()
        .map_err(|e| format!("复制新版应用失败: {}", e))?;

    let _ = Command::new("hdiutil")
        .args(["detach", "-quiet"])
        .arg(&mount_point)
        .status();
    let _ = fs::remove_dir_all(&mount_point);

    if !copy_status.success() {
        let _ = fs::remove_dir_all(&staging_app);
        return Err("复制新版应用到目标目录失败".to_string());
    }

    let _ = Command::new("xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(&staging_app)
        .status();

    let backup_app = app_parent.join(format!(".mpfm-backup-{}.app", pid));
    let script_path = updates_dir.join(format!("apply-update-{}.sh", pid));
    let script = r#"#!/bin/sh
OLD_PID="$1"
TARGET="$2"
STAGING="$3"
BACKUP="$4"
SELF="$5"

i=0
while kill -0 "$OLD_PID" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 150 ]; then
    break
  fi
  sleep 0.2
done

rm -rf "$BACKUP"
if mv "$TARGET" "$BACKUP"; then
  if mv "$STAGING" "$TARGET"; then
    rm -rf "$BACKUP"
    open -n "$TARGET"
  else
    mv "$BACKUP" "$TARGET"
  fi
fi

rm -f "$SELF"
"#;

    fs::write(&script_path, script).map_err(|e| format!("写入更新脚本失败: {}", e))?;

    Command::new("/bin/sh")
        .arg(&script_path)
        .arg(pid.to_string())
        .arg(&target_app)
        .arg(&staging_app)
        .arg(&backup_app)
        .arg(&script_path)
        .spawn()
        .map_err(|e| format!("启动更新替换进程失败: {}", e))?;

    Ok(InstallOutcome::Restarting)
}

#[cfg(target_os = "macos")]
fn find_app_in_dir(dir: &Path) -> Option<PathBuf> {
    let preferred = dir.join("mpfm.app");
    if preferred.is_dir() {
        return Some(preferred);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.extension().and_then(|e| e.to_str()) == Some("app") {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn install_linux_tarball(archive_path: &Path) -> Result<InstallOutcome, String> {
    use std::process::Command;

    let ext = archive_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("deb" | "rpm")) {
        if let Some(parent) = archive_path.parent() {
            let _ = Command::new("xdg-open").arg(parent).spawn();
        }
        let hint = if ext.as_deref() == Some("deb") {
            format!(
                "已下载 DEB 安装包，请运行：sudo apt install {}",
                archive_path.display()
            )
        } else {
            format!(
                "已下载 RPM 安装包，请运行：sudo dnf install {}",
                archive_path.display()
            )
        };
        return Ok(InstallOutcome::OpenedInstaller {
            path: archive_path.to_path_buf(),
            reason: hint,
        });
    }

    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {}", e))?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| "无法定位当前可执行文件目录".to_string())?;

    if !dir_is_writable(exe_dir) {
        if let Some(parent) = archive_path.parent() {
            let _ = Command::new("xdg-open").arg(parent).spawn();
        }
        return Ok(InstallOutcome::OpenedInstaller {
            path: archive_path.to_path_buf(),
            reason: "当前程序目录无写入权限，已打开更新包所在目录，请手动解压替换。".to_string(),
        });
    }

    let updates_dir = updates_cache_dir()?;
    let pid = std::process::id();
    let extract_dir = updates_dir.join(format!("extract-{}", pid));
    fs::create_dir_all(&extract_dir).map_err(|e| format!("创建解压目录失败: {}", e))?;

    let status = Command::new("tar")
        .args(["-xzf"])
        .arg(archive_path)
        .arg("-C")
        .arg(&extract_dir)
        .status()
        .map_err(|e| format!("解压更新包失败: {}", e))?;

    if !status.success() {
        let _ = fs::remove_dir_all(&extract_dir);
        return Err("解压 Linux 更新包失败".to_string());
    }

    let extracted_bin = find_binary_recursively(&extract_dir, "multi-protocol-file-manager")
        .ok_or_else(|| "更新包中未找到 multi-protocol-file-manager 可执行文件".to_string())?;

    let staging_bin = exe_dir.join(format!(".mpfm-update-{}", pid));
    fs::copy(&extracted_bin, &staging_bin).map_err(|e| format!("复制新版二进制失败: {}", e))?;
    let _ = fs::remove_dir_all(&extract_dir);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&staging_bin, fs::Permissions::from_mode(0o755));
    }

    let script_path = updates_dir.join(format!("apply-update-{}.sh", pid));
    let script = r#"#!/bin/sh
OLD_PID="$1"
TARGET="$2"
STAGING="$3"
SELF="$4"

i=0
while kill -0 "$OLD_PID" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 150 ]; then
    break
  fi
  sleep 0.2
done

mv -f "$STAGING" "$TARGET"
"$TARGET" >/dev/null 2>&1 &
rm -f "$SELF"
"#;

    fs::write(&script_path, script).map_err(|e| format!("写入更新脚本失败: {}", e))?;
    Command::new("/bin/sh")
        .arg(&script_path)
        .arg(pid.to_string())
        .arg(&current_exe)
        .arg(&staging_bin)
        .arg(&script_path)
        .spawn()
        .map_err(|e| format!("启动更新进程失败: {}", e))?;

    Ok(InstallOutcome::Restarting)
}

#[cfg(target_os = "linux")]
fn find_binary_recursively(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some(name) {
            return Some(path);
        }
        if path.is_dir() {
            if let Some(found) = find_binary_recursively(&path, name) {
                return Some(found);
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn install_windows_setup_exe(setup_path: &Path) -> Result<InstallOutcome, String> {
    use std::process::Command;

    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {}", e))?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| "无法定位当前可执行文件目录".to_string())?;

    // 如果当前安装目录无写入权限（例如安装到了 Program Files），直接启动安装向导由系统提权完成升级
    if !dir_is_writable(exe_dir) {
        Command::new(setup_path)
            .spawn()
            .map_err(|e| format!("启动安装程序失败: {}", e))?;
        return Ok(InstallOutcome::OpenedInstaller {
            path: setup_path.to_path_buf(),
            reason: "已启动 Windows 安装向导，请按提示完成更新。".to_string(),
        });
    }

    let updates_dir = updates_cache_dir()?;
    let pid = std::process::id();
    let script_path = updates_dir.join(format!("apply-setup-{}.ps1", pid));
    let script = r#"param([int]$OldPid, [string]$SetupExe, [string]$Target, [string]$Self)
for ($i = 0; $i -lt 150; $i++) {
    if (-not (Get-Process -Id $OldPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 200
}
try {
    Start-Process -FilePath $SetupExe -ArgumentList '/S' -Wait
} finally {
    if (Test-Path $Target) {
        Start-Process -FilePath $Target
    }
    Remove-Item -Force $Self -ErrorAction SilentlyContinue
}
"#;

    fs::write(&script_path, script).map_err(|e| format!("写入更新脚本失败: {}", e))?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .args([
            "-OldPid",
            &pid.to_string(),
            "-SetupExe",
            &setup_path.to_string_lossy(),
            "-Target",
            &current_exe.to_string_lossy(),
            "-Self",
            &script_path.to_string_lossy(),
        ])
        .spawn()
        .map_err(|e| format!("启动静默更新进程失败: {}", e))?;

    Ok(InstallOutcome::Restarting)
}

#[cfg(target_os = "windows")]
fn install_windows_zip(zip_path: &Path) -> Result<InstallOutcome, String> {
    use std::process::Command;

    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径: {}", e))?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| "无法定位当前可执行文件目录".to_string())?;

    if !dir_is_writable(exe_dir) {
        let _ = Command::new("explorer.exe")
            .arg(format!("/select,{}", zip_path.display()))
            .spawn();
        return Ok(InstallOutcome::OpenedInstaller {
            path: zip_path.to_path_buf(),
            reason: "当前程序目录无写入权限，已打开更新包所在目录，请手动解压替换。".to_string(),
        });
    }

    let updates_dir = updates_cache_dir()?;
    let pid = std::process::id();
    let staging_exe = exe_dir.join(format!("multi-protocol-file-manager.update-{}.exe", pid));

    let zip_file = fs::File::open(zip_path).map_err(|e| format!("打开更新压缩包失败: {}", e))?;
    let mut archive =
        zip::ZipArchive::new(zip_file).map_err(|e| format!("读取更新压缩包失败: {}", e))?;

    let mut extracted = false;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取压缩包条目失败: {}", e))?;
        let is_target_exe = Path::new(entry.name())
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("multi-protocol-file-manager.exe"))
            .unwrap_or(false);
        if is_target_exe {
            let mut out = fs::File::create(&staging_exe)
                .map_err(|e| format!("创建临时可执行文件失败: {}", e))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("解压更新可执行文件失败: {}", e))?;
            extracted = true;
            break;
        }
    }

    if !extracted {
        return Err("更新压缩包中未找到 multi-protocol-file-manager.exe".to_string());
    }

    let script_path = updates_dir.join(format!("apply-update-{}.ps1", pid));
    let script = r#"param([int]$OldPid, [string]$Target, [string]$Staging, [string]$Self)
for ($i = 0; $i -lt 150; $i++) {
    if (-not (Get-Process -Id $OldPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 200
}
$Backup = "$Target.bak"
if (Test-Path $Backup) { Remove-Item -Force $Backup -ErrorAction SilentlyContinue }
try {
    Move-Item -Force $Target $Backup
    Move-Item -Force $Staging $Target
    Remove-Item -Force $Backup -ErrorAction SilentlyContinue
    Start-Process -FilePath $Target
} catch {
    if (Test-Path $Backup) { Move-Item -Force $Backup $Target -ErrorAction SilentlyContinue }
}
Remove-Item -Force $Self -ErrorAction SilentlyContinue
"#;

    fs::write(&script_path, script).map_err(|e| format!("写入更新脚本失败: {}", e))?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .args([
            "-OldPid",
            &pid.to_string(),
            "-Target",
            &current_exe.to_string_lossy(),
            "-Staging",
            &staging_exe.to_string_lossy(),
            "-Self",
            &script_path.to_string_lossy(),
        ])
        .spawn()
        .map_err(|e| format!("启动更新进程失败: {}", e))?;

    Ok(InstallOutcome::Restarting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_handles_major_minor_patch_and_prerelease() {
        assert!(is_newer_version("0.4.0", "0.4.1"));
        assert!(is_newer_version("0.4.0", "v0.10.0"));
        assert!(is_newer_version("0.4.0-rc.1", "0.4.0"));
        assert!(is_newer_version("0.4.0-rc.1", "0.4.0-rc.2"));
        assert!(!is_newer_version("0.4.0", "0.4.0"));
        assert!(!is_newer_version("0.4.1", "0.4.0"));
        assert!(!is_newer_version("0.4.0", "0.4.0-rc.1"));
    }

    #[test]
    fn selects_canonical_desktop_asset_by_os_and_arch() {
        let assets = vec![
            ReleaseAssetInfo {
                name: "mpfm-v0.4.1-desktop-macos-aarch64.dmg".to_string(),
                download_url: "https://example.com/mac-arm.dmg".to_string(),
                size: 100,
            },
            ReleaseAssetInfo {
                name: "mpfm-v0.4.1-desktop-macos-x86_64.dmg".to_string(),
                download_url: "https://example.com/mac-x64.dmg".to_string(),
                size: 100,
            },
            ReleaseAssetInfo {
                name: "mpfm-v0.4.1-desktop-linux-x86_64.tar.gz".to_string(),
                download_url: "https://example.com/linux.tar.gz".to_string(),
                size: 100,
            },
            ReleaseAssetInfo {
                name: "mpfm-v0.4.1-desktop-linux-x86_64.deb".to_string(),
                download_url: "https://example.com/linux.deb".to_string(),
                size: 100,
            },
            ReleaseAssetInfo {
                name: "mpfm-v0.4.1-desktop-linux-x86_64.rpm".to_string(),
                download_url: "https://example.com/linux.rpm".to_string(),
                size: 100,
            },
            ReleaseAssetInfo {
                name: "mpfm-v0.4.1-desktop-windows-x86_64.zip".to_string(),
                download_url: "https://example.com/win.zip".to_string(),
                size: 100,
            },
            ReleaseAssetInfo {
                name: "mpfm-v0.4.1-desktop-windows-x86_64-setup.exe".to_string(),
                download_url: "https://example.com/win-setup.exe".to_string(),
                size: 100,
            },
        ];

        assert_eq!(
            select_desktop_asset(&assets, "0.4.1", "macos", "aarch64", "dmg")
                .map(|a| a.name)
                .as_deref(),
            Some("mpfm-v0.4.1-desktop-macos-aarch64.dmg")
        );
        assert_eq!(
            select_desktop_asset(&assets, "0.4.1", "linux", "x86_64", "tar.gz")
                .map(|a| a.name)
                .as_deref(),
            Some("mpfm-v0.4.1-desktop-linux-x86_64.tar.gz")
        );
        assert_eq!(
            select_desktop_asset(&assets, "0.4.1", "linux", "x86_64", "deb")
                .map(|a| a.name)
                .as_deref(),
            Some("mpfm-v0.4.1-desktop-linux-x86_64.deb")
        );
        assert_eq!(
            select_desktop_asset(&assets, "0.4.1", "linux", "x86_64", "rpm")
                .map(|a| a.name)
                .as_deref(),
            Some("mpfm-v0.4.1-desktop-linux-x86_64.rpm")
        );
        assert_eq!(
            select_desktop_asset(&assets, "0.4.1", "windows", "x86_64", "zip")
                .map(|a| a.name)
                .as_deref(),
            Some("mpfm-v0.4.1-desktop-windows-x86_64.zip")
        );
        assert_eq!(
            select_windows_installer_asset(&assets, "0.4.1", "x86_64")
                .map(|a| a.name)
                .as_deref(),
            Some("mpfm-v0.4.1-desktop-windows-x86_64-setup.exe")
        );
    }

    #[test]
    fn parses_sha256sums_lines_cleanly() {
        let sums = "\
# comment
0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  mpfm-v0.4.1-desktop-macos-aarch64.dmg
ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789 *dist/mpfm-v0.4.1-desktop-windows-x86_64.zip
";
        assert_eq!(
            parse_sha256sums(sums, "mpfm-v0.4.1-desktop-macos-aarch64.dmg").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            parse_sha256sums(sums, "mpfm-v0.4.1-desktop-windows-x86_64.zip").as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
        assert_eq!(parse_sha256sums(sums, "missing.dmg"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn detects_enclosing_macos_app_bundle() {
        let bundled =
            Path::new("/Applications/mpfm.app/Contents/MacOS/multi-protocol-file-manager");
        assert_eq!(
            detect_enclosing_macos_app(bundled).as_deref(),
            Some(Path::new("/Applications/mpfm.app"))
        );

        let dev_bin = Path::new("/Users/dev/mpfm/target/debug/multi-protocol-file-manager");
        assert_eq!(detect_enclosing_macos_app(dev_bin), None);
    }
}
