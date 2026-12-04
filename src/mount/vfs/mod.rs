pub mod inode;
pub mod noise_filter;
pub mod path_norm;
pub mod read_cache;
pub mod write_spool;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::TryStreamExt;
use log::{debug, warn};
use opendal::{EntryMode, ErrorKind, Operator};
use tokio::sync::Semaphore;

use crate::mount::protocol_profile::MountProtocolProfile;
use crate::mount::types::MountMetricsSnapshot;

use self::inode::{InodeTable, ROOT_INODE, SPOTLIGHT_OPTOUT_INODE};
use self::noise_filter::{
    is_os_junk_name, is_os_junk_path, is_spotlight_optout_path, EphemeralJunkStore,
};
use self::path_norm::{
    encode_local_name, join_vfs_child, normalize_nfc, normalize_vfs_path, split_vfs_parent,
    to_opendal_key,
};
use self::read_cache::ChunkReadCache;
use self::write_spool::WriteBackSpool;

/// 跨后端统一 VFS 错误类型（可无损映射到 NFS3ERR / POSIX errno / HTTP WebDAV 状态码）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsError {
    NotFound,
    ReadOnly,
    AlreadyExists,
    NotEmpty,
    IsDir,
    NotDir,
    InvalidInput(String),
    PermissionDenied,
    StaleHandle,
    Io(String),
}

impl std::fmt::Display for VfsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "No such file or directory"),
            Self::ReadOnly => write!(f, "Read-only file system"),
            Self::AlreadyExists => write!(f, "File exists"),
            Self::NotEmpty => write!(f, "Directory not empty"),
            Self::IsDir => write!(f, "Is a directory"),
            Self::NotDir => write!(f, "Not a directory"),
            Self::InvalidInput(msg) => write!(f, "Invalid argument: {}", msg),
            Self::PermissionDenied => write!(f, "Permission denied"),
            Self::StaleHandle => write!(f, "Stale file handle"),
            Self::Io(msg) => write!(f, "I/O error: {}", msg),
        }
    }
}

impl std::error::Error for VfsError {}

impl VfsError {
    #[cfg(unix)]
    pub fn to_errno(&self) -> i32 {
        match self {
            Self::NotFound => libc::ENOENT,
            Self::ReadOnly => libc::EROFS,
            Self::AlreadyExists => libc::EEXIST,
            Self::NotEmpty => libc::ENOTEMPTY,
            Self::IsDir => libc::EISDIR,
            Self::NotDir => libc::ENOTDIR,
            Self::InvalidInput(_) => libc::EINVAL,
            Self::PermissionDenied => libc::EACCES,
            Self::StaleHandle => libc::ESTALE,
            Self::Io(_) => libc::EIO,
        }
    }
}

pub type VfsResult<T> = std::result::Result<T, VfsError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsNodeKind {
    File,
    Directory,
}

#[derive(Debug, Clone)]
pub struct VfsAttr {
    pub ino: u64,
    pub kind: VfsNodeKind,
    pub size: u64,
    pub mtime_secs: u64,
    pub mtime_nsecs: u32,
    pub atime_secs: u64,
    pub ctime_secs: u64,
    pub mode: u32,
    pub nlink: u32,
    pub etag: Option<String>,
}

impl VfsAttr {
    pub fn file(
        ino: u64,
        size: u64,
        mtime_secs: u64,
        read_only: bool,
        etag: Option<String>,
    ) -> Self {
        Self {
            ino,
            kind: VfsNodeKind::File,
            size,
            mtime_secs,
            mtime_nsecs: 0,
            atime_secs: mtime_secs,
            ctime_secs: mtime_secs,
            mode: if read_only { 0o444 } else { 0o644 },
            nlink: 1,
            etag,
        }
    }

    pub fn dir(ino: u64, mtime_secs: u64, read_only: bool) -> Self {
        Self {
            ino,
            kind: VfsNodeKind::Directory,
            size: 4096,
            mtime_secs,
            mtime_nsecs: 0,
            atime_secs: mtime_secs,
            ctime_secs: mtime_secs,
            mode: if read_only { 0o555 } else { 0o755 },
            nlink: 2,
            etag: None,
        }
    }

    fn version_tag(&self) -> String {
        if let Some(etag) = &self.etag {
            etag.clone()
        } else {
            format!("{}:{}", self.size, self.mtime_secs)
        }
    }
}

#[derive(Debug, Clone)]
pub struct VfsDirEntry {
    pub name: String,
    pub attr: VfsAttr,
}

#[derive(Debug, Clone)]
struct CachedAttr {
    attr: VfsAttr,
    cached_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedDirListing {
    entries: Arc<Vec<VfsDirEntry>>,
    cached_at: Instant,
}

#[derive(Default)]
struct MetaCache {
    attrs: HashMap<String, CachedAttr>,
    dirs: HashMap<String, CachedDirListing>,
    negative: HashMap<String, Instant>,
}

const META_CACHE_MAX_DIRS: usize = 512;
const META_CACHE_MAX_ATTRS: usize = 50_000;
const NEGATIVE_CACHE_MAX_ENTRIES: usize = 4_096;
const DEFAULT_MEM_READ_CACHE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct VfsMetricsAtomic {
    pub bytes_read: AtomicU64,
    pub bytes_written: AtomicU64,
    pub meta_cache_hits: AtomicU64,
    pub meta_cache_misses: AtomicU64,
}

pub struct VfsConfig {
    pub connection_id: String,
    pub sub_prefix: String,
    pub read_only: bool,
    pub ignore_os_junk: bool,
    pub dir_cache_ttl: Duration,
    pub read_cache_max_bytes: u64,
    pub read_cache_dir: Option<PathBuf>,
    pub write_spool_dir: Option<PathBuf>,
    pub profile: MountProtocolProfile,
}

/// 跨平台、多协议统一 VFS 引擎（集成 L1 元数据/负缓存 + L2 分块读缓存 + L3 写回暂存）
pub struct VfsEngine {
    operator: Operator,
    config: VfsConfig,
    inodes: Mutex<InodeTable>,
    meta_cache: Mutex<MetaCache>,
    junk_store: Mutex<EphemeralJunkStore>,
    read_cache: Arc<ChunkReadCache>,
    write_spool: Option<Arc<WriteBackSpool>>,
    read_sem: Arc<Semaphore>,
    write_sem: Arc<Semaphore>,
    metrics: Arc<VfsMetricsAtomic>,
    mounted_at_secs: u64,
}

impl VfsEngine {
    pub fn new(operator: Operator, config: VfsConfig) -> Self {
        let read_permits = config.profile.max_read_concurrency.max(1);
        let write_permits = config.profile.max_write_concurrency.max(1);
        let mounted_at_secs = now_unix_secs();

        let read_cache = Arc::new(ChunkReadCache::new(
            config.profile.chunk_size,
            DEFAULT_MEM_READ_CACHE_BYTES,
            config.read_cache_max_bytes,
            config.profile.read_ahead_chunks,
            config.profile.supports_range_read,
            config.read_cache_dir.clone(),
        ));

        let write_spool = if !config.read_only {
            let spool_dir = config.write_spool_dir.clone().unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("mpfm-mount-spool")
                    .join(&config.connection_id)
            });
            match WriteBackSpool::new(
                spool_dir,
                config.sub_prefix.clone(),
                config.profile.write_debounce,
                config.profile.atomic_save_debounce,
            ) {
                Ok(sp) => Some(Arc::new(sp)),
                Err(err) => {
                    warn!("初始化写回暂存区失败: {}", err);
                    None
                }
            }
        } else {
            None
        };

