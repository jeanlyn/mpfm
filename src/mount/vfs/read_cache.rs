use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use log::{debug, warn};
use opendal::Operator;
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, Semaphore};

use crate::core::paths::ensure_private_dir;
use crate::mount::vfs::{map_opendal_err, VfsError, VfsResult};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChunkKey {
    pub path: String,
    pub version_tag: String,
    pub chunk_index: u64,
}

impl ChunkKey {
    fn disk_file_name(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.version_tag.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.chunk_index.to_le_bytes());
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            hex.push_str(&format!("{:02x}", b));
        }
        format!("{}.chk", hex)
    }
}

struct MemChunkEntry {
    data: Arc<Vec<u8>>,
    last_used: Instant,
}

struct DiskChunkEntry {
    file_path: PathBuf,
    size: u64,
    last_used: Instant,
}

#[derive(Default)]
struct SeqTrack {
    last_chunk: u64,
    streak: u32,
}

#[derive(Default)]
struct CacheState {
    mem: HashMap<ChunkKey, MemChunkEntry>,
    mem_bytes: usize,
    disk: HashMap<ChunkKey, DiskChunkEntry>,
    disk_bytes: u64,
    inflight: HashMap<ChunkKey, Arc<Notify>>,
    seq: HashMap<String, SeqTrack>,
}

/// L2 分块读缓存：内存热块 + 磁盘 LRU + Singleflight 请求合并 + 顺序读自动预取
pub struct ChunkReadCache {
    chunk_size: usize,
    max_mem_bytes: usize,
    max_disk_bytes: u64,
    read_ahead_chunks: usize,
    supports_range_read: bool,
    disk_dir: Option<PathBuf>,
    state: Mutex<CacheState>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl ChunkReadCache {
    pub fn new(
        chunk_size: usize,
        max_mem_bytes: usize,
        max_disk_bytes: u64,
        read_ahead_chunks: usize,
        supports_range_read: bool,
        disk_dir: Option<PathBuf>,
    ) -> Self {
        let valid_disk_dir = disk_dir.and_then(|dir| match ensure_private_dir(&dir) {
            Ok(()) => Some(dir),
            Err(err) => {
                warn!(
                    "创建挂载磁盘缓存目录 {:?} 失败，将仅使用内存缓存: {}",
                    dir, err
                );
                None
            }
        });

        Self {
            chunk_size: chunk_size.max(4096),
            max_mem_bytes: max_mem_bytes.max(1024 * 1024),
            max_disk_bytes,
            read_ahead_chunks,
            supports_range_read,
            disk_dir: valid_disk_dir,
            state: Mutex::new(CacheState::default()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    pub fn chunk_size(&self) -> usize {
        self.chunk_size
    }

    pub fn stats(&self) -> (u64, u64, u64) {
        let disk_bytes = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .disk_bytes;
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
            disk_bytes,
        )
    }

    /// 按路径精准失效所有已缓存块（写入/删除/重命名时调用）
    pub fn invalidate_path(&self, path: &str) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mem_keys: Vec<ChunkKey> = st.mem.keys().filter(|k| k.path == path).cloned().collect();
        for k in mem_keys {
            if let Some(old) = st.mem.remove(&k) {
                st.mem_bytes = st.mem_bytes.saturating_sub(old.data.len());
            }
        }
        let disk_keys: Vec<ChunkKey> = st.disk.keys().filter(|k| k.path == path).cloned().collect();
        for k in disk_keys {
            if let Some(old) = st.disk.remove(&k) {
                st.disk_bytes = st.disk_bytes.saturating_sub(old.size);
                let _ = fs::remove_file(&old.file_path);
            }
        }
        st.seq.remove(path);
    }

    /// 清空全部内存与磁盘块缓存
    pub fn clear_all(&self) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.mem.clear();
        st.mem_bytes = 0;
        for (_, entry) in st.disk.drain() {
            let _ = fs::remove_file(&entry.file_path);
        }
        st.disk_bytes = 0;
        st.seq.clear();
        if let Some(dir) = &self.disk_dir {
            clear_chk_files_in_dir(dir);
        }
    }

    /// 读取文件任意字节区间（自动按块切分、Singleflight 合并、并在检测到顺序读时触发后台预取）
    #[allow(clippy::too_many_arguments)]
    pub async fn read_range(
        self: &Arc<Self>,
        operator: &Operator,
        read_sem: &Arc<Semaphore>,
        vfs_path: &str,
        remote_key: &str,
        version_tag: &str,
        file_size: u64,
        offset: u64,
        len: usize,
    ) -> VfsResult<Vec<u8>> {
        if offset >= file_size || len == 0 {
            return Ok(Vec::new());
        }
        let end = offset.saturating_add(len as u64).min(file_size);
        let total_to_read = (end - offset) as usize;
        let cs = self.chunk_size as u64;
        let first_chunk = offset / cs;
        let last_chunk = (end - 1) / cs;

        let mut out = Vec::with_capacity(total_to_read);
        for chunk_idx in first_chunk..=last_chunk {
            let chunk_data = self
                .get_or_fetch_chunk(
                    operator,
                    read_sem,
                    vfs_path,
                    remote_key,
                    version_tag,
                    file_size,
                    chunk_idx,
                    true,
                )
                .await?;
            let chunk_start = chunk_idx * cs;
            let slice_start = offset.saturating_sub(chunk_start) as usize;
            let slice_end = end.saturating_sub(chunk_start).min(chunk_data.len() as u64) as usize;
            if slice_start < slice_end {
                out.extend_from_slice(&chunk_data[slice_start..slice_end]);
            }
        }

        // 检测顺序读并异步预取后续块（连续命中 >= 4 块时自适应扩大预读窗口至最多 8 块）
        if self.supports_range_read && self.read_ahead_chunks > 0 {
            let adaptive_ahead: usize = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let track = st.seq.entry(vfs_path.to_string()).or_default();
                let sequential = last_chunk == track.last_chunk + 1
                    || (last_chunk == track.last_chunk && track.streak > 0);
                if sequential {
                    if last_chunk > track.last_chunk {
                        track.streak = track.streak.saturating_add(1);
                    }
                } else {
                    track.streak = 0;
                }
                track.last_chunk = last_chunk;
                if track.streak >= 4 {
                    (self.read_ahead_chunks.saturating_mul(2)).min(8)
                } else if track.streak >= 1 {
                    self.read_ahead_chunks
                } else {
                    0
                }
            };

            if adaptive_ahead > 0 {
                let max_chunk = (file_size.saturating_sub(1)) / cs;
                for ahead in 1..=(adaptive_ahead as u64) {
                    let target = last_chunk + ahead;
                    if target > max_chunk {
                        break;
                    }
                    let key = ChunkKey {
                        path: vfs_path.to_string(),
                        version_tag: version_tag.to_string(),
                        chunk_index: target,
                    };
                    if self.has_cached_or_inflight(&key) {
                        continue;
                    }
                    let cache_arc = self.clone();
                    let op = operator.clone();
                    let sem = read_sem.clone();
                    let p = vfs_path.to_string();
                    let rk = remote_key.to_string();
                    let vt = version_tag.to_string();
                    tokio::spawn(async move {
                        let _ = cache_arc
                            .get_or_fetch_chunk(&op, &sem, &p, &rk, &vt, file_size, target, false)
                            .await;
                    });
                }
            }
        }

        Ok(out)
    }

