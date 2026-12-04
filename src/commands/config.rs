use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::core::paths::app_config_dir;

use super::types::ApiResponse;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_theme_mode")]
    pub theme_mode: String,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    #[serde(default = "default_true")]
    pub close_to_menu_bar: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub skipped_update_version: Option<String>,
    #[serde(default)]
    pub mount_root_dir: Option<String>,
    #[serde(default = "default_mount_cache_max_mb")]
    pub mount_cache_max_mb: u64,
}

fn default_mount_cache_max_mb() -> u64 {
    4096
}

fn default_language() -> String {
    "zh".to_string()
}

fn default_theme_mode() -> String {
    "system".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: default_language(),
            theme_mode: default_theme_mode(),
            sidebar_collapsed: false,
            close_to_menu_bar: true,
            auto_check_updates: true,
            skipped_update_version: None,
            mount_root_dir: None,
            mount_cache_max_mb: default_mount_cache_max_mb(),
        }
    }
}

pub fn load_app_settings_sync() -> AppSettings {
    let Ok(config_dir) = app_config_dir() else {
        return AppSettings::default();
    };
    let path = config_dir.join("app-settings.json");
    let Ok(content) = std::fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

pub fn save_app_settings_sync(settings: &AppSettings) -> Result<(), String> {
    let config_dir = app_config_dir()?;
    std::fs::create_dir_all(&config_dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
    let path = config_dir.join("app-settings.json");
    let content =
        serde_json::to_string_pretty(settings).map_err(|e| format!("序列化应用设置失败: {}", e))?;
    std::fs::write(&path, content).map_err(|e| format!("保存应用设置失败: {}", e))
}

pub fn save_app_config_sync(key: &str, data: &str) -> Result<(), String> {
    let config_dir = app_config_dir()?;
    std::fs::create_dir_all(&config_dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
    let config_file = config_dir.join(format!("{}.json", key));
    std::fs::write(&config_file, data).map_err(|e| format!("保存配置失败: {}", e))
}

pub fn load_app_config_sync(key: &str) -> Result<String, String> {
    let config_dir = app_config_dir()?;
    let config_file = config_dir.join(format!("{}.json", key));
    if config_file.exists() {
        std::fs::read_to_string(&config_file).map_err(|e| format!("读取配置失败: {}", e))
    } else {
        Ok(String::new())
    }
}

pub async fn save_app_config(key: String, data: String) -> ApiResponse<bool> {
    match save_app_config_sync(&key, &data) {
        Ok(_) => ApiResponse::success(true),
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn load_app_config(key: String) -> ApiResponse<String> {
    match load_app_config_sync(&key) {
        Ok(content) => ApiResponse::success(content),
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn delete_app_config(key: String) -> ApiResponse<bool> {
    match app_config_dir() {
        Ok(config_dir) => {
            let config_file = config_dir.join(format!("{}.json", key));
            if config_file.exists() {
                match std::fs::remove_file(&config_file) {
                    Ok(_) => ApiResponse::success(true),
                    Err(e) => ApiResponse::error(format!("删除配置失败: {}", e)),
                }
            } else {
                ApiResponse::success(true)
            }
        }
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn export_app_config(keys: Vec<String>) -> ApiResponse<HashMap<String, String>> {
    match app_config_dir() {
        Ok(config_dir) => {
            let mut exported_data = HashMap::new();
            for key in keys {
                let config_file = config_dir.join(format!("{}.json", key));
                if config_file.exists() {
                    if let Ok(content) = std::fs::read_to_string(&config_file) {
                        exported_data.insert(key, content);
                    }
                }
            }
            ApiResponse::success(exported_data)
        }
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn import_app_config(config_data: HashMap<String, String>) -> ApiResponse<bool> {
    match app_config_dir() {
        Ok(config_dir) => {
            if let Err(e) = std::fs::create_dir_all(&config_dir) {
                return ApiResponse::error(format!("创建配置目录失败: {}", e));
            }
            for (key, data) in config_data {
                let config_file = config_dir.join(format!("{}.json", key));
                if let Err(e) = std::fs::write(&config_file, data) {
                    return ApiResponse::error(format!("导入配置 {} 失败: {}", key, e));
                }
            }
            ApiResponse::success(true)
        }
        Err(e) => ApiResponse::error(e),
    }
}
