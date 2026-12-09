use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::BytesMut;
use futures_util::TryStreamExt;
use log::{debug, info, warn};
use opendal::{Entry, Metadata, Operator};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use uuid::Uuid;
use zip::{write::FileOptions, CompressionMethod, ZipWriter};

use crate::core::edit_session::RemoteFingerprint;
use crate::core::error::{Error, Result};

/// 小文件/单流上传分块大小（1 MiB）
const UPLOAD_CHUNK_SIZE: usize = 1024 * 1024;
/// S3 等支持多段并发上传后端的启用阈值与分片参数（8 MiB × 4 并发）
const MULTIPART_UPLOAD_THRESHOLD: u64 = 8 * 1024 * 1024;
const MULTIPART_UPLOAD_CHUNK_SIZE: usize = 8 * 1024 * 1024;
const MULTIPART_UPLOAD_CONCURRENCY: usize = 4;
/// 大文件并发 Range 下载与断点续传参数（≥16 MiB 启用 4 MiB × 4 并发）
const CONCURRENT_DOWNLOAD_THRESHOLD: u64 = 16 * 1024 * 1024;
const CONCURRENT_DOWNLOAD_CHUNK_SIZE: u64 = 4 * 1024 * 1024;
const CONCURRENT_DOWNLOAD_CONCURRENCY: usize = 4;
/// 目录并发上传最大文件并发度（仅对支持并发写的对象存储启用，FTP 保持串行）
const DIRECTORY_UPLOAD_CONCURRENCY: usize = 3;
/// 进度回调最小上报间隔，防止高速传输时每 16KB 刷屏 UI 线程
const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(80);

/// 本地文件系统的 list 操作不包含大小和修改时间，需要额外 stat。
/// 限制并发数，避免大目录瞬间产生过多文件系统访问。
const METADATA_STAT_CONCURRENCY: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EditCommitStrategy {
    ConditionalEtag,
    ConditionalCreate,
    Rename,
    DirectWrite,
}

fn select_edit_commit_strategy(
    supports_if_match: bool,
    has_expected_etag: bool,
    supports_if_not_exists: bool,
    require_absent: bool,
    supports_rename: bool,
) -> EditCommitStrategy {
    if supports_if_match && has_expected_etag {
        EditCommitStrategy::ConditionalEtag
    } else if supports_if_not_exists && require_absent {
        EditCommitStrategy::ConditionalCreate
    } else if supports_rename {
        EditCommitStrategy::Rename
    } else {
        EditCommitStrategy::DirectWrite
    }
}

/// 检查取消标志是否已被置位；flag 为 None 时视为不可取消
fn is_cancelled(flag: &Option<Arc<AtomicBool>>) -> bool {
    match flag {
        Some(f) => f.load(Ordering::Relaxed),
        None => false,
    }
}

/// 目录上传结果：汇总成功/失败文件数，便于上层区分"全部成功"与"部分成功"
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct DirectoryUploadResult {
    /// 成功上传的文件数
    pub uploaded: usize,
    /// 上传失败的文件数
    pub failed: usize,
    /// 目录中的文件总数
    pub total: usize,
}

impl DirectoryUploadResult {
    /// 是否全部上传成功
    pub fn is_full_success(&self) -> bool {
        self.failed == 0
    }
}

/// 批量 ZIP 下载结果：明确区分全部成功、部分成功与全部失败
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchDownloadResult {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub failed_paths: Vec<String>,
}

impl BatchDownloadResult {
    pub fn is_full_success(&self) -> bool {
        self.failed == 0 && self.succeeded > 0
    }
}

/// 文件信息结构体
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInfo {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<String>,
}

/// 文件管理器结构体，提供高级文件操作接口
pub struct FileManager {
    operator: Operator,
}

impl FileManager {
    /// 创建新的文件管理器
    pub fn new(operator: Operator) -> Self {
        Self { operator }
    }

    pub async fn remote_fingerprint(&self, path: &str) -> Result<RemoteFingerprint> {
        let metadata = self.operator.stat(&normalize_path(path)).await?;
        Ok(RemoteFingerprint {
            etag: metadata.etag().map(str::to_string),
            version: metadata.version().map(str::to_string),
            modified: metadata.last_modified().map(|value| value.to_rfc3339()),
            size: metadata.content_length(),
        })
    }

    pub async fn remote_digest(&self, path: &str) -> Result<Vec<u8>> {
        let path = normalize_path(path);
        let metadata = self.operator.stat(&path).await?;
        let total_size = metadata.content_length();
        let reader = self.operator.reader(&path).await?;
        let mut offset = 0u64;
        let mut hasher = Sha256::new();
        while offset < total_size {
            let end = std::cmp::min(offset + UPLOAD_CHUNK_SIZE as u64, total_size);
            let buffer = reader.read(offset..end).await?;
            if buffer.is_empty() {
                return Err(Error::new_config("读取远端文件摘要时内容提前结束"));
            }
            hasher.update(buffer.to_bytes());
            offset = end;
        }
        Ok(hasher.finalize().to_vec())
    }

    pub fn supports_safe_edit_commit(
        &self,
        expected: &RemoteFingerprint,
        require_absent: bool,
    ) -> bool {
        let capability = self.operator.info().full_capability();
        (expected.etag.is_some() && capability.write_with_if_match)
            || (require_absent && capability.write_with_if_not_exists)
    }

    pub fn supports_safe_create(&self) -> bool {
        self.operator
            .info()
            .full_capability()
            .write_with_if_not_exists
    }

    /// 当前后端的 `list` 操作是否直接提供文件大小与修改时间
    pub fn list_provides_full_metadata(&self) -> bool {
        let cap = self.operator.info().native_capability();
        cap.list_has_content_length && cap.list_has_last_modified
    }

    /// 按当前后端能力将 `opendal::Entry` 转换为 `FileInfo`（未知的大小或修改时间保持为 `None`）
    pub fn entry_to_file_info(&self, entry: &Entry) -> FileInfo {
        let cap = self.operator.info().native_capability();
        file_info_from_list_entry(
            entry,
            cap.list_has_content_length,
            cap.list_has_last_modified,
        )
    }

    /// 列出给定路径下的文件和目录
    pub async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        debug!("列出路径内容: {}", path);

        let path = normalize_dir_prefix(path);

        // 获取目录列表，过滤 S3 等存储返回的当前目录 folder marker
        let result = self.operator.list(&path).await?;
        let filtered = filter_self_referential_entries(&path, result);

