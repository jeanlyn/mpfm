use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::commands::cache::{FileSortField, SortDirection};
use crate::commands::editor::EditSessionResult;
use crate::commands::types::{ConnectionInfo, FileInfo};

/// 与旧版 Tauri `directories.json` 100% 兼容的连接分组结构
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryGroup {
    pub id: String,
    pub name: String,
    pub connection_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub expanded: bool,
}

fn default_true() -> bool {
    true
}

impl DirectoryGroup {
    pub fn default_group(name: impl Into<String>, connection_ids: Vec<String>) -> Self {
        Self {
            id: "default".to_string(),
            name: name.into(),
            connection_ids,
            expanded: true,
        }
    }
}

/// 与旧版 Tauri `editor-settings.json` v3 100% 兼容
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorSettingsV3 {
    #[serde(default = "default_v3")]
    pub version: u32,
    #[serde(default)]
    pub default_editor_id: Option<String>,
    #[serde(default)]
    pub editor_order: Vec<String>,
}

fn default_v3() -> u32 {
    3
}

impl Default for EditorSettingsV3 {
    fn default() -> Self {
        Self {
            version: 3,
            default_editor_id: None,
            editor_order: Vec::new(),
        }
    }
}

/// 与旧版 Tauri 连接分享/导入导出 JSON 100% 兼容
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionExportFile {
    #[serde(rename = "type")]
    pub export_type: String,
    pub version: String,
    pub export_time: String,
    pub connections: Vec<ConnectionExportItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionExportItem {
    pub name: String,
    pub protocol_type: String,
    pub config: HashMap<String, String>,
}

impl ConnectionExportFile {
    pub fn from_connections(connections: &[ConnectionInfo]) -> Self {
        Self {
            export_type: "mpfm-connection-export".to_string(),
            version: "1.0".to_string(),
            export_time: chrono::Utc::now().to_rfc3339(),
            connections: connections
                .iter()
                .map(|c| ConnectionExportItem {
                    name: c.name.clone(),
                    protocol_type: c.protocol_type.clone(),
                    config: c.config.clone(),
                })
                .collect(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.export_type != "mpfm-connection-export" {
            return Err("无效的导出文件类型，需要 mpfm-connection-export".to_string());
        }
        if self.connections.is_empty() {
            return Err("导出文件中没有连接配置".to_string());
        }
        for conn in &self.connections {
            if conn.name.trim().is_empty() {
                return Err("存在名称为空的连接".to_string());
            }
            match conn.protocol_type.as_str() {
                "s3" => {
                    for key in ["bucket", "region", "access_key", "secret_key"] {
                        if conn
                            .config
                            .get(key)
                            .map(|v| v.trim().is_empty())
                            .unwrap_or(true)
                        {
                            return Err(format!("S3 连接 \"{}\" 缺少必填字段 {}", conn.name, key));
                        }
                    }
                }
                "fs" => {
                    if conn
                        .config
                        .get("root_dir")
                        .map(|v| v.trim().is_empty())
                        .unwrap_or(true)
                    {
                        return Err(format!("本地连接 \"{}\" 缺少必填字段 root_dir", conn.name));
                    }
                }
                "ftp" => {
                    for key in ["host", "username", "password"] {
                        if conn
                            .config
                            .get(key)
                            .map(|v| v.trim().is_empty())
                            .unwrap_or(true)
                        {
                            return Err(format!("FTP 连接 \"{}\" 缺少必填字段 {}", conn.name, key));
                        }
                    }
                }
                other => {
                    return Err(format!(
                        "连接 \"{}\" 使用了不支持的协议类型: {}",
                        conn.name, other
                    ));
                }
            }
        }
        Ok(())
    }
}

/// 分页模式：条目数 <= 100 使用全量模式，> 100 或搜索模式使用分页模式
pub const PAGINATION_MODE_THRESHOLD: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaginationMode {
    All,
    Paginated,
}

#[derive(Debug, Clone)]
pub struct FileTabState {
    pub connection_id: String,
    pub current_path: String,
    pub history: Vec<String>,
    pub history_index: usize,
    pub files: Vec<FileInfo>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub pagination_mode: PaginationMode,
    pub sort_field: FileSortField,
    pub sort_direction: SortDirection,
    pub search_query: String,
    pub is_searching: bool,
    pub selected_paths: HashSet<String>,
    pub loading: bool,
    pub streaming_more: bool,
    pub list_request_id: u64,
    pub list_cancel_token: Option<Arc<AtomicBool>>,
    pub error: Option<String>,
    pub active_sessions: Vec<EditSessionResult>,
    pub path_editing: bool,
}

impl FileTabState {
    pub fn new(connection_id: String) -> Self {
        Self {
            connection_id,
            current_path: "/".to_string(),
            history: vec!["/".to_string()],
            history_index: 0,
            files: Vec::new(),
            total: 0,
            page: 0,
            page_size: 50,
            pagination_mode: PaginationMode::All,
            sort_field: FileSortField::Name,
            sort_direction: SortDirection::Asc,
            search_query: String::new(),
            is_searching: false,
            selected_paths: HashSet::new(),
            loading: true,
            streaming_more: false,
            list_request_id: 0,
            list_cancel_token: None,
            error: None,
            active_sessions: Vec::new(),
            path_editing: false,
        }
    }

    pub fn cancel_in_flight_list(&mut self) {
        if let Some(flag) = self.list_cancel_token.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_index + 1 < self.history.len()
    }

    pub fn push_history(&mut self, path: String) {
        if self.history.get(self.history_index).map(String::as_str) == Some(path.as_str()) {
            return;
        }
        self.history.truncate(self.history_index + 1);
        self.history.push(path);
        self.history_index = self.history.len() - 1;
    }

    pub fn go_back(&mut self) -> Option<String> {
        if self.history_index == 0 {
            return None;
        }
        self.history_index -= 1;
        self.history.get(self.history_index).cloned()
    }

    pub fn go_forward(&mut self) -> Option<String> {
        if self.history_index + 1 >= self.history.len() {
            return None;
        }
        self.history_index += 1;
        self.history.get(self.history_index).cloned()
    }

    pub fn reset_history(&mut self) {
        self.history = vec!["/".to_string()];
        self.history_index = 0;
    }

    pub fn active_session_for_path(&self, path: &str) -> Option<&EditSessionResult> {
        let normalized = normalize_remote_path(path);
        self.active_sessions
            .iter()
            .find(|s| normalize_remote_path(&s.remote_path) == normalized)
    }

    pub fn hidden_active_sessions(&self) -> Vec<EditSessionResult> {
        let visible: HashSet<String> = self
            .files
            .iter()
            .map(|f| normalize_remote_path(&f.path))
            .collect();
        self.active_sessions
            .iter()
            .filter(|s| !visible.contains(&normalize_remote_path(&s.remote_path)))
            .cloned()
            .collect()
    }
}

pub fn normalize_remote_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    let stripped = trimmed.trim_start_matches('/');
    format!("/{}", stripped)
}

/// 将目录路径规范化为带前后斜杠的格式（根目录为 `/`，子目录为 `/a/b/`），
/// 确保 S3 / OpenDAL 列举目录始终使用正确的目录前缀。
pub fn normalize_remote_dir_path(path: &str) -> String {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        format!("/{}/", trimmed)
    }
}

pub fn join_remote_path(base: &str, name: &str) -> String {
    let base = base.trim();
    let name = name.trim().trim_start_matches('/');
    if base.is_empty() || base == "/" {
        format!("/{}", name)
    } else {
        format!("{}/{}", base.trim_end_matches('/'), name)
    }
}

pub fn parent_remote_path(path: &str) -> String {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    match trimmed.rsplit_once('/') {
        None | Some(("", _)) => "/".to_string(),
        Some((parent, _)) => format!("/{}/", parent),
    }
}

/// 传输方向类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    Upload,
    Download,
    Copy,
}

