use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 单个虚拟 OS 垃圾文件的内存记录（避免 Finder 写 `.DS_Store` / `._*` 报错，同时绝不污染远端存储）
#[derive(Debug, Clone)]
pub struct EphemeralEntry {
    pub is_dir: bool,
    pub data: Vec<u8>,
    pub mtime_secs: u64,
    pub last_accessed: Instant,
}

/// 判断单级文件名是否为操作系统高频探测的垃圾/元数据文件（Finder / Spotlight / Explorer）
pub fn is_os_junk_name(name: &str) -> bool {
    if name.starts_with("._") && name.len() > 2 {
        return true;
    }
    matches!(
        name,
        ".DS_Store"
            | ".Spotlight-V100"
            | ".fseventsd"
            | ".Trashes"
            | ".TemporaryItems"
            | ".DocumentRevisions-V100"
            | ".localized"
            | ".VolumeIcon.icns"
            | ".ql_disablethumbnails"
            | ".ql_disablecache"
            | ".com.apple.timemachine.donotpresent"
            | "Icon\r"
            | "desktop.ini"
            | "Thumbs.db"
            | "ehthumbs.db"
            | "$RECYCLE.BIN"
            | "System Volume Information"
    )
}

/// 判断某个 VFS 路径中任意路径段是否命中 OS 垃圾文件规则
pub fn is_os_junk_path(vfs_path: &str) -> bool {
    vfs_path
        .trim_matches('/')
        .split('/')
        .any(|seg| !seg.is_empty() && is_os_junk_name(seg))
}

/// 根目录虚拟暴露 `.metadata_never_index`，阻止 macOS Spotlight (`mds`) 扫描整个云端桶
pub fn is_spotlight_optout_path(vfs_path: &str) -> bool {
    vfs_path == "/.metadata_never_index"
}

/// 判断是否为常见编辑器 / Finder 原子保存产生的临时文件（用于延长 L3 写回防抖窗口，合并随后的 rename）
pub fn is_atomic_save_temp_name(name: &str) -> bool {
    name.starts_with(".sb-")
        || name.starts_with("~$")
        || name.starts_with(".goutputstream-")
        || name.starts_with(".#")
        || (name.starts_with('#') && name.ends_with('#') && name.len() > 2)
        || name.ends_with(".tmp")
        || name.ends_with(".part")
        || name.ends_with(".crdownload")
        || name.ends_with('~')
}

/// 有界内存临时存储：吸收 Finder/Explorer 对 `.DS_Store` / `._*` 等文件的读写，绝不穿透到远端
pub struct EphemeralJunkStore {
    entries: HashMap<String, EphemeralEntry>,
    total_bytes: usize,
    max_bytes: usize,
    max_entries: usize,
}

impl Default for EphemeralJunkStore {
    fn default() -> Self {
        Self::new(8 * 1024 * 1024, 1024)
    }
}

impl EphemeralJunkStore {
    pub fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_bytes,
            max_entries,
        }
    }

    fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    pub fn get(&mut self, path: &str) -> Option<&EphemeralEntry> {
        let entry = self.entries.get_mut(path)?;
        entry.last_accessed = Instant::now();
        Some(entry)
    }

    pub fn upsert_file(&mut self, path: String, offset: u64, data: &[u8]) -> usize {
        let now = Instant::now();
        let mtime = Self::now_unix_secs();
        let entry = self
            .entries
            .entry(path.clone())
            .or_insert_with(|| EphemeralEntry {
                is_dir: false,
                data: Vec::new(),
                mtime_secs: mtime,
                last_accessed: now,
            });
        let old_len = entry.data.len();
        let end = (offset as usize).saturating_add(data.len());
        // 单个 OS 元数据文件限制在 1 MiB 以内，防止异常膨胀
        if end > 1024 * 1024 {
            return entry.data.len();
        }
        if entry.data.len() < end {
            entry.data.resize(end, 0);
        }
        entry.data[offset as usize..end].copy_from_slice(data);
        entry.mtime_secs = mtime;
        entry.last_accessed = now;
        let new_len = entry.data.len();
        if new_len >= old_len {
            self.total_bytes += new_len - old_len;
        } else {
            self.total_bytes = self.total_bytes.saturating_sub(old_len - new_len);
        }
        self.evict_if_needed(&path);
        new_len
    }

    pub fn create_empty(&mut self, path: String, is_dir: bool) {
        let now = Instant::now();
        let mtime = Self::now_unix_secs();
        if let Some(old) = self.entries.insert(
            path.clone(),
            EphemeralEntry {
                is_dir,
                data: Vec::new(),
                mtime_secs: mtime,
                last_accessed: now,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(old.data.len());
        }
        self.evict_if_needed(&path);
    }

    pub fn truncate(&mut self, path: &str, new_size: u64) -> bool {
        if let Some(entry) = self.entries.get_mut(path) {
            let old_len = entry.data.len();
            let target = (new_size as usize).min(1024 * 1024);
            entry.data.resize(target, 0);
            entry.mtime_secs = Self::now_unix_secs();
            entry.last_accessed = Instant::now();
            if target >= old_len {
                self.total_bytes += target - old_len;
            } else {
                self.total_bytes = self.total_bytes.saturating_sub(old_len - target);
            }
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, path: &str) -> bool {
        if let Some(old) = self.entries.remove(path) {
            self.total_bytes = self.total_bytes.saturating_sub(old.data.len());
            true
        } else {
            false
        }
    }

    fn evict_if_needed(&mut self, protected: &str) {
        while self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != protected)
                .min_by_key(|(_, v)| v.last_accessed)
                .map(|(k, _)| k.clone());
            match victim {
                Some(k) => {
                    if let Some(old) = self.entries.remove(&k) {
                        self.total_bytes = self.total_bytes.saturating_sub(old.data.len());
                    }
                }
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_finder_and_explorer_junk() {
        assert!(is_os_junk_name(".DS_Store"));
        assert!(is_os_junk_name("._report.pdf"));
        assert!(is_os_junk_name(".Spotlight-V100"));
        assert!(is_os_junk_name("Thumbs.db"));
        assert!(is_os_junk_path("/docs/.DS_Store"));
        assert!(is_os_junk_path("/.Spotlight-V100/Store-V2"));
        assert!(!is_os_junk_name("report.pdf"));
        assert!(!is_os_junk_name(".gitignore"));
        assert!(!is_os_junk_name("._"));
    }

    #[test]
    fn identifies_atomic_save_temps() {
        assert!(is_atomic_save_temp_name(".sb-1234-abcd"));
        assert!(is_atomic_save_temp_name("~$budget.xlsx"));
        assert!(is_atomic_save_temp_name("data.json.tmp"));
        assert!(!is_atomic_save_temp_name("data.json"));
    }

    #[test]
    fn ephemeral_store_writes_and_evicts_cleanly() {
        let mut store = EphemeralJunkStore::new(16, 2);
        store.upsert_file("/.DS_Store".to_string(), 0, b"0123456789");
        assert_eq!(store.get("/.DS_Store").unwrap().data, b"0123456789");

        store.upsert_file("/a/.DS_Store".to_string(), 0, b"abcdef");
        store.upsert_file("/b/.DS_Store".to_string(), 0, b"123456");
        assert!(store.entries.len() <= 2);
        assert!(store.total_bytes <= 16);
    }
}
