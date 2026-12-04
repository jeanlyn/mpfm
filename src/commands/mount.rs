use std::path::PathBuf;

use crate::commands::utils::with_connection_manager;
use crate::core::mount_config::{MountConfigEntry, MountConfigStore};
use crate::mount::types::ActiveMountInfo;
use crate::mount::{reveal_in_os_file_manager, MountManager};

pub fn list_active_mounts() -> Vec<ActiveMountInfo> {
    MountManager::global().list_active()
}

pub fn load_mount_config_for_connection(
    connection_id: &str,
    connection_name: &str,
) -> MountConfigEntry {
    MountConfigStore::open_default()
        .ok()
        .and_then(|store| store.get(connection_id).ok().flatten())
        .unwrap_or_else(|| MountConfigEntry::default_for_connection(connection_id, connection_name))
}

pub fn save_mount_config(entry: MountConfigEntry) -> Result<(), String> {
    let store = MountConfigStore::open_default().map_err(|e| e.to_string())?;
    store.upsert(entry).map_err(|e| e.to_string())
}

pub fn list_all_saved_mount_configs() -> Vec<MountConfigEntry> {
    MountConfigStore::open_default()
        .ok()
        .and_then(|s| s.list_all().ok())
        .unwrap_or_default()
}

pub async fn mount_connection(
    connection_id: String,
    cfg: MountConfigEntry,
    custom_root: Option<PathBuf>,
) -> Result<ActiveMountInfo, String> {
    let conn = with_connection_manager(|manager| {
        manager
            .get_connection(&connection_id)
            .cloned()
            .ok_or_else(|| format!("连接不存在: {}", connection_id))
    })?;

    MountManager::global()
        .mount_connection(&conn, cfg, custom_root.as_deref())
        .await
        .map_err(|e| e.to_string())
}

pub async fn unmount_connection(connection_id: String, force: bool) -> Result<(), String> {
    MountManager::global()
        .unmount_connection(&connection_id, force)
        .await
        .map_err(|e| e.to_string())
}

pub async fn unmount_all_connections(force: bool) -> Vec<(String, String)> {
    MountManager::global().unmount_all(force).await
}

pub async fn flush_mount(connection_id: String) -> Result<(), String> {
    MountManager::global()
        .flush_mount(&connection_id)
        .await
        .map_err(|e| e.to_string())
}

pub async fn retry_failed_uploads(connection_id: String) -> Result<(), String> {
    MountManager::global()
        .retry_failed_uploads(&connection_id)
        .await
        .map_err(|e| e.to_string())
}

pub fn dismiss_mount_conflict(connection_id: &str, conflict_path: &str) {
    MountManager::global().dismiss_conflict(connection_id, conflict_path);
}

pub fn refresh_mount_cache(connection_id: &str) {
    MountManager::global().refresh_mount_cache(connection_id);
}

pub fn clear_all_mount_read_caches() -> Result<u64, String> {
    MountManager::global()
        .clear_all_read_caches()
        .map_err(|e| e.to_string())
}

pub fn total_mount_disk_cache_bytes() -> u64 {
    MountManager::global().total_disk_cache_bytes()
}

pub fn reveal_mount_in_file_manager(mount_point: &std::path::Path) -> Result<(), String> {
    reveal_in_os_file_manager(mount_point).map_err(|e| e.to_string())
}