/// 活跃或历史传输任务状态（用于非阻塞传输队列与 macOS 菜单栏状态显示）
#[derive(Debug, Clone)]
pub struct TransferState {
    pub id: String,
    pub kind: TransferKind,
    pub title: String,
    pub upload_id: Option<String>,
    pub file_name: String,
    pub local_path: Option<PathBuf>,
    pub transferred: u64,
    pub total: u64,
    pub file_index: Option<usize>,
    pub file_count: Option<usize>,
    pub started_at: Instant,
    pub last_sample_at: Instant,
    pub last_sample_bytes: u64,
    pub ewma_bytes_per_sec: f64,
    pub completed: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    pub uploaded_count: Option<usize>,
    pub failed_count: Option<usize>,
}

impl TransferState {
    pub fn new(kind: TransferKind, title: impl Into<String>, file_name: impl Into<String>) -> Self {
        let now = Instant::now();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            title: title.into(),
            upload_id: None,
            file_name: file_name.into(),
            local_path: None,
            transferred: 0,
            total: 0,
            file_index: None,
            file_count: None,
            started_at: now,
            last_sample_at: now,
            last_sample_bytes: 0,
            ewma_bytes_per_sec: 0.0,
            completed: false,
            cancelled: false,
            error: None,
            uploaded_count: None,
            failed_count: None,
        }
    }

    pub fn with_local_path(mut self, path: PathBuf) -> Self {
        self.local_path = Some(path);
        self
    }

    /// 以 EWMA（指数加权移动平均，alpha = 0.3，采样间隔 >= 250ms）平滑更新传输进度与瞬时速率
    pub fn update_progress(&mut self, transferred: u64, total: u64) {
        self.update_progress_at(transferred, total, Instant::now());
    }

    pub fn update_progress_at(&mut self, transferred: u64, total: u64, now: Instant) {
        self.transferred = transferred;
        self.total = total;

        if transferred < self.last_sample_bytes {
            // 批量/文件夹传输切换到下一个文件时重置采样基线
            self.last_sample_bytes = transferred;
            self.last_sample_at = now;
            return;
        }

        let dt = now
            .saturating_duration_since(self.last_sample_at)
            .as_secs_f64();
        if dt >= 0.25 {
            let delta = transferred.saturating_sub(self.last_sample_bytes);
            let instant_bps = delta as f64 / dt;
            if self.ewma_bytes_per_sec <= 1.0 {
                self.ewma_bytes_per_sec = instant_bps;
            } else {
                self.ewma_bytes_per_sec = 0.3 * instant_bps + 0.7 * self.ewma_bytes_per_sec;
            }
            self.last_sample_at = now;
            self.last_sample_bytes = transferred;
        }
    }

    pub fn is_active(&self) -> bool {
        !self.completed && !self.cancelled
    }

    pub fn percent(&self) -> f32 {
        if self.total == 0 {
            if let (Some(idx), Some(count)) = (self.file_index, self.file_count) {
                if count > 0 {
                    return ((idx as f32 / count as f32) * 100.0).clamp(0.0, 100.0);
                }
            }
            if self.completed && self.error.is_none() && !self.cancelled {
                100.0
            } else {
                0.0
            }
        } else {
            ((self.transferred as f64 / self.total as f64) * 100.0).clamp(0.0, 100.0) as f32
        }
    }

    pub fn speed_bytes_per_sec(&self) -> Option<u64> {
        if self.ewma_bytes_per_sec >= 1.0 {
            return Some(self.ewma_bytes_per_sec as u64);
        }
        let elapsed = self.started_at.elapsed().as_secs_f64();
        if elapsed < 0.3 || self.transferred == 0 {
            None
        } else {
            Some((self.transferred as f64 / elapsed) as u64)
        }
    }

    pub fn eta_seconds(&self) -> Option<u64> {
        if !self.is_active() || self.total <= self.transferred {
            return None;
        }
        let speed = self.speed_bytes_per_sec()?;
        if speed == 0 {
            return None;
        }
        let remaining = self.total - self.transferred;
        Some(remaining.div_ceil(speed))
    }
}

