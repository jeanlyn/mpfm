//! 自研纯 Rust 异步 HTTP/1.1 WebDAV Loopback 后端（RFC 4918）。
//!
//! - Windows 默认后端：零 WinFsp SDK 编译依赖，配合系统自带 `net use <Drive>: http://127.0.0.1:<port>/`
//!   即可在 Windows 资源管理器中映射为本地盘符（如 `M:\`），同时支持 `Range` 断点/流式读与 Office/Explorer 锁令牌。
//! - 同样可在 macOS (`mount_webdav`) 或调试模式下作为备选后端运行。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use log::{debug, info, warn};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::core::error::{Error, Result};
use crate::core::mount_config::MountBackendKind;
use crate::mount::backend::{spawn_background_flusher, RunningMount};
use crate::mount::vfs::path_norm::{normalize_vfs_path, split_vfs_parent};
use crate::mount::vfs::{VfsAttr, VfsEngine, VfsError, VfsNodeKind};

/// 流式 PUT 写入块大小（512 KiB），支持任意 GB 级文件零内存峰值上传
const PUT_STREAM_BUF_BYTES: usize = 512 * 1024;
/// 非 PUT 请求（如 PROPFIND/LOCK XML）最大可选请求体大小
const MAX_CONTROL_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyMode {
    Empty,
    Fixed(u64),
    Chunked,
}

struct HttpHead {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body_mode: BodyMode,
}

enum HttpReadError {
    Io(std::io::Error),
    Status(u16, &'static str),
}

async fn read_http_head<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> std::result::Result<Option<HttpHead>, HttpReadError> {
    let mut request_line = String::new();
    let n = reader
        .read_line(&mut request_line)
        .await
        .map_err(HttpReadError::Io)?;
    if n == 0 {
        return Ok(None);
    }
    let trimmed = request_line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let mut parts = trimmed.split_whitespace();
    let method = parts.next().unwrap_or("").to_uppercase();
    let target = parts.next().unwrap_or("/").to_string();

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(HttpReadError::Io)?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let body_mode = if let Some(te_raw) = headers.get("transfer-encoding") {
        let codings: Vec<String> = te_raw
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if codings.len() == 1 && codings[0] == "chunked" {
            BodyMode::Chunked
        } else {
            return Err(HttpReadError::Status(501, "Not Implemented"));
        }
    } else if let Some(cl_raw) = headers.get("content-length") {
        let content_len: u64 = cl_raw
            .trim()
            .parse()
            .map_err(|_| HttpReadError::Status(400, "Bad Request"))?;
        if content_len == 0 {
            BodyMode::Empty
        } else {
            BodyMode::Fixed(content_len)
        }
    } else {
        BodyMode::Empty
    };

    Ok(Some(HttpHead {
        method,
        target,
        headers,
        body_mode,
    }))
}

async fn stream_put_body_to_vfs<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    body_mode: BodyMode,
    vfs: &VfsEngine,
    ino: u64,
) -> std::result::Result<(), HttpReadError> {
    let mut offset: u64 = 0;
    let mut buf = vec![0u8; PUT_STREAM_BUF_BYTES];

    match body_mode {
        BodyMode::Empty => Ok(()),
        BodyMode::Fixed(mut remaining) => {
            while remaining > 0 {
                let to_read = remaining.min(buf.len() as u64) as usize;
                let n = reader
                    .read(&mut buf[..to_read])
                    .await
                    .map_err(HttpReadError::Io)?;
                if n == 0 {
                    // 客户端未发完 Content-Length 即断连：绝不提交残缺文件
                    return Err(HttpReadError::Status(400, "Bad Request"));
                }
                vfs.write(ino, offset, &buf[..n]).await.map_err(|e| {
                    let (code, reason) = vfs_err_to_http(&e);
                    HttpReadError::Status(code, reason)
                })?;
                offset = offset.saturating_add(n as u64);
                remaining -= n as u64;
            }
            Ok(())
        }
        BodyMode::Chunked => loop {
            let mut size_line = String::new();
            let n = reader
                .read_line(&mut size_line)
                .await
                .map_err(HttpReadError::Io)?;
            if n == 0 {
                return Err(HttpReadError::Status(400, "Bad Request"));
            }
            let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
            let mut chunk_remaining = u64::from_str_radix(size_hex, 16)
                .map_err(|_| HttpReadError::Status(400, "Bad Request"))?;
            if chunk_remaining == 0 {
                // 读取可选 trailer 行直到空行
                loop {
                    let mut trailer = String::new();
                    let r = reader
                        .read_line(&mut trailer)
                        .await
                        .map_err(HttpReadError::Io)?;
                    if r == 0 || trailer == "\r\n" || trailer == "\n" {
                        break;
                    }
                }
                return Ok(());
            }
            while chunk_remaining > 0 {
                let to_read = chunk_remaining.min(buf.len() as u64) as usize;
                let r = reader
                    .read(&mut buf[..to_read])
                    .await
                    .map_err(HttpReadError::Io)?;
                if r == 0 {
                    return Err(HttpReadError::Status(400, "Bad Request"));
                }
                vfs.write(ino, offset, &buf[..r]).await.map_err(|e| {
                    let (code, reason) = vfs_err_to_http(&e);
                    HttpReadError::Status(code, reason)
                })?;
                offset = offset.saturating_add(r as u64);
                chunk_remaining -= r as u64;
            }
            // 消耗每个 chunk 后的 CRLF
            let mut crlf = String::new();
            let r = reader
                .read_line(&mut crlf)
                .await
                .map_err(HttpReadError::Io)?;
            if r == 0 || (crlf != "\r\n" && crlf != "\n") {
                return Err(HttpReadError::Status(400, "Bad Request"));
            }
        },
    }
}

