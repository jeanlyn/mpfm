pub mod fuse_linux;
pub mod nfs_loopback;
pub mod webdav_loopback;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::core::error::Result;
use crate::core::mount_config::MountBackendKind;
use crate::mount::vfs::VfsEngine;

pub struct RunningMount {
    pub backend: MountBackendKind,
    pub mount_point: PathBuf,
    pub created_mount_dir: bool,
    pub local_port: Option<u16>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    unmount_fn: Box<dyn Fn(bool) -> Result<()> + Send + Sync>,
    server_task: Option<tokio::task::JoinHandle<()>>,
    flusher_task: Option<tokio::task::JoinHandle<()>>,
}

impl RunningMount {
    pub fn new(
        backend: MountBackendKind,
        mount_point: PathBuf,
        created_mount_dir: bool,
        local_port: Option<u16>,
        shutdown_tx: tokio::sync::oneshot::Sender<()>,
        unmount_fn: Box<dyn Fn(bool) -> Result<()> + Send + Sync>,
        server_task: tokio::task::JoinHandle<()>,
        flusher_task: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            backend,
            mount_point,
            created_mount_dir,
            local_port,
            shutdown_tx: Some(shutdown_tx),
            unmount_fn,
            server_task: Some(server_task),
            flusher_task: Some(flusher_task),
        }
    }

    pub fn is_alive(&self) -> bool {
        self.server_task
            .as_ref()
            .map(|h| !h.is_finished())
            .unwrap_or(false)
    }

    /// 执行操作系统卸载并关闭后台服务；调用前应由上层先完成 `vfs.flush_all()`
    pub async fn unmount_and_stop(mut self, force: bool) -> Result<()> {
        let unmount_res = (self.unmount_fn)(force);
        if unmount_res.is_err() && !force {
            return unmount_res;
        }
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.flusher_task.take() {
            t.abort();
        }
        if let Some(t) = self.server_task.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), t).await;
        }
        unmount_res
    }
}

/// 解析平台默认后端类型
pub fn resolve_effective_backend(requested: MountBackendKind) -> MountBackendKind {
    match requested {
        MountBackendKind::Auto => {
            #[cfg(target_os = "macos")]
            {
                MountBackendKind::NfsLoopback
            }
            #[cfg(target_os = "linux")]
            {
                MountBackendKind::Fuse
            }
            #[cfg(target_os = "windows")]
            {
                MountBackendKind::WebDavLoopback
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
            {
                MountBackendKind::NfsLoopback
            }
        }
        explicit => explicit,
    }
}

/// 启动后台写回定期刷盘协程（每 300ms 刷盘到期脏文件）
pub fn spawn_background_flusher(vfs: Arc<VfsEngine>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(300));
        loop {
            interval.tick().await;
            vfs.flush_due().await;
        }
    })
}

/// 根据有效后端类型分发挂载执行
pub async fn mount_with_backend(
    backend: MountBackendKind,
    vfs: Arc<VfsEngine>,
    mount_point: PathBuf,
    created_mount_dir: bool,
) -> Result<RunningMount> {
    let effective = resolve_effective_backend(backend);
    match effective {
        MountBackendKind::NfsLoopback => {
            nfs_loopback::mount_nfs_loopback(vfs, mount_point, created_mount_dir).await
        }
        MountBackendKind::Fuse => {
            fuse_linux::mount_fuse_linux(vfs, mount_point, created_mount_dir).await
        }
        MountBackendKind::WebDavLoopback => {
            webdav_loopback::mount_webdav_loopback(vfs, mount_point, created_mount_dir).await
        }
        MountBackendKind::Auto => unreachable!(),
    }
}

/// 供崩溃恢复清理残留挂载调用的无状态系统卸载函数
pub fn force_unmount_by_backend(backend: MountBackendKind, mount_point: &Path) -> Result<()> {
    match resolve_effective_backend(backend) {
        MountBackendKind::NfsLoopback => nfs_loopback::invoke_os_unmount_nfs(mount_point, true),
        MountBackendKind::Fuse => fuse_linux::invoke_os_unmount_fuse(mount_point, true),
        MountBackendKind::WebDavLoopback => {
            webdav_loopback::invoke_os_unmount_webdav(mount_point, true)
        }
        MountBackendKind::Auto => Ok(()),
    }
}