pub fn format_eta(secs: u64) -> String {
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictAction {
    Skip,
    Overwrite,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchConflictSource {
    LocalUpload,
    CrossConnectionCopy { source_connection_id: String },
}

#[derive(Debug, Clone)]
pub struct BatchUploadPlanItem {
    pub local_path: PathBuf,
    pub source_remote_path: String,
    pub source_is_dir: bool,
    pub file_name: String,
    pub remote_path: String,
    pub conflict_exists: bool,
    pub conflict_is_dir: bool,
    pub duplicate_in_batch: bool,
    pub action: ConflictAction,
}

impl BatchUploadPlanItem {
    pub fn has_conflict(&self) -> bool {
        self.conflict_exists || self.duplicate_in_batch
    }

    /// 批量队列重名，或源与目标类型不匹配（文件覆盖目录 / 目录覆盖文件）时强制跳过
    pub fn is_locked_skip(&self) -> bool {
        self.duplicate_in_batch
            || (self.conflict_exists && self.conflict_is_dir != self.source_is_dir)
    }
}

#[derive(Debug, Clone)]
pub struct BatchConflictModalState {
    pub source: BatchConflictSource,
    pub connection_id: String,
    pub target_dir: String,
    pub items: Vec<BatchUploadPlanItem>,
}

#[derive(Debug, Clone)]
pub struct EditConflictModalState {
    pub session: EditSessionResult,
    pub default_save_as: String,
}

/// 内部拖拽载荷：拖动连接到分组
#[derive(Debug, Clone)]
pub struct DragConnectionPayload {
    pub connection_id: String,
    pub connection_name: String,
}

/// 跨连接拖拽中的单个远程条目
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragRemoteFileItem {
    pub source_path: String,
    pub file_name: String,
    pub is_dir: bool,
}

/// 内部拖拽载荷：跨连接拖动一个或多个远程文件/目录
#[derive(Debug, Clone)]
pub struct DragRemoteFilePayload {
    pub source_connection_id: String,
    pub items: Arc<Vec<DragRemoteFileItem>>,
}

/// 侧边栏 S3 桶列表缓存状态
#[derive(Debug, Clone, Default)]
pub struct S3BucketCache {
    pub expanded: bool,
    pub loading: bool,
    pub buckets: Vec<String>,
    pub error: Option<String>,
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit_idx = 0;
    while size >= 1024.0 && unit_idx + 1 < UNITS.len() {
        size /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.1} {}", size, UNITS[unit_idx])
    }
}

pub fn format_modified_time(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return "-".to_string();
    };
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        dt.with_timezone(&chrono::Local)
            .format("%Y/%m/%d %H:%M")
            .to_string()
    } else {
        raw.to_string()
    }
}

