use std::fs;
use std::path::{Path, PathBuf};

use log::{info, warn};
use serde::{Deserialize, Serialize};

const APP_DIR_NAME: &str = "mpfm";
const LEGACY_TAURI_IDENTIFIER: &str = "com.mpfm.app";
const MIGRATION_MARKER_FILE: &str = ".migrated_from_tauri_v1";

/// 统一的配置目录：
/// - macOS: `~/Library/Application Support/mpfm`
/// - Linux: `$XDG_CONFIG_HOME/mpfm`（回退 `~/.config/mpfm`）
/// - Windows: `%APPDATA%\mpfm`
///
/// 与 `main_cli` 的 `connections.json` 和 `logs/mpfm.log` 保持同一目录。
pub fn app_config_dir() -> Result<PathBuf, String> {
    dirs::config_dir()
        .map(|d| d.join(APP_DIR_NAME))
        .ok_or_else(|| "无法获取配置目录".to_string())
}

/// 统一的本地数据目录（存放 `editor-registry.json` 与 `edit-sessions/`）：
/// - macOS: `~/Library/Application Support/mpfm`
/// - Linux: `$XDG_DATA_HOME/mpfm`（回退 `~/.local/share/mpfm`）
/// - Windows: `%LOCALAPPDATA%\mpfm`
pub fn app_local_data_dir() -> Result<PathBuf, String> {
    dirs::data_local_dir()
        .or_else(dirs::config_dir)
        .map(|d| d.join(APP_DIR_NAME))
        .ok_or_else(|| "无法获取本地数据目录".to_string())
}

/// 默认本地挂载根目录：
/// - macOS / Linux / Windows(目录模式): `~/MPFM`
pub fn default_mount_root() -> Result<PathBuf, String> {
    dirs::home_dir()
        .map(|h| h.join("MPFM"))
        .ok_or_else(|| "无法获取用户主目录".to_string())
}

/// 本地挂载配置文件路径 (`mounts.json`)
pub fn mount_configs_path() -> Result<PathBuf, String> {
    Ok(app_config_dir()?.join("mounts.json"))
}

/// 活跃挂载状态记录文件路径 (`active-mounts.json`，用于崩溃后残留挂载清理)
pub fn active_mounts_state_path() -> Result<PathBuf, String> {
    Ok(app_local_data_dir()?.join("active-mounts.json"))
}

/// 本地挂载分块读缓存根目录 (`mount-cache/`)
pub fn mount_cache_dir() -> Result<PathBuf, String> {
    Ok(app_local_data_dir()?.join("mount-cache"))
}

/// 本地挂载写回暂存根目录 (`mount-spool/`)
pub fn mount_spool_dir() -> Result<PathBuf, String> {
    Ok(app_local_data_dir()?.join("mount-spool"))
}

/// 确保私有目录存在，并在 Unix 上强制设置 0o700 权限
pub fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// 旧版 Tauri 应用配置目录 (`com.mpfm.app`)
pub fn legacy_tauri_config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join(LEGACY_TAURI_IDENTIFIER))
}

/// 旧版 Tauri 应用本地数据目录 (`com.mpfm.app`)
pub fn legacy_tauri_local_data_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join(LEGACY_TAURI_IDENTIFIER))
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct MigrationReport {
    pub already_migrated: bool,
    pub migrated_files: Vec<String>,
    pub migrated_sessions: Vec<String>,
}

/// 启动时自动将旧版 Tauri (`com.mpfm.app`) 中的配置和编辑会话无损复制到统一 `mpfm` 目录。
///
/// 特点：
/// - **非破坏性**：只复制不删除旧目录文件，旧数据完整保留作为备份。
/// - **不覆盖已有目标**：若目标目录已有对应文件/会话，则跳过，绝不覆盖用户新配置。
/// - **幂等**：完成后写入 `.migrated_from_tauri_v1` 标记；重复调用直接返回。
pub fn migrate_legacy_tauri_data() -> MigrationReport {
    let Ok(target_config) = app_config_dir() else {
        return MigrationReport::default();
    };
    let Ok(target_data) = app_local_data_dir() else {
        return MigrationReport::default();
    };
    let legacy_config = legacy_tauri_config_dir();
    let legacy_data = legacy_tauri_local_data_dir();

    migrate_legacy_tauri_data_between(
        legacy_config.as_deref(),
        legacy_data.as_deref(),
        &target_config,
        &target_data,
    )
}

