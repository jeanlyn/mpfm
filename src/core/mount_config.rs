use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::error::{Error, Result};
use crate::core::paths::{default_mount_root, mount_configs_path};

/// 挂载后端引擎类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MountBackendKind {
    /// 按平台自动选择最优零依赖后端（macOS: NFSv3, Linux: FUSE3, Windows: WebDAV）
    #[default]
    Auto,
    /// 自研纯 Rust 异步 NFSv3 + MOUNTv3 Loopback（macOS 默认，零驱动免 sudo）
    NfsLoopback,
    /// 自研纯 Rust Linux FUSE3（/dev/fuse + fusermount3）
    Fuse,
    /// 自研纯 Rust WebDAV Loopback（Windows 默认，配合 net use 映射盘符）
    WebDavLoopback,
}

impl MountBackendKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::NfsLoopback => "nfs_loopback",
            Self::Fuse => "fuse",
            Self::WebDavLoopback => "webdav_loopback",
        }
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "nfs" | "nfs3" | "nfs_loopback" => Some(Self::NfsLoopback),
            "fuse" | "fuse3" => Some(Self::Fuse),
            "webdav" | "webdav_loopback" => Some(Self::WebDavLoopback),
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_sub_prefix() -> String {
    "/".to_string()
}

fn default_dir_cache_ttl_secs() -> u64 {
    60
}

fn default_read_cache_max_mb() -> u64 {
    4096
}

/// 单个连接的持久化挂载配置（默认只读，防误删数据）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MountConfigEntry {
    pub connection_id: String,
    pub mount_name: String,
    #[serde(default)]
    pub mount_point: Option<PathBuf>,
    #[serde(default = "default_sub_prefix")]
    pub sub_prefix: String,
    /// 默认只读（true），按需由用户显式开启写入，避免在 Finder 中误删生产数据
    #[serde(default = "default_true")]
    pub read_only: bool,
    #[serde(default)]
    pub auto_mount: bool,
    #[serde(default = "default_true")]
    pub reveal_on_mount: bool,
    #[serde(default = "default_true")]
    pub ignore_os_junk: bool,
    #[serde(default)]
    pub backend: MountBackendKind,
    #[serde(default = "default_dir_cache_ttl_secs")]
    pub dir_cache_ttl_secs: u64,
    #[serde(default = "default_read_cache_max_mb")]
    pub read_cache_max_mb: u64,
}

impl MountConfigEntry {
    /// 基于连接 ID 与名称创建默认挂载配置（默认只读 + 拦截 OS 垃圾文件）
    pub fn default_for_connection(connection_id: impl Into<String>, connection_name: &str) -> Self {
        Self {
            connection_id: connection_id.into(),
            mount_name: sanitize_mount_name(connection_name),
            mount_point: None,
            sub_prefix: default_sub_prefix(),
            read_only: true,
            auto_mount: false,
            reveal_on_mount: true,
            ignore_os_junk: true,
            backend: MountBackendKind::Auto,
            dir_cache_ttl_secs: default_dir_cache_ttl_secs(),
            read_cache_max_mb: default_read_cache_max_mb(),
        }
    }

    /// 规范化子前缀路径：根为 `"/"`，子路径为 `"/a/b"`（无尾部斜杠）
    pub fn normalized_sub_prefix(&self) -> String {
        let trimmed = self.sub_prefix.trim().trim_matches('/');
        if trimmed.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", trimmed)
        }
    }

    /// 解析实际挂载点路径（若未显式配置，则使用 `<mount_root>/<sanitized_name>`）
    pub fn resolve_mount_point(&self, custom_root: Option<&Path>) -> Result<PathBuf> {
        if let Some(mp) = &self.mount_point {
            if !mp.as_os_str().is_empty() {
                return Ok(mp.clone());
            }
        }
        let root = match custom_root {
            Some(r) if !r.as_os_str().is_empty() => r.to_path_buf(),
            _ => default_mount_root().map_err(|e| Error::new_config(&e))?,
        };
        let safe_name = sanitize_mount_name(&self.mount_name);
        Ok(root.join(safe_name))
    }
}