pub fn is_text_editable(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "readme" | "license" | "dockerfile" | "makefile" | ".gitignore" | ".env"
    ) {
        return true;
    }
    let ext = std::path::Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    matches!(
        ext,
        "txt"
            | "md"
            | "markdown"
            | "log"
            | "xml"
            | "ftl"
            | "json"
            | "jsonl"
            | "geojson"
            | "jsonc"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "vue"
            | "py"
            | "java"
            | "c"
            | "cpp"
            | "h"
            | "hpp"
            | "cs"
            | "php"
            | "rb"
            | "go"
            | "rs"
            | "swift"
            | "kt"
            | "scala"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "sql"
            | "sh"
            | "bash"
            | "zsh"
            | "ps1"
            | "bat"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "conf"
            | "cfg"
            | "env"
            | "properties"
            | "csv"
            | "tsv"
            | "dockerfile"
    )
}

pub fn is_previewable(file_name: &str) -> bool {
    if is_text_editable(file_name) {
        return true;
    }
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "bmp"
            | "webp"
            | "svg"
            | "ico"
            | "tiff"
            | "tif"
            | "pdf"
            | "xlsx"
            | "xls"
            | "xlsm"
            | "xlsb"
            | "docx"
            | "doc"
    )
}

pub fn is_self_referential_dir_entry(entry: &FileInfo, current_path: &str) -> bool {
    if !entry.is_dir {
        return false;
    }
    let norm_entry = entry.path.trim_matches('/');
    let norm_cur = current_path.trim_matches('/');
    !norm_cur.is_empty() && norm_entry == norm_cur
}

/// 收集标签页中当前已选中的可复制条目（保留当前页显示顺序，并兼容跨页选中）
pub fn collect_selected_drag_items(tab: &FileTabState) -> Vec<DragRemoteFileItem> {
    if tab.selected_paths.is_empty() {
        return Vec::new();
    }

    let mut items = Vec::with_capacity(tab.selected_paths.len());
    let mut seen = HashSet::with_capacity(tab.selected_paths.len());

    for f in &tab.files {
        if !tab.selected_paths.contains(&f.path)
            || is_self_referential_dir_entry(f, &tab.current_path)
        {
            continue;
        }
        if seen.insert(f.path.clone()) {
            items.push(DragRemoteFileItem {
                source_path: f.path.clone(),
                file_name: f.name.clone(),
                is_dir: f.is_dir,
            });
        }
    }

    // 兼容分页场景下用户在其他页勾选的条目
    if seen.len() < tab.selected_paths.len() {
        let norm_cur = tab.current_path.trim_matches('/');
        let mut extra_paths: Vec<&String> = tab
            .selected_paths
            .iter()
            .filter(|p| !seen.contains(*p))
            .collect();
        extra_paths.sort();

        for path in extra_paths {
            let trimmed = path.trim_matches('/');
            if trimmed.is_empty() || (!norm_cur.is_empty() && trimmed == norm_cur) {
                continue;
            }
            let file_name = trimmed.rsplit('/').next().unwrap_or(trimmed).to_string();
            if file_name.is_empty() {
                continue;
            }
            items.push(DragRemoteFileItem {
                source_path: path.clone(),
                file_name,
                is_dir: path.ends_with('/'),
            });
        }
    }

    items
}

