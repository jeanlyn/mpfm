use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{debug, warn};
use opendal::Operator;

use crate::core::file::{copy_remote_file_between_operators, BatchDownloadResult, FileManager};
use crate::core::{Error, Result};
use crate::protocols::create_protocol;
use async_channel::Sender;
use serde::Serialize;

use super::cache::{self, FileSortField, SortDirection};
use super::types::{ApiResponse, FileInfo, PaginatedFileList};
use super::utils::get_connection_config;

/// 流式加载目录时向 UI 推送的快照事件
#[derive(Debug, Clone)]
pub enum DirectoryStreamUpdate {
    Snapshot {
        files: Vec<FileInfo>,
        total: usize,
        complete: bool,
        from_cache: bool,
    },
    Error(String),
}

/// 同步尝试从内存缓存中直接读取已完成的目录分页。
///
/// 仅当缓存已完成、元数据完整，且目标排序索引已就绪（或为默认 `(Name, Asc)`）时才在 UI 线程同步 O(page_size) 切片返回；
/// 首次切换到非默认排序或本地 `fs` 尚未补齐元数据时返回 `None`，交给后台线程处理，避免阻塞 UI。
pub fn try_get_cached_directory_page(
    connection_id: &str,
    path: &str,
    page: usize,
    page_size: usize,
    sort_field: FileSortField,
    sort_direction: SortDirection,
) -> Option<(Vec<FileInfo>, usize, bool)> {
    let (files, total) = cache::try_slice_cached_sorted_page(
        connection_id,
        path,
        sort_field,
        sort_direction,
        page,
        page_size,
    )?;
    Some((files, total, true))
}

/// 失效单个目录缓存（供刷新与写操作调用）
pub fn invalidate_directory_cache(connection_id: &str, path: &str) {
    cache::invalidate_directory(connection_id, path);
}

/// 失效整个连接的目录与 Operator 缓存
pub fn invalidate_connection_cache(connection_id: &str) {
    cache::invalidate_connection(connection_id);
}