/// 将连接名称清洗为安全的单级目录/卷标名称，防止路径穿越和跨平台非法字符
pub fn sanitize_mount_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_control()
            || matches!(
                ch,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
            )
        {
            out.push('-');
        } else {
            out.push(ch);
        }
    }
    let cleaned = out
        .trim_matches(|c: char| c == '.' || c == ' ' || c == '-')
        .to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "mpfm-mount".to_string()
    } else {
        // 限制长度防止路径过长
        cleaned.chars().take(64).collect()
    }
}

/// 判断路径是否为 Windows 盘符挂载目标（如 `M:` 或 `M:\`）
pub fn is_windows_drive_spec(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || (bytes.len() == 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
}

/// 严格校验目标挂载目录的安全性，杜绝覆盖用户现有数据或危险系统路径：
/// 1. 拒绝相对路径或含 `..` 的路径
/// 2. 拒绝根目录、用户主目录、常见系统目录
/// 3. 拒绝符号链接
/// 4. 若目录已存在，必须严格为空（不允许挂载到已有文件的目录，防止遮挡或误操作用户数据）
pub fn validate_mountpoint_safe_to_use(path: &Path) -> Result<()> {
    if is_windows_drive_spec(path) {
        let drive_letter = path
            .to_string_lossy()
            .chars()
            .next()
            .unwrap_or('C')
            .to_ascii_uppercase();
        if matches!(drive_letter, 'A' | 'B' | 'C') {
            return Err(Error::new_config(&format!(
                "不允许使用系统保留盘符 {}:",
                drive_letter
            )));
        }
        return Ok(());
    }

    if path.as_os_str().is_empty() {
        return Err(Error::new_config("挂载路径不能为空"));
    }
    if !path.is_absolute() {
        return Err(Error::new_config(&format!(
            "挂载路径必须为绝对路径: {}",
            path.display()
        )));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(Error::new_config(&format!(
                "挂载路径不能包含上级目录跳转 (..): {}",
                path.display()
            )));
        }
    }

    // 拒绝根目录与过浅系统目录
    if path.parent().is_none() {
        return Err(Error::new_config("禁止直接挂载到系统根目录"));
    }

    let normalized = path
        .to_string_lossy()
        .trim_end_matches(['/', '\\'])
        .to_string();
    const FORBIDDEN_PATHS: &[&str] = &[
        "",
        "/",
        "/Users",
        "/Volumes",
        "/System",
        "/Applications",
        "/Library",
        "/bin",
        "/sbin",
        "/usr",
        "/etc",
        "/var",
        "/tmp",
        "/private",
        "/home",
        "/root",
        "/mnt",
        "/media",
        "/opt",
        "/dev",
        "/proc",
        "/sys",
    ];
    if FORBIDDEN_PATHS
        .iter()
        .any(|p| p.eq_ignore_ascii_case(&normalized))
    {
        return Err(Error::new_config(&format!(
            "禁止挂载到系统关键目录: {}",
            path.display()
        )));
    }

    if let Some(home) = dirs::home_dir() {
        if path == home {
            return Err(Error::new_config("禁止直接挂载到用户主目录"));
        }
        // 禁止挂载到用户常见个人数据目录本身
        for sub in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Movies",
            "Music",
            "Library",
        ] {
            if path == home.join(sub) {
                return Err(Error::new_config(&format!(
                    "禁止直接挂载到个人数据目录: {}",
                    path.display()
                )));
            }
        }
    }

    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(Error::new_config(&format!(
                "挂载点不能是符号链接: {}",
                path.display()
            )));
        }
        if !meta.is_dir() {
            return Err(Error::new_config(&format!(
                "挂载路径已存在且不是目录: {}",
                path.display()
            )));
        }
        let mut entries = fs::read_dir(path)?;
        if entries.next().is_some() {
            return Err(Error::new_config(&format!(
                "为防止遮挡或误操作已有数据，目标挂载目录必须为空: {}",
                path.display()
            )));
        }
    }

    Ok(())
}

