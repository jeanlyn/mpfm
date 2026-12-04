//! 自研纯 Rust Linux FUSE3 内核协议后端（零 `libfuse-dev` C 编译依赖，兼容 glibc 与 musl 静态构建）。
//!
//! 通过 `fusermount3`（回退 `fusermount`）+ `SCM_RIGHTS` Unix SocketPair 获取非特权 `/dev/fuse` 文件描述符，
//! 并直接按照 Linux FUSE ABI v7.x 二进制协议分发到统一 `VfsEngine`。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::core::error::{Error, Result};
use crate::mount::backend::RunningMount;
use crate::mount::vfs::{VfsAttr, VfsEngine, VfsNodeKind};

// Linux FUSE Kernel ABI v7 constants
pub const FUSE_KERNEL_VERSION: u32 = 7;
pub const FUSE_KERNEL_MINOR_VERSION: u32 = 31;

pub const FUSE_LOOKUP: u32 = 1;
pub const FUSE_FORGET: u32 = 2;
pub const FUSE_GETATTR: u32 = 3;
pub const FUSE_SETATTR: u32 = 4;
pub const FUSE_MKDIR: u32 = 9;
pub const FUSE_UNLINK: u32 = 10;
pub const FUSE_RMDIR: u32 = 11;
pub const FUSE_RENAME: u32 = 12;
pub const FUSE_OPEN: u32 = 14;
pub const FUSE_READ: u32 = 15;
pub const FUSE_WRITE: u32 = 16;
pub const FUSE_STATFS: u32 = 17;
pub const FUSE_RELEASE: u32 = 18;
pub const FUSE_FSYNC: u32 = 20;
pub const FUSE_FLUSH: u32 = 25;
pub const FUSE_INIT: u32 = 26;
pub const FUSE_OPENDIR: u32 = 27;
pub const FUSE_READDIR: u32 = 28;
pub const FUSE_RELEASEDIR: u32 = 29;
pub const FUSE_ACCESS: u32 = 34;
pub const FUSE_CREATE: u32 = 35;
pub const FUSE_DESTROY: u32 = 38;

pub const FATTR_SIZE: u32 = 1 << 3;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;
pub const DT_DIR: u32 = 4;
pub const DT_REG: u32 = 8;

/// FUSE 请求公共头（40 字节，小端）
#[derive(Debug, Clone, Copy)]
pub struct FuseInHeader {
    pub len: u32,
    pub opcode: u32,
    pub unique: u64,
    pub nodeid: u64,
    pub uid: u32,
    pub gid: u32,
    pub pid: u32,
}

impl FuseInHeader {
    pub const SIZE: usize = 40;

    pub fn parse(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            len: u32::from_ne_bytes(buf[0..4].try_into().ok()?),
            opcode: u32::from_ne_bytes(buf[4..8].try_into().ok()?),
            unique: u64::from_ne_bytes(buf[8..16].try_into().ok()?),
            nodeid: u64::from_ne_bytes(buf[16..24].try_into().ok()?),
            uid: u32::from_ne_bytes(buf[24..28].try_into().ok()?),
            gid: u32::from_ne_bytes(buf[28..32].try_into().ok()?),
            pid: u32::from_ne_bytes(buf[32..36].try_into().ok()?),
        })
    }
}

/// 构造 FUSE 响应包（16 字节 `fuse_out_header` + payload）
pub fn build_fuse_reply(unique: u64, error: i32, payload: &[u8]) -> Vec<u8> {
    let total_len = (16 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_ne_bytes());
    out.extend_from_slice(&error.to_ne_bytes());
    out.extend_from_slice(&unique.to_ne_bytes());
    out.extend_from_slice(payload);
    out
}

