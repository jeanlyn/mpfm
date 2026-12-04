use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::mount::vfs::{VfsError, VfsResult};

/// 单条 ONC-RPC 消息最大尺寸（8 MiB，足够承载 1 MiB READ/WRITE 及开销，防止恶意内存膨胀）
pub const MAX_RPC_RECORD_BYTES: usize = 8 * 1024 * 1024;

pub const RPC_CALL: u32 = 0;
pub const RPC_REPLY: u32 = 1;
pub const RPC_VERSION: u32 = 2;

pub const MSG_ACCEPTED: u32 = 0;
pub const MSG_DENIED: u32 = 1;
pub const ACCEPT_SUCCESS: u32 = 0;
pub const ACCEPT_PROG_UNAVAIL: u32 = 1;
pub const ACCEPT_PROG_MISMATCH: u32 = 2;
pub const ACCEPT_PROC_UNAVAIL: u32 = 3;
pub const ACCEPT_GARBAGE_ARGS: u32 = 4;

pub const REJECT_AUTH_ERROR: u32 = 1;
pub const AUTH_TOOWEAK: u32 = 5;

pub const AUTH_NONE: u32 = 0;
pub const AUTH_SYS: u32 = 1;

/// 零拷贝切片 XDR 解码器（Big-Endian + 4 字节对齐）
pub struct XdrReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> XdrReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub fn read_u32(&mut self) -> VfsResult<u32> {
        if self.remaining() < 4 {
            return Err(VfsError::InvalidInput("XDR truncated u32".into()));
        }
        let val = u32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(val)
    }

    pub fn read_u64(&mut self) -> VfsResult<u64> {
        if self.remaining() < 8 {
            return Err(VfsError::InvalidInput("XDR truncated u64".into()));
        }
        let val = u64::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
            self.buf[self.pos + 4],
            self.buf[self.pos + 5],
            self.buf[self.pos + 6],
            self.buf[self.pos + 7],
        ]);
        self.pos += 8;
        Ok(val)
    }

    pub fn read_bool(&mut self) -> VfsResult<bool> {
        Ok(self.read_u32()? != 0)
    }

    pub fn read_fixed(&mut self, len: usize) -> VfsResult<&'a [u8]> {
        let padded = align4(len);
        if self.remaining() < padded {
            return Err(VfsError::InvalidInput("XDR truncated fixed opaque".into()));
        }
        let slice = &self.buf[self.pos..self.pos + len];
        self.pos += padded;
        Ok(slice)
    }

    pub fn read_opaque(&mut self) -> VfsResult<&'a [u8]> {
        let len = self.read_u32()? as usize;
        if len > MAX_RPC_RECORD_BYTES {
            return Err(VfsError::InvalidInput("XDR opaque exceeds max size".into()));
        }
        self.read_fixed(len)
    }

    pub fn read_string(&mut self) -> VfsResult<String> {
        let bytes = self.read_opaque()?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    pub fn skip_opaque_auth(&mut self) -> VfsResult<u32> {
        let flavor = self.read_u32()?;
        let _body = self.read_opaque()?;
        Ok(flavor)
    }
}

/// XDR 编码器（Big-Endian + 自动 4 字节零填充）
pub struct XdrWriter {
    buf: Vec<u8>,
}

impl XdrWriter {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn write_u32(&mut self, val: u32) {
        self.buf.extend_from_slice(&val.to_be_bytes());
    }

    pub fn write_u64(&mut self, val: u64) {
        self.buf.extend_from_slice(&val.to_be_bytes());
    }

    pub fn write_bool(&mut self, val: bool) {
        self.write_u32(if val { 1 } else { 0 });
    }

    pub fn write_fixed(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        let pad = pad4(data.len());
        for _ in 0..pad {
            self.buf.push(0);
        }
    }

    pub fn write_opaque(&mut self, data: &[u8]) {
        self.write_u32(data.len() as u32);
        self.write_fixed(data);
    }

    pub fn write_string(&mut self, s: &str) {
        self.write_opaque(s.as_bytes());
    }

    /// 写入标准 ONC-RPC v2 Accepted Reply 头部
    pub fn write_rpc_reply_header(&mut self, xid: u32, accept_stat: u32) {
        self.write_u32(xid);
        self.write_u32(RPC_REPLY);
        self.write_u32(MSG_ACCEPTED);
        // AUTH_NONE verifier
        self.write_u32(AUTH_NONE);
        self.write_u32(0);
        self.write_u32(accept_stat);
    }

