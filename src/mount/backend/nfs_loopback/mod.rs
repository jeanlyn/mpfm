pub mod protocol;
pub mod xdr;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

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
) -> Result<(
    u16,
    String,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
)> {
    start_loopback_server_with_name(vfs, "MPFM").await
}

pub async fn start_loopback_server_with_name(
    vfs: Arc<VfsEngine>,
    volume_name: &str,
) -> Result<(
    u16,
    String,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
)> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| Error::new_io(&format!("绑定本地 NFSv3 环回端口失败: {}", e)))?;
    let addr = listener
        .local_addr()
        .map_err(|e| Error::new_io(&format!("获取 NFSv3 监听地址失败: {}", e)))?;
    let port = addr.port();

    let ctx = Arc::new(NfsContext::with_volume_name(vfs, volume_name));
    let mount_token = ctx.mount_token.clone();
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

    Ok((port, mount_token, shutdown_tx, server_task))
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
    let volume_name = mount_point
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("MPFM")
        .to_string();
    let (port, mount_token, shutdown_tx, server_task) =
        start_loopback_server_with_name(vfs.clone(), &volume_name).await?;
    let (flusher_stop_tx, flusher_task) = spawn_background_flusher(vfs);

    let mount_res = invoke_os_mount_nfs(port, &mount_token, &mount_point, read_only);
    if let Err(err) = mount_res {
        let _ = shutdown_tx.send(());
        let _ = flusher_stop_tx.send(());
        let _ = flusher_task.await;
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
        flusher_stop_tx,
        unmount_fn,
        server_task,
        flusher_task,
    ))
}

/// 构建安全、防 Finder 卡死的 `mount_nfs` 参数（强制 `soft` + `intr` + 1MB 读写窗口 + 随机导出路径）
pub fn build_macos_mount_nfs_args(
    port: u16,
    mount_token: &str,
    mount_point: &Path,
    read_only: bool,
) -> Vec<String> {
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
        format!("127.0.0.1:{}", mount_token),
        mount_point.to_string_lossy().into_owned(),
    ]
}

