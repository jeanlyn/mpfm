pub mod protocol;
pub mod xdr;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use log::{debug, info, warn};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use crate::core::error::{Error, Result};
use crate::core::mount_config::MountBackendKind;
use crate::mount::backend::{spawn_background_flusher, RunningMount};
use crate::mount::vfs::VfsEngine;

use self::protocol::{dispatch_rpc, NfsContext};
use self::xdr::{read_rpc_record, write_rpc_record};

/// 仅绑定 127.0.0.1 随机高端口的纯 Rust 异步 NFSv3 + MOUNTv3 服务端
pub async fn start_loopback_server(
    vfs: Arc<VfsEngine>,
) -> Result<(u16, oneshot::Sender<()>, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| Error::new_io(&format!("绑定本地 NFSv3 环回端口失败: {}", e)))?;
    let addr = listener
        .local_addr()
        .map_err(|e| Error::new_io(&format!("获取 NFSv3 监听地址失败: {}", e)))?;
    let port = addr.port();

    let generation = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
        ^ ((port as u64) << 48);
    let ctx = Arc::new(NfsContext::new(vfs, generation));
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let server_task = tokio::spawn(async move {
        info!("NFSv3 Loopback 服务已监听 127.0.0.1:{}", port);
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    info!("NFSv3 Loopback 服务 (127.0.0.1:{}) 收到关闭信号", port);
                    break;
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, peer)) => {
                            if !is_loopback_peer(&peer) {
                                warn!("拒绝非本机环回 NFS 连接: {}", peer);
                                continue;
                            }
                            let _ = stream.set_nodelay(true);
                            let conn_ctx = ctx.clone();
                            tokio::spawn(async move {
                                handle_tcp_client(stream, conn_ctx).await;
                            });
                        }
                        Err(err) => {
                            warn!("NFSv3 accept 失败: {}", err);
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    });

    Ok((port, shutdown_tx, server_task))
}

fn is_loopback_peer(peer: &SocketAddr) -> bool {
    peer.ip().is_loopback()
}

async fn handle_rpc_stream<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut stream: S,
    ctx: Arc<NfsContext>,
) {
    loop {
        match read_rpc_record(&mut stream).await {
            Ok(Some(req)) => {
                let reply = dispatch_rpc(&ctx, &req).await;
                if let Err(err) = write_rpc_record(&mut stream, &reply).await {
                    debug!("NFSv3 写入响应失败（客户端可能已断开）: {}", err);
                    break;
                }
            }
            Ok(None) => break,
            Err(err) => {
                debug!("NFSv3 读取连接中断: {}", err);
                break;
            }
        }
    }
}

async fn handle_tcp_client(stream: TcpStream, ctx: Arc<NfsContext>) {
    handle_rpc_stream(stream, ctx).await;
}

/// 启动 NFSv3 环回服务端并执行操作系统挂载（macOS 零驱动免 sudo 默认方案）
pub async fn mount_nfs_loopback(
    vfs: Arc<VfsEngine>,
    mount_point: PathBuf,
    created_mount_dir: bool,
) -> Result<RunningMount> {
    let read_only = vfs.is_read_only();
    let (port, shutdown_tx, server_task) = start_loopback_server(vfs.clone()).await?;
    let flusher_task = spawn_background_flusher(vfs);

    let mount_res = invoke_os_mount_nfs(port, &mount_point, read_only);
    if let Err(err) = mount_res {
        let _ = shutdown_tx.send(());
        flusher_task.abort();
        let _ = server_task.await;
        return Err(err);
    }

    let mp_for_unmount = mount_point.clone();
    let unmount_fn = Box::new(move |force: bool| invoke_os_unmount_nfs(&mp_for_unmount, force));

    Ok(RunningMount::new(
        MountBackendKind::NfsLoopback,
        mount_point,
        created_mount_dir,
        Some(port),
        shutdown_tx,
        unmount_fn,
        server_task,
        flusher_task,
    ))
}

/// 构建安全、防 Finder 卡死的 `mount_nfs` 参数（强制 `soft` + `intr` + 1MB 读写窗口）
pub fn build_macos_mount_nfs_args(port: u16, mount_point: &Path, read_only: bool) -> Vec<String> {
    let mut opts = format!(
        "nolocks,vers=3,tcp,soft,intr,timeo=50,retrans=2,rsize=1048576,wsize=1048576,noatime,port={},mountport={}",
        port, port
    );
    if read_only {
        opts.push_str(",rdonly");
    }
    vec![
        "-o".to_string(),
        opts,
        "127.0.0.1:/".to_string(),
        mount_point.to_string_lossy().into_owned(),
    ]
}

