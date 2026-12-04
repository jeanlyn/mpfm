use std::collections::HashMap;

pub const ROOT_INODE: u64 = 1;
pub const SPOTLIGHT_OPTOUT_INODE: u64 = 2;
const FIRST_DYNAMIC_INODE: u64 = 16;

/// 稳定双向 Inode 分配表：`InodeId(u64) <-> 规范化 NFC VFS 路径`
#[derive(Debug)]
pub struct InodeTable {
    next_ino: u64,
    ino_to_path: HashMap<u64, String>,
    path_to_ino: HashMap<String, u64>,
}

impl Default for InodeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl InodeTable {
    pub fn new() -> Self {
        let mut ino_to_path = HashMap::new();
        let mut path_to_ino = HashMap::new();
        ino_to_path.insert(ROOT_INODE, "/".to_string());
        path_to_ino.insert("/".to_string(), ROOT_INODE);
        ino_to_path.insert(SPOTLIGHT_OPTOUT_INODE, "/.metadata_never_index".to_string());
        path_to_ino.insert("/.metadata_never_index".to_string(), SPOTLIGHT_OPTOUT_INODE);
        Self {
            next_ino: FIRST_DYNAMIC_INODE,
            ino_to_path,
            path_to_ino,
        }
    }

    pub fn get_or_alloc(&mut self, canonical_path: &str) -> u64 {
        if let Some(&ino) = self.path_to_ino.get(canonical_path) {
            return ino;
        }
        let ino = self.next_ino;
        self.next_ino = self.next_ino.saturating_add(1);
        let owned = canonical_path.to_string();
        self.ino_to_path.insert(ino, owned.clone());
        self.path_to_ino.insert(owned, ino);
        ino
    }

    pub fn path_of(&self, ino: u64) -> Option<&str> {
        self.ino_to_path.get(&ino).map(String::as_str)
    }

    pub fn ino_of(&self, canonical_path: &str) -> Option<u64> {
        self.path_to_ino.get(canonical_path).copied()
    }

    /// 原子更新单个路径及其子树的 Inode 路径映射（保持已有 Inode 号不变，防止 Finder 句柄失效）
    pub fn rename_subtree(&mut self, old_path: &str, new_path: &str) {
        if old_path == new_path || old_path == "/" || new_path == "/" {
            return;
        }
        // 若目标路径已存在旧 Inode，先移除覆盖
        self.remove_subtree(new_path);

        let old_prefix = format!("{}/", old_path);
        let affected: Vec<(u64, String)> = self
            .ino_to_path
            .iter()
            .filter(|(_, p)| p.as_str() == old_path || p.starts_with(&old_prefix))
            .map(|(&ino, p)| {
                let updated = if p.as_str() == old_path {
                    new_path.to_string()
                } else {
                    format!("{}{}", new_path, &p[old_path.len()..])
                };
                (ino, updated)
            })
            .collect();

        for (ino, new_p) in affected {
            if let Some(prev) = self.ino_to_path.insert(ino, new_p.clone()) {
                self.path_to_ino.remove(&prev);
            }
            self.path_to_ino.insert(new_p, ino);
        }
    }

    pub fn remove_subtree(&mut self, path: &str) {
        if path == "/" {
            return;
        }
        let prefix = format!("{}/", path);
        let to_remove: Vec<(u64, String)> = self
            .ino_to_path
            .iter()
            .filter(|(_, p)| p.as_str() == path || p.starts_with(&prefix))
            .map(|(&ino, p)| (ino, p.clone()))
            .collect();
        for (ino, p) in to_remove {
            if ino < FIRST_DYNAMIC_INODE {
                continue;
            }
            self.ino_to_path.remove(&ino);
            self.path_to_ino.remove(&p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocates_and_renames_subtree_preserving_inodes() {
        let mut table = InodeTable::new();
        assert_eq!(table.path_of(ROOT_INODE), Some("/"));
        let dir_ino = table.get_or_alloc("/docs");
        let file_ino = table.get_or_alloc("/docs/a.txt");
        assert_eq!(table.get_or_alloc("/docs/a.txt"), file_ino);

        table.rename_subtree("/docs", "/archive");
        assert_eq!(table.ino_of("/docs"), None);
        assert_eq!(table.ino_of("/docs/a.txt"), None);
        assert_eq!(table.ino_of("/archive"), Some(dir_ino));
        assert_eq!(table.ino_of("/archive/a.txt"), Some(file_ino));
        assert_eq!(table.path_of(file_ino), Some("/archive/a.txt"));

        table.remove_subtree("/archive");
        assert_eq!(table.path_of(file_ino), None);
        assert_eq!(table.path_of(ROOT_INODE), Some("/"));
    }
}
