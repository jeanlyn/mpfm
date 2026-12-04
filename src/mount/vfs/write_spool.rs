use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use log::{debug, info, warn};
use opendal::{ErrorKind, Operator};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::core::paths::ensure_private_dir;
use crate::mount::types::MountConflict;
use crate::mount::vfs::noise_filter::is_atomic_save_temp_name;
use crate::mount::vfs::path_norm::{split_vfs_parent, to_opendal_key};
use crate::mount::vfs::{map_opendal_err, VfsError, VfsResult};

#[derive(Debug, Clone)]
pub struct SpoolMetadata {
    pub size: u64,
    pub mtime_secs: u64,
    pub dirty: bool,
    pub existed_remotely: bool,
}

#[derive(Debug)]
struct SpoolEntry {
    local_file: PathBuf,
    size: u64,
    mtime_secs: u64,
    baseline_etag: Option<String>,
    existed_remotely: bool,
    dirty: bool,
    uploading: bool,
    generation: u64,
    last_write_at: Instant,
    debounce: Duration,
    last_error: Option<String>,
}

struct SpoolState {
    entries: HashMap<String, SpoolEntry>,
    conflicts: Vec<MountConflict>,
}

impl Default for SpoolState {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            conflicts: Vec::new(),
        }
    }
}

/// L3 本地写回暂存队列：
/// - 支持任意随机写 / truncate（弥合 S3 不支持随机写的语义差异）
/// - 支持编辑器原子保存（写 `.sb-*` / `*.tmp` -> `rename` 覆盖正式文件）合并为单次上传
/// - 上传前做 ETag 版本冲突校验，冲突时另存 `.conflict-<ts>` 绝不静默覆盖远端数据
pub struct WriteBackSpool {
    spool_dir: PathBuf,
    sub_prefix: String,
    write_debounce: Duration,
    atomic_save_debounce: Duration,
    state: Mutex<SpoolState>,
}

impl WriteBackSpool {
    pub fn new(
        spool_dir: PathBuf,
        sub_prefix: String,
        write_debounce: Duration,
        atomic_save_debounce: Duration,
    ) -> VfsResult<Self> {
        ensure_private_dir(&spool_dir)
            .map_err(|e| VfsError::Io(format!("创建写回暂存目录失败: {}", e)))?;
        Ok(Self {
            spool_dir,
            sub_prefix,
            write_debounce,
            atomic_save_debounce,
            state: Mutex::new(SpoolState::default()),
        })
    }

    fn debounce_for_path(&self, vfs_path: &str) -> Duration {
        let (_, name) = split_vfs_parent(vfs_path);
        if is_atomic_save_temp_name(&name) {
            self.atomic_save_debounce
        } else {
            self.write_debounce
        }
    }

    fn alloc_spool_file(&self) -> PathBuf {
        self.spool_dir.join(format!("{}.spool", Uuid::new_v4()))
    }

