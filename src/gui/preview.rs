use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use calamine::{open_workbook_auto_from_rs, Data, Reader};
use gpui_kit::{Image, ImageFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Text,
    Json,
    Code,
    Image,
    Spreadsheet,
    Word,
    Pdf,
    Unsupported,
}

#[derive(Debug, Clone)]
pub struct SpreadsheetSheet {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub col_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub enum PreviewData {
    Text {
        text: String,
        encoding: String,
    },
    Json {
        raw: String,
        pretty: String,
        parse_error: Option<String>,
        is_pretty: bool,
    },
    Code {
        language: String,
        lines: Vec<String>,
    },
    Image {
        original_bytes: Vec<u8>,
        display_image: Arc<Image>,
        width: u32,
        height: u32,
        zoom: f32,
        rotation_deg: i32,
        is_svg: bool,
    },
    Spreadsheet {
        sheets: Vec<SpreadsheetSheet>,
        active_sheet: usize,
        page: usize,
        page_size: usize,
    },
    Word {
        paragraphs: Vec<String>,
        notice: Option<String>,
    },
    Pdf {
        size_bytes: usize,
        page_estimate: Option<usize>,
        temp_path: Option<PathBuf>,
    },
}

#[derive(Debug, Clone)]
pub struct PreviewModalState {
    pub connection_id: String,
    pub remote_path: String,
    pub file_name: String,
    pub file_size: Option<u64>,
    pub loading: bool,
    pub error: Option<String>,
    pub data: Option<PreviewData>,
}

/// 智能解码文本字节：
/// 1. 优先识别 UTF-8 / UTF-16LE / UTF-16BE BOM
/// 2. 尝试严格 UTF-8
/// 3. 回退到 GB18030（兼容中文 Windows/Excel 导出的 GBK/GB2312 文本与 CSV）
pub fn decode_text_smart(bytes: &[u8]) -> (String, &'static str) {
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (cow, _, _) = enc.decode(&bytes[bom_len..]);
        return (cow.into_owned(), enc.name());
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return (utf8.to_string(), "UTF-8");
    }
    let (cow, _, had_errors) = encoding_rs::GB18030.decode(bytes);
    if !had_errors {
        return (cow.into_owned(), "GB18030");
    }
    (String::from_utf8_lossy(bytes).into_owned(), "UTF-8 (lossy)")
}

/// 清理表格单元格内的换行/制表符，避免单行表格高度错乱或文字重叠
pub fn sanitize_cell_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' | '\t' => {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            }
            c if c.is_control() => {}
            c => {
                out.push(c);
                prev_space = false;
            }
        }
    }
    out.trim().to_string()
}

/// 将 calamine `Data` 单元格格式化为清晰可读的字符串（正确格式化日期与整数浮点）
pub fn format_excel_cell(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => sanitize_cell_text(s),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => {
            if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{:.0}", f)
            } else {
                // 避免 IEEE-754 浮点尾数噪点（如 12.300000000000001）
                let rounded = (f * 1e10).round() / 1e10;
                format!("{}", rounded)
            }
        }
        Data::Bool(b) => {
            if *b {
                "TRUE".to_string()
            } else {
                "FALSE".to_string()
            }
        }
        Data::DateTime(dt) => {
            if let Some(naive) = dt.as_datetime() {
                if naive.time() == chrono::NaiveTime::MIN {
                    naive.format("%Y-%m-%d").to_string()
                } else {
                    naive.format("%Y-%m-%d %H:%M:%S").to_string()
                }
            } else {
                dt.to_string()
            }
        }
        Data::DateTimeIso(s) | Data::DurationIso(s) => sanitize_cell_text(s),
        Data::Error(e) => format!("#{:?}", e),
    }
}