/// 根据当前行和选中状态决定本次跨连接拖拽/复制的条目集合：
/// - 拖动的行本身处于选中集合时，携带全部已选条目；
/// - 拖动的行未被选中时，仅携带该行本身。
pub fn build_drag_remote_file_items(
    tab: &FileTabState,
    dragged_file: &FileInfo,
) -> Vec<DragRemoteFileItem> {
    if is_self_referential_dir_entry(dragged_file, &tab.current_path) {
        return Vec::new();
    }
    if tab.selected_paths.contains(&dragged_file.path) {
        let selected = collect_selected_drag_items(tab);
        if !selected.is_empty() {
            return selected;
        }
    }
    vec![DragRemoteFileItem {
        source_path: dragged_file.path.clone(),
        file_name: dragged_file.name.clone(),
        is_dir: dragged_file.is_dir,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_history_supports_back_forward_branch_and_reset() {
        let mut tab = FileTabState::new("conn-1".to_string());
        assert!(!tab.can_go_back());
        assert!(!tab.can_go_forward());

        tab.push_history("/a/".to_string());
        tab.push_history("/a/".to_string()); // duplicate ignored
        tab.push_history("/a/b/".to_string());
        assert!(tab.can_go_back());
        assert!(!tab.can_go_forward());

        assert_eq!(tab.go_back().as_deref(), Some("/a/"));
        assert!(tab.can_go_back());
        assert!(tab.can_go_forward());

        assert_eq!(tab.go_back().as_deref(), Some("/"));
        assert!(!tab.can_go_back());
        assert!(tab.can_go_forward());
        assert_eq!(tab.go_back(), None);

        assert_eq!(tab.go_forward().as_deref(), Some("/a/"));
        // Navigating to a new path truncates stale forward history
        tab.push_history("/c/".to_string());
        assert!(!tab.can_go_forward());
        assert_eq!(tab.go_back().as_deref(), Some("/a/"));
        assert_eq!(tab.go_forward().as_deref(), Some("/c/"));

        tab.reset_history();
        assert!(!tab.can_go_back());
        assert!(!tab.can_go_forward());
        assert_eq!(tab.history, vec!["/".to_string()]);
    }

    #[test]
    fn remote_dir_path_and_parent_normalize_consistently() {
        assert_eq!(normalize_remote_dir_path(""), "/");
        assert_eq!(normalize_remote_dir_path("/"), "/");
        assert_eq!(normalize_remote_dir_path("docs/2026"), "/docs/2026/");
        assert_eq!(normalize_remote_dir_path("/docs/2026/"), "/docs/2026/");

        assert_eq!(parent_remote_path("/"), "/");
        assert_eq!(parent_remote_path("/docs/"), "/");
        assert_eq!(parent_remote_path("/docs/2026/"), "/docs/");
        assert_eq!(parent_remote_path("/docs/2026/q1"), "/docs/2026/");
    }

    #[test]
    fn transfer_state_ewma_speed_and_eta_behave_smoothly() {
        let mut t = TransferState::new(TransferKind::Download, "Download", "archive.tar.gz");
        let t0 = t.started_at;
        let t1 = t0 + std::time::Duration::from_secs(1);
        t.update_progress_at(10 * 1024 * 1024, 100 * 1024 * 1024, t1);
        assert_eq!(t.speed_bytes_per_sec(), Some(10 * 1024 * 1024));
        assert_eq!(t.eta_seconds(), Some(9));

        // Second sample at 20 MiB/s -> EWMA = 0.3 * 20 + 0.7 * 10 = 13 MiB/s
        let t2 = t1 + std::time::Duration::from_secs(1);
        t.update_progress_at(30 * 1024 * 1024, 100 * 1024 * 1024, t2);
        let speed = t.speed_bytes_per_sec().unwrap();
        assert!((12 * 1024 * 1024..=14 * 1024 * 1024).contains(&speed));

        assert_eq!(format_eta(45), "45s");
        assert_eq!(format_eta(125), "02:05");
        assert_eq!(format_eta(3661), "1:01:01");
    }

    fn make_file(name: &str, path: &str, is_dir: bool) -> FileInfo {
        FileInfo {
            name: name.to_string(),
            path: path.to_string(),
            is_dir,
            size: if is_dir { None } else { Some(16) },
            modified: None,
        }
    }

    #[test]
    fn drag_remote_file_items_includes_all_selected_or_only_unselected_row() {
        let mut tab = FileTabState::new("src-conn".to_string());
        tab.current_path = "/work/".to_string();
        let self_dir = make_file("work/", "/work/", true);
        let f1 = make_file("a.txt", "/work/a.txt", false);
        let f2 = make_file("b.txt", "/work/b.txt", false);
        let d1 = make_file("sub/", "/work/sub/", true);
        let f3 = make_file("c.txt", "/work/c.txt", false);
        tab.files = vec![
            self_dir.clone(),
            f1.clone(),
            f2.clone(),
            d1.clone(),
            f3.clone(),
        ];

        // 未勾选任何文件时，拖动某行仅包含该行
        let items = build_drag_remote_file_items(&tab, &f1);
        assert_eq!(
            items,
            vec![DragRemoteFileItem {
                source_path: "/work/a.txt".to_string(),
                file_name: "a.txt".to_string(),
                is_dir: false,
            }]
        );

        // 勾选多个文件（含自引用目录和跨页条目）
        tab.selected_paths.insert(self_dir.path.clone());
        tab.selected_paths.insert(f1.path.clone());
        tab.selected_paths.insert(d1.path.clone());
        tab.selected_paths.insert("/work/page2/z.log".to_string());
        tab.selected_paths.insert("/work/page2/nested/".to_string());

        // 拖动已选中的行：返回全部已选条目（保持当前页顺序 + 跨页排序，剔除自引用目录）
        let multi = build_drag_remote_file_items(&tab, &d1);
        assert_eq!(
            multi,
            vec![
                DragRemoteFileItem {
                    source_path: "/work/a.txt".to_string(),
                    file_name: "a.txt".to_string(),
                    is_dir: false,
                },
                DragRemoteFileItem {
                    source_path: "/work/sub/".to_string(),
                    file_name: "sub/".to_string(),
                    is_dir: true,
                },
                DragRemoteFileItem {
                    source_path: "/work/page2/nested/".to_string(),
                    file_name: "nested".to_string(),
                    is_dir: true,
                },
                DragRemoteFileItem {
                    source_path: "/work/page2/z.log".to_string(),
                    file_name: "z.log".to_string(),
                    is_dir: false,
                },
            ]
        );

        // 拖动未选中的行：仅拖动该行本身
        let single_unselected = build_drag_remote_file_items(&tab, &f3);
        assert_eq!(
            single_unselected,
            vec![DragRemoteFileItem {
                source_path: "/work/c.txt".to_string(),
                file_name: "c.txt".to_string(),
                is_dir: false,
            }]
        );

        // 拖动自引用目录行：返回空
        assert!(build_drag_remote_file_items(&tab, &self_dir).is_empty());
    }

    #[test]
    fn batch_plan_item_locked_skip_handles_file_and_dir_conflicts() {
        let mk = |source_is_dir, conflict_exists, conflict_is_dir, duplicate| BatchUploadPlanItem {
            local_path: PathBuf::new(),
            source_remote_path: "/src".to_string(),
            source_is_dir,
            file_name: "item".to_string(),
            remote_path: "/dst/item".to_string(),
            conflict_exists,
            conflict_is_dir,
            duplicate_in_batch: duplicate,
            action: ConflictAction::Skip,
        };

        assert!(!mk(false, true, false, false).is_locked_skip()); // file -> file
        assert!(mk(false, true, true, false).is_locked_skip()); // file -> dir
        assert!(mk(true, true, false, false).is_locked_skip()); // dir -> file
        assert!(!mk(true, true, true, false).is_locked_skip()); // dir -> dir
        assert!(mk(false, false, false, true).is_locked_skip()); // duplicate in batch
        assert!(!mk(false, false, false, false).is_locked_skip()); // no conflict
    }
}
