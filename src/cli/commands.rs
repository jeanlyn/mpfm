use clap::{Arg, ArgAction, ArgGroup, Command};

/// 构建命令行界面
pub fn build_cli() -> Command {
    Command::new("mpfm")
        .about("多协议文件管理器")
        .version(env!("CARGO_PKG_VERSION"))
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("connection")
                .about("管理连接配置")
                .subcommand_required(true)
                .subcommand(Command::new("list").about("列出所有连接"))
                .subcommand(
                    Command::new("show")
                        .about("显示连接详情")
                        .arg(Arg::new("id").help("连接 ID").required(true)),
                )
                .subcommand(
                    Command::new("add")
                        .about("添加新连接")
                        .arg(
                            Arg::new("name")
                                .short('n')
                                .long("name")
                                .help("连接名称")
                                .required(true),
                        )
                        .arg(
                            Arg::new("type")
                                .short('t')
                                .long("type")
                                .help("协议类型 (s3, fs 等)")
                                .required(true),
                        )
                        .arg(
                            Arg::new("config")
                                .short('c')
                                .long("config")
                                .help("连接配置 (JSON 格式)")
                                .required(true),
                        ),
                )
                .subcommand(
                    Command::new("remove")
                        .about("删除连接")
                        .arg(Arg::new("id").help("连接 ID").required(true)),
                ),
        )
        .subcommand(
            Command::new("ls")
                .about("列出文件和目录")
                .arg(
                    Arg::new("connection")
                        .short('c')
                        .long("connection")
                        .help("连接 ID")
                        .required(true),
                )
                .arg(Arg::new("path").help("远程路径").default_value("/")),
        )
        .subcommand(
            Command::new("upload")
                .about("上传文件")
                .arg(
                    Arg::new("connection")
                        .short('c')
                        .long("connection")
                        .help("连接 ID")
                        .required(true),
                )
                .arg(Arg::new("local_path").help("本地文件路径").required(true))
                .arg(Arg::new("remote_path").help("远程文件路径").required(true)),
        )
        .subcommand(
            Command::new("download")
                .about("下载文件")
                .arg(
                    Arg::new("connection")
                        .short('c')
                        .long("connection")
                        .help("连接 ID")
                        .conflicts_with_all(["type", "config"]),
                )
                .arg(
                    Arg::new("type")
                        .short('t')
                        .long("type")
                        .help("协议类型 (s3, fs, ftp 等)")
                        .requires("config")
                        .conflicts_with("connection"),
                )
                .arg(
                    Arg::new("config")
                        .long("config")
                        .help("连接配置 (JSON 格式)")
                        .requires("type")
                        .conflicts_with("connection"),
                )
                .group(
                    ArgGroup::new("download_source")
                        .args(["connection", "type"])
                        .required(true),
                )
                .arg(Arg::new("remote_path").help("远程文件路径").required(true))
                .arg(Arg::new("local_path").help("本地文件路径").required(true)),
        )
        .subcommand(
            Command::new("rm")
                .about("删除文件或目录")
                .arg(
                    Arg::new("connection")
                        .short('c')
                        .long("connection")
                        .help("连接 ID")
                        .required(true),
                )
                .arg(Arg::new("path").help("远程路径").required(true))
                .arg(
                    Arg::new("recursive")
                        .short('r')
                        .long("recursive")
                        .help("递归删除目录")
                        .action(ArgAction::SetTrue),
                ),
        )
        .subcommand(
            Command::new("mkdir")
                .about("创建目录")
                .arg(
                    Arg::new("connection")
                        .short('c')
                        .long("connection")
                        .help("连接 ID")
                        .required(true),
                )
                .arg(Arg::new("path").help("远程路径").required(true)),
        )
        .subcommand(
            Command::new("stat")
                .about("获取文件或目录信息")
                .arg(
                    Arg::new("connection")
                        .short('c')
                        .long("connection")
                        .help("连接 ID")
                        .required(true),
                )
                .arg(Arg::new("path").help("远程路径").required(true)),
        )
        .subcommand(
            Command::new("mount")
                .about("将远程连接挂载到本地目录/盘符（默认只读，按 Ctrl-C 安全弹出）")
                .subcommand(Command::new("list").about("列出当前活跃及已保存的本地挂载"))
                .arg(
                    Arg::new("connection")
                        .short('c')
                        .long("connection")
                        .help("连接 ID"),
                )
                .arg(
                    Arg::new("path")
                        .short('p')
                        .long("path")
                        .help("自定义挂载目录或 Windows 盘符（留空使用安全默认路径 ~/MPFM/<名称>）"),
                )
                .arg(
                    Arg::new("prefix")
                        .long("prefix")
                        .help("仅挂载远端指定子路径前缀（默认 /）")
                        .default_value("/"),
                )
                .arg(
                    Arg::new("read_write")
                        .long("read-write")
                        .help("开启读写模式（默认只读以防误删远端数据）")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("backend")
                        .long("backend")
                        .help("挂载后端引擎 (auto, nfs, fuse, webdav)")
                        .default_value("auto"),
                )
                .arg(
                    Arg::new("no_reveal")
                        .long("no-reveal")
                        .help("挂载后不自动打开系统文件管理器")
                        .action(ArgAction::SetTrue),
                ),
        )
        .subcommand(
            Command::new("umount")
                .about("安全弹出本地挂载点")
                .arg(Arg::new("target").help("连接 ID 或挂载路径").required(true))
                .arg(
                    Arg::new("force")
                        .short('f')
                        .long("force")
                        .help("强制弹出（目录正被占用时使用）")
                        .action(ArgAction::SetTrue),
                ),
        )
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::build_cli;

    #[test]
    fn download_accepts_inline_protocol_config_arguments() {
        let matches = build_cli().try_get_matches_from([
            "mpfm",
            "download",
            "--type",
            "ftp",
            "--config",
            r#"{"host":"ftp.example.com","port":"21","username":"demo","password":"secret"}"#,
            "/packages/app.tar.gz",
            "./app.tar.gz",
        ]);

        assert!(matches.is_ok());

        let matches = matches.unwrap();
        let download = matches.subcommand_matches("download").unwrap();

        assert_eq!(
            download.get_one::<String>("type").map(String::as_str),
            Some("ftp")
        );
        assert_eq!(
            download.get_one::<String>("config").map(String::as_str),
            Some(r#"{"host":"ftp.example.com","port":"21","username":"demo","password":"secret"}"#)
        );
    }

    #[test]
    fn download_requires_connection_or_inline_protocol_config() {
        let error = build_cli()
            .try_get_matches_from(["mpfm", "download", "/packages/app.tar.gz", "./app.tar.gz"])
            .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn mount_defaults_to_read_only_and_supports_list_and_umount() {
        let m = build_cli()
            .try_get_matches_from(["mpfm", "mount", "-c", "conn-123"])
            .unwrap();
        let sub = m.subcommand_matches("mount").unwrap();
        assert_eq!(
            sub.get_one::<String>("connection").map(String::as_str),
            Some("conn-123")
        );
        assert!(
            !sub.get_flag("read_write"),
            "CLI mount must default to read-only"
        );
        assert_eq!(
            sub.get_one::<String>("backend").map(String::as_str),
            Some("auto")
        );

        let rw = build_cli()
            .try_get_matches_from([
                "mpfm",
                "mount",
                "-c",
                "conn-123",
                "--read-write",
                "--prefix",
                "/logs",
                "--backend",
                "nfs",
            ])
            .unwrap();
        let rw_sub = rw.subcommand_matches("mount").unwrap();
        assert!(rw_sub.get_flag("read_write"));
        assert_eq!(
            rw_sub.get_one::<String>("prefix").map(String::as_str),
            Some("/logs")
        );

        let list = build_cli()
            .try_get_matches_from(["mpfm", "mount", "list"])
            .unwrap();
        assert!(list
            .subcommand_matches("mount")
            .unwrap()
            .subcommand_matches("list")
            .is_some());

        let um = build_cli()
            .try_get_matches_from(["mpfm", "umount", "/Users/me/MPFM/S3", "--force"])
            .unwrap();
        let um_sub = um.subcommand_matches("umount").unwrap();
        assert!(um_sub.get_flag("force"));
    }
}