/// 生成 Excel 列标：0 -> A, 25 -> Z, 26 -> AA
pub fn excel_col_letter(mut idx: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push((b'A' + (idx % 26) as u8) as char);
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

pub fn detect_preview_kind(file_name: &str) -> PreviewKind {
    let lower = file_name.to_ascii_lowercase();
    if matches!(lower.as_str(), "readme" | "license" | ".gitignore" | ".env") {
        return PreviewKind::Text;
    }
    if matches!(lower.as_str(), "dockerfile" | "makefile") {
        return PreviewKind::Code;
    }

    let ext = Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");

    match ext {
        "txt" | "md" | "markdown" | "log" | "xml" | "ftl" | "env" | "cfg" | "properties" => {
            PreviewKind::Text
        }
        "json" | "jsonl" | "geojson" => PreviewKind::Json,
        "jsonc" | "js" | "jsx" | "ts" | "tsx" | "vue" | "py" | "java" | "c" | "cpp" | "h"
        | "hpp" | "cs" | "php" | "rb" | "go" | "rs" | "swift" | "kt" | "scala" | "html" | "htm"
        | "css" | "scss" | "sass" | "less" | "sql" | "sh" | "bash" | "zsh" | "ps1" | "bat"
        | "yaml" | "yml" | "toml" | "ini" | "conf" | "dockerfile" => PreviewKind::Code,
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tiff" | "tif" => {
            PreviewKind::Image
        }
        "xlsx" | "xls" | "xlsm" | "xlsb" | "csv" | "tsv" => PreviewKind::Spreadsheet,
        "docx" | "doc" => PreviewKind::Word,
        "pdf" => PreviewKind::Pdf,
        _ => PreviewKind::Unsupported,
    }
}

pub fn language_label(file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    if lower == "dockerfile" {
        return "Dockerfile".to_string();
    }
    if lower == "makefile" {
        return "Makefile".to_string();
    }
    let ext = Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("text");
    match ext {
        "rs" => "Rust",
        "ts" | "tsx" => "TypeScript",
        "js" | "jsx" => "JavaScript",
        "py" => "Python",
        "go" => "Go",
        "java" => "Java",
        "c" | "h" => "C",
        "cpp" | "hpp" => "C++",
        "cs" => "C#",
        "rb" => "Ruby",
        "php" => "PHP",
        "swift" => "Swift",
        "kt" => "Kotlin",
        "scala" => "Scala",
        "html" | "htm" => "HTML",
        "css" | "scss" | "sass" | "less" => "CSS",
        "sql" => "SQL",
        "sh" | "bash" | "zsh" => "Shell",
        "ps1" => "PowerShell",
        "yaml" | "yml" => "YAML",
        "toml" => "TOML",
        "ini" | "conf" => "Config",
        "jsonc" => "JSONC",
        "vue" => "Vue",
        other => other,
    }
    .to_string()
}

pub fn parse_preview_bytes(file_name: &str, bytes: Vec<u8>) -> Result<PreviewData, String> {
    match detect_preview_kind(file_name) {
        PreviewKind::Text => {
            let (text, enc) = decode_text_smart(&bytes);
            Ok(PreviewData::Text {
                text,
                encoding: enc.to_string(),
            })
        }
        PreviewKind::Json => {
            let (raw, _) = decode_text_smart(&bytes);
            match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(val) => {
                    let pretty = serde_json::to_string_pretty(&val).unwrap_or_else(|_| raw.clone());
                    Ok(PreviewData::Json {
                        raw,
                        pretty,
                        parse_error: None,
                        is_pretty: true,
                    })
                }
                Err(err) => Ok(PreviewData::Json {
                    raw: raw.clone(),
                    pretty: raw,
                    parse_error: Some(err.to_string()),
                    is_pretty: false,
                }),
            }
        }
        PreviewKind::Code => {
            let (text, _) = decode_text_smart(&bytes);
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            Ok(PreviewData::Code {
                language: language_label(file_name),
                lines,
            })
        }
        PreviewKind::Image => parse_image_preview(file_name, bytes),
        PreviewKind::Spreadsheet => parse_spreadsheet_preview(file_name, &bytes),
        PreviewKind::Word => parse_word_preview(file_name, &bytes),
        PreviewKind::Pdf => parse_pdf_preview(file_name, &bytes),
        PreviewKind::Unsupported => Err("暂不支持预览该文件类型".to_string()),
    }
}

fn parse_image_preview(file_name: &str, bytes: Vec<u8>) -> Result<PreviewData, String> {
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "svg" {
        let img = Arc::new(Image::from_bytes(ImageFormat::Svg, bytes.clone()));
        return Ok(PreviewData::Image {
            original_bytes: bytes,
            display_image: img,
            width: 0,
            height: 0,
            zoom: 1.0,
            rotation_deg: 0,
            is_svg: true,
        });
    }

    let decoded = image::load_from_memory(&bytes).map_err(|e| format!("无法解码图片: {}", e))?;
    let width = decoded.width();
    let height = decoded.height();

    let png_bytes = encode_png(&decoded)?;
    let display_image = Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes));

    Ok(PreviewData::Image {
        original_bytes: bytes,
        display_image,
        width,
        height,
        zoom: 1.0,
        rotation_deg: 0,
        is_svg: false,
    })
}