pub fn migrate_legacy_tauri_data_between(
    legacy_config: Option<&Path>,
    legacy_data: Option<&Path>,
    target_config: &Path,
    target_data: &Path,
) -> MigrationReport {
    let marker_path = target_config.join(MIGRATION_MARKER_FILE);
    if marker_path.exists() {
        return MigrationReport {
            already_migrated: true,
            ..Default::default()
        };
    }

    let mut report = MigrationReport::default();

    // 1. 迁移配置文件 (directories.json, editor-settings.json)
    if let Some(src_cfg) = legacy_config {
        if src_cfg.exists() && src_cfg != target_config {
            for file_name in ["directories.json", "editor-settings.json"] {
                let src = src_cfg.join(file_name);
                let dst = target_config.join(file_name);
                if src.is_file() && !dst.exists() {
                    if let Err(err) = copy_file_creating_parent(&src, &dst, false) {
                        warn!("迁移 {} 失败: {}", file_name, err);
                    } else {
                        info!("已从旧版 Tauri 目录迁移配置: {}", file_name);
                        report.migrated_files.push(file_name.to_string());
                    }
                }
            }
        }
    }

    // 2. 迁移本地数据 (editor-registry.json 与 edit-sessions/)
    if let Some(src_data) = legacy_data {
        if src_data.exists() && src_data != target_data {
            let src_registry = src_data.join("editor-registry.json");
            let dst_registry = target_data.join("editor-registry.json");
            if src_registry.is_file() && !dst_registry.exists() {
                if let Err(err) = copy_file_creating_parent(&src_registry, &dst_registry, true) {
                    warn!("迁移 editor-registry.json 失败: {}", err);
                } else {
                    info!("已从旧版 Tauri 目录迁移编辑器注册表: editor-registry.json");
                    report
                        .migrated_files
                        .push("editor-registry.json".to_string());
                }
            }

            let src_sessions = src_data.join("edit-sessions");
            let dst_sessions = target_data.join("edit-sessions");
            if src_sessions.is_dir() {
                if let Ok(entries) = fs::read_dir(&src_sessions) {
                    for entry in entries.flatten() {
                        let session_dir = entry.path();
                        if !session_dir.is_dir() {
                            continue;
                        }
                        let Some(session_id) = session_dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(str::to_string)
                        else {
                            continue;
                        };
                        let dst_session_dir = dst_sessions.join(&session_id);
                        if dst_session_dir.exists() {
                            continue;
                        }
                        match migrate_single_edit_session(&session_dir, &dst_session_dir) {
                            Ok(true) => {
                                info!("已迁移未完成的编辑会话: {}", session_id);
                                report.migrated_sessions.push(session_id);
                            }
                            Ok(false) => {}
                            Err(err) => {
                                warn!("迁移编辑会话 {} 失败: {}", session_id, err);
                            }
                        }
                    }
                }
            }
        }
    }

    // 写入迁移标记文件
    if let Err(err) = fs::create_dir_all(target_config) {
        warn!("创建配置目录失败，无法写入迁移标记: {}", err);
        return report;
    }
    let marker_json = serde_json::json!({
        "version": 1,
        "migratedAt": chrono::Utc::now().to_rfc3339(),
        "migratedFiles": report.migrated_files,
        "migratedSessions": report.migrated_sessions,
    });
    if let Ok(content) = serde_json::to_vec_pretty(&marker_json) {
        let _ = fs::write(&marker_path, content);
    }

    report
}

fn copy_file_creating_parent(src: &Path, dst: &Path, private: bool) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dst)?;
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dst, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = private;
    Ok(())
}

