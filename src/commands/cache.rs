use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use opendal::Operator;

use crate::commands::types::FileInfo;
use crate::core::Result;
use crate::protocols::create_protocol;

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
    pub complete: bool,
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

/// 写入或更新目录列表缓存（支持流式阶段性写入与最终完成态写入）
pub fn put_cached_directory(
    connection_id: &str,
    path: &str,
    entries: Arc<Vec<FileInfo>>,
    complete: bool,
) {
    let key = (connection_id.to_string(), normalize_cache_path(path));
    let now = Instant::now();
    let Ok(mut guard) = store().lock() else {
        return;
    };

    guard.directories.insert(
        key.clone(),
        CachedDirectory {
            entries,
            complete,
            cached_at: now,
            last_accessed: now,
        },
    );

    evict_directories_if_needed(&mut guard.directories, &key);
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

/// 统一目录排序规则：目录在前，名称字典序升序
pub fn sort_file_infos(entries: &mut [FileInfo]) {
    entries.sort_unstable_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.cmp(&b.name),
    });
}

/// 从已排序的缓存条目中切出指定分页
pub fn slice_page(entries: &[FileInfo], page: usize, page_size: usize) -> Vec<FileInfo> {
    let page_size = page_size.max(1);
    let start = page.saturating_mul(page_size);
    if start >= entries.len() {
        return Vec::new();
    }
    let end = std::cmp::min(start + page_size, entries.len());
    entries[start..end].to_vec()
}

/// 在已排序的缓存条目中执行大小写不敏感的子串搜索并分页
pub fn search_slice_page(
    entries: &[FileInfo],
    query: &str,
    page: usize,
    page_size: usize,
) -> (Vec<FileInfo>, usize) {
    let query_lower = query.to_lowercase();
    let page_size = page_size.max(1);
    let start = page.saturating_mul(page_size);
    let end = start + page_size;

    let mut matched_total = 0usize;
    let mut page_items = Vec::with_capacity(page_size);

    for item in entries {
        if item.name.to_lowercase().contains(&query_lower) {
            if matched_total >= start && matched_total < end {
                page_items.push(item.clone());
            }
            matched_total += 1;
        }
    }

    (page_items, matched_total)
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
}