pub fn rebuild_rotated_image(
    original_bytes: &[u8],
    rotation_deg: i32,
) -> Result<(Arc<Image>, u32, u32), String> {
    let decoded =
        image::load_from_memory(original_bytes).map_err(|e| format!("无法解码图片: {}", e))?;
    let normalized = rotation_deg.rem_euclid(360);
    let rotated = match normalized {
        90 => decoded.rotate90(),
        180 => decoded.rotate180(),
        270 => decoded.rotate270(),
        _ => decoded,
    };
    let w = rotated.width();
    let h = rotated.height();
    let png_bytes = encode_png(&rotated)?;
    Ok((
        Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes)),
        w,
        h,
    ))
}

fn encode_png(img: &image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .map_err(|e| format!("图片编码失败: {}", e))?;
    Ok(buf.into_inner())
}

fn parse_csv_bytes(file_name: &str, bytes: &[u8], delimiter: u8) -> Result<PreviewData, String> {
    const MAX_ROWS: usize = 1000;
    let (decoded_text, _) = decode_text_smart(bytes);
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .has_headers(false)
        .from_reader(decoded_text.as_bytes());

    let mut all_rows: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    let mut max_cols = 0usize;
    for result in reader.records() {
        if all_rows.len() > MAX_ROWS {
            truncated = true;
            break;
        }
        if let Ok(record) = result {
            let row: Vec<String> = record.iter().map(sanitize_cell_text).collect();
            max_cols = max_cols.max(row.len());
            all_rows.push(row);
        }
    }

    let (mut headers, mut rows) = if all_rows.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        let h = all_rows.remove(0);
        (h, all_rows)
    };
    headers.resize(max_cols, String::new());
    for r in &mut rows {
        r.resize(max_cols, String::new());
    }

    Ok(PreviewData::Spreadsheet {
        sheets: vec![SpreadsheetSheet {
            name: file_name.to_string(),
            headers,
            rows,
            col_count: max_cols,
            truncated,
        }],
        active_sheet: 0,
        page: 0,
        page_size: 50,
    })
}

fn parse_spreadsheet_preview(file_name: &str, bytes: &[u8]) -> Result<PreviewData, String> {
    const MAX_SHEETS: usize = 5;
    const MAX_ROWS: usize = 1000;

    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "csv" || ext == "tsv" {
        let delimiter = if ext == "tsv" { b'\t' } else { b',' };
        return parse_csv_bytes(file_name, bytes, delimiter);
    }

    // 某些业务系统导出的 `.xls`/`.xlsx` 实际上是 CSV/TSV 文本：若 calamine 识别失败则自动回退 CSV 解析
    let mut workbook = match open_workbook_auto_from_rs(Cursor::new(bytes)) {
        Ok(wb) => wb,
        Err(err) => {
            if !bytes.starts_with(b"PK") && !bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
                let delim = if bytes.iter().take(1024).filter(|&&b| b == b'\t').count()
                    > bytes.iter().take(1024).filter(|&&b| b == b',').count()
                {
                    b'\t'
                } else {
                    b','
                };
                if let Ok(csv_data) = parse_csv_bytes(file_name, bytes, delim) {
                    return Ok(csv_data);
                }
            }
            return Err(format!("解析 Excel 文件失败: {}", err));
        }
    };

    let sheet_names: Vec<String> = workbook
        .sheet_names()
        .into_iter()
        .take(MAX_SHEETS)
        .collect();

    let mut sheets = Vec::new();
    for name in sheet_names {
        if let Ok(range) = workbook.worksheet_range(&name) {
            let mut all_rows: Vec<Vec<String>> = Vec::new();
            let mut truncated = false;
            let mut max_cols = 0usize;
            for row in range.rows() {
                if all_rows.len() > MAX_ROWS {
                    truncated = true;
                    break;
                }
                let formatted: Vec<String> = row.iter().map(format_excel_cell).collect();
                max_cols = max_cols.max(formatted.len());
                all_rows.push(formatted);
            }
            let (mut headers, mut rows) = if all_rows.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                let h = all_rows.remove(0);
                (h, all_rows)
            };
            headers.resize(max_cols, String::new());
            for r in &mut rows {
                r.resize(max_cols, String::new());
            }
            sheets.push(SpreadsheetSheet {
                name,
                headers,
                rows,
                col_count: max_cols,
                truncated,
            });
        }
    }

    if sheets.is_empty() {
        return Err("Excel 文件不包含可读取的工作表".to_string());
    }

    Ok(PreviewData::Spreadsheet {
        sheets,
        active_sheet: 0,
        page: 0,
        page_size: 50,
    })
}