/// 编码 `struct fuse_attr`（88 字节）
pub fn encode_fuse_attr(attr: &VfsAttr, uid: u32, gid: u32) -> [u8; 88] {
    let mut b = [0u8; 88];
    let blocks = attr.size.saturating_add(511) / 512;
    let mode = match attr.kind {
        VfsNodeKind::Directory => S_IFDIR | (attr.mode & 0o7777),
        VfsNodeKind::File => S_IFREG | (attr.mode & 0o7777),
    };
    b[0..8].copy_from_slice(&attr.ino.to_ne_bytes());
    b[8..16].copy_from_slice(&attr.size.to_ne_bytes());
    b[16..24].copy_from_slice(&blocks.to_ne_bytes());
    b[24..32].copy_from_slice(&attr.atime_secs.to_ne_bytes());
    b[32..40].copy_from_slice(&attr.mtime_secs.to_ne_bytes());
    b[40..48].copy_from_slice(&attr.ctime_secs.to_ne_bytes());
    b[48..52].copy_from_slice(&0u32.to_ne_bytes()); // atimensec
    b[52..56].copy_from_slice(&attr.mtime_nsecs.to_ne_bytes());
    b[56..60].copy_from_slice(&0u32.to_ne_bytes()); // ctimensec
    b[60..64].copy_from_slice(&mode.to_ne_bytes());
    b[64..68].copy_from_slice(&attr.nlink.to_ne_bytes());
    b[68..72].copy_from_slice(&uid.to_ne_bytes());
    b[72..76].copy_from_slice(&gid.to_ne_bytes());
    b[76..80].copy_from_slice(&0u32.to_ne_bytes()); // rdev
    b[80..84].copy_from_slice(&4096u32.to_ne_bytes()); // blksize
    b[84..88].copy_from_slice(&0u32.to_ne_bytes()); // flags/padding
    b
}

/// 编码 `struct fuse_entry_out`（128 字节）
pub fn encode_fuse_entry_out(attr: &VfsAttr, uid: u32, gid: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(&attr.ino.to_ne_bytes()); // nodeid
    out.extend_from_slice(&1u64.to_ne_bytes()); // generation
    out.extend_from_slice(&5u64.to_ne_bytes()); // entry_valid (5s)
    out.extend_from_slice(&5u64.to_ne_bytes()); // attr_valid (5s)
    out.extend_from_slice(&0u32.to_ne_bytes()); // entry_valid_nsec
    out.extend_from_slice(&0u32.to_ne_bytes()); // attr_valid_nsec
    out.extend_from_slice(&encode_fuse_attr(attr, uid, gid));
    out
}

/// 编码 `struct fuse_attr_out`（104 字节）
pub fn encode_fuse_attr_out(attr: &VfsAttr, uid: u32, gid: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(104);
    out.extend_from_slice(&5u64.to_ne_bytes()); // attr_valid (5s)
    out.extend_from_slice(&0u32.to_ne_bytes()); // attr_valid_nsec
    out.extend_from_slice(&0u32.to_ne_bytes()); // dummy
    out.extend_from_slice(&encode_fuse_attr(attr, uid, gid));
    out
}

/// 编码单条 `struct fuse_dirent`（8 字节对齐）
pub fn append_fuse_dirent(
    out: &mut Vec<u8>,
    ino: u64,
    off: u64,
    kind: VfsNodeKind,
    name: &str,
    max_size: usize,
) -> bool {
    let name_bytes = name.as_bytes();
    let rec_len = (24 + name_bytes.len() + 7) & !7;
    if out.len() + rec_len > max_size {
        return false;
    }
    let dtype = match kind {
        VfsNodeKind::Directory => DT_DIR,
        VfsNodeKind::File => DT_REG,
    };
    out.extend_from_slice(&ino.to_ne_bytes());
    out.extend_from_slice(&off.to_ne_bytes());
    out.extend_from_slice(&(name_bytes.len() as u32).to_ne_bytes());
    out.extend_from_slice(&dtype.to_ne_bytes());
    out.extend_from_slice(name_bytes);
    let pad = rec_len - (24 + name_bytes.len());
    out.resize(out.len() + pad, 0);
    true
}

fn read_cstr(slice: &[u8]) -> Option<(&str, &[u8])> {
    let nul = slice.iter().position(|&b| b == 0)?;
    let s = std::str::from_utf8(&slice[..nul]).ok()?;
    Some((s, &slice[nul + 1..]))
}

