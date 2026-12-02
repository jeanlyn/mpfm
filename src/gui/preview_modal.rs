use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::file;

use super::app_view::MpfmApp;
use super::i18n::{Lang, Strings};
use super::models::format_bytes;
use super::preview::{
    excel_col_letter, parse_preview_bytes, rebuild_rotated_image, PreviewData, PreviewModalState,
};
use super::{lucide, spawn_tokio};

const MAX_PREVIEW_BYTES: u64 = 5 * 1024 * 1024;
const ROW_NUM_COL_WIDTH: f32 = 52.0;
const DATA_COL_WIDTH: f32 = 160.0;

impl MpfmApp {
    pub fn open_file_preview(
        &mut self,
        connection_id: String,
        remote_path: String,
        file_name: String,
        file_size: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sz) = file_size {
            if sz > MAX_PREVIEW_BYTES {
                Self::notify_warning(
                    Strings(self.lang).pick(
                        "文件大于 5MB，请下载后查看",
                        "File exceeds 5MB preview limit. Please download instead.",
                    ),
                    window,
                    cx,
                );
                return;
            }
        }

        self.edit_sessions_popover_open = false;
        self.command_palette_open = false;
        self.preview = Some(PreviewModalState {
            connection_id: connection_id.clone(),
            remote_path: remote_path.clone(),
            file_name: file_name.clone(),
            file_size,
            loading: true,
            error: None,
            data: None,
        });
        // 立刻将焦点切回主视图，确保 Esc 及预览快捷键即时生效（不会被后台搜索框截获）
        self.focus_handle.focus(window, cx);
        cx.notify();