/// 准备挂载目录。返回 `Ok(true)` 表示本次由 MPFM 新建了该叶目录，`Ok(false)` 表示目录原先已存在（且为空）或是 Windows 盘符。
pub fn prepare_mountpoint_dir(path: &Path) -> Result<bool> {
    validate_mountpoint_safe_to_use(path)?;
    if is_windows_drive_spec(path) {
        return Ok(false);
    }
    if path.exists() {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::create_dir(path)?;
    Ok(true)
}

/// 仅在卸载完全确认后清理挂载点目录。
///
/// **数据安全铁律**：
/// - 绝不使用 `remove_dir_all`！
/// - 仅使用 `std::fs::remove_dir`，操作系统内核保证**只有目录严格为空时**才会移除；
///   若目录内有任何文件（哪怕意外未卸载或用户写入），内核将原子拒绝并返回 `ENOTEMPTY`，零误删风险。
pub fn cleanup_empty_mountpoint_dir(path: &Path, created_by_us: bool) {
    if !created_by_us || is_windows_drive_spec(path) {
        return;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            if let Err(err) = fs::remove_dir(path) {
                warn!(
                    "保留挂载目录 {:?}（非空或暂不可清理，确保不误删数据）: {}",
                    path, err
                );
            } else {
                debug!("已安全清理空挂载目录: {:?}", path);
            }
        }
        _ => {}
    }
}

fn in_process_mount_config_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn lock_file_path(config_path: &Path) -> PathBuf {
    let mut os = OsString::from(config_path.as_os_str());
    os.push(".lock");
    PathBuf::from(os)
}

fn with_mount_config_lock<T>(config_path: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    if let Some(parent) = config_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    let _in_proc = in_process_mount_config_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let lock_path = lock_file_path(config_path);
    let mut lock_opts = OpenOptions::new();
    lock_opts
        .create(true)
        .read(true)
        .write(true)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_opts.mode(0o600);
    }
    let lock_file = lock_opts.open(&lock_path)?;
    lock_file.lock()?;
    let res = f();
    let _ = lock_file.unlock();
    res
}

