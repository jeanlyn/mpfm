use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use calamine::{open_workbook_auto_from_rs, Reader};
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
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub enum PreviewData {
    Text {
        text: String,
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
            let text = String::from_utf8(bytes)
                .map_err(|_| "文件不是有效的 UTF-8 文本格式".to_string())?;
            Ok(PreviewData::Text { text })
        }
        PreviewKind::Json => {
            let raw = String::from_utf8(bytes)
                .map_err(|_| "JSON 文件不是有效的 UTF-8 格式".to_string())?;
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
            let text = String::from_utf8(bytes)
                .map_err(|_| "代码文件不是有效的 UTF-8 格式".to_string())?;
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

    // 统一转为 PNG 供 GPUI 安全渲染（兼容 bmp/ico/tiff 等所有格式）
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
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .flexible(true)
            .has_headers(false)
            .from_reader(Cursor::new(bytes));

        let mut all_rows: Vec<Vec<String>> = Vec::new();
        let mut truncated = false;
        for result in reader.records() {
            if all_rows.len() > MAX_ROWS {
                truncated = true;
                break;
            }
            if let Ok(record) = result {
                all_rows.push(record.iter().map(str::to_string).collect());
            }
        }
        let (headers, rows) = if all_rows.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let h = all_rows.remove(0);
            (h, all_rows)
        };
        return Ok(PreviewData::Spreadsheet {
            sheets: vec![SpreadsheetSheet {
                name: file_name.to_string(),
                headers,
                rows,
                truncated,
            }],
            active_sheet: 0,
            page: 0,
            page_size: 50,
        });
    }

    let mut workbook = open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|e| format!("解析 Excel 文件失败: {}", e))?;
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
            for row in range.rows() {
                if all_rows.len() > MAX_ROWS {
                    truncated = true;
                    break;
                }
                all_rows.push(row.iter().map(|cell| cell.to_string()).collect());
            }
            let (headers, rows) = if all_rows.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                let h = all_rows.remove(0);
                (h, all_rows)
            };
            sheets.push(SpreadsheetSheet {
                name,
                headers,
                rows,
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
    // 估算页数：扫描 "/Type /Page"（排除 "/Type /Pages"）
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

    // 写入临时文件以支持“用系统预览打开”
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