    /// 查询某路径是否正处于本地暂存区（供 read / getattr 优先读取本地最新写入）
    pub fn get_meta(&self, vfs_path: &str) -> Option<SpoolMetadata> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries.get(vfs_path).map(|e| SpoolMetadata {
            size: e.size,
            mtime_secs: e.mtime_secs,
            dirty: e.dirty,
            existed_remotely: e.existed_remotely,
        })
    }

    /// 列出属于某个父目录且尚未上传到远端的本地暂存子文件（确保 readdir 立即可见新建文件）
    pub fn list_pending_children(&self, parent_dir: &str) -> Vec<(String, SpoolMetadata)> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        for (path, entry) in &st.entries {
            let (parent, name) = split_vfs_parent(path);
            if parent == parent_dir && !name.is_empty() {
                out.push((
                    name,
                    SpoolMetadata {
                        size: entry.size,
                        mtime_secs: entry.mtime_secs,
                        dirty: entry.dirty,
                        existed_remotely: entry.existed_remotely,
                    },
                ));
            }
        }
        out
    }

    /// 从本地暂存文件读取字节（read-your-own-writes）
    pub fn read_local(&self, vfs_path: &str, offset: u64, size: usize) -> Option<VfsResult<(Vec<u8>, bool)>> {
        let (local_file, total_size) = {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let entry = st.entries.get(vfs_path)?;
            (entry.local_file.clone(), entry.size)
        };
        if offset >= total_size || size == 0 {
            return Some(Ok((Vec::new(), offset >= total_size)));
        }
        let to_read = (total_size - offset).min(size as u64) as usize;
        let res = (|| -> std::io::Result<Vec<u8>> {
            let mut f = fs::File::open(&local_file)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0u8; to_read];
            let n = f.read(&mut buf)?;
            buf.truncate(n);
            Ok(buf)
        })();
        match res {
            Ok(data) => {
                let eof = offset.saturating_add(data.len() as u64) >= total_size;
                Some(Ok((data, eof)))
            }
            Err(e) => Some(Err(VfsError::Io(e.to_string()))),
        }
    }

    /// 在本地暂存区创建新的空文件（不立即打远端，等待写入完成或刷盘）
    pub fn create_new(&self, vfs_path: &str) -> VfsResult<SpoolMetadata> {
        let local_file = self.alloc_spool_file();
        fs::File::create(&local_file).map_err(|e| VfsError::Io(e.to_string()))?;
        let now = now_unix_secs();
        let debounce = self.debounce_for_path(vfs_path);

        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(old) = st.entries.remove(vfs_path) {
            let _ = fs::remove_file(&old.local_file);
        }
        st.entries.insert(
            vfs_path.to_string(),
            SpoolEntry {
                local_file,
                size: 0,
                mtime_secs: now,
                baseline_etag: None,
                existed_remotely: false,
                dirty: true,
                uploading: false,
                generation: 1,
                last_write_at: Instant::now(),
                debounce,
                last_error: None,
            },
        );
        Ok(SpoolMetadata {
            size: 0,
            mtime_secs: now,
            dirty: true,
            existed_remotely: false,
        })
    }

    /// 确保目标路径在本地暂存区已物化（若为远端已有文件且非全量截断，执行 Copy-on-Write 拉取基准内容）
    pub async fn ensure_materialized(
        &self,
        operator: &Operator,
        read_sem: &Arc<Semaphore>,
        vfs_path: &str,
        existed_remotely: bool,
        baseline_etag: Option<String>,
        truncate_zero: bool,
    ) -> VfsResult<()> {
        {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if st.entries.contains_key(vfs_path) {
                return Ok(());
            }
        }

        let local_file = self.alloc_spool_file();
        let initial_size = if existed_remotely && !truncate_zero {
            let key = to_opendal_key(&self.sub_prefix, vfs_path, false);
            let _permit = read_sem
                .acquire()
                .await
                .map_err(|_| VfsError::Io("read semaphore closed".into()))?;
            let bytes = operator
                .read(&key)
                .await
                .map_err(map_opendal_err)?
                .to_vec();
            fs::write(&local_file, &bytes).map_err(|e| VfsError::Io(e.to_string()))?;
            bytes.len() as u64
        } else {
            fs::File::create(&local_file).map_err(|e| VfsError::Io(e.to_string()))?;
            0
        };

        let debounce = self.debounce_for_path(vfs_path);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.entries.contains_key(vfs_path) {
            let _ = fs::remove_file(&local_file);
            return Ok(());
        }
        st.entries.insert(
            vfs_path.to_string(),
            SpoolEntry {
                local_file,
                size: initial_size,
                mtime_secs: now_unix_secs(),
                baseline_etag,
                existed_remotely,
                dirty: truncate_zero,
                uploading: false,
                generation: 1,
                last_write_at: Instant::now(),
                debounce,
                last_error: None,
            },
        );
        Ok(())
    }

    /// 对本地暂存文件执行随机偏移写入
    pub fn write_at(&self, vfs_path: &str, offset: u64, data: &[u8]) -> VfsResult<SpoolMetadata> {
        let local_file = {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.entries
                .get(vfs_path)
                .map(|e| e.local_file.clone())
                .ok_or(VfsError::NotFound)?
        };

        let new_len = (|| -> std::io::Result<u64> {
            let mut f = OpenOptions::new().read(true).write(true).open(&local_file)?;
            f.seek(SeekFrom::Start(offset))?;
            f.write_all(data)?;
            Ok(f.metadata()?.len())
        })()
        .map_err(|e| VfsError::Io(e.to_string()))?;

        let now = now_unix_secs();
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = st.entries.get_mut(vfs_path) {
            entry.size = new_len;
            entry.mtime_secs = now;
            entry.dirty = true;
            entry.generation = entry.generation.saturating_add(1);
            entry.last_write_at = Instant::now();
            entry.last_error = None;
            return Ok(SpoolMetadata {
                size: entry.size,
                mtime_secs: entry.mtime_secs,
                dirty: true,
                existed_remotely: entry.existed_remotely,
            });
        }
        Err(VfsError::NotFound)
    }

    /// 截断本地暂存文件大小
    pub fn truncate(&self, vfs_path: &str, new_size: u64) -> VfsResult<SpoolMetadata> {
        let local_file = {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.entries
                .get(vfs_path)
                .map(|e| e.local_file.clone())
                .ok_or(VfsError::NotFound)?
        };

        OpenOptions::new()
            .write(true)
            .open(&local_file)
            .and_then(|f| f.set_len(new_size))
            .map_err(|e| VfsError::Io(e.to_string()))?;

        let now = now_unix_secs();
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = st.entries.get_mut(vfs_path) {
            entry.size = new_size;
            entry.mtime_secs = now;
            entry.dirty = true;
            entry.generation = entry.generation.saturating_add(1);
            entry.last_write_at = Instant::now();
            entry.last_error = None;
            return Ok(SpoolMetadata {
                size: entry.size,
                mtime_secs: entry.mtime_secs,
                dirty: true,
                existed_remotely: entry.existed_remotely,
            });
        }
        Err(VfsError::NotFound)
    }

    /// 原子保存重命名合并：
    /// 若 `old_path` 仍在本地暂存区且尚未同步到远端，直接把本地 Spool 迁移到 `new_path`（仅上传一次到最终路径！）。
    /// 返回 `Ok(true)` 表示已完全在本地合并（无需对远端执行 old_path 的 copy/delete）；`Ok(false)` 表示调用方需执行远端 rename。
    pub fn try_coalesce_rename(
        &self,
        old_path: &str,
        new_path: &str,
        target_baseline_etag: Option<String>,
        target_existed_remotely: bool,
    ) -> bool {
        let new_debounce = self.debounce_for_path(new_path);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mut entry) = st.entries.remove(old_path) else {
            return false;
        };
        let was_local_only = !entry.existed_remotely;
        if let Some(replaced) = st.entries.remove(new_path) {
            let _ = fs::remove_file(&replaced.local_file);
        }
        entry.existed_remotely = target_existed_remotely;
        entry.baseline_etag = target_baseline_etag;
        entry.dirty = true;
        entry.generation = entry.generation.saturating_add(1);
        entry.last_write_at = Instant::now();
        entry.debounce = new_debounce;
        entry.last_error = None;
        st.entries.insert(new_path.to_string(), entry);
        was_local_only
    }

    /// 删除某个路径的本地暂存记录（若该文件仅在本地存在返回 `true`，无需远端 delete）
    pub fn remove_local(&self, vfs_path: &str) -> Option<bool> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries.remove(vfs_path).map(|old| {
            let _ = fs::remove_file(&old.local_file);
            !old.existed_remotely
        })
    }

    /// 收集所有达到防抖窗口且未在上传中的脏路径
    pub fn due_paths(&self) -> Vec<String> {
        let now = Instant::now();
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries
            .iter()
            .filter(|(_, e)| e.dirty && !e.uploading && now.duration_since(e.last_write_at) >= e.debounce)
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// 收集全部未完成上传的脏路径（用于退出前强制刷盘或手动同步）
    pub fn all_dirty_paths(&self) -> Vec<String> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries
            .iter()
            .filter(|(_, e)| e.dirty)
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// 重置失败项的错误信息以便立即重试
    pub fn retry_failed(&self) -> Vec<String> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut paths = Vec::new();
        for (p, e) in st.entries.iter_mut() {
            if e.last_error.is_some() {
                e.last_error = None;
                e.dirty = true;
                paths.push(p.clone());
            }
        }
        paths
    }

    pub fn dismiss_conflict(&self, conflict_path: &str) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.conflicts.retain(|c| c.conflict_path != conflict_path);
    }

    /// 返回 `(pending_uploads, active_uploads, failed_uploads, conflicts)`
    pub fn status_counts(&self) -> (usize, usize, usize, Vec<MountConflict>) {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let pending = st.entries.values().filter(|e| e.dirty && !e.uploading).count();
        let active = st.entries.values().filter(|e| e.uploading).count();
        let failed = st.entries.values().filter(|e| e.last_error.is_some()).count();
        (pending, active, failed, st.conflicts.clone())
    }

    /// 将单个路径从本地暂存区上传回写到远端（带 ETag 冲突检测与保护）
    pub async fn flush_path(
        &self,
        operator: &Operator,
        write_sem: &Arc<Semaphore>,
        vfs_path: &str,
    ) -> VfsResult<Option<String>> {
        let (local_file, generation, baseline_etag, existed_remotely) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let Some(entry) = st.entries.get_mut(vfs_path) else {
                return Ok(None);
            };
            if !entry.dirty || entry.uploading {
                return Ok(None);
            }
            entry.uploading = true;
            entry.last_error = None;
            (
                entry.local_file.clone(),
                entry.generation,
                entry.baseline_etag.clone(),
                entry.existed_remotely,
            )
        };

        let upload_res = self
            .upload_spool_file(
                operator,
                write_sem,
                vfs_path,
                &local_file,
                baseline_etag.as_deref(),
                existed_remotely,
            )
            .await;

        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match upload_res {
            Ok((new_etag, conflict_opt)) => {
                if let Some(conflict) = conflict_opt {
                    st.conflicts.push(conflict);
                }
                if let Some(entry) = st.entries.get_mut(vfs_path) {
                    entry.uploading = false;
                    entry.existed_remotely = true;
                    entry.baseline_etag = new_etag.clone();
                    if entry.generation == generation {
                        // 上传期间没有新写入：清理本地暂存文件释放磁盘空间
                        entry.dirty = false;
                        if let Some(done) = st.entries.remove(vfs_path) {
                            let _ = fs::remove_file(&done.local_file);
                        }
                    }
                }
                Ok(new_etag)
            }
            Err(err) => {
                if let Some(entry) = st.entries.get_mut(vfs_path) {
                    entry.uploading = false;
                    entry.last_error = Some(err.to_string());
                }
                Err(err)
            }
        }
    }

    async fn upload_spool_file(
        &self,
        operator: &Operator,
        write_sem: &Arc<Semaphore>,
        vfs_path: &str,
        local_file: &PathBuf,
        baseline_etag: Option<&str>,
        existed_remotely: bool,
    ) -> VfsResult<(Option<String>, Option<MountConflict>)> {
        let _permit = write_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("write semaphore closed".into()))?;

        let remote_key = to_opendal_key(&self.sub_prefix, vfs_path, false);

        // ETag 冲突检测：仅在打开已有远端文件且记录了基准 ETag 时检查远端是否已被他人修改
        let mut target_key = remote_key.clone();
        let mut conflict_record: Option<MountConflict> = None;

        if existed_remotely {
            if let Some(expected) = baseline_etag {
                match operator.stat(&remote_key).await {
                    Ok(remote_meta) => {
                        if let Some(current_etag) = remote_meta.etag() {
                            if current_etag != expected {
                                let conflict_vfs = build_conflict_path(vfs_path);
                                target_key = to_opendal_key(&self.sub_prefix, &conflict_vfs, false);
                                warn!(
                                    "检测到远端版本冲突 {} (期望 ETag={}, 当前={})，已另存为 {}",
                                    vfs_path, expected, current_etag, conflict_vfs
                                );
                                conflict_record = Some(MountConflict {
                                    remote_path: vfs_path.to_string(),
                                    conflict_path: conflict_vfs,
                                    detected_at: Utc::now().to_rfc3339(),
                                    message: "远端文件已被其他客户端修改，本地更改已另存为冲突副本以避免覆盖".to_string(),
                                });
                            }
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(err) => debug!("冲突检测 stat 失败，继续上传: {}", err),
                }
            }
        }

        // 流式分片写入 OpenDAL，避免大文件一次性全部读入内存
        let file_len = fs::metadata(local_file)
            .map_err(|e| VfsError::Io(e.to_string()))?
            .len();

        if file_len <= 4 * 1024 * 1024 {
            let bytes = fs::read(local_file).map_err(|e| VfsError::Io(e.to_string()))?;
            operator
                .write(&target_key, bytes)
                .await
                .map_err(map_opendal_err)?;
        } else {
            let mut writer = operator
                .writer(&target_key)
                .await
                .map_err(map_opendal_err)?;
            let mut f = fs::File::open(local_file).map_err(|e| VfsError::Io(e.to_string()))?;
            let mut buf = vec![0u8; 1024 * 1024];
            loop {
                let n = f.read(&mut buf).map_err(|e| VfsError::Io(e.to_string()))?;
                if n == 0 {
                    break;
                }
                writer
                    .write(buf[..n].to_vec())
                    .await
                    .map_err(map_opendal_err)?;
            }
            writer.close().await.map_err(map_opendal_err)?;
        }

        let new_etag = operator
            .stat(&target_key)
            .await
            .ok()
            .and_then(|m| m.etag().map(str::to_string));

        info!("挂载写回上传完成: {} ({} bytes)", target_key, file_len);
        Ok((new_etag, conflict_record))
    }

    /// 清理暂存区所有临时文件（仅在所有脏数据已确认回写或显式放弃后调用）
    pub fn cleanup_clean_files(&self) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let done_keys: Vec<String> = st
            .entries
            .iter()
            .filter(|(_, e)| !e.dirty && !e.uploading)
            .map(|(k, _)| k.clone())
            .collect();
        for k in done_keys {
            if let Some(old) = st.entries.remove(&k) {
                let _ = fs::remove_file(&old.local_file);
            }
        }
    }
}