fn parse_word_preview(file_name: &str, bytes: &[u8]) -> Result<PreviewData, String> {
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "doc" {
        return Ok(PreviewData::Word {
            paragraphs: Vec::new(),
            notice: Some(
                "旧版二进制 .doc 格式不支持直接文本解析，建议下载后使用本机办公软件查看。"
                    .to_string(),
            ),
        });
    }

    let cursor = Cursor::new(bytes);
    let mut archive =
        zip::ZipArchive::new(cursor).map_err(|e| format!("无法打开 .docx 压缩包: {}", e))?;
    let mut doc_xml = String::new();
    {
        let mut xml_file = archive
            .by_name("word/document.xml")
            .map_err(|e| format!("缺少 word/document.xml: {}", e))?;
        std::io::Read::read_to_string(&mut xml_file, &mut doc_xml)
            .map_err(|e| format!("读取 Word 文档内容失败: {}", e))?;
    }

    let doc =
        roxmltree::Document::parse(&doc_xml).map_err(|e| format!("解析 Word XML 失败: {}", e))?;

    let mut paragraphs = Vec::new();
    for node in doc.descendants() {
        if node.has_tag_name("p") {
            let mut line = String::new();
            for child in node.descendants() {
                if child.has_tag_name("t") {
                    if let Some(text) = child.text() {
                        line.push_str(text);
                    }
                } else if child.has_tag_name("tab") {
                    line.push('\t');
                } else if child.has_tag_name("br") {
                    line.push('\n');
                }
            }
            if !line.trim().is_empty() {
                paragraphs.push(line);
            }
        }
    }

    Ok(PreviewData::Word {
        paragraphs,
        notice: None,
    })
}

fn parse_pdf_preview(file_name: &str, bytes: &[u8]) -> Result<PreviewData, String> {
    let text_lossy = String::from_utf8_lossy(bytes);
    let mut page_count = 0usize;
    for part in text_lossy.split("/Type") {
        let trimmed = part.trim_start();
        if let Some(after) = trimmed.strip_prefix("/Page") {
            if !after.starts_with('s') {
                page_count += 1;
            }
        }
    }

    let safe_name: String = file_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let temp_dir = std::env::temp_dir().join("mpfm-preview");
    let _ = std::fs::create_dir_all(&temp_dir);
    let temp_path = temp_dir.join(format!("{}_{}", uuid::Uuid::new_v4(), safe_name));
    let saved = std::fs::write(&temp_path, bytes).ok().map(|_| temp_path);

    Ok(PreviewData::Pdf {
        size_bytes: bytes.len(),
        page_estimate: (page_count > 0).then_some(page_count),
        temp_path: saved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_gb18030_csv_without_mojibake() {
        let (encoded, _, _) = encoding_rs::GB18030.encode("姓名,城市\n张三,北京\n");
        let parsed = parse_spreadsheet_preview("demo.csv", &encoded).unwrap();
        match parsed {
            PreviewData::Spreadsheet { sheets, .. } => {
                assert_eq!(sheets[0].headers, vec!["姓名", "城市"]);
                assert_eq!(sheets[0].rows[0], vec!["张三", "北京"]);
            }
            _ => panic!("expected spreadsheet"),
        }
    }

    #[test]
    fn formats_excel_column_letters_and_cells_cleanly() {
        assert_eq!(excel_col_letter(0), "A");
        assert_eq!(excel_col_letter(25), "Z");
        assert_eq!(excel_col_letter(26), "AA");
        assert_eq!(format_excel_cell(&Data::Float(42.0)), "42");
        assert_eq!(
            sanitize_cell_text("第一行\r\n第二行\t第三列"),
            "第一行 第二行 第三列"
        );
    }
}
