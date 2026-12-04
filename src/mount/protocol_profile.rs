use std::time::Duration;

use crate::core::error::{Error, Result};

/// 按协议特性差异化生成的挂载性能与行为配置
#[derive(Debug, Clone)]
pub struct MountProtocolProfile {
    pub protocol_type: String,
    /// 最大并发读请求数（S3 可高并发，FTP 严控 1~2 防止被服务端踢下线）
    pub max_read_concurrency: usize,
    /// 最大并发上传回写数
    pub max_write_concurrency: usize,
    /// 分块读缓存单块大小（字节）
    pub chunk_size: usize,
    /// 检测到顺序读时向前预取的块数
    pub read_ahead_chunks: usize,
    /// 是否原生支持高效 Range Read
    pub supports_range_read: bool,
    /// 协议是否支持原生原子 Rename（S3 为 false，需要 copy+delete）
    pub supports_atomic_rename: bool,
    /// 是否使用对象存储虚拟目录前缀语义
    pub virtual_directories: bool,
    /// 常规写入静默触发上传窗口
    pub write_debounce: Duration,
    /// 编辑器原子保存临时文件（.sb-* / *.tmp / ~$*）延长防抖窗口
    pub atomic_save_debounce: Duration,
    /// 元数据目录缓存默认 TTL
    pub default_dir_ttl: Duration,
    /// 负缓存（ENOENT）TTL
    pub negative_cache_ttl: Duration,
    /// 长连接心跳间隔（FTP 需要定期保活）
    pub keepalive_interval: Option<Duration>,
}

impl MountProtocolProfile {
    /// 校验协议是否允许通过 VFS 挂载，并返回最优运行参数
    pub fn for_protocol(protocol_type: &str) -> Result<Self> {
        let lower = protocol_type.trim().to_lowercase();
        match lower.as_str() {
            "fs" => Err(Error::new_config(
                "本地文件系统 (FS) 连接本身已是本地目录，为防止自挂载死循环，无需挂载；请直接在 Finder/文件管理器中打开",
            )),
            "s3" | "oss" | "cos" | "r2" | "gcs" | "azblob" => Ok(Self {
                protocol_type: lower,
                max_read_concurrency: 6,
                max_write_concurrency: 3,
                chunk_size: 2 * 1024 * 1024, // 2 MiB
                read_ahead_chunks: 3,
                supports_range_read: true,
                supports_atomic_rename: false,
                virtual_directories: true,
                write_debounce: Duration::from_millis(1200),
                atomic_save_debounce: Duration::from_millis(4500),
                default_dir_ttl: Duration::from_secs(60),
                negative_cache_ttl: Duration::from_secs(4),
                keepalive_interval: None,
            }),
            "ftp" | "ftps" => Ok(Self {
                protocol_type: lower,
                max_read_concurrency: 1,
                max_write_concurrency: 1,
                chunk_size: 1024 * 1024, // 1 MiB
                read_ahead_chunks: 1,
                supports_range_read: false,
                // OpenDAL services-ftp 不提供 rename/copy 能力，VFS 层自动走流式读写+删除回退
                supports_atomic_rename: false,
                virtual_directories: false,
                write_debounce: Duration::from_millis(1500),
                atomic_save_debounce: Duration::from_millis(4500),
                default_dir_ttl: Duration::from_secs(45),
                negative_cache_ttl: Duration::from_secs(3),
                keepalive_interval: Some(Duration::from_secs(30)),
            }),
            other => Ok(Self {
                protocol_type: other.to_string(),
                max_read_concurrency: 3,
                max_write_concurrency: 2,
                chunk_size: 2 * 1024 * 1024,
                read_ahead_chunks: 2,
                supports_range_read: true,
                supports_atomic_rename: true,
                virtual_directories: false,
                write_debounce: Duration::from_millis(1200),
                atomic_save_debounce: Duration::from_millis(4500),
                default_dir_ttl: Duration::from_secs(60),
                negative_cache_ttl: Duration::from_secs(3),
                keepalive_interval: None,
            }),
        }
    }

    /// 供内部集成测试使用的配置（允许在测试中挂载 OpenDAL fs 模拟远端）
    #[cfg(test)]
    pub fn for_test_backend() -> Self {
        Self {
            protocol_type: "test".to_string(),
            max_read_concurrency: 4,
            max_write_concurrency: 2,
            chunk_size: 64 * 1024,
            read_ahead_chunks: 2,
            supports_range_read: true,
            supports_atomic_rename: true,
            virtual_directories: false,
            write_debounce: Duration::from_millis(80),
            atomic_save_debounce: Duration::from_millis(250),
            default_dir_ttl: Duration::from_secs(10),
            negative_cache_ttl: Duration::from_secs(2),
            keepalive_interval: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_local_fs_loopback_mount() {
        let err = MountProtocolProfile::for_protocol("fs").unwrap_err();
        assert!(err.to_string().contains("本地"));
    }

    #[test]
    fn differentiates_s3_and_ftp_concurrency() {
        let s3 = MountProtocolProfile::for_protocol("s3").unwrap();
        let ftp = MountProtocolProfile::for_protocol("ftp").unwrap();
        assert!(s3.max_read_concurrency >= 4);
        assert!(s3.supports_range_read);
        assert!(s3.virtual_directories);
        assert_eq!(ftp.max_read_concurrency, 1);
        assert!(!ftp.supports_range_read);
        assert!(ftp.keepalive_interval.is_some());
    }
}