        Self {
            operator,
            config,
            inodes: Mutex::new(InodeTable::new()),
            meta_cache: Mutex::new(MetaCache::default()),
            junk_store: Mutex::new(EphemeralJunkStore::default()),
            read_cache,
            write_spool,
            read_sem: Arc::new(Semaphore::new(read_permits)),
            write_sem: Arc::new(Semaphore::new(write_permits)),
            metrics: Arc::new(VfsMetricsAtomic::default()),
            mounted_at_secs,
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.config.read_only
    }

    pub fn connection_id(&self) -> &str {
        &self.config.connection_id
    }

    pub fn sub_prefix(&self) -> &str {
        &self.config.sub_prefix
    }

    pub fn profile(&self) -> &MountProtocolProfile {
        &self.config.profile
    }

    pub fn metrics_snapshot(&self) -> MountMetricsSnapshot {
        let (rc_hits, rc_misses, disk_bytes) = self.read_cache.stats();
        let (pending, active, failed, active_upload_items, conflicts) = self
            .write_spool
            .as_ref()
            .map(|s| s.status_counts())
            .unwrap_or_default();
        MountMetricsSnapshot {
            bytes_read: self.metrics.bytes_read.load(Ordering::Relaxed),
            bytes_written: self.metrics.bytes_written.load(Ordering::Relaxed),
            cache_hits: self.metrics.meta_cache_hits.load(Ordering::Relaxed) + rc_hits,
            cache_misses: self.metrics.meta_cache_misses.load(Ordering::Relaxed) + rc_misses,
            disk_cache_bytes: disk_bytes,
            pending_uploads: pending,
            active_uploads: active,
            failed_uploads: failed,
            active_upload_items,
            conflicts,
        }
    }

    pub fn path_of_inode(&self, ino: u64) -> VfsResult<String> {
        let guard = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .path_of(ino)
            .map(str::to_string)
            .ok_or(VfsError::StaleHandle)
    }

    pub fn inode_of_path(&self, vfs_path: &str) -> VfsResult<u64> {
        let norm = normalize_vfs_path(vfs_path)
            .ok_or_else(|| VfsError::InvalidInput(vfs_path.to_string()))?;
        let mut guard = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
        Ok(guard.get_or_alloc(&norm))
    }

    /// 获取指定 Inode 属性（优先走 L3 本地未回写暂存 -> L1 内存缓存 -> 远端）
    pub async fn getattr(&self, ino: u64) -> VfsResult<VfsAttr> {
        if ino == ROOT_INODE {
            return Ok(VfsAttr::dir(
                ROOT_INODE,
                self.mounted_at_secs,
                self.config.read_only,
            ));
        }
        if ino == SPOTLIGHT_OPTOUT_INODE {
            return Ok(VfsAttr::file(
                SPOTLIGHT_OPTOUT_INODE,
                0,
                self.mounted_at_secs,
                true,
                None,
            ));
        }
        let path = self.path_of_inode(ino)?;
        self.getattr_by_path(&path).await
    }

    /// 按 VFS 路径获取属性
    pub async fn getattr_by_path(&self, raw_path: &str) -> VfsResult<VfsAttr> {
        let path = normalize_vfs_path(raw_path)
            .ok_or_else(|| VfsError::InvalidInput(raw_path.to_string()))?;
        if path == "/" {
            return Ok(VfsAttr::dir(
                ROOT_INODE,
                self.mounted_at_secs,
                self.config.read_only,
            ));
        }
        if self.config.ignore_os_junk && is_spotlight_optout_path(&path) {
            return Ok(VfsAttr::file(
                SPOTLIGHT_OPTOUT_INODE,
                0,
                self.mounted_at_secs,
                true,
                None,
            ));
        }
        if self.config.ignore_os_junk && is_os_junk_path(&path) {
            return self.getattr_ephemeral_junk(&path);
        }

        // 0. 优先读取本地写回暂存区的最新大小与修改时间（Read-Your-Own-Writes）
        if let Some(spool) = &self.write_spool {
            if let Some(sm) = spool.get_meta(&path) {
                let ino = self.alloc_inode(&path);
                return Ok(VfsAttr::file(ino, sm.size, sm.mtime_secs, false, None));
            }
        }

        // 1. 查 L1 属性缓存与负缓存
        {
            let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
            let now = Instant::now();
            if let Some(hit) = cache.attrs.get(&path) {
                if now.duration_since(hit.cached_at) <= self.config.dir_cache_ttl {
                    self.metrics.meta_cache_hits.fetch_add(1, Ordering::Relaxed);
                    return Ok(hit.attr.clone());
                }
                cache.attrs.remove(&path);
            }
            if let Some(&neg_at) = cache.negative.get(&path) {
                if now.duration_since(neg_at) <= self.config.profile.negative_cache_ttl {
                    self.metrics.meta_cache_hits.fetch_add(1, Ordering::Relaxed);
                    return Err(VfsError::NotFound);
                }
                cache.negative.remove(&path);
            }
        }

        // 2. 若父目录已有有效缓存但 attr 未命中 => 确认不存在，写入负缓存
        let (parent, _) = split_vfs_parent(&path);
        if self.has_fresh_dir_cache(&parent) {
            self.record_negative(&path);
            self.metrics.meta_cache_hits.fetch_add(1, Ordering::Relaxed);
            return Err(VfsError::NotFound);
        }

        // 3. 穿透到 OpenDAL stat
        self.metrics
            .meta_cache_misses
            .fetch_add(1, Ordering::Relaxed);
        let _permit = self
            .read_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("read semaphore closed".into()))?;

        let file_key = to_opendal_key(&self.config.sub_prefix, &path, false);
        match self.operator.stat(&file_key).await {
            Ok(meta) => {
                let attr = self.meta_to_attr(&path, &meta);
                self.put_attr_cache(&path, attr.clone());
                return Ok(attr);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(map_opendal_err(err)),
        }

        let dir_key = to_opendal_key(&self.config.sub_prefix, &path, true);
        match self.operator.stat(&dir_key).await {
            Ok(meta) if meta.mode() == EntryMode::DIR => {
                let attr = self.meta_to_attr(&path, &meta);
                self.put_attr_cache(&path, attr.clone());
                return Ok(attr);
            }
            Ok(_) | Err(_) => {}
        }

        if self.config.profile.virtual_directories {
            if let Ok(mut lister) = self.operator.lister_with(&dir_key).limit(1).await {
                if lister.try_next().await.ok().flatten().is_some() {
                    let ino = self.alloc_inode(&path);
                    let attr = VfsAttr::dir(ino, self.mounted_at_secs, self.config.read_only);
                    self.put_attr_cache(&path, attr.clone());
                    return Ok(attr);
                }
            }
        }

        self.record_negative(&path);
        Err(VfsError::NotFound)
    }

