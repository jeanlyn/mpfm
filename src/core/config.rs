use log::{debug, info};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use uuid::Uuid;

use crate::core::error::{Error, Result};
use crate::protocols::{self, Protocol};

/// 进程内串行化互斥锁，与操作系统跨进程文件锁配合，保证同进程多线程及跨进程（桌面端 + CLI）均可安全读写连接配置
fn in_process_config_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn lock_file_path(config_path: &Path) -> PathBuf {
    let mut os = OsString::from(config_path.as_os_str());
    os.push(".lock");
    PathBuf::from(os)
}

fn with_config_lock<T>(config_path: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    if let Some(parent) = config_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }

    let _in_proc_guard = in_process_config_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let lock_path = lock_file_path(config_path);
    let mut lock_opts = OpenOptions::new();
    lock_opts
        .create(true)
        .read(true)
        .write(true)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_opts.mode(0o600);
    }
    let lock_file = lock_opts.open(&lock_path)?;
    lock_file.lock()?;

    let result = f();
    let _ = lock_file.unlock();
    result
}

fn write_connections_atomic(
    config_path: &Path,
    connections: &HashMap<String, ConnectionConfig>,
) -> Result<()> {
    if let Some(parent) = config_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut configs: Vec<ConnectionConfig> = connections.values().cloned().collect();
    configs.sort_by(|a, b| a.id.cmp(&b.id));
    let config_json = serde_json::to_string_pretty(&configs)?;

    let mut tmp_os = OsString::from(config_path.as_os_str());
    tmp_os.push(format!(".tmp.{}", Uuid::new_v4()));
    let tmp_path = PathBuf::from(tmp_os);

    let write_res = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut tmp_file = opts.open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = tmp_file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        tmp_file.write_all(config_json.as_bytes())?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        fs::rename(&tmp_path, config_path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }

    write_res?;
    debug!(
        "已原子保存 {} 个连接配置到 {:?}",
        configs.len(),
        config_path
    );
    Ok(())
}

/// 存储连接配置信息
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub protocol_type: String,
    pub config: HashMap<String, String>,
}

impl ConnectionConfig {
    /// 创建新的连接配置
    pub fn new(name: String, protocol_type: String, config: HashMap<String, String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            protocol_type,
            config,
        }
    }
}

/// 管理连接配置的结构体
pub struct ConnectionManager {
    config_path: PathBuf,
    connections: HashMap<String, ConnectionConfig>,
}

impl ConnectionManager {
    fn load_connections_from_file(
        config_path: &Path,
        strict_parse: bool,
    ) -> Result<HashMap<String, ConnectionConfig>> {
        let connections = if config_path.exists() {
            let content = fs::read_to_string(config_path)?;
            if content.trim().is_empty() {
                HashMap::new()
            } else {
                match serde_json::from_str::<Vec<ConnectionConfig>>(&content) {
                    Ok(configs) => {
                        let mut map = HashMap::new();
                        for config in configs {
                            map.insert(config.id.clone(), config);
                        }
                        map
                    }
                    Err(e) => {
                        if strict_parse {
                            return Err(Error::new_config(&format!(
                                "解析连接配置文件失败，已中止覆盖保存: {}",
                                e
                            )));
                        }
                        debug!("解析配置文件失败: {}, 将使用空配置", e);
                        HashMap::new()
                    }
                }
            }
        } else {
            HashMap::new()
        };

        Ok(connections)
    }

    /// 创建新的连接管理器
    pub fn new(config_path: PathBuf) -> Result<Self> {
        let connections = with_config_lock(&config_path, || {
            Self::load_connections_from_file(&config_path, false)
        })?;
        info!("已加载 {} 个连接配置", connections.len());

        Ok(Self {
            config_path,
            connections,
        })
    }

    /// 从磁盘重新加载连接配置
    pub fn reload_from_disk(&mut self) -> Result<()> {
        self.connections = with_config_lock(&self.config_path, || {
            Self::load_connections_from_file(&self.config_path, false)
        })?;
        info!("已重新加载 {} 个连接配置", self.connections.len());
        Ok(())
    }

    /// 保存当前内存快照到配置文件（带跨进程文件锁与原子替换）
    pub fn save_connections(&self) -> Result<()> {
        with_config_lock(&self.config_path, || {
            write_connections_atomic(&self.config_path, &self.connections)
        })
    }

