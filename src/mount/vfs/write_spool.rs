use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::BytesMut;
use chrono::Utc;
use futures_util::TryStreamExt;
use log::{debug, info, warn};
use opendal::{ErrorKind, Operator};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::core::paths::ensure_private_dir;
use crate::mount::types::{ActiveMountUpload, MountConflict};
use crate::mount::vfs::noise_filter::is_atomic_save_temp_name;
use crate::mount::vfs::path_norm::{split_vfs_parent, to_opendal_key};
use crate::mount::vfs::{map_opendal_err, VfsError, VfsResult};

const SPOOL_MANIFEST_FILE: &str = "spool-manifest.json";
const UPLOAD_STREAM_CHUNK_BYTES: usize = 1024 * 1024;
const MULTIPART_SPOOL_THRESHOLD: u64 = 8 * 1024 * 1024;
const MULTIPART_SPOOL_CHUNK_BYTES: usize = 8 * 1024 * 1024;
const MULTIPART_SPOOL_CONCURRENCY: usize = 4;

#[derive(Debug, Clone)]
pub struct SpoolMetadata {
    pub size: u64,
    pub mtime_secs: u64,
    pub dirty: bool,
    pub existed_remotely: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSpoolRecord {
    vfs_path: String,
    spool_file_name: String,
    size: u64,
    mtime_secs: u64,
    baseline_etag: Option<String>,
    existed_remotely: bool,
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
    uploaded_bytes: Arc<AtomicU64>,
    upload_started_at: Option<Instant>,
    generation: u64,
    last_write_at: Instant,
    debounce: Duration,
    last_error: Option<String>,
}

struct SpoolState {
    entries: HashMap<String, SpoolEntry>,
    conflicts: Vec<MountConflict>,
    upload_notify: Arc<Notify>,
}

impl Default for SpoolState {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            conflicts: Vec::new(),
            upload_notify: Arc::new(Notify::new()),
        }
    }
}