        info!("已列出 {} 个文件/目录", filtered.len());
        Ok(filtered)
    }

    /// 流式列出目录：使用 OpenDAL `lister_with(...).limit(1000)` 分批拉取并回调进度。
    ///
    /// - 首次达到 `first_emit_count` 时立即触发一次回调，使首屏无需等待全量扫描结束；
    /// - 后续每隔 2,000 条或 350ms 推送一次增量快照；
    /// - 支持 `cancel` 取消令牌与回调返回 `false` 提前中断，避免切目录后继续消耗远端带宽。
    pub async fn list_stream_batches<F>(
        &self,
        path: &str,
        first_emit_count: usize,
        cancel: Option<Arc<AtomicBool>>,
        mut on_batch: F,
    ) -> Result<Vec<FileInfo>>
    where
        F: FnMut(&[FileInfo], bool) -> bool,
    {
        let started_at = std::time::Instant::now();
        let prefix = normalize_dir_prefix(path);
        let first_emit_threshold = first_emit_count.max(1);
        let native_cap = self.operator.info().native_capability();
        let list_has_size = native_cap.list_has_content_length;
        let list_has_modified = native_cap.list_has_last_modified;

        let mut lister = self.operator.lister_with(&prefix).limit(1000).await?;
        let mut accumulated: Vec<FileInfo> = Vec::new();
        let mut emitted_first = false;
        let mut first_emit_ms: Option<u128> = None;
        let mut last_emit_count: usize = 0;
        let mut last_emit_at = started_at;

        while let Some(entry) = lister.try_next().await? {
            if is_cancelled(&cancel) {
                debug!(
                    "流式列目录已取消: {} (已读取 {} 项, 耗时 {}ms)",
                    prefix,
                    accumulated.len(),
                    started_at.elapsed().as_millis()
                );
                return Err(Error::new_cancelled("目录列表加载已取消"));
            }

            if is_self_referential_dir_entry(&prefix, &entry) {
                continue;
            }

            accumulated.push(file_info_from_list_entry(
                &entry,
                list_has_size,
                list_has_modified,
            ));

            let count = accumulated.len();
            let should_emit_first = !emitted_first && count >= first_emit_threshold;
            let should_emit_progress = emitted_first
                && (count.saturating_sub(last_emit_count) >= 2000
                    || last_emit_at.elapsed() >= std::time::Duration::from_millis(350));

            if should_emit_first || should_emit_progress {
                if !emitted_first {
                    emitted_first = true;
                    first_emit_ms = Some(started_at.elapsed().as_millis());
                }
                last_emit_count = count;
                last_emit_at = std::time::Instant::now();
                if !on_batch(&accumulated, false) {
                    return Err(Error::new_cancelled("目录列表监听端已关闭"));
                }
            }
        }

        let total_ms = started_at.elapsed().as_millis();
        info!(
            "流式列出目录完成: {} 共 {} 项 (首屏 {}ms, 总耗时 {}ms)",
            if prefix.is_empty() { "/" } else { &prefix },
            accumulated.len(),
            first_emit_ms.unwrap_or(total_ms),
            total_ms
        );

        let _ = on_batch(&accumulated, true);
        Ok(accumulated)
    }

    /// 按需为 `FileInfo` 补齐大小与修改时间（主要用于本地 `fs` 后端）。
    pub async fn enrich_file_infos_metadata(&self, mut items: Vec<FileInfo>) -> Vec<FileInfo> {
        let mut pending: Vec<(usize, String)> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.modified.is_none() || (!item.is_dir && item.size.is_none()))
            .map(|(idx, item)| (idx, item.path.clone()))
            .collect();

        if pending.is_empty() {
            return items;
        }

        let mut iter = pending.drain(..);
        let mut tasks: JoinSet<(usize, Option<Metadata>)> = JoinSet::new();

        for _ in 0..METADATA_STAT_CONCURRENCY {
            let Some((index, path)) = iter.next() else {
                break;
            };
            let op = self.operator.clone();
            tasks.spawn(async move {
                match op.stat(&path).await {
                    Ok(meta) => (index, Some(meta)),
                    Err(err) => {
                        warn!("无法补齐列表条目 {} 的元数据: {}", path, err);
                        (index, None)
                    }
                }
            });
        }

        while let Some(task_result) = tasks.join_next().await {
            if let Ok((index, Some(meta))) = task_result {
                if let Some(item) = items.get_mut(index) {
                    item.is_dir = meta.is_dir();
                    item.size = meta.is_file().then(|| meta.content_length());
                    item.modified = meta.last_modified().map(|dt| dt.to_rfc3339());
                }
            }
            if let Some((index, path)) = iter.next() {
                let op = self.operator.clone();
                tasks.spawn(async move {
                    match op.stat(&path).await {
                        Ok(meta) => (index, Some(meta)),
                        Err(err) => {
                            warn!("无法补齐列表条目 {} 的元数据: {}", path, err);
                            (index, None)
                        }
                    }
                });
            }
        }

        items
    }

    /// 通过 stat 补齐列表条目的大小和修改时间。
    ///
    /// OpenDAL 的 FS 后端在 list 时只提供基础条目类型；Windows、macOS 和
    /// Linux 都需要通过 stat 获取完整元数据。单个条目 stat 失败时保留 list
    /// 返回的基础信息，避免文件被并发删除或权限变化导致整个目录加载失败。
    pub async fn enrich_entries_metadata(&self, entries: Vec<Entry>) -> Vec<FileInfo> {
        let cap = self.operator.info().native_capability();
        let list_has_size = cap.list_has_content_length;
        let list_has_modified = cap.list_has_last_modified;
        let mut results: Vec<FileInfo> = entries
            .iter()
            .map(|entry| file_info_from_list_entry(entry, list_has_size, list_has_modified))
            .collect();
        let mut pending = entries.into_iter().enumerate();
        let mut tasks = JoinSet::new();

        for _ in 0..METADATA_STAT_CONCURRENCY {
            let Some((index, entry)) = pending.next() else {
                break;
            };
            spawn_metadata_stat(&mut tasks, self.operator.clone(), index, entry);
        }

        while let Some(task_result) = tasks.join_next().await {
            match task_result {
                Ok((index, Some(file_info))) => results[index] = file_info,
                Ok((_index, None)) => {}
                Err(error) => warn!("获取列表条目元数据的任务失败: {}", error),
            }

            if let Some((index, entry)) = pending.next() {
                spawn_metadata_stat(&mut tasks, self.operator.clone(), index, entry);
            }
        }

        results
    }

    /// 分页列出给定路径下的文件和目录
    pub async fn list_paginated(
        &self,
        path: &str,
        page: usize,
        page_size: usize,
    ) -> Result<(Vec<Entry>, usize)> {
        debug!(
            "分页列出路径内容: {} (页码: {}, 每页: {})",
            path, page, page_size
        );

        let path = normalize_dir_prefix(path);

        // 获取完整目录列表，过滤自引用的 folder marker
        let mut all_entries =
            filter_self_referential_entries(&path, self.operator.list(&path).await?);

        // 按名称排序，目录在前
        all_entries.sort_by(
            |a, b| match (a.metadata().is_dir(), b.metadata().is_dir()) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.name().cmp(b.name()),
            },
        );

        let total_count = all_entries.len();
        let start_idx = page * page_size;
        let end_idx = std::cmp::min(start_idx + page_size, total_count);

        let paginated_entries = if start_idx < total_count {
            all_entries[start_idx..end_idx].to_vec()
        } else {
            Vec::new()
        };

        info!(
            "已列出 {}/{} 个文件/目录 (页码: {})",
            paginated_entries.len(),
            total_count,
            page
        );
        Ok((paginated_entries, total_count))
    }

    /// 上传文件
    pub async fn upload(&self, local_path: &Path, remote_path: &str) -> Result<()> {
        self.upload_with_progress(local_path, remote_path, |_, _, _| {}, None)
            .await
    }

    /// Upload to a sibling temporary object, then replace the destination.
    /// If the final rename fails after the old destination was moved aside,
    /// the previous destination is restored before returning the error.
    pub async fn replace_from_local(
        &self,
        local_path: &Path,
        remote_path: &str,
        session_id: &str,
    ) -> Result<()> {
        self.replace_from_local_if_unchanged(local_path, remote_path, session_id, None, None, false)
            .await?
            .then_some(())
            .ok_or_else(|| Error::new_config("远端文件版本冲突"))
    }

    /// Commits edited content with the strongest primitive exposed by the backend.
    /// `Ok(false)` means the caller must resolve a version/path conflict.
    pub async fn replace_from_local_if_unchanged(
        &self,
        local_path: &Path,
        remote_path: &str,
        session_id: &str,
        expected: Option<&RemoteFingerprint>,
        expected_digest: Option<&[u8]>,
        require_absent: bool,
    ) -> Result<bool> {
        let remote_path = normalize_path(remote_path);
        let (parent, file_name) = remote_path
            .rsplit_once('/')
            .unwrap_or(("", remote_path.as_str()));
        if file_name.is_empty() {
            return Err(Error::new_config("远端编辑目标必须是文件"));
        }
        let destination_exists = self.operator.exists(&remote_path).await?;
        let version_matches = if let Some(expected) = expected {
            if !destination_exists {
                false
            } else if expected.has_strong_identity() {
                expected.matches(&self.remote_fingerprint(&remote_path).await?)
            } else if let Some(expected_digest) = expected_digest {
                self.remote_digest(&remote_path).await? == expected_digest
            } else {
                expected.matches(&self.remote_fingerprint(&remote_path).await?)
            }
        } else {
            true
        };
        if (require_absent && destination_exists) || !version_matches {
            return Ok(false);
        }

        let capability = self.operator.info().full_capability();
        let expected_etag = expected.and_then(|fingerprint| fingerprint.etag.as_deref());
        match select_edit_commit_strategy(
            capability.write_with_if_match,
            expected_etag.is_some(),
            capability.write_with_if_not_exists,
            require_absent,
            capability.rename,
        ) {
            EditCommitStrategy::ConditionalEtag => {
                return self
                    .upload_with_condition(local_path, &remote_path, expected_etag, false)
                    .await;
            }
            EditCommitStrategy::ConditionalCreate => {
                return self
                    .upload_with_condition(local_path, &remote_path, None, true)
                    .await;
            }
            EditCommitStrategy::DirectWrite => {
                // S3 publishes a completed object atomically; OpenDAL's FTP writer
                // uploads to its own temporary path and renames it on close.
                self.upload(local_path, &remote_path).await?;
                return Ok(true);
            }
            EditCommitStrategy::Rename => {}
        }

        let safe_session: String = session_id
            .chars()
            .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
            .collect();
        let prefix = if parent.is_empty() {
            String::new()
        } else {
            format!("{}/", parent)
        };
        let temporary_path = format!("{}.{}.mpfm-{}.tmp", prefix, file_name, safe_session);
        let backup_path = format!("{}.{}.mpfm-{}.bak", prefix, file_name, safe_session);

        let _ = self.operator.delete(&temporary_path).await;
        let _ = self.operator.delete(&backup_path).await;
        if let Err(error) = self.upload(local_path, &temporary_path).await {
            let _ = self.operator.delete(&temporary_path).await;
            return Err(error);
        }

        let destination_exists = self.operator.exists(&remote_path).await?;
        let version_matches = if let Some(expected) = expected {
            if expected.has_strong_identity() {
                expected.matches(&self.remote_fingerprint(&remote_path).await?)
            } else if let Some(expected_digest) = expected_digest {
                self.remote_digest(&remote_path).await? == expected_digest
            } else {
                true
            }
        } else {
            true
        };
        if (require_absent && destination_exists) || !version_matches {
            let _ = self.operator.delete(&temporary_path).await;
            return Ok(false);
        }
        if destination_exists {
            if let Err(error) = self.operator.rename(&remote_path, &backup_path).await {
                let _ = self.operator.delete(&temporary_path).await;
                return Err(error.into());
            }
        }

        if let Err(error) = self.operator.rename(&temporary_path, &remote_path).await {
            if destination_exists {
                if let Err(rollback_error) = self.operator.rename(&backup_path, &remote_path).await
                {
                    let _ = self.operator.delete(&temporary_path).await;
                    return Err(Error::new_protocol(&format!(
                        "提交编辑结果失败，且恢复原文件失败；原文件可能仍保存在 {}：提交错误: {}；恢复错误: {}",
                        backup_path, error, rollback_error
                    )));
                }
            }
            let _ = self.operator.delete(&temporary_path).await;
            return Err(error.into());
        }

        if destination_exists {
            if let Err(error) = self.operator.delete(&backup_path).await {
                warn!(
                    "编辑提交成功，但旧版本备份清理失败 {}: {}",
                    backup_path, error
                );
            }
        }
        Ok(true)
    }

    async fn upload_with_condition(
        &self,
        local_path: &Path,
        remote_path: &str,
        etag: Option<&str>,
        if_not_exists: bool,
    ) -> Result<bool> {
        let mut builder = self.operator.writer_with(remote_path);
        if let Some(etag) = etag {
            builder = builder.if_match(etag);
        }
        if if_not_exists {
            builder = builder.if_not_exists(true);
        }
        let mut writer = match builder.await {
            Ok(writer) => writer,
            Err(error)
                if matches!(
                    error.kind(),
                    opendal::ErrorKind::ConditionNotMatch | opendal::ErrorKind::AlreadyExists
                ) =>
            {
                return Ok(false)
            }
            Err(error) => return Err(error.into()),
        };
        let upload_result: std::result::Result<(), opendal::Error> = async {
            let mut file = File::open(local_path).map_err(|error| {
                opendal::Error::new(opendal::ErrorKind::Unexpected, "open local edit file")
                    .set_source(error)
            })?;
            let mut buffer = vec![0u8; UPLOAD_CHUNK_SIZE];
            loop {
                let read = file.read(&mut buffer).map_err(|error| {
                    opendal::Error::new(opendal::ErrorKind::Unexpected, "read local edit file")
                        .set_source(error)
                })?;
                if read == 0 {
                    break;
                }
                writer.write(buffer[..read].to_vec()).await?;
            }
            writer.close().await?;
            Ok(())
        }
        .await;
        match upload_result {
            Ok(()) => Ok(true),
            Err(error)
                if matches!(
                    error.kind(),
                    opendal::ErrorKind::ConditionNotMatch | opendal::ErrorKind::AlreadyExists
                ) =>
            {
                let _ = writer.abort().await;
                Ok(false)
            }
            Err(error) => {
                let _ = writer.abort().await;
                Err(error.into())
            }
        }
    }

    /// 分块上传文件，并通过回调上报进度（transferred, total, file_name）。
    ///
    /// `cancel_flag` 不为 None 时，每写入一个分块前会检查该标志，
    /// 若已被置位则中止上传（abort writer）并返回取消错误。
    pub async fn upload_with_progress<F>(
        &self,
        local_path: &Path,
        remote_path: &str,
        mut progress_callback: F,
        cancel_flag: Option<Arc<AtomicBool>>,
    ) -> Result<()>
    where
        F: FnMut(u64, u64, &str) + Send,
    {
        debug!("上传文件: {} -> {}", local_path.display(), remote_path);

        if !local_path.exists() {
            return Err(Error::new_not_found(&format!(
                "本地文件不存在: {}",
                local_path.display()
            )));
        }

        let remote_path = normalize_path(remote_path);
        let total_size = std::fs::metadata(local_path)?.len();
        let file_name = local_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "uploaded_file".to_string());

        progress_callback(0, total_size, &file_name);

        let supports_multi = self.operator.info().full_capability().write_can_multi;
        let use_multipart = supports_multi && total_size >= MULTIPART_UPLOAD_THRESHOLD;
        let chunk_size = if use_multipart {
            MULTIPART_UPLOAD_CHUNK_SIZE
        } else {
            UPLOAD_CHUNK_SIZE
        };

        let mut writer = if use_multipart {
            self.operator
                .writer_with(&remote_path)
                .chunk(MULTIPART_UPLOAD_CHUNK_SIZE)
                .concurrent(MULTIPART_UPLOAD_CONCURRENCY)
                .await?
        } else {
            self.operator.writer(&remote_path).await?
        };

        // 使用 tokio::fs::File 异步读取避免阻塞异步执行器，并按 80ms 节流上报进度
        let upload_result: Result<()> = async {
            let mut file = tokio::fs::File::open(local_path).await?;
            let mut transferred = 0u64;
            let mut last_emit = Instant::now();

            loop {
                if is_cancelled(&cancel_flag) {
                    return Err(Error::new_cancelled("上传已被用户取消"));
                }
                let mut buf = BytesMut::with_capacity(chunk_size);
                while buf.len() < chunk_size {
                    let n = file.read_buf(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                }
                if buf.is_empty() {
                    break;
                }
                let n = buf.len() as u64;
                writer.write(buf.freeze()).await?;
                transferred += n;
                if transferred >= total_size || last_emit.elapsed() >= PROGRESS_THROTTLE_INTERVAL {
                    progress_callback(transferred, total_size, &file_name);
                    last_emit = Instant::now();
                }
            }
            Ok(())
        }
        .await;

        match upload_result {
            Ok(()) => {
                writer.close().await?;
                progress_callback(total_size, total_size, &file_name);
                info!(
                    "文件上传成功: {} -> {} ({} bytes, multipart={})",
                    local_path.display(),
                    remote_path,
                    total_size,
                    use_multipart
                );
                Ok(())
            }
            Err(e) => {
                let _ = writer.abort().await;
                Err(e)
            }
        }
    }

    /// 上传整个目录（递归上传文件夹内的所有文件，保持目录结构）
    pub async fn upload_directory(
        &self,
        local_dir_path: &Path,
        remote_base_path: &str,
    ) -> Result<DirectoryUploadResult> {
        self.upload_directory_with_progress(
            local_dir_path,
            remote_base_path,
            |_, _, _, _, _, _| {},
            None,
        )
        .await
    }

    /// 上传整个目录，并通过回调上报进度
    /// 回调参数：(file_index, file_count, transferred, file_total, file_name, error)
    /// - 进行中：error 为 None
    /// - 单文件失败：error 为 Some(错误信息)，目录上传继续处理后续文件
    /// - 用户取消：立即停止上传剩余文件，返回取消错误
    pub async fn upload_directory_with_progress<F>(
        &self,
        local_dir_path: &Path,
        remote_base_path: &str,
        mut progress_callback: F,
        cancel_flag: Option<Arc<AtomicBool>>,
    ) -> Result<DirectoryUploadResult>
    where
        F: FnMut(usize, usize, u64, u64, &str, Option<&str>) + Send,
    {
        debug!(
            "上传目录: {} -> {}",
            local_dir_path.display(),
            remote_base_path
        );

        if !local_dir_path.exists() {
            return Err(Error::new_not_found(&format!(
                "本地目录不存在: {}",
                local_dir_path.display()
            )));
        }

        if !local_dir_path.is_dir() {
            return Err(Error::new_config(&format!(
                "路径不是目录: {}",
                local_dir_path.display()
            )));
        }

        let upload_items = collect_directory_upload_items(local_dir_path, remote_base_path)?;
        let file_count = upload_items.len();
        let mut uploaded_count = 0;
        let mut failed_count = 0;

        // 预先创建远程目录
        let mut remote_dirs = std::collections::HashSet::new();
        for (_, remote_path) in &upload_items {
            if let Some(parent) = remote_path.rsplit_once('/') {
                if !parent.0.is_empty() {
                    remote_dirs.insert(format!("{}/", parent.0));
                }
            }
        }
        for remote_dir in remote_dirs {
            if let Err(e) = self.create_dir(&remote_dir).await {
                debug!("创建远程目录失败 {}: {}", remote_dir, e);
            }
        }

        let file_concurrency =
            if self.operator.info().full_capability().write_can_multi && file_count > 1 {
                DIRECTORY_UPLOAD_CONCURRENCY
            } else {
                1
            };

        if file_concurrency == 1 {
            for (file_index, (path, remote_path)) in upload_items.into_iter().enumerate() {
                if is_cancelled(&cancel_flag) {
                    info!(
                        "目录上传已被用户取消: {} (已成功 {}/{})",
                        local_dir_path.display(),
                        uploaded_count,
                        file_count
                    );
                    return Err(Error::new_cancelled("上传已被用户取消"));
                }

                let file_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| remote_path.clone());

                match self
                    .upload_with_progress(
                        &path,
                        &remote_path,
                        |transferred, total, _| {
                            progress_callback(
                                file_index + 1,
                                file_count,
                                transferred,
                                total,
                                &file_name,
                                None,
                            );
                        },
                        cancel_flag.clone(),
                    )
                    .await
                {
                    Ok(_) => {
                        uploaded_count += 1;
                        info!(
                            "文件上传成功 ({}/{}): {} -> {}",
                            uploaded_count,
                            file_count,
                            path.display(),
                            remote_path
                        );
                    }
                    Err(e) if e.is_cancelled() => {
                        info!(
                            "目录上传已被用户取消: {} (已成功 {}/{})",
                            local_dir_path.display(),
                            uploaded_count,
                            file_count
                        );
                        return Err(e);
                    }
                    Err(e) => {
                        failed_count += 1;
                        let err_msg = e.to_string();
                        warn!(
                            "上传文件失败 ({}/{}): {} -> {}",
                            file_index + 1,
                            file_count,
                            path.display(),
                            err_msg
                        );
                        progress_callback(
                            file_index + 1,
                            file_count,
                            0,
                            0,
                            &file_name,
                            Some(&err_msg),
                        );
                    }
                }
            }
        } else {
            // S3/对象存储目录上传：启用有界文件级并发（3 路并发），通过 mpsc 通道向非 'static 回调转发进度
            let sem = Arc::new(Semaphore::new(file_concurrency));
            let completed_files = Arc::new(AtomicU64::new(0));
            let (ev_tx, mut ev_rx) =
                tokio::sync::mpsc::unbounded_channel::<(usize, u64, u64, String, Option<String>)>();
            let mut join_set: JoinSet<std::result::Result<(), (usize, String, Error)>> =
                JoinSet::new();

            for (file_index, (path, remote_path)) in upload_items.into_iter().enumerate() {
                let fm = FileManager::new(self.operator.clone());
                let sem_c = sem.clone();
                let done_c = completed_files.clone();
                let cancel_c = cancel_flag.clone();
                let tx_c = ev_tx.clone();
                let file_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| remote_path.clone());

                join_set.spawn(async move {
                    let _permit = sem_c.acquire().await.map_err(|_| {
                        (
                            file_index,
                            file_name.clone(),
                            Error::new_io("upload semaphore closed"),
                        )
                    })?;
                    if is_cancelled(&cancel_c) {
                        return Err((
                            file_index,
                            file_name,
                            Error::new_cancelled("上传已被用户取消"),
                        ));
                    }
                    let name_inner = file_name.clone();
                    let done_inner = done_c.clone();
                    let tx_inner = tx_c.clone();
                    let res = fm
                        .upload_with_progress(
                            &path,
                            &remote_path,
                            move |transferred, total, _| {
                                let idx = (done_inner.load(Ordering::Relaxed) as usize + 1)
                                    .min(file_count);
                                let _ = tx_inner.send((
                                    idx,
                                    transferred,
                                    total,
                                    name_inner.clone(),
                                    None,
                                ));
                            },
                            cancel_c,
                        )
                        .await;
                    match res {
                        Ok(()) => {
                            done_c.fetch_add(1, Ordering::Relaxed);
                            Ok(())
                        }
                        Err(e) => Err((file_index, file_name, e)),
                    }
                });
            }
            drop(ev_tx);

            let mut cancelled_err: Option<Error> = None;
            loop {
                tokio::select! {
                    Some((idx, transferred, total, name, err_opt)) = ev_rx.recv() => {
                        progress_callback(idx, file_count, transferred, total, &name, err_opt.as_deref());
                    }
                    joined = join_set.join_next() => {
                        match joined {
                            Some(Ok(Ok(()))) => uploaded_count += 1,
                            Some(Ok(Err((_, _, e)))) if e.is_cancelled() => {
                                cancelled_err = Some(e);
                                join_set.abort_all();
                                break;
                            }
                            Some(Ok(Err((idx, name, e)))) => {
                                failed_count += 1;
                                let err_msg = e.to_string();
                                warn!(
                                    "并发上传文件失败 ({}/{}): {} -> {}",
                                    idx + 1,
                                    file_count,
                                    name,
                                    err_msg
                                );
                                progress_callback(idx + 1, file_count, 0, 0, &name, Some(&err_msg));
                            }
                            Some(Err(join_err)) if !join_err.is_cancelled() => {
                                failed_count += 1;
                            }
                            Some(Err(_)) => {}
                            None => break,
                        }
                    }
                }
            }
            while let Ok((idx, transferred, total, name, err_opt)) = ev_rx.try_recv() {
                progress_callback(
                    idx,
                    file_count,
                    transferred,
                    total,
                    &name,
                    err_opt.as_deref(),
                );
            }
            if let Some(err) = cancelled_err {
                return Err(err);
            }
        }

        let result = DirectoryUploadResult {
            uploaded: uploaded_count,
            failed: failed_count,
            total: file_count,
        };
        info!(
            "目录上传完成: {} (成功 {}/{})",
            local_dir_path.display(),
            result.uploaded,
            result.total
        );
        Ok(result)
    }

    /// 检查远程路径是否存在，返回 (是否存在, 是否为目录)
    pub async fn path_exists(&self, path: &str) -> Result<(bool, bool)> {
        let path = normalize_path(path);
        match self.operator.stat(&path).await {
            Ok(metadata) => Ok((true, metadata.is_dir())),
            Err(error) if error.kind() == opendal::ErrorKind::NotFound => Ok((false, false)),
            Err(error) => Err(error.into()),
        }
    }

    /// 检查文件上传目标，同时识别 S3 中同名的显式或虚拟目录。
    pub async fn upload_target_exists(&self, path: &str) -> Result<(bool, bool)> {
        let result = self.path_exists(path).await?;
        if result.0 {
            return Ok(result);
        }

        let path = normalize_path(path);
        if path.is_empty()
            || path.ends_with('/')
            || self.operator.info().scheme() != opendal::Scheme::S3
        {
            return Ok((false, false));
        }

        // S3 目录可能只有 `name/child` 前缀而没有 `name/` marker，只读取首个匹配项。
        let directory_path = format!("{}/", path);
        let mut entries = self
            .operator
            .lister_with(&directory_path)
            .recursive(true)
            .limit(1)
            .await?;
        if entries.try_next().await?.is_some() {
            return Ok((true, true));
        }

        Ok((false, false))
    }

    /// 下载文件（复用流式写盘实现，大文件保持低内存占用）
    pub async fn download(&self, remote_path: &str, local_path: &Path) -> Result<()> {
        self.download_with_progress(remote_path, local_path, |_, _| {})
            .await
    }

    /// 流式下载文件并逐块上报进度，写完临时文件后原子替换目标路径
    pub async fn download_with_progress<F>(
        &self,
        remote_path: &str,
        local_path: &Path,
        progress_callback: F,
    ) -> Result<()>
    where
        F: FnMut(u64, u64) + Send + Sync,
    {
        self.download_with_progress_cancellable(remote_path, local_path, progress_callback, None)
            .await
    }

    /// 流式/并发 Range 下载文件，支持取消与大文件断点续传：
    /// - 大文件（≥16 MiB）自动启用 4 路并发 4 MiB Range 分片写入预分配 `.mpfm-dl.part`，
    ///   并同步记录 `.mpfm-dl.meta`（ETag + 已完成分片），断网或取消后再次下载自动续传。
    /// - 小文件走单流顺序下载 + 80ms 进度回调节流。
    pub async fn download_with_progress_cancellable<F>(
        &self,
        remote_path: &str,
        local_path: &Path,
        progress_callback: F,
        cancel_flag: Option<Arc<AtomicBool>>,
    ) -> Result<()>
    where
        F: FnMut(u64, u64) + Send + Sync,
    {
        self.download_with_options(
            remote_path,
            local_path,
            progress_callback,
            cancel_flag,
            CONCURRENT_DOWNLOAD_THRESHOLD,
            CONCURRENT_DOWNLOAD_CHUNK_SIZE,
            CONCURRENT_DOWNLOAD_CONCURRENCY,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_with_options<F>(
        &self,
        remote_path: &str,
        local_path: &Path,
        mut progress_callback: F,
        cancel_flag: Option<Arc<AtomicBool>>,
        concurrent_threshold: u64,
        chunk_size: u64,
        concurrency: usize,
    ) -> Result<()>
    where
        F: FnMut(u64, u64) + Send + Sync,
    {
        debug!("流式下载文件: {} -> {}", remote_path, local_path.display());

        let remote_path = normalize_path(remote_path);

        let metadata = match self.operator.stat(&remote_path).await {
            Ok(meta) => meta,
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => {
                return Err(Error::new_not_found(&format!(
                    "远程文件不存在: {}",
                    remote_path
                )));
            }
            Err(e) => return Err(e.into()),
        };
        if metadata.is_dir() {
            return Err(Error::new_config(&format!(
                "远程路径是目录，无法直接下载为单文件: {}",
                remote_path
            )));
        }
        let total_size = metadata.content_length();
        let remote_etag = metadata.etag().map(str::to_string);

        if let Some(parent) = local_path.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }

        // 大文件启用并发 Range 分片 + 断点续传
        let supports_concurrent_range = self.operator.info().full_capability().read
            && total_size >= concurrent_threshold
            && chunk_size > 0
            && concurrency > 1;
        if supports_concurrent_range {
            return self
                .download_concurrent_resumable(
                    &remote_path,
                    local_path,
                    total_size,
                    remote_etag,
                    chunk_size,
                    concurrency,
                    progress_callback,
                    cancel_flag,
                )
                .await;
        }

        let part_path = sibling_temp_path(local_path, "mpfm-dl");
        let download_result: Result<()> = async {
            let file = File::create(&part_path)?;
            let mut writer = BufWriter::with_capacity(256 * 1024, file);

            if total_size == 0 {
                writer.flush()?;
                progress_callback(0, 0);
                return Ok(());
            }

            progress_callback(0, total_size);
            let reader = self.operator.reader(&remote_path).await?;
            let mut stream = reader.into_stream(0..total_size).await?;
            let mut downloaded = 0u64;
            let mut last_emit = Instant::now();

            while let Some(chunk) = stream.try_next().await? {
                if is_cancelled(&cancel_flag) {
                    return Err(Error::new_cancelled("下载已被用户取消"));
                }
                for slice in chunk {
                    writer.write_all(slice.as_ref())?;
                    downloaded += slice.len() as u64;
                }
                if downloaded >= total_size || last_emit.elapsed() >= PROGRESS_THROTTLE_INTERVAL {
                    progress_callback(downloaded, total_size);
                    last_emit = Instant::now();
                }
            }

            writer.flush()?;
            progress_callback(total_size, total_size);
            Ok(())
        }
        .await;

        match download_result {
            Ok(()) => {
                if let Err(err) = std::fs::rename(&part_path, local_path) {
                    let _ = std::fs::remove_file(&part_path);
                    return Err(err.into());
                }
                info!(
                    "文件流式下载成功: {} -> {} ({} 字节)",
                    remote_path,
                    local_path.display(),
                    total_size
                );
                Ok(())
            }
            Err(err) => {
                let _ = std::fs::remove_file(&part_path);
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_concurrent_resumable<F>(
        &self,
        remote_path: &str,
        local_path: &Path,
        total_size: u64,
        remote_etag: Option<String>,
        chunk_size: u64,
        concurrency: usize,
        mut progress_callback: F,
        cancel_flag: Option<Arc<AtomicBool>>,
    ) -> Result<()>
    where
        F: FnMut(u64, u64) + Send + Sync,
    {
        let (part_path, meta_path) = resumable_download_paths(local_path);
        let chunk_count = total_size.div_ceil(chunk_size) as usize;

        let mut completed_set = std::collections::HashSet::<usize>::new();
        if let Ok(raw) = std::fs::read_to_string(&meta_path) {
            if let Ok(ckpt) = serde_json::from_str::<DownloadCheckpoint>(&raw) {
                let part_len_ok = std::fs::metadata(&part_path)
                    .map(|m| m.len() == total_size)
                    .unwrap_or(false);
                let etag_ok = match (&ckpt.etag, &remote_etag) {
                    (Some(a), Some(b)) => a == b,
                    (None, None) => true,
                    _ => false,
                };
                if part_len_ok
                    && etag_ok
                    && ckpt.remote_path == remote_path
                    && ckpt.total_size == total_size
                    && ckpt.chunk_size == chunk_size
                {
                    for idx in ckpt.completed_chunks {
                        if idx < chunk_count {
                            completed_set.insert(idx);
                        }
                    }
                    if !completed_set.is_empty() {
                        info!(
                            "命中下载断点续传: {} ({}/{} 分片已完成)",
                            remote_path,
                            completed_set.len(),
                            chunk_count
                        );
                    }
                }
            }
        }

        let target_file = if completed_set.is_empty() {
            let f = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(true)
                .open(&part_path)?;
            f.set_len(total_size)?;
            f
        } else {
            OpenOptions::new().read(true).write(true).open(&part_path)?
        };
        let target_file = Arc::new(target_file);

        let initial_bytes: u64 = completed_set
            .iter()
            .map(|&idx| {
                let start = (idx as u64) * chunk_size;
                let end = start.saturating_add(chunk_size).min(total_size);
                end - start
            })
            .sum();
        let downloaded_atomic = Arc::new(AtomicU64::new(initial_bytes));
        progress_callback(initial_bytes, total_size);

        let remaining_chunks: Vec<usize> = (0..chunk_count)
            .filter(|idx| !completed_set.contains(idx))
            .collect();

        let completed_arc = Arc::new(Mutex::new(completed_set));
        let sem = Arc::new(Semaphore::new(concurrency.max(1)));
        let mut join_set: JoinSet<std::result::Result<usize, Error>> = JoinSet::new();

        for chunk_idx in remaining_chunks {
            let op = self.operator.clone();
            let rp = remote_path.to_string();
            let file_arc = target_file.clone();
            let sem_clone = sem.clone();
            let cancel_clone = cancel_flag.clone();
            let start = (chunk_idx as u64) * chunk_size;
            let end = start.saturating_add(chunk_size).min(total_size);

            join_set.spawn(async move {
                let _permit = sem_clone
                    .acquire()
                    .await
                    .map_err(|_| Error::new_io("download semaphore closed"))?;
                if is_cancelled(&cancel_clone) {
                    return Err(Error::new_cancelled("下载已被用户取消"));
                }
                let data = op.read_with(&rp).range(start..end).await?.to_vec();
                if is_cancelled(&cancel_clone) {
                    return Err(Error::new_cancelled("下载已被用户取消"));
                }
                let write_file = file_arc.clone();
                tokio::task::spawn_blocking(move || write_all_at_offset(&write_file, start, &data))
                    .await
                    .map_err(|e| Error::new_io(&format!("写入下载分片任务失败: {}", e)))??;
                Ok(chunk_idx)
            });
        }

        let mut last_emit = Instant::now();
        let mut first_err: Option<Error> = None;

        while let Some(res) = join_set.join_next().await {
            match res {
                Ok(Ok(done_idx)) => {
                    let start = (done_idx as u64) * chunk_size;
                    let end = start.saturating_add(chunk_size).min(total_size);
                    let added = end - start;
                    let now_done = downloaded_atomic.fetch_add(added, Ordering::Relaxed) + added;
                    {
                        let mut guard = completed_arc.lock().unwrap_or_else(|p| p.into_inner());
                        guard.insert(done_idx);
                        save_download_checkpoint(
                            &meta_path,
                            &DownloadCheckpoint {
                                remote_path: remote_path.to_string(),
                                total_size,
                                etag: remote_etag.clone(),
                                chunk_size,
                                completed_chunks: guard.iter().copied().collect(),
                            },
                        );
                    }
                    if now_done >= total_size || last_emit.elapsed() >= PROGRESS_THROTTLE_INTERVAL {
                        progress_callback(now_done.min(total_size), total_size);
                        last_emit = Instant::now();
                    }
                }
                Ok(Err(err)) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                    join_set.abort_all();
                    break;
                }
                Err(join_err) => {
                    if !join_err.is_cancelled() && first_err.is_none() {
                        first_err = Some(Error::new_io(&format!("下载并发任务异常: {}", join_err)));
                    }
                }
            }
        }

        if let Some(err) = first_err {
            let finished_count = completed_arc
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len();
            drop(target_file);
            if finished_count == 0 {
                let _ = std::fs::remove_file(&part_path);
                let _ = std::fs::remove_file(&meta_path);
            }
            return Err(err);
        }

        target_file.sync_all()?;
        drop(target_file);
        std::fs::rename(&part_path, local_path)?;
        let _ = std::fs::remove_file(&meta_path);
        progress_callback(total_size, total_size);
        info!(
            "并发 Range 下载成功: {} -> {} ({} 字节, {} 分片)",
            remote_path,
            local_path.display(),
            total_size,
            chunk_count
        );
        Ok(())
    }

    /// 删除文件或目录（目录会递归删除）
    pub async fn delete(&self, path: &str) -> Result<()> {
        debug!("删除文件或目录: {}", path);

        let path = normalize_path(path);

        // 检查路径是否存在
        if !self.operator.exists(&path).await? {
            return Err(Error::new_not_found(&format!("路径不存在: {}", path)));
        }

        // 获取元数据以判断是文件还是目录
        let metadata = self.operator.stat(&path).await?;

        if metadata.is_dir() {
            let list_path = normalize_dir_prefix(&path);
            let children =
                filter_self_referential_entries(&path, self.operator.list(&list_path).await?);

            if children.is_empty() {
                // 空目录仅删除 folder marker，避免 remove_all 误删同前缀对象
                debug!("删除空目录 marker: {}", path);
                self.operator.delete(&path).await?;
            } else {
                debug!("递归删除非空目录: {}", path);
                self.operator.remove_all(&path).await?;
            }
            info!("目录删除成功: {}", path);
        } else {
            // 如果是文件，直接删除
            self.operator.delete(&path).await?;
            info!("文件删除成功: {}", path);
        }

        Ok(())
    }

    /// 获取文件元数据
    pub async fn stat(&self, path: &str) -> Result<Metadata> {
        debug!("获取文件元数据: {}", path);

        let path = normalize_path(path);
        let meta = self.operator.stat(&path).await?;

        debug!(
            "获取到元数据: 大小={}, 最后修改时间={:?}",
            meta.content_length(),
            meta.last_modified()
        );

        Ok(meta)
    }

    /// 创建目录
    pub async fn create_dir(&self, path: &str) -> Result<()> {
        debug!("创建目录: {}", path);

        let path = normalize_path(path);
        if !path.ends_with('/') {
            return Err(Error::new_config("目录路径必须以 '/' 结尾"));
        }

        self.operator.create_dir(&path).await?;

        info!("目录创建成功: {}", path);
        Ok(())
    }

    /// 分页搜索文件和目录
    pub async fn search_paginated(
        &self,
        path: &str,
        query: &str,
        page: usize,
        page_size: usize,
    ) -> Result<(Vec<Entry>, usize)> {
        debug!(
            "分页搜索文件: 路径={}, 查询={}, 页码={}, 每页={}",
            path, query, page, page_size
        );

        let path = normalize_dir_prefix(path);

        // 获取完整目录列表，过滤自引用的 folder marker
        let all_entries = filter_self_referential_entries(&path, self.operator.list(&path).await?);

        // 过滤匹配查询的文件
        let query_lower = query.to_lowercase();
        let mut filtered_entries: Vec<Entry> = all_entries
            .into_iter()
            .filter(|entry| entry.name().to_lowercase().contains(&query_lower))
            .collect();

        // 按名称排序，目录在前
        filtered_entries.sort_by(
            |a, b| match (a.metadata().is_dir(), b.metadata().is_dir()) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.name().cmp(b.name()),
            },
        );

        let total_count = filtered_entries.len();
        let start_idx = page * page_size;
        let end_idx = std::cmp::min(start_idx + page_size, total_count);

        let paginated_entries = if start_idx < total_count {
            filtered_entries[start_idx..end_idx].to_vec()
        } else {
            Vec::new()
        };

        info!(
            "搜索到 {}/{} 个匹配的文件/目录 (页码: {})",
            paginated_entries.len(),
            total_count,
            page
        );
        Ok((paginated_entries, total_count))
    }

    /// 获取文件信息
    pub async fn get_file_info(&self, path: &str) -> Result<Option<FileInfo>> {
        debug!("获取文件信息: {}", path);

        let path = normalize_path(path);

        // 检查文件是否存在
        if !self.operator.exists(&path).await? {
            return Ok(None);
        }

        // 获取文件元数据
        let metadata = self.operator.stat(&path).await?;

        let file_info = FileInfo {
            name: path.split('/').next_back().unwrap_or(&path).to_string(),
            path: if path.is_empty() {
                "/".to_string()
            } else {
                format!("/{}", path)
            },
            is_dir: metadata.is_dir(),
            size: if metadata.is_file() {
                Some(metadata.content_length())
            } else {
                None
            },
            modified: metadata.last_modified().map(|dt| dt.to_rfc3339()),
        };

        debug!("获取到文件信息: {:?}", file_info);
        Ok(Some(file_info))
    }

    /// 读取文件内容
    pub async fn read_file(&self, path: &str) -> Result<opendal::Buffer> {
        debug!("读取文件内容: {}", path);

        let path = normalize_path(path);

        // 检查文件是否存在
        if !self.operator.exists(&path).await? {
            return Err(Error::new_not_found(&format!("文件不存在: {}", path)));
        }

        let content = self.operator.read(&path).await?;

        info!("文件读取成功: {} ({} 字节)", path, content.len());
        Ok(content)
    }

    /// 批量下载文件并打包成ZIP（支持文件夹无截断递归下载、流式写入、明确返回成功与失败明细）
    pub async fn batch_download_as_zip(
        &self,
        file_paths: &[String],
        save_path: &str,
    ) -> Result<BatchDownloadResult> {
        info!("开始批量下载 {} 个项目到: {}", file_paths.len(), save_path);

        let save_target = Path::new(save_path);
        // 创建本地目录（如果需要）
        if let Some(parent) = save_target.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let mut all_files_to_download = Vec::new();
        let mut seen_files = std::collections::HashSet::new();
        let mut failed_paths = Vec::new();

        for file_path in file_paths {
            let normalized_path = normalize_path(file_path);

            let metadata = match self.operator.stat(&normalized_path).await {
                Ok(meta) => meta,
                Err(e) => {
                    warn!("批量下载跳过无法访问的路径 {}: {}", file_path, e);
                    failed_paths.push(file_path.clone());
                    continue;
                }
            };

            if metadata.is_dir() {
                debug!("递归处理目录: {}", file_path);
                match self.list_files_recursive(file_path).await {
                    Ok(recursive_files) => {
                        for f in recursive_files {
                            if seen_files.insert(f.clone()) {
                                all_files_to_download.push(f);
                            }
                        }
                    }
                    Err(e) => {
                        warn!("递归列出目录 {} 失败: {}", file_path, e);
                        failed_paths.push(file_path.clone());
                    }
                }
            } else if seen_files.insert(file_path.clone()) {
                all_files_to_download.push(file_path.clone());
            }
        }

        info!("总共需要下载 {} 个文件", all_files_to_download.len());

        let part_path = sibling_temp_path(save_target, "mpfm-zip");
        let file = File::create(&part_path)?;
        let mut zip = ZipWriter::new(BufWriter::with_capacity(256 * 1024, file));
        let options = FileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o755);

        let mut succeeded = 0usize;

        for (index, file_path) in all_files_to_download.iter().enumerate() {
            debug!(
                "下载文件 {}/{}: {}",
                index + 1,
                all_files_to_download.len(),
                file_path
            );

            let normalized_path = normalize_path(file_path);
            let metadata = match self.operator.stat(&normalized_path).await {
                Ok(meta) if !meta.is_dir() => meta,
                Ok(_) => continue,
                Err(e) => {
                    warn!("批量下载获取文件信息失败 {}: {}", file_path, e);
                    failed_paths.push(file_path.clone());
                    continue;
                }
            };

            let total_size = metadata.content_length();
            let archive_name = file_path.strip_prefix('/').unwrap_or(file_path);

            // 先将远端文件完整读取到临时缓冲/暂存文件，确保读取完全成功后再写入 ZIP 条目；
            // 杜绝下载中断或读失败时在 ZIP 中留下同名的 0 字节或损坏条目。
            const ZIP_MEM_STAGE_LIMIT: u64 = 4 * 1024 * 1024;
            enum StagedEntry {
                Empty,
                Memory(Vec<u8>),
                TempFile(PathBuf),
            }

            let staged_res: std::result::Result<StagedEntry, String> = if total_size == 0 {
                Ok(StagedEntry::Empty)
            } else {
                match self.operator.reader(&normalized_path).await {
                    Ok(reader) => match reader.into_stream(0..total_size).await {
                        Ok(mut stream) => {
                            if total_size <= ZIP_MEM_STAGE_LIMIT {
                                let mut mem = Vec::with_capacity(total_size as usize);
                                let mut read_err = None;
                                loop {
                                    match stream.try_next().await {
                                        Ok(Some(chunk)) => {
                                            for slice in chunk {
                                                mem.extend_from_slice(slice.as_ref());
                                            }
                                        }
                                        Ok(None) => break,
                                        Err(e) => {
                                            read_err = Some(e.to_string());
                                            break;
                                        }
                                    }
                                }
                                match read_err {
                                    None => Ok(StagedEntry::Memory(mem)),
                                    Some(e) => Err(e),
                                }
                            } else {
                                let stage_path = part_path
                                    .with_extension(format!("stage.{}.tmp", Uuid::new_v4()));
                                let mut stage_res: std::result::Result<(), String> =
                                    match File::create(&stage_path) {
                                        Ok(mut stage_file) => {
                                            let mut err_out = None;
                                            loop {
                                                match stream.try_next().await {
                                                    Ok(Some(chunk)) => {
                                                        for slice in chunk {
                                                            if let Err(e) =
                                                                stage_file.write_all(slice.as_ref())
                                                            {
                                                                err_out = Some(e.to_string());
                                                                break;
                                                            }
                                                        }
                                                        if err_out.is_some() {
                                                            break;
                                                        }
                                                    }
                                                    Ok(None) => break,
                                                    Err(e) => {
                                                        err_out = Some(e.to_string());
                                                        break;
                                                    }
                                                }
                                            }
                                            match err_out {
                                                None => Ok(()),
                                                Some(e) => Err(e),
                                            }
                                        }
                                        Err(e) => Err(e.to_string()),
                                    };
                                if stage_res.is_err() {
                                    let _ = std::fs::remove_file(&stage_path);
                                } else {
                                    stage_res = Ok(());
                                }
                                stage_res.map(|()| StagedEntry::TempFile(stage_path))
                            }
                        }
                        Err(e) => Err(format!("创建文件读取流失败: {}", e)),
                    },
                    Err(e) => Err(format!("打开文件读取器失败: {}", e)),
                }
            };

            let staged = match staged_res {
                Ok(s) => s,
                Err(e) => {
                    warn!(
                        "批量下载读取文件内容失败（已跳过写入 ZIP）{}: {}",
                        file_path, e
                    );
                    failed_paths.push(file_path.clone());
                    continue;
                }
            };

            if let Err(e) = zip.start_file(archive_name, options) {
                warn!("创建ZIP文件条目失败 {}: {}", archive_name, e);
                if let StagedEntry::TempFile(p) = staged {
                    let _ = std::fs::remove_file(p);
                }
                failed_paths.push(file_path.clone());
                continue;
            }

            let write_ok = match staged {
                StagedEntry::Empty => true,
                StagedEntry::Memory(bytes) => match zip.write_all(&bytes) {
                    Ok(()) => true,
                    Err(e) => {
                        warn!("写入ZIP文件数据失败 {}: {}", archive_name, e);
                        false
                    }
                },
                StagedEntry::TempFile(stage_path) => {
                    let ok = match File::open(&stage_path) {
                        Ok(mut f) => std::io::copy(&mut f, &mut zip).is_ok(),
                        Err(e) => {
                            warn!("读取暂存文件失败 {}: {}", archive_name, e);
                            false
                        }
                    };
                    let _ = std::fs::remove_file(&stage_path);
                    ok
                }
            };

            if write_ok {
                succeeded += 1;
            } else {
                failed_paths.push(file_path.clone());
            }
        }

        let failed = failed_paths.len();
        let total = succeeded + failed;

        if succeeded == 0 {
            drop(zip);
            let _ = std::fs::remove_file(&part_path);
            let detail = if failed_paths.is_empty() {
                "所选路径中没有可下载的文件".to_string()
            } else {
                format!(
                    "批量下载全部失败（共 {} 项失败: {}）",
                    failed,
                    failed_paths
                        .iter()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            return Err(Error::new_protocol(&detail));
        }

        if let Err(e) = zip.finish() {
            let _ = std::fs::remove_file(&part_path);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&part_path, save_target) {
            let _ = std::fs::remove_file(&part_path);
            return Err(e.into());
        }

        info!(
            "批量下载完成，ZIP文件保存到: {}（成功 {}, 失败 {}）",
            save_path, succeeded, failed
        );
        Ok(BatchDownloadResult {
            total,
            succeeded,
            failed,
            failed_paths,
        })
    }

    /// 递归列出目录下的所有文件（不包括目录）- 使用迭代与流式列举，不设 1000 条静默截断
    pub async fn list_files_recursive(&self, path: &str) -> Result<Vec<String>> {
        debug!("递归列出目录下所有文件: {}", path);

        let mut all_files = std::collections::HashSet::new();
        let mut dirs_to_visit = vec![path.to_string()];
        let mut visited_dirs = std::collections::HashSet::new();

        while let Some(current_dir) = dirs_to_visit.pop() {
            let normalized_current_dir = if current_dir.starts_with('/') {
                current_dir.clone()
            } else {
                format!("/{}", current_dir)
            };

            if !visited_dirs.insert(normalized_current_dir.clone()) {
                debug!("跳过已访问的目录: {}", normalized_current_dir);
                continue;
            }

            let normalized_path = normalize_path(&current_dir);
            let list_path = if normalized_path.is_empty() {
                String::new()
            } else if normalized_path.ends_with('/') {
                normalized_path
            } else {
                format!("{}/", normalized_path)
            };

            debug!("处理目录: {} (原始路径: {})", list_path, current_dir);

            let mut lister = self.operator.lister_with(&list_path).limit(1000).await?;
            while let Some(entry) = lister.try_next().await? {
                let entry_name = entry.name();
                let entry_path = entry.path();

                if entry_name == "." || entry_name == ".." {
                    continue;
                }

                if entry.metadata().is_dir() {
                    if is_self_referential_dir_entry(&list_path, &entry) {
                        continue;
                    }

                    let sub_dir_path = if entry_path.starts_with('/') {
                        entry_path.to_string()
                    } else {
                        format!("/{}", entry_path)
                    };

                    if !visited_dirs.contains(&sub_dir_path) {
                        dirs_to_visit.push(sub_dir_path);
                    }
                } else {
                    let file_path = if entry_path.starts_with('/') {
                        entry_path.to_string()
                    } else {
                        format!("/{}", entry_path)
                    };

                    all_files.insert(file_path);
                }
            }
        }

        let mut result: Vec<String> = all_files.into_iter().collect();
        result.sort();

        info!("递归找到 {} 个文件", result.len());
        Ok(result)
    }

    /// 收集跨连接复制所需的 (源路径, 目标路径) 对
    pub async fn collect_remote_copy_items(
        &self,
        source_paths: &[String],
        target_base_path: &str,
    ) -> Result<Vec<(String, String)>> {
        let mut items = Vec::new();
        let target_base = target_base_path.trim_end_matches('/');

        for source_path in source_paths {
            let normalized = normalize_path(source_path);
            if !self.operator.exists(&normalized).await? {
                // 兼容 S3 等对象存储中仅存在虚拟前缀、没有显式目录 marker 的目录
                if source_path.ends_with('/') {
                    if let Ok(files) = self.list_files_recursive(source_path).await {
                        if !files.is_empty() {
                            let dir_name = remote_basename(source_path)?;
                            let target_dir_root = join_remote_path_for_copy(target_base, &dir_name);
                            for file_path in files {
                                let rel = relative_path_from_dir(source_path, &file_path)?;
                                let dst = join_remote_path_for_copy(&target_dir_root, &rel);
                                items.push((file_path, dst));
                            }
                            continue;
                        }
                    }
                }
                debug!("跳过不存在的路径: {}", source_path);
                continue;
            }

            let metadata = self.operator.stat(&normalized).await?;
            if metadata.is_dir() {
                let dir_name = remote_basename(source_path)?;
                let target_dir_root = join_remote_path_for_copy(target_base, &dir_name);
                let files = self.list_files_recursive(source_path).await?;
                for file_path in files {
                    let rel = relative_path_from_dir(source_path, &file_path)?;
                    let dst = join_remote_path_for_copy(&target_dir_root, &rel);
                    items.push((file_path, dst));
                }
            } else {
                let file_name = remote_basename(source_path)?;
                let dst = join_remote_path_for_copy(target_base, &file_name);
                items.push((source_path.clone(), dst));
            }
        }

        Ok(items)
    }
}

/// 跨连接复制的汇总结果：成功/失败计数，便于上层区分"全部成功"与"部分成功"
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct CopyResult {
    /// 成功复制的文件数
    pub copied: usize,
    /// 复制失败的文件数
    pub failed: usize,
    /// 文件总数
    pub total: usize,
}

impl CopyResult {
    /// 是否全部复制成功
    pub fn is_full_success(&self) -> bool {
        self.failed == 0
    }
}

/// 跨 Operator 流式复制单个远程文件
///
/// - 使用单条连续读取流（`into_stream`），避免大文件每 1 MiB 触发一次独立后端读取；
/// - 覆盖写入时不会在写完前删除原件：支持 `rename` 的后端（如 FS / FTP）先写入同级临时文件再原子提交，
///   取消或失败时保留原件；不支持 `rename` 的后端（如 S3）直接通过单次 writer 写入并在取消时 `abort`，
///   确保原对象不被破坏。
pub async fn copy_remote_file_between_operators<F>(
    src: &Operator,
    dst: &Operator,
    src_path: &str,
    dst_path: &str,
    overwrite: bool,
    mut progress_callback: F,
    cancel_flag: Option<Arc<AtomicBool>>,
) -> Result<()>
where
    F: FnMut(u64, u64, &str) + Send,
{
    debug!(
        "跨连接复制文件 (overwrite={}): {} -> {}",
        overwrite, src_path, dst_path
    );

    let normalized_src = normalize_path(src_path);
    let normalized_dst = normalize_path(dst_path);

    let metadata = match src.stat(&normalized_src).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == opendal::ErrorKind::NotFound => {
            return Err(Error::new_not_found(&format!("源文件不存在: {}", src_path)));
        }
        Err(e) => return Err(e.into()),
    };
    if metadata.is_dir() {
        return Err(Error::new_config(&format!(
            "源路径是目录，请通过目录复制流程处理: {}",
            src_path
        )));
    }

    let dst_exists = dst.exists(&normalized_dst).await?;
    if dst_exists && !overwrite {
        return Err(Error::new_config(&format!("目标路径已存在: {}", dst_path)));
    }

    let total_size = metadata.content_length();
    let file_name = remote_basename(src_path)?;
    progress_callback(0, total_size, &file_name);

    if is_cancelled(&cancel_flag) {
        return Err(Error::new_cancelled("复制已被用户取消"));
    }

    let use_temp_and_rename = dst_exists && dst.info().full_capability().rename;
    let (write_target, backup_path) = if use_temp_and_rename {
        let token = Uuid::new_v4().simple().to_string();
        let (parent, dst_name) = normalized_dst
            .rsplit_once('/')
            .unwrap_or(("", normalized_dst.as_str()));
        let prefix = if parent.is_empty() {
            String::new()
        } else {
            format!("{}/", parent)
        };
        (
            format!("{}.{}.mpfm-copy-{}.tmp", prefix, dst_name, token),
            Some(format!("{}.{}.mpfm-copy-{}.bak", prefix, dst_name, token)),
        )
    } else {
        (normalized_dst.clone(), None)
    };

    let mut writer = dst.writer(&write_target).await?;

    let copy_result: Result<()> = if total_size == 0 {
        Ok(())
    } else {
        async {
            let reader = src.reader(&normalized_src).await?;
            let mut stream = reader.into_stream(0..total_size).await?;
            let mut transferred = 0u64;

            while transferred < total_size {
                if is_cancelled(&cancel_flag) {
                    return Err(Error::new_cancelled("复制已被用户取消"));
                }
                let Some(chunk) = stream.try_next().await? else {
                    break;
                };
                if is_cancelled(&cancel_flag) {
                    return Err(Error::new_cancelled("复制已被用户取消"));
                }
                let chunk_len = chunk.len() as u64;
                if chunk_len == 0 {
                    continue;
                }
                writer.write(chunk).await?;
                transferred += chunk_len;
                progress_callback(transferred, total_size, &file_name);
            }
            Ok(())
        }
        .await
    };

    if let Err(e) = copy_result {
        let _ = writer.abort().await;
        if use_temp_and_rename || !dst_exists {
            let _ = dst.delete(&write_target).await;
        }
        return Err(e);
    }

    if let Err(e) = writer.close().await {
        if use_temp_and_rename || !dst_exists {
            let _ = dst.delete(&write_target).await;
        }
        return Err(e.into());
    }

    if let Some(backup_path) = backup_path {
        let _ = dst.delete(&backup_path).await;
        if let Err(error) = dst.rename(&normalized_dst, &backup_path).await {
            let _ = dst.delete(&write_target).await;
            return Err(error.into());
        }
        if let Err(error) = dst.rename(&write_target, &normalized_dst).await {
            if let Err(rollback_error) = dst.rename(&backup_path, &normalized_dst).await {
                let _ = dst.delete(&write_target).await;
                return Err(Error::new_protocol(&format!(
                    "覆盖目标失败，且恢复原文件失败；原文件可能仍保存在 {}：覆盖错误: {}；恢复错误: {}",
                    backup_path, error, rollback_error
                )));
            }
            let _ = dst.delete(&write_target).await;
            return Err(error.into());
        }
        if let Err(error) = dst.delete(&backup_path).await {
            warn!(
                "覆盖复制成功，但清理备份文件失败 {}: {}",
                backup_path, error
            );
        }
    }

    info!("跨连接复制成功: {} -> {}", src_path, dst_path);
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadCheckpoint {
    remote_path: String,
    total_size: u64,
    etag: Option<String>,
    chunk_size: u64,
    completed_chunks: Vec<usize>,
}

fn resumable_download_paths(target: &Path) -> (PathBuf, PathBuf) {
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let part_name = format!(".{}.mpfm-dl.part", file_name);
    let meta_name = format!(".{}.mpfm-dl.meta", file_name);
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            (parent.join(part_name), parent.join(meta_name))
        }
        _ => (PathBuf::from(part_name), PathBuf::from(meta_name)),
    }
}

