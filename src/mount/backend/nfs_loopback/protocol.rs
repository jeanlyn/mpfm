use std::sync::Arc;

use log::debug;

use crate::mount::vfs::inode::ROOT_INODE;
use crate::mount::vfs::{VfsAttr, VfsEngine, VfsError, VfsNodeKind, VfsResult};

use super::xdr::{
    parse_rpc_call_header, RpcAuthCred, XdrReader, XdrWriter, ACCEPT_GARBAGE_ARGS,
    ACCEPT_PROC_UNAVAIL, ACCEPT_PROG_MISMATCH, ACCEPT_PROG_UNAVAIL, ACCEPT_SUCCESS, AUTH_SYS,
    AUTH_TOOWEAK,
};

pub const NFS_PROGRAM: u32 = 100003;
pub const NFS_VERSION: u32 = 3;

pub const MOUNT_PROGRAM: u32 = 100005;
pub const MOUNT_VERSION: u32 = 3;

// MOUNTv3 Procedures
const MNTPROC3_NULL: u32 = 0;
const MNTPROC3_MNT: u32 = 1;
const MNTPROC3_DUMP: u32 = 2;
const MNTPROC3_UMNT: u32 = 3;
const MNTPROC3_UMNTALL: u32 = 4;
const MNTPROC3_EXPORT: u32 = 5;

// NFSv3 Procedures
const NFSPROC3_NULL: u32 = 0;
const NFSPROC3_GETATTR: u32 = 1;
const NFSPROC3_SETATTR: u32 = 2;
const NFSPROC3_LOOKUP: u32 = 3;
const NFSPROC3_ACCESS: u32 = 4;
const NFSPROC3_READLINK: u32 = 5;
const NFSPROC3_READ: u32 = 6;
const NFSPROC3_WRITE: u32 = 7;
const NFSPROC3_CREATE: u32 = 8;
const NFSPROC3_MKDIR: u32 = 9;
const NFSPROC3_REMOVE: u32 = 12;
const NFSPROC3_RMDIR: u32 = 13;
const NFSPROC3_RENAME: u32 = 14;
const NFSPROC3_READDIR: u32 = 16;
const NFSPROC3_READDIRPLUS: u32 = 17;
const NFSPROC3_FSSTAT: u32 = 18;
const NFSPROC3_FSINFO: u32 = 19;
const NFSPROC3_PATHCONF: u32 = 20;
const NFSPROC3_COMMIT: u32 = 21;

// NFSv3 Status codes (RFC 1813 §2.6)
pub const NFS3_OK: u32 = 0;
const NFS3ERR_NOENT: u32 = 2;
const NFS3ERR_IO: u32 = 5;
const NFS3ERR_ACCES: u32 = 13;
const NFS3ERR_EXIST: u32 = 17;
const NFS3ERR_NOTDIR: u32 = 20;
const NFS3ERR_ISDIR: u32 = 21;
const NFS3ERR_INVAL: u32 = 22;
const NFS3ERR_ROFS: u32 = 30;
const NFS3ERR_NOTEMPTY: u32 = 66;
const NFS3ERR_STALE: u32 = 70;
const NFS3ERR_NOTSUPP: u32 = 10004;

// NFSv3 File types
const NF3REG: u32 = 1;
const NF3DIR: u32 = 2;

// ACCESS3 bits
const ACCESS3_READ: u32 = 0x0001;
const ACCESS3_LOOKUP: u32 = 0x0002;
const ACCESS3_MODIFY: u32 = 0x0004;
const ACCESS3_EXTEND: u32 = 0x0008;
const ACCESS3_DELETE: u32 = 0x0010;
const ACCESS3_EXECUTE: u32 = 0x0020;

// WRITE3 stable_how (RFC 1813 §3.3.7)
const UNSTABLE: u32 = 0;
const FILE_SYNC: u32 = 2;

// FSINFO properties
const FSF3_HOMOGENEOUS: u32 = 0x0008;
const FSF3_CANSETTIME: u32 = 0x0010;

// 1 MiB 读写块上限，最大化本地环回吞吐
const NFS_MAX_IO_SIZE: u32 = 1024 * 1024;
const NFS_DIR_PREF_SIZE: u32 = 64 * 1024;

/// NFSv3 + MOUNTv3 协议上下文（同端口复用，单实例独占 128 位随机句柄密钥与随机挂载路径令牌）
pub struct NfsContext {
    pub vfs: Arc<VfsEngine>,
    pub fh_secret: [u8; 16],
    pub mount_token: String,
    pub fsid: u64,
    pub uid: u32,
    pub gid: u32,
    pub write_verf: [u8; 8],
}