    fn has_cached_or_inflight(&self, key: &ChunkKey) -> bool {
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.mem.contains_key(key) || st.disk.contains_key(key) || st.inflight.contains_key(key)
    }

    #[allow(clippy::too_many_arguments)]
    async fn get_or_fetch_chunk(
        &self,
        operator: &Operator,
        read_sem: &Arc<Semaphore>,
        vfs_path: &str,
        remote_key: &str,
        version_tag: &str,
        file_size: u64,
        chunk_index: u64,
        count_metrics: bool,
    ) -> VfsResult<Arc<Vec<u8>>> {
        let key = ChunkKey {
            path: vfs_path.to_string(),
            version_tag: version_tag.to_string(),
            chunk_index,
        };

        loop {
            let disk_candidate: Option<PathBuf>;
            let wait_notify: Option<Arc<Notify>>;

            {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = st.mem.get_mut(&key) {
                    entry.last_used = Instant::now();
                    if count_metrics {
                        self.hits.fetch_add(1, Ordering::Relaxed);
                    }
                    return Ok(entry.data.clone());
                }
                if let Some(dentry) = st.disk.get_mut(&key) {
                    dentry.last_used = Instant::now();
                    disk_candidate = Some(dentry.file_path.clone());
                    wait_notify = None;
                } else if let Some(notify) = st.inflight.get(&key) {
                    disk_candidate = None;
                    wait_notify = Some(notify.clone());
                } else {
                    // 成为该块的 Singleflight 领航请求
                    let notify = Arc::new(Notify::new());
                    st.inflight.insert(key.clone(), notify);
                    disk_candidate = None;
                    wait_notify = None;
                }
            }

            // 命中磁盘 LRU 缓存：回填内存热缓存并返回
            if let Some(file_path) = disk_candidate {
                match fs::read(&file_path) {
                    Ok(bytes) => {
                        let data = Arc::new(bytes);
                        self.insert_mem_only(key.clone(), data.clone());
                        if count_metrics {
                            self.hits.fetch_add(1, Ordering::Relaxed);
                        }
                        return Ok(data);
                    }
                    Err(_) => {
                        // 磁盘缓存文件丢失，移除索引并重新回源
                        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                        if let Some(old) = st.disk.remove(&key) {
                            st.disk_bytes = st.disk_bytes.saturating_sub(old.size);
                        }
                        continue;
                    }
                }
            }

            // 其他并发协程正在拉取同一块：等待 Singleflight 通知
            if let Some(notify) = wait_notify {
                notify.notified().await;
                continue;
            }

            // 作为领航者执行远端拉取，结束时确保唤醒等待者
            if count_metrics {
                self.misses.fetch_add(1, Ordering::Relaxed);
            }
            let fetch_res = self
                .fetch_from_remote(
                    operator,
                    read_sem,
                    vfs_path,
                    remote_key,
                    version_tag,
                    file_size,
                    chunk_index,
                )
                .await;

            // 清除 inflight 并广播唤醒
            let notify = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                st.inflight.remove(&key)
            };
            if let Some(n) = notify {
                n.notify_waiters();
            }

            return fetch_res;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_from_remote(
        &self,
        operator: &Operator,
        read_sem: &Arc<Semaphore>,
        vfs_path: &str,
        remote_key: &str,
        version_tag: &str,
        file_size: u64,
        chunk_index: u64,
    ) -> VfsResult<Arc<Vec<u8>>> {
        let _permit = read_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("read semaphore closed".into()))?;

        let cs = self.chunk_size as u64;
        if self.supports_range_read {
            let start = chunk_index * cs;
            let end = start.saturating_add(cs).min(file_size);
            if start >= file_size {
                return Ok(Arc::new(Vec::new()));
            }
            let bytes = operator
                .read_with(remote_key)
                .range(start..end)
                .await
                .map_err(map_opendal_err)?
                .to_vec();
            let arc = Arc::new(bytes);
            let key = ChunkKey {
                path: vfs_path.to_string(),
                version_tag: version_tag.to_string(),
                chunk_index,
            };
            self.insert_mem_and_disk(key, arc.clone());
            Ok(arc)
        } else {
            // 不支持高效 Range Read（如部分 FTP 服务端）：一次拉齐并按块切入缓存
            debug!("非 Range 协议回源整文件并分块缓存: {}", remote_key);
            let full = operator
                .read(remote_key)
                .await
                .map_err(map_opendal_err)?
                .to_vec();
            let mut target_arc = Arc::new(Vec::new());
            for (idx, slice) in full.chunks(self.chunk_size).enumerate() {
                let c_arc = Arc::new(slice.to_vec());
                let key = ChunkKey {
                    path: vfs_path.to_string(),
                    version_tag: version_tag.to_string(),
                    chunk_index: idx as u64,
                };
                self.insert_mem_and_disk(key, c_arc.clone());
                if idx as u64 == chunk_index {
                    target_arc = c_arc;
                }
            }
            Ok(target_arc)
        }
    }