fn save_download_checkpoint(meta_path: &Path, ckpt: &DownloadCheckpoint) {
    if let Ok(json) = serde_json::to_vec(ckpt) {
        let tmp = meta_path.with_extension(format!("tmp.{}", Uuid::new_v4()));
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, meta_path);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn write_all_at_offset(file: &File, offset: u64, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(data, offset)?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::FileExt;
        let mut written = 0usize;
        while written < data.len() {
            let n = file.seek_write(&data[written..], offset + written as u64)?;
            if n == 0 {
                return Err(Error::new_io("Windows seek_write returned 0 bytes"));
            }
            written += n;
        }
        Ok(())
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        use std::io::{Seek, SeekFrom};
        let mut cloned = file.try_clone()?;
        cloned.seek(SeekFrom::Start(offset))?;
        cloned.write_all(data)?;
        Ok(())
    }
}

fn sibling_temp_path(target: &Path, tag: &str) -> PathBuf {
    let token = Uuid::new_v4().simple().to_string();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let temp_name = format!(".{}.{}-{}.part", file_name, tag, token);
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    }
}

fn file_info_from_list_entry(
    entry: &Entry,
    list_has_size: bool,
    list_has_modified: bool,
) -> FileInfo {
    let metadata = entry.metadata();
    let is_dir = metadata.is_dir();
    FileInfo {
        name: entry.name().to_string(),
        path: entry.path().to_string(),
        is_dir,
        size: if !is_dir && list_has_size {
            Some(metadata.content_length())
        } else {
            None
        },
        modified: if list_has_modified {
            metadata.last_modified().map(|dt| dt.to_rfc3339())
        } else {
            None
        },
    }
}