async fn drain_control_body<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    body_mode: BodyMode,
) -> std::result::Result<(), HttpReadError> {
    match body_mode {
        BodyMode::Empty => Ok(()),
        BodyMode::Fixed(len) => {
            if len > MAX_CONTROL_BODY_BYTES as u64 {
                return Err(HttpReadError::Status(413, "Payload Too Large"));
            }
            let mut remaining = len as usize;
            let mut sink = [0u8; 8192];
            while remaining > 0 {
                let to_read = remaining.min(sink.len());
                let n = reader
                    .read(&mut sink[..to_read])
                    .await
                    .map_err(HttpReadError::Io)?;
                if n == 0 {
                    break;
                }
                remaining -= n;
            }
            Ok(())
        }
        BodyMode::Chunked => {
            let mut total = 0usize;
            let mut sink = [0u8; 8192];
            loop {
                let mut size_line = String::new();
                let n = reader
                    .read_line(&mut size_line)
                    .await
                    .map_err(HttpReadError::Io)?;
                if n == 0 {
                    return Err(HttpReadError::Status(400, "Bad Request"));
                }
                let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
                let mut chunk_len = usize::from_str_radix(size_hex, 16)
                    .map_err(|_| HttpReadError::Status(400, "Bad Request"))?;
                if chunk_len == 0 {
                    loop {
                        let mut trailer = String::new();
                        let r = reader
                            .read_line(&mut trailer)
                            .await
                            .map_err(HttpReadError::Io)?;
                        if r == 0 || trailer == "\r\n" || trailer == "\n" {
                            break;
                        }
                    }
                    return Ok(());
                }
                total = total.saturating_add(chunk_len);
                if total > MAX_CONTROL_BODY_BYTES {
                    return Err(HttpReadError::Status(413, "Payload Too Large"));
                }
                while chunk_len > 0 {
                    let to_read = chunk_len.min(sink.len());
                    let r = reader
                        .read(&mut sink[..to_read])
                        .await
                        .map_err(HttpReadError::Io)?;
                    if r == 0 {
                        return Err(HttpReadError::Status(400, "Bad Request"));
                    }
                    chunk_len -= r;
                }
                let mut crlf = String::new();
                let r = reader
                    .read_line(&mut crlf)
                    .await
                    .map_err(HttpReadError::Io)?;
                if r == 0 || (crlf != "\r\n" && crlf != "\n") {
                    return Err(HttpReadError::Status(400, "Bad Request"));
                }
            }
        }
    }
}

async fn write_http_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, String)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        status,
        reason,
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        writer.write_all(body).await?;
    }
    writer.flush().await
}

fn strip_secret_prefix<'a>(decoded_path: &'a str, secret_token: &str) -> Option<&'a str> {
    if secret_token.is_empty() {
        return Some(decoded_path);
    }
    let expected = format!("/{}", secret_token);
    if decoded_path == expected {
        Some("/")
    } else if let Some(rest) = decoded_path.strip_prefix(&format!("{}/", expected)) {
        // 返回以 `/` 开头的相对路径
        let offset = expected.len();
        let _ = rest;
        Some(&decoded_path[offset..])
    } else {
        None
    }
}

