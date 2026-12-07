pub mod backend;
pub mod protocol_profile;
pub mod types;
pub mod vfs;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use futures_util::TryStreamExt;
use log::{info, warn};
use uuid::Uuid;

use crate::core::config::ConnectionConfig;
use crate::core::error::{Error, Result};
use crate::core::mount_config::{
    cleanup_empty_mountpoint_dir, prepare_mountpoint_dir, MountBackendKind, MountConfigEntry,
    MountConfigStore,
};
use crate::core::paths::{
    active_mounts_state_path, ensure_private_dir, mount_cache_dir, mount_spool_dir,
};
use crate::protocols;

use self::backend::{
    force_unmount_by_backend, mount_with_backend, resolve_effective_backend, RunningMount,
};
use self::protocol_profile::MountProtocolProfile;
use self::types::{ActiveMountInfo, ActiveMountStateRecord, MountStatus};
use self::vfs::path_norm::to_opendal_key;
use self::vfs::{VfsConfig, VfsEngine};

struct ManagedMount {
    mount_id: String,
    connection_id: String,
    connection_name: String,
    protocol_type: String,
    sub_prefix: String,
    read_only: bool,
    mounted_at: String,
    last_error: Option<String>,
    vfs: Arc<VfsEngine>,
    running: RunningMount,
}

impl ManagedMount {
    fn snapshot(&self) -> ActiveMountInfo {
        let metrics = self.vfs.metrics_snapshot();
        let status = if !self.running.is_alive() {
            MountStatus::Error
        } else if metrics.failed_uploads > 0 || !metrics.conflicts.is_empty() {
            MountStatus::Degraded
        } else if metrics.pending_uploads > 0 || metrics.active_uploads > 0 {
            MountStatus::Syncing
        } else {
            MountStatus::Mounted
        };

        ActiveMountInfo {
            mount_id: self.mount_id.clone(),
            connection_id: self.connection_id.clone(),
            connection_name: self.connection_name.clone(),
            protocol_type: self.protocol_type.clone(),
            mount_point: self.running.mount_point.clone(),
            backend: self.running.backend,
            read_only: self.read_only,
            sub_prefix: self.sub_prefix.clone(),
            status,
            last_error: self.last_error.clone(),
            mounted_at: self.mounted_at.clone(),
            metrics,
        }
    }

    fn state_record(&self) -> ActiveMountStateRecord {
        ActiveMountStateRecord {
            mount_id: self.mount_id.clone(),
            connection_id: self.connection_id.clone(),
            mount_point: self.running.mount_point.clone(),
            created_mount_dir: self.running.created_mount_dir,
            backend: self.running.backend,
            pid: std::process::id(),
            port: self.running.local_port,
            mounted_at: self.mounted_at.clone(),
        }
    }
}

/// 全局本地挂载生命周期管理器（桌面端与 CLI 共用）
pub struct MountManager {
    active: Mutex<HashMap<String, ManagedMount>>,
}