fn spawn_metadata_stat(
    tasks: &mut JoinSet<(usize, Option<FileInfo>)>,
    operator: Operator,
    index: usize,
    entry: Entry,
) {
    tasks.spawn(async move {
        let path = entry.path().to_string();
        match operator.stat(&path).await {
            Ok(metadata) => (index, Some(file_info_from_entry(&entry, &metadata))),
            Err(error) => {
                warn!("无法补齐列表条目 {} 的元数据: {}", path, error);
                (index, None)
            }
        }
    });
}

fn file_info_from_entry(entry: &Entry, metadata: &Metadata) -> FileInfo {
    FileInfo {
        name: entry.name().to_string(),
        path: entry.path().to_string(),
        is_dir: metadata.is_dir(),
        size: metadata.is_file().then(|| metadata.content_length()),
        modified: metadata.last_modified().map(|dt| dt.to_rfc3339()),
    }
}

/// 收集目录中所有待上传文件的本地路径与远程路径
fn collect_directory_upload_items(
    local_dir_path: &Path,
    remote_base_path: &str,
) -> Result<Vec<(std::path::PathBuf, String)>> {
    let mut items = Vec::new();
    let mut dirs_to_visit = vec![local_dir_path.to_path_buf()];
    let local_base = local_dir_path.parent().unwrap_or(local_dir_path);

    while let Some(current_dir) = dirs_to_visit.pop() {
        let entries = match std::fs::read_dir(&current_dir) {
            Ok(entries) => entries,
            Err(e) => {
                debug!("无法读取目录 {}: {}", current_dir.display(), e);
                continue;
            }
        };

        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    debug!("读取目录项失败: {}", e);
                    continue;
                }
            };

            let path = entry.path();
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(e) => {
                    debug!("获取元数据失败 {}: {}", path.display(), e);
                    continue;
                }
            };

            let relative_path = match path.strip_prefix(local_base) {
                Ok(rel_path) => rel_path,
                Err(_) => {
                    debug!("无法获取相对路径: {}", path.display());
                    continue;
                }
            };

            let remote_path = if remote_base_path.is_empty() || remote_base_path == "/" {
                relative_path.to_string_lossy().replace('\\', "/")
            } else {
                format!(
                    "{}/{}",
                    remote_base_path.trim_end_matches('/'),
                    relative_path.to_string_lossy().replace('\\', "/")
                )
            };

            if metadata.is_dir() {
                dirs_to_visit.push(path);
            } else if metadata.is_file() {
                items.push((path, remote_path));
            }
        }
    }

    Ok(items)
}

