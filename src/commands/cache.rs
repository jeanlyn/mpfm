use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use opendal::Operator;

use crate::commands::types::FileInfo;
use crate::core::Result;
use crate::protocols::create_protocol;

/// 文件列表排序字段
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FileSortField {
    #[default]
    Name,
    Size,
    Modified,
}

/// 排序方向
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

impl FileSortField {
    /// 首次切换到该列时的默认排序方向（名称默认升序，大小与修改时间默认降序）
    pub fn default_direction(self) -> SortDirection {
        match self {
            Self::Name => SortDirection::Asc,
            Self::Size | Self::Modified => SortDirection::Desc,
        }
    }

    /// 该排序字段是否依赖完整文件元数据（大小或修改时间）
    pub fn needs_metadata(self) -> bool {
        matches!(self, Self::Size | Self::Modified)
    }
}

impl SortDirection {
    pub fn toggled(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

/// 目录列表缓存默认有效期（5 分钟）；写操作与手动刷新会主动精准失效。
const DIR_CACHE_TTL: Duration = Duration::from_secs(300);
/// 最多缓存的目录数量
const DIR_CACHE_MAX_DIRS: usize = 64;
/// 全局缓存的条目总数软上限（防止极端大目录无限制占用内存）
const DIR_CACHE_MAX_TOTAL_ENTRIES: usize = 600_000;
/// 复用的 Operator 缓存上限
const OPERATOR_CACHE_MAX_ENTRIES: usize = 32;

#[derive(Clone)]
struct CachedOperator {
    config_fingerprint: u64,
    operator: Operator,
    last_used: Instant,
}

#[derive(Clone)]
pub struct CachedDirectory {
    pub entries: Arc<Vec<FileInfo>>,
    /// 每个条目预先计算好的小写名称，供排序比较与子串搜索复用，避免 O(N log N) 次重复堆分配
    pub name_lower: Arc<Vec<String>>,
    pub complete: bool,
    /// 所有条目是否已具备完整大小/修改时间元数据（S3/FTP 默认 true，本地 fs 仅在全量 stat 后为 true）
    pub metadata_complete: bool,
    /// 按 `(FileSortField, SortDirection)` 缓存的已排序索引表；`(Name, Asc)` 与 `entries` 原序一致无需额外存储
    pub sorted_indices: HashMap<(FileSortField, SortDirection), Arc<Vec<usize>>>,
    pub cached_at: Instant,
    pub last_accessed: Instant,
}

#[derive(Default)]
struct CacheStore {
    operators: HashMap<String, CachedOperator>,
    directories: HashMap<(String, String), CachedDirectory>,
}

static CACHE_STORE: OnceLock<Mutex<CacheStore>> = OnceLock::new();

fn store() -> &'static Mutex<CacheStore> {
    CACHE_STORE.get_or_init(|| Mutex::new(CacheStore::default()))
}

/// 统一缓存目录键格式：根目录为 `"/"`，子目录为 `"/a/b"`（无尾部斜杠）
pub fn normalize_cache_path(path: &str) -> String {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", trimmed)
    }
}