    /// 写入 ONC-RPC v2 Auth Denied 头部（拒绝非本用户或弱认证本地连接）
    pub fn write_rpc_auth_error(&mut self, xid: u32, auth_stat: u32) {
        self.write_u32(xid);
        self.write_u32(RPC_REPLY);
        self.write_u32(MSG_DENIED);
        self.write_u32(REJECT_AUTH_ERROR);
        self.write_u32(auth_stat);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpcAuthCred {
    None,
    Sys { uid: u32, gid: u32 },
    Other(u32),
}

#[derive(Debug)]
pub struct RpcCallHeader {
    pub xid: u32,
    pub prog: u32,
    pub vers: u32,
    pub proc_num: u32,
    pub cred: RpcAuthCred,
}

pub fn parse_rpc_call_header(reader: &mut XdrReader<'_>) -> VfsResult<RpcCallHeader> {
    let xid = reader.read_u32()?;
    let mtype = reader.read_u32()?;
    if mtype != RPC_CALL {
        return Err(VfsError::InvalidInput(format!(
            "unexpected RPC message type: {}",
            mtype
        )));
    }
    let rpcvers = reader.read_u32()?;
    if rpcvers != RPC_VERSION {
        return Err(VfsError::InvalidInput(format!(
            "unsupported RPC version: {}",
            rpcvers
        )));
    }
    let prog = reader.read_u32()?;
    let vers = reader.read_u32()?;
    let proc_num = reader.read_u32()?;
    let cred_flavor = reader.read_u32()?;
    let cred_body = reader.read_opaque()?;
    let cred = match cred_flavor {
        AUTH_NONE => RpcAuthCred::None,
        AUTH_SYS => {
            let mut cr = XdrReader::new(cred_body);
            let _stamp = cr.read_u32()?;
            let _machine = cr.read_string()?;
            let uid = cr.read_u32()?;
            let gid = cr.read_u32()?;
            RpcAuthCred::Sys { uid, gid }
        }
        other => RpcAuthCred::Other(other),
    };
    let _verf_flavor = reader.skip_opaque_auth()?;
    Ok(RpcCallHeader {
        xid,
        prog,
        vers,
        proc_num,
        cred,
    })
}

/// 按 RFC 5531 Record Marking 协议从 TCP 流读取一条完整 RPC 消息；EOF 返回 `Ok(None)`
pub async fn read_rpc_record<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut message = Vec::new();
    loop {
        let mut header = [0u8; 4];
        match reader.read_exact(&mut header).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && message.is_empty() => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        }
        let raw = u32::from_be_bytes(header);
        let is_last = (raw & 0x8000_0000) != 0;
        let frag_len = (raw & 0x7FFF_FFFF) as usize;
        if message.len().saturating_add(frag_len) > MAX_RPC_RECORD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "RPC record exceeds max size",
            ));
        }
        let start = message.len();
        message.resize(start + frag_len, 0);
        if frag_len > 0 {
            reader.read_exact(&mut message[start..]).await?;
        }
        if is_last {
            return Ok(Some(message));
        }
    }
}

/// 按 RFC 5531 Record Marking 协议将一条完整 RPC 响应写入 TCP 流
pub async fn write_rpc_record<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> std::io::Result<()> {
    let len = payload.len() as u32;
    let header = (0x8000_0000u32 | len).to_be_bytes();
    writer.write_all(&header).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

#[inline]
pub fn align4(len: usize) -> usize {
    (len + 3) & !3
}

#[inline]
pub fn pad4(len: usize) -> usize {
    (4 - (len & 3)) & 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdr_roundtrip_primitives_and_padding() {
        let mut w = XdrWriter::with_capacity(64);
        w.write_u32(0x1234_5678);
        w.write_u64(0xDEAD_BEEF_CAFE_BABE);
        w.write_string("hello"); // 5 bytes -> padded to 8
        w.write_bool(true);
        let bytes = w.into_bytes();
        assert_eq!(bytes.len(), 4 + 8 + 4 + 8 + 4);

        let mut r = XdrReader::new(&bytes);
        assert_eq!(r.read_u32().unwrap(), 0x1234_5678);
        assert_eq!(r.read_u64().unwrap(), 0xDEAD_BEEF_CAFE_BABE);
        assert_eq!(r.read_string().unwrap(), "hello");
        assert!(r.read_bool().unwrap());
        assert_eq!(r.remaining(), 0);
    }
}