/// 取路径最后一段名称（basename）。对根路径返回错误，避免在目标侧
/// 产生名为 "root" 的歧义目录。
fn remote_basename(path: &str) -> Result<String> {
    let p = path.trim_end_matches('/');
    if p.is_empty() || p == "/" {
        return Err(Error::new_config(&format!(
            "无法从根路径提取文件名: {}",
            path
        )));
    }
    Ok(p.rsplit('/').next().unwrap_or(p).to_string())
}

fn join_remote_path_for_copy(base: &str, rel: &str) -> String {
    let rel = rel.trim_start_matches('/');
    if base.is_empty() || base == "/" {
        format!("/{}", rel)
    } else {
        let base = base.trim_start_matches('/').trim_end_matches('/');
        format!("/{}/{}", base, rel)
    }
}

/// 计算文件相对目录的路径。统一去除前导斜杠后再做前缀判断，
/// 兼容"目录带/不带前导斜杠"的输入差异。
///
/// 前缀匹配要求在目录名后必须有路径分隔符，避免 `/dir1` 误匹配 `/dir10`。
fn relative_path_from_dir(dir_path: &str, file_path: &str) -> Result<String> {
    let dir = dir_path.trim_end_matches('/').trim_start_matches('/');
    let file = file_path.trim_end_matches('/').trim_start_matches('/');

    // 要求 file == dir（目录自身）或 file 以 "dir/" 开头（目录内文件），
    // 否则会出现 /dir1 错误匹配 /dir10 的情况。
    if file == dir {
        return Ok(String::new());
    }
    let prefix_with_sep = format!("{}/", dir);
    if let Some(rest) = file.strip_prefix(&prefix_with_sep) {
        Ok(rest.to_string())
    } else {
        Err(Error::new_config(&format!(
            "文件 {} 不在目录 {} 下",
            file_path, dir_path
        )))
    }
}