impl Default for MountManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MountManager {
    pub fn global() -> &'static MountManager {
        static INSTANCE: OnceLock<MountManager> = OnceLock::new();
        INSTANCE.get_or_init(MountManager::new)
    }

    pub fn new() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
        }
    }

    /// 应用启动时调用：检测并清理上次异常崩溃遗留的僵尸挂载点（只清理已死 PID 的记录，绝不删除非空目录）
    pub fn recover_stale_mounts_on_startup(&self) -> usize {
        let Ok(state_path) = active_mounts_state_path() else {
            return 0;
        };
        let records = load_state_records(&state_path);
        if records.is_empty() {
            return 0;
        }

        let mut kept = Vec::new();
        let mut cleaned = 0usize;
        let current_pid = std::process::id();

        for rec in records {
            if rec.pid != current_pid && is_process_alive(rec.pid) {
                kept.push(rec);
                continue;
            }
            info!(
                "检测到僵尸挂载残留 (pid={}, path={:?})，尝试安全卸载并清理空目录",
                rec.pid, rec.mount_point
            );
            if let Err(err) = force_unmount_by_backend(rec.backend, &rec.mount_point) {
                warn!("清理僵尸挂载 {:?} 失败: {}", rec.mount_point, err);
            }
            cleanup_empty_mountpoint_dir(&rec.mount_point, rec.created_mount_dir);
            cleaned += 1;
        }

        save_state_records(&state_path, &kept);
        cleaned
    }

    /// 列出所有活跃挂载快照
    pub fn list_active(&self) -> Vec<ActiveMountInfo> {
        let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        let mut list: Vec<ActiveMountInfo> = guard.values().map(|m| m.snapshot()).collect();
        list.sort_by_key(|a| a.connection_name.to_lowercase());
        list
    }

    /// 判断指定连接当前是否已挂载
    pub fn is_mounted(&self, connection_id: &str) -> bool {
        let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        guard.contains_key(connection_id)
    }

    pub fn get_active(&self, connection_id: &str) -> Option<ActiveMountInfo> {
        let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(connection_id).map(|m| m.snapshot())
    }

    /// 汇总全部活跃挂载中尚未上传完成的本地脏文件数量（用于退出前安全提示）
    pub fn total_pending_writes(&self) -> usize {
        let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .values()
            .map(|m| {
                let s = m.vfs.metrics_snapshot();
                s.pending_uploads + s.active_uploads + s.failed_uploads
            })
            .sum()
    }

    /// 挂载指定连接
    pub async fn mount_connection(
        &self,
        conn: &ConnectionConfig,
        cfg: MountConfigEntry,
        custom_root: Option<&Path>,
    ) -> Result<ActiveMountInfo> {
        // 1. 协议安全与能力检查（禁止本地 FS 自挂载死循环）
        let profile = MountProtocolProfile::for_protocol(&conn.protocol_type)?;
        let effective_backend = resolve_effective_backend(cfg.backend);

        // 2. 检查是否已挂载同一连接
        {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = guard.get(&conn.id) {
                return Err(Error::new_config(&format!(
                    "连接 \"{}\" 已挂载在 {}",
                    conn.name,
                    existing.running.mount_point.display()
                )));
            }
        }

        // 3. 解析并校验挂载点路径（Windows WebDAV 自动分配空闲盘符）
        let mount_point = resolve_target_mount_point(&cfg, effective_backend, custom_root)?;
        {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            if guard.values().any(|m| m.running.mount_point == mount_point) {
                return Err(Error::new_config(&format!(
                    "挂载路径已被其他连接占用: {}",
                    mount_point.display()
                )));
            }
        }

        // 4. 创建 OpenDAL Operator 并做轻量连通性预检（凭证错误快速失败，绝不卡死 Finder）
        let protocol = protocols::create_protocol(&conn.protocol_type, &conn.config)?;
        let operator = protocol.create_operator()?;
        let sub_prefix = cfg.normalized_sub_prefix();
        let probe_key = to_opendal_key(&sub_prefix, "/", true);
        let mut lister = operator
            .lister_with(&probe_key)
            .limit(1)
            .await
            .map_err(|e| Error::new_io(&format!("连接远端存储预检失败: {}", e)))?;
        let _ = lister
            .try_next()
            .await
            .map_err(|e| Error::new_io(&format!("验证远端目录访问失败: {}", e)))?;

        // 5. 校验挂载点为空并按需创建空目录
        let created_mount_dir = prepare_mountpoint_dir(&mount_point)?;

        // 6. 构建统一 VFS 引擎（L1 + L2 + L3）
        let cache_dir = mount_cache_dir().ok().map(|root| root.join(&conn.id));
        let spool_dir = mount_spool_dir().ok().map(|root| root.join(&conn.id));
        let vfs = Arc::new(VfsEngine::new(
            operator,
            VfsConfig {
                connection_id: conn.id.clone(),
                sub_prefix: sub_prefix.clone(),
                read_only: cfg.read_only,
                ignore_os_junk: cfg.ignore_os_junk,
                dir_cache_ttl: Duration::from_secs(cfg.dir_cache_ttl_secs.max(5)),
                read_cache_max_bytes: cfg.read_cache_max_mb.saturating_mul(1024 * 1024),
                read_cache_dir: cache_dir,
                write_spool_dir: spool_dir,
                profile,
            },
        ));

        // 7. 启动平台后端并挂载到操作系统
        let running = match mount_with_backend(
            effective_backend,
            vfs.clone(),
            mount_point.clone(),
            created_mount_dir,
        )
        .await
        {
            Ok(r) => r,
            Err(err) => {
                // 挂载失败时仅安全清理本次新建的空目录
                cleanup_empty_mountpoint_dir(&mount_point, created_mount_dir);
                return Err(err);
            }
        };

        let managed = ManagedMount {
            mount_id: Uuid::new_v4().to_string(),
            connection_id: conn.id.clone(),
            connection_name: conn.name.clone(),
            protocol_type: conn.protocol_type.clone(),
            sub_prefix,
            read_only: cfg.read_only,
            mounted_at: Utc::now().to_rfc3339(),
            last_error: None,
            vfs,
            running,
        };
        let info = managed.snapshot();

        {
            let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            guard.insert(conn.id.clone(), managed);
            self.persist_active_state_locked(&guard);
        }

        // 持久化本次挂载配置
        if let Ok(store) = MountConfigStore::open_default() {
            let _ = store.upsert(cfg.clone());
        }

        if cfg.reveal_on_mount {
            let _ = reveal_in_os_file_manager(&info.mount_point);
        }

        info!(
            "连接 \"{}\" 已成功挂载到 {:?} (backend={}, read_only={})",
            conn.name,
            info.mount_point,
            info.backend.display_name(),
            info.read_only
        );
        Ok(info)
    }

    /// 安全卸载指定连接：
    /// 1. 先排空本地写回队列（确保用户写入全部落盘远端）
    /// 2. 执行操作系统卸载
    /// 3. 仅在卸载成功后，使用 `remove_dir`（绝不使用 `remove_dir_all`）清理本次创建的空目录
    pub async fn unmount_connection(&self, connection_id: &str, force: bool) -> Result<()> {
        let managed = {
            let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            guard.remove(connection_id)
        };
        let Some(managed) = managed else {
            return Err(Error::new_not_found(&format!(
                "连接未处于挂载状态: {}",
                connection_id
            )));
        };

        // 1. 先刷盘所有本地待上传脏数据
        if let Err(err) = managed.vfs.flush_all().await {
            if !force {
                // 回滚放回活跃表，绝不静默丢失用户未上传文件
                let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
                guard.insert(connection_id.to_string(), managed);
                return Err(Error::new_io(&format!(
                    "仍有文件尚未完成上传，已中止卸载以避免数据丢失: {}",
                    err
                )));
            }
            warn!(
                "强制卸载 {} 时存在未上传完成的文件（已保留本地暂存）: {}",
                connection_id, err
            );
        }

        let mp = managed.running.mount_point.clone();
        let created_dir = managed.running.created_mount_dir;

        // 2. 卸载操作系统挂载点并停止后台服务端；若非强制卸载遇 busy，放回活跃表以支持后续重试/强制弹出！
        let mut managed = managed;
        if let Err(err) = managed.running.try_unmount_and_stop(force).await {
            if !force {
                let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
                guard.insert(connection_id.to_string(), managed);
            }
            return Err(err);
        }

        // 3. 仅卸载成功后才安全清理空目录
        cleanup_empty_mountpoint_dir(&mp, created_dir);

        {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            self.persist_active_state_locked(&guard);
        }

        info!("已安全卸载连接 {} ({:?})", connection_id, mp);
        Ok(())
    }

    /// 按连接 ID 或挂载点路径查找并卸载（供 CLI `umount` 使用）：
    /// - 仅操作当前进程或 `active-mounts.json` 中确认归属 MPFM 的挂载点，绝不盲目卸载无关系统卷
    /// - 若目标正由另一个存活的 MPFM 进程托管，非 `--force` 时拒绝绕过其写回队列，保护未刷盘数据
    pub async fn unmount_by_id_or_path(&self, id_or_path: &str, force: bool) -> Result<()> {
        let target_conn_id = {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            if guard.contains_key(id_or_path) {
                Some(id_or_path.to_string())
            } else {
                let needle = Path::new(id_or_path);
                guard
                    .iter()
                    .find(|(_, m)| m.running.mount_point == needle)
                    .map(|(cid, _)| cid.clone())
            }
        };

        if let Some(cid) = target_conn_id {
            return self.unmount_connection(&cid, force).await;
        }

        // 仅在 active-mounts.json 中查找经 MPFM 登记的跨进程挂载记录
        let state_path = active_mounts_state_path().map_err(|e| Error::new_config(&e))?;
        self.unmount_external_record_in_state(&state_path, id_or_path, force)
    }

    fn unmount_external_record_in_state(
        &self,
        state_path: &Path,
        id_or_path: &str,
        force: bool,
    ) -> Result<()> {
        let records = load_state_records(state_path);
        let needle_path = Path::new(id_or_path);
        let Some(pos) = records
            .iter()
            .position(|r| r.connection_id == id_or_path || r.mount_point == needle_path)
        else {
            return Err(Error::new_not_found(&format!(
                "未找到由 MPFM 管理的活跃挂载: {}（为防止误卸载无关卷，仅允许卸载 MPFM 登记的挂载点）",
                id_or_path
            )));
        };

        let rec = records[pos].clone();
        let owner_alive = rec.pid != std::process::id() && is_process_alive(rec.pid);
        if owner_alive && !force {
            return Err(Error::new_config(&format!(
                "挂载 {:?} 正由运行中的 MPFM 进程 (PID {}) 管理；为避免绕过写回队列导致数据丢失，请在该应用/托盘中安全弹出，或传入 --force 强制断开",
                rec.mount_point, rec.pid
            )));
        }

        match resolve_effective_backend(rec.backend) {
            MountBackendKind::NfsLoopback => {
                backend::nfs_loopback::invoke_os_unmount_nfs(&rec.mount_point, force)?;
            }
            MountBackendKind::Fuse => {
                backend::fuse_linux::invoke_os_unmount_fuse(&rec.mount_point, force)?;
            }
            MountBackendKind::WebDavLoopback => {
                backend::webdav_loopback::invoke_os_unmount_webdav(&rec.mount_point, force)?;
            }
            MountBackendKind::Auto => {}
        }
        cleanup_empty_mountpoint_dir(&rec.mount_point, rec.created_mount_dir);

        let remaining: Vec<ActiveMountStateRecord> = records
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| *idx != pos)
            .map(|(_, r)| r)
            .collect();
        save_state_records(state_path, &remaining);
        Ok(())
    }

    /// 卸载全部活跃挂载（用于退出应用或菜单栏“全部安全弹出”）
    pub async fn unmount_all(&self, force: bool) -> Vec<(String, String)> {
        let ids: Vec<String> = {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            guard.keys().cloned().collect()
        };
        let mut errors = Vec::new();
        for id in ids {
            if let Err(err) = self.unmount_connection(&id, force).await {
                errors.push((id, err.to_string()));
            }
        }
        errors
    }

    /// 手动刷新某个已挂载连接的元数据缓存
    pub fn refresh_mount_cache(&self, connection_id: &str) {
        let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(m) = guard.get(connection_id) {
            m.vfs.invalidate_all_meta();
        }
    }

    /// 立即刷盘某个连接的写回队列
    pub async fn flush_mount(&self, connection_id: &str) -> Result<()> {
        let vfs = {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            guard.get(connection_id).map(|m| m.vfs.clone())
        };
        let Some(vfs) = vfs else {
            return Ok(());
        };
        vfs.flush_all()
            .await
            .map_err(|e| Error::new_io(&e.to_string()))
    }

    /// 重试某个连接上传失败的写回项
    pub async fn retry_failed_uploads(&self, connection_id: &str) -> Result<()> {
        let vfs = {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            guard.get(connection_id).map(|m| m.vfs.clone())
        };
        let Some(vfs) = vfs else {
            return Ok(());
        };
        vfs.retry_failed_uploads()
            .await
            .map_err(|e| Error::new_io(&e.to_string()))
    }

    pub fn dismiss_conflict(&self, connection_id: &str, conflict_path: &str) {
        let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(m) = guard.get(connection_id) {
            m.vfs.dismiss_conflict(conflict_path);
        }
    }

    /// 清理全部挂载读缓存（包含活跃引擎内存+磁盘缓存及离线缓存目录中的 `.chk` 文件）
    pub fn clear_all_read_caches(&self) -> Result<u64> {
        {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            for m in guard.values() {
                m.vfs.clear_read_cache();
            }
        }
        let mut freed = 0u64;
        if let Ok(cache_root) = mount_cache_dir() {
            freed += remove_chk_files_recursive(&cache_root);
        }
        Ok(freed)
    }

    /// 统计磁盘读缓存总占用字节数
    pub fn total_disk_cache_bytes(&self) -> u64 {
        let Ok(cache_root) = mount_cache_dir() else {
            return 0;
        };
        dir_chk_bytes_recursive(&cache_root)
    }

    fn persist_active_state_locked(&self, guard: &HashMap<String, ManagedMount>) {
        let Ok(state_path) = active_mounts_state_path() else {
            return;
        };
        let current_pid = std::process::id();
        // 保留其他存活进程（例如独立 CLI 进程）的挂载记录
        let mut merged: Vec<ActiveMountStateRecord> = load_state_records(&state_path)
            .into_iter()
            .filter(|r| r.pid != current_pid && is_process_alive(r.pid))
            .collect();
        for m in guard.values() {
            merged.push(m.state_record());
        }
        save_state_records(&state_path, &merged);
    }
}