/// 迁移单个编辑会话目录，并重写 `session.json` 中的 `localPath` 指向新目录，
/// 否则 `scan_session_records` 的目录一致性校验会拒绝旧路径。
fn migrate_single_edit_session(src_dir: &Path, dst_dir: &Path) -> std::io::Result<bool> {
    let manifest_src = src_dir.join("session.json");
    if !manifest_src.is_file() {
        return Ok(false);
    }

    let manifest_bytes = fs::read(&manifest_src)?;
    let mut manifest_val: serde_json::Value = match serde_json::from_slice(&manifest_bytes) {
        Ok(v) => v,
        Err(_) => return Ok(false),
    };

    // 已完成或已放弃的旧会话无需迁移
    if let Some(status) = manifest_val.get("status").and_then(|v| v.as_str()) {
        if status == "completed" || status == "abandoned" {
            return Ok(false);
        }
    }

    fs::create_dir_all(dst_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dst_dir, fs::Permissions::from_mode(0o700));
    }

    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let src_file = entry.path();
        if !src_file.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        if file_name == "session.json" {
            continue;
        }
        let dst_file = dst_dir.join(file_name);
        copy_file_creating_parent(&src_file, &dst_file, true)?;
    }

    // 重写 localPath 到新的会话目录
    if let Some(old_local_path) = manifest_val.get("localPath").and_then(|v| v.as_str()) {
        if let Some(file_name) = Path::new(old_local_path).file_name() {
            let new_local_path = dst_dir.join(file_name);
            manifest_val["localPath"] =
                serde_json::Value::String(new_local_path.to_string_lossy().to_string());
        }
    }

    let manifest_dst = dst_dir.join("session.json");
    let updated_bytes = serde_json::to_vec_pretty(&manifest_val)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(&manifest_dst, updated_bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&manifest_dst, fs::Permissions::from_mode(0o600));
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_configs_and_rewrites_edit_session_local_path() {
        let root = tempfile::tempdir().unwrap();
        let legacy_cfg = root.path().join("legacy_cfg");
        let legacy_data = root.path().join("legacy_data");
        let new_cfg = root.path().join("new_cfg");
        let new_data = root.path().join("new_data");

        fs::create_dir_all(&legacy_cfg).unwrap();
        fs::create_dir_all(legacy_data.join("edit-sessions/sess-1")).unwrap();
        fs::create_dir_all(legacy_data.join("edit-sessions/sess-done")).unwrap();

        fs::write(
            legacy_cfg.join("directories.json"),
            r#"[{"id":"default","name":"All","connectionIds":["c1"],"expanded":true}]"#,
        )
        .unwrap();
        fs::write(
            legacy_cfg.join("editor-settings.json"),
            r#"{"version":3,"defaultEditorId":"e1","editorOrder":["e1"]}"#,
        )
        .unwrap();
        fs::write(
            legacy_data.join("editor-registry.json"),
            r#"[{"id":"e1","name":"Zed","path":"/Applications/Zed.app"}]"#,
        )
        .unwrap();

        let old_local = legacy_data.join("edit-sessions/sess-1/notes.txt");
        fs::write(&old_local, "hello").unwrap();
        fs::write(
            legacy_data.join("edit-sessions/sess-1/session.json"),
            serde_json::json!({
                "sessionId": "sess-1",
                "connectionId": "c1",
                "remotePath": "/notes.txt",
                "fileName": "notes.txt",
                "editorId": "e1",
                "editorName": "Zed",
                "localPath": old_local.to_string_lossy(),
                "baselineDigest": [],
                "baselineRemote": { "etag": null, "version": null, "modified": null, "size": 5 },
                "status": "editing",
                "error": null
            })
            .to_string(),
        )
        .unwrap();

        fs::write(
            legacy_data.join("edit-sessions/sess-done/session.json"),
            serde_json::json!({
                "sessionId": "sess-done",
                "status": "completed"
            })
            .to_string(),
        )
        .unwrap();

        let report = migrate_legacy_tauri_data_between(
            Some(&legacy_cfg),
            Some(&legacy_data),
            &new_cfg,
            &new_data,
        );

        assert!(!report.already_migrated);
        assert_eq!(report.migrated_files.len(), 3);
        assert_eq!(report.migrated_sessions, vec!["sess-1".to_string()]);
        assert!(new_cfg.join("directories.json").is_file());
        assert!(new_cfg.join("editor-settings.json").is_file());
        assert!(new_data.join("editor-registry.json").is_file());
        assert!(new_data.join("edit-sessions/sess-1/notes.txt").is_file());
        assert!(!new_data.join("edit-sessions/sess-done").exists());
        // Legacy files untouched
        assert!(legacy_cfg.join("directories.json").is_file());

        // Verify localPath rewritten to new directory
        let migrated_manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(new_data.join("edit-sessions/sess-1/session.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            migrated_manifest["localPath"].as_str().unwrap(),
            new_data
                .join("edit-sessions/sess-1/notes.txt")
                .to_string_lossy()
        );

        // Second run is idempotent
        let second = migrate_legacy_tauri_data_between(
            Some(&legacy_cfg),
            Some(&legacy_data),
            &new_cfg,
            &new_data,
        );
        assert!(second.already_migrated);
    }

    #[test]
    fn migration_does_not_overwrite_existing_target_files() {
        let root = tempfile::tempdir().unwrap();
        let legacy_cfg = root.path().join("legacy_cfg");
        let new_cfg = root.path().join("new_cfg");
        let new_data = root.path().join("new_data");
        fs::create_dir_all(&legacy_cfg).unwrap();
        fs::create_dir_all(&new_cfg).unwrap();

        fs::write(legacy_cfg.join("directories.json"), r#"[{"id":"old"}]"#).unwrap();
        fs::write(new_cfg.join("directories.json"), r#"[{"id":"new"}]"#).unwrap();

        let report =
            migrate_legacy_tauri_data_between(Some(&legacy_cfg), None, &new_cfg, &new_data);

        assert!(report.migrated_files.is_empty());
        assert_eq!(
            fs::read_to_string(new_cfg.join("directories.json")).unwrap(),
            r#"[{"id":"new"}]"#
        );
    }
}