/// 获取某个文件或目录路径对应的父目录缓存键
pub fn parent_cache_path(path: &str) -> String {
    let norm = normalize_cache_path(path);
    if norm == "/" {
        return "/".to_string();
    }
    match norm.rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

fn compute_config_fingerprint(protocol_type: &str, config: &HashMap<String, String>) -> u64 {
    let mut hasher = DefaultHasher::new();
    protocol_type.hash(&mut hasher);
    let ordered: BTreeMap<&str, &str> = config
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    for (k, v) in ordered {
        k.hash(&mut hasher);
        v.hash(&mut hasher);
    }
    hasher.finish()
}

/// 按 `(connection_id, config_fingerprint)` 复用 `Operator`，保留 HTTP/FTP 连接池。
pub fn get_or_create_operator(
    connection_id: &str,
    protocol_type: &str,
    config: &HashMap<String, String>,
) -> Result<Operator> {
    let fingerprint = compute_config_fingerprint(protocol_type, config);
    let now = Instant::now();

    if let Ok(mut guard) = store().lock() {
        if let Some(entry) = guard.operators.get_mut(connection_id) {
            if entry.config_fingerprint == fingerprint {
                entry.last_used = now;
                return Ok(entry.operator.clone());
            }
        }
    }

    let protocol = create_protocol(protocol_type, config)?;
    let operator = protocol.create_operator()?;

    if let Ok(mut guard) = store().lock() {
        if guard.operators.len() >= OPERATOR_CACHE_MAX_ENTRIES
            && !guard.operators.contains_key(connection_id)
        {
            if let Some(oldest_key) = guard
                .operators
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            {
                guard.operators.remove(&oldest_key);
            }
        }
        guard.operators.insert(
            connection_id.to_string(),
            CachedOperator {
                config_fingerprint: fingerprint,
                operator: operator.clone(),
                last_used: now,
            },
        );
    }

    Ok(operator)
}

/// 读取未过期的完整目录缓存
pub fn get_cached_directory(connection_id: &str, path: &str) -> Option<CachedDirectory> {
    let key = (connection_id.to_string(), normalize_cache_path(path));
    let now = Instant::now();
    let mut guard = store().lock().ok()?;
    let expired = guard
        .directories
        .get(&key)
        .map(|entry| now.duration_since(entry.cached_at) > DIR_CACHE_TTL)
        .unwrap_or(false);
    if expired {
        guard.directories.remove(&key);
        return None;
    }
    let entry = guard.directories.get_mut(&key)?;
    entry.last_accessed = now;
    Some(entry.clone())
}

/// 写入或更新目录列表缓存（默认标记 `metadata_complete = true`，用于列表自带完整元数据的后端）
pub fn put_cached_directory(
    connection_id: &str,
    path: &str,
    entries: Arc<Vec<FileInfo>>,
    complete: bool,
) -> CachedDirectory {
    put_cached_directory_with_metadata(connection_id, path, entries, complete, true)
}

/// 写入或更新目录列表缓存（显式指定 `metadata_complete`，一次性预计算小写排序键）
pub fn put_cached_directory_with_metadata(
    connection_id: &str,
    path: &str,
    entries: Arc<Vec<FileInfo>>,
    complete: bool,
    metadata_complete: bool,
) -> CachedDirectory {
    let key = (connection_id.to_string(), normalize_cache_path(path));
    let now = Instant::now();
    let name_lower = Arc::new(build_name_lower_keys(&entries));
    let cached = CachedDirectory {
        entries,
        name_lower,
        complete,
        metadata_complete,
        sorted_indices: HashMap::new(),
        cached_at: now,
        last_accessed: now,
    };

    if let Ok(mut guard) = store().lock() {
        guard.directories.insert(key.clone(), cached.clone());
        evict_directories_if_needed(&mut guard.directories, &key);
    }

    cached
}

/// 同步快路径：仅当目录缓存已完成、元数据完整，且目标排序索引已经就绪（或为默认 `(Name, Asc)`）时才直接 O(page_size) 切片返回。
/// 首次切换到某个非默认排序列时会返回 `None`，让后台线程构建并缓存索引，避免在 UI 线程同步排序数十万条目。
pub fn try_slice_cached_sorted_page(
    connection_id: &str,
    path: &str,
    field: FileSortField,
    direction: SortDirection,
    page: usize,
    page_size: usize,
) -> Option<(Vec<FileInfo>, usize)> {
    let key = (connection_id.to_string(), normalize_cache_path(path));
    let now = Instant::now();
    let mut guard = store().lock().ok()?;
    let expired = guard
        .directories
        .get(&key)
        .map(|entry| now.duration_since(entry.cached_at) > DIR_CACHE_TTL)
        .unwrap_or(false);
    if expired {
        guard.directories.remove(&key);
        return None;
    }

    let entry = guard.directories.get_mut(&key)?;
    if !entry.complete || !entry.metadata_complete {
        return None;
    }
    entry.last_accessed = now;

    let total = entry.entries.len();
    let (eff_page, eff_size) = if total <= 100 && page == 0 {
        (0, total.max(1))
    } else {
        (page, page_size)
    };

    if field == FileSortField::Name && direction == SortDirection::Asc {
        let files = slice_page(&entry.entries, eff_page, eff_size);
        return Some((files, total));
    }

    let indices = entry.sorted_indices.get(&(field, direction))?.clone();
    let entries = entry.entries.clone();
    drop(guard);

    let files = slice_by_indices(&entries, Some(&indices), eff_page, eff_size);
    Some((files, total))
}

/// 获取或构建并缓存指定 `(field, direction)` 的排序索引（在后台线程调用，不在持锁状态下排序）。
/// 当 `(field, direction) == (Name, Asc)` 时返回 `None`，表示直接复用 `entries` 原顺序。
pub fn get_or_build_sorted_indices(
    connection_id: &str,
    path: &str,
    entries: &Arc<Vec<FileInfo>>,
    name_lower: &Arc<Vec<String>>,
    field: FileSortField,
    direction: SortDirection,
) -> Option<Arc<Vec<usize>>> {
    if field == FileSortField::Name && direction == SortDirection::Asc {
        return None;
    }

    let key = (connection_id.to_string(), normalize_cache_path(path));
    if let Ok(mut guard) = store().lock() {
        if let Some(cached) = guard.directories.get_mut(&key) {
            if Arc::ptr_eq(&cached.entries, entries) {
                cached.last_accessed = Instant::now();
                if let Some(existing) = cached.sorted_indices.get(&(field, direction)) {
                    return Some(existing.clone());
                }
            }
        }
    }

    // 在锁外构建排序索引，避免阻塞其他目录访问或 UI 快路径
    let built = Arc::new(build_sorted_indices(entries, name_lower, field, direction));

    if let Ok(mut guard) = store().lock() {
        if let Some(cached) = guard.directories.get_mut(&key) {
            if Arc::ptr_eq(&cached.entries, entries) {
                cached
                    .sorted_indices
                    .insert((field, direction), built.clone());
            }
        }
    }

    Some(built)
}

fn evict_directories_if_needed(
    directories: &mut HashMap<(String, String), CachedDirectory>,
    protected_key: &(String, String),
) {
    loop {
        let total_entries: usize = directories.values().map(|v| v.entries.len()).sum();
        if directories.len() <= DIR_CACHE_MAX_DIRS && total_entries <= DIR_CACHE_MAX_TOTAL_ENTRIES {
            break;
        }
        let victim = directories
            .iter()
            .filter(|(k, _)| *k != protected_key)
            .min_by_key(|(_, v)| v.last_accessed)
            .map(|(k, _)| k.clone());
        match victim {
            Some(k) => {
                directories.remove(&k);
            }
            None => break,
        }
    }
}

/// 精准失效单个目录的缓存
pub fn invalidate_directory(connection_id: &str, path: &str) {
    let key = (connection_id.to_string(), normalize_cache_path(path));
    if let Ok(mut guard) = store().lock() {
        guard.directories.remove(&key);
    }
}

/// 失效某目录及其所有子目录缓存（用于删除/重命名目录等操作）
pub fn invalidate_directory_subtree(connection_id: &str, path: &str) {
    let norm = normalize_cache_path(path);
    let prefix = if norm == "/" {
        "/".to_string()
    } else {
        format!("{}/", norm)
    };
    if let Ok(mut guard) = store().lock() {
        guard.directories.retain(|(cid, dir), _| {
            if cid != connection_id {
                return true;
            }
            if norm == "/" {
                return false;
            }
            dir != &norm && !dir.starts_with(&prefix)
        });
    }
}

/// 失效整个连接的目录缓存与 Operator 缓存（用于编辑/删除连接、切换 S3 存储桶）
pub fn invalidate_connection(connection_id: &str) {
    if let Ok(mut guard) = store().lock() {
        guard.operators.remove(connection_id);
        guard.directories.retain(|(cid, _), _| cid != connection_id);
    }
}

/// 为一组文件条目一次性预计算小写排序/搜索键
pub fn build_name_lower_keys(entries: &[FileInfo]) -> Vec<String> {
    entries.iter().map(|e| e.name.to_lowercase()).collect()
}

fn cmp_name_with_lower(
    a_name: &str,
    a_lower: &str,
    b_name: &str,
    b_lower: &str,
) -> std::cmp::Ordering {
    a_lower.cmp(b_lower).then_with(|| a_name.cmp(b_name))
}

fn compare_file_infos_with_lower(
    a: &FileInfo,
    a_lower: &str,
    b: &FileInfo,
    b_lower: &str,
    field: FileSortField,
    direction: SortDirection,
) -> std::cmp::Ordering {
    match (a.is_dir, b.is_dir) {
        (true, false) => return std::cmp::Ordering::Less,
        (false, true) => return std::cmp::Ordering::Greater,
        _ => {}
    }

    let raw = match field {
        FileSortField::Name => cmp_name_with_lower(&a.name, a_lower, &b.name, b_lower),
        FileSortField::Size => {
            if a.is_dir && b.is_dir {
                return cmp_name_with_lower(&a.name, a_lower, &b.name, b_lower);
            }
            match (a.size, b.size) {
                (Some(sa), Some(sb)) => sa.cmp(&sb),
                (Some(_), None) => return std::cmp::Ordering::Less,
                (None, Some(_)) => return std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
        }
        FileSortField::Modified => match (a.modified.as_deref(), b.modified.as_deref()) {
            (Some(ma), Some(mb)) => ma.cmp(mb),
            (Some(_), None) => return std::cmp::Ordering::Less,
            (None, Some(_)) => return std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        },
    };

    let directed = match direction {
        SortDirection::Asc => raw,
        SortDirection::Desc => raw.reverse(),
    };
    directed.then_with(|| cmp_name_with_lower(&a.name, a_lower, &b.name, b_lower))
}

/// 比较两个文件条目：目录始终优先，再按指定列与方向排序。
pub fn compare_file_infos(
    a: &FileInfo,
    b: &FileInfo,
    field: FileSortField,
    direction: SortDirection,
) -> std::cmp::Ordering {
    let a_lower = a.name.to_lowercase();
    let b_lower = b.name.to_lowercase();
    compare_file_infos_with_lower(a, &a_lower, b, &b_lower, field, direction)
}

/// 基于预计算好的小写键构建排序后的下标数组（比较过程中零堆分配）
pub fn build_sorted_indices(
    entries: &[FileInfo],
    name_lower: &[String],
    field: FileSortField,
    direction: SortDirection,
) -> Vec<usize> {
    debug_assert_eq!(entries.len(), name_lower.len());
    let mut indices: Vec<usize> = (0..entries.len()).collect();
    indices.sort_unstable_by(|&i, &j| {
        compare_file_infos_with_lower(
            &entries[i],
            &name_lower[i],
            &entries[j],
            &name_lower[j],
            field,
            direction,
        )
    });
    indices
}

/// 统一目录默认排序规则：目录在前，名称升序（大小写不敏感）
pub fn sort_file_infos(entries: &mut [FileInfo]) {
    sort_file_infos_by(entries, FileSortField::Name, SortDirection::Asc);
}

/// 按指定字段与方向原地排序文件列表（每个条目仅计算一次小写排序键，并原址置换，无条目克隆）
pub fn sort_file_infos_by(
    entries: &mut [FileInfo],
    field: FileSortField,
    direction: SortDirection,
) {
    if entries.len() <= 1 {
        return;
    }
    let name_lower = build_name_lower_keys(entries);
    let mut indices = build_sorted_indices(entries, &name_lower, field, direction);
    for i in 0..indices.len() {
        if indices[i] == i {
            continue;
        }
        let mut cur = i;
        loop {
            let next = indices[cur];
            indices[cur] = cur;
            if next == i {
                break;
            }
            entries.swap(cur, next);
            cur = next;
        }
    }
}

/// 从已按默认 `(Name, Asc)` 排序的缓存条目中切出指定分页
pub fn slice_page(entries: &[FileInfo], page: usize, page_size: usize) -> Vec<FileInfo> {
    let page_size = page_size.max(1);
    let start = page.saturating_mul(page_size);
    if start >= entries.len() {
        return Vec::new();
    }
    let end = std::cmp::min(start + page_size, entries.len());
    entries[start..end].to_vec()
}

/// 按已构建的排序索引（或 `None` 表示原序）直接 O(page_size) 切片
pub fn slice_by_indices(
    entries: &[FileInfo],
    indices: Option<&[usize]>,
    page: usize,
    page_size: usize,
) -> Vec<FileInfo> {
    let Some(indices) = indices else {
        return slice_page(entries, page, page_size);
    };
    let page_size = page_size.max(1);
    let start = page.saturating_mul(page_size);
    if start >= indices.len() {
        return Vec::new();
    }
    let end = std::cmp::min(start + page_size, indices.len());
    indices[start..end]
        .iter()
        .map(|&idx| entries[idx].clone())
        .collect()
}

/// 按指定列与方向对全量缓存做索引排序后切片，仅克隆当前页的条目（避免大目录全量深拷贝）
pub fn sort_and_slice_page(
    entries: &[FileInfo],
    field: FileSortField,
    direction: SortDirection,
    page: usize,
    page_size: usize,
) -> Vec<FileInfo> {
    if field == FileSortField::Name && direction == SortDirection::Asc {
        return slice_page(entries, page, page_size);
    }

    let page_size = page_size.max(1);
    let start = page.saturating_mul(page_size);
    if start >= entries.len() {
        return Vec::new();
    }

    let name_lower = build_name_lower_keys(entries);
    let indices = build_sorted_indices(entries, &name_lower, field, direction);
    slice_by_indices(entries, Some(&indices), page, page_size)
}

/// 在已排序的缓存条目中执行大小写不敏感的子串搜索并分页
pub fn search_slice_page(
    entries: &[FileInfo],
    query: &str,
    page: usize,
    page_size: usize,
) -> (Vec<FileInfo>, usize) {
    search_sort_and_slice_page(
        entries,
        query,
        FileSortField::Name,
        SortDirection::Asc,
        page,
        page_size,
    )
}

/// 复用预计算小写键过滤出所有匹配子串的候选条目（供本地 FS 按大小/时间排序搜索时先补齐元数据）
pub fn search_matching_entries(
    entries: &[FileInfo],
    name_lower: &[String],
    query: &str,
) -> Vec<FileInfo> {
    debug_assert_eq!(entries.len(), name_lower.len());
    let query_lower = query.to_lowercase();
    entries
        .iter()
        .zip(name_lower.iter())
        .filter(|(_, lower)| lower.contains(&query_lower))
        .map(|(item, _)| item.clone())
        .collect()
}

/// 复用预计算小写键在缓存条目中搜索并按指定字段/方向全局排序后分页
pub fn search_sort_and_slice_page_with_lower(
    entries: &[FileInfo],
    name_lower: &[String],
    query: &str,
    field: FileSortField,
    direction: SortDirection,
    page: usize,
    page_size: usize,
) -> (Vec<FileInfo>, usize) {
    debug_assert_eq!(entries.len(), name_lower.len());
    let query_lower = query.to_lowercase();
    let page_size = page_size.max(1);
    let start = page.saturating_mul(page_size);

    if field == FileSortField::Name && direction == SortDirection::Asc {
        let end = start + page_size;
        let mut matched_total = 0usize;
        let mut page_items = Vec::with_capacity(page_size);
        for (item, lower) in entries.iter().zip(name_lower.iter()) {
            if lower.contains(&query_lower) {
                if matched_total >= start && matched_total < end {
                    page_items.push(item.clone());
                }
                matched_total += 1;
            }
        }
        return (page_items, matched_total);
    }

    let mut matched_indices: Vec<usize> = name_lower
        .iter()
        .enumerate()
        .filter(|(_, lower)| lower.contains(&query_lower))
        .map(|(idx, _)| idx)
        .collect();
    let total = matched_indices.len();
    if start >= total {
        return (Vec::new(), total);
    }
    matched_indices.sort_unstable_by(|&i, &j| {
        compare_file_infos_with_lower(
            &entries[i],
            &name_lower[i],
            &entries[j],
            &name_lower[j],
            field,
            direction,
        )
    });
    let end = std::cmp::min(start + page_size, total);
    let page_items = matched_indices[start..end]
        .iter()
        .map(|&idx| entries[idx].clone())
        .collect();
    (page_items, total)
}

/// 在缓存条目中搜索并按指定字段/方向全局排序后分页
pub fn search_sort_and_slice_page(
    entries: &[FileInfo],
    query: &str,
    field: FileSortField,
    direction: SortDirection,
    page: usize,
    page_size: usize,
) -> (Vec<FileInfo>, usize) {
    let name_lower = build_name_lower_keys(entries);
    search_sort_and_slice_page_with_lower(
        entries,
        &name_lower,
        query,
        field,
        direction,
        page,
        page_size,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_item(name: &str, is_dir: bool) -> FileInfo {
        FileInfo {
            name: name.to_string(),
            path: if is_dir {
                format!("{name}/")
            } else {
                name.to_string()
            },
            is_dir,
            size: if is_dir { None } else { Some(128) },
            modified: None,
        }
    }

    #[test]
    fn normalizes_paths_and_parents_consistently() {
        assert_eq!(normalize_cache_path(""), "/");
        assert_eq!(normalize_cache_path("/"), "/");
        assert_eq!(
            normalize_cache_path("excel/2026-11-03/"),
            "/excel/2026-11-03"
        );
        assert_eq!(parent_cache_path("/"), "/");
        assert_eq!(parent_cache_path("/excel"), "/");
        assert_eq!(
            parent_cache_path("/excel/2026-11-03/a.xlsx"),
            "/excel/2026-11-03"
        );
    }

    #[test]
    fn caches_slices_searches_and_invalidates_subtrees() {
        let cid = "test-cache-conn-1";
        invalidate_connection(cid);

        let mut items = vec![
            make_item("b.png", false),
            make_item("alpha", true),
            make_item("a.png", false),
            make_item("beta", true),
        ];
        sort_file_infos(&mut items);
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "beta", "a.png", "b.png"]
        );

        put_cached_directory(cid, "/excel", Arc::new(items.clone()), true);
        put_cached_directory(cid, "/excel/sub", Arc::new(items), true);

        let cached = get_cached_directory(cid, "excel/").expect("cache hit");
        assert!(cached.complete);
        assert_eq!(slice_page(&cached.entries, 0, 2).len(), 2);
        assert_eq!(slice_page(&cached.entries, 1, 2)[0].name, "a.png");

        let (matched, total) = search_slice_page(&cached.entries, ".PNG", 0, 10);
        assert_eq!(total, 2);
        assert_eq!(matched[0].name, "a.png");

        invalidate_directory_subtree(cid, "/excel");
        assert!(get_cached_directory(cid, "/excel").is_none());
        assert!(get_cached_directory(cid, "/excel/sub").is_none());
    }

    #[test]
    fn sorts_by_name_size_and_modified_keeping_dirs_first() {
        let mut items = vec![
            FileInfo {
                name: "small.txt".to_string(),
                path: "small.txt".to_string(),
                is_dir: false,
                size: Some(10),
                modified: Some("2026-12-01T10:00:00Z".to_string()),
            },
            FileInfo {
                name: "Big.txt".to_string(),
                path: "Big.txt".to_string(),
                is_dir: false,
                size: Some(500),
                modified: Some("2026-12-03T10:00:00Z".to_string()),
            },
            FileInfo {
                name: "zeta".to_string(),
                path: "zeta/".to_string(),
                is_dir: true,
                size: None,
                modified: None,
            },
            FileInfo {
                name: "alpha".to_string(),
                path: "alpha/".to_string(),
                is_dir: true,
                size: None,
                modified: None,
            },
            FileInfo {
                name: "no_time.txt".to_string(),
                path: "no_time.txt".to_string(),
                is_dir: false,
                size: Some(100),
                modified: None,
            },
        ];
        sort_file_infos(&mut items);

        // Size descending: dirs stay first (alpha, zeta), then Big(500), no_time(100), small(10)
        let by_size_desc =
            sort_and_slice_page(&items, FileSortField::Size, SortDirection::Desc, 0, 10);
        assert_eq!(
            by_size_desc
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "zeta", "Big.txt", "no_time.txt", "small.txt"]
        );

        // Modified descending: dirs first, then newest -> oldest, None last
        let by_mod_desc =
            sort_and_slice_page(&items, FileSortField::Modified, SortDirection::Desc, 0, 10);
        assert_eq!(
            by_mod_desc
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "zeta", "Big.txt", "small.txt", "no_time.txt"]
        );

        // Name descending: dirs first reversed (zeta, alpha), then files reversed
        let by_name_desc =
            sort_and_slice_page(&items, FileSortField::Name, SortDirection::Desc, 0, 10);
        assert_eq!(
            by_name_desc
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>(),
            vec!["zeta", "alpha", "small.txt", "no_time.txt", "Big.txt"]
        );

        // Search + sort by size ascending
        let (matched, total) = search_sort_and_slice_page(
            &items,
            ".txt",
            FileSortField::Size,
            SortDirection::Asc,
            0,
            2,
        );
        assert_eq!(total, 3);
        assert_eq!(
            matched.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["small.txt", "no_time.txt"]
        );
    }

    #[test]
    fn caches_sorted_indices_and_gates_ui_fast_path() {
        let cid = "test-cache-sorted-index";
        invalidate_connection(cid);

        let mut items = vec![
            FileInfo {
                name: "a.bin".to_string(),
                path: "a.bin".to_string(),
                is_dir: false,
                size: Some(10),
                modified: None,
            },
            FileInfo {
                name: "b.bin".to_string(),
                path: "b.bin".to_string(),
                is_dir: false,
                size: Some(900),
                modified: None,
            },
            FileInfo {
                name: "c.bin".to_string(),
                path: "c.bin".to_string(),
                is_dir: false,
                size: Some(50),
                modified: None,
            },
        ];
        sort_file_infos(&mut items);

        // 元数据不完整时，UI 同步快路径应拒绝直接返回
        put_cached_directory_with_metadata(cid, "/dir", Arc::new(items.clone()), true, false);
        assert!(try_slice_cached_sorted_page(
            cid,
            "/dir",
            FileSortField::Name,
            SortDirection::Asc,
            0,
            2
        )
        .is_none());

        // 元数据完整后：默认 (Name, Asc) 直接 0ms 命中；冷的 (Size, Desc) 返回 None 交由后台构建
        let cached = put_cached_directory_with_metadata(cid, "/dir", Arc::new(items), true, true);
        let (default_page, total) = try_slice_cached_sorted_page(
            cid,
            "/dir",
            FileSortField::Name,
            SortDirection::Asc,
            0,
            2,
        )
        .expect("default sort should hit sync fast path");
        assert_eq!(total, 3);
        assert_eq!(default_page[0].name, "a.bin");

        assert!(
            try_slice_cached_sorted_page(
                cid,
                "/dir",
                FileSortField::Size,
                SortDirection::Desc,
                0,
                2
            )
            .is_none(),
            "未预热的非默认排序索引不应在 UI 线程同步构建"
        );

        // 后台构建并缓存索引后，UI 同步快路径即可直接 O(page_size) 切片命中
        let idx = get_or_build_sorted_indices(
            cid,
            "/dir",
            &cached.entries,
            &cached.name_lower,
            FileSortField::Size,
            SortDirection::Desc,
        )
        .expect("non-default sort should produce indices");
        assert_eq!(idx.len(), 3);

        let (size_page, _) = try_slice_cached_sorted_page(
            cid,
            "/dir",
            FileSortField::Size,
            SortDirection::Desc,
            0,
            2,
        )
        .expect("warmed sorted index should hit sync fast path");
        assert_eq!(
            size_page
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>(),
            vec!["b.bin", "c.bin", "a.bin"]
        );

        invalidate_connection(cid);
    }
}