fn write_mounts_atomic(
    config_path: &Path,
    entries: &HashMap<String, MountConfigEntry>,
) -> Result<()> {
    if let Some(parent) = config_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut list: Vec<&MountConfigEntry> = entries.values().collect();
    list.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
    let json = serde_json::to_string_pretty(&list)?;

    let mut tmp_os = OsString::from(config_path.as_os_str());
    tmp_os.push(format!(".tmp.{}", Uuid::new_v4()));
    let tmp_path = PathBuf::from(tmp_os);

    let write_res = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, config_path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

/// 挂载配置持久化存储（支持桌面端与 CLI 跨进程安全并发读写）
pub struct MountConfigStore {
    config_path: PathBuf,
}

impl MountConfigStore {
    pub fn open_default() -> Result<Self> {
        let path = mount_configs_path().map_err(|e| Error::new_config(&e))?;
        Ok(Self { config_path: path })
    }

    pub fn new(config_path: PathBuf) -> Self {
        Self { config_path }
    }

    fn load_unlocked(
        config_path: &Path,
        strict: bool,
    ) -> Result<HashMap<String, MountConfigEntry>> {
        if !config_path.exists() {
            return Ok(HashMap::new());
        }
        let content = fs::read_to_string(config_path)?;
        if content.trim().is_empty() {
            return Ok(HashMap::new());
        }
        match serde_json::from_str::<Vec<MountConfigEntry>>(&content) {
            Ok(list) => Ok(list
                .into_iter()
                .map(|e| (e.connection_id.clone(), e))
                .collect()),
            Err(err) => {
                if strict {
                    Err(Error::new_config(&format!(
                        "解析挂载配置失败，已中止覆盖写入: {}",
                        err
                    )))
                } else {
                    warn!("解析 mounts.json 失败，回退空配置: {}", err);
                    Ok(HashMap::new())
                }
            }
        }
    }

    pub fn list_all(&self) -> Result<Vec<MountConfigEntry>> {
        let map = with_mount_config_lock(&self.config_path, || {
            Self::load_unlocked(&self.config_path, false)
        })?;
        let mut list: Vec<MountConfigEntry> = map.into_values().collect();
        list.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
        Ok(list)
    }

    pub fn get(&self, connection_id: &str) -> Result<Option<MountConfigEntry>> {
        let map = with_mount_config_lock(&self.config_path, || {
            Self::load_unlocked(&self.config_path, false)
        })?;
        Ok(map.get(connection_id).cloned())
    }

    pub fn upsert(&self, entry: MountConfigEntry) -> Result<()> {
        info!(
            "保存挂载配置: conn={} name={} read_only={}",
            entry.connection_id, entry.mount_name, entry.read_only
        );
        with_mount_config_lock(&self.config_path, || {
            let mut latest = Self::load_unlocked(&self.config_path, true)?;
            latest.insert(entry.connection_id.clone(), entry);
            write_mounts_atomic(&self.config_path, &latest)
        })
    }

    pub fn remove(&self, connection_id: &str) -> Result<bool> {
        with_mount_config_lock(&self.config_path, || {
            let mut latest = Self::load_unlocked(&self.config_path, true)?;
            let existed = latest.remove(connection_id).is_some();
            if existed {
                write_mounts_atomic(&self.config_path, &latest)?;
            }
            Ok(existed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn default_mount_config_is_read_only_and_ignores_os_junk() {
        let cfg = MountConfigEntry::default_for_connection("c1", "Prod S3 / Bucket:1");
        assert!(cfg.read_only, "default mount MUST be read-only for safety");
        assert!(cfg.ignore_os_junk);
        assert!(cfg.reveal_on_mount);
        assert!(!cfg.auto_mount);
        assert_eq!(cfg.mount_name, "Prod S3 - Bucket-1");
        assert_eq!(cfg.normalized_sub_prefix(), "/");
    }

    #[test]
    fn sanitize_mount_name_blocks_traversal_and_illegal_chars() {
        assert_eq!(sanitize_mount_name("../secret"), "secret");
        assert_eq!(sanitize_mount_name("..."), "mpfm-mount");
        assert_eq!(sanitize_mount_name("a/b\\c:d*e?f"), "a-b-c-d-e-f");
        assert_eq!(sanitize_mount_name("生产环境-S3"), "生产环境-S3");
    }

    #[test]
    fn validate_mountpoint_rejects_non_empty_and_system_dirs() {
        assert!(validate_mountpoint_safe_to_use(Path::new("/")).is_err());
        assert!(validate_mountpoint_safe_to_use(Path::new("/Users")).is_err());
        assert!(validate_mountpoint_safe_to_use(Path::new("relative/path")).is_err());
        assert!(validate_mountpoint_safe_to_use(Path::new("C:")).is_err());
        assert!(validate_mountpoint_safe_to_use(Path::new("M:")).is_ok());

        let tmp = TempDir::new().unwrap();
        let non_empty = tmp.path().join("has_data");
        fs::create_dir(&non_empty).unwrap();
        fs::write(non_empty.join("important.txt"), b"keep me").unwrap();

        assert!(
            validate_mountpoint_safe_to_use(&non_empty).is_err(),
            "must refuse non-empty directory to prevent hiding or risking user data"
        );

        let empty_dir = tmp.path().join("empty_mount");
        fs::create_dir(&empty_dir).unwrap();
        assert!(validate_mountpoint_safe_to_use(&empty_dir).is_ok());
    }

    #[test]
    fn cleanup_empty_mountpoint_never_deletes_non_empty_dir() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("mount_a");
        assert!(prepare_mountpoint_dir(&dir).unwrap());
        assert!(dir.is_dir());

        // Put a file inside: cleanup MUST leave both file and dir intact!
        let sentinel = dir.join("user_file.txt");
        fs::write(&sentinel, b"precious").unwrap();
        cleanup_empty_mountpoint_dir(&dir, true);
        assert!(sentinel.is_file(), "must NEVER delete user files!");

        // Once truly empty, cleanup removes only the empty dir created by us
        fs::remove_file(&sentinel).unwrap();
        cleanup_empty_mountpoint_dir(&dir, true);
        assert!(!dir.exists());
    }

    #[test]
    fn mount_config_store_atomic_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let store = MountConfigStore::new(tmp.path().join("mounts.json"));

        let mut cfg1 = MountConfigEntry::default_for_connection("conn-1", "Alpha");
        cfg1.sub_prefix = "data/2026/".to_string();
        assert_eq!(cfg1.normalized_sub_prefix(), "/data/2026");

        let mut cfg2 = MountConfigEntry::default_for_connection("conn-2", "Beta");
        cfg2.read_only = false;

        store.upsert(cfg1.clone()).unwrap();
        store.upsert(cfg2.clone()).unwrap();

        let all = store.list_all().unwrap();
        assert_eq!(all.len(), 2);
        assert!(store.get("conn-1").unwrap().unwrap().read_only);
        assert!(!store.get("conn-2").unwrap().unwrap().read_only);

        assert!(store.remove("conn-1").unwrap());
        assert_eq!(store.list_all().unwrap().len(), 1);
    }
}