impl NfsContext {
    pub fn new(vfs: Arc<VfsEngine>) -> Self {
        Self::with_volume_name(vfs, "MPFM")
    }

    pub fn with_volume_name(vfs: Arc<VfsEngine>, volume_name: &str) -> Self {
        #[cfg(unix)]
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        #[cfg(not(unix))]
        let (uid, gid) = (501u32, 20u32);

        let fh_uuid = uuid::Uuid::new_v4();
        let fh_secret = *fh_uuid.as_bytes();
        // macOS Finder 取 NFS 导出路径的最后一级目录名作为卷显示名：
        // 将导出路径构造为 `/<128位随机令牌>/<可读卷名>`，既保留令牌防枚举鉴权，又让 Finder 直观显示连接名而非一串 UUID。
        let clean_label = sanitize_export_volume_label(volume_name);
        let mount_token = format!("/{}/{}", uuid::Uuid::new_v4().simple(), clean_label);
        let fsid = u64::from_be_bytes(fh_secret[0..8].try_into().unwrap());
        let write_verf: [u8; 8] = fh_secret[8..16].try_into().unwrap();

        Self {
            vfs,
            fh_secret,
            mount_token,
            fsid,
            uid,
            gid,
            write_verf,
        }
    }

    pub fn is_authorized_cred(&self, cred: RpcAuthCred) -> bool {
        match cred {
            // 仅允许当前挂载用户本人或内核 root(0) 代发请求，阻止同机其他普通账号借权访问
            RpcAuthCred::Sys { uid, .. } => uid == self.uid || uid == 0,
            RpcAuthCred::None | RpcAuthCred::Other(_) => false,
        }
    }

    pub fn encode_fh(&self, ino: u64) -> [u8; 24] {
        let mut fh = [0u8; 24];
        fh[0..16].copy_from_slice(&self.fh_secret);
        fh[16..24].copy_from_slice(&ino.to_be_bytes());
        fh
    }

    pub fn decode_fh(&self, raw: &[u8]) -> VfsResult<u64> {
        if raw.len() != 24 {
            return Err(VfsError::StaleHandle);
        }
        // 常量时间比较 128 位随机密钥，防止猜测文件句柄
        let mut diff = 0u8;
        for (a, b) in raw[0..16].iter().zip(self.fh_secret.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return Err(VfsError::StaleHandle);
        }
        Ok(u64::from_be_bytes(raw[16..24].try_into().unwrap()))
    }
}

pub(crate) fn sanitize_export_volume_label(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '\0') && !c.is_control())
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "MPFM".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 分发一条完整的 ONC-RPC v2 请求并返回编码好的 RPC 响应字节
pub async fn dispatch_rpc(ctx: &NfsContext, payload: &[u8]) -> Vec<u8> {
    let mut reader = XdrReader::new(payload);
    let header = match parse_rpc_call_header(&mut reader) {
        Ok(h) => h,
        Err(err) => {
            debug!("Malformed RPC call header: {}", err);
            let mut w = XdrWriter::with_capacity(32);
            w.write_rpc_reply_header(0, ACCEPT_GARBAGE_ARGS);
            return w.into_bytes();
        }
    };

    // 非 NULL 过程强制校验 AUTH_SYS 归属当前挂载用户（防止多用户主机上其他账号访问本机环回端口）
    if header.proc_num != 0 && !ctx.is_authorized_cred(header.cred) {
        let mut w = XdrWriter::with_capacity(32);
        w.write_rpc_auth_error(header.xid, AUTH_TOOWEAK);
        return w.into_bytes();
    }

    match header.prog {
        MOUNT_PROGRAM => {
            if header.vers != MOUNT_VERSION {
                let mut w = XdrWriter::with_capacity(32);
                w.write_rpc_reply_header(header.xid, ACCEPT_PROG_MISMATCH);
                w.write_u32(MOUNT_VERSION);
                w.write_u32(MOUNT_VERSION);
                return w.into_bytes();
            }
            handle_mount_v3(ctx, header.xid, header.proc_num, &mut reader)
        }
        NFS_PROGRAM => {
            if header.vers != NFS_VERSION {
                let mut w = XdrWriter::with_capacity(32);
                w.write_rpc_reply_header(header.xid, ACCEPT_PROG_MISMATCH);
                w.write_u32(NFS_VERSION);
                w.write_u32(NFS_VERSION);
                return w.into_bytes();
            }
            handle_nfs_v3(ctx, header.xid, header.proc_num, &mut reader).await
        }
        _ => {
            let mut w = XdrWriter::with_capacity(32);
            w.write_rpc_reply_header(header.xid, ACCEPT_PROG_UNAVAIL);
            w.into_bytes()
        }
    }
}