    /// 在父目录 Inode 下按名称查找子节点
    pub async fn lookup(&self, parent_ino: u64, name: &str) -> VfsResult<VfsAttr> {
        let parent_path = self.path_of_inode(parent_ino)?;
        if name == "." {
            return self.getattr(parent_ino).await;
        }
        if name == ".." {
            let (grandparent, _) = split_vfs_parent(&parent_path);
            return self.getattr_by_path(&grandparent).await;
        }
        let child_path = join_vfs_child(&parent_path, name)
            .ok_or_else(|| VfsError::InvalidInput(name.to_string()))?;

        if self.config.ignore_os_junk && is_spotlight_optout_path(&child_path) {
            return Ok(VfsAttr::file(
                SPOTLIGHT_OPTOUT_INODE,
                0,
                self.mounted_at_secs,
                true,
                None,
            ));
        }
        if self.config.ignore_os_junk && is_os_junk_path(&child_path) {
            return self.getattr_ephemeral_junk(&child_path);
        }

        if let Some(spool) = &self.write_spool {
            if let Some(sm) = spool.get_meta(&child_path) {
                let ino = self.alloc_inode(&child_path);
                return Ok(VfsAttr::file(ino, sm.size, sm.mtime_secs, false, None));
            }
        }

        if !self.has_fresh_dir_cache(&parent_path) && !self.has_fresh_attr_or_negative(&child_path)
        {
            let _ = self.readdir(parent_ino).await;
        }

        self.getattr_by_path(&child_path).await
    }