pub async fn handle_webdav_stream<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    vfs: Arc<VfsEngine>,
    secret_token: Arc<String>,
) {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    let req = match read_http_head(&mut reader).await {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err(HttpReadError::Status(code, reason)) => {
            let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
            return;
        }
        Err(HttpReadError::Io(err)) => {
            debug!("WebDAV 读取请求头失败: {}", err);
            return;
        }
    };

    let decoded_path = decode_url_path(&req.target);
    let Some(stripped_path) = strip_secret_prefix(&decoded_path, &secret_token) else {
        let _ = write_http_response(&mut write_half, 403, "Forbidden", &[], &[]).await;
        return;
    };
    let vfs_path = match normalize_vfs_path(stripped_path) {
        Some(p) => p,
        None => {
            let _ = write_http_response(&mut write_half, 400, "Bad Request", &[], b"Invalid path")
                .await;
            return;
        }
    };

    if req.method != "PUT" {
        if let Err(err) = drain_control_body(&mut reader, req.body_mode).await {
            match err {
                HttpReadError::Status(code, reason) => {
                    let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                }
                HttpReadError::Io(e) => {
                    debug!("WebDAV 读取控制请求体失败: {}", e);
                }
            }
            return;
        }
    }

    match req.method.as_str() {
        "OPTIONS" => {
            let allow = if vfs.is_read_only() {
                "OPTIONS, GET, HEAD, PROPFIND"
            } else {
                "OPTIONS, GET, HEAD, PROPFIND, PUT, DELETE, MKCOL, MOVE, LOCK, UNLOCK"
            };
            let headers = vec![
                ("DAV", "1, 2".to_string()),
                ("MS-Author-Via", "DAV".to_string()),
                ("Allow", allow.to_string()),
                ("Accept-Ranges", "bytes".to_string()),
            ];
            let _ = write_http_response(&mut write_half, 200, "OK", &headers, &[]).await;
        }
        "PROPFIND" => {
            let depth = req.headers.get("depth").map(|s| s.trim()).unwrap_or("1");
            let attr = match vfs.getattr_by_path(&vfs_path).await {
                Ok(a) => a,
                Err(e) => {
                    let (code, reason) = vfs_err_to_http(&e);
                    let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                    return;
                }
            };

            let mut xml = String::from(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">",
            );
            append_propfind_item(&mut xml, &secret_token, &vfs_path, &attr);

            if attr.kind == VfsNodeKind::Directory && depth != "0" {
                if let Ok(entries) = vfs.readdir(attr.ino).await {
                    for entry in entries.iter() {
                        let child_path = if vfs_path == "/" {
                            format!("/{}", entry.name)
                        } else {
                            format!("{}/{}", vfs_path, entry.name)
                        };
                        append_propfind_item(&mut xml, &secret_token, &child_path, &entry.attr);
                    }
                }
            }
            xml.push_str("</D:multistatus>");
            let headers = vec![("Content-Type", "application/xml; charset=utf-8".to_string())];
            let _ = write_http_response(
                &mut write_half,
                207,
                "Multi-Status",
                &headers,
                xml.as_bytes(),
            )
            .await;
        }
        "HEAD" | "GET" => {
            let attr = match vfs.getattr_by_path(&vfs_path).await {
                Ok(a) => a,
                Err(e) => {
                    let (code, reason) = vfs_err_to_http(&e);
                    let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                    return;
                }
            };
            if attr.kind == VfsNodeKind::Directory {
                let _ = write_http_response(&mut write_half, 200, "OK", &[], &[]).await;
                return;
            }
            let total = attr.size;
            let (start, end, partial) = match req
                .headers
                .get("range")
                .and_then(|r| parse_byte_range(r, total))
            {
                Some((s, e)) => (s, e, true),
                None => (0, total.saturating_sub(1), false),
            };
            let len = if total == 0 {
                0
            } else {
                end.saturating_sub(start).saturating_add(1)
            };

            let mut headers = vec![
                ("Accept-Ranges", "bytes".to_string()),
                ("Last-Modified", format_http_date(attr.mtime_secs)),
            ];
            if let Some(etag) = &attr.etag {
                headers.push(("ETag", format!("\"{}\"", etag.trim_matches('"'))));
            }
            if partial {
                headers.push((
                    "Content-Range",
                    format!("bytes {}-{}/{}", start, end, total),
                ));
            }

            if req.method == "HEAD" || len == 0 {
                let _ = write_http_response(
                    &mut write_half,
                    if partial { 206 } else { 200 },
                    if partial { "Partial Content" } else { "OK" },
                    &headers,
                    &[],
                )
                .await;
                return;
            }

            // 分块读取响应体，避免大文件一次性撑爆内存
            let status_line = if partial {
                "HTTP/1.1 206 Partial Content\r\n"
            } else {
                "HTTP/1.1 200 OK\r\n"
            };
            let mut head = format!(
                "{}Content-Length: {}\r\nConnection: close\r\n",
                status_line, len
            );
            for (k, v) in &headers {
                head.push_str(k);
                head.push_str(": ");
                head.push_str(v);
                head.push_str("\r\n");
            }
            head.push_str("\r\n");
            if write_half.write_all(head.as_bytes()).await.is_err() {
                return;
            }

            let mut cur = start;
            let mut remaining = len;
            while remaining > 0 {
                let chunk_len = remaining.min(512 * 1024) as u32;
                match vfs.read(attr.ino, cur, chunk_len).await {
                    Ok((data, eof)) => {
                        if data.is_empty() {
                            break;
                        }
                        if write_half.write_all(&data).await.is_err() {
                            break;
                        }
                        cur += data.len() as u64;
                        remaining = remaining.saturating_sub(data.len() as u64);
                        if eof {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = write_half.flush().await;
        }
        "PUT" => {
            if vfs.is_read_only() {
                let _ = write_http_response(&mut write_half, 403, "Forbidden", &[], &[]).await;
                return;
            }
            let (parent_path, name) = split_vfs_parent(&vfs_path);
            let parent_ino = match vfs.inode_of_path(&parent_path) {
                Ok(i) => i,
                Err(_) => {
                    let _ = write_http_response(&mut write_half, 409, "Conflict", &[], &[]).await;
                    return;
                }
            };
            let created = match vfs.create_file(parent_ino, &name).await {
                Ok(a) => a,
                Err(e) => {
                    let (code, reason) = vfs_err_to_http(&e);
                    let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                    return;
                }
            };
            if req
                .headers
                .get("expect")
                .map(|v| v.to_ascii_lowercase().contains("100-continue"))
                .unwrap_or(false)
                && write_half
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .await
                    .is_err()
            {
                vfs.discard_uncommitted(created.ino);
                return;
            }
            if let Err(err) =
                stream_put_body_to_vfs(&mut reader, req.body_mode, &vfs, created.ino).await
            {
                // 中途断连或帧解析错误：丢弃残缺暂存，保护远端原文件不被后续后台刷盘覆盖
                vfs.discard_uncommitted(created.ino);
                match err {
                    HttpReadError::Status(code, reason) => {
                        let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                    }
                    HttpReadError::Io(e) => {
                        debug!("WebDAV 流式 PUT 写入中断: {}", e);
                    }
                }
                return;
            }
            if let Err(e) = vfs.commit(created.ino).await {
                let (code, reason) = vfs_err_to_http(&e);
                let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                return;
            }
            let _ = write_http_response(&mut write_half, 201, "Created", &[], &[]).await;
        }
        "MKCOL" => {
            if vfs.is_read_only() {
                let _ = write_http_response(&mut write_half, 403, "Forbidden", &[], &[]).await;
                return;
            }
            let (parent_path, name) = split_vfs_parent(&vfs_path);
            let parent_ino = match vfs.inode_of_path(&parent_path) {
                Ok(i) => i,
                Err(_) => {
                    let _ = write_http_response(&mut write_half, 409, "Conflict", &[], &[]).await;
                    return;
                }
            };
            match vfs.mkdir(parent_ino, &name).await {
                Ok(_) => {
                    let _ = write_http_response(&mut write_half, 201, "Created", &[], &[]).await;
                }
                Err(e) => {
                    let (code, reason) = vfs_err_to_http(&e);
                    let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                }
            }
        }
        "DELETE" => {
            if vfs.is_read_only() {
                let _ = write_http_response(&mut write_half, 403, "Forbidden", &[], &[]).await;
                return;
            }
            let attr = match vfs.getattr_by_path(&vfs_path).await {
                Ok(a) => a,
                Err(e) => {
                    let (code, reason) = vfs_err_to_http(&e);
                    let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                    return;
                }
            };
            let (parent_path, name) = split_vfs_parent(&vfs_path);
            let Ok(parent_ino) = vfs.inode_of_path(&parent_path) else {
                let _ = write_http_response(&mut write_half, 404, "Not Found", &[], &[]).await;
                return;
            };
            let res = if attr.kind == VfsNodeKind::Directory {
                vfs.rmdir(parent_ino, &name).await
            } else {
                vfs.remove_file(parent_ino, &name).await
            };
            match res {
                Ok(()) => {
                    let _ = write_http_response(&mut write_half, 204, "No Content", &[], &[]).await;
                }
                Err(e) => {
                    let (code, reason) = vfs_err_to_http(&e);
                    let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                }
            }
        }
        "MOVE" => {
            if vfs.is_read_only() {
                let _ = write_http_response(&mut write_half, 403, "Forbidden", &[], &[]).await;
                return;
            }
            let Some(dest_raw) = req.headers.get("destination") else {
                let _ = write_http_response(&mut write_half, 400, "Bad Request", &[], &[]).await;
                return;
            };
            let dest_path = extract_destination_path(dest_raw);
            let Some(stripped_dest) = strip_secret_prefix(&dest_path, &secret_token) else {
                let _ = write_http_response(&mut write_half, 403, "Forbidden", &[], &[]).await;
                return;
            };
            let Some(dest_norm) = normalize_vfs_path(stripped_dest) else {
                let _ = write_http_response(&mut write_half, 400, "Bad Request", &[], &[]).await;
                return;
            };
            let (from_parent, from_name) = split_vfs_parent(&vfs_path);
            let (to_parent, to_name) = split_vfs_parent(&dest_norm);
            let (Ok(fp_ino), Ok(tp_ino)) = (
                vfs.inode_of_path(&from_parent),
                vfs.inode_of_path(&to_parent),
            ) else {
                let _ = write_http_response(&mut write_half, 409, "Conflict", &[], &[]).await;
                return;
            };
            match vfs.rename(fp_ino, &from_name, tp_ino, &to_name).await {
                Ok(()) => {
                    let _ = write_http_response(&mut write_half, 201, "Created", &[], &[]).await;
                }
                Err(e) => {
                    let (code, reason) = vfs_err_to_http(&e);
                    let _ = write_http_response(&mut write_half, code, reason, &[], &[]).await;
                }
            }
        }
        "LOCK" => {
            if vfs.is_read_only() {
                let _ = write_http_response(&mut write_half, 403, "Forbidden", &[], &[]).await;
                return;
            }
            let token = format!("urn:uuid:{}", Uuid::new_v4());
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth><D:timeout>Second-600</D:timeout><D:locktoken><D:href>{}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>",
                token
            );
            let headers = vec![
                ("Lock-Token", format!("<{}>", token)),
                ("Content-Type", "application/xml; charset=utf-8".to_string()),
            ];
            let _ = write_http_response(&mut write_half, 200, "OK", &headers, xml.as_bytes()).await;
        }
        "UNLOCK" => {
            let _ = write_http_response(&mut write_half, 204, "No Content", &[], &[]).await;
        }
        _ => {
            let _ = write_http_response(&mut write_half, 405, "Method Not Allowed", &[], &[]).await;
        }
    }
}

fn append_propfind_item(xml: &mut String, secret_token: &str, vfs_path: &str, attr: &VfsAttr) {
    let is_dir = attr.kind == VfsNodeKind::Directory;
    let rel_href = encode_url_path(vfs_path, is_dir);
    let href = if secret_token.is_empty() {
        rel_href
    } else if rel_href == "/" {
        format!("/{}/", secret_token)
    } else {
        format!("/{}{}", secret_token, rel_href)
    };
    let modified = format_http_date(attr.mtime_secs);
    xml.push_str("<D:response><D:href>");
    xml.push_str(&escape_xml(&href));
    xml.push_str("</D:href><D:propstat><D:prop>");
    if is_dir {
        xml.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
    } else {
        xml.push_str("<D:resourcetype/>");
        xml.push_str(&format!(
            "<D:getcontentlength>{}</D:getcontentlength>",
            attr.size
        ));
    }
    xml.push_str(&format!(
        "<D:getlastmodified>{}</D:getlastmodified>",
        modified
    ));
    if let Some(etag) = &attr.etag {
        xml.push_str(&format!(
            "<D:getetag>\"{}\"</D:getetag>",
            escape_xml(etag.trim_matches('"'))
        ));
    }
    xml.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
}

fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (s_str, e_str) = first.split_once('-')?;
    if s_str.is_empty() {
        let suffix: u64 = e_str.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s_str.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e_str.is_empty() {
        total - 1
    } else {
        e_str.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn format_http_date(unix_secs: u64) -> String {
    DateTime::<Utc>::from_timestamp(unix_secs as i64, 0)
        .unwrap_or_else(Utc::now)
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn decode_url_path(target: &str) -> String {
    let path_only = target.split('?').next().unwrap_or(target);
    let bytes = path_only.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode_url_path(vfs_path: &str, is_dir: bool) -> String {
    if vfs_path == "/" {
        return "/".to_string();
    }
    let mut out = String::new();
    for seg in vfs_path.trim_matches('/').split('/') {
        out.push('/');
        for b in seg.as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(*b as char);
            } else {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    if is_dir && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn extract_destination_path(dest: &str) -> String {
    let trimmed = dest.trim();
    if let Some(idx) = trimmed.find("://") {
        let after_scheme = &trimmed[idx + 3..];
        if let Some(slash) = after_scheme.find('/') {
            return decode_url_path(&after_scheme[slash..]);
        }
        return "/".to_string();
    }
    decode_url_path(trimmed)
}

fn vfs_err_to_http(err: &VfsError) -> (u16, &'static str) {
    match err {
        VfsError::NotFound => (404, "Not Found"),
        VfsError::ReadOnly | VfsError::PermissionDenied => (403, "Forbidden"),
        VfsError::AlreadyExists | VfsError::NotEmpty | VfsError::IsDir | VfsError::NotDir => {
            (409, "Conflict")
        }
        VfsError::InvalidInput(_) => (400, "Bad Request"),
        VfsError::StaleHandle => (410, "Gone"),
        VfsError::Io(_) => (500, "Internal Server Error"),
    }
}

/// Windows 平台检测是否安装了 WinFsp（用于诊断与后续引擎状态展示）
pub fn detect_winfsp_installed() -> bool {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        hklm.open_subkey("SOFTWARE\\WinFsp").is_ok()
            || hklm.open_subkey("SOFTWARE\\WOW6432Node\\WinFsp").is_ok()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Windows 自动挑选一个空闲盘符（优先 M:..Z:）
#[cfg(target_os = "windows")]
pub fn pick_free_windows_drive() -> Result<PathBuf> {
    for letter in b'M'..=b'Z' {
        let drive = format!("{}:", letter as char);
        let probe = format!("{}\\", drive);
        if !Path::new(&probe).exists() {
            return Ok(PathBuf::from(drive));
        }
    }
    for letter in b'D'..=b'L' {
        let drive = format!("{}:", letter as char);
        let probe = format!("{}\\", drive);
        if !Path::new(&probe).exists() {
            return Ok(PathBuf::from(drive));
        }
    }
    Err(Error::new_config("没有可用的空闲 Windows 盘符"))
}

pub async fn start_webdav_loopback_server(
    vfs: Arc<VfsEngine>,
) -> Result<(
    u16,
    String,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
)> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| Error::new_io(&format!("绑定本地 WebDAV 端口失败: {}", e)))?;
    let port = listener
        .local_addr()
        .map_err(|e| Error::new_io(&format!("获取本地 WebDAV 端口失败: {}", e)))?
        .port();
    let secret_token = Arc::new(Uuid::new_v4().simple().to_string());
    let token_out = (*secret_token).clone();
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let task = tokio::spawn(async move {
        info!("WebDAV Loopback 服务已监听 127.0.0.1:{}", port);
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    info!("WebDAV Loopback 服务 (127.0.0.1:{}) 已关闭", port);
                    break;
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, peer)) => {
                            if !peer.ip().is_loopback() {
                                warn!("拒绝非本机环回 WebDAV 连接: {}", peer);
                                continue;
                            }
                            let _ = stream.set_nodelay(true);
                            let v = vfs.clone();
                            let tok = secret_token.clone();
                            tokio::spawn(async move {
                                handle_webdav_stream(stream, v, tok).await;
                            });
                        }
                        Err(err) => {
                            warn!("WebDAV accept 失败: {}", err);
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    });

    Ok((port, token_out, shutdown_tx, task))
}

pub async fn mount_webdav_loopback(
    vfs: Arc<VfsEngine>,
    mount_point: PathBuf,
    created_mount_dir: bool,
) -> Result<RunningMount> {
    let (port, secret_token, shutdown_tx, server_task) =
        start_webdav_loopback_server(vfs.clone()).await?;
    let (flusher_stop_tx, flusher_task) = spawn_background_flusher(vfs);

    let mount_res = invoke_os_mount_webdav(port, &secret_token, &mount_point);
    if let Err(err) = mount_res {
        let _ = shutdown_tx.send(());
        let _ = flusher_stop_tx.send(());
        let _ = flusher_task.await;
        let _ = server_task.await;
        return Err(err);
    }

    let mp_for_unmount = mount_point.clone();
    let unmount_fn = Box::new(move |force: bool| invoke_os_unmount_webdav(&mp_for_unmount, force));

    Ok(RunningMount::new(
        MountBackendKind::WebDavLoopback,
        mount_point,
        created_mount_dir,
        Some(port),
        shutdown_tx,
        flusher_stop_tx,
        unmount_fn,
        server_task,
        flusher_task,
    ))
}

fn invoke_os_mount_webdav(port: u16, secret_token: &str, mount_point: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        let drive = mount_point
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        let url = format!("http://127.0.0.1:{}/{}/", port, secret_token);
        info!("执行 Windows net use 挂载盘符 {}", drive);
        let output = Command::new("net")
            .args(["use", &drive, &url])
            .output()
            .map_err(|e| Error::new_io(&format!("调用 net use 失败: {}", e)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::new_io(&format!(
                "Windows WebDAV 挂载失败（请确认 WebClient 服务已启动）: {}",
                stderr.trim()
            )));
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        use std::process::Command;
        let url = format!("http://127.0.0.1:{}/{}/", port, secret_token);
        let mp = mount_point.to_string_lossy().into_owned();
        let vol_name = mount_point
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("MPFM");
        let output = Command::new("/sbin/mount_webdav")
            .args(["-v", vol_name, &url, &mp])
            .output()
            .map_err(|e| Error::new_io(&format!("调用 mount_webdav 失败: {}", e)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::new_io(&format!(
                "mount_webdav 失败: {}",
                stderr.trim()
            )));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (port, secret_token, mount_point);
        Err(Error::new_config(
            "当前平台不支持直接挂载 WebDAV 后端，请使用默认 FUSE 后端",
        ))
    }
}

pub fn invoke_os_unmount_webdav(mount_point: &Path, force: bool) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        let drive = mount_point
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        let mut cmd = Command::new("net");
        cmd.args(["use", &drive, "/delete"]);
        if force {
            cmd.arg("/y");
        }
        let output = cmd
            .output()
            .map_err(|e| Error::new_io(&format!("执行 net use /delete 失败: {}", e)))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(Error::new_io(&format!(
            "卸载盘符 {} 失败: {}",
            drive, stderr
        )))
    }

    #[cfg(target_os = "macos")]
    {
        crate::mount::backend::nfs_loopback::invoke_os_unmount_nfs(mount_point, force)
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (mount_point, force);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::protocol_profile::MountProtocolProfile;
    use crate::mount::vfs::VfsConfig;
    use opendal::services::Fs;
    use opendal::Operator;
    use std::time::Duration;
    use tempfile::TempDir;

    async fn http_call(vfs: Arc<VfsEngine>, token: &str, raw_req: &[u8]) -> String {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(handle_webdav_stream(
            server,
            vfs,
            Arc::new(token.to_string()),
        ));
        client.write_all(raw_req).await.unwrap();
        client.shutdown().await.unwrap();
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).await.unwrap();
        let _ = srv.await;
        String::from_utf8_lossy(&resp).into_owned()
    }

    #[tokio::test]
    async fn webdav_handles_options_propfind_range_get_and_ro_put_rejection() {
        let remote = TempDir::new().unwrap();
        std::fs::write(remote.path().join("中文文档.txt"), b"0123456789ABCDEF").unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = Arc::new(VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "dav-test".to_string(),
                sub_prefix: "/".to_string(),
                read_only: true,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                read_cache_max_bytes: 4 * 1024 * 1024,
                read_cache_dir: None,
                write_spool_dir: None,
                profile: MountProtocolProfile::for_test_backend(),
            },
        ));
        let tok = "sec123";

        // Missing/wrong secret token is rejected with 403 Forbidden
        let unauth = http_call(
            vfs.clone(),
            tok,
            b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(unauth.contains("403 Forbidden"));

        let opt = http_call(
            vfs.clone(),
            tok,
            b"OPTIONS /sec123/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(opt.contains("200 OK"));
        assert!(opt.contains("MS-Author-Via: DAV"));

        let pf = http_call(
            vfs.clone(),
            tok,
            b"PROPFIND /sec123/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\n\r\n",
        )
        .await;
        assert!(pf.contains("207 Multi-Status"));
        assert!(pf.contains("/sec123/%E4%B8%AD%E6%96%87%E6%96%87%E6%A1%A3.txt"));

        let get = http_call(
            vfs.clone(),
            tok,
            b"GET /sec123/%E4%B8%AD%E6%96%87%E6%96%87%E6%A1%A3.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=10-15\r\n\r\n",
        )
        .await;
        assert!(get.contains("206 Partial Content"));
        assert!(get.contains("Content-Range: bytes 10-15/16"));
        assert!(get.ends_with("ABCDEF"));

        // Read-only rejects PUT with 403 Forbidden
        let put = http_call(
            vfs.clone(),
            tok,
            b"PUT /sec123/new.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 4\r\n\r\ntest",
        )
        .await;
        assert!(put.contains("403 Forbidden"));
    }

    #[tokio::test]
    async fn webdav_chunked_put_preserves_full_payload_and_bad_headers_do_not_truncate() {
        let remote = TempDir::new().unwrap();
        let spool = TempDir::new().unwrap();
        std::fs::write(remote.path().join("important.txt"), b"keep-me").unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = Arc::new(VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "dav-rw".to_string(),
                sub_prefix: "/".to_string(),
                read_only: false,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                read_cache_max_bytes: 4 * 1024 * 1024,
                read_cache_dir: None,
                write_spool_dir: Some(spool.path().to_path_buf()),
                profile: MountProtocolProfile::for_test_backend(),
            },
        ));
        let tok = "tok99";

        // 1. Malformed Content-Length returns 400 and MUST NOT truncate existing file
        let bad_cl = http_call(
            vfs.clone(),
            tok,
            b"PUT /tok99/important.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: nope\r\n\r\n",
        )
        .await;
        assert!(bad_cl.contains("400 Bad Request"));
        assert_eq!(
            std::fs::read(remote.path().join("important.txt")).unwrap(),
            b"keep-me"
        );

        // 2. Chunked Transfer-Encoding uploads complete data instead of truncating to 0 bytes
        let chunked_req = b"PUT /tok99/important.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let resp = http_call(vfs.clone(), tok, chunked_req).await;
        assert!(resp.contains("201 Created"), "resp was: {}", resp);
        assert_eq!(
            std::fs::read(remote.path().join("important.txt")).unwrap(),
            b"hello world"
        );

        // 3. Truncated mid-stream PUT discards uncommitted spool and keeps remote file intact
        let broken_req = b"PUT /tok99/important.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 100\r\n\r\npartial";
        let broken_resp = http_call(vfs.clone(), tok, broken_req).await;
        assert!(broken_resp.contains("400 Bad Request"));
        vfs.flush_all().await.unwrap();
        assert_eq!(
            std::fs::read(remote.path().join("important.txt")).unwrap(),
            b"hello world"
        );
    }

    #[tokio::test]
    async fn webdav_streaming_put_handles_multi_megabyte_fixed_and_chunked_bodies() {
        let remote = TempDir::new().unwrap();
        let spool = TempDir::new().unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = Arc::new(VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "dav-stream".to_string(),
                sub_prefix: "/".to_string(),
                read_only: false,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                read_cache_max_bytes: 4 * 1024 * 1024,
                read_cache_dir: None,
                write_spool_dir: Some(spool.path().to_path_buf()),
                profile: MountProtocolProfile::for_test_backend(),
            },
        ));
        let tok = "streamtok";

        // Fixed-length 1.5 MiB payload (> PUT_STREAM_BUF_BYTES = 512 KiB)
        let payload: Vec<u8> = (0..(1536 * 1024)).map(|i| (i % 239) as u8).collect();
        let mut raw = format!(
            "PUT /{}/large.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
            tok,
            payload.len()
        )
        .into_bytes();
        raw.extend_from_slice(&payload);

        let (mut client, server) = tokio::io::duplex(256 * 1024);
        let srv = tokio::spawn(handle_webdav_stream(
            server,
            vfs.clone(),
            Arc::new(tok.to_string()),
        ));
        let writer = tokio::spawn(async move {
            client.write_all(&raw).await.unwrap();
            client.shutdown().await.unwrap();
            let mut resp = Vec::new();
            client.read_to_end(&mut resp).await.unwrap();
            String::from_utf8_lossy(&resp).into_owned()
        });
        let resp = writer.await.unwrap();
        let _ = srv.await;
        assert!(resp.contains("201 Created"), "resp was: {}", resp);
        assert_eq!(
            std::fs::read(remote.path().join("large.bin")).unwrap(),
            payload
        );
    }
}
