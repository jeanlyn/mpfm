use icu_normalizer::ComposingNormalizer;

/// 将任意 Unicode 字符串归一化为 NFC（解决 macOS Finder NFD 中文/重音文件名与 S3/Linux NFC 键不匹配问题）
pub fn normalize_nfc(input: &str) -> String {
    if input.is_ascii() {
        return input.to_string();
    }
    ComposingNormalizer::new_nfc().normalize(input).into_owned()
}

/// 规范化 VFS 内部路径：
/// - 根目录统一为 `"/"`
/// - 非根目录为 `"/a/b"`（无尾部斜杠）
/// - 拒绝包含 `..` 的路径穿越
/// - 自动执行 Unicode NFC 归一化
pub fn normalize_vfs_path(raw: &str) -> Option<String> {
    let nfc = normalize_nfc(raw);
    let mut parts: Vec<&str> = Vec::new();
    for seg in nfc.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        Some("/".to_string())
    } else {
        Some(format!("/{}", parts.join("/")))
    }
}

/// 拼接父目录 VFS 路径与单级文件名（含 NFC 归一化与穿越检查）
pub fn join_vfs_child(parent: &str, name: &str) -> Option<String> {
    let decoded = decode_local_name(name);
    let nfc_name = normalize_nfc(&decoded);
    if nfc_name.is_empty()
        || nfc_name == "."
        || nfc_name == ".."
        || nfc_name.contains('/')
        || nfc_name.contains('\\')
        || nfc_name.contains('\0')
    {
        return None;
    }
    let norm_parent = normalize_vfs_path(parent)?;
    if norm_parent == "/" {
        Some(format!("/{}", nfc_name))
    } else {
        Some(format!("{}/{}", norm_parent, nfc_name))
    }
}

/// 获取 VFS 路径的父目录与文件名
pub fn split_vfs_parent(path: &str) -> (String, String) {
    let norm = normalize_vfs_path(path).unwrap_or_else(|| "/".to_string());
    if norm == "/" {
        return ("/".to_string(), String::new());
    }
    match norm.rsplit_once('/') {
        Some(("", name)) => ("/".to_string(), name.to_string()),
        Some((parent, name)) => (parent.to_string(), name.to_string()),
        None => ("/".to_string(), norm),
    }
}

/// 将 VFS 路径与挂载子前缀组合为 OpenDAL 对象键（不含前导 `/`；目录以 `/` 结尾，根目录返回 `""` 或 `"prefix/"`）
pub fn to_opendal_key(sub_prefix: &str, vfs_path: &str, is_dir: bool) -> String {
    let prefix = sub_prefix.trim().trim_matches('/');
    let rel = vfs_path.trim().trim_matches('/');
    let combined = match (prefix.is_empty(), rel.is_empty()) {
        (true, true) => String::new(),
        (false, true) => prefix.to_string(),
        (true, false) => rel.to_string(),
        (false, false) => format!("{}/{}", prefix, rel),
    };
    if combined.is_empty() {
        String::new()
    } else if is_dir {
        format!("{}/", combined)
    } else {
        combined
    }
}

/// 将包含 Windows 非法字符的远端单级文件名可逆映射为本地可显示名称（非 Windows 平台保持原样）
pub fn encode_local_name(remote_name: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        encode_windows_safe_name(remote_name)
    }
    #[cfg(not(target_os = "windows"))]
    {
        remote_name.to_string()
    }
}

/// 将本地展示文件名还原为远端原始文件名（非 Windows 平台保持原样）
pub fn decode_local_name(local_name: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        decode_windows_safe_name(local_name)
    }
    #[cfg(not(target_os = "windows"))]
    {
        local_name.to_string()
    }
}

/// 可逆 Windows 非法字符编码表（与 rclone Unicode PUA 风格一致，独立暴露以便全平台单元测试）
pub fn encode_windows_safe_name(remote_name: &str) -> String {
    let mut out = String::with_capacity(remote_name.len());
    for ch in remote_name.chars() {
        match ch {
            '<' => out.push('\u{F03C}'),
            '>' => out.push('\u{F03E}'),
            ':' => out.push('\u{F03A}'),
            '"' => out.push('\u{F022}'),
            '|' => out.push('\u{F07C}'),
            '?' => out.push('\u{F03F}'),
            '*' => out.push('\u{F02A}'),
            _ => out.push(ch),
        }
    }
    out
}

pub fn decode_windows_safe_name(local_name: &str) -> String {
    let mut out = String::with_capacity(local_name.len());
    for ch in local_name.chars() {
        match ch {
            '\u{F03C}' => out.push('<'),
            '\u{F03E}' => out.push('>'),
            '\u{F03A}' => out.push(':'),
            '\u{F022}' => out.push('"'),
            '\u{F07C}' => out.push('|'),
            '\u{F03F}' => out.push('?'),
            '\u{F02A}' => out.push('*'),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_macos_nfd_to_nfc() {
        // "é" in NFD (e + combining acute accent U+0301) vs NFC (U+00E9)
        let nfd = "re\u{0301}sume\u{0301}.pdf";
        let nfc = "résumé.pdf";
        assert_ne!(nfd, nfc);
        assert_eq!(normalize_nfc(nfd), nfc);
        assert_eq!(
            join_vfs_child("/文档", nfd).as_deref(),
            Some("/文档/résumé.pdf")
        );

        // Hangul NFD (macOS Finder classic issue) -> NFC
        let hangul_nfd = "\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}.txt";
        let hangul_nfc = "한글.txt";
        assert_eq!(normalize_nfc(hangul_nfd), hangul_nfc);
    }

    #[test]
    fn builds_opendal_keys_with_sub_prefix() {
        assert_eq!(to_opendal_key("/", "/", true), "");
        assert_eq!(to_opendal_key("/", "/a/b.txt", false), "a/b.txt");
        assert_eq!(to_opendal_key("/", "/a/b", true), "a/b/");
        assert_eq!(to_opendal_key("/prod/2026", "/", true), "prod/2026/");
        assert_eq!(
            to_opendal_key("/prod/2026/", "/report.csv", false),
            "prod/2026/report.csv"
        );
    }

    #[test]
    fn windows_illegal_chars_roundtrip() {
        let orig = "log:2026-12-04?a=1*<ok>|\"x\"";
        let enc = encode_windows_safe_name(orig);
        assert!(!enc.contains(':'));
        assert!(!enc.contains('?'));
        assert!(!enc.contains('*'));
        assert_eq!(decode_windows_safe_name(&enc), orig);
    }

    #[test]
    fn rejects_parent_traversal() {
        assert!(normalize_vfs_path("/a/../b").is_none());
        assert!(join_vfs_child("/a", "..").is_none());
        assert!(join_vfs_child("/a", "x/y").is_none());
    }
}