    /// 列出目录内容（融合远端列表 + 本地未上传暂存条目，批量回填 L1 缓存）
    pub async fn readdir(&self, dir_ino: u64) -> VfsResult<Arc<Vec<VfsDirEntry>>> {
        let dir_path = self.path_of_inode(dir_ino)?;

        // 检查缓存命中（若有本地暂存脏子项，动态叠加最新大小/新建条目）
        let cached_opt = {
            let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(hit) = cache.dirs.get(&dir_path) {
                if Instant::now().duration_since(hit.cached_at) <= self.config.dir_cache_ttl {
                    self.metrics.meta_cache_hits.fetch_add(1, Ordering::Relaxed);
                    Some(hit.entries.clone())
                } else {
                    cache.dirs.remove(&dir_path);
                    None
                }
            } else {
                None
            }
        };

        let base_entries = if let Some(cached) = cached_opt {
            cached
        } else {
            self.fetch_remote_readdir(&dir_path).await?
        };

        // 叠加 L3 本地写回暂存中的新建/已修改文件，保证 Finder 立即可见
        if let Some(spool) = &self.write_spool {
            let pending = spool.list_pending_children(&dir_path);
            if !pending.is_empty() {
                let mut merged: Vec<VfsDirEntry> = (*base_entries).clone();
                let mut idx_by_name: HashMap<String, usize> = merged
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.name.clone(), i))
                    .collect();
                for (name, sm) in pending {
                    if let Some(child_path) = join_vfs_child(&dir_path, &name) {
                        let ino = self.alloc_inode(&child_path);
                        let attr = VfsAttr::file(ino, sm.size, sm.mtime_secs, false, None);
                        let display_name = encode_local_name(&name);
                        if let Some(&idx) = idx_by_name.get(&display_name) {
                            merged[idx].attr = attr;
                        } else {
                            idx_by_name.insert(display_name.clone(), merged.len());
                            merged.push(VfsDirEntry {
                                name: display_name,
                                attr,
                            });
                        }
                    }
                }
                merged.sort_by(|a, b| a.name.cmp(&b.name));
                return Ok(Arc::new(merged));
            }
        }

        Ok(base_entries)
    }

    async fn fetch_remote_readdir(&self, dir_path: &str) -> VfsResult<Arc<Vec<VfsDirEntry>>> {
        self.metrics
            .meta_cache_misses
            .fetch_add(1, Ordering::Relaxed);
        let _permit = self
            .read_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("read semaphore closed".into()))?;

        let list_key = to_opendal_key(&self.config.sub_prefix, dir_path, true);
        let list_has_size = self
            .operator
            .info()
            .full_capability()
            .list_has_content_length;
        let mut lister = self
            .operator
            .lister_with(&list_key)
            .await
            .map_err(map_opendal_err)?;

        let mut entries: Vec<VfsDirEntry> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut attr_updates: Vec<(String, VfsAttr)> = Vec::new();

        while let Some(entry) = lister.try_next().await.map_err(map_opendal_err)? {
            let entry_path = entry.path().trim_matches('/');
            let list_prefix = list_key.trim_matches('/');
            if entry_path == list_prefix || entry_path.is_empty() {
                continue;
            }
            let raw_name = entry.name().trim_matches('/');
            if raw_name.is_empty() || raw_name == "." || raw_name == ".." {
                continue;
            }
            let nfc_name = normalize_nfc(raw_name);
            if self.config.ignore_os_junk && is_os_junk_name(&nfc_name) {
                continue;
            }

            let Some(child_vfs_path) = join_vfs_child(dir_path, &nfc_name) else {
                continue;
            };
            let meta = entry.metadata();
            let attr = if !list_has_size && meta.mode() == EntryMode::FILE {
                match self.operator.stat(entry.path()).await {
                    Ok(full_meta) => self.meta_to_attr(&child_vfs_path, &full_meta),
                    Err(_) => self.meta_to_attr(&child_vfs_path, meta),
                }
            } else {
                self.meta_to_attr(&child_vfs_path, meta)
            };
            let display_name = encode_local_name(&nfc_name);

            if let Some(&idx) = seen.get(&display_name) {
                if attr.kind == VfsNodeKind::Directory {
                    entries[idx].attr = attr.clone();
                    attr_updates.push((child_vfs_path, attr));
                }
                continue;
            }
            seen.insert(display_name.clone(), entries.len());
            attr_updates.push((child_vfs_path, attr.clone()));
            entries.push(VfsDirEntry {
                name: display_name,
                attr,
            });
        }

        if dir_path == "/" && self.config.ignore_os_junk {
            entries.push(VfsDirEntry {
                name: ".metadata_never_index".to_string(),
                attr: VfsAttr::file(SPOTLIGHT_OPTOUT_INODE, 0, self.mounted_at_secs, true, None),
            });
        }

        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let entries_arc = Arc::new(entries);

        {
            let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
            let now = Instant::now();
            if cache.dirs.len() >= META_CACHE_MAX_DIRS {
                cache.dirs.clear();
            }
            if cache.attrs.len() + attr_updates.len() > META_CACHE_MAX_ATTRS {
                cache.attrs.clear();
            }
            for (p, attr) in attr_updates {
                cache.negative.remove(&p);
                cache.attrs.insert(
                    p,
                    CachedAttr {
                        attr,
                        cached_at: now,
                    },
                );
            }
            cache.dirs.insert(
                dir_path.to_string(),
                CachedDirListing {
                    entries: entries_arc.clone(),
                    cached_at: now,
                },
            );
        }

        Ok(entries_arc)
    }

    /// 按偏移读取文件字节（优先 L3 本地暂存 -> L2 分块缓存 + 预读 + 磁盘 LRU）
    pub async fn read(&self, ino: u64, offset: u64, size: u32) -> VfsResult<(Vec<u8>, bool)> {
        if ino == SPOTLIGHT_OPTOUT_INODE {
            return Ok((Vec::new(), true));
        }
        let path = self.path_of_inode(ino)?;
        if self.config.ignore_os_junk && is_os_junk_path(&path) {
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            let Some(entry) = junk.get(&path) else {
                return Err(VfsError::NotFound);
            };
            if entry.is_dir {
                return Err(VfsError::IsDir);
            }
            let total = entry.data.len() as u64;
            if offset >= total {
                return Ok((Vec::new(), true));
            }
            let end = offset.saturating_add(size as u64).min(total);
            let slice = entry.data[offset as usize..end as usize].to_vec();
            return Ok((slice, end >= total));
        }

        // 优先从 L3 本地暂存读取（保证 read-your-own-writes）
        if let Some(spool) = &self.write_spool {
            if let Some(res) = spool.read_local(&path, offset, size as usize) {
                let (data, eof) = res?;
                self.metrics
                    .bytes_read
                    .fetch_add(data.len() as u64, Ordering::Relaxed);
                return Ok((data, eof));
            }
        }

        let attr = self.getattr_by_path(&path).await?;
        if attr.kind == VfsNodeKind::Directory {
            return Err(VfsError::IsDir);
        }
        if offset >= attr.size || size == 0 {
            return Ok((Vec::new(), offset >= attr.size));
        }

        let remote_key = to_opendal_key(&self.config.sub_prefix, &path, false);
        let version_tag = attr.version_tag();
        let data = self
            .read_cache
            .read_range(
                &self.operator,
                &self.read_sem,
                &path,
                &remote_key,
                &version_tag,
                attr.size,
                offset,
                size as usize,
            )
            .await?;

        self.metrics
            .bytes_read
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        let eof = offset.saturating_add(data.len() as u64) >= attr.size;
        Ok((data, eof))
    }

    fn ensure_writable(&self) -> VfsResult<()> {
        if self.config.read_only {
            Err(VfsError::ReadOnly)
        } else {
            Ok(())
        }
    }

    /// 创建文件（兼容覆盖截断语义，供 WebDAV PUT 等显式整文件替换场景调用）
    pub async fn create_file(&self, parent_ino: u64, name: &str) -> VfsResult<VfsAttr> {
        self.create_file_checked(parent_ino, name, false, true)
            .await
    }

    /// 带防覆盖与截断控制的创建文件接口：
    /// - `fail_if_exists = true`（NFS GUARDED/EXCLUSIVE / `O_CREAT|O_EXCL`）：若目标已存在直接返回 `AlreadyExists`，绝不截断已有内容
    /// - `truncate_if_exists = false`（NFS UNCHECKED 无 size=0）：若目标文件已存在，保留其现有内容与大小返回属性
    pub async fn create_file_checked(
        &self,
        parent_ino: u64,
        name: &str,
        fail_if_exists: bool,
        truncate_if_exists: bool,
    ) -> VfsResult<VfsAttr> {
        let parent_path = self.path_of_inode(parent_ino)?;
        let child_path = join_vfs_child(&parent_path, name)
            .ok_or_else(|| VfsError::InvalidInput(name.to_string()))?;

        if self.config.ignore_os_junk && is_os_junk_path(&child_path) {
            let existing = self.getattr_ephemeral_junk(&child_path).ok();
            if let Some(attr) = existing {
                if fail_if_exists {
                    return Err(VfsError::AlreadyExists);
                }
                if attr.kind == VfsNodeKind::Directory {
                    return Err(VfsError::IsDir);
                }
                if !truncate_if_exists {
                    return Ok(attr);
                }
            }
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            junk.create_empty(child_path.clone(), false);
            drop(junk);
            return self.getattr_ephemeral_junk(&child_path);
        }
        self.ensure_writable()?;

        // 检查目标是否已存在（避免 GUARDED/EXCLUSIVE 或非截断 UNCHECKED 误清空已有文件）
        match self.getattr_by_path(&child_path).await {
            Ok(existing) => {
                if fail_if_exists {
                    return Err(VfsError::AlreadyExists);
                }
                if existing.kind == VfsNodeKind::Directory {
                    return Err(VfsError::IsDir);
                }
                if !truncate_if_exists {
                    return Ok(existing);
                }
            }
            Err(VfsError::NotFound) => {}
            Err(err) => return Err(err),
        }

        self.read_cache.invalidate_path(&child_path);

        if let Some(spool) = &self.write_spool {
            let existing_remote = self.getattr_by_path(&child_path).await.ok();
            let sm = if let Some(rem) = existing_remote {
                spool
                    .ensure_materialized(
                        &self.operator,
                        &self.read_sem,
                        &child_path,
                        true,
                        rem.etag,
                        true,
                    )
                    .await?;
                spool.truncate(&child_path, 0)?
            } else {
                spool.create_new(&child_path)?
            };
            let ino = self.alloc_inode(&child_path);
            let attr = VfsAttr::file(ino, sm.size, sm.mtime_secs, false, None);
            self.put_attr_cache(&child_path, attr.clone());
            self.invalidate_dir_cache(&parent_path);
            return Ok(attr);
        }

        let key = to_opendal_key(&self.config.sub_prefix, &child_path, false);
        let _permit = self
            .write_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("write semaphore closed".into()))?;
        self.operator
            .write(&key, Vec::<u8>::new())
            .await
            .map_err(map_opendal_err)?;

        let ino = self.alloc_inode(&child_path);
        let attr = VfsAttr::file(ino, 0, now_unix_secs(), false, None);
        self.put_attr_cache(&child_path, attr.clone());
        self.invalidate_dir_cache(&parent_path);
        self.notify_shared_cache_dir(&parent_path);
        Ok(attr)
    }

    /// 随机偏移写入文件（进入 L3 WriteBackSpool，支持高速本地写入与后台异步回写）
    pub async fn write(&self, ino: u64, offset: u64, data: &[u8]) -> VfsResult<(usize, VfsAttr)> {
        let path = self.path_of_inode(ino)?;
        if self.config.ignore_os_junk && is_os_junk_path(&path) {
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            junk.upsert_file(path.clone(), offset, data);
            drop(junk);
            let attr = self.getattr_ephemeral_junk(&path)?;
            return Ok((data.len(), attr));
        }
        self.ensure_writable()?;

        let spool = self
            .write_spool
            .as_ref()
            .ok_or_else(|| VfsError::Io("write spool unavailable".into()))?;

        if spool.get_meta(&path).is_none() {
            let existing = self.getattr_by_path(&path).await;
            match existing {
                Ok(attr) => {
                    if attr.kind == VfsNodeKind::Directory {
                        return Err(VfsError::IsDir);
                    }
                    spool
                        .ensure_materialized(
                            &self.operator,
                            &self.read_sem,
                            &path,
                            true,
                            attr.etag,
                            false,
                        )
                        .await?;
                }
                Err(VfsError::NotFound) => {
                    spool.create_new(&path)?;
                }
                Err(err) => return Err(err),
            }
        }

        let sm = spool.write_at(&path, offset, data)?;
        self.read_cache.invalidate_path(&path);
        self.metrics
            .bytes_written
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        let attr = VfsAttr::file(ino, sm.size, sm.mtime_secs, false, None);
        self.put_attr_cache(&path, attr.clone());
        Ok((data.len(), attr))
    }

    /// 截断文件大小（`SETATTR size`）
    pub async fn truncate(&self, ino: u64, new_size: u64) -> VfsResult<VfsAttr> {
        let path = self.path_of_inode(ino)?;
        if self.config.ignore_os_junk && is_os_junk_path(&path) {
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            junk.truncate(&path, new_size);
            drop(junk);
            return self.getattr_ephemeral_junk(&path);
        }
        self.ensure_writable()?;

        let spool = self
            .write_spool
            .as_ref()
            .ok_or_else(|| VfsError::Io("write spool unavailable".into()))?;

        if spool.get_meta(&path).is_none() {
            let existing = self.getattr_by_path(&path).await?;
            if existing.kind == VfsNodeKind::Directory {
                return Err(VfsError::IsDir);
            }
            spool
                .ensure_materialized(
                    &self.operator,
                    &self.read_sem,
                    &path,
                    true,
                    existing.etag,
                    new_size == 0,
                )
                .await?;
        }

        let sm = spool.truncate(&path, new_size)?;
        self.read_cache.invalidate_path(&path);
        let attr = VfsAttr::file(ino, sm.size, sm.mtime_secs, false, None);
        self.put_attr_cache(&path, attr.clone());
        Ok(attr)
    }

    /// NFSv3 COMMIT / FILE_SYNC / FUSE FLUSH & FSYNC：
    /// 诚实持久化语义——必须将脏数据真正落盘远端并返回实际结果，绝不误报成功
    pub async fn commit(&self, ino: u64) -> VfsResult<()> {
        if self.config.read_only {
            return Ok(());
        }
        let path = self.path_of_inode(ino)?;
        if self.config.ignore_os_junk && is_os_junk_path(&path) {
            return Ok(());
        }
        if let Some(spool) = &self.write_spool {
            self.flush_single_path(spool, &path).await?;
        }
        Ok(())
    }

    /// 丢弃尚未提交的本地写暂存（如流式 WebDAV PUT 中途断连或帧解析失败时，避免后续后台刷盘把残缺内容覆盖到远端）
    pub fn discard_uncommitted(&self, ino: u64) {
        if let Ok(path) = self.path_of_inode(ino) {
            if let Some(spool) = &self.write_spool {
                spool.remove_local(&path);
            }
            let (parent, _) = split_vfs_parent(&path);
            self.invalidate_subtree(&path);
            self.invalidate_dir_cache(&parent);
            self.read_cache.invalidate_path(&path);
        }
    }

    /// 刷盘所有达到静默防抖窗口的脏文件（由后台定时器定期调用）
    pub async fn flush_due(&self) {
        let Some(spool) = &self.write_spool else {
            return;
        };
        let due = spool.due_paths();
        for path in due {
            if let Err(err) = self.flush_single_path(spool, &path).await {
                warn!("后台异步回写 {} 失败: {}", path, err);
            }
        }
    }

    /// 强制刷盘所有待传及正在上传中的文件（等待全部活跃上传完成，用于卸载前安全排空队列）
    pub async fn flush_all(&self) -> VfsResult<()> {
        let Some(spool) = &self.write_spool else {
            return Ok(());
        };
        let all = spool.all_pending_or_active_paths();
        let mut first_err = None;
        for path in all {
            if let Err(err) = self.flush_single_path(spool, &path).await {
                warn!("排空写回队列 {} 失败: {}", path, err);
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        if let Some(err) = first_err {
            Err(err)
        } else {
            Ok(())
        }
    }

    /// 重试所有上传失败的脏文件
    pub async fn retry_failed_uploads(&self) -> VfsResult<()> {
        let Some(spool) = &self.write_spool else {
            return Ok(());
        };
        let paths = spool.retry_failed();
        for path in paths {
            self.flush_single_path(spool, &path).await?;
        }
        Ok(())
    }

    pub fn dismiss_conflict(&self, conflict_path: &str) {
        if let Some(spool) = &self.write_spool {
            spool.dismiss_conflict(conflict_path);
        }
    }

    pub fn clear_read_cache(&self) {
        self.read_cache.clear_all();
    }

    async fn flush_single_path(&self, spool: &WriteBackSpool, vfs_path: &str) -> VfsResult<()> {
        let new_etag = spool
            .flush_path(&self.operator, &self.write_sem, vfs_path)
            .await?;
        self.read_cache.invalidate_path(vfs_path);
        let (parent, _) = split_vfs_parent(vfs_path);
        self.invalidate_dir_cache(&parent);
        {
            let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
            cache.negative.remove(vfs_path);
            if let Some(etag) = new_etag {
                if let Some(entry) = cache.attrs.get_mut(vfs_path) {
                    entry.attr.etag = Some(etag);
                }
            }
        }
        self.notify_shared_cache_dir(&parent);
        Ok(())
    }

    /// 重命名文件或目录（支持编辑器原子保存合并 + S3 Copy+Delete 适配 + Inode 子树原子更新）
    pub async fn rename(
        &self,
        from_parent_ino: u64,
        from_name: &str,
        to_parent_ino: u64,
        to_name: &str,
    ) -> VfsResult<()> {
        let from_parent = self.path_of_inode(from_parent_ino)?;
        let to_parent = self.path_of_inode(to_parent_ino)?;
        let old_path = join_vfs_child(&from_parent, from_name)
            .ok_or_else(|| VfsError::InvalidInput(from_name.to_string()))?;
        let new_path = join_vfs_child(&to_parent, to_name)
            .ok_or_else(|| VfsError::InvalidInput(to_name.to_string()))?;

        if old_path == new_path {
            return Ok(());
        }

        if self.config.ignore_os_junk && is_os_junk_path(&old_path) && is_os_junk_path(&new_path) {
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(old_entry) = junk.get(&old_path).cloned() {
                junk.remove(&old_path);
                if old_entry.is_dir {
                    junk.create_empty(new_path, true);
                } else {
                    junk.upsert_file(new_path, 0, &old_entry.data);
                }
            }
            return Ok(());
        }
        self.ensure_writable()?;

        // 检查目标是否已有远端版本（保留其 ETag 用于冲突保护）
        let target_remote = self.getattr_by_path(&new_path).await.ok();
        let target_etag = target_remote.as_ref().and_then(|a| a.etag.clone());
        let target_existed = target_remote.is_some();

        // 1. 尝试编辑器原子保存本地合并：若源文件仅存在于本地 Spool，无需任何远端 copy/delete！
        if let Some(spool) = &self.write_spool {
            if spool.try_coalesce_rename(&old_path, &new_path, target_etag, target_existed) {
                self.read_cache.invalidate_path(&old_path);
                self.read_cache.invalidate_path(&new_path);
                {
                    let mut inodes = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
                    inodes.rename_subtree(&old_path, &new_path);
                }
                self.invalidate_meta_subtree(&old_path);
                self.invalidate_meta_subtree(&new_path);
                self.invalidate_dir_cache(&from_parent);
                self.invalidate_dir_cache(&to_parent);
                self.record_negative(&old_path);
                return Ok(());
            }
        }

        // 2. 先等待并处理暂存区：
        // - 若源路径是单文件且在暂存区，先刷盘
        // - 若源路径是目录，先等待子树正在上传的任务结束，并将剩余待上传子暂存文件迁移到新目录路径，防止它们随后写回旧目录！
        let src_attr = self.getattr_by_path(&old_path).await?;
        let is_dir = src_attr.kind == VfsNodeKind::Directory;

        if let Some(spool) = &self.write_spool {
            if is_dir {
                spool.wait_subtree_uploads_idle(&old_path).await;
                let moved = spool.rename_subtree(&old_path, &new_path);
                for p in moved {
                    self.read_cache.invalidate_path(&p);
                }
            } else if spool.get_meta(&old_path).is_some() {
                self.flush_single_path(spool, &old_path).await?;
            }
        }

        let old_key = to_opendal_key(&self.config.sub_prefix, &old_path, is_dir);
        let new_key = to_opendal_key(&self.config.sub_prefix, &new_path, is_dir);

        let _permit = self
            .write_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("write semaphore closed".into()))?;

        let cap = self.operator.info().full_capability();
        let can_rename = self.config.profile.supports_atomic_rename && cap.rename;
        let can_copy = cap.copy;

        if can_rename {
            self.operator
                .rename(&old_key, &new_key)
                .await
                .map_err(map_opendal_err)?;
        } else if !is_dir {
            if can_copy {
                self.operator
                    .copy(&old_key, &new_key)
                    .await
                    .map_err(map_opendal_err)?;
            } else {
                // 如 FTP 后端同时不支持 rename 与 copy，走流式读取+写入回退
                stream_copy_remote_object(&self.operator, &old_key, &new_key).await?;
            }
            self.operator
                .delete(&old_key)
                .await
                .map_err(map_opendal_err)?;
        } else {
            // S3 / FTP 等无原子目录改名：递归列出前缀下所有对象逐一 copy(或流式复制) + delete
            let mut lister = self
                .operator
                .lister_with(&old_key)
                .recursive(true)
                .await
                .map_err(map_opendal_err)?;
            let mut keys = Vec::new();
            while let Some(entry) = lister.try_next().await.map_err(map_opendal_err)? {
                keys.push((entry.path().to_string(), entry.metadata().mode()));
            }
            if !self.config.profile.virtual_directories {
                let _ = self.operator.create_dir(&new_key).await;
            }
            for (k, mode) in &keys {
                if let Some(suffix) = k.strip_prefix(&old_key) {
                    if suffix.is_empty() {
                        continue;
                    }
                    let dst = format!("{}{}", new_key, suffix);
                    if *mode == EntryMode::DIR {
                        let _ = self.operator.create_dir(&dst).await;
                    } else if can_copy {
                        self.operator.copy(k, &dst).await.map_err(map_opendal_err)?;
                    } else {
                        stream_copy_remote_object(&self.operator, k, &dst).await?;
                    }
                }
            }
            for (k, _) in keys.into_iter().rev() {
                let _ = self.operator.delete(&k).await;
            }
            let _ = self.operator.delete(&old_key).await;
        }

        self.read_cache.invalidate_path(&old_path);
        self.read_cache.invalidate_path(&new_path);
        {
            let mut inodes = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
            inodes.rename_subtree(&old_path, &new_path);
        }
        self.invalidate_meta_subtree(&old_path);
        self.invalidate_meta_subtree(&new_path);
        self.invalidate_dir_cache(&from_parent);
        self.invalidate_dir_cache(&to_parent);
        self.record_negative(&old_path);
        self.notify_shared_cache_subtree(&old_path);
        self.notify_shared_cache_dir(&from_parent);
        self.notify_shared_cache_dir(&to_parent);
        Ok(())
    }

    /// 创建目录
    pub async fn mkdir(&self, parent_ino: u64, name: &str) -> VfsResult<VfsAttr> {
        let parent_path = self.path_of_inode(parent_ino)?;
        let child_path = join_vfs_child(&parent_path, name)
            .ok_or_else(|| VfsError::InvalidInput(name.to_string()))?;

        if self.config.ignore_os_junk && is_os_junk_path(&child_path) {
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            junk.create_empty(child_path.clone(), true);
            drop(junk);
            return self.getattr_ephemeral_junk(&child_path);
        }
        self.ensure_writable()?;

        let key = to_opendal_key(&self.config.sub_prefix, &child_path, true);
        let _permit = self
            .write_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("write semaphore closed".into()))?;
        self.operator
            .create_dir(&key)
            .await
            .map_err(map_opendal_err)?;

        let ino = self.alloc_inode(&child_path);
        let attr = VfsAttr::dir(ino, now_unix_secs(), false);
        self.put_attr_cache(&child_path, attr.clone());
        self.invalidate_dir_cache(&parent_path);
        self.notify_shared_cache_dir(&parent_path);
        Ok(attr)
    }

    /// 删除文件
    pub async fn remove_file(&self, parent_ino: u64, name: &str) -> VfsResult<()> {
        let parent_path = self.path_of_inode(parent_ino)?;
        let child_path = join_vfs_child(&parent_path, name)
            .ok_or_else(|| VfsError::InvalidInput(name.to_string()))?;

        if self.config.ignore_os_junk && is_os_junk_path(&child_path) {
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            if junk.remove(&child_path) {
                return Ok(());
            }
            return Err(VfsError::NotFound);
        }
        self.ensure_writable()?;

        self.read_cache.invalidate_path(&child_path);
        if let Some(spool) = &self.write_spool {
            if let Some(local_only) = spool.remove_local(&child_path) {
                if local_only {
                    self.invalidate_subtree(&child_path);
                    self.invalidate_dir_cache(&parent_path);
                    self.record_negative(&child_path);
                    return Ok(());
                }
            }
        }

        let key = to_opendal_key(&self.config.sub_prefix, &child_path, false);
        let _permit = self
            .write_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("write semaphore closed".into()))?;
        self.operator.delete(&key).await.map_err(map_opendal_err)?;

        self.invalidate_subtree(&child_path);
        self.invalidate_dir_cache(&parent_path);
        self.record_negative(&child_path);
        self.notify_shared_cache_dir(&parent_path);
        Ok(())
    }

    /// 删除空目录（先检查是否为空，防止误删非空目录数据）
    pub async fn rmdir(&self, parent_ino: u64, name: &str) -> VfsResult<()> {
        let parent_path = self.path_of_inode(parent_ino)?;
        let child_path = join_vfs_child(&parent_path, name)
            .ok_or_else(|| VfsError::InvalidInput(name.to_string()))?;

        if self.config.ignore_os_junk && is_os_junk_path(&child_path) {
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            junk.remove(&child_path);
            return Ok(());
        }
        self.ensure_writable()?;

        let dir_ino = self.inode_of_path(&child_path)?;
        let entries = self.readdir(dir_ino).await?;
        let has_real_children = entries
            .iter()
            .any(|e| !is_os_junk_name(&e.name) && e.name != ".metadata_never_index");
        if has_real_children {
            return Err(VfsError::NotEmpty);
        }

        let key = to_opendal_key(&self.config.sub_prefix, &child_path, true);
        let _permit = self
            .write_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("write semaphore closed".into()))?;
        self.operator.delete(&key).await.map_err(map_opendal_err)?;

        self.invalidate_subtree(&child_path);
        self.invalidate_dir_cache(&parent_path);
        self.record_negative(&child_path);
        self.notify_shared_cache_subtree(&child_path);
        self.notify_shared_cache_dir(&parent_path);
        Ok(())
    }

    /// 主动清空全部 L1 元数据缓存（用于用户手动刷新）
    pub fn invalidate_all_meta(&self) {
        let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
        cache.attrs.clear();
        cache.dirs.clear();
        cache.negative.clear();
    }

    fn getattr_ephemeral_junk(&self, path: &str) -> VfsResult<VfsAttr> {
        let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
        let Some(entry) = junk.get(path) else {
            return Err(VfsError::NotFound);
        };
        let is_dir = entry.is_dir;
        let len = entry.data.len() as u64;
        let mtime = entry.mtime_secs;
        drop(junk);
        let ino = self.alloc_inode(path);
        if is_dir {
            Ok(VfsAttr::dir(ino, mtime, false))
        } else {
            Ok(VfsAttr::file(ino, len, mtime, false, None))
        }
    }

    fn alloc_inode(&self, canonical_path: &str) -> u64 {
        let mut guard = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
        guard.get_or_alloc(canonical_path)
    }

    fn meta_to_attr(&self, vfs_path: &str, meta: &opendal::Metadata) -> VfsAttr {
        let ino = self.alloc_inode(vfs_path);
        let mtime_secs = meta
            .last_modified()
            .map(|dt| dt.timestamp().max(0) as u64)
            .unwrap_or(self.mounted_at_secs);
        match meta.mode() {
            EntryMode::DIR => VfsAttr::dir(ino, mtime_secs, self.config.read_only),
            _ => VfsAttr::file(
                ino,
                meta.content_length(),
                mtime_secs,
                self.config.read_only,
                meta.etag().map(str::to_string),
            ),
        }
    }

    fn has_fresh_dir_cache(&self, dir_path: &str) -> bool {
        let cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
        cache
            .dirs
            .get(dir_path)
            .map(|c| Instant::now().duration_since(c.cached_at) <= self.config.dir_cache_ttl)
            .unwrap_or(false)
    }

    fn has_fresh_attr_or_negative(&self, path: &str) -> bool {
        let cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let attr_fresh = cache
            .attrs
            .get(path)
            .map(|c| now.duration_since(c.cached_at) <= self.config.dir_cache_ttl)
            .unwrap_or(false);
        let neg_fresh = cache
            .negative
            .get(path)
            .map(|&t| now.duration_since(t) <= self.config.profile.negative_cache_ttl)
            .unwrap_or(false);
        attr_fresh || neg_fresh
    }

    fn put_attr_cache(&self, path: &str, attr: VfsAttr) {
        let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.attrs.len() >= META_CACHE_MAX_ATTRS {
            cache.attrs.clear();
        }
        cache.negative.remove(path);
        cache.attrs.insert(
            path.to_string(),
            CachedAttr {
                attr,
                cached_at: Instant::now(),
            },
        );
    }

    fn record_negative(&self, path: &str) {
        let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.negative.len() >= NEGATIVE_CACHE_MAX_ENTRIES {
            cache.negative.clear();
        }
        cache.negative.insert(path.to_string(), Instant::now());
    }

    fn invalidate_dir_cache(&self, dir_path: &str) {
        let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
        cache.dirs.remove(dir_path);
    }

    fn invalidate_meta_subtree(&self, path: &str) {
        let prefix = if path == "/" {
            "/".to_string()
        } else {
            format!("{}/", path)
        };
        let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
        cache
            .attrs
            .retain(|k, _| k != path && !k.starts_with(&prefix));
        cache
            .dirs
            .retain(|k, _| k != path && !k.starts_with(&prefix));
        cache
            .negative
            .retain(|k, _| k != path && !k.starts_with(&prefix));
    }

    fn invalidate_subtree(&self, path: &str) {
        self.invalidate_meta_subtree(path);
        let mut inodes = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
        inodes.remove_subtree(path);
    }

    fn notify_shared_cache_dir(&self, vfs_dir: &str) {
        #[cfg(feature = "desktop")]
        {
            let full = to_opendal_key(&self.config.sub_prefix, vfs_dir, false);
            crate::commands::cache::invalidate_directory(&self.config.connection_id, &full);
        }
        #[cfg(not(feature = "desktop"))]
        let _ = vfs_dir;
    }

    fn notify_shared_cache_subtree(&self, vfs_path: &str) {
        #[cfg(feature = "desktop")]
        {
            let full = to_opendal_key(&self.config.sub_prefix, vfs_path, false);
            crate::commands::cache::invalidate_directory_subtree(&self.config.connection_id, &full);
        }
        #[cfg(not(feature = "desktop"))]
        let _ = vfs_path;
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 当底层协议既不支持 `rename` 也不支持 `copy`（如 OpenDAL FTP 后端）时，流式读取并写入目标键
async fn stream_copy_remote_object(
    operator: &Operator,
    src_key: &str,
    dst_key: &str,
) -> VfsResult<()> {
    let meta = operator.stat(src_key).await.map_err(map_opendal_err)?;
    let total = meta.content_length();
    if total == 0 {
        operator
            .write(dst_key, Vec::<u8>::new())
            .await
            .map_err(map_opendal_err)?;
        return Ok(());
    }
    if total <= 4 * 1024 * 1024 {
        let bytes = operator.read(src_key).await.map_err(map_opendal_err)?;
        operator
            .write(dst_key, bytes)
            .await
            .map_err(map_opendal_err)?;
        return Ok(());
    }
    let reader = operator.reader(src_key).await.map_err(map_opendal_err)?;
    let mut stream = reader
        .into_stream(0..total)
        .await
        .map_err(map_opendal_err)?;
    let mut writer = operator.writer(dst_key).await.map_err(map_opendal_err)?;
    while let Some(buf) = stream.try_next().await.map_err(map_opendal_err)? {
        if let Err(err) = writer.write(buf).await {
            let _ = writer.abort().await;
            return Err(map_opendal_err(err));
        }
    }
    if let Err(err) = writer.close().await {
        let _ = writer.abort().await;
        return Err(map_opendal_err(err));
    }
    Ok(())
}

pub fn map_opendal_err(err: opendal::Error) -> VfsError {
    debug!("OpenDAL VFS error: {:?}", err);
    match err.kind() {
        ErrorKind::NotFound => VfsError::NotFound,
        ErrorKind::PermissionDenied => VfsError::PermissionDenied,
        ErrorKind::AlreadyExists => VfsError::AlreadyExists,
        ErrorKind::IsADirectory => VfsError::IsDir,
        ErrorKind::NotADirectory => VfsError::NotDir,
        ErrorKind::IsSameFile => VfsError::AlreadyExists,
        other => {
            warn!("VFS I/O error ({:?}): {}", other, err);
            VfsError::Io(err.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal::services::Fs;
    use tempfile::TempDir;

    fn make_fs_operator(root: &std::path::Path) -> Operator {
        let builder = Fs::default().root(&root.to_string_lossy());
        Operator::new(builder).unwrap().finish()
    }

    fn make_vfs_config(
        read_only: bool,
        cache_dir: Option<PathBuf>,
        spool_dir: Option<PathBuf>,
    ) -> VfsConfig {
        VfsConfig {
            connection_id: "test-conn".to_string(),
            sub_prefix: "/".to_string(),
            read_only,
            ignore_os_junk: true,
            dir_cache_ttl: Duration::from_secs(60),
            read_cache_max_bytes: 16 * 1024 * 1024,
            read_cache_dir: cache_dir,
            write_spool_dir: spool_dir,
            profile: MountProtocolProfile::for_test_backend(),
        }
    }

    #[tokio::test]
    async fn read_only_vfs_lists_reads_and_blocks_writes() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
        std::fs::write(tmp.path().join("docs/résumé.txt"), b"hello mpfm vfs").unwrap();

        let op = make_fs_operator(tmp.path());
        let vfs = VfsEngine::new(op, make_vfs_config(true, None, None));

        let root_entries = vfs.readdir(ROOT_INODE).await.unwrap();
        assert!(root_entries.iter().any(|e| e.name == "docs"));
        assert!(root_entries
            .iter()
            .any(|e| e.name == ".metadata_never_index"));

        let docs = vfs.lookup(ROOT_INODE, "docs").await.unwrap();
        let nfd_name = "re\u{0301}sume\u{0301}.txt";
        let file = vfs.lookup(docs.ino, nfd_name).await.unwrap();
        assert_eq!(file.size, 14);

        let (chunk, eof) = vfs.read(file.ino, 6, 4).await.unwrap();
        assert_eq!(chunk, b"mpfm");
        assert!(!eof);

        assert_eq!(
            vfs.create_file(docs.ino, "new.txt").await.unwrap_err(),
            VfsError::ReadOnly
        );
        assert_eq!(
            vfs.write(file.ino, 0, b"nope").await.unwrap_err(),
            VfsError::ReadOnly
        );
        assert_eq!(
            vfs.truncate(file.ino, 0).await.unwrap_err(),
            VfsError::ReadOnly
        );
        assert_eq!(
            vfs.rename(docs.ino, "résumé.txt", docs.ino, "renamed.txt")
                .await
                .unwrap_err(),
            VfsError::ReadOnly
        );
        assert_eq!(
            vfs.remove_file(docs.ino, "résumé.txt").await.unwrap_err(),
            VfsError::ReadOnly
        );
        assert_eq!(
            vfs.mkdir(ROOT_INODE, "forbidden").await.unwrap_err(),
            VfsError::ReadOnly
        );

        // Finder OS junk stays ephemeral and never hits remote
        assert_eq!(
            vfs.lookup(docs.ino, ".DS_Store").await.unwrap_err(),
            VfsError::NotFound
        );
        let ds = vfs.create_file(docs.ino, ".DS_Store").await.unwrap();
        let (written, _) = vfs.write(ds.ino, 0, b"Bud1").await.unwrap();
        assert_eq!(written, 4);
        assert!(!tmp.path().join("docs/.DS_Store").exists());
    }

    #[tokio::test]
    async fn negative_cache_absorbs_repeated_missing_lookups() {
        let tmp = TempDir::new().unwrap();
        let op = make_fs_operator(tmp.path());
        let vfs = VfsEngine::new(op, make_vfs_config(true, None, None));

        assert_eq!(
            vfs.lookup(ROOT_INODE, "missing.bin").await.unwrap_err(),
            VfsError::NotFound
        );
        let hits_before = vfs.metrics_snapshot().cache_hits;
        assert_eq!(
            vfs.lookup(ROOT_INODE, "missing.bin").await.unwrap_err(),
            VfsError::NotFound
        );
        assert!(vfs.metrics_snapshot().cache_hits > hits_before);
    }

    #[tokio::test]
    async fn rmdir_refuses_non_empty_directory_even_in_rw_mode() {
        let tmp = TempDir::new().unwrap();
        let spool = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("keep_dir")).unwrap();
        std::fs::write(tmp.path().join("keep_dir/data.txt"), b"important").unwrap();

        let op = make_fs_operator(tmp.path());
        let vfs = VfsEngine::new(
            op,
            make_vfs_config(false, None, Some(spool.path().to_path_buf())),
        );

        assert_eq!(
            vfs.rmdir(ROOT_INODE, "keep_dir").await.unwrap_err(),
            VfsError::NotEmpty
        );
        assert!(tmp.path().join("keep_dir/data.txt").is_file());
    }

    #[tokio::test]
    async fn rw_write_spool_supports_random_writes_atomic_save_and_flush() {
        let remote = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        let spool = TempDir::new().unwrap();
        let op = make_fs_operator(remote.path());
        let vfs = VfsEngine::new(
            op,
            make_vfs_config(
                false,
                Some(cache.path().to_path_buf()),
                Some(spool.path().to_path_buf()),
            ),
        );

        // 1. Atomic save flow: create .sb-temp -> write -> rename -> flush
        let tmp_attr = vfs.create_file(ROOT_INODE, ".sb-9999").await.unwrap();
        vfs.write(tmp_attr.ino, 0, b"hello world").await.unwrap();
        vfs.write(tmp_attr.ino, 6, b"MPFM!").await.unwrap();

        // Read-your-own-writes before upload
        let (local_bytes, eof) = vfs.read(tmp_attr.ino, 0, 32).await.unwrap();
        assert_eq!(local_bytes, b"hello MPFM!");
        assert!(eof);

        // Rename temp -> final coalesces without touching remote with .sb-9999
        vfs.rename(ROOT_INODE, ".sb-9999", ROOT_INODE, "notes.txt")
            .await
            .unwrap();
        assert!(!remote.path().join(".sb-9999").exists());

        vfs.flush_all().await.unwrap();
        assert!(!remote.path().join(".sb-9999").exists());
        assert_eq!(
            std::fs::read(remote.path().join("notes.txt")).unwrap(),
            b"hello MPFM!"
        );

        // 2. Truncate & commit
        let notes = vfs.lookup(ROOT_INODE, "notes.txt").await.unwrap();
        vfs.truncate(notes.ino, 5).await.unwrap();
        vfs.commit(notes.ino).await.unwrap();
        assert_eq!(
            std::fs::read(remote.path().join("notes.txt")).unwrap(),
            b"hello"
        );
    }

    #[tokio::test]
    async fn s3_directory_rename_migrates_pending_child_spool_without_recreating_old_dir() {
        let remote = TempDir::new().unwrap();
        let spool = TempDir::new().unwrap();
        std::fs::create_dir_all(remote.path().join("old_dir")).unwrap();
        std::fs::write(
            remote.path().join("old_dir/existing.txt"),
            b"already-remote",
        )
        .unwrap();

        let op = make_fs_operator(remote.path());
        let mut profile = MountProtocolProfile::for_test_backend();
        profile.supports_atomic_rename = false; // exercise S3 copy+delete directory rename branch

        let vfs = VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "s3-dir-rename".to_string(),
                sub_prefix: "/".to_string(),
                read_only: false,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                read_cache_max_bytes: 4 * 1024 * 1024,
                read_cache_dir: None,
                write_spool_dir: Some(spool.path().to_path_buf()),
                profile,
            },
        );

        let old_dir = vfs.lookup(ROOT_INODE, "old_dir").await.unwrap();
        // Create a pending (not yet uploaded) child file inside old_dir
        let pending = vfs.create_file(old_dir.ino, "pending.txt").await.unwrap();
        vfs.write(pending.ino, 0, b"pending-payload").await.unwrap();

        // Rename directory old_dir -> new_dir BEFORE pending.txt flushes
        vfs.rename(ROOT_INODE, "old_dir", ROOT_INODE, "new_dir")
            .await
            .unwrap();
        vfs.flush_all().await.unwrap();

        assert!(
            !remote.path().join("old_dir/pending.txt").exists(),
            "pending child MUST NOT be uploaded back into old_dir"
        );
        assert_eq!(
            std::fs::read(remote.path().join("new_dir/existing.txt")).unwrap(),
            b"already-remote"
        );
        assert_eq!(
            std::fs::read(remote.path().join("new_dir/pending.txt")).unwrap(),
            b"pending-payload"
        );
    }
}
