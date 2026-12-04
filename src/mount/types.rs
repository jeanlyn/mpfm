use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::core::mount_config::MountBackendKind;

/// 挂载卷实时生命周期状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountStatus {
    Unmounted,
    Mounting,
    Mounted,
    Syncing,
    Degraded,
    Unmounting,
    Error,
}

impl MountStatus {
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Mounting | Self::Mounted | Self::Syncing | Self::Degraded | Self::Unmounting
        )
    }
}

/// 写回远端时检测到的版本冲突记录（避免静默覆盖他人修改）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MountConflict {
    pub remote_path: String,
    pub conflict_path: String,
    pub detected_at: String,
    pub message: String,
}

/// 正在后台回写远端的单个大文件实时进度
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActiveMountUpload {
    pub vfs_path: String,
    pub uploaded_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: u64,
}

/// 单个挂载卷的实时性能与同步指标快照
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MountMetricsSnapshot {
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub disk_cache_bytes: u64,
    pub pending_uploads: usize,
    pub active_uploads: usize,
    pub failed_uploads: usize,
    pub active_upload_items: Vec<ActiveMountUpload>,
    pub conflicts: Vec<MountConflict>,
}

/// 运行中挂载实例对外暴露的状态视图（供 GUI / Tray / CLI 展示）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveMountInfo {
    pub mount_id: String,
    pub connection_id: String,
    pub connection_name: String,
    pub protocol_type: String,
    pub mount_point: PathBuf,
    pub backend: MountBackendKind,
    pub read_only: bool,
    pub sub_prefix: String,
    pub status: MountStatus,
    pub last_error: Option<String>,
    pub mounted_at: String,
    pub metrics: MountMetricsSnapshot,
}

/// 写入 `active-mounts.json` 的崩溃恢复记录
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveMountStateRecord {
    pub mount_id: String,
    pub connection_id: String,
    pub mount_point: PathBuf,
    pub created_mount_dir: bool,
    pub backend: MountBackendKind,
    pub pid: u32,
    pub port: Option<u16>,
    pub mounted_at: String,
}