fn invoke_os_mount_nfs(
    port: u16,
    mount_token: &str,
    mount_point: &Path,
    read_only: bool,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let args = build_macos_mount_nfs_args(port, mount_token, mount_point, read_only);
        info!("执行 macOS mount_nfs 挂载 {:?}", mount_point);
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
        let remote_spec = format!("127.0.0.1:{}", mount_token);
        let mp = mount_point.to_string_lossy().into_owned();
        let output = Command::new("mount")
            .args(["-t", "nfs", "-o", &opts, &remote_spec, &mp])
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
        let _ = (port, mount_token, mount_point, read_only);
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
    use crate::mount::backend::nfs_loopback::xdr::{
        XdrReader, XdrWriter, AUTH_NONE, AUTH_SYS, MSG_DENIED, RPC_CALL, RPC_VERSION,
    };
    use crate::mount::protocol_profile::MountProtocolProfile;
    use crate::mount::vfs::VfsConfig;
    use opendal::services::Fs;
    use opendal::Operator;
    use std::time::Duration;
    use tempfile::TempDir;

    fn build_rpc_call_sys(
        xid: u32,
        prog: u32,
        vers: u32,
        proc_num: u32,
        uid: u32,
        write_args: impl FnOnce(&mut XdrWriter),
    ) -> Vec<u8> {
        let mut cred = XdrWriter::with_capacity(32);
        cred.write_u32(0); // stamp
        cred.write_string("localhost");
        cred.write_u32(uid);
        cred.write_u32(20);
        cred.write_u32(0); // aux gids
        let cred_bytes = cred.into_bytes();

        let mut w = XdrWriter::with_capacity(128);
        w.write_u32(xid);
        w.write_u32(RPC_CALL);
        w.write_u32(RPC_VERSION);
        w.write_u32(prog);
        w.write_u32(vers);
        w.write_u32(proc_num);
        w.write_u32(AUTH_SYS);
        w.write_opaque(&cred_bytes);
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

        let ctx = Arc::new(NfsContext::new(vfs));
        let owner_uid = ctx.uid;
        let token = ctx.mount_token.clone();
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(handle_rpc_stream(server, ctx));

        // 0a. Another local UID is rejected at RPC auth layer (MSG_DENIED)
        let other_uid_req =
            build_rpc_call_sys(99, MOUNT_PROGRAM, MOUNT_VERSION, 1, owner_uid + 1, |w| {
                w.write_string(&token);
            });
        let other_uid_rep = rpc_roundtrip(&mut client, &other_uid_req).await;
        let mut r = XdrReader::new(&other_uid_rep);
        assert_eq!(r.read_u32().unwrap(), 99);
        assert_eq!(r.read_u32().unwrap(), 1); // REPLY
        assert_eq!(r.read_u32().unwrap(), MSG_DENIED);

        // 0b. Wrong mount path token "/" is rejected with NFS3ERR_ACCES (13)
        let wrong_tok_req =
            build_rpc_call_sys(98, MOUNT_PROGRAM, MOUNT_VERSION, 1, owner_uid, |w| {
                w.write_string("/");
            });
        let wrong_tok_rep = rpc_roundtrip(&mut client, &wrong_tok_req).await;
        let mut r = XdrReader::new(&wrong_tok_rep);
        assert_eq!(r.read_u32().unwrap(), 98);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), 13); // NFS3ERR_ACCES

        // 1. MOUNTPROC3_MNT(token) -> get 24-byte root file handle
        let mnt_req = build_rpc_call_sys(1, MOUNT_PROGRAM, MOUNT_VERSION, 1, owner_uid, |w| {
            w.write_string(&token);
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
        assert_eq!(root_fh.len(), 24);

        // 2. NFSPROC3_LOOKUP(root_fh, "hello.txt")
        let lookup_req = build_rpc_call_sys(2, NFS_PROGRAM, NFS_VERSION, 3, owner_uid, |w| {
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
        let read_req = build_rpc_call_sys(3, NFS_PROGRAM, NFS_VERSION, 6, owner_uid, |w| {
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
        let acc_req = build_rpc_call_sys(4, NFS_PROGRAM, NFS_VERSION, 4, owner_uid, |w| {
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
        assert_eq!(
            granted & 0x1c,
            0,
            "read-only mount must clear write/delete access bits"
        );

        // 5. NFSPROC3_REMOVE in read-only returns NFS3ERR_ROFS (30)
        let rm_req = build_rpc_call_sys(5, NFS_PROGRAM, NFS_VERSION, 12, owner_uid, |w| {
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
        let rdp_req = build_rpc_call_sys(6, NFS_PROGRAM, NFS_VERSION, 17, owner_uid, |w| {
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

    #[tokio::test]
    async fn nfs3_create_guarded_and_exclusive_never_truncate_existing_file() {
        let remote = TempDir::new().unwrap();
        let spool = TempDir::new().unwrap();
        std::fs::write(remote.path().join("secret.txt"), b"do-not-truncate").unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = Arc::new(VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "nfs-rw-create".to_string(),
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

        let ctx = Arc::new(NfsContext::new(vfs.clone()));
        let owner_uid = ctx.uid;
        let root_fh = ctx.encode_fh(1).to_vec();
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(handle_rpc_stream(server, ctx));

        // 1. GUARDED (how=1) on existing file -> NFS3ERR_EXIST (17) & preserves content
        let guarded_req = build_rpc_call_sys(10, NFS_PROGRAM, NFS_VERSION, 8, owner_uid, |w| {
            w.write_opaque(&root_fh);
            w.write_string("secret.txt");
            w.write_u32(1); // GUARDED
                            // empty sattr3: mode=false, uid=false, gid=false, size=false, atime=0, mtime=0
            w.write_bool(false);
            w.write_bool(false);
            w.write_bool(false);
            w.write_bool(false);
            w.write_u32(0);
            w.write_u32(0);
        });
        let rep = rpc_roundtrip(&mut client, &guarded_req).await;
        let mut r = XdrReader::new(&rep);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), 17); // NFS3ERR_EXIST

        // 2. EXCLUSIVE (how=2) on existing file -> NFS3ERR_EXIST (17)
        let excl_req = build_rpc_call_sys(11, NFS_PROGRAM, NFS_VERSION, 8, owner_uid, |w| {
            w.write_opaque(&root_fh);
            w.write_string("secret.txt");
            w.write_u32(2); // EXCLUSIVE
            w.write_fixed(&[1u8; 8]);
        });
        let rep2 = rpc_roundtrip(&mut client, &excl_req).await;
        let mut r = XdrReader::new(&rep2);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), 17); // NFS3ERR_EXIST

        // 3. UNCHECKED (how=0) without size=0 -> OK and still preserves existing content!
        let unchk_req = build_rpc_call_sys(12, NFS_PROGRAM, NFS_VERSION, 8, owner_uid, |w| {
            w.write_opaque(&root_fh);
            w.write_string("secret.txt");
            w.write_u32(0); // UNCHECKED
            w.write_bool(false);
            w.write_bool(false);
            w.write_bool(false);
            w.write_bool(false); // size not set
            w.write_u32(0);
            w.write_u32(0);
        });
        let rep3 = rpc_roundtrip(&mut client, &unchk_req).await;
        let mut r = XdrReader::new(&rep3);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), NFS3_OK);

        vfs.flush_all().await.unwrap();
        assert_eq!(
            std::fs::read(remote.path().join("secret.txt")).unwrap(),
            b"do-not-truncate"
        );

        drop(client);
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn nfs3_write_reports_unstable_when_buffered_and_flushes_on_file_sync() {
        let remote = TempDir::new().unwrap();
        let spool = TempDir::new().unwrap();
        std::fs::write(remote.path().join("sync.txt"), b"old").unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = Arc::new(VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "nfs-write-sync".to_string(),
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

        let ctx = Arc::new(NfsContext::new(vfs.clone()));
        let owner_uid = ctx.uid;
        let file_attr = vfs.lookup(1, "sync.txt").await.unwrap();
        let file_fh = ctx.encode_fh(file_attr.ino).to_vec();
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(handle_rpc_stream(server, ctx));

        // 1. WRITE with UNSTABLE (0) -> must reply committed=UNSTABLE(0) (not lie about FILE_SYNC)
        let w_unstable = build_rpc_call_sys(20, NFS_PROGRAM, NFS_VERSION, 7, owner_uid, |w| {
            w.write_opaque(&file_fh);
            w.write_u64(0);
            w.write_u32(4);
            w.write_u32(0); // UNSTABLE
            w.write_opaque(b"buf1");
        });
        let rep = rpc_roundtrip(&mut client, &w_unstable).await;
        let mut r = XdrReader::new(&rep);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), NFS3_OK);
        assert!(!r.read_bool().unwrap()); // pre_op
        assert!(r.read_bool().unwrap()); // post_op
        let _ = r.read_fixed(84).unwrap();
        assert_eq!(r.read_u32().unwrap(), 4);
        assert_eq!(
            r.read_u32().unwrap(),
            0,
            "buffered write must reply UNSTABLE(0)"
        );

        // 2. WRITE with FILE_SYNC (2) -> must flush to remote BEFORE replying FILE_SYNC(2)
        let w_sync = build_rpc_call_sys(21, NFS_PROGRAM, NFS_VERSION, 7, owner_uid, |w| {
            w.write_opaque(&file_fh);
            w.write_u64(0);
            w.write_u32(6);
            w.write_u32(2); // FILE_SYNC
            w.write_opaque(b"synced");
        });
        let rep2 = rpc_roundtrip(&mut client, &w_sync).await;
        let mut r = XdrReader::new(&rep2);
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        let _ = r.read_u32().unwrap();
        r.skip_opaque_auth().unwrap();
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_u32().unwrap(), NFS3_OK);
        assert!(!r.read_bool().unwrap());
        assert!(r.read_bool().unwrap());
        let _ = r.read_fixed(84).unwrap();
        assert_eq!(r.read_u32().unwrap(), 6);
        assert_eq!(
            r.read_u32().unwrap(),
            2,
            "FILE_SYNC reply must match flushed remote"
        );
        assert_eq!(
            std::fs::read(remote.path().join("sync.txt")).unwrap(),
            b"synced"
        );

        drop(client);
        let _ = server_task.await;
    }

    #[test]
    fn macos_mount_nfs_args_include_soft_intr_and_rdonly() {
        let args = build_macos_mount_nfs_args(
            41234,
            "/tokabc/DSP_S3",
            Path::new("/Users/me/MPFM/DSP_S3"),
            true,
        );
        let opts = &args[1];
        assert!(opts.contains("soft"));
        assert!(opts.contains("intr"));
        assert!(opts.contains("rdonly"));
        assert!(opts.contains("port=41234,mountport=41234"));
        assert_eq!(args[2], "127.0.0.1:/tokabc/DSP_S3");
    }

    #[test]
    fn nfs_context_export_path_embeds_secret_token_and_readable_volume_name() {
        let remote = TempDir::new().unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = Arc::new(VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "vol-name-test".to_string(),
                sub_prefix: "/".to_string(),
                read_only: true,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                read_cache_max_bytes: 1024 * 1024,
                read_cache_dir: None,
                write_spool_dir: None,
                profile: MountProtocolProfile::for_test_backend(),
            },
        ));

        let ctx = NfsContext::with_volume_name(vfs.clone(), "DSP_S3");
        let segments: Vec<&str> = ctx.mount_token.trim_start_matches('/').split('/').collect();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].len(), 32);
        assert_eq!(segments[1], "DSP_S3");

        let sanitized = NfsContext::with_volume_name(vfs, "a/b:c");
        assert!(sanitized.mount_token.ends_with("/abc"));
    }
}