pub fn build_conflict_path(vfs_path: &str) -> String {
    let ts = Utc::now().format("%Y%m%d-%H%M%S");
    let (parent, name) = split_vfs_parent(vfs_path);
    let conflict_name = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{}.conflict-{}.{}", stem, ts, ext),
        _ => format!("{}.conflict-{}", name, ts),
    };
    if parent == "/" {
        format!("/{}", conflict_name)
    } else {
        format!("{}/{}", parent, conflict_name)
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal::services::Fs;
    use tempfile::TempDir;

    #[tokio::test]
    async fn atomic_save_temp_rename_coalesces_into_single_upload() {
        let remote = TempDir::new().unwrap();
        let spool_dir = TempDir::new().unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let write_sem = Arc::new(Semaphore::new(2));

        let spool = WriteBackSpool::new(
            spool_dir.path().to_path_buf(),
            "/".to_string(),
            Duration::from_millis(50),
            Duration::from_secs(5),
        )
        .unwrap();

        // Editor writes temp file `.sb-1234` then renames to `/report.txt`
        spool.create_new("/.sb-1234").unwrap();
        spool.write_at("/.sb-1234", 0, b"final content").unwrap();
        assert!(spool.try_coalesce_rename("/.sb-1234", "/report.txt", None, false));
        assert!(spool.get_meta("/.sb-1234").is_none());
        assert_eq!(spool.get_meta("/report.txt").unwrap().size, 13);

        spool.flush_path(&op, &write_sem, "/report.txt").await.unwrap();
        assert!(!remote.path().join(".sb-1234").exists());
        assert_eq!(
            fs::read(remote.path().join("report.txt")).unwrap(),
            b"final content"
        );
    }

    #[test]
    fn builds_readable_conflict_filename() {
        let p = build_conflict_path("/docs/budget.xlsx");
        assert!(p.starts_with("/docs/budget.conflict-"));
        assert!(p.ends_with(".xlsx"));
    }
}