/// L3 本地写回暂存队列：
/// - 持久化 `spool-manifest.json`，崩溃或强退重挂后自动恢复所有未同步本地修改，绝不孤立丢失 `.spool`
/// - 支持等待进行中的后台上传完成后再刷盘/卸载，杜绝安全弹出腰斩上传
/// - S3 等支持条件写的后端优先走 `writer_with().if_match(etag)` 原子防覆盖，冲突自动另存副本
/// - 支持目录改名子树原子迁移，防止子文件写回旧路径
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

        let mut spool = Self {
            spool_dir,
            sub_prefix,
            write_debounce,
            atomic_save_debounce,
            state: Mutex::new(SpoolState::default()),
        };
        spool.restore_persisted_manifest();
        Ok(spool)
    }

    fn manifest_path(&self) -> PathBuf {
        self.spool_dir.join(SPOOL_MANIFEST_FILE)
    }

    /// 启动/重挂时从 `spool-manifest.json` 恢复未上传完成的本地暂存文件
    fn restore_persisted_manifest(&mut self) {
        let manifest_path = self.manifest_path();
        let Ok(content) = fs::read_to_string(&manifest_path) else {
            return;
        };
        let Ok(records) = serde_json::from_str::<Vec<PersistedSpoolRecord>>(&content) else {
            warn!(
                "解析写回暂存清单 {:?} 失败，保留磁盘文件以供排查",
                manifest_path
            );
            return;
        };
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut restored = 0usize;
        for rec in records {
            let local_file = self.spool_dir.join(&rec.spool_file_name);
            let Ok(meta) = fs::metadata(&local_file) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let actual_size = meta.len();
            let debounce = self.debounce_for_path(&rec.vfs_path);
            st.entries.insert(
                rec.vfs_path,
                SpoolEntry {
                    local_file,
                    size: actual_size,
                    mtime_secs: rec.mtime_secs,
                    baseline_etag: rec.baseline_etag,
                    existed_remotely: rec.existed_remotely,
                    dirty: true,
                    uploading: false,
                    uploaded_bytes: Arc::new(AtomicU64::new(0)),
                    upload_started_at: None,
                    generation: 1,
                    // 立即到期，重挂后尽快回写恢复
                    last_write_at: Instant::now()
                        .checked_sub(debounce)
                        .unwrap_or_else(Instant::now),
                    debounce,
                    last_error: None,
                },
            );
            restored += 1;
        }
        if restored > 0 {
            info!(
                "从 {:?} 恢复了 {} 个未完成的挂载写回暂存文件",
                manifest_path, restored
            );
        }
    }

    fn persist_manifest_locked(&self, st: &SpoolState) {
        let records: Vec<PersistedSpoolRecord> = st
            .entries
            .iter()
            .filter(|(_, e)| e.dirty || e.uploading)
            .filter_map(|(path, e)| {
                let file_name = e.local_file.file_name()?.to_str()?.to_string();
                Some(PersistedSpoolRecord {
                    vfs_path: path.clone(),
                    spool_file_name: file_name,
                    size: e.size,
                    mtime_secs: e.mtime_secs,
                    baseline_etag: e.baseline_etag.clone(),
                    existed_remotely: e.existed_remotely,
                })
            })
            .collect();

        let manifest_path = self.manifest_path();
        if records.is_empty() {
            let _ = fs::remove_file(&manifest_path);
            return;
        }
        let Ok(json) = serde_json::to_vec_pretty(&records) else {
            return;
        };
        let tmp = self
            .spool_dir
            .join(format!("{}.tmp.{}", SPOOL_MANIFEST_FILE, Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut f) = opts.open(&tmp) {
            if f.write_all(&json).is_ok() && f.sync_all().is_ok() {
                drop(f);
                let _ = fs::rename(&tmp, &manifest_path);
                return;
            }
        }
        let _ = fs::remove_file(&tmp);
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

    fn create_private_file(path: &Path) -> std::io::Result<fs::File> {
        let mut opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(path)
    }

    pub fn get_meta(&self, vfs_path: &str) -> Option<SpoolMetadata> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries.get(vfs_path).map(|e| SpoolMetadata {
            size: e.size,
            mtime_secs: e.mtime_secs,
            dirty: e.dirty,
            existed_remotely: e.existed_remotely,
        })
    }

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

    pub fn read_local(
        &self,
        vfs_path: &str,
        offset: u64,
        size: usize,
    ) -> Option<VfsResult<(Vec<u8>, bool)>> {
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

    pub fn create_new(&self, vfs_path: &str) -> VfsResult<SpoolMetadata> {
        let local_file = self.alloc_spool_file();
        Self::create_private_file(&local_file).map_err(|e| VfsError::Io(e.to_string()))?;
        let now = now_unix_secs();
        let debounce = self.debounce_for_path(vfs_path);

        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(old) = st.entries.remove(vfs_path) {
            if !old.uploading {
                let _ = fs::remove_file(&old.local_file);
            }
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
                uploaded_bytes: Arc::new(AtomicU64::new(0)),
                upload_started_at: None,
                generation: 1,
                last_write_at: Instant::now(),
                debounce,
                last_error: None,
            },
        );
        self.persist_manifest_locked(&st);
        Ok(SpoolMetadata {
            size: 0,
            mtime_secs: now,
            dirty: true,
            existed_remotely: false,
        })
    }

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
            let meta = operator.stat(&key).await.map_err(map_opendal_err)?;
            let remote_len = meta.content_length();
            let std_file =
                Self::create_private_file(&local_file).map_err(|e| VfsError::Io(e.to_string()))?;
            if remote_len > 0 {
                let mut async_file = tokio::fs::File::from_std(std_file);
                let stream_res: VfsResult<()> = async {
                    let reader = operator.reader(&key).await.map_err(map_opendal_err)?;
                    let mut stream = reader
                        .into_stream(0..remote_len)
                        .await
                        .map_err(map_opendal_err)?;
                    while let Some(chunk) = stream.try_next().await.map_err(map_opendal_err)? {
                        let bytes = chunk.to_bytes();
                        if !bytes.is_empty() {
                            async_file
                                .write_all(&bytes)
                                .await
                                .map_err(|e| VfsError::Io(e.to_string()))?;
                        }
                    }
                    async_file
                        .flush()
                        .await
                        .map_err(|e| VfsError::Io(e.to_string()))?;
                    Ok(())
                }
                .await;
                if let Err(err) = stream_res {
                    let _ = fs::remove_file(&local_file);
                    return Err(err);
                }
            }
            remote_len
        } else {
            Self::create_private_file(&local_file).map_err(|e| VfsError::Io(e.to_string()))?;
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
                uploaded_bytes: Arc::new(AtomicU64::new(0)),
                upload_started_at: None,
            },
        );
        if truncate_zero {
            self.persist_manifest_locked(&st);
        }
        Ok(())
    }

    pub fn write_at(&self, vfs_path: &str, offset: u64, data: &[u8]) -> VfsResult<SpoolMetadata> {
        let local_file = {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.entries
                .get(vfs_path)
                .map(|e| e.local_file.clone())
                .ok_or(VfsError::NotFound)?
        };

        let new_len = (|| -> std::io::Result<u64> {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&local_file)?;
            f.seek(SeekFrom::Start(offset))?;
            f.write_all(data)?;
            Ok(f.metadata()?.len())
        })()
        .map_err(|e| VfsError::Io(e.to_string()))?;

        let now = now_unix_secs();
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let meta = if let Some(entry) = st.entries.get_mut(vfs_path) {
            entry.size = new_len;
            entry.mtime_secs = now;
            entry.dirty = true;
            entry.generation = entry.generation.saturating_add(1);
            entry.last_write_at = Instant::now();
            entry.last_error = None;
            Some(SpoolMetadata {
                size: entry.size,
                mtime_secs: entry.mtime_secs,
                dirty: true,
                existed_remotely: entry.existed_remotely,
            })
        } else {
            None
        };
        if let Some(m) = meta {
            self.persist_manifest_locked(&st);
            return Ok(m);
        }
        Err(VfsError::NotFound)
    }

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
        let meta = if let Some(entry) = st.entries.get_mut(vfs_path) {
            entry.size = new_size;
            entry.mtime_secs = now;
            entry.dirty = true;
            entry.generation = entry.generation.saturating_add(1);
            entry.last_write_at = Instant::now();
            entry.last_error = None;
            Some(SpoolMetadata {
                size: entry.size,
                mtime_secs: entry.mtime_secs,
                dirty: true,
                existed_remotely: entry.existed_remotely,
            })
        } else {
            None
        };
        if let Some(m) = meta {
            self.persist_manifest_locked(&st);
            return Ok(m);
        }
        Err(VfsError::NotFound)
    }

    pub fn try_coalesce_rename(
        &self,
        old_path: &str,
        new_path: &str,
        target_baseline_etag: Option<String>,
        target_existed_remotely: bool,
    ) -> bool {
        let new_debounce = self.debounce_for_path(new_path);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st
            .entries
            .get(old_path)
            .map(|e| e.uploading)
            .unwrap_or(false)
        {
            return false;
        }
        let Some(mut entry) = st.entries.remove(old_path) else {
            return false;
        };
        let was_local_only = !entry.existed_remotely;
        if let Some(replaced) = st.entries.remove(new_path) {
            if !replaced.uploading {
                let _ = fs::remove_file(&replaced.local_file);
            }
        }
        entry.existed_remotely = target_existed_remotely;
        entry.baseline_etag = target_baseline_etag;
        entry.dirty = true;
        entry.generation = entry.generation.saturating_add(1);
        entry.last_write_at = Instant::now();
        entry.debounce = new_debounce;
        entry.last_error = None;
        st.entries.insert(new_path.to_string(), entry);
        self.persist_manifest_locked(&st);
        was_local_only
    }

    /// 等待指定目录前缀下所有正在上传中的任务完成（用于目录改名前避免写回旧路径）
    pub async fn wait_subtree_uploads_idle(&self, dir_prefix: &str) {
        let prefix_slash = if dir_prefix == "/" {
            "/".to_string()
        } else {
            format!("{}/", dir_prefix)
        };
        loop {
            let notify = {
                let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let any_uploading = st
                    .entries
                    .iter()
                    .any(|(p, e)| e.uploading && (p == dir_prefix || p.starts_with(&prefix_slash)));
                if !any_uploading {
                    return;
                }
                st.upload_notify.clone()
            };
            notify.notified().await;
        }
    }

    /// 目录改名时同步迁移该目录下所有待上传的子暂存文件，避免它们随后写回旧目录
    pub fn rename_subtree(&self, old_dir: &str, new_dir: &str) -> Vec<String> {
        let old_prefix = format!("{}/", old_dir);
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let matching: Vec<String> = st
            .entries
            .keys()
            .filter(|k| k.starts_with(&old_prefix))
            .cloned()
            .collect();
        if matching.is_empty() {
            return Vec::new();
        }
        let mut moved_new_paths = Vec::with_capacity(matching.len());
        for old_p in matching {
            if let Some(mut entry) = st.entries.remove(&old_p) {
                let suffix = &old_p[old_dir.len()..];
                let new_p = format!("{}{}", new_dir, suffix);
                entry.debounce = self.debounce_for_path(&new_p);
                entry.generation = entry.generation.saturating_add(1);
                entry.last_write_at = Instant::now();
                moved_new_paths.push(new_p.clone());
                st.entries.insert(new_p, entry);
            }
        }
        self.persist_manifest_locked(&st);
        moved_new_paths
    }

    pub fn remove_local(&self, vfs_path: &str) -> Option<bool> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let res = st.entries.remove(vfs_path).map(|old| {
            if !old.uploading {
                let _ = fs::remove_file(&old.local_file);
            }
            !old.existed_remotely
        });
        if res.is_some() {
            self.persist_manifest_locked(&st);
        }
        res
    }

    pub fn due_paths(&self) -> Vec<String> {
        let now = Instant::now();
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries
            .iter()
            .filter(|(_, e)| {
                e.dirty && !e.uploading && now.duration_since(e.last_write_at) >= e.debounce
            })
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// 收集全部未完成（含正在上传中）的路径，确保 `flush_all` 必须等待活跃上传完成
    pub fn all_pending_or_active_paths(&self) -> Vec<String> {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.entries
            .iter()
            .filter(|(_, e)| e.dirty || e.uploading)
            .map(|(p, _)| p.clone())
            .collect()
    }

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

    /// 返回 `(pending_uploads, active_uploads, failed_uploads, active_upload_items, conflicts)`
    pub fn status_counts(
        &self,
    ) -> (
        usize,
        usize,
        usize,
        Vec<ActiveMountUpload>,
        Vec<MountConflict>,
    ) {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let pending = st
            .entries
            .values()
            .filter(|e| e.dirty && !e.uploading)
            .count();
        let mut active_items = Vec::new();
        for (vfs_path, entry) in &st.entries {
            if entry.uploading {
                let uploaded = entry.uploaded_bytes.load(Ordering::Relaxed).min(entry.size);
                let elapsed = entry
                    .upload_started_at
                    .map(|t| t.elapsed().as_secs_f64())
                    .unwrap_or(0.0);
                let bytes_per_sec = if elapsed > 0.05 {
                    (uploaded as f64 / elapsed) as u64
                } else {
                    0
                };
                active_items.push(ActiveMountUpload {
                    vfs_path: vfs_path.clone(),
                    uploaded_bytes: uploaded,
                    total_bytes: entry.size,
                    bytes_per_sec,
                });
            }
        }
        active_items.sort_by(|a, b| a.vfs_path.cmp(&b.vfs_path));
        let active = active_items.len();
        let failed = st
            .entries
            .values()
            .filter(|e| e.last_error.is_some())
            .count();
        (pending, active, failed, active_items, st.conflicts.clone())
    }

    /// 将单个路径上传回写远端：
    /// - 若该路径已有后台上传正在进行，**等待该次上传完成**并复核结果（或继续上传更新一代写入），绝不提前返回成功！
    pub async fn flush_path(
        &self,
        operator: &Operator,
        write_sem: &Arc<Semaphore>,
        vfs_path: &str,
    ) -> VfsResult<Option<String>> {
        let mut last_etag: Option<String> = None;

        loop {
            let (
                local_file,
                generation,
                baseline_etag,
                existed_remotely,
                progress_counter,
                wait_notify,
            ) = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let Some(entry) = st.entries.get_mut(vfs_path) else {
                    return Ok(last_etag);
                };
                if entry.uploading {
                    // 关键修复：若正在上传，必须等待该上传结束而不是直接返回 Ok！
                    (
                        PathBuf::new(),
                        0,
                        None,
                        false,
                        entry.uploaded_bytes.clone(),
                        Some(st.upload_notify.clone()),
                    )
                } else if !entry.dirty {
                    if let Some(err) = &entry.last_error {
                        return Err(VfsError::Io(err.clone()));
                    }
                    return Ok(last_etag);
                } else {
                    entry.uploading = true;
                    entry.last_error = None;
                    entry.uploaded_bytes.store(0, Ordering::Relaxed);
                    entry.upload_started_at = Some(Instant::now());
                    (
                        entry.local_file.clone(),
                        entry.generation,
                        entry.baseline_etag.clone(),
                        entry.existed_remotely,
                        entry.uploaded_bytes.clone(),
                        None,
                    )
                }
            };

            if let Some(notify) = wait_notify {
                notify.notified().await;
                // 若刚才那次后台上传失败且标记了错误，及时把错误反馈给等待中的 flush/fsync/unmount
                let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = st.entries.get(vfs_path) {
                    if !entry.uploading {
                        if let Some(err) = &entry.last_error {
                            return Err(VfsError::Io(err.clone()));
                        }
                    }
                }
                continue;
            }

            let upload_res = self
                .upload_spool_file(
                    operator,
                    write_sem,
                    vfs_path,
                    &local_file,
                    baseline_etag.as_deref(),
                    existed_remotely,
                    &progress_counter,
                )
                .await;

            let (notify, should_continue, out_res) = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let notify = st.upload_notify.clone();
                let res = match upload_res {
                    Ok((new_etag, conflict_opt)) => {
                        if let Some(conflict) = conflict_opt {
                            st.conflicts.push(conflict);
                        }
                        last_etag = new_etag.clone();
                        let mut need_more = false;
                        if let Some(entry) = st.entries.get_mut(vfs_path) {
                            entry.uploading = false;
                            entry.upload_started_at = None;
                            entry.existed_remotely = true;
                            entry.baseline_etag = new_etag;
                            if entry.generation == generation {
                                entry.dirty = false;
                                if let Some(done) = st.entries.remove(vfs_path) {
                                    let _ = fs::remove_file(&done.local_file);
                                }
                            } else {
                                // 上传期间又发生了新的写入，继续再传最新一代
                                need_more = true;
                            }
                        }
                        self.persist_manifest_locked(&st);
                        (need_more, Ok(last_etag.clone()))
                    }
                    Err(err) => {
                        if let Some(entry) = st.entries.get_mut(vfs_path) {
                            entry.uploading = false;
                            entry.upload_started_at = None;
                            entry.last_error = Some(err.to_string());
                        }
                        self.persist_manifest_locked(&st);
                        (false, Err(err))
                    }
                };
                (notify, res.0, res.1)
            };
            notify.notify_waiters();

            if should_continue {
                continue;
            }
            return out_res;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_spool_file(
        &self,
        operator: &Operator,
        write_sem: &Arc<Semaphore>,
        vfs_path: &str,
        local_file: &Path,
        baseline_etag: Option<&str>,
        existed_remotely: bool,
        progress_counter: &Arc<AtomicU64>,
    ) -> VfsResult<(Option<String>, Option<MountConflict>)> {
        let _permit = write_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("write semaphore closed".into()))?;

        let remote_key = to_opendal_key(&self.sub_prefix, vfs_path, false);
        let file_len = fs::metadata(local_file)
            .map_err(|e| VfsError::Io(e.to_string()))?
            .len();

        // 1. 优先使用 OpenDAL 原子条件写入 (`writer_with().if_match(etag)`)，消除 S3 stat+write 竞态窗口
        if existed_remotely {
            if let Some(expected_etag) = baseline_etag {
                if operator.info().full_capability().write_with_if_match {
                    match write_local_file_conditional(
                        operator,
                        &remote_key,
                        local_file,
                        file_len,
                        Some(expected_etag),
                        progress_counter,
                    )
                    .await?
                    {
                        true => {
                            let new_etag = operator
                                .stat(&remote_key)
                                .await
                                .ok()
                                .and_then(|m| m.etag().map(str::to_string));
                            info!(
                                "挂载条件写回成功 (if_match): {} ({} bytes)",
                                remote_key, file_len
                            );
                            return Ok((new_etag, None));
                        }
                        false => {
                            // 远端已被他人修改：保存冲突副本，绝不覆盖远端新版本
                            let (conflict_vfs, conflict_key) = self.conflict_target(vfs_path);
                            warn!(
                                "原子条件写回检测到远端冲突 {} (if_match={})，已另存为 {}",
                                vfs_path, expected_etag, conflict_vfs
                            );
                            progress_counter.store(0, Ordering::Relaxed);
                            write_local_file_unconditional(
                                operator,
                                &conflict_key,
                                local_file,
                                file_len,
                                progress_counter,
                            )
                            .await?;
                            let conflict = MountConflict {
                                remote_path: vfs_path.to_string(),
                                conflict_path: conflict_vfs,
                                detected_at: Utc::now().to_rfc3339(),
                                message:
                                    "远端文件已被其他客户端修改，本地更改已另存为冲突副本以避免覆盖"
                                        .to_string(),
                            };
                            let new_etag = operator
                                .stat(&conflict_key)
                                .await
                                .ok()
                                .and_then(|m| m.etag().map(str::to_string));
                            return Ok((new_etag, Some(conflict)));
                        }
                    }
                } else {
                    // 不支持 if_match 的后端回退到 stat 校验，且非 NotFound 错误必须 fail-closed 中止上传
                    match operator.stat(&remote_key).await {
                        Ok(remote_meta) => {
                            if let Some(current_etag) = remote_meta.etag() {
                                if current_etag != expected_etag {
                                    let (conflict_vfs, conflict_key) =
                                        self.conflict_target(vfs_path);
                                    warn!(
                                        "检测到远端版本冲突 {} (期望 ETag={}, 当前={})，已另存为 {}",
                                        vfs_path, expected_etag, current_etag, conflict_vfs
                                    );
                                    progress_counter.store(0, Ordering::Relaxed);
                                    write_local_file_unconditional(
                                        operator,
                                        &conflict_key,
                                        local_file,
                                        file_len,
                                        progress_counter,
                                    )
                                    .await?;
                                    let conflict = MountConflict {
                                        remote_path: vfs_path.to_string(),
                                        conflict_path: conflict_vfs,
                                        detected_at: Utc::now().to_rfc3339(),
                                        message: "远端文件已被其他客户端修改，本地更改已另存为冲突副本以避免覆盖".to_string(),
                                    };
                                    let new_etag = operator
                                        .stat(&conflict_key)
                                        .await
                                        .ok()
                                        .and_then(|m| m.etag().map(str::to_string));
                                    return Ok((new_etag, Some(conflict)));
                                }
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::NotFound => {}
                        Err(err) => {
                            // 关键修复：检查冲突失败时绝不盲目覆盖，返回错误保留在暂存区等待重试
                            debug!("远端版本校验失败，已中止覆盖上传: {}", err);
                            return Err(map_opendal_err(err));
                        }
                    }
                }
            }
        }

        // 2. 常规流式/并发分片上传
        write_local_file_unconditional(
            operator,
            &remote_key,
            local_file,
            file_len,
            progress_counter,
        )
        .await?;
        let new_etag = operator
            .stat(&remote_key)
            .await
            .ok()
            .and_then(|m| m.etag().map(str::to_string));

        info!("挂载写回上传完成: {} ({} bytes)", remote_key, file_len);
        Ok((new_etag, None))
    }

    fn conflict_target(&self, vfs_path: &str) -> (String, String) {
        let conflict_vfs = build_conflict_path(vfs_path);
        let conflict_key = to_opendal_key(&self.sub_prefix, &conflict_vfs, false);
        (conflict_vfs, conflict_key)
    }
}

async fn write_local_file_conditional(
    operator: &Operator,
    remote_key: &str,
    local_file: &Path,
    file_len: u64,
    if_match_etag: Option<&str>,
    progress_counter: &Arc<AtomicU64>,
) -> VfsResult<bool> {
    let use_multipart =
        operator.info().full_capability().write_can_multi && file_len >= MULTIPART_SPOOL_THRESHOLD;
    let mut builder = operator.writer_with(remote_key);
    if let Some(etag) = if_match_etag {
        builder = builder.if_match(etag);
    }
    if use_multipart {
        builder = builder
            .chunk(MULTIPART_SPOOL_CHUNK_BYTES)
            .concurrent(MULTIPART_SPOOL_CONCURRENCY);
    }
    let mut writer = match builder.await {
        Ok(w) => w,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConditionNotMatch | ErrorKind::AlreadyExists
            ) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(map_opendal_err(err)),
    };

    let chunk_size = if use_multipart {
        MULTIPART_SPOOL_CHUNK_BYTES
    } else {
        UPLOAD_STREAM_CHUNK_BYTES
    };
    let write_res: std::result::Result<(), opendal::Error> = async {
        let mut f = tokio::fs::File::open(local_file).await.map_err(|e| {
            opendal::Error::new(ErrorKind::Unexpected, "open spool file").set_source(e)
        })?;
        let mut buf = BytesMut::with_capacity(chunk_size);
        loop {
            buf.clear();
            while buf.len() < chunk_size {
                let n = f.read_buf(&mut buf).await.map_err(|e| {
                    opendal::Error::new(ErrorKind::Unexpected, "read spool file").set_source(e)
                })?;
                if n == 0 {
                    break;
                }
            }
            if buf.is_empty() {
                break;
            }
            let chunk_bytes = buf.split().freeze();
            let written = chunk_bytes.len() as u64;
            writer.write(chunk_bytes).await?;
            progress_counter.fetch_add(written, Ordering::Relaxed);
        }
        writer.close().await?;
        Ok(())
    }
    .await;

    match write_res {
        Ok(()) => Ok(true),
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConditionNotMatch | ErrorKind::AlreadyExists
            ) =>
        {
            let _ = writer.abort().await;
            Ok(false)
        }
        Err(err) => {
            let _ = writer.abort().await;
            Err(map_opendal_err(err))
        }
    }
}