/// 规范化路径，处理开头的斜杠
fn normalize_path(path: &str) -> String {
    let mut path = path.to_string();

    // 移除开头的斜杠，OpenDAL 默认不需要
    if path.starts_with('/') {
        path.remove(0);
    }

    path
}

/// 将路径规范化为带尾部斜杠的目录前缀
fn normalize_dir_prefix(path: &str) -> String {
    let path = normalize_path(path);
    if path.is_empty() {
        String::new()
    } else if path.ends_with('/') {
        path
    } else {
        format!("{}/", path)
    }
}

/// 判断目录条目是否为当前列表路径的自引用 folder marker（包括根目录自身 `"/"`）
///
/// S3 等对象存储与 OpenDAL `lister_with` 在列出目录时可能返回当前目录自身的 marker 条目，
/// 例如根目录 `"/"` 或子目录 `"myfolder/"` 自身。
fn is_self_referential_dir_entry(list_prefix: &str, entry: &Entry) -> bool {
    if !entry.metadata().is_dir() {
        return false;
    }

    let prefix = normalize_dir_prefix(list_prefix);
    normalize_dir_prefix(entry.path()) == prefix
}

/// 过滤目录列表中的自引用 folder marker 条目
fn filter_self_referential_entries(list_prefix: &str, entries: Vec<Entry>) -> Vec<Entry> {
    entries
        .into_iter()
        .filter(|entry| !is_self_referential_dir_entry(list_prefix, entry))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendal::{services, Operator};
    use tempfile::TempDir;
    use tokio;

    /// 创建一个测试用的内存文件系统
    async fn create_test_operator() -> (Operator, tempfile::TempDir) {
        let temp_dir = tempfile::TempDir::new().expect("Failed to create temp directory");

        // 使用 fs 服务创建测试操作符
        let mut builder = services::Fs::default();
        let root_path = temp_dir.path().to_str().unwrap();
        builder = builder.root(root_path);

        let operator = Operator::new(builder)
            .expect("Failed to create operator")
            .finish();

        (operator, temp_dir)
    }

    /// 创建测试文件结构
    async fn setup_test_files(operator: &Operator) -> Result<()> {
        // 创建测试目录结构
        // /
        // ├── file1.txt
        // ├── file2.txt
        // ├── dir1/
        // │   ├── file3.txt
        // │   └── subdir1/
        // │       └── file4.txt
        // └── dir2/
        //     ├── file5.txt
        //     └── empty_dir/

        // 创建根文件
        operator.write("file1.txt", "content of file1").await?;
        operator.write("file2.txt", "content of file2").await?;

        // 创建目录
        operator.create_dir("dir1/").await?;
        operator.create_dir("dir1/subdir1/").await?;
        operator.create_dir("dir2/").await?;
        operator.create_dir("dir2/empty_dir/").await?;

        // 创建目录中的文件
        operator.write("dir1/file3.txt", "content of file3").await?;
        operator
            .write("dir1/subdir1/file4.txt", "content of file4")
            .await?;
        operator.write("dir2/file5.txt", "content of file5").await?;

        Ok(())
    }

    #[tokio::test]
    async fn enriches_fs_list_entries_with_size_and_modified_time() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);

        setup_test_files(&file_manager.operator).await.unwrap();
        file_manager.operator.write("empty.txt", "").await.unwrap();

        let entries = file_manager.list("/").await.unwrap();
        let files = file_manager.enrich_entries_metadata(entries).await;

        let regular_file = files
            .iter()
            .find(|file| file.name == "file1.txt")
            .expect("file1.txt should be listed");
        assert_eq!(regular_file.size, Some(16));
        assert!(regular_file.modified.is_some());

        let empty_file = files
            .iter()
            .find(|file| file.name == "empty.txt")
            .expect("empty.txt should be listed");
        assert_eq!(empty_file.size, Some(0));
        assert!(empty_file.modified.is_some());

        let directory = files
            .iter()
            .find(|file| file.name.trim_end_matches('/') == "dir1")
            .expect("dir1 should be listed");
        assert!(directory.is_dir);
        assert_eq!(directory.size, None);
        assert!(directory.modified.is_some());
    }

    #[tokio::test]
    async fn upload_target_exists_recognizes_files_and_directories() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator.clone());
        operator.create_dir("existing/").await.unwrap();
        operator.write("existing.txt", "content").await.unwrap();

        assert_eq!(
            file_manager.upload_target_exists("existing").await.unwrap(),
            (true, true)
        );
        assert_eq!(
            file_manager
                .upload_target_exists("existing.txt")
                .await
                .unwrap(),
            (true, false)
        );
        assert_eq!(
            file_manager.upload_target_exists("missing").await.unwrap(),
            (false, false)
        );
    }

    #[tokio::test]
    async fn remote_fingerprint_changes_after_external_write() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator.clone());
        operator.write("shared.txt", "first").await.unwrap();

        let initial = file_manager
            .remote_fingerprint("/shared.txt")
            .await
            .unwrap();
        operator
            .write("shared.txt", "second version")
            .await
            .unwrap();
        let current = file_manager
            .remote_fingerprint("/shared.txt")
            .await
            .unwrap();

        assert!(!initial.matches(&current));
        assert_eq!(current.size, 14);
    }

    #[test]
    fn edit_commit_strategy_matches_supported_backend_primitives() {
        assert_eq!(
            select_edit_commit_strategy(true, true, true, false, false),
            EditCommitStrategy::ConditionalEtag
        );
        assert_eq!(
            select_edit_commit_strategy(false, false, false, false, false),
            EditCommitStrategy::DirectWrite
        );
        assert_eq!(
            select_edit_commit_strategy(false, false, false, false, true),
            EditCommitStrategy::Rename
        );
        assert_eq!(
            select_edit_commit_strategy(false, false, true, true, false),
            EditCommitStrategy::ConditionalCreate
        );
    }

    #[tokio::test]
    async fn replace_from_local_commits_through_a_temporary_remote_path() {
        let (operator, temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator.clone());
        operator.write("shared.txt", "old").await.unwrap();
        let local_path = temp_dir.path().join("edited.txt");
        std::fs::write(&local_path, "new content").unwrap();

        file_manager
            .replace_from_local(&local_path, "/shared.txt", "session-123")
            .await
            .unwrap();

        assert_eq!(
            operator.read("shared.txt").await.unwrap().to_vec(),
            b"new content"
        );
        let entries = operator.list("/").await.unwrap();
        assert!(entries.iter().all(|entry| !entry.name().contains("mpfm")));
    }

    #[tokio::test]
    async fn conditional_replace_preserves_a_newer_remote_version() {
        let (operator, temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator.clone());
        operator.write("shared.txt", "old").await.unwrap();
        let expected = file_manager
            .remote_fingerprint("/shared.txt")
            .await
            .unwrap();
        operator.write("shared.txt", "newer remote").await.unwrap();
        let local_path = temp_dir.path().join("edited.txt");
        std::fs::write(&local_path, "local edit").unwrap();

        let committed = file_manager
            .replace_from_local_if_unchanged(
                &local_path,
                "/shared.txt",
                "session-123",
                Some(&expected),
                Some(b"old"),
                false,
            )
            .await
            .unwrap();

        assert!(!committed);
        assert_eq!(
            operator.read("shared.txt").await.unwrap().to_vec(),
            b"newer remote"
        );
        let entries = operator.list("/").await.unwrap();
        assert!(entries.iter().all(|entry| !entry.name().contains("mpfm")));
    }

    #[tokio::test]
    async fn test_list_files_recursive_simple() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);

        // 设置测试文件
        setup_test_files(&file_manager.operator).await.unwrap();

        // 测试递归列出根目录的所有文件
        let files = file_manager.list_files_recursive("/").await.unwrap();

        println!("Found files: {:?}", files);

        // 验证找到了所有文件
        assert_eq!(files.len(), 5);

        // 验证文件路径
        let mut expected_files = vec![
            "/file1.txt",
            "/file2.txt",
            "/dir1/file3.txt",
            "/dir1/subdir1/file4.txt",
            "/dir2/file5.txt",
        ];
        expected_files.sort();

        let mut actual_files = files.clone();
        actual_files.sort();

        assert_eq!(actual_files, expected_files);
    }

    #[tokio::test]
    async fn test_list_files_recursive_specific_dir() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);

        // 设置测试文件
        setup_test_files(&file_manager.operator).await.unwrap();

        // 测试递归列出特定目录的文件
        let files = file_manager.list_files_recursive("/dir1").await.unwrap();

        println!("Found files in dir1: {:?}", files);

        // 验证找到了 dir1 下的所有文件
        assert_eq!(files.len(), 2);

        let mut expected_files = vec!["/dir1/file3.txt", "/dir1/subdir1/file4.txt"];
        expected_files.sort();

        let mut actual_files = files.clone();
        actual_files.sort();

        assert_eq!(actual_files, expected_files);
    }

    #[tokio::test]
    async fn test_list_files_recursive_empty_dir() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);

        // 只创建空目录
        file_manager.operator.create_dir("empty/").await.unwrap();

        // 测试递归列出空目录
        let files = file_manager.list_files_recursive("/empty").await.unwrap();

        // 空目录应该返回空列表
        assert_eq!(files.len(), 0);
    }

    #[tokio::test]
    async fn test_batch_download_single_file() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);

        // 设置测试文件
        setup_test_files(&file_manager.operator).await.unwrap();

        // 创建临时ZIP文件
        let temp_zip = TempDir::new().unwrap();
        let zip_path = temp_zip.path().join("test.zip");

        // 测试下载单个文件
        let file_paths = vec!["/file1.txt".to_string()];
        let result = file_manager
            .batch_download_as_zip(&file_paths, zip_path.to_str().unwrap())
            .await;

        assert!(result.is_ok());
        assert!(zip_path.exists());
    }

    #[tokio::test]
    async fn test_batch_download_directory() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);

        // 设置测试文件
        setup_test_files(&file_manager.operator).await.unwrap();

        // 创建临时ZIP文件
        let temp_zip = TempDir::new().unwrap();
        let zip_path = temp_zip.path().join("test_dir.zip");

        // 测试下载整个目录
        let file_paths = vec!["/dir1".to_string()];
        let result = file_manager
            .batch_download_as_zip(&file_paths, zip_path.to_str().unwrap())
            .await;

        assert!(result.is_ok());
        assert!(zip_path.exists());

        // 验证ZIP文件大小大于0
        let metadata = std::fs::metadata(&zip_path).unwrap();
        assert!(metadata.len() > 0);
    }

    #[tokio::test]
    async fn test_batch_download_mixed_files_and_dirs() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);

        // 设置测试文件
        setup_test_files(&file_manager.operator).await.unwrap();

        // 创建临时ZIP文件
        let temp_zip = TempDir::new().unwrap();
        let zip_path = temp_zip.path().join("test_mixed.zip");

        // 测试下载混合的文件和目录
        let file_paths = vec![
            "/file1.txt".to_string(),
            "/dir1".to_string(),
            "/file2.txt".to_string(),
        ];
        let result = file_manager
            .batch_download_as_zip(&file_paths, zip_path.to_str().unwrap())
            .await;

        assert!(result.is_ok());
        assert!(zip_path.exists());

        // 验证ZIP文件包含所有期望的文件
        let metadata = std::fs::metadata(&zip_path).unwrap();
        assert!(metadata.len() > 0);
    }

    #[tokio::test]
    async fn test_normalize_path() {
        // 测试路径规范化函数
        assert_eq!(normalize_path("/test/path"), "test/path");
        assert_eq!(normalize_path("test/path"), "test/path");
        assert_eq!(normalize_path("/"), "");
        assert_eq!(normalize_path(""), "");
    }

    #[test]
    fn test_remote_basename() {
        assert_eq!(remote_basename("/a/b/file.txt").unwrap(), "file.txt");
        assert_eq!(remote_basename("/dir1").unwrap(), "dir1");
        assert_eq!(remote_basename("dir1/").unwrap(), "dir1");
        assert_eq!(remote_basename("single").unwrap(), "single");
        // 根路径不应产生名为 "root" 的歧义结果
        assert!(remote_basename("/").is_err());
        assert!(remote_basename("").is_err());
        assert!(remote_basename("//").is_err());
    }

    #[test]
    fn test_join_remote_path_for_copy() {
        assert_eq!(
            join_remote_path_for_copy("/base", "file.txt"),
            "/base/file.txt"
        );
        assert_eq!(
            join_remote_path_for_copy("/base/", "sub/x.txt"),
            "/base/sub/x.txt"
        );
        assert_eq!(join_remote_path_for_copy("/", "file.txt"), "/file.txt");
        assert_eq!(join_remote_path_for_copy("", "file.txt"), "/file.txt");
        // 相对路径前导斜杠应被去除
        assert_eq!(
            join_remote_path_for_copy("/base", "/abs/rel.txt"),
            "/base/abs/rel.txt"
        );
    }

    #[test]
    fn test_relative_path_from_dir() {
        // 标准情况
        assert_eq!(
            relative_path_from_dir("/dir1", "/dir1/file3.txt").unwrap(),
            "file3.txt"
        );
        // 嵌套子目录
        assert_eq!(
            relative_path_from_dir("/dir1", "/dir1/subdir1/file4.txt").unwrap(),
            "subdir1/file4.txt"
        );
        // 前导斜杠不一致（带/不带）
        assert_eq!(
            relative_path_from_dir("dir1", "/dir1/subdir1/file4.txt").unwrap(),
            "subdir1/file4.txt"
        );
        // 文件不在目录下
        assert!(relative_path_from_dir("/dir1", "/dir2/file5.txt").is_err());
        // 仅前缀同名（dir1 vs dir10）不应误判
        assert!(relative_path_from_dir("/dir1", "/dir10/file.txt").is_err());
    }

    #[tokio::test]
    async fn test_copy_remote_file_between_operators_basic() {
        let (src, _src_temp) = create_test_operator().await;
        let (dst, _dst_temp) = create_test_operator().await;
        setup_test_files(&src).await.unwrap();

        let mut calls = 0u32;
        copy_remote_file_between_operators(
            &src,
            &dst,
            "/file1.txt",
            "/file1.txt",
            false,
            |_, _, _| {
                calls += 1;
            },
            None,
        )
        .await
        .unwrap();

        assert!(calls > 0, "进度回调应至少触发一次");
        let content = dst.read("file1.txt").await.unwrap();
        assert_eq!(content.to_vec(), b"content of file1");
    }

    #[tokio::test]
    async fn test_copy_remote_file_between_operators_existing_rejected() {
        let (src, _src_temp) = create_test_operator().await;
        let (dst, _dst_temp) = create_test_operator().await;
        setup_test_files(&src).await.unwrap();
        setup_test_files(&dst).await.unwrap(); // 目标侧已存在 file1.txt

        let result = copy_remote_file_between_operators(
            &src,
            &dst,
            "/file1.txt",
            "/file1.txt",
            false, // 不覆盖
            |_, _, _| {},
            None,
        )
        .await;

        assert!(result.is_err(), "不覆盖时目标已存在应报错");
    }

    #[tokio::test]
    async fn test_copy_remote_file_between_operators_overwrite() {
        let (src, _src_temp) = create_test_operator().await;
        let (dst, _dst_temp) = create_test_operator().await;
        setup_test_files(&src).await.unwrap();
        // 目标侧写入一个旧版本
        dst.write("file1.txt", "old content").await.unwrap();

        copy_remote_file_between_operators(
            &src,
            &dst,
            "/file1.txt",
            "/file1.txt",
            true, // 覆盖
            |_, _, _| {},
            None,
        )
        .await
        .unwrap();

        let content = dst.read("file1.txt").await.unwrap();
        assert_eq!(
            content.to_vec(),
            b"content of file1",
            "覆盖后应为源文件内容"
        );
    }

    #[tokio::test]
    async fn test_copy_remote_file_empty_file() {
        let (src, _src_temp) = create_test_operator().await;
        let (dst, _dst_temp) = create_test_operator().await;
        // 写入空文件
        src.write("empty.txt", "").await.unwrap();

        copy_remote_file_between_operators(
            &src,
            &dst,
            "/empty.txt",
            "/empty.txt",
            false,
            |_, _, _| {},
            None,
        )
        .await
        .unwrap();

        let meta = dst.stat("empty.txt").await.unwrap();
        assert_eq!(meta.content_length(), 0);
    }

    #[tokio::test]
    async fn test_collect_remote_copy_items_file() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);
        setup_test_files(&file_manager.operator).await.unwrap();

        let items = file_manager
            .collect_remote_copy_items(&["/file1.txt".to_string()], "/target")
            .await
            .unwrap();

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "/file1.txt");
        assert_eq!(items[0].1, "/target/file1.txt");
    }

    #[tokio::test]
    async fn test_collect_remote_copy_items_directory() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);
        setup_test_files(&file_manager.operator).await.unwrap();

        let items = file_manager
            .collect_remote_copy_items(&["/dir1".to_string()], "/target")
            .await
            .unwrap();

        // dir1 包含 file3.txt 与 subdir1/file4.txt
        assert_eq!(items.len(), 2);
        let mut dsts: Vec<_> = items.iter().map(|(_, d)| d.as_str()).collect();
        dsts.sort();
        assert_eq!(
            dsts,
            vec!["/target/dir1/file3.txt", "/target/dir1/subdir1/file4.txt"]
        );
    }

    #[tokio::test]
    async fn test_collect_remote_copy_items_multiple_files_and_directory() {
        let (operator, _temp_dir) = create_test_operator().await;
        let file_manager = FileManager::new(operator);
        setup_test_files(&file_manager.operator).await.unwrap();

        let items = file_manager
            .collect_remote_copy_items(
                &[
                    "/file1.txt".to_string(),
                    "/file2.txt".to_string(),
                    "/dir1".to_string(),
                ],
                "/target",
            )
            .await
            .unwrap();

        assert_eq!(items.len(), 4);
        let mut dsts: Vec<_> = items.iter().map(|(_, d)| d.as_str()).collect();
        dsts.sort();
        assert_eq!(
            dsts,
            vec![
                "/target/dir1/file3.txt",
                "/target/dir1/subdir1/file4.txt",
                "/target/file1.txt",
                "/target/file2.txt",
            ]
        );
    }

    #[test]
    fn test_normalize_dir_prefix() {
        assert_eq!(normalize_dir_prefix("/"), "");
        assert_eq!(normalize_dir_prefix(""), "");
        assert_eq!(normalize_dir_prefix("/parent/child"), "parent/child/");
        assert_eq!(normalize_dir_prefix("parent/child/"), "parent/child/");
    }

    #[test]
    fn test_self_referential_dir_prefix_comparison() {
        let prefix = normalize_dir_prefix("parent/child/");
        assert_eq!(prefix, "parent/child/");
        assert_eq!(normalize_dir_prefix("parent/child"), prefix);
        assert_ne!(normalize_dir_prefix("parent/child/grandchild/"), prefix);
        assert_ne!(normalize_dir_prefix("parent/child/file.txt"), prefix);
    }

    #[tokio::test]
    async fn test_copy_remote_file_cancel_during_overwrite_preserves_original() {
        let (src, _src_temp) = create_test_operator().await;
        let (dst, dst_temp) = create_test_operator().await;

        // 源端写入 3 MiB 数据以触发多次流式进度回调
        let payload = vec![b'X'; 3 * 1024 * 1024];
        src.write("big.bin", payload).await.unwrap();
        // 目标端已有重要旧文件
        let original = b"original-precious-content".to_vec();
        dst.write("big.bin", original.clone()).await.unwrap();

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_in_cb = cancel_flag.clone();
        let res = copy_remote_file_between_operators(
            &src,
            &dst,
            "/big.bin",
            "/big.bin",
            true,
            move |_, _, _| {
                cancel_in_cb.store(true, Ordering::Relaxed);
            },
            Some(cancel_flag),
        )
        .await;

        assert!(res.is_err(), "取消复制应返回错误");
        assert!(res.unwrap_err().is_cancelled(), "错误类型应为 Cancelled");

        let preserved = dst.read("big.bin").await.unwrap().to_vec();
        assert_eq!(
            preserved, original,
            "取消覆盖复制后原目标文件内容必须保持完整"
        );

        // 确认没有残留临时文件
        let entries: Vec<String> = std::fs::read_dir(dst_temp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["big.bin".to_string()]);
    }

    #[tokio::test]
    async fn test_list_files_recursive_and_zip_exceeds_1000_files() {
        let (operator, temp_dir) = create_test_operator().await;
        // 顶层 1000 个文件 + 子目录 1 个文件
        for i in 0..1000 {
            let p = temp_dir.path().join(format!("f_{i:04}.txt"));
            std::fs::write(p, format!("v{i}")).unwrap();
        }
        std::fs::create_dir_all(temp_dir.path().join("nested")).unwrap();
        std::fs::write(temp_dir.path().join("nested/deep.txt"), "deep-data").unwrap();

        let fm = FileManager::new(operator);
        let listed = fm.list_files_recursive("/").await.unwrap();
        assert_eq!(listed.len(), 1001);
        assert!(
            listed.iter().any(|p| p == "/nested/deep.txt"),
            "递归遍历超过 1000 个文件后不应漏掉子目录文件"
        );

        let zip_dir = TempDir::new().unwrap();
        let zip_path = zip_dir.path().join("all_1001.zip");
        let summary = fm
            .batch_download_as_zip(&["/".to_string()], zip_path.to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(summary.total, 1001);
        assert_eq!(summary.succeeded, 1001);
        assert_eq!(summary.failed, 0);
        assert!(summary.is_full_success());

        let file = std::fs::File::open(&zip_path).unwrap();
        let archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(archive.len(), 1001);
    }

    #[tokio::test]
    async fn test_batch_download_reports_missing_and_partial_failures() {
        let (operator, _temp_dir) = create_test_operator().await;
        setup_test_files(&operator).await.unwrap();
        let fm = FileManager::new(operator);

        // 1. 全部文件缺失：必须返回错误且不遗留空 ZIP
        let zip_dir = TempDir::new().unwrap();
        let missing_only_zip = zip_dir.path().join("missing_only.zip");
        let err = fm
            .batch_download_as_zip(
                &["/does_not_exist.txt".to_string()],
                missing_only_zip.to_str().unwrap(),
            )
            .await
            .unwrap_err();
        assert!(!err.to_string().is_empty());
        assert!(!missing_only_zip.exists(), "全部失败时不应遗留空 ZIP 文件");

        // 2. 部分成功、部分失败：明确返回成功数、失败数与失败路径
        let partial_zip = zip_dir.path().join("partial.zip");
        let summary = fm
            .batch_download_as_zip(
                &["/file1.txt".to_string(), "/vanished.txt".to_string()],
                partial_zip.to_str().unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(summary.total, 2);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.failed, 1);
        assert!(!summary.is_full_success());
        assert_eq!(summary.failed_paths.len(), 1);
        assert!(partial_zip.exists());

        let file = std::fs::File::open(&partial_zip).unwrap();
        let archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(archive.len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_batch_download_omits_failed_read_entries_from_zip() {
        use std::os::unix::fs::PermissionsExt;

        let (operator, temp_dir) = create_test_operator().await;
        operator.write("good.txt", "good content").await.unwrap();
        operator.write("unreadable.txt", "secret").await.unwrap();

        let unreadable_path = temp_dir.path().join("unreadable.txt");
        std::fs::set_permissions(&unreadable_path, std::fs::Permissions::from_mode(0o000)).unwrap();

        let fm = FileManager::new(operator);
        let zip_dir = TempDir::new().unwrap();
        let out_zip = zip_dir.path().join("out.zip");
        let summary = fm
            .batch_download_as_zip(
                &["/good.txt".to_string(), "/unreadable.txt".to_string()],
                out_zip.to_str().unwrap(),
            )
            .await
            .unwrap();

        // Restore perms so TempDir cleanup succeeds
        let _ = std::fs::set_permissions(&unreadable_path, std::fs::Permissions::from_mode(0o644));

        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.failed_paths, vec!["/unreadable.txt".to_string()]);

        let file = std::fs::File::open(&out_zip).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(
            archive.len(),
            1,
            "failed read entry must NEVER appear as a 0-byte file inside the ZIP"
        );
        assert_eq!(archive.by_index(0).unwrap().name(), "good.txt");
    }

    #[tokio::test]
    async fn test_download_with_progress_streams_chunks() {
        let (operator, _temp_dir) = create_test_operator().await;
        let payload: Vec<u8> = (0..(2 * 1024 * 1024 + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        operator.write("stream.bin", payload.clone()).await.unwrap();

        let fm = FileManager::new(operator);
        let out_dir = TempDir::new().unwrap();
        let out_path = out_dir.path().join("stream.bin");

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_cb = calls.clone();
        let last_seen = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let last_cb = last_seen.clone();

        fm.download_with_progress("/stream.bin", &out_path, move |done, total| {
            calls_cb.fetch_add(1, Ordering::Relaxed);
            assert!(done <= total);
            let prev = last_cb.swap(done, Ordering::Relaxed);
            assert!(done >= prev);
        })
        .await
        .unwrap();

        assert!(
            calls.load(Ordering::Relaxed) >= 2,
            "流式下载应分块触发多次进度回调"
        );
        assert_eq!(std::fs::read(&out_path).unwrap(), payload);
    }

    #[tokio::test]
    async fn test_fs_list_stream_preserves_unknown_metadata_and_enriches() {
        let (operator, _temp_dir) = create_test_operator().await;
        operator.write("a.txt", "hello").await.unwrap();
        operator.write("b.txt", "world 12345").await.unwrap();
        operator.write("c.txt", "xyz").await.unwrap();

        let fm = FileManager::new(operator);
        assert!(!fm.list_provides_full_metadata());

        let raw = fm
            .list_stream_batches("/", 50, None, |_, _| true)
            .await
            .unwrap();
        assert_eq!(raw.len(), 3);
        for item in &raw {
            assert!(
                item.size.is_none(),
                "FS 列表未 stat 前不应伪造 Some(0): {:?}",
                item
            );
            assert!(item.modified.is_none());
        }

        let enriched = fm.enrich_file_infos_metadata(raw).await;
        let sizes: std::collections::HashMap<String, u64> = enriched
            .iter()
            .map(|f| (f.name.clone(), f.size.expect("stat 后应有真实大小")))
            .collect();
        assert_eq!(sizes.get("a.txt"), Some(&5));
        assert_eq!(sizes.get("b.txt"), Some(&11));
        assert_eq!(sizes.get("c.txt"), Some(&3));
        assert!(enriched.iter().all(|f| f.modified.is_some()));
    }

    #[tokio::test]
    async fn test_concurrent_download_resumes_from_checkpoint_and_supports_cancel() {
        let (operator, _temp_dir) = create_test_operator().await;
        let payload: Vec<u8> = (0..(512 * 1024 + 77)).map(|i| (i % 239) as u8).collect();
        operator.write("large.bin", payload.clone()).await.unwrap();

        let fm = FileManager::new(operator);
        let out_dir = TempDir::new().unwrap();
        let target = out_dir.path().join("large.bin");

        let chunk_size: u64 = 128 * 1024;
        let (part_path, meta_path) = resumable_download_paths(&target);
        let mut partial = vec![0u8; payload.len()];
        partial[..(2 * chunk_size as usize)].copy_from_slice(&payload[..(2 * chunk_size as usize)]);
        std::fs::write(&part_path, &partial).unwrap();
        save_download_checkpoint(
            &meta_path,
            &DownloadCheckpoint {
                remote_path: "large.bin".to_string(),
                total_size: payload.len() as u64,
                etag: None,
                chunk_size,
                completed_chunks: vec![0, 1],
            },
        );

        let mut first_reported: Option<u64> = None;
        fm.download_with_options(
            "/large.bin",
            &target,
            |done, _total| {
                if first_reported.is_none() {
                    first_reported = Some(done);
                }
            },
            None,
            64 * 1024,
            chunk_size,
            4,
        )
        .await
        .unwrap();

        assert_eq!(
            first_reported,
            Some(2 * chunk_size),
            "must resume from already completed chunks"
        );
        assert_eq!(std::fs::read(&target).unwrap(), payload);
        assert!(
            !meta_path.exists(),
            "checkpoint meta must be removed on completion"
        );

        let cancel_target = out_dir.path().join("cancelled.bin");
        let cancel = Arc::new(AtomicBool::new(true));
        let err = fm
            .download_with_options(
                "/large.bin",
                &cancel_target,
                |_, _| {},
                Some(cancel),
                64 * 1024,
                chunk_size,
                4,
            )
            .await
            .unwrap_err();
        assert!(err.is_cancelled());
        assert!(!cancel_target.exists());
    }
}