    fn insert_mem_only(&self, key: ChunkKey, data: Arc<Vec<u8>>) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let len = data.len();
        if let Some(old) = st.mem.insert(
            key.clone(),
            MemChunkEntry {
                data,
                last_used: Instant::now(),
            },
        ) {
            st.mem_bytes = st.mem_bytes.saturating_sub(old.data.len());
        }
        st.mem_bytes += len;
        evict_mem_if_needed(&mut st, self.max_mem_bytes, &key);
    }

    fn insert_mem_and_disk(&self, key: ChunkKey, data: Arc<Vec<u8>>) {
        // 先写磁盘（不持有锁，避免阻塞并发读）
        let written_disk = if let Some(dir) = &self.disk_dir {
            if self.max_disk_bytes > 0 {
                let file_path = dir.join(key.disk_file_name());
                let tmp_path = dir.join(format!("{}.tmp", key.disk_file_name()));
                match fs::write(&tmp_path, data.as_slice())
                    .and_then(|_| fs::rename(&tmp_path, &file_path))
                {
                    Ok(()) => Some((file_path, data.len() as u64)),
                    Err(err) => {
                        let _ = fs::remove_file(&tmp_path);
                        warn!("写入磁盘块缓存失败: {}", err);
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let len = data.len();
        if let Some(old) = st.mem.insert(
            key.clone(),
            MemChunkEntry {
                data,
                last_used: now,
            },
        ) {
            st.mem_bytes = st.mem_bytes.saturating_sub(old.data.len());
        }
        st.mem_bytes += len;
        evict_mem_if_needed(&mut st, self.max_mem_bytes, &key);

        if let Some((file_path, size)) = written_disk {
            if let Some(old) = st.disk.insert(
                key.clone(),
                DiskChunkEntry {
                    file_path,
                    size,
                    last_used: now,
                },
            ) {
                st.disk_bytes = st.disk_bytes.saturating_sub(old.size);
            }
            st.disk_bytes += size;
            evict_disk_if_needed(&mut st, self.max_disk_bytes, &key);
        }
    }
}

fn evict_mem_if_needed(st: &mut CacheState, max_bytes: usize, protected: &ChunkKey) {
    while st.mem_bytes > max_bytes {
        let victim = st
            .mem
            .iter()
            .filter(|(k, _)| *k != protected)
            .min_by_key(|(_, v)| v.last_used)
            .map(|(k, _)| k.clone());
        match victim {
            Some(k) => {
                if let Some(old) = st.mem.remove(&k) {
                    st.mem_bytes = st.mem_bytes.saturating_sub(old.data.len());
                }
            }
            None => break,
        }
    }
}

fn evict_disk_if_needed(st: &mut CacheState, max_bytes: u64, protected: &ChunkKey) {
    while st.disk_bytes > max_bytes {
        let victim = st
            .disk
            .iter()
            .filter(|(k, _)| *k != protected)
            .min_by_key(|(_, v)| v.last_used)
            .map(|(k, _)| k.clone());
        match victim {
            Some(k) => {
                if let Some(old) = st.disk.remove(&k) {
                    st.disk_bytes = st.disk_bytes.saturating_sub(old.size);
                    let _ = fs::remove_file(&old.file_path);
                }
            }
            None => break,
        }
    }
}

fn clear_chk_files_in_dir(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("chk") {
                let _ = fs::remove_file(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal::services::Fs;
    use tempfile::TempDir;

    #[tokio::test]
    async fn chunk_cache_reads_hits_memory_and_evicts_disk_lru() {
        let remote_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let content: Vec<u8> = (0..(20 * 1024)).map(|i| (i % 251) as u8).collect();
        fs::write(remote_dir.path().join("video.bin"), &content).unwrap();

        let op = Operator::new(Fs::default().root(&remote_dir.path().to_string_lossy()))
            .unwrap()
            .finish();
        let sem = Arc::new(Semaphore::new(4));

        // 4KB chunk, 8KB disk quota -> forces LRU eviction on disk
        let cache = Arc::new(ChunkReadCache::new(
            4096,
            1024 * 1024,
            8192,
            1,
            true,
            Some(cache_dir.path().to_path_buf()),
        ));

        let part1 = cache
            .read_range(
                &op,
                &sem,
                "/video.bin",
                "video.bin",
                "v1",
                content.len() as u64,
                100,
                5000,
            )
            .await
            .unwrap();
        assert_eq!(part1, &content[100..5100]);

        let (hits_before, _, _) = cache.stats();
        let part2 = cache
            .read_range(
                &op,
                &sem,
                "/video.bin",
                "video.bin",
                "v1",
                content.len() as u64,
                100,
                5000,
            )
            .await
            .unwrap();
        assert_eq!(part2, part1);
        let (hits_after, _, _) = cache.stats();
        assert!(
            hits_after >= hits_before + 2,
            "second read must hit memory chunk cache"
        );

        // Read later chunks to exercise disk LRU quota bound
        let _ = cache
            .read_range(
                &op,
                &sem,
                "/video.bin",
                "video.bin",
                "v1",
                content.len() as u64,
                12288,
                8192,
            )
            .await
            .unwrap();
        let (_, _, disk_bytes) = cache.stats();
        assert!(disk_bytes <= 8192, "disk cache must stay within LRU quota");

        cache.clear_all();
        assert_eq!(cache.stats().2, 0);
    }
}
