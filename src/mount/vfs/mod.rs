pub mod inode;
pub mod noise_filter;
pub mod path_norm;

use std::collections::HashMap;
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
    pub fn file(ino: u64, size: u64, mtime_secs: u64, read_only: bool, etag: Option<String>) -> Self {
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

#[derive(Debug, Default)]
pub struct VfsMetricsAtomic {
    pub bytes_read: AtomicU64,
    pub bytes_written: AtomicU64,
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
}

impl VfsMetricsAtomic {
    pub fn snapshot(&self) -> MountMetricsSnapshot {
        MountMetricsSnapshot {
            bytes_read: self.bytes_read.load(Ordering::Relaxed),
            bytes_written: self.bytes_written.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            cache_misses: self.cache_misses.load(Ordering::Relaxed),
            ..Default::default()
        }
    }
}

pub struct VfsConfig {
    pub connection_id: String,
    pub sub_prefix: String,
    pub read_only: bool,
    pub ignore_os_junk: bool,
    pub dir_cache_ttl: Duration,
    pub profile: MountProtocolProfile,
}

/// 跨平台、多协议统一 VFS 引擎
pub struct VfsEngine {
    operator: Operator,
    config: VfsConfig,
    inodes: Mutex<InodeTable>,
    meta_cache: Mutex<MetaCache>,
    junk_store: Mutex<EphemeralJunkStore>,
    read_sem: Arc<Semaphore>,
    write_sem: Arc<Semaphore>,
    metrics: Arc<VfsMetricsAtomic>,
    mounted_at_secs: u64,
}

impl VfsEngine {
    pub fn new(operator: Operator, config: VfsConfig) -> Self {
        let read_permits = config.profile.max_read_concurrency.max(1);
        let write_permits = config.profile.max_write_concurrency.max(1);
        let mounted_at_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        Self {
            operator,
            config,
            inodes: Mutex::new(InodeTable::new()),
            meta_cache: Mutex::new(MetaCache::default()),
            junk_store: Mutex::new(EphemeralJunkStore::default()),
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
        self.metrics.snapshot()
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

    /// 获取指定 Inode 属性（优先走 L1 内存缓存，根目录与虚拟标记文件零网络开销）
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

    /// 按 VFS 路径获取属性（支持 OS 噪声拦截、L1 属性缓存、负缓存、OpenDAL 兜底）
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

        // 1. 查 L1 属性缓存与负缓存
        {
            let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
            let now = Instant::now();
            if let Some(hit) = cache.attrs.get(&path) {
                if now.duration_since(hit.cached_at) <= self.config.dir_cache_ttl {
                    self.metrics.cache_hits.fetch_add(1, Ordering::Relaxed);
                    return Ok(hit.attr.clone());
                }
                cache.attrs.remove(&path);
            }
            if let Some(&neg_at) = cache.negative.get(&path) {
                if now.duration_since(neg_at) <= self.config.profile.negative_cache_ttl {
                    self.metrics.cache_hits.fetch_add(1, Ordering::Relaxed);
                    return Err(VfsError::NotFound);
                }
                cache.negative.remove(&path);
            }
        }

        // 2. 若父目录已有有效缓存，直接从父目录缓存解析（避免单文件 HEAD 风暴）
        let (parent, _) = split_vfs_parent(&path);
        if self.has_fresh_dir_cache(&parent) {
            // 父目录刚列过但 attr 缓存里没有 => 确认不存在，写入负缓存
            self.record_negative(&path);
            self.metrics.cache_hits.fetch_add(1, Ordering::Relaxed);
            return Err(VfsError::NotFound);
        }

        // 3. 穿透到 OpenDAL stat（先尝试文件，再尝试目录前缀）
        self.metrics.cache_misses.fetch_add(1, Ordering::Relaxed);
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

        // 尝试作为目录 stat（兼容 S3 虚拟前缀目录）
        let dir_key = to_opendal_key(&self.config.sub_prefix, &path, true);
        match self.operator.stat(&dir_key).await {
            Ok(meta) if meta.mode() == EntryMode::DIR => {
                let attr = self.meta_to_attr(&path, &meta);
                self.put_attr_cache(&path, attr.clone());
                return Ok(attr);
            }
            Ok(_) | Err(_) => {}
        }

        // S3 虚拟目录可能没有显式 `dir/` 占位对象，用 limit(1) 探测是否存在子对象
        if self.config.profile.virtual_directories {
            match self.operator.lister_with(&dir_key).limit(1).await {
                Ok(mut lister) => {
                    if lister.try_next().await.ok().flatten().is_some() {
                        let ino = self.alloc_inode(&path);
                        let attr = VfsAttr::dir(ino, self.mounted_at_secs, self.config.read_only);
                        self.put_attr_cache(&path, attr.clone());
                        return Ok(attr);
                    }
                }
                Err(_) => {}
            }
        }

        self.record_negative(&path);
        Err(VfsError::NotFound)
    }

    /// 在父目录 Inode 下按名称查找子节点（自动处理 macOS NFD -> NFC 归一化与 OS 噪声过滤）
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

        // 若父目录尚未缓存，先预热目录（一次 ListObjects 拉齐全部子项属性，杜绝 N+1 HEAD）
        if !self.has_fresh_dir_cache(&parent_path) && !self.has_fresh_attr_or_negative(&child_path)
        {
            let _ = self.readdir(parent_ino).await;
        }

        self.getattr_by_path(&child_path).await
    }

    /// 列出目录内容（一次 OpenDAL list_with 拉齐完整元数据并批量回填 L1 属性缓存）
    pub async fn readdir(&self, dir_ino: u64) -> VfsResult<Arc<Vec<VfsDirEntry>>> {
        let dir_path = self.path_of_inode(dir_ino)?;

        // 1. 命中目录缓存直接返回
        {
            let mut cache = self.meta_cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(hit) = cache.dirs.get(&dir_path) {
                if Instant::now().duration_since(hit.cached_at) <= self.config.dir_cache_ttl {
                    self.metrics.cache_hits.fetch_add(1, Ordering::Relaxed);
                    return Ok(hit.entries.clone());
                }
                cache.dirs.remove(&dir_path);
            }
        }

        self.metrics.cache_misses.fetch_add(1, Ordering::Relaxed);
        let _permit = self
            .read_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("read semaphore closed".into()))?;

        let list_key = to_opendal_key(&self.config.sub_prefix, &dir_path, true);
        let list_has_size = self.operator.info().full_capability().list_has_content_length;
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

            let Some(child_vfs_path) = join_vfs_child(&dir_path, &nfc_name) else {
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
                // 若对象存储同时返回了同名目录和空占位对象，优先保留目录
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

        // 根目录虚拟暴露 .metadata_never_index 阻止 macOS Spotlight 扫桶
        if dir_path == "/" && self.config.ignore_os_junk {
            entries.push(VfsDirEntry {
                name: ".metadata_never_index".to_string(),
                attr: VfsAttr::file(
                    SPOTLIGHT_OPTOUT_INODE,
                    0,
                    self.mounted_at_secs,
                    true,
                    None,
                ),
            });
        }

        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let entries_arc = Arc::new(entries);

        // 批量写入 L1 目录与属性缓存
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
                dir_path,
                CachedDirListing {
                    entries: entries_arc.clone(),
                    cached_at: now,
                },
            );
        }

        Ok(entries_arc)
    }

    /// 按偏移读取文件字节（基础路径，将在 Feature 3 中升级为 L2 分块缓存 + 预读 + 磁盘 LRU）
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

        let attr = self.getattr_by_path(&path).await?;
        if attr.kind == VfsNodeKind::Directory {
            return Err(VfsError::IsDir);
        }
        if offset >= attr.size || size == 0 {
            return Ok((Vec::new(), offset >= attr.size));
        }

        let end = offset.saturating_add(size as u64).min(attr.size);
        let key = to_opendal_key(&self.config.sub_prefix, &path, false);
        let _permit = self
            .read_sem
            .acquire()
            .await
            .map_err(|_| VfsError::Io("read semaphore closed".into()))?;

        let data = if self.config.profile.supports_range_read {
            self.operator
                .read_with(&key)
                .range(offset..end)
                .await
                .map_err(map_opendal_err)?
                .to_vec()
        } else {
            let full = self.operator.read(&key).await.map_err(map_opendal_err)?.to_vec();
            let start_idx = (offset as usize).min(full.len());
            let end_idx = (end as usize).min(full.len());
            full[start_idx..end_idx].to_vec()
        };

        self.metrics
            .bytes_read
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        let eof = offset.saturating_add(data.len() as u64) >= attr.size;
        Ok((data, eof))
    }

    /// 写操作统一只读防线（默认只读，任何写操作在未开启写入时立刻返回 EROFS）
    fn ensure_writable(&self) -> VfsResult<()> {
        if self.config.read_only {
            Err(VfsError::ReadOnly)
        } else {
            Ok(())
        }
    }

    /// 创建文件（若为 OS 垃圾文件仅写内存；只读模式下对真实文件拒绝并返回 EROFS）
    pub async fn create_file(&self, parent_ino: u64, name: &str) -> VfsResult<VfsAttr> {
        let parent_path = self.path_of_inode(parent_ino)?;
        let child_path = join_vfs_child(&parent_path, name)
            .ok_or_else(|| VfsError::InvalidInput(name.to_string()))?;

        if self.config.ignore_os_junk && is_os_junk_path(&child_path) {
            let mut junk = self.junk_store.lock().unwrap_or_else(|p| p.into_inner());
            junk.create_empty(child_path.clone(), false);
            drop(junk);
            return self.getattr_ephemeral_junk(&child_path);
        }
        self.ensure_writable()?;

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
        let now = now_unix_secs();
        let attr = VfsAttr::file(ino, 0, now, false, None);
        self.put_attr_cache(&child_path, attr.clone());
        self.invalidate_dir_cache(&parent_path);
        self.notify_shared_cache_dir(&parent_path);
        Ok(attr)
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

    fn invalidate_subtree(&self, path: &str) {
        let prefix = if path == "/" {
            "/".to_string()
        } else {
            format!("{}/", path)
        };
        {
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
        {
            let mut inodes = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
            inodes.remove_subtree(path);
        }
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

    #[tokio::test]
    async fn read_only_vfs_lists_reads_and_blocks_writes() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
        std::fs::write(tmp.path().join("docs/résumé.txt"), b"hello mpfm vfs").unwrap();

        let op = make_fs_operator(tmp.path());
        let vfs = VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "test-conn".to_string(),
                sub_prefix: "/".to_string(),
                read_only: true,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                profile: MountProtocolProfile::for_test_backend(),
            },
        );

        // Root readdir exposes docs and virtual .metadata_never_index
        let root_entries = vfs.readdir(ROOT_INODE).await.unwrap();
        assert!(root_entries.iter().any(|e| e.name == "docs"));
        assert!(root_entries
            .iter()
            .any(|e| e.name == ".metadata_never_index"));

        // Lookup with macOS NFD filename resolves to NFC file on storage!
        let docs = vfs.lookup(ROOT_INODE, "docs").await.unwrap();
        let nfd_name = "re\u{0301}sume\u{0301}.txt";
        let file = vfs.lookup(docs.ino, nfd_name).await.unwrap();
        assert_eq!(file.size, 14);

        let (chunk, eof) = vfs.read(file.ino, 6, 4).await.unwrap();
        assert_eq!(chunk, b"mpfm");
        assert!(!eof);

        // Default read-only mode strictly rejects real mutations with EROFS
        assert_eq!(
            vfs.create_file(docs.ino, "new.txt").await.unwrap_err(),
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

        // Finder OS junk lookup returns NotFound without hitting remote, and creates stay ephemeral
        assert_eq!(
            vfs.lookup(docs.ino, ".DS_Store").await.unwrap_err(),
            VfsError::NotFound
        );
        let ds = vfs.create_file(docs.ino, ".DS_Store").await.unwrap();
        assert_eq!(ds.size, 0);
        // Confirm .DS_Store was NEVER created on the underlying remote storage!
        assert!(!tmp.path().join("docs/.DS_Store").exists());
    }

    #[tokio::test]
    async fn negative_cache_absorbs_repeated_missing_lookups() {
        let tmp = TempDir::new().unwrap();
        let op = make_fs_operator(tmp.path());
        let vfs = VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "test-neg".to_string(),
                sub_prefix: "/".to_string(),
                read_only: true,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                profile: MountProtocolProfile::for_test_backend(),
            },
        );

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
        std::fs::create_dir_all(tmp.path().join("keep_dir")).unwrap();
        std::fs::write(tmp.path().join("keep_dir/data.txt"), b"important").unwrap();

        let op = make_fs_operator(tmp.path());
        let vfs = VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "test-rw".to_string(),
                sub_prefix: "/".to_string(),
                read_only: false,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                profile: MountProtocolProfile::for_test_backend(),
            },
        );

        assert_eq!(
            vfs.rmdir(ROOT_INODE, "keep_dir").await.unwrap_err(),
            VfsError::NotEmpty
        );
        assert!(tmp.path().join("keep_dir/data.txt").is_file());
    }
}