/// 优先命中缓存、否则流式增量拉取目录并推送首屏与完成快照。
///
/// - `force_refresh = true` 时强制清除当前目录缓存重新拉取；
/// - 收到首批数据（1 次 S3 `ListObjectsV2` 请求内）即立刻推送首屏快照；
/// - 完整拉取结束后写入目录缓存，并在后台构建/复用排序索引；
/// - 本地 `fs` 等列表不含大小/时间的后端：按名称浏览时仅补齐当前页元数据，按大小/时间排序时先补齐候选项元数据再排序分页。
#[allow(clippy::too_many_arguments)]
pub async fn stream_directory_page(
    connection_id: String,
    path: String,
    page: usize,
    page_size: usize,
    sort_field: FileSortField,
    sort_direction: SortDirection,
    force_refresh: bool,
    cancel_flag: Arc<AtomicBool>,
    tx: Sender<DirectoryStreamUpdate>,
) {
    let (protocol_type, config) = match get_connection_config(&connection_id) {
        Ok(cfg) => cfg,
        Err(e) => {
            let _ = tx.send(DirectoryStreamUpdate::Error(e)).await;
            return;
        }
    };

    let operator = match cache::get_or_create_operator(&connection_id, &protocol_type, &config) {
        Ok(op) => op,
        Err(e) => {
            let _ = tx
                .send(DirectoryStreamUpdate::Error(format!(
                    "创建连接客户端失败: {}",
                    e
                )))
                .await;
            return;
        }
    };

    let file_manager = FileManager::new(operator);
    stream_directory_page_with_manager(
        file_manager,
        connection_id,
        path,
        page,
        page_size,
        sort_field,
        sort_direction,
        force_refresh,
        cancel_flag,
        tx,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn stream_directory_page_with_manager(
    file_manager: FileManager,
    connection_id: String,
    path: String,
    page: usize,
    page_size: usize,
    sort_field: FileSortField,
    sort_direction: SortDirection,
    force_refresh: bool,
    cancel_flag: Arc<AtomicBool>,
    tx: Sender<DirectoryStreamUpdate>,
) {
    let list_has_full_meta = file_manager.list_provides_full_metadata();

    if force_refresh {
        cache::invalidate_directory(&connection_id, &path);
    } else if let Some(mut cached) = cache::get_cached_directory(&connection_id, &path) {
        if cached.complete {
            let total = cached.entries.len();
            if !cached.metadata_complete && (sort_field.needs_metadata() || total <= 100) {
                let mut enriched =
                    enrich_cmd_file_infos(&file_manager, cached.entries.as_ref().clone()).await;
                if cancel_flag.load(Ordering::Relaxed) {
                    return;
                }
                cache::sort_file_infos(&mut enriched);
                cached = cache::put_cached_directory_with_metadata(
                    &connection_id,
                    &path,
                    Arc::new(enriched),
                    true,
                    true,
                );
            }

            let indices = cache::get_or_build_sorted_indices(
                &connection_id,
                &path,
                &cached.entries,
                &cached.name_lower,
                sort_field,
                sort_direction,
            );
            let (eff_page, eff_size) = if total <= 100 && page == 0 {
                (0, total.max(1))
            } else {
                (page, page_size)
            };
            let raw_files = cache::slice_by_indices(
                &cached.entries,
                indices.as_deref().map(Vec::as_slice),
                eff_page,
                eff_size,
            );
            let files = if !cached.metadata_complete {
                enrich_cmd_file_infos(&file_manager, raw_files).await
            } else {
                raw_files
            };
            if cancel_flag.load(Ordering::Relaxed) {
                return;
            }
            let _ = tx
                .send(DirectoryStreamUpdate::Snapshot {
                    files,
                    total,
                    complete: true,
                    from_cache: true,
                })
                .await;
            return;
        }
    }

    // 首屏推送阈值：确保第 1 次 S3 1000 条响应内立即触发首屏渲染
    let first_emit_count = ((page + 1) * page_size.max(1)).clamp(100, 500);
    let tx_batch = tx.clone();
    let cid_batch = connection_id.clone();
    let path_batch = path.clone();
    let mut emitted_first_page = false;
    let defer_preview_until_enriched = !list_has_full_meta && sort_field.needs_metadata();

    let stream_res = file_manager
        .list_stream_batches(
            &path,
            first_emit_count,
            Some(cancel_flag.clone()),
            |raw, is_final| {
                if is_final {
                    return true;
                }
                let total = raw.len();
                // 本地 fs 按大小/时间排序时，先等全量补齐元数据再展示排序结果，避免先展示错误的顺序
                if defer_preview_until_enriched {
                    return tx_batch
                        .try_send(DirectoryStreamUpdate::Snapshot {
                            files: Vec::new(),
                            total,
                            complete: false,
                            from_cache: false,
                        })
                        .is_ok();
                }

                // 仅在首次推送或尚未覆盖请求页时做切片并推送文件列表，避免大目录后台扫描时反复全量排序
                if !emitted_first_page {
                    emitted_first_page = true;
                    let mut sorted_first: Vec<FileInfo> =
                        raw.iter().cloned().map(Into::into).collect();
                    cache::sort_file_infos(&mut sorted_first);
                    let page_files = cache::sort_and_slice_page(
                        &sorted_first,
                        sort_field,
                        sort_direction,
                        page,
                        page_size,
                    );
                    cache::put_cached_directory_with_metadata(
                        &cid_batch,
                        &path_batch,
                        Arc::new(sorted_first),
                        false,
                        list_has_full_meta,
                    );
                    return tx_batch
                        .try_send(DirectoryStreamUpdate::Snapshot {
                            files: page_files,
                            total,
                            complete: false,
                            from_cache: false,
                        })
                        .is_ok();
                }

                // 后续增量仅更新已加载总数，保持首屏列表稳定不抖动
                tx_batch
                    .try_send(DirectoryStreamUpdate::Snapshot {
                        files: Vec::new(),
                        total,
                        complete: false,
                        from_cache: false,
                    })
                    .is_ok()
            },
        )
        .await;

    match stream_res {
        Ok(all_raw) => {
            if cancel_flag.load(Ordering::Relaxed) {
                return;
            }
            let mut all_files: Vec<FileInfo> = all_raw.into_iter().map(Into::into).collect();
            let total = all_files.len();
            let should_enrich_all =
                !list_has_full_meta && (total <= 100 || sort_field.needs_metadata());
            if should_enrich_all {
                all_files = enrich_cmd_file_infos(&file_manager, all_files).await;
                if cancel_flag.load(Ordering::Relaxed) {
                    return;
                }
            }
            let metadata_complete = list_has_full_meta || should_enrich_all;
            cache::sort_file_infos(&mut all_files);
            let cached = cache::put_cached_directory_with_metadata(
                &connection_id,
                &path,
                Arc::new(all_files),
                true,
                metadata_complete,
            );

            let indices = cache::get_or_build_sorted_indices(
                &connection_id,
                &path,
                &cached.entries,
                &cached.name_lower,
                sort_field,
                sort_direction,
            );
            let (eff_page, eff_size) = if total <= 100 && page == 0 {
                (0, total.max(1))
            } else {
                (page, page_size)
            };
            let raw_page = cache::slice_by_indices(
                &cached.entries,
                indices.as_deref().map(Vec::as_slice),
                eff_page,
                eff_size,
            );
            let files = if !metadata_complete {
                enrich_cmd_file_infos(&file_manager, raw_page).await
            } else {
                raw_page
            };
            if cancel_flag.load(Ordering::Relaxed) {
                return;
            }
            let _ = tx
                .send(DirectoryStreamUpdate::Snapshot {
                    files,
                    total,
                    complete: true,
                    from_cache: false,
                })
                .await;
        }
        Err(e) if e.is_cancelled() => {}
        Err(e) => {
            let _ = tx
                .send(DirectoryStreamUpdate::Error(format!(
                    "加载文件列表失败: {}",
                    e
                )))
                .await;
        }
    }
}

async fn enrich_cmd_file_infos(file_manager: &FileManager, files: Vec<FileInfo>) -> Vec<FileInfo> {
    let core_items: Vec<crate::core::file::FileInfo> = files
        .into_iter()
        .map(|f| crate::core::file::FileInfo {
            name: f.name,
            path: f.path,
            is_dir: f.is_dir,
            size: f.size,
            modified: f.modified,
        })
        .collect();
    file_manager
        .enrich_file_infos_metadata(core_items)
        .await
        .into_iter()
        .map(Into::into)
        .collect()
}

/// 全局上传取消令牌表：uploadId -> 取消标志。
/// 上传开始时注册，上传结束（成功/失败/取消）后移除。
/// `cancel_upload` 命令据此置位以中断对应上传。
static UPLOAD_CANCEL_TOKENS: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();

fn cancel_tokens() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    UPLOAD_CANCEL_TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 注册一次上传的取消令牌，返回其克隆供上传循环检查。
/// 上传结束后应调用 `remove_upload_cancel_token` 清理。
fn register_upload_cancel_token(upload_id: &str) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    if let Ok(mut tokens) = cancel_tokens().lock() {
        tokens.insert(upload_id.to_string(), flag.clone());
    }
    flag
}

/// 置位指定上传的取消标志；返回是否找到该上传。
fn set_upload_cancelled(upload_id: &str) -> bool {
    if let Ok(tokens) = cancel_tokens().lock() {
        if let Some(flag) = tokens.get(upload_id) {
            flag.store(true, Ordering::Relaxed);
            return true;
        }
    }
    false
}

/// 移除指定上传的取消令牌。
fn remove_upload_cancel_token(upload_id: &str) {
    if let Ok(mut tokens) = cancel_tokens().lock() {
        tokens.remove(upload_id);
    }
}

/// 上传 ID 自增计数器，配合时间戳保证全局唯一
static UPLOAD_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 生成一个唯一的上传 ID（时间戳 + 自增计数）
fn generate_upload_id() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let n = UPLOAD_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("upload_{}_{}", ts, n)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadProgressPayload {
    pub transferred: u64,
    pub total: u64,
    pub file_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
    pub completed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 目录上传汇总：成功文件数（仅完成事件携带）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploaded_count: Option<usize>,
    /// 目录上传汇总：失败文件数（仅完成事件携带）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_count: Option<usize>,
    /// 当前上传的唯一 ID，用于发起取消
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_id: Option<String>,
    /// 是否已被用户取消（完成事件携带）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<bool>,
}

fn emit_upload_progress(
    progress_tx: &Option<Sender<UploadProgressPayload>>,
    payload: UploadProgressPayload,
) {
    if let Some(tx) = progress_tx {
        let _ = tx.try_send(payload);
    }
}

fn maybe_emit_upload_progress(
    enabled: bool,
    progress_tx: &Option<Sender<UploadProgressPayload>>,
    payload: UploadProgressPayload,
) {
    if enabled {
        emit_upload_progress(progress_tx, payload);
    }
}

/// 取消指定上传。置位取消标志后，上传循环在下一个分块检查点中止上传。
pub async fn cancel_upload(upload_id: String) -> ApiResponse<bool> {
    let found = set_upload_cancelled(&upload_id);
    if found {
        ApiResponse::success(true)
    } else {
        ApiResponse::error(format!("未找到进行中的上传: {}", upload_id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliShell {
    Bash,
    PowerShell,
}

impl CliShell {
    fn from_target(target_shell: &str) -> Result<Self> {
        match target_shell {
            "bash" => Ok(Self::Bash),
            "powershell" => Ok(Self::PowerShell),
            other => Err(Error::new_config(&format!("不支持的目标 shell: {}", other))),
        }
    }
}

fn shell_escape(value: &str, shell: CliShell) -> String {
    match shell {
        CliShell::Bash => format!("'{}'", value.replace('\'', "'\\''")),
        CliShell::PowerShell => format!("'{}'", value.replace('\'', "''")),
    }
}

fn build_download_cli_command(
    binary_name: &str,
    protocol_type: &str,
    config: &HashMap<String, String>,
    remote_path: &str,
    local_path: &str,
    shell: CliShell,
) -> Result<String> {
    let ordered_config: BTreeMap<String, String> = config
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();

    let config_json = serde_json::to_string(&ordered_config)
        .map_err(|e| Error::new_config(&format!("序列化连接配置失败: {}", e)))?;

    Ok(format!(
        "{} download --type {} --config {} {} {}",
        binary_name,
        shell_escape(protocol_type, shell),
        shell_escape(&config_json, shell),
        shell_escape(remote_path, shell),
        shell_escape(local_path, shell)
    ))
}

fn default_download_target(remote_path: &str) -> String {
    let file_name = remote_path
        .split('/')
        .rfind(|part| !part.is_empty())
        .unwrap_or("downloaded-file");

    format!("./{}", file_name)
}

fn url_encode_segment(segment: &str) -> String {
    let mut encoded = String::new();
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => {
                encoded.push_str(&format!("%{:02X}", byte));
            }
        }
    }
    encoded
}

fn url_encode_path(path: &str) -> String {
    if path == "/" {
        return "/".to_string();
    }

    let leading_slash = path.starts_with('/');
    let encoded = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(url_encode_segment)
        .collect::<Vec<_>>()
        .join("/");

    if leading_slash {
        format!("/{}", encoded)
    } else {
        encoded
    }
}

fn join_ftp_path(root: Option<&str>, remote_path: &str) -> String {
    let remote = remote_path.trim().trim_start_matches('/');

    match root.map(str::trim).filter(|value| !value.is_empty()) {
        None | Some("/") => {
            if remote.is_empty() {
                "/".to_string()
            } else {
                format!("/{}", remote)
            }
        }
        Some(root) => {
            let root = root.trim_end_matches('/');
            if remote.is_empty() {
                root.to_string()
            } else {
                format!("{}/{}", root, remote)
            }
        }
    }
}

fn build_s3_download_url(config: &HashMap<String, String>, remote_path: &str) -> Result<String> {
    let bucket = config
        .get("bucket")
        .ok_or_else(|| Error::new_config("S3配置缺少 'bucket' 参数"))?;
    let region = config
        .get("region")
        .ok_or_else(|| Error::new_config("S3配置缺少 'region' 参数"))?;
    let key = url_encode_path(remote_path.trim_start_matches('/'));
    let path_style = config
        .get("path_style")
        .map(|value| value.to_lowercase() == "true")
        .unwrap_or(false);

    if let Some(endpoint) = config
        .get("endpoint")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        let endpoint = endpoint.trim_end_matches('/');
        Ok(format!("{}/{}/{}", endpoint, bucket, key))
    } else if path_style {
        Ok(format!(
            "https://s3.{}.amazonaws.com/{}/{}",
            region, bucket, key
        ))
    } else {
        Ok(format!(
            "https://{}.s3.{}.amazonaws.com/{}",
            bucket, region, key
        ))
    }
}

fn format_download_curl_command(
    protocol_type: &str,
    config: &HashMap<String, String>,
    remote_path: &str,
    local_path: &str,
) -> Result<String> {
    match protocol_type {
        "s3" => {
            let access_key = config
                .get("access_key")
                .ok_or_else(|| Error::new_config("S3配置缺少 'access_key' 参数"))?;
            let secret_key = config
                .get("secret_key")
                .ok_or_else(|| Error::new_config("S3配置缺少 'secret_key' 参数"))?;
            let region = config
                .get("region")
                .ok_or_else(|| Error::new_config("S3配置缺少 'region' 参数"))?;
            let url = build_s3_download_url(config, remote_path)?;

            Ok(format!(
                "curl -L {} --aws-sigv4 'aws:amz:{}:s3' --user {} -o {}",
                shell_escape(&url, CliShell::Bash),
                region,
                shell_escape(&format!("{}:{}", access_key, secret_key), CliShell::Bash),
                shell_escape(local_path, CliShell::Bash),
            ))
        }
        "ftp" => {
            let host = config
                .get("host")
                .ok_or_else(|| Error::new_config("FTP配置缺少 'host' 参数"))?;
            let port = config
                .get("port")
                .cloned()
                .unwrap_or_else(|| "21".to_string());
            let username = config
                .get("username")
                .ok_or_else(|| Error::new_config("FTP配置缺少 'username' 参数"))?;
            let password = config
                .get("password")
                .ok_or_else(|| Error::new_config("FTP配置缺少 'password' 参数"))?;
            let secure = config
                .get("secure")
                .map(|value| value.to_lowercase() == "true")
                .unwrap_or(false);
            let root = config
                .get("root_dir")
                .or_else(|| config.get("root"))
                .map(String::as_str);
            let full_path = join_ftp_path(root, remote_path);
            let scheme = if secure { "ftps" } else { "ftp" };
            let url = format!(
                "{}://{}:{}{}",
                scheme,
                host,
                port,
                url_encode_path(&full_path)
            );

            Ok(format!(
                "curl -L -u {} {} -o {}",
                shell_escape(&format!("{}:{}", username, password), CliShell::Bash),
                shell_escape(&url, CliShell::Bash),
                shell_escape(local_path, CliShell::Bash),
            ))
        }
        "fs" => Err(Error::new_not_supported(
            "本地文件系统连接不支持生成 curl 命令",
        )),
        other => Err(Error::new_not_supported(&format!(
            "协议 {} 暂不支持生成 curl 命令",
            other
        ))),
    }
}

pub async fn list_files(connection_id: String, path: String) -> ApiResponse<Vec<FileInfo>> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => {
            match cache::get_or_create_operator(&connection_id, &protocol_type, &config) {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    let list_has_full_meta = file_manager.list_provides_full_metadata();
                    if let Some(cached) = cache::get_cached_directory(&connection_id, &path) {
                        if cached.complete {
                            let files = if !cached.metadata_complete {
                                let mut enriched = enrich_cmd_file_infos(
                                    &file_manager,
                                    cached.entries.as_ref().clone(),
                                )
                                .await;
                                cache::sort_file_infos(&mut enriched);
                                cache::put_cached_directory_with_metadata(
                                    &connection_id,
                                    &path,
                                    Arc::new(enriched.clone()),
                                    true,
                                    true,
                                );
                                enriched
                            } else {
                                cached.entries.as_ref().clone()
                            };
                            return ApiResponse::success(files);
                        }
                    }
                    match file_manager.list(&path).await {
                        Ok(entries) => {
                            let mut files =
                                entries_to_file_info(&file_manager, entries, !list_has_full_meta)
                                    .await;
                            cache::sort_file_infos(&mut files);
                            cache::put_cached_directory_with_metadata(
                                &connection_id,
                                &path,
                                Arc::new(files.clone()),
                                true,
                                true,
                            );
                            ApiResponse::success(files)
                        }
                        Err(e) => ApiResponse::error(format!("列出文件失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            }
        }
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn list_files_paginated(
    connection_id: String,
    path: String,
    page: usize,
    page_size: usize,
) -> ApiResponse<PaginatedFileList> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => {
            match cache::get_or_create_operator(&connection_id, &protocol_type, &config) {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    let list_has_full_meta = file_manager.list_provides_full_metadata();
                    if let Some(cached) = cache::get_cached_directory(&connection_id, &path) {
                        if cached.complete {
                            let total = cached.entries.len();
                            let raw_files = cache::slice_page(&cached.entries, page, page_size);
                            let files = if !cached.metadata_complete {
                                enrich_cmd_file_infos(&file_manager, raw_files).await
                            } else {
                                raw_files
                            };
                            return ApiResponse::success(PaginatedFileList {
                                files,
                                total,
                                page,
                                page_size,
                                has_more: (page + 1) * page_size < total,
                            });
                        }
                    }

                    match file_manager.list(&path).await {
                        Ok(entries) => {
                            let mut all_files: Vec<FileInfo> = entries
                                .iter()
                                .map(|entry| file_manager.entry_to_file_info(entry).into())
                                .collect();
                            cache::sort_file_infos(&mut all_files);
                            let total = all_files.len();
                            let shared = Arc::new(all_files);
                            cache::put_cached_directory_with_metadata(
                                &connection_id,
                                &path,
                                shared.clone(),
                                true,
                                list_has_full_meta,
                            );

                            let raw_files = cache::slice_page(&shared, page, page_size);
                            let files = if !list_has_full_meta {
                                enrich_cmd_file_infos(&file_manager, raw_files).await
                            } else {
                                raw_files
                            };

                            let paginated_list = PaginatedFileList {
                                files,
                                total,
                                page,
                                page_size,
                                has_more: (page + 1) * page_size < total,
                            };

                            ApiResponse::success(paginated_list)
                        }
                        Err(e) => ApiResponse::error(format!("分页列出文件失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            }
        }
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn upload_file(
    progress_tx: Option<Sender<UploadProgressPayload>>,
    connection_id: String,
    local_path: String,
    remote_path: String,
    emit_progress: bool,
) -> ApiResponse<bool> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match create_protocol(&protocol_type, &config) {
            Ok(protocol) => match protocol.create_operator() {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    let tx_for_progress = progress_tx.clone();
                    let upload_id = generate_upload_id();
                    let cancel_flag = register_upload_cancel_token(&upload_id);
                    // 复用进度回调中已读取到的文件总大小，避免完成事件再次 stat 文件
                    // （上传过程中文件被改写会导致二次 stat 拿到错误的尺寸）。
                    let known_total = Arc::new(Mutex::new(0u64));
                    let known_total_for_cb = known_total.clone();
                    let upload_id_for_cb = upload_id.clone();
                    let result = file_manager
                        .upload_with_progress(
                            std::path::Path::new(&local_path),
                            &remote_path,
                            move |transferred, total, file_name| {
                                if let Ok(mut t) = known_total_for_cb.lock() {
                                    *t = total;
                                }
                                maybe_emit_upload_progress(
                                    emit_progress,
                                    &tx_for_progress,
                                    UploadProgressPayload {
                                        transferred,
                                        total,
                                        file_name: file_name.to_string(),
                                        file_index: None,
                                        file_count: None,
                                        completed: false,
                                        error: None,
                                        uploaded_count: None,
                                        failed_count: None,
                                        upload_id: Some(upload_id_for_cb.clone()),
                                        cancelled: None,
                                    },
                                );
                            },
                            Some(cancel_flag),
                        )
                        .await;
                    // 无论结果如何，都清理取消令牌
                    remove_upload_cancel_token(&upload_id);

                    match result {
                        Ok(_) => {
                            let parent = cache::parent_cache_path(&remote_path);
                            cache::invalidate_directory(&connection_id, &parent);
                            let total_size = known_total.lock().map(|t| *t).unwrap_or(0u64);
                            let file_name = std::path::Path::new(&local_path)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| "uploaded_file".to_string());
                            maybe_emit_upload_progress(
                                emit_progress,
                                &progress_tx,
                                UploadProgressPayload {
                                    transferred: total_size,
                                    total: total_size,
                                    file_name,
                                    file_index: None,
                                    file_count: None,
                                    completed: true,
                                    error: None,
                                    uploaded_count: None,
                                    failed_count: None,
                                    upload_id: Some(upload_id),
                                    cancelled: None,
                                },
                            );
                            ApiResponse::success(true)
                        }
                        Err(e) if e.is_cancelled() => {
                            let file_name = std::path::Path::new(&local_path)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| "uploaded_file".to_string());
                            maybe_emit_upload_progress(
                                emit_progress,
                                &progress_tx,
                                UploadProgressPayload {
                                    transferred: 0,
                                    total: 0,
                                    file_name,
                                    file_index: None,
                                    file_count: None,
                                    completed: true,
                                    error: None,
                                    uploaded_count: None,
                                    failed_count: None,
                                    upload_id: Some(upload_id),
                                    cancelled: Some(true),
                                },
                            );
                            ApiResponse::error("上传已取消".to_string())
                        }
                        Err(e) => {
                            let file_name = std::path::Path::new(&local_path)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| "uploaded_file".to_string());
                            maybe_emit_upload_progress(
                                emit_progress,
                                &progress_tx,
                                UploadProgressPayload {
                                    transferred: 0,
                                    total: 0,
                                    file_name,
                                    file_index: None,
                                    file_count: None,
                                    completed: true,
                                    error: Some(format!("上传文件失败: {}", e)),
                                    uploaded_count: None,
                                    failed_count: None,
                                    upload_id: Some(upload_id),
                                    cancelled: None,
                                },
                            );
                            ApiResponse::error(format!("上传文件失败: {}", e))
                        }
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            },
            Err(e) => ApiResponse::error(format!("创建协议失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn upload_directory(
    progress_tx: Option<Sender<UploadProgressPayload>>,
    connection_id: String,
    local_dir_path: String,
    remote_base_path: String,
) -> ApiResponse<usize> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match create_protocol(&protocol_type, &config) {
            Ok(protocol) => match protocol.create_operator() {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    let tx_for_progress = progress_tx.clone();
                    let upload_id = generate_upload_id();
                    let cancel_flag = register_upload_cancel_token(&upload_id);
                    let upload_id_for_cb = upload_id.clone();
                    let result = file_manager
                        .upload_directory_with_progress(
                            std::path::Path::new(&local_dir_path),
                            &remote_base_path,
                            move |file_index, file_count, transferred, total, file_name, error| {
                                emit_upload_progress(
                                    &tx_for_progress,
                                    UploadProgressPayload {
                                        transferred,
                                        total,
                                        file_name: file_name.to_string(),
                                        file_index: Some(file_index),
                                        file_count: Some(file_count),
                                        // 单文件失败时通过 error 字段上报，completed 保持 false，
                                        // 由目录上传的最终完成事件统一汇总。
                                        completed: false,
                                        error: error.map(|s| s.to_string()),
                                        uploaded_count: None,
                                        failed_count: None,
                                        upload_id: Some(upload_id_for_cb.clone()),
                                        cancelled: None,
                                    },
                                );
                            },
                            Some(cancel_flag),
                        )
                        .await;
                    // 无论结果如何，都清理取消令牌
                    remove_upload_cancel_token(&upload_id);

                    match result {
                        Ok(res) => {
                            let parent = cache::parent_cache_path(&remote_base_path);
                            cache::invalidate_directory(&connection_id, &parent);
                            cache::invalidate_directory_subtree(&connection_id, &remote_base_path);
                            // 部分失败也视为整体失败，但在 error 中说明成功/失败明细，
                            // 便于界面区分"全部成功"与"部分成功"。
                            let payload_error = if res.is_full_success() {
                                None
                            } else {
                                Some(format!(
                                    "部分文件上传失败：成功 {}，失败 {}（共 {}）",
                                    res.uploaded, res.failed, res.total
                                ))
                            };
                            emit_upload_progress(
                                &progress_tx,
                                UploadProgressPayload {
                                    transferred: 0,
                                    total: 0,
                                    file_name: String::new(),
                                    file_index: None,
                                    file_count: Some(res.total),
                                    completed: true,
                                    error: payload_error,
                                    uploaded_count: Some(res.uploaded),
                                    failed_count: Some(res.failed),
                                    upload_id: Some(upload_id),
                                    cancelled: None,
                                },
                            );
                            if res.is_full_success() {
                                ApiResponse::success(res.uploaded)
                            } else {
                                ApiResponse::error(format!(
                                    "上传目录失败：成功 {}，失败 {}（共 {}）",
                                    res.uploaded, res.failed, res.total
                                ))
                            }
                        }
                        Err(e) if e.is_cancelled() => {
                            emit_upload_progress(
                                &progress_tx,
                                UploadProgressPayload {
                                    transferred: 0,
                                    total: 0,
                                    file_name: String::new(),
                                    file_index: None,
                                    file_count: None,
                                    completed: true,
                                    error: None,
                                    uploaded_count: None,
                                    failed_count: None,
                                    upload_id: Some(upload_id),
                                    cancelled: Some(true),
                                },
                            );
                            ApiResponse::error("上传已取消".to_string())
                        }
                        Err(e) => {
                            emit_upload_progress(
                                &progress_tx,
                                UploadProgressPayload {
                                    transferred: 0,
                                    total: 0,
                                    file_name: String::new(),
                                    file_index: None,
                                    file_count: None,
                                    completed: true,
                                    error: Some(format!("上传目录失败: {}", e)),
                                    uploaded_count: None,
                                    failed_count: None,
                                    upload_id: Some(upload_id),
                                    cancelled: None,
                                },
                            );
                            ApiResponse::error(format!("上传目录失败: {}", e))
                        }
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            },
            Err(e) => ApiResponse::error(format!("创建协议失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn download_file(
    connection_id: String,
    remote_path: String,
    local_path: String,
) -> ApiResponse<bool> {
    download_file_with_progress(connection_id, remote_path, local_path, None).await
}

/// 流式/并发 Range 下载文件并向 UI 推送实时字节进度，支持取消与大文件断点续传
pub async fn download_file_with_progress(
    connection_id: String,
    remote_path: String,
    local_path: String,
    progress_tx: Option<Sender<UploadProgressPayload>>,
) -> ApiResponse<bool> {
    let transfer_id = generate_upload_id();
    let cancel_flag = register_upload_cancel_token(&transfer_id);
    let file_name = remote_path
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or("downloaded_file")
        .to_string();

    let result = match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => {
            match cache::get_or_create_operator(&connection_id, &protocol_type, &config) {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    let tx_cb = progress_tx.clone();
                    let name_cb = file_name.clone();
                    let tid_cb = transfer_id.clone();
                    file_manager
                        .download_with_progress_cancellable(
                            &remote_path,
                            std::path::Path::new(&local_path),
                            move |transferred, total| {
                                emit_upload_progress(
                                    &tx_cb,
                                    UploadProgressPayload {
                                        transferred,
                                        total,
                                        file_name: name_cb.clone(),
                                        file_index: None,
                                        file_count: None,
                                        completed: false,
                                        error: None,
                                        uploaded_count: None,
                                        failed_count: None,
                                        upload_id: Some(tid_cb.clone()),
                                        cancelled: None,
                                    },
                                );
                            },
                            Some(cancel_flag),
                        )
                        .await
                }
                Err(e) => Err(Error::new_other(&format!("创建操作符失败: {}", e))),
            }
        }
        Err(e) => Err(Error::new_other(&e)),
    };

    remove_upload_cancel_token(&transfer_id);

    match result {
        Ok(_) => {
            let final_size = std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);
            emit_upload_progress(
                &progress_tx,
                UploadProgressPayload {
                    transferred: final_size,
                    total: final_size,
                    file_name,
                    file_index: None,
                    file_count: None,
                    completed: true,
                    error: None,
                    uploaded_count: None,
                    failed_count: None,
                    upload_id: Some(transfer_id),
                    cancelled: Some(false),
                },
            );
            ApiResponse::success(true)
        }
        Err(e) if e.is_cancelled() => {
            emit_upload_progress(
                &progress_tx,
                UploadProgressPayload {
                    transferred: 0,
                    total: 0,
                    file_name,
                    file_index: None,
                    file_count: None,
                    completed: true,
                    error: None,
                    uploaded_count: None,
                    failed_count: None,
                    upload_id: Some(transfer_id),
                    cancelled: Some(true),
                },
            );
            ApiResponse::error("下载已被用户取消".to_string())
        }
        Err(e) => {
            let msg = format!("下载文件失败: {}", e);
            emit_upload_progress(
                &progress_tx,
                UploadProgressPayload {
                    transferred: 0,
                    total: 0,
                    file_name,
                    file_index: None,
                    file_count: None,
                    completed: true,
                    error: Some(msg.clone()),
                    uploaded_count: None,
                    failed_count: None,
                    upload_id: Some(transfer_id),
                    cancelled: Some(false),
                },
            );
            ApiResponse::error(msg)
        }
    }
}

pub async fn build_download_command(
    connection_id: String,
    remote_path: String,
    target_shell: String,
) -> ApiResponse<String> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match CliShell::from_target(&target_shell) {
            Ok(shell) => match build_download_cli_command(
                "main_cli",
                &protocol_type,
                &config,
                &remote_path,
                &default_download_target(&remote_path),
                shell,
            ) {
                Ok(command) => ApiResponse::success(command),
                Err(e) => ApiResponse::error(format!("生成下载命令失败: {}", e)),
            },
            Err(e) => ApiResponse::error(format!("生成下载命令失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn build_download_curl_command(
    connection_id: String,
    remote_path: String,
) -> ApiResponse<String> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match format_download_curl_command(
            &protocol_type,
            &config,
            &remote_path,
            &default_download_target(&remote_path),
        ) {
            Ok(command) => ApiResponse::success(command),
            Err(e) => ApiResponse::error(format!("生成 curl 命令失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathExistsInfo {
    pub exists: bool,
    pub is_dir: bool,
}

pub async fn check_file_exists(connection_id: String, path: String) -> ApiResponse<PathExistsInfo> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match create_protocol(&protocol_type, &config) {
            Ok(protocol) => match protocol.create_operator() {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    match file_manager.upload_target_exists(&path).await {
                        Ok((exists, is_dir)) => {
                            ApiResponse::success(PathExistsInfo { exists, is_dir })
                        }
                        Err(e) => ApiResponse::error(format!("检查文件是否存在失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            },
            Err(e) => ApiResponse::error(format!("创建协议失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

/// 批量检查同一连接下多个目标路径的存在性（复用单个 Operator 避免重复建立连接）
pub async fn check_files_exist(
    connection_id: String,
    paths: Vec<String>,
) -> ApiResponse<Vec<PathExistsInfo>> {
    let operator = match create_operator_for_connection(&connection_id) {
        Ok(op) => op,
        Err(e) => return ApiResponse::error(e),
    };
    let file_manager = FileManager::new(operator);
    let mut results = Vec::with_capacity(paths.len());
    for path in paths {
        let info = match file_manager.upload_target_exists(&path).await {
            Ok((exists, is_dir)) => PathExistsInfo { exists, is_dir },
            Err(e) => {
                debug!("批量检查目标路径存在性失败 {} (按不存在处理): {}", path, e);
                PathExistsInfo {
                    exists: false,
                    is_dir: false,
                }
            }
        };
        results.push(info);
    }
    ApiResponse::success(results)
}

pub async fn delete_file(connection_id: String, path: String) -> ApiResponse<bool> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match create_protocol(&protocol_type, &config) {
            Ok(protocol) => match protocol.create_operator() {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    match file_manager.delete(&path).await {
                        Ok(_) => {
                            let parent = cache::parent_cache_path(&path);
                            cache::invalidate_directory(&connection_id, &parent);
                            cache::invalidate_directory_subtree(&connection_id, &path);
                            ApiResponse::success(true)
                        }
                        Err(e) => ApiResponse::error(format!("删除文件失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            },
            Err(e) => ApiResponse::error(format!("创建协议失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn create_directory(connection_id: String, path: String) -> ApiResponse<bool> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match create_protocol(&protocol_type, &config) {
            Ok(protocol) => match protocol.create_operator() {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    let dir_path = if path.ends_with('/') {
                        path
                    } else {
                        format!("{}/", path)
                    };
                    match file_manager.create_dir(&dir_path).await {
                        Ok(_) => {
                            let parent = cache::parent_cache_path(&dir_path);
                            cache::invalidate_directory(&connection_id, &parent);
                            ApiResponse::success(true)
                        }
                        Err(e) => ApiResponse::error(format!("创建目录失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            },
            Err(e) => ApiResponse::error(format!("创建协议失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn get_directory_count(connection_id: String, path: String) -> ApiResponse<usize> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match create_protocol(&protocol_type, &config) {
            Ok(protocol) => match protocol.create_operator() {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    match file_manager.list(&path).await {
                        Ok(entries) => ApiResponse::success(entries.len()),
                        Err(e) => ApiResponse::error(format!("获取目录文件数失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            },
            Err(e) => ApiResponse::error(format!("创建协议失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{build_download_cli_command, CliShell};

    #[test]
    fn builds_bash_download_command_with_inline_protocol_config() {
        let mut config = HashMap::new();
        config.insert("host".to_string(), "ftp.example.com".to_string());
        config.insert("port".to_string(), "21".to_string());
        config.insert("username".to_string(), "demo".to_string());
        config.insert("password".to_string(), "secret".to_string());

        let command = build_download_cli_command(
            "main_cli",
            "ftp",
            &config,
            "/packages/app.tar.gz",
            "./app.tar.gz",
            CliShell::Bash,
        )
        .unwrap();

        assert_eq!(
            command,
            r#"main_cli download --type 'ftp' --config '{"host":"ftp.example.com","password":"secret","port":"21","username":"demo"}' '/packages/app.tar.gz' './app.tar.gz'"#
        );
    }

    #[test]
    fn builds_powershell_download_command_with_escaped_quotes() {
        let mut config = HashMap::new();
        config.insert("bucket".to_string(), "team's-bucket".to_string());
        config.insert("region".to_string(), "us-east-1".to_string());
        config.insert("access_key".to_string(), "AKIA123".to_string());
        config.insert("secret_key".to_string(), "secret".to_string());

        let command = build_download_cli_command(
            "main_cli",
            "s3",
            &config,
            "/release packages/app's build.tar.gz",
            "./app's build.tar.gz",
            CliShell::PowerShell,
        )
        .unwrap();

        assert_eq!(
            command,
            "main_cli download --type 's3' --config '{\"access_key\":\"AKIA123\",\"bucket\":\"team''s-bucket\",\"region\":\"us-east-1\",\"secret_key\":\"secret\"}' '/release packages/app''s build.tar.gz' './app''s build.tar.gz'"
        );
    }

    #[test]
    fn builds_ftp_curl_download_command() {
        let mut config = HashMap::new();
        config.insert("host".to_string(), "ftp.example.com".to_string());
        config.insert("port".to_string(), "21".to_string());
        config.insert("username".to_string(), "demo".to_string());
        config.insert("password".to_string(), "secret".to_string());
        config.insert("root_dir".to_string(), "/upload".to_string());

        let command = super::format_download_curl_command(
            "ftp",
            &config,
            "/packages/app.tar.gz",
            "./app.tar.gz",
        )
        .unwrap();

        assert_eq!(
            command,
            r#"curl -L -u 'demo:secret' 'ftp://ftp.example.com:21/upload/packages/app.tar.gz' -o './app.tar.gz'"#
        );
    }

    #[test]
    fn builds_s3_curl_download_command() {
        let mut config = HashMap::new();
        config.insert("bucket".to_string(), "my-bucket".to_string());
        config.insert("region".to_string(), "us-east-1".to_string());
        config.insert("access_key".to_string(), "AKIA123".to_string());
        config.insert("secret_key".to_string(), "secret".to_string());

        let command = super::format_download_curl_command(
            "s3",
            &config,
            "/release packages/app.tar.gz",
            "./app.tar.gz",
        )
        .unwrap();

        assert_eq!(
            command,
            r#"curl -L 'https://my-bucket.s3.us-east-1.amazonaws.com/release%20packages/app.tar.gz' --aws-sigv4 'aws:amz:us-east-1:s3' --user 'AKIA123:secret' -o './app.tar.gz'"#
        );
    }

    #[test]
    fn rejects_fs_curl_download_command() {
        let config = HashMap::new();
        let error =
            super::format_download_curl_command("fs", &config, "/tmp/file.txt", "./file.txt")
                .unwrap_err()
                .to_string();

        assert!(error.contains("本地文件系统连接不支持生成 curl 命令"));
    }

    #[tokio::test]
    async fn local_fs_102_files_size_desc_puts_largest_first_in_list_and_search() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;

        let dir = tempfile::TempDir::new().unwrap();
        for i in 0..101 {
            let p = dir.path().join(format!("item_{i:03}.dat"));
            std::fs::write(p, vec![b'a'; 10 + i]).unwrap();
        }
        // 排在字母序最后、但体积最大的文件
        std::fs::write(dir.path().join("z_item_biggest.dat"), vec![b'z'; 8192]).unwrap();

        let builder = opendal::services::Fs::default().root(dir.path().to_str().unwrap());
        let operator = opendal::Operator::new(builder).unwrap().finish();
        let cid = "test-fs-102-size-sort";
        super::cache::invalidate_connection(cid);

        // 1. 先按默认名称浏览第 0 页（50 项）：验证真实非零大小，且缓存此时未全量 stat
        let (tx1, rx1) = async_channel::unbounded();
        super::stream_directory_page_with_manager(
            super::FileManager::new(operator.clone()),
            cid.to_string(),
            "/".to_string(),
            0,
            50,
            super::FileSortField::Name,
            super::SortDirection::Asc,
            false,
            Arc::new(AtomicBool::new(false)),
            tx1,
        )
        .await;
        let mut final_name_page = Vec::new();
        while let Ok(upd) = rx1.try_recv() {
            if let super::DirectoryStreamUpdate::Snapshot {
                files, complete, ..
            } = upd
            {
                if complete {
                    final_name_page = files;
                }
            }
        }
        assert_eq!(final_name_page.len(), 50);
        assert_eq!(final_name_page[0].name, "item_000.dat");
        assert_eq!(final_name_page[0].size, Some(10));
        assert!(final_name_page[0].modified.is_some());

        // 2. 在缓存尚未全量 stat 的状态下搜索 ".dat" 并按大小降序：最大文件必须排第 1
        let search_resp = super::search_files_sorted_with_manager(
            &super::FileManager::new(operator.clone()),
            cid,
            "/",
            "item_",
            0,
            50,
            super::FileSortField::Size,
            super::SortDirection::Desc,
        )
        .await;
        assert!(search_resp.success);
        let search_data = search_resp.data.unwrap();
        assert_eq!(search_data.total, 102);
        assert_eq!(search_data.files[0].name, "z_item_biggest.dat");
        assert_eq!(search_data.files[0].size, Some(8192));

        // 3. 切到按大小降序浏览目录第 0 页（50 项）：最大文件必须排第 1，且后续 UI 同步快路径可命中
        let (tx2, rx2) = async_channel::unbounded();
        super::stream_directory_page_with_manager(
            super::FileManager::new(operator),
            cid.to_string(),
            "/".to_string(),
            0,
            50,
            super::FileSortField::Size,
            super::SortDirection::Desc,
            false,
            Arc::new(AtomicBool::new(false)),
            tx2,
        )
        .await;
        let mut final_size_page = Vec::new();
        while let Ok(upd) = rx2.try_recv() {
            if let super::DirectoryStreamUpdate::Snapshot {
                files, complete, ..
            } = upd
            {
                if complete {
                    final_size_page = files;
                }
            }
        }
        assert_eq!(final_size_page.len(), 50);
        assert_eq!(final_size_page[0].name, "z_item_biggest.dat");
        assert_eq!(final_size_page[0].size, Some(8192));

        // 4. 索引已构建且元数据完整，UI 同步快路径应可直接命中第 1 页
        let (page1, total1, complete1) = super::try_get_cached_directory_page(
            cid,
            "/",
            1,
            50,
            super::FileSortField::Size,
            super::SortDirection::Desc,
        )
        .expect("enriched + sorted fs directory should hit sync cache fast path");
        assert!(complete1);
        assert_eq!(total1, 102);
        assert_eq!(page1.len(), 50);

        super::cache::invalidate_connection(cid);
    }
}

pub async fn search_files(
    connection_id: String,
    path: String,
    query: String,
    page: usize,
    page_size: usize,
) -> ApiResponse<PaginatedFileList> {
    search_files_sorted(
        connection_id,
        path,
        query,
        page,
        page_size,
        FileSortField::Name,
        SortDirection::Asc,
    )
    .await
}

pub async fn search_files_sorted(
    connection_id: String,
    path: String,
    query: String,
    page: usize,
    page_size: usize,
    sort_field: FileSortField,
    sort_direction: SortDirection,
) -> ApiResponse<PaginatedFileList> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => {
            match cache::get_or_create_operator(&connection_id, &protocol_type, &config) {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    search_files_sorted_with_manager(
                        &file_manager,
                        &connection_id,
                        &path,
                        &query,
                        page,
                        page_size,
                        sort_field,
                        sort_direction,
                    )
                    .await
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            }
        }
        Err(e) => ApiResponse::error(e),
    }
}

#[allow(clippy::too_many_arguments)]
async fn search_files_sorted_with_manager(
    file_manager: &FileManager,
    connection_id: &str,
    path: &str,
    query: &str,
    page: usize,
    page_size: usize,
    sort_field: FileSortField,
    sort_direction: SortDirection,
) -> ApiResponse<PaginatedFileList> {
    let list_has_full_meta = file_manager.list_provides_full_metadata();
    let cached = if let Some(existing) = cache::get_cached_directory(connection_id, path) {
        if existing.complete {
            existing
        } else {
            match file_manager.list(path).await {
                Ok(raw) => {
                    let mut all: Vec<FileInfo> = raw
                        .iter()
                        .map(|entry| file_manager.entry_to_file_info(entry).into())
                        .collect();
                    cache::sort_file_infos(&mut all);
                    cache::put_cached_directory_with_metadata(
                        connection_id,
                        path,
                        Arc::new(all),
                        true,
                        list_has_full_meta,
                    )
                }
                Err(e) => return ApiResponse::error(format!("搜索文件失败: {}", e)),
            }
        }
    } else {
        match file_manager.list(path).await {
            Ok(raw) => {
                let mut all: Vec<FileInfo> = raw
                    .iter()
                    .map(|entry| file_manager.entry_to_file_info(entry).into())
                    .collect();
                cache::sort_file_infos(&mut all);
                cache::put_cached_directory_with_metadata(
                    connection_id,
                    path,
                    Arc::new(all),
                    true,
                    list_has_full_meta,
                )
            }
            Err(e) => return ApiResponse::error(format!("搜索文件失败: {}", e)),
        }
    };

    let (files, total) = if cached.metadata_complete {
        cache::search_sort_and_slice_page_with_lower(
            &cached.entries,
            &cached.name_lower,
            query,
            sort_field,
            sort_direction,
            page,
            page_size,
        )
    } else if sort_field.needs_metadata() {
        // 本地 FS 等元数据未补齐的后端：按大小/时间排序前先补齐全部匹配候选项的元数据，再排序分页
        let matched = cache::search_matching_entries(&cached.entries, &cached.name_lower, query);
        let total = matched.len();
        let mut enriched = enrich_cmd_file_infos(file_manager, matched).await;
        cache::sort_file_infos_by(&mut enriched, sort_field, sort_direction);
        let page_items = cache::slice_page(&enriched, page, page_size);
        (page_items, total)
    } else {
        // 按名称搜索时只补齐当前可见页的元数据
        let (raw_files, total) = cache::search_sort_and_slice_page_with_lower(
            &cached.entries,
            &cached.name_lower,
            query,
            sort_field,
            sort_direction,
            page,
            page_size,
        );
        let files = enrich_cmd_file_infos(file_manager, raw_files).await;
        (files, total)
    };

    ApiResponse::success(PaginatedFileList {
        files,
        total,
        page,
        page_size,
        has_more: (page + 1) * page_size < total,
    })
}

async fn entries_to_file_info(
    file_manager: &FileManager,
    entries: Vec<opendal::Entry>,
    enrich_metadata: bool,
) -> Vec<FileInfo> {
    if enrich_metadata {
        file_manager
            .enrich_entries_metadata(entries)
            .await
            .into_iter()
            .map(Into::into)
            .collect()
    } else {
        entries
            .iter()
            .map(|entry| file_manager.entry_to_file_info(entry).into())
            .collect()
    }
}

/// 读取文件原始字节（限制 5MB，供 GPUI 预览使用）
pub async fn read_file_bytes(connection_id: String, path: String) -> ApiResponse<Vec<u8>> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => match create_protocol(&protocol_type, &config) {
            Ok(protocol) => match protocol.create_operator() {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    match file_manager.get_file_info(&path).await {
                        Ok(Some(info)) => {
                            if let Some(size) = info.size {
                                if size > 5 * 1024 * 1024 {
                                    return ApiResponse::error(
                                        "文件太大，无法预览（限制5MB）".to_string(),
                                    );
                                }
                            }
                        }
                        Ok(None) => return ApiResponse::error("文件不存在".to_string()),
                        Err(e) => return ApiResponse::error(format!("获取文件信息失败: {}", e)),
                    }
                    match file_manager.read_file(&path).await {
                        Ok(content) => ApiResponse::success(content.to_bytes().to_vec()),
                        Err(e) => ApiResponse::error(format!("读取文件失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            },
            Err(e) => ApiResponse::error(format!("创建协议失败: {}", e)),
        },
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn get_file_content(
    connection_id: String,
    path: String,
    r#type: String, // 使用 r#type 因为 type 是 Rust 关键字
) -> ApiResponse<serde_json::Value> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => {
            match create_protocol(&protocol_type, &config) {
                Ok(protocol) => {
                    match protocol.create_operator() {
                        Ok(operator) => {
                            let file_manager = FileManager::new(operator);

                            // 检查文件大小限制（5MB）
                            match file_manager.get_file_info(&path).await {
                                Ok(Some(info)) => {
                                    if let Some(size) = info.size {
                                        if size > 5 * 1024 * 1024 {
                                            return ApiResponse::error(
                                                "文件太大，无法预览（限制5MB）".to_string(),
                                            );
                                        }
                                    }
                                }
                                Ok(None) => {
                                    return ApiResponse::error("文件不存在".to_string());
                                }
                                Err(e) => {
                                    return ApiResponse::error(format!("获取文件信息失败: {}", e));
                                }
                            }

                            match file_manager.read_file(&path).await {
                                Ok(content) => {
                                    let bytes = content.to_bytes().to_vec();

                                    if r#type == "binary" {
                                        // 对于二进制文件，返回字节数组
                                        ApiResponse::success(serde_json::Value::Array(
                                            bytes
                                                .into_iter()
                                                .map(|b| serde_json::Value::Number(b.into()))
                                                .collect(),
                                        ))
                                    } else {
                                        // 对于文本文件，尝试转换为 UTF-8 字符串
                                        match String::from_utf8(bytes) {
                                            Ok(text) => ApiResponse::success(
                                                serde_json::Value::String(text),
                                            ),
                                            Err(_) => {
                                                // 如果不是有效的UTF-8，尝试其他编码或返回错误
                                                ApiResponse::error(
                                                    "文件不是有效的UTF-8格式，请尝试二进制预览"
                                                        .to_string(),
                                                )
                                            }
                                        }
                                    }
                                }
                                Err(e) => ApiResponse::error(format!("读取文件失败: {}", e)),
                            }
                        }
                        Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建协议失败: {}", e)),
            }
        }
        Err(e) => ApiResponse::error(e),
    }
}

pub async fn batch_download_files(
    connection_id: String,
    file_paths: Vec<String>,
    save_path: String,
) -> ApiResponse<BatchDownloadResult> {
    match get_connection_config(&connection_id) {
        Ok((protocol_type, config)) => {
            match cache::get_or_create_operator(&connection_id, &protocol_type, &config) {
                Ok(operator) => {
                    let file_manager = FileManager::new(operator);
                    match file_manager
                        .batch_download_as_zip(&file_paths, &save_path)
                        .await
                    {
                        Ok(summary) => ApiResponse::success(summary),
                        Err(e) => ApiResponse::error(format!("批量下载失败: {}", e)),
                    }
                }
                Err(e) => ApiResponse::error(format!("创建操作符失败: {}", e)),
            }
        }
        Err(e) => ApiResponse::error(e),
    }
}

fn create_operator_for_connection(
    connection_id: &str,
) -> std::result::Result<opendal::Operator, String> {
    let (protocol_type, config) = get_connection_config(connection_id)?;
    let protocol =
        create_protocol(&protocol_type, &config).map_err(|e| format!("创建协议失败: {}", e))?;
    protocol
        .create_operator()
        .map_err(|e| format!("创建操作符失败: {}", e))
}

pub async fn copy_files_between_connections(
    progress_tx: Option<Sender<UploadProgressPayload>>,
    source_connection_id: String,
    source_paths: Vec<String>,
    target_connection_id: String,
    target_base_path: String,
    overwrite: Option<bool>,
) -> ApiResponse<CopyResultSummary> {
    if source_paths.is_empty() {
        return ApiResponse::error("未指定要复制的文件".to_string());
    }

    if source_connection_id == target_connection_id {
        return ApiResponse::error("源连接与目标连接相同，无法跨连接复制".to_string());
    }

    let overwrite = overwrite.unwrap_or(false);

    let src_operator = match create_operator_for_connection(&source_connection_id) {
        Ok(op) => op,
        Err(e) => return ApiResponse::error(format!("创建源连接操作符失败: {}", e)),
    };
    let dst_operator = match create_operator_for_connection(&target_connection_id) {
        Ok(op) => op,
        Err(e) => return ApiResponse::error(format!("创建目标连接操作符失败: {}", e)),
    };

    let src_file_manager = FileManager::new(src_operator.clone());
    let copy_items = match src_file_manager
        .collect_remote_copy_items(&source_paths, &target_base_path)
        .await
    {
        Ok(items) => items,
        Err(e) => return ApiResponse::error(format!("收集复制项失败: {}", e)),
    };

    if copy_items.is_empty() {
        return ApiResponse::error("没有可复制的文件".to_string());
    }

    // 预先创建目标侧所需的父目录（FTP / 文件系统类后端写入嵌套文件时必需）
    ensure_remote_parent_dirs(&dst_operator, copy_items.iter().map(|(_, d)| d.as_str())).await;

    let upload_id = generate_upload_id();
    let cancel_flag = register_upload_cancel_token(&upload_id);
    let file_count = copy_items.len();
    let mut copied_count = 0usize;
    let mut failed_count = 0usize;

    for (index, (src_path, dst_path)) in copy_items.iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            remove_upload_cancel_token(&upload_id);
            if copied_count > 0 {
                cache::invalidate_directory_subtree(&target_connection_id, &target_base_path);
                let parent = cache::parent_cache_path(&target_base_path);
                cache::invalidate_directory(&target_connection_id, &parent);
            }
            emit_upload_progress(
                &progress_tx,
                UploadProgressPayload {
                    transferred: 0,
                    total: 0,
                    file_name: String::new(),
                    file_index: Some(index),
                    file_count: Some(file_count),
                    completed: true,
                    error: None,
                    uploaded_count: Some(copied_count),
                    failed_count: Some(failed_count),
                    upload_id: Some(upload_id.clone()),
                    cancelled: Some(true),
                },
            );
            return ApiResponse::error("复制已取消".to_string());
        }

        let tx_for_progress = progress_tx.clone();
        let upload_id_for_cb = upload_id.clone();
        let file_index = index;
        let result = copy_remote_file_between_operators(
            &src_operator,
            &dst_operator,
            src_path,
            dst_path,
            overwrite,
            move |transferred, total, file_name| {
                emit_upload_progress(
                    &tx_for_progress,
                    UploadProgressPayload {
                        transferred,
                        total,
                        file_name: file_name.to_string(),
                        file_index: Some(file_index),
                        file_count: Some(file_count),
                        completed: false,
                        error: None,
                        uploaded_count: None,
                        failed_count: None,
                        upload_id: Some(upload_id_for_cb.clone()),
                        cancelled: None,
                    },
                );
            },
            Some(cancel_flag.clone()),
        )
        .await;

        match result {
            Ok(()) => {
                copied_count += 1;
            }
            Err(e) if e.is_cancelled() => {
                failed_count += 1;
                remove_upload_cancel_token(&upload_id);
                if copied_count > 0 {
                    cache::invalidate_directory_subtree(&target_connection_id, &target_base_path);
                    let parent = cache::parent_cache_path(&target_base_path);
                    cache::invalidate_directory(&target_connection_id, &parent);
                }
                emit_upload_progress(
                    &progress_tx,
                    UploadProgressPayload {
                        transferred: 0,
                        total: 0,
                        file_name: remote_display_name(src_path),
                        file_index: Some(index),
                        file_count: Some(file_count),
                        completed: true,
                        error: None,
                        uploaded_count: Some(copied_count),
                        failed_count: Some(failed_count),
                        upload_id: Some(upload_id),
                        cancelled: Some(true),
                    },
                );
                return ApiResponse::error("复制已取消".to_string());
            }
            // 单文件失败容错：记录失败后继续处理剩余文件，与目录上传行为一致
            Err(e) => {
                failed_count += 1;
                warn!(
                    "复制文件失败 ({}/{}): {} -> {} : {}",
                    index + 1,
                    file_count,
                    src_path,
                    dst_path,
                    e
                );
                emit_upload_progress(
                    &progress_tx,
                    UploadProgressPayload {
                        transferred: 0,
                        total: 0,
                        file_name: remote_display_name(src_path),
                        file_index: Some(index),
                        file_count: Some(file_count),
                        completed: false,
                        error: Some(e.to_string()),
                        uploaded_count: Some(copied_count),
                        failed_count: Some(failed_count),
                        upload_id: Some(upload_id.clone()),
                        cancelled: None,
                    },
                );
            }
        }
    }

    remove_upload_cancel_token(&upload_id);
    if copied_count > 0 {
        cache::invalidate_directory_subtree(&target_connection_id, &target_base_path);
        let parent = cache::parent_cache_path(&target_base_path);
        cache::invalidate_directory(&target_connection_id, &parent);
    }
    emit_upload_progress(
        &progress_tx,
        UploadProgressPayload {
            transferred: 0,
            total: 0,
            file_name: String::new(),
            file_index: Some(file_count),
            file_count: Some(file_count),
            completed: true,
            error: None,
            uploaded_count: Some(copied_count),
            failed_count: Some(failed_count),
            upload_id: Some(upload_id),
            cancelled: None,
        },
    );
    ApiResponse::success(CopyResultSummary {
        copied: copied_count,
        failed: failed_count,
        total: file_count,
    })
}

/// 跨连接复制结果摘要
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CopyResultSummary {
    pub copied: usize,
    pub failed: usize,
    pub total: usize,
}

/// 为一批目标路径提取并创建所需的父目录。
///
/// 对 S3 等对象存储为幂等无副作用操作；对 FTP / 文件系统类后端则是
/// 写入嵌套文件所必需的前置步骤。创建失败仅记录日志，不阻断主流程。
async fn ensure_remote_parent_dirs<'a, I>(operator: &Operator, paths: I)
where
    I: IntoIterator<Item = &'a str>,
{
    let mut remote_dirs = std::collections::HashSet::new();
    for dst_path in paths {
        if let Some((parent, _)) = dst_path.rsplit_once('/') {
            if !parent.is_empty() && parent != "/" {
                remote_dirs.insert(format!("{}/", parent));
            }
        }
    }
    for remote_dir in remote_dirs {
        let trimmed = remote_dir.trim_start_matches('/');
        if let Err(e) = operator.create_dir(trimmed).await {
            debug!("创建远程目录失败 {} (可忽略): {}", remote_dir, e);
        }
    }
}

fn remote_display_name(path: &str) -> String {
    let p = path.trim_end_matches('/');
    p.rsplit('/').next().unwrap_or(p).to_string()
}