fn resolve_target_mount_point(
    cfg: &MountConfigEntry,
    effective_backend: MountBackendKind,
    custom_root: Option<&Path>,
) -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if effective_backend == MountBackendKind::WebDavLoopback && cfg.mount_point.is_none() {
            return backend::webdav_loopback::pick_free_windows_drive();
        }
    }
    let _ = effective_backend;
    cfg.resolve_mount_point(custom_root)
}

/// 在系统文件管理器（macOS Finder / Windows Explorer / Linux xdg-open）中打开挂载目录
pub fn reveal_in_os_file_manager(path: &Path) -> Result<()> {
    if !path.exists() {
        return Err(Error::new_not_found(&format!(
            "挂载目录不存在或已卸载: {}",
            path.display()
        )));
    }

    #[cfg(target_os = "macos")]
    {
        // 使用绝对路径 `/usr/bin/open` 并显式指定 `-a Finder`，确保从后台菜单栏点击时也能可靠打开目录并把 Finder 唤起到前台
        let open_bin = if Path::new("/usr/bin/open").exists() {
            "/usr/bin/open"
        } else {
            "open"
        };
        let output = Command::new(open_bin)
            .args(["-a", "Finder"])
            .arg(path)
            .output()
            .map_err(|e| Error::new_io(&format!("在 Finder 中打开失败: {}", e)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(Error::new_io(&format!(
                "在 Finder 中打开 {} 失败: {}",
                path.display(),
                if stderr.is_empty() {
                    format!("exit status {}", output.status)
                } else {
                    stderr
                }
            )));
        }
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer")
            .arg(path)
            .spawn()
            .map_err(|e| Error::new_io(&format!("在资源管理器中打开失败: {}", e)))?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|e| Error::new_io(&format!("在文件管理器中打开失败: {}", e)))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = path;
        Ok(())
    }
}