fn invoke_os_mount_nfs(port: u16, mount_point: &Path, read_only: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let args = build_macos_mount_nfs_args(port, mount_point, read_only);
        info!("执行 macOS mount_nfs: mount_nfs {:?}", args);
        let output = Command::new("/sbin/mount_nfs")
            .args(&args)
            .output()
            .map_err(|e| Error::new_io(&format!("调用 /sbin/mount_nfs 失败: {}", e)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::new_io(&format!(
                "mount_nfs 挂载失败 ({}): {}",
                output.status,
                stderr.trim()
            )));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let mut opts = format!(
            "nolock,vers=3,tcp,soft,timeo=50,retrans=2,rsize=1048576,wsize=1048576,noatime,port={},mountport={}",
            port, port
        );
        if read_only {
            opts.push_str(",ro");
        }
        let output = Command::new("mount")
            .args([
                "-t",
                "nfs",
                "-o",
                &opts,
                "127.0.0.1:/",
                &mount_point.to_string_lossy(),
            ])
            .output()
            .map_err(|e| Error::new_io(&format!("调用 mount -t nfs 失败: {}", e)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::new_io(&format!(
                "Linux NFS 挂载失败（非 root 用户请使用默认 FUSE 后端）: {}",
                stderr.trim()
            )));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (port, mount_point, read_only);
        Err(Error::new_config(
            "当前操作系统不支持 NFSv3 Loopback，请切换为默认后端",
        ))
    }
}

pub fn invoke_os_unmount_nfs(mount_point: &Path, force: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let mp = mount_point.to_string_lossy().into_owned();
        let output = if force {
            Command::new("/usr/sbin/diskutil")
                .args(["unmount", "force", &mp])
                .output()
        } else {
            Command::new("/sbin/umount").arg(&mp).output()
        }
        .map_err(|e| Error::new_io(&format!("执行卸载命令失败: {}", e)))?;

        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.contains("not currently mounted") || stderr.contains("not mounted") {
            return Ok(());
        }
        Err(Error::new_io(&format!(
            "卸载挂载点 {} 失败（可能正被 Finder 或终端占用）: {}",
            mp, stderr
        )))
    }

    #[cfg(target_os = "linux")]
    {
        let mp = mount_point.to_string_lossy().into_owned();
        let mut cmd = Command::new("umount");
        if force {
            cmd.arg("-l");
        }
        cmd.arg(&mp);
        let output = cmd
            .output()
            .map_err(|e| Error::new_io(&format!("执行 umount 失败: {}", e)))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.contains("not mounted") {
            return Ok(());
        }
        Err(Error::new_io(&format!("卸载 {} 失败: {}", mp, stderr)))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (mount_point, force);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::backend::nfs_loopback::protocol::{
        MOUNT_PROGRAM, MOUNT_VERSION, NFS3_OK, NFS_PROGRAM, NFS_VERSION,
    };
    use crate::mount::backend::nfs_loopback::xdr::{XdrReader, XdrWriter, AUTH_NONE, RPC_CALL, RPC_VERSION};
    use crate::mount::protocol_profile::MountProtocolProfile;
    use crate::mount::vfs::VfsConfig;
    use opendal::services::Fs;
    use opendal::Operator;
    use std::time::Duration;
    use tempfile::TempDir;

    fn build_rpc_call(xid: u32, prog: u32, vers: u32, proc_num: u32, write_args: impl FnOnce(&mut XdrWriter)) -> Vec<u8> {
        let mut w = XdrWriter::with_capacity(128);
        w.write_u32(xid);
        w.write_u32(RPC_CALL);
        w.write_u32(RPC_VERSION);
        w.write_u32(prog);
        w.write_u32(vers);
        w.write_u32(proc_num);
        w.write_u32(AUTH_NONE);
        w.write_u32(0);
        w.write_u32(AUTH_NONE);
        w.write_u32(0);
        write_args(&mut w);
        w.into_bytes()
    }

    async fn rpc_roundtrip<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
        stream: &mut S,
        req: &[u8],
    ) -> Vec<u8> {
        write_rpc_record(stream, req).await.unwrap();
        read_rpc_record(stream).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn nfs3_loopback_end_to_end_mount_readdirplus_lookup_read_and_ro_guard() {
        let remote = TempDir::new().unwrap();
        std::fs::write(remote.path().join("hello.txt"), b"Hello NFSv3 Finder!").unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = Arc::new(VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "nfs-test".to_string(),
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

        let ctx = Arc::new(NfsContext::new(vfs, 0x1122_3344_5566_7788));
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(handle_rpc_stream(server, ctx));

        // 1. MOUNTPROC3_MNT("/") -> get root file handle
        let mnt_req = build_rpc_call(1, MOUNT_PROGRAM, MOUNT_VERSION, 1, |w| {
            w.write_string("/");
        });
        let mnt_rep = rpc_roundtrip(&mut client, &mnt_req).await;
        let mut r = XdrReader::new(&mnt_rep);
        assert_eq!(r.read_u32().unwrap(), 1); // xid
        assert_eq!(r.read_u32().unwrap(), 1); // REPLY
        assert_eq!(r.read_u32().unwrap(), 0); // ACCEPTED
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0); // SUCCESS
        assert_eq!(r.read_u32().unwrap(), NFS3_OK);
        let root_fh = r.read_opaque().unwrap().to_vec();
        assert_eq!(root_fh.len(), 16);

        // 2. NFSPROC3_LOOKUP(root_fh, "hello.txt")
        let lookup_req = build_rpc_call(2, NFS_PROGRAM, NFS_VERSION, 3, |w| {
            w.write_opaque(&root_fh);
            w.write_string("hello.txt");
        });
        let lookup_rep = rpc_roundtrip(&mut client, &lookup_req).await;
        let mut r = XdrReader::new(&lookup_rep);
        assert_eq!(r.read_u32().unwrap(), 2);
        assert_eq!(r.read_u32().unwrap(), 1);
        assert_eq!(r.read_u32().unwrap(), 0);
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), NFS3_OK);
        let file_fh = r.read_opaque().unwrap().to_vec();

        // 3. NFSPROC3_READ(file_fh, 6, 5) -> "NFSv3"
        let read_req = build_rpc_call(3, NFS_PROGRAM, NFS_VERSION, 6, |w| {
            w.write_opaque(&file_fh);
            w.write_u64(6);
            w.write_u32(5);
        });
        let read_rep = rpc_roundtrip(&mut client, &read_req).await;
        let mut r = XdrReader::new(&read_rep);
        assert_eq!(r.read_u32().unwrap(), 3);
        assert_eq!(r.read_u32().unwrap(), 1);
        assert_eq!(r.read_u32().unwrap(), 0);
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), NFS3_OK);
        let has_attr = r.read_bool().unwrap();
        assert!(has_attr);
        let _ = r.read_fixed(84).unwrap();
        let count = r.read_u32().unwrap();
        let eof = r.read_bool().unwrap();
        let data = r.read_opaque().unwrap();
        assert_eq!(count, 5);
        assert!(!eof);
        assert_eq!(data, b"NFSv3");

        // 4. NFSPROC3_ACCESS(root_fh, 0x3f) on read-only mount clears MODIFY/EXTEND/DELETE
        let acc_req = build_rpc_call(4, NFS_PROGRAM, NFS_VERSION, 4, |w| {
            w.write_opaque(&root_fh);
            w.write_u32(0x3f);
        });
        let acc_rep = rpc_roundtrip(&mut client, &acc_req).await;
        let mut r = XdrReader::new(&acc_rep);
        assert_eq!(r.read_u32().unwrap(), 4);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), NFS3_OK);
        assert!(r.read_bool().unwrap());
        let _ = r.read_fixed(84).unwrap();
        let granted = r.read_u32().unwrap();
        assert_eq!(granted & 0x1c, 0, "read-only mount must clear write/delete access bits");

        // 5. NFSPROC3_REMOVE in read-only returns NFS3ERR_ROFS (30)
        let rm_req = build_rpc_call(5, NFS_PROGRAM, NFS_VERSION, 12, |w| {
            w.write_opaque(&root_fh);
            w.write_string("hello.txt");
        });
        let rm_rep = rpc_roundtrip(&mut client, &rm_req).await;
        let mut r = XdrReader::new(&rm_rep);
        assert_eq!(r.read_u32().unwrap(), 5);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), 30); // NFS3ERR_ROFS

        // 6. NFSPROC3_READDIRPLUS lists ., .., .metadata_never_index, hello.txt
        let rdp_req = build_rpc_call(6, NFS_PROGRAM, NFS_VERSION, 17, |w| {
            w.write_opaque(&root_fh);
            w.write_u64(0);
            w.write_fixed(&[0u8; 8]);
            w.write_u32(8192);
            w.write_u32(32768);
        });
        let rdp_rep = rpc_roundtrip(&mut client, &rdp_req).await;
        let mut r = XdrReader::new(&rdp_rep);
        assert_eq!(r.read_u32().unwrap(), 6);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), NFS3_OK);
        assert!(r.read_bool().unwrap()); // dir attr
        let _ = r.read_fixed(84).unwrap();
        let _ = r.read_fixed(8).unwrap(); // cookieverf
        let mut names = Vec::new();
        while r.read_bool().unwrap() {
            let _fileid = r.read_u64().unwrap();
            names.push(r.read_string().unwrap());
            let _cookie = r.read_u64().unwrap();
            if r.read_bool().unwrap() {
                let _ = r.read_fixed(84).unwrap();
            }
            if r.read_bool().unwrap() {
                let _ = r.read_opaque().unwrap();
            }
        }
        assert!(r.read_bool().unwrap()); // eof
        assert!(names.contains(&"hello.txt".to_string()));
        assert!(names.contains(&".metadata_never_index".to_string()));

        drop(client);
        let _ = server_task.await;
    }

    #[test]
    fn macos_mount_nfs_args_include_soft_intr_and_rdonly() {
        let args = build_macos_mount_nfs_args(41234, Path::new("/Users/me/MPFM/S3"), true);
        let opts = &args[1];
        assert!(opts.contains("soft"));
        assert!(opts.contains("intr"));
        assert!(opts.contains("rdonly"));
        assert!(opts.contains("port=41234,mountport=41234"));
    }
}