/// 跨平台可测的 FUSE 请求分发函数（返回 `None` 表示无需回包，如 `FUSE_FORGET`）
pub async fn dispatch_fuse_request(
    vfs: &VfsEngine,
    packet: &[u8],
    uid: u32,
    gid: u32,
) -> Option<Vec<u8>> {
    let hdr = FuseInHeader::parse(packet)?;
    let body = &packet[FuseInHeader::SIZE..];

    match hdr.opcode {
        FUSE_FORGET => None,
        FUSE_DESTROY => Some(build_fuse_reply(hdr.unique, 0, &[])),
        FUSE_INIT => {
            // fuse_init_out (64 bytes for ABI 7.23+)
            let mut out = vec![0u8; 64];
            out[0..4].copy_from_slice(&FUSE_KERNEL_VERSION.to_ne_bytes());
            out[4..8].copy_from_slice(&FUSE_KERNEL_MINOR_VERSION.to_ne_bytes());
            out[8..12].copy_from_slice(&(1024u32 * 1024).to_ne_bytes()); // max_readahead
            out[12..16].copy_from_slice(&0u32.to_ne_bytes()); // flags
            out[16..18].copy_from_slice(&16u16.to_ne_bytes()); // max_background
            out[18..20].copy_from_slice(&12u16.to_ne_bytes()); // congestion_threshold
            out[20..24].copy_from_slice(&(1024u32 * 1024).to_ne_bytes()); // max_write
            out[24..28].copy_from_slice(&1u32.to_ne_bytes()); // time_gran
            Some(build_fuse_reply(hdr.unique, 0, &out))
        }
        FUSE_LOOKUP => {
            let Some((name, _)) = read_cstr(body) else {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            };
            match vfs.lookup(hdr.nodeid, name).await {
                Ok(attr) => Some(build_fuse_reply(
                    hdr.unique,
                    0,
                    &encode_fuse_entry_out(&attr, uid, gid),
                )),
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_GETATTR => match vfs.getattr(hdr.nodeid).await {
            Ok(attr) => Some(build_fuse_reply(
                hdr.unique,
                0,
                &encode_fuse_attr_out(&attr, uid, gid),
            )),
            Err(e) => Some(build_fuse_reply(
                hdr.unique,
                -vfs_err_to_linux_errno(&e),
                &[],
            )),
        },
        FUSE_SETATTR => {
            if body.len() < 40 {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            }
            let valid = u32::from_ne_bytes(body[0..4].try_into().unwrap());
            let new_size = u64::from_ne_bytes(body[16..24].try_into().unwrap());
            let res = if (valid & FATTR_SIZE) != 0 {
                vfs.truncate(hdr.nodeid, new_size).await
            } else if vfs.is_read_only() {
                Err(crate::mount::vfs::VfsError::ReadOnly)
            } else {
                vfs.getattr(hdr.nodeid).await
            };
            match res {
                Ok(attr) => Some(build_fuse_reply(
                    hdr.unique,
                    0,
                    &encode_fuse_attr_out(&attr, uid, gid),
                )),
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_OPEN | FUSE_OPENDIR => {
            // fuse_open_out (16 bytes): fh, open_flags, padding
            let mut out = [0u8; 16];
            out[0..8].copy_from_slice(&hdr.nodeid.to_ne_bytes());
            Some(build_fuse_reply(hdr.unique, 0, &out))
        }
        FUSE_FLUSH | FUSE_FSYNC => match vfs.commit(hdr.nodeid).await {
            Ok(()) => Some(build_fuse_reply(hdr.unique, 0, &[])),
            Err(e) => Some(build_fuse_reply(
                hdr.unique,
                -vfs_err_to_linux_errno(&e),
                &[],
            )),
        },
        FUSE_RELEASE => {
            if let Err(e) = vfs.commit(hdr.nodeid).await {
                return Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                ));
            }
            Some(build_fuse_reply(hdr.unique, 0, &[]))
        }
        FUSE_RELEASEDIR => Some(build_fuse_reply(hdr.unique, 0, &[])),
        FUSE_READ => {
            if body.len() < 20 {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            }
            let offset = u64::from_ne_bytes(body[8..16].try_into().unwrap());
            let size = u32::from_ne_bytes(body[16..20].try_into().unwrap());
            match vfs.read(hdr.nodeid, offset, size).await {
                Ok((data, _)) => Some(build_fuse_reply(hdr.unique, 0, &data)),
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_WRITE => {
            if body.len() < 40 {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            }
            let offset = u64::from_ne_bytes(body[8..16].try_into().unwrap());
            let size = u32::from_ne_bytes(body[16..20].try_into().unwrap()) as usize;
            let data = &body[40..body.len().min(40 + size)];
            match vfs.write(hdr.nodeid, offset, data).await {
                Ok((written, _)) => {
                    let mut out = [0u8; 8];
                    out[0..4].copy_from_slice(&(written as u32).to_ne_bytes());
                    Some(build_fuse_reply(hdr.unique, 0, &out))
                }
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_READDIR => {
            if body.len() < 20 {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            }
            let offset = u64::from_ne_bytes(body[8..16].try_into().unwrap()) as usize;
            let max_size = u32::from_ne_bytes(body[16..20].try_into().unwrap()) as usize;
            let dir_attr = match vfs.getattr(hdr.nodeid).await {
                Ok(a) => a,
                Err(e) => {
                    return Some(build_fuse_reply(
                        hdr.unique,
                        -vfs_err_to_linux_errno(&e),
                        &[],
                    ))
                }
            };
            let entries = match vfs.readdir(hdr.nodeid).await {
                Ok(e) => e,
                Err(e) => {
                    return Some(build_fuse_reply(
                        hdr.unique,
                        -vfs_err_to_linux_errno(&e),
                        &[],
                    ))
                }
            };
            let parent_ino = vfs
                .lookup(hdr.nodeid, "..")
                .await
                .map(|a| a.ino)
                .unwrap_or(dir_attr.ino);

            let mut buf = Vec::new();
            let total = entries.len() + 2;
            for idx in offset..total {
                let (ino, kind, name) = match idx {
                    0 => (dir_attr.ino, VfsNodeKind::Directory, "."),
                    1 => (parent_ino, VfsNodeKind::Directory, ".."),
                    n => {
                        let e = &entries[n - 2];
                        (e.attr.ino, e.attr.kind, e.name.as_str())
                    }
                };
                if !append_fuse_dirent(&mut buf, ino, (idx + 1) as u64, kind, name, max_size) {
                    break;
                }
            }
            Some(build_fuse_reply(hdr.unique, 0, &buf))
        }
        FUSE_CREATE => {
            if body.len() < 16 {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            }
            let Some((name, _)) = read_cstr(&body[16..]) else {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            };
            match vfs.create_file(hdr.nodeid, name).await {
                Ok(attr) => {
                    let mut out = encode_fuse_entry_out(&attr, uid, gid);
                    out.extend_from_slice(&attr.ino.to_ne_bytes()); // fh
                    out.extend_from_slice(&0u64.to_ne_bytes()); // open_flags + pad
                    Some(build_fuse_reply(hdr.unique, 0, &out))
                }
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_MKDIR => {
            if body.len() < 8 {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            }
            let Some((name, _)) = read_cstr(&body[8..]) else {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            };
            match vfs.mkdir(hdr.nodeid, name).await {
                Ok(attr) => Some(build_fuse_reply(
                    hdr.unique,
                    0,
                    &encode_fuse_entry_out(&attr, uid, gid),
                )),
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_UNLINK => {
            let Some((name, _)) = read_cstr(body) else {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            };
            match vfs.remove_file(hdr.nodeid, name).await {
                Ok(()) => Some(build_fuse_reply(hdr.unique, 0, &[])),
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_RMDIR => {
            let Some((name, _)) = read_cstr(body) else {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            };
            match vfs.rmdir(hdr.nodeid, name).await {
                Ok(()) => Some(build_fuse_reply(hdr.unique, 0, &[])),
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_RENAME => {
            if body.len() < 8 {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            }
            let newdir = u64::from_ne_bytes(body[0..8].try_into().unwrap());
            let Some((oldname, rest)) = read_cstr(&body[8..]) else {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            };
            let Some((newname, _)) = read_cstr(rest) else {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            };
            match vfs.rename(hdr.nodeid, oldname, newdir, newname).await {
                Ok(()) => Some(build_fuse_reply(hdr.unique, 0, &[])),
                Err(e) => Some(build_fuse_reply(
                    hdr.unique,
                    -vfs_err_to_linux_errno(&e),
                    &[],
                )),
            }
        }
        FUSE_ACCESS => {
            if body.len() < 4 {
                return Some(build_fuse_reply(hdr.unique, -22, &[]));
            }
            let mask = u32::from_ne_bytes(body[0..4].try_into().unwrap());
            // W_OK = 2
            if vfs.is_read_only() && (mask & 2) != 0 {
                return Some(build_fuse_reply(hdr.unique, -30, &[])); // EROFS
            }
            Some(build_fuse_reply(hdr.unique, 0, &[]))
        }
        FUSE_STATFS => {
            // struct fuse_kstatfs (80 bytes)
            let mut out = [0u8; 80];
            let blocks: u64 = 256 * 1024 * 1024; // 1 TiB in 4KB blocks
            let bfree: u64 = if vfs.is_read_only() {
                0
            } else {
                128 * 1024 * 1024
            };
            out[0..8].copy_from_slice(&blocks.to_ne_bytes());
            out[8..16].copy_from_slice(&bfree.to_ne_bytes());
            out[16..24].copy_from_slice(&bfree.to_ne_bytes());
            out[24..32].copy_from_slice(&1_000_000u64.to_ne_bytes());
            out[32..40]
                .copy_from_slice(&(if vfs.is_read_only() { 0u64 } else { 500_000 }).to_ne_bytes());
            out[40..44].copy_from_slice(&4096u32.to_ne_bytes());
            out[44..48].copy_from_slice(&255u32.to_ne_bytes());
            out[48..52].copy_from_slice(&4096u32.to_ne_bytes());
            Some(build_fuse_reply(hdr.unique, 0, &out))
        }
        _ => Some(build_fuse_reply(hdr.unique, -38, &[])), // ENOSYS
    }
}

fn vfs_err_to_linux_errno(err: &crate::mount::vfs::VfsError) -> i32 {
    use crate::mount::vfs::VfsError;
    match err {
        VfsError::NotFound => 2,          // ENOENT
        VfsError::Io(_) => 5,             // EIO
        VfsError::PermissionDenied => 13, // EACCES
        VfsError::AlreadyExists => 17,    // EEXIST
        VfsError::NotDir => 20,           // ENOTDIR
        VfsError::IsDir => 21,            // EISDIR
        VfsError::InvalidInput(_) => 22,  // EINVAL
        VfsError::ReadOnly => 30,         // EROFS
        VfsError::NotEmpty => 39,         // ENOTEMPTY
        VfsError::StaleHandle => 116,     // ESTALE
    }
}

pub async fn mount_fuse_linux(
    vfs: Arc<VfsEngine>,
    mount_point: PathBuf,
    created_mount_dir: bool,
) -> Result<RunningMount> {
    #[cfg(target_os = "linux")]
    {
        linux_impl::mount_impl(vfs, mount_point, created_mount_dir).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (vfs, mount_point, created_mount_dir);
        Err(Error::new_config(
            "内置零依赖 FUSE3 后端仅在 Linux 上运行；macOS 请使用内置 NFSv3 Loopback，Windows 请使用 WebDAV 后端",
        ))
    }
}

pub fn invoke_os_unmount_fuse(mount_point: &Path, force: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux_impl::unmount_impl(mount_point, force)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mount_point, force);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::io::{FromRawFd, RawFd};
    use std::process::Command;

    use log::{debug, info, warn};
    use tokio::sync::oneshot;

    use crate::core::mount_config::MountBackendKind;
    use crate::mount::backend::spawn_background_flusher;

    fn open_fuse_fd_via_fusermount(mount_point: &Path, read_only: bool) -> Result<RawFd> {
        let mut fds = [0i32; 2];
        let rc = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
        if rc != 0 {
            return Err(Error::new_io("创建 FUSE socketpair 失败"));
        }
        let parent_sock = fds[0];
        let child_sock = fds[1];

        let mut opts = String::from("fsname=mpfm,subtype=mpfm");
        if read_only {
            opts.push_str(",ro");
        }

        let helper = if Command::new("fusermount3")
            .arg("--version")
            .output()
            .is_ok()
        {
            "fusermount3"
        } else {
            "fusermount"
        };

        let status = Command::new(helper)
            .env("_FUSE_COMMFD", child_sock.to_string())
            .args(["-o", &opts, "--", &mount_point.to_string_lossy()])
            .status();

        unsafe {
            libc::close(child_sock);
        }

        let status = match status {
            Ok(s) if s.success() => s,
            Ok(s) => {
                unsafe { libc::close(parent_sock) };
                return Err(Error::new_io(&format!(
                    "{} 挂载失败 ({})，请确认已安装 fuse3 并有 /dev/fuse 访问权限",
                    helper, s
                )));
            }
            Err(e) => {
                unsafe { libc::close(parent_sock) };
                return Err(Error::new_io(&format!("调用 {} 失败: {}", helper, e)));
            }
        };
        let _ = status;

        // 从 parent_sock 接收 SCM_RIGHTS 传递的 /dev/fuse 文件描述符
        let fuse_fd = recv_fd(parent_sock);
        unsafe {
            libc::close(parent_sock);
        }
        fuse_fd
    }

    fn recv_fd(sock: RawFd) -> Result<RawFd> {
        let mut data_buf = [0u8; 4];
        let mut iov = libc::iovec {
            iov_base: data_buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: data_buf.len(),
        };
        let mut cmsg_buf = [0u8; 64];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = cmsg_buf.len() as _;

        let n = unsafe { libc::recvmsg(sock, &mut msg, 0) };
        if n < 0 {
            return Err(Error::new_io("从 fusermount 接收 /dev/fuse 描述符失败"));
        }

        let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        if cmsg.is_null() {
            return Err(Error::new_io("fusermount 未返回有效的 /dev/fuse 控制消息"));
        }
        let fd_ptr = unsafe { libc::CMSG_DATA(cmsg) as *const RawFd };
        let fd = unsafe { std::ptr::read_unaligned(fd_ptr) };
        if fd < 0 {
            return Err(Error::new_io("接收到无效的 /dev/fuse fd"));
        }
        Ok(fd)
    }

    pub async fn mount_impl(
        vfs: Arc<VfsEngine>,
        mount_point: PathBuf,
        created_mount_dir: bool,
    ) -> Result<RunningMount> {
        let fuse_fd = open_fuse_fd_via_fusermount(&mount_point, vfs.is_read_only())?;
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (flusher_stop_tx, flusher_task) = spawn_background_flusher(vfs.clone());
        let rt = tokio::runtime::Handle::current();

        let server_task = tokio::task::spawn_blocking(move || {
            info!("Linux FUSE3 循环已启动 (fd={})", fuse_fd);
            let mut fuse_file = unsafe { std::fs::File::from_raw_fd(fuse_fd) };
            let mut buf = vec![0u8; 1024 * 1024 + 4096];
            loop {
                if shutdown_rx.try_recv().is_ok() {
                    break;
                }
                match fuse_file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let pkt = &buf[..n];
                        if let Some(reply) = rt.block_on(dispatch_fuse_request(&vfs, pkt, uid, gid))
                        {
                            if let Err(err) = fuse_file.write_all(&reply) {
                                debug!("FUSE 写入响应结束: {}", err);
                            }
                        }
                    }
                    Err(err) => {
                        if err.raw_os_error() == Some(libc::ENODEV) {
                            info!("Linux FUSE 卷已被卸载");
                            break;
                        }
                        if err.raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        warn!("读取 /dev/fuse 错误: {}", err);
                        break;
                    }
                }
            }
        });

        let mp_for_unmount = mount_point.clone();
        let unmount_fn = Box::new(move |force: bool| unmount_impl(&mp_for_unmount, force));

        Ok(RunningMount::new(
            MountBackendKind::Fuse,
            mount_point,
            created_mount_dir,
            None,
            shutdown_tx,
            flusher_stop_tx,
            unmount_fn,
            server_task,
            flusher_task,
        ))
    }

    pub fn unmount_impl(mount_point: &Path, force: bool) -> Result<()> {
        let mp = mount_point.to_string_lossy().into_owned();
        let helper = if Command::new("fusermount3")
            .arg("--version")
            .output()
            .is_ok()
        {
            "fusermount3"
        } else {
            "fusermount"
        };
        let mut cmd = Command::new(helper);
        if force {
            cmd.args(["-u", "-z", &mp]);
        } else {
            cmd.args(["-u", &mp]);
        }
        let output = cmd
            .output()
            .map_err(|e| Error::new_io(&format!("执行 {} 卸载失败: {}", helper, e)))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.contains("not found in /etc/mtab") || stderr.contains("not mounted") {
            return Ok(());
        }
        Err(Error::new_io(&format!("卸载 {} 失败: {}", mp, stderr)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mount::protocol_profile::MountProtocolProfile;
    use crate::mount::vfs::inode::ROOT_INODE;
    use crate::mount::vfs::VfsConfig;
    use opendal::services::Fs;
    use opendal::Operator;
    use std::time::Duration;
    use tempfile::TempDir;

    fn build_fuse_req(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        let len = (FuseInHeader::SIZE + body.len()) as u32;
        let mut req = Vec::with_capacity(len as usize);
        req.extend_from_slice(&len.to_ne_bytes());
        req.extend_from_slice(&opcode.to_ne_bytes());
        req.extend_from_slice(&unique.to_ne_bytes());
        req.extend_from_slice(&nodeid.to_ne_bytes());
        req.extend_from_slice(&1000u32.to_ne_bytes());
        req.extend_from_slice(&1000u32.to_ne_bytes());
        req.extend_from_slice(&1234u32.to_ne_bytes());
        req.extend_from_slice(&0u32.to_ne_bytes());
        req.extend_from_slice(body);
        req
    }

    #[tokio::test]
    async fn fuse_dispatcher_handles_init_lookup_read_and_ro_access() {
        let remote = TempDir::new().unwrap();
        std::fs::write(remote.path().join("doc.txt"), b"Linux FUSE3!").unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "fuse-test".to_string(),
                sub_prefix: "/".to_string(),
                read_only: true,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                read_cache_max_bytes: 4 * 1024 * 1024,
                read_cache_dir: None,
                write_spool_dir: None,
                profile: MountProtocolProfile::for_test_backend(),
            },
        );

        // INIT
        let init_rep =
            dispatch_fuse_request(&vfs, &build_fuse_req(FUSE_INIT, 1, 0, &[]), 1000, 1000)
                .await
                .unwrap();
        let err = i32::from_ne_bytes(init_rep[4..8].try_into().unwrap());
        assert_eq!(err, 0);

        // LOOKUP "doc.txt"
        let lookup_rep = dispatch_fuse_request(
            &vfs,
            &build_fuse_req(FUSE_LOOKUP, 2, ROOT_INODE, b"doc.txt\0"),
            1000,
            1000,
        )
        .await
        .unwrap();
        assert_eq!(i32::from_ne_bytes(lookup_rep[4..8].try_into().unwrap()), 0);
        let ino = u64::from_ne_bytes(lookup_rep[16..24].try_into().unwrap());

        // READ
        let mut read_body = vec![0u8; 20];
        read_body[8..16].copy_from_slice(&6u64.to_ne_bytes());
        read_body[16..20].copy_from_slice(&6u32.to_ne_bytes());
        let read_rep = dispatch_fuse_request(
            &vfs,
            &build_fuse_req(FUSE_READ, 3, ino, &read_body),
            1000,
            1000,
        )
        .await
        .unwrap();
        assert_eq!(&read_rep[16..], b"FUSE3!");

        // ACCESS(W_OK=2) in read-only mode returns -EROFS (-30)
        let acc_rep = dispatch_fuse_request(
            &vfs,
            &build_fuse_req(FUSE_ACCESS, 4, ROOT_INODE, &2u32.to_ne_bytes()),
            1000,
            1000,
        )
        .await
        .unwrap();
        assert_eq!(i32::from_ne_bytes(acc_rep[4..8].try_into().unwrap()), -30);
    }

    #[tokio::test]
    async fn fuse_fsync_propagates_commit_failure_instead_of_returning_ok() {
        let remote = TempDir::new().unwrap();
        let spool = TempDir::new().unwrap();
        let op = Operator::new(Fs::default().root(&remote.path().to_string_lossy()))
            .unwrap()
            .finish();
        let vfs = VfsEngine::new(
            op,
            VfsConfig {
                connection_id: "fuse-fsync-err".to_string(),
                sub_prefix: "/".to_string(),
                read_only: false,
                ignore_os_junk: true,
                dir_cache_ttl: Duration::from_secs(60),
                read_cache_max_bytes: 4 * 1024 * 1024,
                read_cache_dir: None,
                write_spool_dir: Some(spool.path().to_path_buf()),
                profile: MountProtocolProfile::for_test_backend(),
            },
        );

        let f = vfs.create_file(ROOT_INODE, "fail.txt").await.unwrap();
        vfs.write(f.ino, 0, b"data").await.unwrap();

        // Remove the remote root directory so remote upload fails with I/O error
        std::fs::remove_dir_all(remote.path()).unwrap();
        // Place a regular file at remote root path so parent creation fails
        std::fs::write(remote.path(), b"blocker").unwrap();

        let fsync_rep = dispatch_fuse_request(
            &vfs,
            &build_fuse_req(FUSE_FSYNC, 9, f.ino, &[0u8; 16]),
            1000,
            1000,
        )
        .await
        .unwrap();
        let err_code = i32::from_ne_bytes(fsync_rep[4..8].try_into().unwrap());
        assert!(
            err_code < 0,
            "FUSE_FSYNC must propagate error on failed commit, got {}",
            err_code
        );
    }
}