fn load_state_records(path: &Path) -> Vec<ActiveMountStateRecord> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

fn save_state_records(path: &Path, records: &[ActiveMountStateRecord]) {
    if let Some(parent) = path.parent() {
        let _ = ensure_private_dir(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(records) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error().raw_os_error();
        err == Some(libc::EPERM)
    }
    #[cfg(target_os = "windows")]
    {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        const ERROR_ACCESS_DENIED: i32 = 5;

        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(
                dw_desired_access: u32,
                b_inherit_handle: i32,
                dw_process_id: u32,
            ) -> *mut std::ffi::c_void;
            fn GetExitCodeProcess(h_process: *mut std::ffi::c_void, lp_exit_code: *mut u32) -> i32;
            fn CloseHandle(h_object: *mut std::ffi::c_void) -> i32;
        }

        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return std::io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED);
            }
            let mut exit_code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut exit_code);
            let _ = CloseHandle(handle);
            ok != 0 && exit_code == STILL_ACTIVE
        }
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        // 未知平台采取保守策略：宁可假设进程存活，也绝不误卸其他实例活跃卷
        let _ = pid;
        true
    }
}

fn dir_chk_bytes_recursive(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += dir_chk_bytes_recursive(&p);
        } else if p.extension().and_then(|e| e.to_str()) == Some("chk") {
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    total
}