fn handle_mount_v3(
    ctx: &NfsContext,
    xid: u32,
    proc_num: u32,
    reader: &mut XdrReader<'_>,
) -> Vec<u8> {
    let mut w = XdrWriter::with_capacity(128);
    match proc_num {
        MNTPROC3_NULL => {
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
        }
        MNTPROC3_MNT => {
            let dirpath = match reader.read_string() {
                Ok(p) => p,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            // 仅接受持有本次挂载随机导出路径令牌的请求，拒绝任意 "/" 枚举挂载
            if dirpath.trim_end_matches('/') != ctx.mount_token {
                w.write_u32(NFS3ERR_ACCES);
                return w.into_bytes();
            }
            w.write_u32(NFS3_OK);
            let root_fh = ctx.encode_fh(ROOT_INODE);
            w.write_opaque(&root_fh);
            // 仅通告 AUTH_SYS，不再接受 AUTH_NONE
            w.write_u32(1);
            w.write_u32(AUTH_SYS);
        }
        MNTPROC3_DUMP => {
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            w.write_bool(false); // empty mountlist
        }
        MNTPROC3_UMNT => {
            let _ = reader.read_string();
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
        }
        MNTPROC3_UMNTALL => {
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
        }
        MNTPROC3_EXPORT => {
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            // 不对外枚举导出路径令牌，防止同机其他进程通过 showmount 获取路径
            w.write_bool(false);
        }
        _ => {
            w.write_rpc_reply_header(xid, ACCEPT_PROC_UNAVAIL);
        }
    }
    w.into_bytes()
}

async fn handle_nfs_v3(
    ctx: &NfsContext,
    xid: u32,
    proc_num: u32,
    reader: &mut XdrReader<'_>,
) -> Vec<u8> {
    let mut w = XdrWriter::with_capacity(256);

    match proc_num {
        NFSPROC3_NULL => {
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
        }
        NFSPROC3_GETATTR => {
            let fh = match reader.read_opaque() {
                Ok(f) => f,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(fh) {
                Ok(ino) => match ctx.vfs.getattr(ino).await {
                    Ok(attr) => {
                        w.write_u32(NFS3_OK);
                        write_fattr3(&mut w, ctx, &attr);
                    }
                    Err(e) => w.write_u32(vfs_err_to_nfs3(&e)),
                },
                Err(e) => w.write_u32(vfs_err_to_nfs3(&e)),
            }
        }
        NFSPROC3_SETATTR => {
            let fh = match reader.read_opaque() {
                Ok(f) => f,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            let sattr = match parse_sattr3(reader) {
                Ok(s) => s,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            // guard: sattrguard3 (bool + optional nfstime3)
            if let Ok(has_guard) = reader.read_bool() {
                if has_guard {
                    let _ = reader.read_u32();
                    let _ = reader.read_u32();
                }
            }
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(fh) {
                Ok(ino) => {
                    let res = if let Some(new_size) = sattr.size {
                        ctx.vfs.truncate(ino, new_size).await
                    } else if ctx.vfs.is_read_only() {
                        Err(VfsError::ReadOnly)
                    } else {
                        ctx.vfs.getattr(ino).await
                    };
                    match res {
                        Ok(attr) => {
                            w.write_u32(NFS3_OK);
                            write_wcc_data(&mut w, ctx, Some(&attr));
                        }
                        Err(e) => {
                            let post = ctx.vfs.getattr(ino).await.ok();
                            w.write_u32(vfs_err_to_nfs3(&e));
                            write_wcc_data(&mut w, ctx, post.as_ref());
                        }
                    }
                }
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_wcc_data(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_LOOKUP => {
            let (dir_fh, name) = match (reader.read_opaque(), reader.read_string()) {
                (Ok(f), Ok(n)) => (f, n),
                _ => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(dir_fh) {
                Ok(dir_ino) => {
                    let dir_attr = ctx.vfs.getattr(dir_ino).await.ok();
                    match ctx.vfs.lookup(dir_ino, &name).await {
                        Ok(obj_attr) => {
                            w.write_u32(NFS3_OK);
                            let obj_fh = ctx.encode_fh(obj_attr.ino);
                            w.write_opaque(&obj_fh);
                            write_post_op_attr(&mut w, ctx, Some(&obj_attr));
                            write_post_op_attr(&mut w, ctx, dir_attr.as_ref());
                        }
                        Err(e) => {
                            w.write_u32(vfs_err_to_nfs3(&e));
                            write_post_op_attr(&mut w, ctx, dir_attr.as_ref());
                        }
                    }
                }
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_post_op_attr(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_ACCESS => {
            let (fh, requested) = match (reader.read_opaque(), reader.read_u32()) {
                (Ok(f), Ok(a)) => (f, a),
                _ => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(fh) {
                Ok(ino) => match ctx.vfs.getattr(ino).await {
                    Ok(attr) => {
                        let allowed = if ctx.vfs.is_read_only() {
                            match attr.kind {
                                VfsNodeKind::Directory => ACCESS3_READ | ACCESS3_LOOKUP,
                                VfsNodeKind::File => ACCESS3_READ | ACCESS3_EXECUTE,
                            }
                        } else {
                            match attr.kind {
                                VfsNodeKind::Directory => {
                                    ACCESS3_READ
                                        | ACCESS3_LOOKUP
                                        | ACCESS3_MODIFY
                                        | ACCESS3_EXTEND
                                        | ACCESS3_DELETE
                                }
                                VfsNodeKind::File => {
                                    ACCESS3_READ | ACCESS3_MODIFY | ACCESS3_EXTEND | ACCESS3_EXECUTE
                                }
                            }
                        };
                        w.write_u32(NFS3_OK);
                        write_post_op_attr(&mut w, ctx, Some(&attr));
                        w.write_u32(requested & allowed);
                    }
                    Err(e) => {
                        w.write_u32(vfs_err_to_nfs3(&e));
                        write_post_op_attr(&mut w, ctx, None);
                    }
                },
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_post_op_attr(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_READLINK => {
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            w.write_u32(NFS3ERR_INVAL);
            write_post_op_attr(&mut w, ctx, None);
        }
        NFSPROC3_READ => {
            let (fh, offset, count) =
                match (reader.read_opaque(), reader.read_u64(), reader.read_u32()) {
                    (Ok(f), Ok(o), Ok(c)) => (f, o, c.min(NFS_MAX_IO_SIZE)),
                    _ => {
                        w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                        return w.into_bytes();
                    }
                };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(fh) {
                Ok(ino) => match ctx.vfs.read(ino, offset, count).await {
                    Ok((data, eof)) => {
                        let post = ctx.vfs.getattr(ino).await.ok();
                        w.write_u32(NFS3_OK);
                        write_post_op_attr(&mut w, ctx, post.as_ref());
                        w.write_u32(data.len() as u32);
                        w.write_bool(eof);
                        w.write_opaque(&data);
                    }
                    Err(e) => {
                        let post = ctx.vfs.getattr(ino).await.ok();
                        w.write_u32(vfs_err_to_nfs3(&e));
                        write_post_op_attr(&mut w, ctx, post.as_ref());
                    }
                },
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_post_op_attr(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_WRITE => {
            let parsed = (|| -> VfsResult<(&[u8], u64, u32, &[u8])> {
                let fh = reader.read_opaque()?;
                let offset = reader.read_u64()?;
                let _count = reader.read_u32()?;
                let stable = reader.read_u32()?;
                let data = reader.read_opaque()?;
                Ok((fh, offset, stable, data))
            })();
            let (fh, offset, stable, data) = match parsed {
                Ok(v) => v,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(fh) {
                Ok(ino) => match ctx.vfs.write(ino, offset, data).await {
                    Ok((written, attr)) => {
                        // RFC 1813 §3.3.7 诚实持久化语义：
                        // - UNSTABLE(0): 写入本地暂存区，诚实回报 UNSTABLE，由内核后续发起 COMMIT 落盘
                        // - DATA_SYNC(1) / FILE_SYNC(2): 立即同步落盘远端，成功后才回报 FILE_SYNC
                        if stable == UNSTABLE {
                            w.write_u32(NFS3_OK);
                            write_wcc_data(&mut w, ctx, Some(&attr));
                            w.write_u32(written as u32);
                            w.write_u32(UNSTABLE);
                            w.write_fixed(&ctx.write_verf);
                        } else {
                            match ctx.vfs.commit(ino).await {
                                Ok(()) => {
                                    let post = ctx.vfs.getattr(ino).await.unwrap_or(attr);
                                    w.write_u32(NFS3_OK);
                                    write_wcc_data(&mut w, ctx, Some(&post));
                                    w.write_u32(written as u32);
                                    w.write_u32(FILE_SYNC);
                                    w.write_fixed(&ctx.write_verf);
                                }
                                Err(e) => {
                                    let post = ctx.vfs.getattr(ino).await.ok();
                                    w.write_u32(vfs_err_to_nfs3(&e));
                                    write_wcc_data(&mut w, ctx, post.as_ref());
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let post = ctx.vfs.getattr(ino).await.ok();
                        w.write_u32(vfs_err_to_nfs3(&e));
                        write_wcc_data(&mut w, ctx, post.as_ref());
                    }
                },
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_wcc_data(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_CREATE => {
            let parsed = (|| -> VfsResult<(&[u8], String, u32, Option<u64>)> {
                let dir_fh = reader.read_opaque()?;
                let name = reader.read_string()?;
                let how = reader.read_u32()?;
                let req_size = match how {
                    0 | 1 => {
                        // UNCHECKED (0) | GUARDED (1) -> sattr3
                        parse_sattr3(reader)?.size
                    }
                    2 => {
                        // EXCLUSIVE (2) -> createverf3 (8 bytes)
                        let _ = reader.read_fixed(8)?;
                        None
                    }
                    _ => return Err(VfsError::InvalidInput("invalid CREATE mode".into())),
                };
                Ok((dir_fh, name, how, req_size))
            })();
            let (dir_fh, name, how, req_size) = match parsed {
                Ok(v) => v,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(dir_fh) {
                Ok(dir_ino) => {
                    // RFC 1813 §3.3.8:
                    // - GUARDED(1) / EXCLUSIVE(2): 已存在必须返回 NFS3ERR_EXIST，绝不能截断已有文件
                    // - UNCHECKED(0): 已存在文件仅在显式指定 size=0 时才截断
                    let fail_if_exists = how == 1 || how == 2;
                    let truncate_if_exists = how == 0 && req_size == Some(0);
                    let create_res = ctx
                        .vfs
                        .create_file_checked(dir_ino, &name, fail_if_exists, truncate_if_exists)
                        .await;
                    let final_res = match (create_res, req_size) {
                        (Ok(attr), Some(sz)) if sz > 0 && attr.size != sz => {
                            ctx.vfs.truncate(attr.ino, sz).await
                        }
                        (other, _) => other,
                    };
                    match final_res {
                        Ok(attr) => {
                            let dir_attr = ctx.vfs.getattr(dir_ino).await.ok();
                            w.write_u32(NFS3_OK);
                            w.write_bool(true);
                            w.write_opaque(&ctx.encode_fh(attr.ino));
                            write_post_op_attr(&mut w, ctx, Some(&attr));
                            write_wcc_data(&mut w, ctx, dir_attr.as_ref());
                        }
                        Err(e) => {
                            let dir_attr = ctx.vfs.getattr(dir_ino).await.ok();
                            w.write_u32(vfs_err_to_nfs3(&e));
                            write_wcc_data(&mut w, ctx, dir_attr.as_ref());
                        }
                    }
                }
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_wcc_data(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_MKDIR => {
            let (dir_fh, name) = match (reader.read_opaque(), reader.read_string()) {
                (Ok(f), Ok(n)) => {
                    let _ = parse_sattr3(reader);
                    (f, n)
                }
                _ => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(dir_fh) {
                Ok(dir_ino) => match ctx.vfs.mkdir(dir_ino, &name).await {
                    Ok(attr) => {
                        let dir_attr = ctx.vfs.getattr(dir_ino).await.ok();
                        w.write_u32(NFS3_OK);
                        w.write_bool(true);
                        w.write_opaque(&ctx.encode_fh(attr.ino));
                        write_post_op_attr(&mut w, ctx, Some(&attr));
                        write_wcc_data(&mut w, ctx, dir_attr.as_ref());
                    }
                    Err(e) => {
                        let dir_attr = ctx.vfs.getattr(dir_ino).await.ok();
                        w.write_u32(vfs_err_to_nfs3(&e));
                        write_wcc_data(&mut w, ctx, dir_attr.as_ref());
                    }
                },
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_wcc_data(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_REMOVE => {
            let (dir_fh, name) = match (reader.read_opaque(), reader.read_string()) {
                (Ok(f), Ok(n)) => (f, n),
                _ => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(dir_fh) {
                Ok(dir_ino) => {
                    let res = ctx.vfs.remove_file(dir_ino, &name).await;
                    let dir_attr = ctx.vfs.getattr(dir_ino).await.ok();
                    match res {
                        Ok(()) => w.write_u32(NFS3_OK),
                        Err(e) => w.write_u32(vfs_err_to_nfs3(&e)),
                    }
                    write_wcc_data(&mut w, ctx, dir_attr.as_ref());
                }
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_wcc_data(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_RMDIR => {
            let (dir_fh, name) = match (reader.read_opaque(), reader.read_string()) {
                (Ok(f), Ok(n)) => (f, n),
                _ => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(dir_fh) {
                Ok(dir_ino) => {
                    let res = ctx.vfs.rmdir(dir_ino, &name).await;
                    let dir_attr = ctx.vfs.getattr(dir_ino).await.ok();
                    match res {
                        Ok(()) => w.write_u32(NFS3_OK),
                        Err(e) => w.write_u32(vfs_err_to_nfs3(&e)),
                    }
                    write_wcc_data(&mut w, ctx, dir_attr.as_ref());
                }
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_wcc_data(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_RENAME => {
            let parsed = (|| -> VfsResult<(&[u8], String, &[u8], String)> {
                let from_fh = reader.read_opaque()?;
                let from_name = reader.read_string()?;
                let to_fh = reader.read_opaque()?;
                let to_name = reader.read_string()?;
                Ok((from_fh, from_name, to_fh, to_name))
            })();
            let (from_fh, from_name, to_fh, to_name) = match parsed {
                Ok(v) => v,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match (ctx.decode_fh(from_fh), ctx.decode_fh(to_fh)) {
                (Ok(from_ino), Ok(to_ino)) => {
                    let res = ctx.vfs.rename(from_ino, &from_name, to_ino, &to_name).await;
                    let from_attr = ctx.vfs.getattr(from_ino).await.ok();
                    let to_attr = ctx.vfs.getattr(to_ino).await.ok();
                    match res {
                        Ok(()) => w.write_u32(NFS3_OK),
                        Err(e) => w.write_u32(vfs_err_to_nfs3(&e)),
                    }
                    write_wcc_data(&mut w, ctx, from_attr.as_ref());
                    write_wcc_data(&mut w, ctx, to_attr.as_ref());
                }
                (Err(e), _) | (_, Err(e)) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_wcc_data(&mut w, ctx, None);
                    write_wcc_data(&mut w, ctx, None);
                }
            }
        }
        NFSPROC3_READDIR => {
            let parsed = (|| -> VfsResult<(&[u8], u64, u32)> {
                let fh = reader.read_opaque()?;
                let cookie = reader.read_u64()?;
                let _cookieverf = reader.read_fixed(8)?;
                let count = reader.read_u32()?;
                Ok((fh, cookie, count))
            })();
            let (fh, cookie, count) = match parsed {
                Ok(v) => v,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            handle_readdir(ctx, fh, cookie, count, false, &mut w).await;
        }
        NFSPROC3_READDIRPLUS => {
            let parsed = (|| -> VfsResult<(&[u8], u64, u32)> {
                let fh = reader.read_opaque()?;
                let cookie = reader.read_u64()?;
                let _cookieverf = reader.read_fixed(8)?;
                let _dircount = reader.read_u32()?;
                let maxcount = reader.read_u32()?;
                Ok((fh, cookie, maxcount))
            })();
            let (fh, cookie, maxcount) = match parsed {
                Ok(v) => v,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            handle_readdir(ctx, fh, cookie, maxcount, true, &mut w).await;
        }
        NFSPROC3_FSSTAT => {
            let fh = match reader.read_opaque() {
                Ok(f) => f,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            let post = match ctx.decode_fh(fh) {
                Ok(ino) => ctx.vfs.getattr(ino).await.ok(),
                Err(_) => None,
            };
            let total_bytes: u64 = 1024 * 1024 * 1024 * 1024; // 1 TiB virtual capacity
            let free_bytes: u64 = if ctx.vfs.is_read_only() {
                0
            } else {
                512 * 1024 * 1024 * 1024
            };
            w.write_u32(NFS3_OK);
            write_post_op_attr(&mut w, ctx, post.as_ref());
            w.write_u64(total_bytes); // tbytes
            w.write_u64(free_bytes); // fbytes
            w.write_u64(free_bytes); // abytes
            w.write_u64(1_000_000); // tfiles
            w.write_u64(if ctx.vfs.is_read_only() { 0 } else { 500_000 }); // ffiles
            w.write_u64(if ctx.vfs.is_read_only() { 0 } else { 500_000 }); // afiles
            w.write_u32(0); // invarsec
        }
        NFSPROC3_FSINFO => {
            let fh = match reader.read_opaque() {
                Ok(f) => f,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            let post = match ctx.decode_fh(fh) {
                Ok(ino) => ctx.vfs.getattr(ino).await.ok(),
                Err(_) => None,
            };
            w.write_u32(NFS3_OK);
            write_post_op_attr(&mut w, ctx, post.as_ref());
            w.write_u32(NFS_MAX_IO_SIZE); // rtmax
            w.write_u32(NFS_MAX_IO_SIZE); // rtpref
            w.write_u32(4096); // rtmult
            w.write_u32(NFS_MAX_IO_SIZE); // wtmax
            w.write_u32(NFS_MAX_IO_SIZE); // wtpref
            w.write_u32(4096); // wtmult
            w.write_u32(NFS_DIR_PREF_SIZE); // dtpref
            w.write_u64(u64::MAX / 2); // maxfilesize
                                       // time_delta (1 second)
            w.write_u32(1);
            w.write_u32(0);
            w.write_u32(FSF3_HOMOGENEOUS | FSF3_CANSETTIME);
        }
        NFSPROC3_PATHCONF => {
            let fh = match reader.read_opaque() {
                Ok(f) => f,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            let post = match ctx.decode_fh(fh) {
                Ok(ino) => ctx.vfs.getattr(ino).await.ok(),
                Err(_) => None,
            };
            w.write_u32(NFS3_OK);
            write_post_op_attr(&mut w, ctx, post.as_ref());
            w.write_u32(1); // linkmax
            w.write_u32(255); // name_max
            w.write_bool(true); // no_trunc
            w.write_bool(true); // chown_restricted
            w.write_bool(false); // case_insensitive
            w.write_bool(true); // case_preserving
        }
        NFSPROC3_COMMIT => {
            let parsed = (|| -> VfsResult<&[u8]> {
                let fh = reader.read_opaque()?;
                let _offset = reader.read_u64()?;
                let _count = reader.read_u32()?;
                Ok(fh)
            })();
            let fh = match parsed {
                Ok(f) => f,
                Err(_) => {
                    w.write_rpc_reply_header(xid, ACCEPT_GARBAGE_ARGS);
                    return w.into_bytes();
                }
            };
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            match ctx.decode_fh(fh) {
                Ok(ino) => {
                    let res = ctx.vfs.commit(ino).await;
                    let post = ctx.vfs.getattr(ino).await.ok();
                    match res {
                        Ok(()) => {
                            w.write_u32(NFS3_OK);
                            write_wcc_data(&mut w, ctx, post.as_ref());
                            w.write_fixed(&ctx.write_verf);
                        }
                        Err(e) => {
                            w.write_u32(vfs_err_to_nfs3(&e));
                            write_wcc_data(&mut w, ctx, post.as_ref());
                        }
                    }
                }
                Err(e) => {
                    w.write_u32(vfs_err_to_nfs3(&e));
                    write_wcc_data(&mut w, ctx, None);
                }
            }
        }
        _ => {
            w.write_rpc_reply_header(xid, ACCEPT_SUCCESS);
            w.write_u32(NFS3ERR_NOTSUPP);
        }
    }

    w.into_bytes()
}

async fn handle_readdir(
    ctx: &NfsContext,
    fh: &[u8],
    cookie: u64,
    max_bytes: u32,
    plus: bool,
    w: &mut XdrWriter,
) {
    let dir_ino = match ctx.decode_fh(fh) {
        Ok(ino) => ino,
        Err(e) => {
            w.write_u32(vfs_err_to_nfs3(&e));
            write_post_op_attr(w, ctx, None);
            return;
        }
    };

    let dir_attr = match ctx.vfs.getattr(dir_ino).await {
        Ok(a) => a,
        Err(e) => {
            w.write_u32(vfs_err_to_nfs3(&e));
            write_post_op_attr(w, ctx, None);
            return;
        }
    };

    let entries = match ctx.vfs.readdir(dir_ino).await {
        Ok(e) => e,
        Err(e) => {
            w.write_u32(vfs_err_to_nfs3(&e));
            write_post_op_attr(w, ctx, Some(&dir_attr));
            return;
        }
    };

    w.write_u32(NFS3_OK);
    write_post_op_attr(w, ctx, Some(&dir_attr));
    w.write_fixed(&ctx.write_verf); // cookieverf3

    let budget = (max_bytes as usize).max(1024);
    let start_len = w.len();
    let start_idx = cookie as usize;
    let mut eof = true;

    // 构造包含 `.`、`..` 与真实子项的完整视图
    let parent_attr = ctx
        .vfs
        .lookup(dir_ino, "..")
        .await
        .unwrap_or_else(|_| dir_attr.clone());

    let total_items = entries.len() + 2;
    for idx in start_idx..total_items {
        let (name_ref, attr_ref): (&str, &VfsAttr) = match idx {
            0 => (".", &dir_attr),
            1 => ("..", &parent_attr),
            n => {
                let e = &entries[n - 2];
                (e.name.as_str(), &e.attr)
            }
        };

        // 估算本条目编码大小，超预算则留待下一次分页 cookie
        let est_entry_bytes = 32 + name_ref.len() + if plus { 128 } else { 0 };
        if idx > start_idx && (w.len() - start_len) + est_entry_bytes + 16 > budget {
            eof = false;
            break;
        }

        w.write_bool(true); // value_follows
        w.write_u64(attr_ref.ino); // fileid
        w.write_string(name_ref); // name
        w.write_u64((idx + 1) as u64); // next cookie

        if plus {
            write_post_op_attr(w, ctx, Some(attr_ref));
            w.write_bool(true); // handle_follows
            w.write_opaque(&ctx.encode_fh(attr_ref.ino));
        }
    }

    w.write_bool(false); // end of entries list
    w.write_bool(eof);
}

#[derive(Default)]
struct ParsedSattr3 {
    size: Option<u64>,
}

fn parse_sattr3(reader: &mut XdrReader<'_>) -> VfsResult<ParsedSattr3> {
    // set_mode3
    if reader.read_bool()? {
        let _mode = reader.read_u32()?;
    }
    // set_uid3
    if reader.read_bool()? {
        let _uid = reader.read_u32()?;
    }
    // set_gid3
    if reader.read_bool()? {
        let _gid = reader.read_u32()?;
    }
    // set_size3
    let size = if reader.read_bool()? {
        Some(reader.read_u64()?)
    } else {
        None
    };
    // set_atime (0=DONT_CHANGE, 1=SET_TO_SERVER_TIME, 2=SET_TO_CLIENT_TIME)
    if reader.read_u32()? == 2 {
        let _sec = reader.read_u32()?;
        let _nsec = reader.read_u32()?;
    }
    // set_mtime
    if reader.read_u32()? == 2 {
        let _sec = reader.read_u32()?;
        let _nsec = reader.read_u32()?;
    }
    Ok(ParsedSattr3 { size })
}

fn write_fattr3(w: &mut XdrWriter, ctx: &NfsContext, attr: &VfsAttr) {
    let ftype = match attr.kind {
        VfsNodeKind::File => NF3REG,
        VfsNodeKind::Directory => NF3DIR,
    };
    let used = (attr.size.saturating_add(4095) / 4096) * 4096;
    w.write_u32(ftype);
    w.write_u32(attr.mode);
    w.write_u32(attr.nlink);
    w.write_u32(ctx.uid);
    w.write_u32(ctx.gid);
    w.write_u64(attr.size);
    w.write_u64(used);
    w.write_u32(0); // rdev specdata1
    w.write_u32(0); // rdev specdata2
    w.write_u64(ctx.fsid);
    w.write_u64(attr.ino);
    w.write_u32(attr.atime_secs as u32);
    w.write_u32(0);
    w.write_u32(attr.mtime_secs as u32);
    w.write_u32(attr.mtime_nsecs);
    w.write_u32(attr.ctime_secs as u32);
    w.write_u32(0);
}

fn write_post_op_attr(w: &mut XdrWriter, ctx: &NfsContext, attr: Option<&VfsAttr>) {
    match attr {
        Some(a) => {
            w.write_bool(true);
            write_fattr3(w, ctx, a);
        }
        None => {
            w.write_bool(false);
        }
    }
}

fn write_wcc_data(w: &mut XdrWriter, ctx: &NfsContext, post: Option<&VfsAttr>) {
    w.write_bool(false); // pre_op_attr omitted
    write_post_op_attr(w, ctx, post);
}

fn vfs_err_to_nfs3(err: &VfsError) -> u32 {
    match err {
        VfsError::NotFound => NFS3ERR_NOENT,
        VfsError::ReadOnly => NFS3ERR_ROFS,
        VfsError::AlreadyExists => NFS3ERR_EXIST,
        VfsError::NotEmpty => NFS3ERR_NOTEMPTY,
        VfsError::IsDir => NFS3ERR_ISDIR,
        VfsError::NotDir => NFS3ERR_NOTDIR,
        VfsError::InvalidInput(_) => NFS3ERR_INVAL,
        VfsError::PermissionDenied => NFS3ERR_ACCES,
        VfsError::StaleHandle => NFS3ERR_STALE,
        VfsError::Io(_) => NFS3ERR_IO,
    }
}