    /// 在跨进程文件锁内重新读取最新配置、应用变更、原子写回并同步当前实例状态
    fn mutate_under_lock<F>(&mut self, mutate: F) -> Result<()>
    where
        F: FnOnce(&mut HashMap<String, ConnectionConfig>) -> Result<()>,
    {
        let updated = with_config_lock(&self.config_path, || {
            let mut latest = Self::load_connections_from_file(&self.config_path, true)?;
            mutate(&mut latest)?;
            write_connections_atomic(&self.config_path, &latest)?;
            Ok(latest)
        })?;
        self.connections = updated;
        Ok(())
    }

    /// 添加新连接（在跨进程文件锁内合并写入，避免覆盖其他实例的修改）
    pub fn add_connection(&mut self, config: ConnectionConfig) -> Result<()> {
        info!("添加新连接: {} ({})", config.name, config.id);
        self.mutate_under_lock(|latest| {
            latest.insert(config.id.clone(), config);
            Ok(())
        })
    }

    /// 删除连接（在跨进程文件锁内合并写入，避免覆盖其他实例的修改）
    pub fn remove_connection(&mut self, id: &str) -> Result<()> {
        info!("删除连接: {}", id);
        self.mutate_under_lock(|latest| {
            if latest.remove(id).is_none() {
                return Err(Error::new_not_found(&format!("连接 ID 不存在: {}", id)));
            }
            Ok(())
        })
    }

    /// 更新连接配置（在跨进程文件锁内合并写入，避免覆盖其他实例的修改）
    pub fn update_connection(
        &mut self,
        id: &str,
        name: String,
        protocol_type: String,
        config: HashMap<String, String>,
    ) -> Result<()> {
        info!("更新连接: {} -> {}", id, name);
        self.mutate_under_lock(|latest| {
            if !latest.contains_key(id) {
                return Err(Error::new_not_found(&format!("连接 ID 不存在: {}", id)));
            }
            let mut updated_config = ConnectionConfig::new(name, protocol_type, config);
            updated_config.id = id.to_string(); // 保持原有 ID
            latest.insert(id.to_string(), updated_config);
            Ok(())
        })
    }

    /// 获取连接列表
    pub fn get_connections(&self) -> Vec<&ConnectionConfig> {
        self.connections.values().collect()
    }

    /// 获取连接配置
    pub fn get_connection(&self, id: &str) -> Option<&ConnectionConfig> {
        self.connections.get(id)
    }

    /// 根据连接 ID 创建对应的协议适配器
    pub fn create_protocol(&self, id: &str) -> Result<Box<dyn Protocol>> {
        let config = self
            .get_connection(id)
            .ok_or_else(|| Error::new_not_found(&format!("连接不存在: {}", id)))?;

        protocols::create_protocol(&config.protocol_type, &config.config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn two_connection_managers_preserve_concurrent_adds_and_updates() {
        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("connections.json");

        let mut mgr_desktop = ConnectionManager::new(config_path.clone()).unwrap();
        let mut mgr_cli = ConnectionManager::new(config_path.clone()).unwrap();

        let conn_a = ConnectionConfig::new(
            "Desktop FS".to_string(),
            "fs".to_string(),
            HashMap::from([("root".to_string(), "/tmp/a".to_string())]),
        );
        let id_a = conn_a.id.clone();

        let conn_b = ConnectionConfig::new(
            "CLI S3".to_string(),
            "s3".to_string(),
            HashMap::from([("bucket".to_string(), "demo".to_string())]),
        );
        let id_b = conn_b.id.clone();

        // 两个持有旧快照的实例依次添加连接，后者不应覆盖前者
        mgr_desktop.add_connection(conn_a).unwrap();
        mgr_cli.add_connection(conn_b).unwrap();

        let reopened = ConnectionManager::new(config_path.clone()).unwrap();
        assert_eq!(reopened.get_connections().len(), 2);
        assert!(reopened.get_connection(&id_a).is_some());
        assert!(reopened.get_connection(&id_b).is_some());

        // 旧快照实例更新 conn_a，也不应丢失 conn_b
        mgr_desktop
            .update_connection(
                &id_a,
                "Desktop FS Renamed".to_string(),
                "fs".to_string(),
                HashMap::from([("root".to_string(), "/tmp/a2".to_string())]),
            )
            .unwrap();
        let reopened2 = ConnectionManager::new(config_path).unwrap();
        assert_eq!(reopened2.get_connections().len(), 2);
        assert_eq!(
            reopened2.get_connection(&id_a).unwrap().name,
            "Desktop FS Renamed"
        );
        assert!(reopened2.get_connection(&id_b).is_some());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join("connections.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "connections.json must remain 0600 on Unix");
        }
    }
}