fn remove_chk_files_recursive(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut freed = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            freed += remove_chk_files_recursive(&p);
        } else if p.extension().and_then(|e| e.to_str()) == Some("chk") {
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if fs::remove_file(&p).is_ok() {
                freed += len;
            }
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn state_records_roundtrip_and_chk_cleanup_preserves_other_files() {
        let tmp = TempDir::new().unwrap();
        let state_file = tmp.path().join("active-mounts.json");
        let rec = ActiveMountStateRecord {
            mount_id: "m1".to_string(),
            connection_id: "c1".to_string(),
            mount_point: tmp.path().join("mp"),
            created_mount_dir: true,
            backend: MountBackendKind::NfsLoopback,
            pid: std::process::id(),
            port: Some(12345),
            mounted_at: "2026-12-04T00:00:00Z".to_string(),
        };
        save_state_records(&state_file, &[rec]);
        let loaded = load_state_records(&state_file);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].port, Some(12345));

        // Only .chk files should be removed by cache cleanup, never user files
        let cache_sub = tmp.path().join("cache/c1");
        fs::create_dir_all(&cache_sub).unwrap();
        fs::write(cache_sub.join("abc.chk"), b"12345").unwrap();
        fs::write(cache_sub.join("keep.txt"), b"do not touch").unwrap();
        assert_eq!(dir_chk_bytes_recursive(tmp.path()), 5);
        assert_eq!(remove_chk_files_recursive(tmp.path()), 5);
        assert!(!cache_sub.join("abc.chk").exists());
        assert!(cache_sub.join("keep.txt").is_file());
    }

    #[tokio::test]
    async fn busy_unmount_keeps_mount_registered_so_force_retry_succeeds() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let remote = TempDir::new().unwrap();
        let mp_dir = TempDir::new().unwrap();
        let mp = mp_dir.path().join("busy_vol");
        fs::create_dir(&mp).unwrap();

        let op = opendal::Operator::new(
            opendal::services::Fs::default().root(&remote.path().to_string_lossy()),
        )
        .unwrap()
        .finish();
        let vfs = Arc::new(VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "busy-conn".to_string(),
                sub_prefix: "/".to_string(),
                read_only: true,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                read_cache_max_bytes: 1024 * 1024,
                read_cache_dir: None,
                write_spool_dir: None,
                profile: MountProtocolProfile::for_test_backend(),
            },
        ));

        let (sd_tx, sd_rx) = tokio::sync::oneshot::channel();
        let (fl_tx, fl_rx) = tokio::sync::oneshot::channel();
        let srv_task = tokio::spawn(async move {
            let _ = sd_rx.await;
        });
        let fl_task = tokio::spawn(async move {
            let _ = fl_rx.await;
        });

        let force_called = Arc::new(AtomicBool::new(false));
        let fc = force_called.clone();
        let unmount_fn = Box::new(move |force: bool| {
            if !force {
                Err(Error::new_io("Resource busy"))
            } else {
                fc.store(true, Ordering::SeqCst);
                Ok(())
            }
        });

        let running = RunningMount::new(
            MountBackendKind::NfsLoopback,
            mp.clone(),
            true,
            Some(41234),
            sd_tx,
            fl_tx,
            unmount_fn,
            srv_task,
            fl_task,
        );

        let mgr = MountManager::new();
        {
            let mut guard = mgr.active.lock().unwrap();
            guard.insert(
                "busy-conn".to_string(),
                ManagedMount {
                    mount_id: "m-busy".to_string(),
                    connection_id: "busy-conn".to_string(),
                    connection_name: "BusyVol".to_string(),
                    protocol_type: "s3".to_string(),
                    sub_prefix: "/".to_string(),
                    read_only: true,
                    mounted_at: "2026-12-04T00:00:00Z".to_string(),
                    last_error: None,
                    vfs,
                    running,
                },
            );
        }

        // First unmount (force=false) returns busy, mount MUST remain registered
        assert!(mgr.unmount_connection("busy-conn", false).await.is_err());
        assert!(
            mgr.is_mounted("busy-conn"),
            "mount must stay registered after busy error so retry works"
        );

        // Second unmount (force=true) succeeds and cleans empty dir
        mgr.unmount_connection("busy-conn", true).await.unwrap();
        assert!(force_called.load(Ordering::SeqCst));
        assert!(!mgr.is_mounted("busy-conn"));
        assert!(!mp.exists());
    }

    #[test]
    fn external_umount_rejects_untracked_paths_and_alive_owner_without_force() {
        let tmp = TempDir::new().unwrap();
        let state_file = tmp.path().join("active-mounts.json");
        let untracked = tmp.path().join("unrelated_dir");
        fs::create_dir(&untracked).unwrap();

        let mgr = MountManager::new();
        // Untracked path must be rejected (never blindly unmounted)
        assert!(mgr
            .unmount_external_record_in_state(&state_file, &untracked.to_string_lossy(), false)
            .is_err());

        // Current process PID is alive; simulate another alive owner by recording PID 1 on Unix
        #[cfg(unix)]
        {
            let mp = tmp.path().join("owned_mp");
            fs::create_dir(&mp).unwrap();
            let rec = ActiveMountStateRecord {
                mount_id: "m2".to_string(),
                connection_id: "conn-owned".to_string(),
                mount_point: mp.clone(),
                created_mount_dir: false,
                backend: MountBackendKind::NfsLoopback,
                pid: 1, // init/launchd PID is guaranteed alive and != current pid
                port: Some(12345),
                mounted_at: "2026-12-04T00:00:00Z".to_string(),
            };
            save_state_records(&state_file, &[rec]);
            let err = mgr
                .unmount_external_record_in_state(&state_file, "conn-owned", false)
                .unwrap_err();
            assert!(err.to_string().contains("PID 1"));
        }
    }
}