        let fname = file_name.clone();
        let rx = spawn_tokio(async move {
            let resp = file::read_file_bytes(connection_id, remote_path).await;
            if !resp.success {
                return Err(resp.error.unwrap_or_else(|| "读取文件失败".to_string()));
            }
            let bytes = resp.data.unwrap_or_default();
            tokio::task::spawn_blocking(move || parse_preview_bytes(&fname, bytes))
                .await
                .map_err(|e| format!("预览解析任务失败: {}", e))?
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(result) = rx.recv().await {
                let _ = this.update_in(cx, |app, _window, cx| {
                    if let Some(state) = app.preview.as_mut() {
                        if state.file_name == file_name {
                            state.loading = false;
                            match result {
                                Ok(data) => {
                                    state.data = Some(data);
                                    state.error = None;
                                }
                                Err(err) => {
                                    state.error = Some(err);
                                }
                            }
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
    }

    /// 文件预览弹窗专属快捷键处理（返回 true 表示已消费）
    pub fn handle_preview_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = keystroke.key.as_str();
        let mods = &keystroke.modifiers;
        let has_cmd = mods.platform || mods.control;

        // ⌘S / ⌘D：下载当前预览文件
        if has_cmd && !mods.alt && matches!(key, "s" | "d") {
            if let Some(p) = self.preview.as_ref() {
                let cid = p.connection_id.clone();
                let rp = p.remote_path.clone();
                let fname = p.file_name.clone();
                self.trigger_download_file(cid, rp, fname, window, cx);
                return true;
            }
        }

        // ⌘C：复制当前文本 / 代码 / JSON / Word 预览内容
        if has_cmd && !mods.alt && key == "c" {
            let text_to_copy = self
                .preview
                .as_ref()
                .and_then(|p| p.data.as_ref())
                .and_then(|data| match data {
                    PreviewData::Text { text, .. } => Some(text.clone()),
                    PreviewData::Json {
                        raw,
                        pretty,
                        is_pretty,
                        ..
                    } => Some(if *is_pretty {
                        pretty.clone()
                    } else {
                        raw.clone()
                    }),
                    PreviewData::Code { lines, .. } => Some(lines.join("\n")),
                    PreviewData::Word { paragraphs, .. } => Some(paragraphs.join("\n\n")),
                    _ => None,
                });
            if let Some(content) = text_to_copy {
                cx.write_to_clipboard(ClipboardItem::new_string(content));
                Self::notify_success(
                    Strings(self.lang).pick("预览内容已复制到剪贴板", "Preview content copied"),
                    window,
                    cx,
                );
                return true;
            }
        }

        // 无修饰键或 Cmd 缩放的预览控制快捷键
        if mods.alt {
            return false;
        }
        let Some(data) = self.preview.as_mut().and_then(|p| p.data.as_mut()) else {
            return false;
        };

        match data {
            PreviewData::Image {
                original_bytes,
                display_image,
                width,
                height,
                zoom,
                rotation_deg,
                is_svg,
            } => match key {
                "+" | "=" => {
                    *zoom = (*zoom * 1.25).min(4.0);
                    cx.notify();
                    true
                }
                "-" => {
                    *zoom = (*zoom / 1.25).max(0.2);
                    cx.notify();
                    true
                }
                "0" => {
                    *zoom = 1.0;
                    cx.notify();
                    true
                }
                "r" if !has_cmd && !*is_svg => {
                    let next_rot = (*rotation_deg + 90).rem_euclid(360);
                    if let Ok((img, w, h)) = rebuild_rotated_image(original_bytes, next_rot) {
                        *display_image = img;
                        *width = w;
                        *height = h;
                        *rotation_deg = next_rot;
                        cx.notify();
                    }
                    true
                }
                _ => false,
            },
            PreviewData::Spreadsheet {
                sheets,
                active_sheet,
                page,
                page_size,
            } => {
                if has_cmd {
                    return false;
                }
                match key {
                    "left" => {
                        if *page > 0 {
                            *page -= 1;
                            cx.notify();
                        }
                        true
                    }
                    "right" => {
                        let total_rows =
                            sheets.get(*active_sheet).map(|s| s.rows.len()).unwrap_or(0);
                        let total_pages = total_rows.div_ceil(*page_size).max(1);
                        if *page + 1 < total_pages {
                            *page += 1;
                            cx.notify();
                        }
                        true
                    }
                    "[" => {
                        if *active_sheet > 0 {
                            *active_sheet -= 1;
                            *page = 0;
                            cx.notify();
                        }
                        true
                    }
                    "]" => {
                        if *active_sheet + 1 < sheets.len() {
                            *active_sheet += 1;
                            *page = 0;
                            cx.notify();
                        }
                        true
                    }
                    _ => false,
                }
            }
            PreviewData::Json { is_pretty, .. } if !has_cmd && key == "f" => {
                *is_pretty = !*is_pretty;
                cx.notify();
                true
            }
            _ => false,
        }
    }

    pub fn render_preview_overlay(
        &self,
        state: &PreviewModalState,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = Strings(self.lang);
        let size_label = state.file_size.map(format_bytes).unwrap_or_default();
        let dl_cid = state.connection_id.clone();
        let dl_rp = state.remote_path.clone();
        let dl_fn = state.file_name.clone();

        div()
            .id("preview-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(black().opacity(0.48))
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_click(cx.listener(|this, _, _, cx| {
                this.preview = None;
                cx.notify();
            }))
            .child(
                div()
                    .id("preview-modal-card")
                    .w(px(1020.0))
                    .max_w_full()
                    .h(px(720.0))
                    .max_h_full()
                    .rounded_xl()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_2xl()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    // 头部
                    .child(
                        div()
                            .h(px(50.0))
                            .flex_shrink_0()
                            .px_4()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.65))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .size(px(26.0))
                                            .rounded_md()
                                            .bg(theme.primary.opacity(0.14))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                lucide("eye").xsmall().text_color(theme.primary),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(state.file_name.clone()),
                                    )
                                    .when(!size_label.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .px_2()
                                                .py(px(1.0))
                                                .rounded_full()
                                                .bg(theme.muted)
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(size_label),
                                        )
                                    }),
                            )
                            .child(
                                Button::new("preview-close-top")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide("x"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.preview = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    // 主体内容
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(self.render_preview_body(state, cx)),
                    )
                    // 底部操作栏
                    .child(
                        div()
                            .h(px(50.0))
                            .flex_shrink_0()
                            .px_4()
                            .border_t_1()
                            .border_color(theme.border.opacity(0.65))
                            .bg(theme.sidebar)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(match state.data.as_ref() {
                                        Some(PreviewData::Image { is_svg: false, .. }) => s.pick(
                                            "Esc 关闭 · +/- 缩放 · 0 重置 · R 旋转 · ⌘S 下载",
                                            "Esc Close · +/- Zoom · 0 Reset · R Rotate · ⌘S Download",
                                        ),
                                        Some(PreviewData::Image { is_svg: true, .. }) => s.pick(
                                            "Esc 关闭 · +/- 缩放 · 0 重置 · ⌘S 下载",
                                            "Esc Close · +/- Zoom · 0 Reset · ⌘S Download",
                                        ),
                                        Some(PreviewData::Spreadsheet { .. }) => s.pick(
                                            "Esc 关闭 · ←/→ 翻页 · [/] 切换工作表 · ⌘S 下载",
                                            "Esc Close · ←/→ Page · [/] Switch Sheet · ⌘S Download",
                                        ),
                                        Some(PreviewData::Json { .. }) => s.pick(
                                            "Esc 关闭 · F 切换格式化 · ⌘C 复制 · ⌘S 下载",
                                            "Esc Close · F Toggle Format · ⌘C Copy · ⌘S Download",
                                        ),
                                        Some(
                                            PreviewData::Text { .. }
                                            | PreviewData::Code { .. }
                                            | PreviewData::Word { .. },
                                        ) => s.pick(
                                            "Esc 关闭 · ⌘C 复制全文 · ⌘S 下载",
                                            "Esc Close · ⌘C Copy · ⌘S Download",
                                        ),
                                        _ => s.pick(
                                            "Esc 关闭 · ⌘S 下载",
                                            "Esc Close · ⌘S Download",
                                        ),
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("preview-download-btn")
                                            .small()
                                            .icon(lucide("download"))
                                            .label(s.download())
                                            .tooltip(s.pick("下载文件 (⌘S)", "Download (⌘S)"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.trigger_download_file(
                                                    dl_cid.clone(),
                                                    dl_rp.clone(),
                                                    dl_fn.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("preview-close-btn")
                                            .primary()
                                            .small()
                                            .label(s.close())
                                            .tooltip(s.pick("关闭预览 (Esc)", "Close Preview (Esc)"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.preview = None;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    ),
            )
    }

    fn render_preview_body(&self, state: &PreviewModalState, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let s = Strings(self.lang);

        if state.loading {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(s.pick("正在加载预览内容...", "Loading preview..."))
                .into_any_element();
        }

        if let Some(err) = &state.error {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(lucide("triangle-alert").large().text_color(theme.danger))
                .child(div().text_sm().text_color(theme.danger).child(err.clone()))
                .into_any_element();
        }

        let Some(data) = &state.data else {
            return div().flex_1().into_any_element();
        };

        match data {
            PreviewData::Text { text, encoding } => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(32.0))
                        .flex_shrink_0()
                        .px_4()
                        .border_b_1()
                        .border_color(theme.border.opacity(0.5))
                        .bg(theme.sidebar)
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(s.pick("纯文本预览", "Plain Text"))
                        .child(format!("{}: {}", s.pick("编码", "Encoding"), encoding)),
                )
                .child(
                    div()
                        .id("preview-text-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .child(
                            div()
                                .p_4()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .child(text.clone()),
                        ),
                )
                .into_any_element(),

            PreviewData::Json {
                raw,
                pretty,
                parse_error,
                is_pretty,
            } => {
                let shown = if *is_pretty {
                    pretty.clone()
                } else {
                    raw.clone()
                };
                let pretty_flag = *is_pretty;
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_4()
                            .py_2()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.6))
                            .bg(theme.sidebar)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("json-pretty-btn")
                                            .xsmall()
                                            .with_variant(if pretty_flag {
                                                ButtonVariant::Primary
                                            } else {
                                                ButtonVariant::Default
                                            })
                                            .label(s.pick("格式化", "Pretty"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(p) = this.preview.as_mut() {
                                                    if let Some(PreviewData::Json {
                                                        is_pretty,
                                                        ..
                                                    }) = p.data.as_mut()
                                                    {
                                                        *is_pretty = true;
                                                        cx.notify();
                                                    }
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("json-raw-btn")
                                            .xsmall()
                                            .with_variant(if !pretty_flag {
                                                ButtonVariant::Primary
                                            } else {
                                                ButtonVariant::Default
                                            })
                                            .label(s.pick("原始文本", "Raw"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(p) = this.preview.as_mut() {
                                                    if let Some(PreviewData::Json {
                                                        is_pretty,
                                                        ..
                                                    }) = p.data.as_mut()
                                                    {
                                                        *is_pretty = false;
                                                        cx.notify();
                                                    }
                                                }
                                            })),
                                    ),
                            )
                            .when_some(parse_error.clone(), |el, err| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.warning)
                                        .child(format!("JSON warning: {}", err)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("preview-json-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .child(
                                div()
                                    .p_4()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .child(shown),
                            ),
                    )
                    .into_any_element()
            }

            PreviewData::Code { language, lines } => {
                let total_lines = lines.len();
                let preview_lines: Vec<(usize, String)> = lines
                    .iter()
                    .take(2000)
                    .enumerate()
                    .map(|(i, l)| (i + 1, l.clone()))
                    .collect();

                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_4()
                            .py_2()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.6))
                            .bg(theme.sidebar)
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(language.clone())
                            .child(match self.lang {
                                Lang::Zh => format!("共 {} 行", total_lines),
                                Lang::En => format!("{} lines", total_lines),
                            }),
                    )
                    .child(
                        div()
                            .id("preview-code-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_scrollbar()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_shrink_0()
                                    .p_3()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .children(preview_lines.into_iter().map(|(ln, content)| {
                                        div()
                                            .flex()
                                            .flex_shrink_0()
                                            .gap_3()
                                            .py(px(2.0))
                                            .child(
                                                div()
                                                    .w(px(44.0))
                                                    .flex_shrink_0()
                                                    .text_right()
                                                    .text_color(
                                                        theme.muted_foreground.opacity(0.65),
                                                    )
                                                    .child(ln.to_string()),
                                            )
                                            .child(div().whitespace_nowrap().child(content))
                                    })),
                            ),
                    )
                    .into_any_element()
            }

            PreviewData::Image {
                display_image,
                width,
                height,
                zoom,
                rotation_deg,
                is_svg,
                ..
            } => {
                let z = *zoom;
                let rot = *rotation_deg;
                let w = *width;
                let h = *height;
                let svg_flag = *is_svg;
                let display_w = if w > 0 {
                    (w as f32 * z).clamp(40.0, 2400.0)
                } else {
                    420.0 * z
                };
                let display_h = if h > 0 {
                    (h as f32 * z).clamp(40.0, 2400.0)
                } else {
                    320.0 * z
                };

                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_4()
                            .py_2()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.6))
                            .bg(theme.sidebar)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("img-zoom-out")
                                            .xsmall()
                                            .icon(lucide("zoom-out"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.adjust_preview_image_zoom(-0.2, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("img-zoom-reset")
                                            .xsmall()
                                            .label(format!("{:.0}%", z * 100.0))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.reset_preview_image(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("img-zoom-in")
                                            .xsmall()
                                            .icon(lucide("zoom-in"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.adjust_preview_image_zoom(0.2, cx);
                                            })),
                                    )
                                    .when(!svg_flag, |el| {
                                        el.child(
                                            Button::new("img-rot-ccw")
                                                .xsmall()
                                                .icon(lucide("rotate-ccw"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.rotate_preview_image(-90, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("img-rot-cw")
                                                .xsmall()
                                                .icon(lucide("rotate-cw"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.rotate_preview_image(90, cx);
                                                })),
                                        )
                                    }),
                            )
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                if w > 0 && h > 0 {
                                    format!("{} × {} px · {}°", w, h, rot)
                                } else {
                                    "SVG".to_string()
                                },
                            )),
                    )
                    .child(
                        div()
                            .id("preview-img-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_scrollbar()
                            .bg(theme.muted.opacity(0.35))
                            .p_4()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                img(display_image.clone())
                                    .w(px(display_w))
                                    .h(px(display_h))
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
                    .into_any_element()
            }

            // 修复版 Excel / CSV 表格预览：
            // 1. 内层非压缩容器显式声明总宽度，防止多列/多行被 flexbox 压扁重叠
            // 2. 每行固定 32px + flex_shrink_0()，带行号与 A/B/C 列标
            PreviewData::Spreadsheet {
                sheets,
                active_sheet,
                page,
                page_size,
            } => {
                let sheet_idx = (*active_sheet).min(sheets.len().saturating_sub(1));
                let sheet = &sheets[sheet_idx];
                let total_rows = sheet.rows.len();
                let total_pages = total_rows.div_ceil(*page_size).max(1);
                let cur_page = (*page).min(total_pages - 1);
                let start = cur_page * *page_size;
                let end = (start + *page_size).min(total_rows);
                let page_rows = sheet.rows[start..end].to_vec();
                let headers = sheet.headers.clone();
                let col_count = sheet.col_count.max(headers.len()).max(1);
                let table_width = ROW_NUM_COL_WIDTH + (col_count as f32) * DATA_COL_WIDTH;
                let truncated = sheet.truncated;

                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(sheets.len() > 1, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px_4()
                                .py_2()
                                .border_b_1()
                                .border_color(theme.border.opacity(0.6))
                                .bg(theme.sidebar)
                                .flex()
                                .items_center()
                                .gap_1()
                                .children(sheets.iter().enumerate().map(|(i, sh)| {
                                    Button::new(("sheet-tab", i))
                                        .xsmall()
                                        .with_variant(if i == sheet_idx {
                                            ButtonVariant::Primary
                                        } else {
                                            ButtonVariant::Default
                                        })
                                        .label(sh.name.clone())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(p) = this.preview.as_mut() {
                                                if let Some(PreviewData::Spreadsheet {
                                                    active_sheet,
                                                    page,
                                                    ..
                                                }) = p.data.as_mut()
                                                {
                                                    *active_sheet = i;
                                                    *page = 0;
                                                    cx.notify();
                                                }
                                            }
                                        }))
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("preview-sheet-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_scrollbar()
                            .child(
                                div()
                                    .w(px(table_width))
                                    .flex()
                                    .flex_col()
                                    .flex_shrink_0()
                                    // 列标行 (A, B, C...)
                                    .child(
                                        div()
                                            .h(px(26.0))
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .bg(theme.sidebar)
                                            .border_b_1()
                                            .border_color(theme.border.opacity(0.65))
                                            .child(
                                                div()
                                                    .w(px(ROW_NUM_COL_WIDTH))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .border_r_1()
                                                    .border_color(theme.border.opacity(0.5))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(10.0))
                                                    .text_color(theme.muted_foreground)
                                                    .child("#"),
                                            )
                                            .children((0..col_count).map(|c_idx| {
                                                div()
                                                    .w(px(DATA_COL_WIDTH))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .border_r_1()
                                                    .border_color(theme.border.opacity(0.45))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.muted_foreground)
                                                    .child(excel_col_letter(c_idx))
                                            })),
                                    )
                                    // 首行表头
                                    .child(
                                        div()
                                            .h(px(34.0))
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .bg(theme.table_head)
                                            .border_b_1()
                                            .border_color(theme.border)
                                            .child(
                                                div()
                                                    .w(px(ROW_NUM_COL_WIDTH))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .border_r_1()
                                                    .border_color(theme.border.opacity(0.5))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child("1"),
                                            )
                                            .children(headers.into_iter().map(|h| {
                                                div()
                                                    .w(px(DATA_COL_WIDTH))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .px_3()
                                                    .border_r_1()
                                                    .border_color(theme.border.opacity(0.45))
                                                    .flex()
                                                    .items_center()
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(theme.foreground)
                                                            .truncate()
                                                            .child(h),
                                                    )
                                            })),
                                    )
                                    // 数据行（每行固定 32px 且 flex_shrink_0，杜绝压扁重叠）
                                    .children(page_rows.into_iter().enumerate().map(
                                        |(r_i, row)| {
                                            let row_number = start + r_i + 2;
                                            div()
                                                .h(px(32.0))
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .bg(if r_i % 2 == 1 {
                                                    theme.muted.opacity(0.22)
                                                } else {
                                                    theme.background
                                                })
                                                .border_b_1()
                                                .border_color(theme.border.opacity(0.45))
                                                .child(
                                                    div()
                                                        .w(px(ROW_NUM_COL_WIDTH))
                                                        .h_full()
                                                        .flex_shrink_0()
                                                        .bg(theme.sidebar.opacity(0.6))
                                                        .border_r_1()
                                                        .border_color(theme.border.opacity(0.45))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_size(px(11.0))
                                                        .text_color(theme.muted_foreground)
                                                        .child(row_number.to_string()),
                                                )
                                                .children(row.into_iter().map(|cell| {
                                                    div()
                                                        .w(px(DATA_COL_WIDTH))
                                                        .h_full()
                                                        .flex_shrink_0()
                                                        .px_3()
                                                        .border_r_1()
                                                        .border_color(theme.border.opacity(0.35))
                                                        .flex()
                                                        .items_center()
                                                        .overflow_hidden()
                                                        .child(
                                                            div()
                                                                .w_full()
                                                                .text_xs()
                                                                .text_color(theme.foreground)
                                                                .truncate()
                                                                .child(cell),
                                                        )
                                                }))
                                        },
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_4()
                            .py_2()
                            .border_t_1()
                            .border_color(theme.border.opacity(0.6))
                            .bg(theme.sidebar)
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(match self.lang {
                                Lang::Zh => format!(
                                    "第 {} / {} 页 · 共 {} 行 × {} 列{}",
                                    cur_page + 1,
                                    total_pages,
                                    total_rows,
                                    col_count,
                                    if truncated {
                                        "（已截取前 1000 行）"
                                    } else {
                                        ""
                                    }
                                ),
                                Lang::En => format!(
                                    "Page {} / {} · {} rows × {} cols{}",
                                    cur_page + 1,
                                    total_pages,
                                    total_rows,
                                    col_count,
                                    if truncated { " (first 1000 rows)" } else { "" }
                                ),
                            })
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(
                                        Button::new("sheet-prev")
                                            .xsmall()
                                            .disabled(cur_page == 0)
                                            .label(s.pick("上一页", "Prev"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(p) = this.preview.as_mut() {
                                                    if let Some(PreviewData::Spreadsheet {
                                                        page,
                                                        ..
                                                    }) = p.data.as_mut()
                                                    {
                                                        *page = page.saturating_sub(1);
                                                        cx.notify();
                                                    }
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("sheet-next")
                                            .xsmall()
                                            .disabled(cur_page + 1 >= total_pages)
                                            .label(s.pick("下一页", "Next"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(p) = this.preview.as_mut() {
                                                    if let Some(PreviewData::Spreadsheet {
                                                        page,
                                                        ..
                                                    }) = p.data.as_mut()
                                                    {
                                                        *page += 1;
                                                        cx.notify();
                                                    }
                                                }
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element()
            }

            PreviewData::Word { paragraphs, notice } => div()
                .id("preview-word-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .p_6()
                        .gap_3()
                        .when_some(notice.clone(), |el, note| {
                            el.child(
                                div()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(theme.warning.opacity(0.14))
                                    .text_color(theme.warning)
                                    .text_xs()
                                    .child(note),
                            )
                        })
                        .children(
                            paragraphs
                                .iter()
                                .map(|p| div().flex_shrink_0().text_sm().child(p.clone())),
                        ),
                )
                .into_any_element(),

            PreviewData::Pdf {
                size_bytes,
                page_estimate,
                temp_path,
            } => {
                let open_path = temp_path.clone();
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .p_8()
                    .child(lucide("file-text").large().text_color(theme.primary))
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(state.file_name.clone()),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        match page_estimate {
                            Some(pages) => format!(
                                "PDF · {} · ~{} {}",
                                format_bytes(*size_bytes as u64),
                                pages,
                                s.pick("页", "pages")
                            ),
                            None => format!("PDF · {}", format_bytes(*size_bytes as u64)),
                        },
                    ))
                    .when_some(open_path, |el, path| {
                        el.child(
                            Button::new("pdf-open-system")
                                .primary()
                                .icon(lucide("external-link"))
                                .label(s.pick("使用系统预览打开 PDF", "Open in System Preview"))
                                .on_click(move |_, _, cx| {
                                    cx.open_with_system(&path);
                                }),
                        )
                    })
                    .into_any_element()
            }
        }
    }

    fn adjust_preview_image_zoom(&mut self, delta: f32, cx: &mut Context<Self>) {
        if let Some(p) = self.preview.as_mut() {
            if let Some(PreviewData::Image { zoom, .. }) = p.data.as_mut() {
                *zoom = (*zoom + delta).clamp(0.1, 5.0);
                cx.notify();
            }
        }
    }

    fn reset_preview_image(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.preview.as_mut() {
            if let Some(PreviewData::Image {
                original_bytes,
                display_image,
                width,
                height,
                zoom,
                rotation_deg,
                is_svg,
            }) = p.data.as_mut()
            {
                *zoom = 1.0;
                if *rotation_deg != 0 && !*is_svg {
                    *rotation_deg = 0;
                    if let Ok((img, w, h)) = rebuild_rotated_image(original_bytes, 0) {
                        *display_image = img;
                        *width = w;
                        *height = h;
                    }
                }
                cx.notify();
            }
        }
    }

    fn rotate_preview_image(&mut self, delta_deg: i32, cx: &mut Context<Self>) {
        if let Some(p) = self.preview.as_mut() {
            if let Some(PreviewData::Image {
                original_bytes,
                display_image,
                width,
                height,
                rotation_deg,
                is_svg,
                ..
            }) = p.data.as_mut()
            {
                if !*is_svg {
                    *rotation_deg = (*rotation_deg + delta_deg).rem_euclid(360);
                    if let Ok((img, w, h)) = rebuild_rotated_image(original_bytes, *rotation_deg) {
                        *display_image = img;
                        *width = w;
                        *height = h;
                    }
                    cx.notify();
                }
            }
        }
    }
}