async fn write_local_file_unconditional(
    operator: &Operator,
    remote_key: &str,
    local_file: &Path,
    file_len: u64,
    progress_counter: &Arc<AtomicU64>,
) -> VfsResult<()> {
    if file_len <= 4 * 1024 * 1024 {
        let bytes = tokio::fs::read(local_file)
            .await
            .map_err(|e| VfsError::Io(e.to_string()))?;
        operator
            .write(remote_key, bytes)
            .await
            .map_err(map_opendal_err)?;
        progress_counter.store(file_len, Ordering::Relaxed);
    } else {
        let use_multipart = operator.info().full_capability().write_can_multi
            && file_len >= MULTIPART_SPOOL_THRESHOLD;
        let mut builder = operator.writer_with(remote_key);
        let chunk_size = if use_multipart {
            builder = builder
                .chunk(MULTIPART_SPOOL_CHUNK_BYTES)
                .concurrent(MULTIPART_SPOOL_CONCURRENCY);
            MULTIPART_SPOOL_CHUNK_BYTES
        } else {
            UPLOAD_STREAM_CHUNK_BYTES
        };
        let mut writer = builder.await.map_err(map_opendal_err)?;
        let mut f = tokio::fs::File::open(local_file)
            .await
            .map_err(|e| VfsError::Io(e.to_string()))?;
        let mut buf = BytesMut::with_capacity(chunk_size);
        loop {
            buf.clear();
            while buf.len() < chunk_size {
                let n = f
                    .read_buf(&mut buf)
                    .await
                    .map_err(|e| VfsError::Io(e.to_string()))?;
                if n == 0 {
                    break;
                }
            }
            if buf.is_empty() {
                break;
            }
            let chunk_bytes = buf.split().freeze();
            let written = chunk_bytes.len() as u64;
            if let Err(err) = writer.write(chunk_bytes).await {
                let _ = writer.abort().await;
                return Err(map_opendal_err(err));
            }
            progress_counter.fetch_add(written, Ordering::Relaxed);
        }
        if let Err(err) = writer.close().await {
            let _ = writer.abort().await;
            return Err(map_opendal_err(err));
        }
    }
    Ok(())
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

        spool.create_new("/.sb-1234").unwrap();
        spool.write_at("/.sb-1234", 0, b"final content").unwrap();
        assert!(spool.try_coalesce_rename("/.sb-1234", "/report.txt", None, false));
        assert!(spool.get_meta("/.sb-1234").is_none());
        assert_eq!(spool.get_meta("/report.txt").unwrap().size, 13);

        spool
            .flush_path(&op, &write_sem, "/report.txt")
            .await
            .unwrap();
        assert!(!remote.path().join(".sb-1234").exists());
        assert_eq!(
            fs::read(remote.path().join("report.txt")).unwrap(),
            b"final content"
        );
    }

    #[tokio::test]
    async fn persisted_manifest_recovers_unsynced_spool_files_after_reopen() {
        let remote = TempDir::new().unwrap();
        let spool_dir = TempDir::new().unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let write_sem = Arc::new(Semaphore::new(2));

        {
            let spool = WriteBackSpool::new(
                spool_dir.path().to_path_buf(),
                "/".to_string(),
                Duration::from_secs(60),
                Duration::from_secs(60),
            )
            .unwrap();
            spool.create_new("/draft.md").unwrap();
            spool.write_at("/draft.md", 0, b"unsynced edits").unwrap();
            // Drop without flushing (simulates crash or forced quit)
        }

        // Reopen same spool directory: pending entry MUST be recovered!
        let recovered = WriteBackSpool::new(
            spool_dir.path().to_path_buf(),
            "/".to_string(),
            Duration::from_secs(60),
            Duration::from_secs(60),
        )
        .unwrap();
        let (pending, _, _, _, _) = recovered.status_counts();
        assert_eq!(pending, 1, "reopened spool must recover pending write");
        assert_eq!(recovered.get_meta("/draft.md").unwrap().size, 14);

        recovered
            .flush_path(&op, &write_sem, "/draft.md")
            .await
            .unwrap();
        assert_eq!(
            fs::read(remote.path().join("draft.md")).unwrap(),
            b"unsynced edits"
        );
    }

    #[tokio::test]
    async fn concurrent_flush_waits_for_active_upload_instead_of_returning_early() {
        let remote = TempDir::new().unwrap();
        let spool_dir = TempDir::new().unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        // Semaphore with 1 permit: hold it to simulate an in-flight upload!
        let write_sem = Arc::new(Semaphore::new(1));
        let hold = write_sem.clone().acquire_owned().await.unwrap();

        let spool = Arc::new(
            WriteBackSpool::new(
                spool_dir.path().to_path_buf(),
                "/".to_string(),
                Duration::from_millis(10),
                Duration::from_millis(10),
            )
            .unwrap(),
        );
        spool.create_new("/big.bin").unwrap();
        spool.write_at("/big.bin", 0, b"important payload").unwrap();

        let s1 = spool.clone();
        let op1 = op.clone();
        let sem1 = write_sem.clone();
        let t1 = tokio::spawn(async move { s1.flush_path(&op1, &sem1, "/big.bin").await });

        // Wait until t1 marks entry as uploading
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (_, active, _, active_items, _) = spool.status_counts();
        assert_eq!(active, 1);
        assert_eq!(active_items.len(), 1);
        assert_eq!(active_items[0].vfs_path, "/big.bin");
        assert_eq!(active_items[0].total_bytes, 17);

        let s2 = spool.clone();
        let op2 = op.clone();
        let sem2 = write_sem.clone();
        let t2 = tokio::spawn(async move { s2.flush_path(&op2, &sem2, "/big.bin").await });

        // t2 MUST still be waiting while t1 hasn't finished!
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !t2.is_finished(),
            "second flush MUST wait for active upload instead of returning Ok prematurely"
        );

        // Release permit -> both t1 and t2 finish and remote file exists!
        drop(hold);
        t1.await.unwrap().unwrap();
        t2.await.unwrap().unwrap();
        assert_eq!(
            fs::read(remote.path().join("big.bin")).unwrap(),
            b"important payload"
        );
    }

    #[tokio::test]
    async fn streaming_cow_materialize_handles_large_remote_file_and_writes_back() {
        let remote = TempDir::new().unwrap();
        let spool_dir = TempDir::new().unwrap();
        // 1.5 MiB remote file
        let initial: Vec<u8> = (0..(1536 * 1024)).map(|i| (i % 251) as u8).collect();
        fs::write(remote.path().join("cow.bin"), &initial).unwrap();

        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let read_sem = Arc::new(Semaphore::new(2));
        let write_sem = Arc::new(Semaphore::new(2));
        let spool = WriteBackSpool::new(
            spool_dir.path().to_path_buf(),
            "/".to_string(),
            Duration::from_millis(10),
            Duration::from_millis(10),
        )
        .unwrap();

        spool
            .ensure_materialized(&op, &read_sem, "/cow.bin", true, None, false)
            .await
            .unwrap();
        assert_eq!(
            spool.get_meta("/cow.bin").unwrap().size,
            initial.len() as u64
        );

        // Overwrite a small slice in the middle and flush back
        spool.write_at("/cow.bin", 1024, b"PATCHED!").unwrap();
        spool.flush_path(&op, &write_sem, "/cow.bin").await.unwrap();

        let after = fs::read(remote.path().join("cow.bin")).unwrap();
        assert_eq!(after.len(), initial.len());
        assert_eq!(&after[1024..1032], b"PATCHED!");
        assert_eq!(&after[..1024], &initial[..1024]);
        assert_eq!(&after[1032..], &initial[1032..]);
    }

    #[test]
    fn builds_readable_conflict_filename() {
        let p = build_conflict_path("/docs/budget.xlsx");
        assert!(p.starts_with("/docs/budget.conflict-"));
        assert!(p.ends_with(".xlsx"));
    }
}
