use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme, Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::cache::{self, FileSortField, SortDirection};
use crate::commands::editor::{self, EditSessionStatus};
use crate::commands::file::{self, DirectoryStreamUpdate, UploadProgressPayload};

use super::app_view::MpfmApp;
use super::i18n::{Lang, Strings};
use super::models::*;
use super::sidebar::protocol_icon_and_color;
use super::{lucide, spawn_tokio, tokio_runtime};

#[derive(Clone)]
struct RemoteFileDragPreview {
    name: String,
    is_dir: bool,
    count: usize,
    lang: Lang,
}

impl Render for RemoteFileDragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let multi = self.count > 1;
        let icon_name = if multi {
            "copy"
        } else if self.is_dir {
            "folder"
        } else {
            "file"
        };
        let badge_text = match self.lang {
            Lang::Zh => format!("{} 项", self.count),
            Lang::En => format!("{} items", self.count),
        };
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.primary)
            .shadow_md()
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(theme.foreground)
            .child(lucide(icon_name).xsmall().text_color(if multi {
                theme.primary
            } else {
                theme.foreground
            }))
            .child(div().max_w(px(200.0)).truncate().child(self.name.clone()))
            .when(multi, |el| {
                el.child(
                    div()
                        .ml_1()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded_full()
                        .bg(theme.primary)
                        .text_color(theme.primary_foreground)
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(badge_text),
                )
            })
    }
}

impl MpfmApp {
    pub fn render_main_workspace(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);

        if self.tabs.is_empty() {
            let quick_conns: Vec<crate::commands::types::ConnectionInfo> =
                self.connections.iter().take(6).cloned().collect();
            return div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_5()
                .p_8()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(
                            img(super::app_icon_image())
                                .size(px(68.0))
                                .rounded_xl()
                                .object_fit(ObjectFit::Contain),
                        )
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(s.welcome_title()),
                        )
                        .child(
                            div()
                                .max_w(px(460.0))
                                .text_sm()
                                .text_center()
                                .text_color(theme.muted_foreground)
                                .child(s.welcome_subtitle()),
                        ),
                )
                .when(!quick_conns.is_empty(), |el| {
                    el.child(
                        div()
                            .w(px(560.0))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(s.pick("快捷打开连接", "Quick Open")),
                            )
                            .child(div().flex().flex_wrap().gap_2().children(
                                quick_conns.into_iter().enumerate().map(|(idx, conn)| {
                                    let (icon_name, color) =
                                        protocol_icon_and_color(&conn.protocol_type, theme);
                                    let sub = super::app_view::connection_subtitle(&conn);
                                    let cid = conn.id.clone();
                                    div()
                                        .id(("welcome-quick-conn", idx))
                                        .w(px(274.0))
                                        .p_3()
                                        .rounded_xl()
                                        .bg(theme.sidebar)
                                        .border_1()
                                        .border_color(theme.border.opacity(0.7))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .hover(|st| {
                                            st.bg(theme.list_hover).border_color(theme.border)
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.select_or_open_connection(&cid, window, cx);
                                        }))
                                        .child(
                                            div()
                                                .size(px(32.0))
                                                .flex_shrink_0()
                                                .rounded_lg()
                                                .bg(color.opacity(0.14))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(lucide(icon_name).small().text_color(color)),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .min_w_0()
                                                .flex_1()
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.foreground)
                                                        .truncate()
                                                        .child(conn.name),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .truncate()
                                                        .child(sub),
                                                ),
                                        )
                                }),
                            )),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .mt_1()
                        .child(
                            Button::new("welcome-add-conn")
                                .primary()
                                .small()
                                .icon(lucide("plus"))
                                .label(s.add_connection())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_connection_dialog(None, window, cx);
                                })),
                        )
                        .child(
                            Button::new("welcome-cmd-k")
                                .small()
                                .icon(lucide("search"))
                                .label(s.pick("命令面板 (⌘K)", "Command Palette (⌘K)"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_command_palette(window, cx);
                                })),
                        )
                        .child(
                            Button::new("welcome-import-conn")
                                .ghost()
                                .small()
                                .icon(lucide("upload"))
                                .label(s.import_connections())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_import_connections_dialog(window, cx);
                                })),
                        ),
                )
                .into_any_element();
        }

        let active_tab = self.active_tab().cloned();

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_tab_bar(cx))
            .when_some(active_tab, |el, tab| {
                el.child(self.render_file_manager_panel(tab, window, cx))
            })
            .into_any_element()
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let entity = cx.entity().clone();
        let lang = self.lang;

        div()
            .h(px(36.0))
            .w_full()
            .flex()
            .items_center()
            .px_2()
            .gap_1()
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .overflow_hidden()
            .children(self.tabs.iter().enumerate().map(|(idx, tab)| {
                let conn = self.connection_by_id(&tab.connection_id);
                let active = self.active_tab_id.as_deref() == Some(tab.connection_id.as_str());
                let title = match conn {
                    Some(c) if c.protocol_type == "s3" => {
                        let bucket = c.config.get("bucket").map(String::as_str).unwrap_or("");
                        if bucket.is_empty() {
                            format!("{} (S3)", c.name)
                        } else {
                            format!("{} · {}", c.name, bucket)
                        }
                    }
                    Some(c) => format!("{} ({})", c.name, c.protocol_type.to_uppercase()),
                    None => tab.connection_id.clone(),
                };
                let (icon_name, icon_color) = conn
                    .map(|c| protocol_icon_and_color(&c.protocol_type, theme))
                    .unwrap_or(("globe", theme.muted_foreground));

                let cid_click = tab.connection_id.clone();
                let cid_middle = tab.connection_id.clone();
                let cid_close = tab.connection_id.clone();
                let cid_drop = tab.connection_id.clone();
                let cid_ctx = tab.connection_id.clone();
                let ent = entity.clone();

                div()
                    .id(("file-tab", idx))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(28.0))
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if active {
                        theme.tab_active
                    } else {
                        theme.transparent
                    })
                    .border_1()
                    .border_color(if active {
                        theme.border
                    } else {
                        theme.transparent
                    })
                    .hover(|st| {
                        st.bg(if active {
                            theme.tab_active
                        } else {
                            theme.list_hover
                        })
                    })
                    .drag_over::<DragRemoteFilePayload>(|st, _, _, cx| {
                        st.bg(cx.theme().primary.opacity(0.2))
                            .border_color(cx.theme().primary)
                    })
                    .on_drop::<DragRemoteFilePayload>(cx.listener(
                        move |this, payload: &DragRemoteFilePayload, window, cx| {
                            this.handle_cross_connection_drop(
                                payload.clone(),
                                cid_drop.clone(),
                                window,
                                cx,
                            );
                        },
                    ))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_tab(&cid_middle, cx);
                        }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_tab(&cid_click, window, cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        let st = Strings(lang);
                        let ent1 = ent.clone();
                        let ent2 = ent.clone();
                        let ent3 = ent.clone();
                        let id1 = cid_ctx.clone();
                        let id2 = cid_ctx.clone();
                        menu.item(
                            PopupMenuItem::new(st.pick("关闭标签页", "Close Tab")).on_click(
                                move |_, _, cx| {
                                    ent1.update(cx, |app, cx| app.close_tab(&id1, cx));
                                },
                            ),
                        )
                        .item(
                            PopupMenuItem::new(st.pick("关闭其他标签页", "Close Other Tabs"))
                                .on_click(move |_, _, cx| {
                                    ent2.update(cx, |app, cx| {
                                        app.tabs.retain(|t| t.connection_id == id2);
                                        app.active_tab_id = Some(id2.clone());
                                        cx.notify();
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(st.pick("关闭全部标签页", "Close All Tabs"))
                                .on_click(move |_, _, cx| {
                                    ent3.update(cx, |app, cx| app.close_all_tabs(cx));
                                }),
                        )
                    })
                    .child(lucide(icon_name).xsmall().text_color(icon_color))
                    .child(
                        div()
                            .max_w(px(180.0))
                            .text_xs()
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                theme.tab_active_foreground
                            } else {
                                theme.tab_foreground
                            })
                            .truncate()
                            .child(title),
                    )
                    .child(
                        Button::new(("tab-close-btn", idx))
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_tab(&cid_close, cx);
                            })),
                    )
            }))
    }

    fn render_file_manager_panel(
        &self,
        tab: FileTabState,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = Strings(self.lang);
        let at_root = tab.current_path == "/" || tab.current_path.is_empty();
        let can_back = tab.can_go_back();
        let can_forward = tab.can_go_forward();
        let hidden_sessions = tab.hidden_active_sessions();
        let selected_count = tab.selected_paths.len();

        let (sel_files_cnt, sel_dirs_cnt, sel_total_bytes) = tab
            .files
            .iter()
            .filter(|f| tab.selected_paths.contains(&f.path))
            .fold((0usize, 0usize, 0u64), |(fc, dc, bytes), f| {
                if f.is_dir {
                    (fc, dc + 1, bytes)
                } else {
                    (fc + 1, dc, bytes + f.size.unwrap_or(0))
                }
            });

        let all_selected = !tab.files.is_empty()
            && tab
                .files
                .iter()
                .all(|f| tab.selected_paths.contains(&f.path));
        let some_selected = selected_count > 0 && !all_selected;

        let conn_id_drop = tab.connection_id.clone();

        div()
            .id("file-manager-drop-zone")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .drag_over::<ExternalPaths>(|st, _, _, cx| {
                st.bg(cx.theme().primary.opacity(0.08))
                    .border_2()
                    .border_color(cx.theme().primary)
            })
            .on_drop::<ExternalPaths>(cx.listener(
                move |this, external: &ExternalPaths, window, cx| {
                    let paths: Vec<PathBuf> = external.paths().to_vec();
                    this.handle_external_os_drop(conn_id_drop.clone(), paths, window, cx);
                },
            ))
            // 1. 工具栏
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("fm-back-btn")
                                    .small()
                                    .icon(lucide("arrow-left"))
                                    .tooltip(if cfg!(target_os = "macos") {
                                        s.pick(
                                            "后退 (鼠标侧键 / ⌘[ / ⌥← / Backspace)",
                                            "Back (Mouse Back / ⌘[ / ⌥← / Backspace)",
                                        )
                                    } else {
                                        s.pick(
                                            "后退 (鼠标侧键 / Alt+← / Ctrl+[ / Backspace)",
                                            "Back (Mouse Back / Alt+← / Ctrl+[ / Backspace)",
                                        )
                                    })
                                    .disabled(!can_back)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.navigate_active_tab_back(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fm-forward-btn")
                                    .small()
                                    .icon(lucide("arrow-right"))
                                    .tooltip(if cfg!(target_os = "macos") {
                                        s.pick(
                                            "前进 (鼠标侧键 / ⌘] / ⌥→ / Shift+Backspace)",
                                            "Forward (Mouse Forward / ⌘] / ⌥→ / Shift+Backspace)",
                                        )
                                    } else {
                                        s.pick(
                                            "前进 (鼠标侧键 / Alt+→ / Ctrl+] / Shift+Backspace)",
                                            "Forward (Mouse Forward / Alt+→ / Ctrl+] / Shift+Backspace)",
                                        )
                                    })
                                    .disabled(!can_forward)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.navigate_active_tab_forward(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fm-root-btn")
                                    .small()
                                    .icon(lucide("house"))
                                    .tooltip(if cfg!(target_os = "macos") {
                                        s.pick("根目录 (⌘⇧H / ⌥Home)", "Root (⌘⇧H / ⌥Home)")
                                    } else {
                                        s.pick(
                                            "根目录 (Alt+Home / Ctrl+Shift+H)",
                                            "Root (Alt+Home / Ctrl+Shift+H)",
                                        )
                                    })
                                    .disabled(at_root)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.navigate_active_tab_to("/".to_string(), window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fm-up-btn")
                                    .small()
                                    .icon(lucide("arrow-up"))
                                    .tooltip(if cfg!(target_os = "macos") {
                                        s.pick("上级目录 (⌘↑ / ⌥↑)", "Parent Folder (⌘↑ / ⌥↑)")
                                    } else {
                                        s.pick(
                                            "上级目录 (Alt+↑ / Ctrl+↑)",
                                            "Parent Folder (Alt+↑ / Ctrl+↑)",
                                        )
                                    })
                                    .disabled(at_root)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.navigate_active_tab_up(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fm-refresh-btn")
                                    .small()
                                    .icon(lucide("refresh-cw"))
                                    .tooltip(if cfg!(target_os = "macos") {
                                        s.pick("刷新 (⌘R / F5)", "Refresh (⌘R / F5)")
                                    } else {
                                        s.pick("刷新 (Ctrl+R / F5)", "Refresh (Ctrl+R / F5)")
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.refresh_active_tab(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div().flex_1().max_w(px(360.0)).child(
                            Input::new(&self.search_input)
                                .small()
                                .cleanable(true)
                                .prefix(
                                    lucide("search").xsmall().text_color(theme.muted_foreground),
                                ),
                        ),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("fm-mkdir-btn")
                                    .small()
                                    .icon(lucide("folder-plus"))
                                    .label(s.create_folder())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_create_directory_dialog(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fm-upload-file-btn")
                                    .primary()
                                    .small()
                                    .icon(lucide("upload"))
                                    .label(s.upload_file())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.trigger_upload_single_file(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fm-batch-upload-btn")
                                    .small()
                                    .label(s.batch_upload())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.trigger_upload_batch_files(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("fm-upload-dir-btn")
                                    .small()
                                    .label(s.upload_folder())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.trigger_upload_folder(window, cx);
                                    })),
                            ),
                    ),
            )
            // 2. 面包屑 / 行内路径编辑栏
            .child(self.render_breadcrumb_bar(&tab, cx))
            // 3. 恢复的外部编辑会话横幅（未在当前页展示的会话）
            .when(!hidden_sessions.is_empty(), |el| {
                el.child(
                    div()
                        .px_3()
                        .py_2()
                        .bg(theme.warning.opacity(0.12))
                        .border_b_1()
                        .border_color(theme.warning.opacity(0.35))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.warning)
                                .child(s.pick(
                                    "检测到未完成的外部编辑会话：",
                                    "Recovered active external edit sessions:",
                                )),
                        )
                        .children(hidden_sessions.into_iter().enumerate().map(|(i, sess)| {
                            let sid1 = sess.session_id.clone();
                            let sid2 = sess.session_id.clone();
                            let sid3 = sess.session_id.clone();
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_xs()
                                .child(div().text_color(theme.foreground).child(format!(
                                    "{} ({}) · {}",
                                    sess.remote_path,
                                    sess.editor_name,
                                    if sess.dirty {
                                        s.pick("已修改", "Modified")
                                    } else {
                                        s.pick("编辑中", "Editing")
                                    }
                                )))
                                .child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .child(
                                            Button::new(("rec-reopen", i))
                                                .xsmall()
                                                .label(s.reopen_edit())
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.reopen_edit_session_by_id(
                                                            sid1.clone(),
                                                            None,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new(("rec-finish", i))
                                                .primary()
                                                .xsmall()
                                                .label(s.finish_edit())
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.finish_edit_session_by_id(
                                                            sid2.clone(),
                                                            "normal".to_string(),
                                                            None,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new(("rec-abandon", i))
                                                .danger()
                                                .xsmall()
                                                .label(s.abandon_edit())
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.confirm_abandon_edit_session(
                                                            sid3.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        ),
                                )
                        })),
                )
            })
            // 4. 批量选择操作条
            .when(selected_count > 0, |el| {
                let summary = match self.lang {
                    Lang::Zh => format!(
                        "已选择 {} 个文件、{} 个文件夹（已知大小 {}）",
                        sel_files_cnt,
                        sel_dirs_cnt,
                        format_bytes(sel_total_bytes)
                    ),
                    Lang::En => format!(
                        "Selected {} file(s), {} folder(s) ({})",
                        sel_files_cnt,
                        sel_dirs_cnt,
                        format_bytes(sel_total_bytes)
                    ),
                };
                el.child(
                    div()
                        .px_3()
                        .py_2()
                        .bg(theme.primary.opacity(0.08))
                        .border_b_1()
                        .border_color(theme.primary.opacity(0.25))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_xs().text_color(theme.foreground).child(summary))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("batch-select-all")
                                        .xsmall()
                                        .label(s.pick("全选当前页", "Select All"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_select_all_active_tab(true, cx);
                                        })),
                                )
                                .child(
                                    Button::new("batch-deselect-all")
                                        .xsmall()
                                        .label(s.pick("取消全选", "Clear"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_select_all_active_tab(false, cx);
                                        })),
                                )
                                .child(
                                    Button::new("batch-download-zip")
                                        .primary()
                                        .xsmall()
                                        .icon(lucide("archive"))
                                        .label(s.batch_download())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.trigger_batch_download_zip(window, cx);
                                        })),
                                ),
                        ),
                )
            })
            // 5. 文件表头（柔和低对比极细分隔线，与行间距对齐）
            .child(
                div()
                    .h(px(32.0))
                    .mx_2()
                    .px_2()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.6))
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .child(
                        div().w(px(32.0)).child(
                            Checkbox::new("fm-select-all-cb")
                                .checked(all_selected)
                                .indeterminate(some_selected)
                                .on_change(cx.listener(move |this, val, _, cx| {
                                    this.toggle_select_all_active_tab(*val, cx);
                                })),
                        ),
                    )
                    .child({
                        let active = tab.sort_field == FileSortField::Name;
                        let icon = if active {
                            if tab.sort_direction == SortDirection::Asc {
                                lucide("arrow-up")
                                    .size(px(12.0))
                                    .text_color(theme.primary)
                            } else {
                                lucide("arrow-down")
                                    .size(px(12.0))
                                    .text_color(theme.primary)
                            }
                        } else {
                            lucide("arrow-up-down")
                                .size(px(11.0))
                                .text_color(theme.muted_foreground.opacity(0.45))
                        };
                        div()
                            .id("fm-sort-name")
                            .flex_1()
                            .min_w(px(180.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .when(active, |el| el.text_color(theme.foreground))
                            .hover(|st| st.text_color(theme.foreground))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_active_tab_sort(FileSortField::Name, window, cx);
                            }))
                            .child(s.name())
                            .child(icon)
                    })
                    .child({
                        let active = tab.sort_field == FileSortField::Size;
                        let icon = if active {
                            if tab.sort_direction == SortDirection::Asc {
                                lucide("arrow-up")
                                    .size(px(12.0))
                                    .text_color(theme.primary)
                            } else {
                                lucide("arrow-down")
                                    .size(px(12.0))
                                    .text_color(theme.primary)
                            }
                        } else {
                            lucide("arrow-up-down")
                                .size(px(11.0))
                                .text_color(theme.muted_foreground.opacity(0.45))
                        };
                        div()
                            .id("fm-sort-size")
                            .w(px(100.0))
                            .h_full()
                            .pr_3()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1()
                            .cursor_pointer()
                            .when(active, |el| el.text_color(theme.foreground))
                            .hover(|st| st.text_color(theme.foreground))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_active_tab_sort(FileSortField::Size, window, cx);
                            }))
                            .child(s.size())
                            .child(icon)
                    })
                    .child({
                        let active = tab.sort_field == FileSortField::Modified;
                        let icon = if active {
                            if tab.sort_direction == SortDirection::Asc {
                                lucide("arrow-up")
                                    .size(px(12.0))
                                    .text_color(theme.primary)
                            } else {
                                lucide("arrow-down")
                                    .size(px(12.0))
                                    .text_color(theme.primary)
                            }
                        } else {
                            lucide("arrow-up-down")
                                .size(px(11.0))
                                .text_color(theme.muted_foreground.opacity(0.45))
                        };
                        div()
                            .id("fm-sort-modified")
                            .w(px(140.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .when(active, |el| el.text_color(theme.foreground))
                            .hover(|st| st.text_color(theme.foreground))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_active_tab_sort(FileSortField::Modified, window, cx);
                            }))
                            .child(s.modified())
                            .child(icon)
                    })
                    .child(div().w(px(184.0)).text_right().child(s.actions())),
            )
            // 6. 文件列表内容区
            .child(self.render_file_rows(&tab, cx))
            // 7. 智能分页栏（>100 项或搜索模式显示）
            .when(
                tab.pagination_mode == PaginationMode::Paginated || tab.is_searching,
                |el| el.child(self.render_pagination_bar(&tab, cx)),
            )
    }

    fn render_breadcrumb_bar(
        &self,
        tab: &FileTabState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);

        if tab.path_editing {
            return div()
                .h(px(34.0))
                .px_3()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.muted.opacity(0.35))
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(Input::new(&self.path_input).xsmall()))
                .child(
                    Button::new("path-edit-go")
                        .primary()
                        .xsmall()
                        .label(s.pick("跳转", "Go"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let val = this.path_input.read(cx).value().to_string();
                            this.commit_inline_path_edit(val, window, cx);
                        })),
                )
                .into_any_element();
        }

        let segments: Vec<(String, String)> = {
            let mut out = Vec::new();
            let mut acc = String::new();
            for part in tab.current_path.split('/').filter(|p| !p.is_empty()) {
                acc.push('/');
                acc.push_str(part);
                out.push((part.to_string(), format!("{}/", acc)));
            }
            out
        };

        div()
            .id("breadcrumb-bar")
            .h(px(34.0))
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.muted.opacity(0.3))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(Button::new("bc-root").ghost().xsmall().label("/").on_click(
                        cx.listener(|this, _, window, cx| {
                            this.navigate_active_tab_to("/".to_string(), window, cx);
                        }),
                    ))
                    .children(
                        segments
                            .into_iter()
                            .enumerate()
                            .flat_map(|(i, (label, path))| {
                                let sep = div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("/");
                                let btn = Button::new(("bc-seg", i))
                                    .ghost()
                                    .xsmall()
                                    .label(label)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.navigate_active_tab_to(path.clone(), window, cx);
                                    }));
                                vec![sep.into_any_element(), btn.into_any_element()]
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(tab.is_searching, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.primary)
                                .mr_2()
                                .child(format!(
                                    "{}: \"{}\"",
                                    s.pick("搜索", "Search"),
                                    tab.search_query
                                )),
                        )
                    })
                    .when(!tab.loading, |el| {
                        let selected = tab.selected_paths.len();
                        let count_label = if selected > 0 {
                            match self.lang {
                                Lang::Zh => format!("已选 {} / {} 项", selected, tab.total),
                                Lang::En => format!("{} / {} selected", selected, tab.total),
                            }
                        } else {
                            match self.lang {
                                Lang::Zh => format!("共 {} 项", tab.total),
                                Lang::En => format!("{} items", tab.total),
                            }
                        };
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .mr_2()
                                .child(count_label),
                        )
                    })
                    .child(
                        Button::new("bc-edit-path")
                            .ghost()
                            .xsmall()
                            .icon(lucide("pencil"))
                            .tooltip(s.pick("手动输入路径", "Edit Path"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_inline_path_edit(window, cx);
                            })),
                    )
                    .child(
                        Button::new("bc-copy-path")
                            .ghost()
                            .xsmall()
                            .icon(lucide("copy"))
                            .tooltip(s.pick("复制路径", "Copy Path"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.copy_active_path(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_file_rows(&self, tab: &FileTabState, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);

        if tab.loading {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(s.pick("正在加载目录内容...", "Loading directory..."))
                .into_any_element();
        }

        if let Some(err) = &tab.error {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .child(lucide("triangle-alert").large().text_color(theme.danger))
                .child(
                    div()
                        .max_w(px(500.0))
                        .text_sm()
                        .text_center()
                        .text_color(theme.danger)
                        .child(err.clone()),
                )
                .child(
                    Button::new("fm-retry-btn")
                        .small()
                        .icon(lucide("refresh-cw"))
                        .label(s.pick("重试", "Retry"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.refresh_active_tab(window, cx);
                        })),
                )
                .into_any_element();
        }

        if tab.files.is_empty() {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(
                    lucide("folder-open")
                        .large()
                        .text_color(theme.muted_foreground),
                )
                .child(s.empty_dir())
                .child(div().text_xs().child(s.pick(
                    "支持将本地文件或文件夹直接拖拽至此区域上传",
                    "Drag and drop local files or folders here to upload",
                )))
                .into_any_element();
        }

        let conn_id = tab.connection_id.clone();
        let current_path = tab.current_path.clone();
        let conn_protocol = self
            .connection_by_id(&conn_id)
            .map(|c| c.protocol_type.clone())
            .unwrap_or_default();
        let other_connections: Vec<(String, String)> = self
            .connections
            .iter()
            .filter(|c| c.id != conn_id)
            .map(|c| (c.id.clone(), c.name.clone()))
            .collect();
        let editors = self.configured_editors.clone();
        let entity = cx.entity().clone();
        let lang = self.lang;
        let selected_drag_items = Arc::new(collect_selected_drag_items(tab));

        div()
            .id("fm-file-list-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .children(tab.files.iter().enumerate().map(|(idx, file)| {
                let checked = tab.selected_paths.contains(&file.path);
                let is_self_dir = is_self_referential_dir_entry(file, &current_path);
                let active_sess = tab.active_session_for_path(&file.path).cloned();
                let editable = !file.is_dir && is_text_editable(&file.name);
                let previewable = !file.is_dir && is_previewable(&file.name);

                let file_path = file.path.clone();
                let file_name = file.name.clone();
                let is_dir = file.is_dir;
                let file_size = file.size;

                let drag_items = if is_self_dir {
                    Arc::new(Vec::new())
                } else if checked && !selected_drag_items.is_empty() {
                    Arc::clone(&selected_drag_items)
                } else {
                    Arc::new(vec![DragRemoteFileItem {
                        source_path: file_path.clone(),
                        file_name: file_name.clone(),
                        is_dir,
                    }])
                };

                let drag_payload = DragRemoteFilePayload {
                    source_connection_id: conn_id.clone(),
                    items: drag_items,
                };
                let ctx_copy_payload = drag_payload.clone();
                let preview_name = file_name.clone();

                let row_bg = if checked {
                    theme.primary.opacity(0.08)
                } else {
                    theme.transparent
                };

                let (row_icon, row_icon_color) = if is_dir {
                    ("folder", theme.warning)
                } else {
                    file_icon_and_color(&file_name, theme)
                };

                let ent_ctx = entity.clone();
                let cid_ctx = conn_id.clone();
                let fp_ctx = file_path.clone();
                let fn_ctx = file_name.clone();
                let proto_ctx = conn_protocol.clone();
                let editors_ctx = editors.clone();
                let others_ctx = other_connections.clone();
                let sess_ctx = active_sess.clone();

                div()
                    .id(("fm-row", idx))
                    .h(px(40.0))
                    .flex_shrink_0()
                    .mx_2()
                    .px_2()
                    .rounded_lg()
                    .bg(row_bg)
                    .border_b_1()
                    .border_color(theme.border.opacity(0.35))
                    .flex()
                    .items_center()
                    .hover(|st| st.bg(theme.list_hover.opacity(0.75)))
                    .when(!is_self_dir, |el| {
                        el.on_drag(drag_payload, move |payload, _, _, cx| {
                            cx.new(|_| RemoteFileDragPreview {
                                name: preview_name.clone(),
                                is_dir,
                                count: payload.items.len(),
                                lang,
                            })
                        })
                    })
                    .on_click(cx.listener({
                        let cid = conn_id.clone();
                        let fp = file_path.clone();
                        let fname = file_name.clone();
                        move |this, ev: &ClickEvent, window, cx| {
                            if ev.click_count() >= 2 {
                                if is_dir && !is_self_dir {
                                    this.navigate_active_tab_to(
                                        normalize_remote_path(&fp),
                                        window,
                                        cx,
                                    );
                                } else if !is_dir && previewable {
                                    this.open_file_preview(
                                        cid.clone(),
                                        fp.clone(),
                                        fname.clone(),
                                        file_size,
                                        window,
                                        cx,
                                    );
                                }
                            }
                        }
                    }))
                    .context_menu(move |mut menu, window, cx| {
                        let st = Strings(lang);
                        if !is_dir && previewable {
                            let ent = ent_ctx.clone();
                            let cid = cid_ctx.clone();
                            let fp = fp_ctx.clone();
                            let f_name = fn_ctx.clone();
                            menu = menu.item(
                                PopupMenuItem::new(st.preview())
                                    .icon(lucide("eye"))
                                    .on_click(move |_, window, cx| {
                                        ent.update(cx, |app, cx| {
                                            app.open_file_preview(
                                                cid.clone(),
                                                fp.clone(),
                                                f_name.clone(),
                                                file_size,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        if !is_dir {
                            let ent = ent_ctx.clone();
                            let cid = cid_ctx.clone();
                            let fp = fp_ctx.clone();
                            let f_name = fn_ctx.clone();
                            menu = menu.item(
                                PopupMenuItem::new(st.download())
                                    .icon(lucide("download"))
                                    .on_click(move |_, window, cx| {
                                        ent.update(cx, |app, cx| {
                                            app.trigger_download_file(
                                                cid.clone(),
                                                fp.clone(),
                                                f_name.clone(),
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                            // 复制 CLI / curl 下载命令子菜单
                            let ent_b = ent_ctx.clone();
                            let ent_p = ent_ctx.clone();
                            let ent_c = ent_ctx.clone();
                            let cid_b = cid_ctx.clone();
                            let cid_p = cid_ctx.clone();
                            let cid_c = cid_ctx.clone();
                            let fp_b = fp_ctx.clone();
                            let fp_p = fp_ctx.clone();
                            let fp_c = fp_ctx.clone();
                            let allow_curl = proto_ctx != "fs";
                            menu = menu.submenu(
                                st.pick("复制下载命令", "Copy Download Command"),
                                window,
                                cx,
                                move |sub, _, _| {
                                    let mut sub = sub;
                                    if allow_curl {
                                        sub = sub.item(
                                            PopupMenuItem::new(st.copy_curl())
                                                .icon(lucide("copy"))
                                                .on_click({
                                                    let ent = ent_c.clone();
                                                    let cid = cid_c.clone();
                                                    let fp = fp_c.clone();
                                                    move |_, window, cx| {
                                                        ent.update(cx, |app, cx| {
                                                            app.copy_curl_download_command(
                                                                cid.clone(),
                                                                fp.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    }
                                                }),
                                        );
                                    }
                                    sub.item(
                                        PopupMenuItem::new(st.copy_cli_bash())
                                            .icon(lucide("terminal"))
                                            .on_click({
                                                let ent = ent_b.clone();
                                                let cid = cid_b.clone();
                                                let fp = fp_b.clone();
                                                move |_, window, cx| {
                                                    ent.update(cx, |app, cx| {
                                                        app.copy_cli_download_command(
                                                            cid.clone(),
                                                            fp.clone(),
                                                            "bash",
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new(st.copy_cli_powershell())
                                            .icon(lucide("terminal"))
                                            .on_click({
                                                let ent = ent_p.clone();
                                                let cid = cid_p.clone();
                                                let fp = fp_p.clone();
                                                move |_, window, cx| {
                                                    ent.update(cx, |app, cx| {
                                                        app.copy_cli_download_command(
                                                            cid.clone(),
                                                            fp.clone(),
                                                            "powershell",
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }
                                            }),
                                    )
                                },
                            );
                        }
                        // 使用指定编辑器打开 / 会话操作
                        if editable && !editors_ctx.is_empty() {
                            let ed_list = editors_ctx.clone();
                            let ent_e = ent_ctx.clone();
                            let cid_e = cid_ctx.clone();
                            let fp_e = fp_ctx.clone();
                            let sess_e = sess_ctx.clone();
                            menu = menu.submenu(
                                st.pick("用编辑器打开", "Open with Editor"),
                                window,
                                cx,
                                move |mut sub, _, _| {
                                    for ed in &ed_list {
                                        let ent = ent_e.clone();
                                        let cid = cid_e.clone();
                                        let fp = fp_e.clone();
                                        let ed_id = ed.id.clone();
                                        let sess = sess_e.clone();
                                        sub =
                                            sub.item(PopupMenuItem::new(ed.name.clone()).on_click(
                                                move |_, window, cx| {
                                                    ent.update(cx, |app, cx| {
                                                        if let Some(s_rec) = sess.clone() {
                                                            app.reopen_edit_session_by_id(
                                                                s_rec.session_id,
                                                                Some(ed_id.clone()),
                                                                window,
                                                                cx,
                                                            );
                                                        } else {
                                                            app.start_edit_session_flow(
                                                                cid.clone(),
                                                                fp.clone(),
                                                                Some(ed_id.clone()),
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    });
                                                },
                                            ));
                                    }
                                    sub
                                },
                            );
                        }
                        if let Some(sess) = sess_ctx.clone() {
                            let sid_r = sess.session_id.clone();
                            let sid_a = sess.session_id.clone();
                            let ent_r = ent_ctx.clone();
                            let ent_a = ent_ctx.clone();
                            menu = menu
                                .item(PopupMenuItem::new(st.reopen_edit()).on_click(
                                    move |_, window, cx| {
                                        ent_r.update(cx, |app, cx| {
                                            app.reopen_edit_session_by_id(
                                                sid_r.clone(),
                                                None,
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ))
                                .item(PopupMenuItem::new(st.abandon_edit()).on_click(
                                    move |_, window, cx| {
                                        ent_a.update(cx, |app, cx| {
                                            app.confirm_abandon_edit_session(
                                                sid_a.clone(),
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ));
                        }
                        // 复制到其他连接子菜单
                        if !others_ctx.is_empty() && !is_self_dir {
                            let targets = others_ctx.clone();
                            let ent_t = ent_ctx.clone();
                            let copy_payload = ctx_copy_payload.clone();
                            let copy_label = if copy_payload.items.len() > 1 {
                                match lang {
                                    Lang::Zh => format!(
                                        "{} ({} 项)",
                                        st.copy_to_connection(),
                                        copy_payload.items.len()
                                    ),
                                    Lang::En => format!(
                                        "{} ({} items)",
                                        st.copy_to_connection(),
                                        copy_payload.items.len()
                                    ),
                                }
                            } else {
                                st.copy_to_connection().to_string()
                            };
                            menu = menu.submenu(copy_label, window, cx, move |mut sub, _, _| {
                                for (target_id, target_name) in &targets {
                                    let ent = ent_t.clone();
                                    let tid = target_id.clone();
                                    let payload = copy_payload.clone();
                                    sub =
                                        sub.item(PopupMenuItem::new(target_name.clone()).on_click(
                                            move |_, window, cx| {
                                                ent.update(cx, |app, cx| {
                                                    app.handle_cross_connection_drop(
                                                        payload.clone(),
                                                        tid.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ));
                                }
                                sub
                            });
                        }
                        if !is_self_dir {
                            let ent_d = ent_ctx.clone();
                            let cid_d = cid_ctx.clone();
                            let fp_d = fp_ctx.clone();
                            let fn_d = fn_ctx.clone();
                            menu = menu.separator().item(
                                PopupMenuItem::new(st.delete())
                                    .icon(lucide("trash"))
                                    .on_click(move |_, window, cx| {
                                        ent_d.update(cx, |app, cx| {
                                            app.confirm_delete_remote_file(
                                                cid_d.clone(),
                                                fp_d.clone(),
                                                fn_d.clone(),
                                                is_dir,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .child(
                        div().w(px(32.0)).child(
                            Checkbox::new(("fm-row-cb", idx))
                                .checked(checked)
                                .on_change(cx.listener({
                                    let fp = file_path.clone();
                                    move |this, val, _, cx| {
                                        this.set_row_selected(&fp, *val, cx);
                                    }
                                })),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.0))
                            .flex()
                            .items_center()
                            .gap_2()
                            .pr_2()
                            .cursor_pointer()
                            .child(
                                lucide("grip-vertical")
                                    .xsmall()
                                    .text_color(theme.muted_foreground.opacity(0.6)),
                            )
                            .child(
                                div()
                                    .size(px(26.0))
                                    .flex_shrink_0()
                                    .rounded_md()
                                    .bg(row_icon_color.opacity(0.13))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(lucide(row_icon).xsmall().text_color(row_icon_color)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(if is_dir {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(file_name.clone()),
                            )
                            .when(active_sess.is_some(), |el| {
                                el.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded_sm()
                                        .bg(theme.warning.opacity(0.18))
                                        .text_color(theme.warning)
                                        .text_xs()
                                        .child(s.pick("编辑中", "Editing")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(100.0))
                            .text_right()
                            .pr_3()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(if is_dir {
                                "-".to_string()
                            } else {
                                file_size
                                    .map(format_bytes)
                                    .unwrap_or_else(|| "-".to_string())
                            }),
                    )
                    .child(
                        div()
                            .w(px(140.0))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format_modified_time(file.modified.as_deref())),
                    )
                    .child(
                        div()
                            .w(px(184.0))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1()
                            .when_some(active_sess.clone(), |el, sess| {
                                let sid = sess.session_id.clone();
                                el.child(
                                    Button::new(("row-finish-edit", idx))
                                        .primary()
                                        .xsmall()
                                        .icon(lucide("check"))
                                        .tooltip(s.finish_edit())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.finish_edit_session_by_id(
                                                sid.clone(),
                                                "normal".to_string(),
                                                None,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .when(editable && active_sess.is_none(), |el| {
                                let cid = conn_id.clone();
                                let fp = file_path.clone();
                                el.child(
                                    Button::new(("row-edit", idx))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("pencil"))
                                        .tooltip(s.edit())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.start_edit_session_flow(
                                                cid.clone(),
                                                fp.clone(),
                                                None,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .when(previewable, |el| {
                                let cid = conn_id.clone();
                                let fp = file_path.clone();
                                let fname = file_name.clone();
                                el.child(
                                    Button::new(("row-preview", idx))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("eye"))
                                        .tooltip(s.preview())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_file_preview(
                                                cid.clone(),
                                                fp.clone(),
                                                fname.clone(),
                                                file_size,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .when(!is_dir, |el| {
                                let cid = conn_id.clone();
                                let fp = file_path.clone();
                                let fname = file_name.clone();
                                let ent_cmd = entity.clone();
                                let cid_cmd = conn_id.clone();
                                let fp_cmd = file_path.clone();
                                let allow_curl = conn_protocol != "fs";
                                let cmd_tooltip = if allow_curl {
                                    s.pick(
                                        "复制下载命令 (curl / Bash / PowerShell)",
                                        "Copy Download Command (curl / Bash / PowerShell)",
                                    )
                                } else {
                                    s.pick(
                                        "复制下载命令 (Bash / PowerShell)",
                                        "Copy Download Command (Bash / PowerShell)",
                                    )
                                };
                                el.child(
                                    Button::new(("row-dl", idx))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("download"))
                                        .tooltip(s.download())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.trigger_download_file(
                                                cid.clone(),
                                                fp.clone(),
                                                fname.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(("row-copy-cmd", idx))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("terminal"))
                                        .tooltip(cmd_tooltip)
                                        .dropdown_menu_with_anchor(
                                            Anchor::TopRight,
                                            move |menu, _, _| {
                                                let st = Strings(lang);
                                                let mut menu = menu;
                                                if allow_curl {
                                                    let ent = ent_cmd.clone();
                                                    let cid_c = cid_cmd.clone();
                                                    let fp_c = fp_cmd.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(st.copy_curl())
                                                            .icon(lucide("copy"))
                                                            .on_click(move |_, window, cx| {
                                                                ent.update(cx, |app, cx| {
                                                                    app.copy_curl_download_command(
                                                                        cid_c.clone(),
                                                                        fp_c.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                });
                                                            }),
                                                    );
                                                }
                                                let ent_b = ent_cmd.clone();
                                                let cid_b = cid_cmd.clone();
                                                let fp_b = fp_cmd.clone();
                                                let ent_p = ent_cmd.clone();
                                                let cid_p = cid_cmd.clone();
                                                let fp_p = fp_cmd.clone();
                                                menu.item(
                                                    PopupMenuItem::new(st.copy_cli_bash())
                                                        .icon(lucide("terminal"))
                                                        .on_click(move |_, window, cx| {
                                                            ent_b.update(cx, |app, cx| {
                                                                app.copy_cli_download_command(
                                                                    cid_b.clone(),
                                                                    fp_b.clone(),
                                                                    "bash",
                                                                    window,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                )
                                                .item(
                                                    PopupMenuItem::new(st.copy_cli_powershell())
                                                        .icon(lucide("terminal"))
                                                        .on_click(move |_, window, cx| {
                                                            ent_p.update(cx, |app, cx| {
                                                                app.copy_cli_download_command(
                                                                    cid_p.clone(),
                                                                    fp_p.clone(),
                                                                    "powershell",
                                                                    window,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                )
                                            },
                                        ),
                                )
                            })
                            .child(
                                Button::new(("row-del", idx))
                                    .ghost()
                                    .xsmall()
                                    .disabled(is_self_dir)
                                    .icon(lucide("trash").text_color(theme.danger))
                                    .tooltip(s.delete())
                                    .on_click(cx.listener({
                                        let cid = conn_id.clone();
                                        let fp = file_path.clone();
                                        let fname = file_name.clone();
                                        move |this, _, window, cx| {
                                            this.confirm_delete_remote_file(
                                                cid.clone(),
                                                fp.clone(),
                                                fname.clone(),
                                                is_dir,
                                                window,
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    )
            }))
            .into_any_element()
    }

    fn render_pagination_bar(
        &self,
        tab: &FileTabState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);
        let total_pages = tab.total.div_ceil(tab.page_size).max(1);
        let current_page = tab.page;
        let has_prev = current_page > 0;
        let has_next = current_page + 1 < total_pages;

        div()
            .h(px(36.0))
            .px_3()
            .border_t_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .justify_between()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(match (self.lang, tab.streaming_more) {
                (Lang::Zh, true) => format!(
                    "第 {} / {}+ 页 · 已加载 {}+ 项（后台加载中…）",
                    current_page + 1,
                    total_pages,
                    tab.total
                ),
                (Lang::En, true) => format!(
                    "Page {} of {}+ · Loaded {}+ items (loading more…)",
                    current_page + 1,
                    total_pages,
                    tab.total
                ),
                (Lang::Zh, false) => format!(
                    "第 {} / {} 页 · 共 {} 项",
                    current_page + 1,
                    total_pages,
                    tab.total
                ),
                (Lang::En, false) => format!(
                    "Page {} of {} · {} total",
                    current_page + 1,
                    total_pages,
                    tab.total
                ),
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children([25usize, 50, 100, 200].into_iter().map(|sz| {
                        let active = tab.page_size == sz;
                        Button::new(("page-sz", sz))
                            .xsmall()
                            .with_variant(if active {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .label(format!("{}/p", sz))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.change_active_tab_page_size(sz, window, cx);
                            }))
                    }))
                    .child(
                        Button::new("page-prev")
                            .xsmall()
                            .disabled(!has_prev)
                            .label(s.pick("上一页", "Prev"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if current_page > 0 {
                                    this.goto_active_tab_page(current_page - 1, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("page-next")
                            .xsmall()
                            .disabled(!has_next)
                            .label(s.pick("下一页", "Next"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.goto_active_tab_page(current_page + 1, window, cx);
                            })),
                    ),
            )
    }

    // ==================== Tab & Navigation Logic ====================

    pub fn select_or_open_connection(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.iter().any(|t| t.connection_id == connection_id) {
            self.activate_tab(connection_id, window, cx);
            return;
        }
        let mut tab = FileTabState::new(connection_id.to_string());
        tab.active_sessions = self
            .all_active_sessions
            .iter()
            .filter(|s| s.connection_id == connection_id)
            .cloned()
            .collect();
        self.tabs.push(tab);
        self.active_tab_id = Some(connection_id.to_string());
        self.last_paths
            .entry(connection_id.to_string())
            .or_insert_with(|| "/".to_string());
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();

        self.load_tab_files(connection_id.to_string(), "/".to_string(), 0, window, cx);
        self.refresh_edit_sessions_async(Some(connection_id.to_string()), window, cx);
    }

    pub fn activate_tab(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_tab_id = Some(connection_id.to_string());
        let query = self
            .active_tab()
            .map(|t| t.search_query.clone())
            .unwrap_or_default();
        self.search_input
            .update(cx, |s, cx| s.set_value(query, window, cx));
        cx.notify();
    }

    pub fn activate_tab_by_index(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(cid) = self.tabs.get(index).map(|t| t.connection_id.clone()) {
            self.activate_tab(&cid, window, cx);
        }
    }

    pub fn jump_to_edit_session(
        &mut self,
        connection_id: &str,
        remote_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_sessions_popover_open = false;
        let parent = parent_remote_path(remote_path);
        if self.tabs.iter().any(|t| t.connection_id == connection_id) {
            self.activate_tab(connection_id, window, cx);
            self.navigate_active_tab_to(parent, window, cx);
        } else {
            let mut tab = FileTabState::new(connection_id.to_string());
            tab.current_path = parent.clone();
            tab.push_history(parent.clone());
            tab.active_sessions = self
                .all_active_sessions
                .iter()
                .filter(|s| s.connection_id == connection_id)
                .cloned()
                .collect();
            self.tabs.push(tab);
            self.active_tab_id = Some(connection_id.to_string());
            self.last_paths
                .insert(connection_id.to_string(), parent.clone());
            self.search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            cx.notify();

            self.load_tab_files(connection_id.to_string(), parent, 0, window, cx);
            self.refresh_edit_sessions_async(Some(connection_id.to_string()), window, cx);
        }
    }

    pub fn close_tab(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        if let Some(pos) = self
            .tabs
            .iter()
            .position(|t| t.connection_id == connection_id)
        {
            let mut removed = self.tabs.remove(pos);
            removed.cancel_in_flight_list();
            if self.active_tab_id.as_deref() == Some(connection_id) {
                self.active_tab_id = self
                    .tabs
                    .get(pos)
                    .or_else(|| self.tabs.last())
                    .map(|t| t.connection_id.clone());
            }
            cx.notify();
        }
    }

    pub fn close_active_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.active_tab_id.clone() {
            self.close_tab(&id, cx);
        }
    }

    pub fn close_other_tabs(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.active_tab_id.clone() {
            for tab in &mut self.tabs {
                if tab.connection_id != id {
                    tab.cancel_in_flight_list();
                }
            }
            self.tabs.retain(|t| t.connection_id == id);
            cx.notify();
        }
    }

    pub fn close_all_tabs(&mut self, cx: &mut Context<Self>) {
        for tab in &mut self.tabs {
            tab.cancel_in_flight_list();
        }
        self.tabs.clear();
        self.active_tab_id = None;
        cx.notify();
    }

    pub fn refresh_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab().cloned() else {
            return;
        };
        file::invalidate_directory_cache(&tab.connection_id, &tab.current_path);
        if tab.is_searching {
            self.run_search_async(
                tab.connection_id,
                tab.current_path,
                tab.search_query,
                tab.page,
                tab.page_size,
                window,
                cx,
            );
        } else {
            self.load_tab_files_with_options(
                tab.connection_id,
                tab.current_path,
                tab.page,
                true,
                window,
                cx,
            );
        }
    }

    pub fn switch_active_tab_relative(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.len() <= 1 {
            return;
        }
        let current_idx = self
            .active_tab_id
            .as_deref()
            .and_then(|id| self.tabs.iter().position(|t| t.connection_id == id))
            .unwrap_or(0);
        let len = self.tabs.len() as isize;
        let next_idx = (current_idx as isize + delta).rem_euclid(len) as usize;
        let next_id = self.tabs[next_idx].connection_id.clone();
        self.activate_tab(&next_id, window, cx);
    }

    pub fn navigate_active_tab_to(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_active_tab_internal(path, true, window, cx);
    }

    pub fn navigate_active_tab_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.active_tab_mut().and_then(|t| t.go_back()) else {
            return;
        };
        self.navigate_active_tab_internal(target, false, window, cx);
    }

    pub fn navigate_active_tab_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.active_tab_mut().and_then(|t| t.go_forward()) else {
            return;
        };
        self.navigate_active_tab_internal(target, false, window, cx);
    }

    fn navigate_active_tab_internal(
        &mut self,
        path: String,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cid) = self.active_tab_id.clone() else {
            return;
        };
        let norm = normalize_remote_dir_path(&path);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.connection_id == cid) {
            tab.current_path = norm.clone();
            if record_history {
                tab.push_history(norm.clone());
            }
            tab.page = 0;
            tab.is_searching = false;
            tab.search_query.clear();
            tab.selected_paths.clear();
            tab.path_editing = false;
        }
        self.last_paths.insert(cid.clone(), norm.clone());
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.load_tab_files(cid, norm, 0, window, cx);
    }

    pub fn navigate_active_tab_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur) = self.active_tab().map(|t| t.current_path.clone()) else {
            return;
        };
        let parent = parent_remote_path(&cur);
        self.navigate_active_tab_to(parent, window, cx);
    }

    pub fn start_inline_path_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur) = self.active_tab().map(|t| t.current_path.clone()) else {
            return;
        };
        if let Some(tab) = self.active_tab_mut() {
            tab.path_editing = true;
        }
        self.path_input.update(cx, |s, cx| {
            s.set_value(cur, window, cx);
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    pub fn commit_inline_path_edit(
        &mut self,
        raw: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw.trim();
        if trimmed
            .chars()
            .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        {
            Self::notify_warning(
                Strings(self.lang).pick("路径包含非法字符", "Path contains invalid characters"),
                window,
                cx,
            );
            return;
        }
        let target = normalize_remote_path(trimmed);
        self.navigate_active_tab_to(target, window, cx);
    }

    pub fn focus_search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn copy_active_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.active_tab().map(|t| t.current_path.clone()) {
            cx.write_to_clipboard(ClipboardItem::new_string(path));
            Self::notify_success(
                Strings(self.lang).pick("已复制当前路径", "Current path copied"),
                window,
                cx,
            );
        }
    }

    pub fn submit_search(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let q = query.trim().to_string();
        if q.is_empty() {
            self.clear_search(window, cx);
            return;
        }
        let Some((cid, path, page_size)) = self
            .active_tab()
            .map(|t| (t.connection_id.clone(), t.current_path.clone(), t.page_size))
        else {
            return;
        };
        if let Some(tab) = self.active_tab_mut() {
            tab.is_searching = true;
            tab.search_query = q.clone();
            tab.page = 0;
            tab.selected_paths.clear();
        }
        self.run_search_async(cid, path, q, 0, page_size, window, cx);
    }

    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((cid, path)) = self
            .active_tab()
            .map(|t| (t.connection_id.clone(), t.current_path.clone()))
        else {
            return;
        };
        if let Some(tab) = self.active_tab_mut() {
            tab.is_searching = false;
            tab.search_query.clear();
            tab.page = 0;
        }
        self.load_tab_files(cid, path, 0, window, cx);
    }

    fn goto_active_tab_page(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab().cloned() else {
            return;
        };
        if tab.is_searching {
            self.run_search_async(
                tab.connection_id,
                tab.current_path,
                tab.search_query,
                page,
                tab.page_size,
                window,
                cx,
            );
        } else {
            self.load_tab_files(tab.connection_id, tab.current_path, page, window, cx);
        }
    }

    fn change_active_tab_page_size(
        &mut self,
        page_size: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.active_tab_mut() {
            tab.page_size = page_size;
            tab.page = 0;
        }
        self.goto_active_tab_page(0, window, cx);
    }

    fn toggle_active_tab_sort(
        &mut self,
        field: FileSortField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((is_searching, can_sort_in_place, sort_field, sort_direction)) =
            self.active_tab_mut().map(|tab| {
                if tab.sort_field == field {
                    tab.sort_direction = tab.sort_direction.toggled();
                } else {
                    tab.sort_field = field;
                    tab.sort_direction = field.default_direction();
                }
                tab.page = 0;
                (
                    tab.is_searching,
                    tab.pagination_mode == PaginationMode::All
                        && !tab.loading
                        && !tab.streaming_more,
                    tab.sort_field,
                    tab.sort_direction,
                )
            })
        else {
            return;
        };

        if !is_searching && can_sort_in_place {
            if let Some(tab) = self.active_tab_mut() {
                cache::sort_file_infos_by(&mut tab.files, sort_field, sort_direction);
            }
            cx.notify();
            return;
        }

        self.goto_active_tab_page(0, window, cx);
    }

    /// 智能加载目录：优先 0ms 命中内存缓存；未命中时流式增量拉取（首屏 1 次请求秒开），
    /// 后台流式补齐其余条目并写入缓存，切换目录时自动取消旧流。
    pub fn load_tab_files(
        &mut self,
        connection_id: String,
        path: String,
        page: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_tab_files_with_options(connection_id, path, page, false, window, cx);
    }

    pub fn load_tab_files_with_options(
        &mut self,
        connection_id: String,
        path: String,
        page: usize,
        force_refresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (page_size, sort_field, sort_direction) = self
            .tabs
            .iter()
            .find(|t| t.connection_id == connection_id)
            .map(|t| (t.page_size, t.sort_field, t.sort_direction))
            .unwrap_or((50, FileSortField::Name, SortDirection::Asc));

        // 取消该标签页上一次仍在后台执行的流式拉取，并分配新的请求序号防乱序回写
        let req_id = if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| t.connection_id == connection_id)
        {
            tab.cancel_in_flight_list();
            tab.list_request_id = tab.list_request_id.wrapping_add(1);
            tab.current_path = path.clone();
            tab.page = page;
            tab.error = None;
            tab.list_request_id
        } else {
            return;
        };

        // 快路径：非强制刷新且命中已完成内存缓存时同步零延迟渲染，无 loading 闪烁
        if !force_refresh {
            if let Some((files, total, _complete)) = file::try_get_cached_directory_page(
                &connection_id,
                &path,
                page,
                page_size,
                sort_field,
                sort_direction,
            ) {
                if let Some(tab) = self
                    .tabs
                    .iter_mut()
                    .find(|t| t.connection_id == connection_id)
                {
                    tab.files = files;
                    tab.total = total;
                    tab.pagination_mode = if total <= PAGINATION_MODE_THRESHOLD && page == 0 {
                        PaginationMode::All
                    } else {
                        PaginationMode::Paginated
                    };
                    tab.loading = false;
                    tab.streaming_more = false;
                    tab.error = None;
                }
                cx.notify();
                return;
            }
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| t.connection_id == connection_id)
        {
            tab.loading = true;
            tab.streaming_more = false;
            tab.list_cancel_token = Some(cancel_flag.clone());
        }
        cx.notify();

        let (tx, rx) = async_channel::unbounded::<DirectoryStreamUpdate>();
        let cid = connection_id.clone();
        let p = path.clone();
        let cancel_for_task = cancel_flag.clone();
        tokio_runtime().spawn(async move {
            file::stream_directory_page(
                cid,
                p,
                page,
                page_size,
                sort_field,
                sort_direction,
                force_refresh,
                cancel_for_task,
                tx,
            )
            .await;
        });

        cx.spawn_in(window, async move |this, cx| {
            while let Ok(update) = rx.recv().await {
                let mut should_stop = false;
                let _ = this.update_in(cx, |app, _window, cx| {
                    let Some(tab) = app
                        .tabs
                        .iter_mut()
                        .find(|t| t.connection_id == connection_id)
                    else {
                        should_stop = true;
                        return;
                    };
                    if tab.list_request_id != req_id {
                        should_stop = true;
                        return;
                    }
                    match update {
                        DirectoryStreamUpdate::Snapshot {
                            files,
                            total,
                            complete,
                            ..
                        } => {
                            tab.loading = false;
                            tab.streaming_more = !complete;
                            tab.total = total;
                            if !files.is_empty() || complete {
                                tab.files = files;
                            }
                            tab.pagination_mode = if complete
                                && total <= PAGINATION_MODE_THRESHOLD
                                && tab.page == 0
                            {
                                PaginationMode::All
                            } else {
                                PaginationMode::Paginated
                            };
                            tab.error = None;
                            if complete {
                                tab.list_cancel_token = None;
                            }
                        }
                        DirectoryStreamUpdate::Error(err) => {
                            tab.loading = false;
                            tab.streaming_more = false;
                            tab.error = Some(err);
                            tab.list_cancel_token = None;
                            should_stop = true;
                        }
                    }
                    cx.notify();
                });
                if should_stop {
                    break;
                }
            }
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn run_search_async(
        &mut self,
        connection_id: String,
        path: String,
        query: String,
        page: usize,
        page_size: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (req_id, sort_field, sort_direction) = if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| t.connection_id == connection_id)
        {
            tab.cancel_in_flight_list();
            tab.list_request_id = tab.list_request_id.wrapping_add(1);
            tab.loading = true;
            tab.streaming_more = false;
            tab.error = None;
            tab.page = page;
            (tab.list_request_id, tab.sort_field, tab.sort_direction)
        } else {
            return;
        };
        cx.notify();

        let cid = connection_id.clone();
        let rx = spawn_tokio(async move {
            file::search_files_sorted(
                cid,
                path,
                query,
                page,
                page_size,
                sort_field,
                sort_direction,
            )
            .await
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, _window, cx| {
                    if let Some(tab) = app
                        .tabs
                        .iter_mut()
                        .find(|t| t.connection_id == connection_id)
                    {
                        if tab.list_request_id != req_id {
                            return;
                        }
                        tab.loading = false;
                        if let Some(data) = resp.data {
                            tab.files = data.files;
                            tab.total = data.total;
                            tab.pagination_mode = PaginationMode::Paginated;
                            tab.error = None;
                        } else {
                            tab.error = resp.error;
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn set_row_selected(&mut self, path: &str, selected: bool, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab_mut() {
            if selected {
                tab.selected_paths.insert(path.to_string());
            } else {
                tab.selected_paths.remove(path);
            }
            cx.notify();
        }
    }

    fn toggle_select_all_active_tab(&mut self, select: bool, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab_mut() {
            if select {
                tab.selected_paths = tab.files.iter().map(|f| f.path.clone()).collect();
            } else {
                tab.selected_paths.clear();
            }
            cx.notify();
        }
    }

    // ==================== Create Directory & Delete ====================

    pub fn open_create_directory_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((cid, cur_path)) = self
            .active_tab()
            .map(|t| (t.connection_id.clone(), t.current_path.clone()))
        else {
            return;
        };
        let lang = self.lang;
        let s = Strings(lang);
        let dir_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(s.pick("输入文件夹名称", "Enter folder name"))
        });
        let entity = cx.entity().clone();

        window.open_dialog(cx, move |dialog, _, _| {
            let st = Strings(lang);
            let inp = dir_input.clone();
            let ent = entity.clone();
            let cid = cid.clone();
            let base = cur_path.clone();

            dialog
                .title(st.create_folder())
                .w(px(400.0))
                .child(Input::new(&dir_input).small())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("mkdir-cancel")
                                .small()
                                .label(st.cancel())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("mkdir-ok")
                                .primary()
                                .small()
                                .label(st.confirm())
                                .on_click(move |_, window, cx| {
                                    let name = inp.read(cx).value().trim().to_string();
                                    if name.is_empty() {
                                        return;
                                    }
                                    window.close_dialog(cx);
                                    let full = join_remote_path(&base, &name);
                                    let rx = spawn_tokio({
                                        let cid = cid.clone();
                                        async move { file::create_directory(cid, full).await }
                                    });
                                    let ent = ent.clone();
                                    window
                                        .spawn(cx, async move |cx| {
                                            if let Ok(resp) = rx.recv().await {
                                                let _ = cx.update(|window, cx| {
                                                    ent.update(cx, |app, cx| {
                                                        if resp.success {
                                                            Self::notify_success(
                                                                Strings(app.lang).pick(
                                                                    "文件夹创建成功",
                                                                    "Folder created",
                                                                ),
                                                                window,
                                                                cx,
                                                            );
                                                            app.refresh_active_tab(window, cx);
                                                        } else if let Some(err) = resp.error {
                                                            Self::notify_error(err, window, cx);
                                                        }
                                                    });
                                                });
                                            }
                                        })
                                        .detach();
                                }),
                        ),
                )
        });
    }

    fn confirm_delete_remote_file(
        &mut self,
        connection_id: String,
        path: String,
        name: String,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang;
        let entity = cx.entity().clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let st = Strings(lang);
            let ent = entity.clone();
            let cid = connection_id.clone();
            let p = path.clone();
            alert
                .confirm()
                .title(st.delete())
                .description(match lang {
                    Lang::Zh => {
                        if is_dir {
                            format!("确定要删除文件夹 \"{}\" 及其全部内容吗？", name)
                        } else {
                            format!("确定要删除文件 \"{}\" 吗？", name)
                        }
                    }
                    Lang::En => {
                        if is_dir {
                            format!("Delete folder \"{}\" and all its contents?", name)
                        } else {
                            format!("Delete file \"{}\"?", name)
                        }
                    }
                })
                .ok_text(st.delete())
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(st.cancel())
                .on_ok(move |_, window, cx| {
                    let rx = spawn_tokio({
                        let cid = cid.clone();
                        let p = p.clone();
                        async move { file::delete_file(cid, p).await }
                    });
                    let ent = ent.clone();
                    let p_rem = p.clone();
                    window
                        .spawn(cx, async move |cx| {
                            if let Ok(resp) = rx.recv().await {
                                let _ = cx.update(|window, cx| {
                                    ent.update(cx, |app, cx| {
                                        if resp.success {
                                            if let Some(tab) = app.active_tab_mut() {
                                                tab.selected_paths.remove(&p_rem);
                                            }
                                            Self::notify_success(
                                                Strings(app.lang).pick("删除成功", "Deleted"),
                                                window,
                                                cx,
                                            );
                                            app.refresh_active_tab(window, cx);
                                        } else if let Some(err) = resp.error {
                                            Self::notify_error(err, window, cx);
                                        }
                                    });
                                });
                            }
                        })
                        .detach();
                    true
                })
        });
    }

    // ==================== Uploads (Single, Batch, Folder, OS Drag-Drop) ====================

    pub fn trigger_upload_single_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((cid, target_dir)) = self
            .active_tab()
            .map(|t| (t.connection_id.clone(), t.current_path.clone()))
        else {
            return;
        };
        let rx_pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select file to upload".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx_pick.await {
                if let Some(local_path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        app.upload_single_file_with_conflict_check(
                            cid, target_dir, local_path, window, cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    fn upload_single_file_with_conflict_check(
        &mut self,
        connection_id: String,
        target_dir: String,
        local_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_name = local_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "upload".to_string());
        let remote_path = join_remote_path(&target_dir, &file_name);

        let rx_check = spawn_tokio({
            let cid = connection_id.clone();
            let rp = remote_path.clone();
            async move { file::check_file_exists(cid, rp).await }
        });

        cx.spawn_in(window, async move |this, cx| {
            let exists_info = rx_check.recv().await.ok().and_then(|r| r.data);
            let _ = this.update_in(cx, |app, window, cx| {
                if let Some(info) = exists_info {
                    if info.exists && info.is_dir {
                        Self::notify_error(
                            Strings(app.lang).pick(
                                "远端已存在同名文件夹，无法覆盖上传",
                                "A remote folder with the same name exists",
                            ),
                            window,
                            cx,
                        );
                        return;
                    }
                    if info.exists {
                        let lang = app.lang;
                        let entity = cx.entity().clone();
                        let fname = file_name.clone();
                        window.open_alert_dialog(cx, move |alert, _, _| {
                            let st = Strings(lang);
                            let ent = entity.clone();
                            let cid = connection_id.clone();
                            let lp = local_path.clone();
                            let rp = remote_path.clone();
                            alert
                                .confirm()
                                .title(st.pick("覆盖确认", "Overwrite Confirmation"))
                                .description(match lang {
                                    Lang::Zh => format!("远端已存在文件 \"{}\"，是否覆盖？", fname),
                                    Lang::En => {
                                        format!("File \"{}\" already exists. Overwrite?", fname)
                                    }
                                })
                                .ok_text(st.pick("覆盖", "Overwrite"))
                                .ok_variant(ButtonVariant::Danger)
                                .cancel_text(st.cancel())
                                .on_ok(move |_, window, cx| {
                                    ent.update(cx, |app, cx| {
                                        app.start_single_file_upload(
                                            cid.clone(),
                                            lp.clone(),
                                            rp.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                    true
                                })
                        });
                        return;
                    }
                }
                app.start_single_file_upload(connection_id, local_path, remote_path, window, cx);
            });
        })
        .detach();
    }

    fn start_single_file_upload(
        &mut self,
        connection_id: String,
        local_path: PathBuf,
        remote_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_name = local_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        let title = Strings(self.lang).upload_file().to_string();
        let task_id = self.enqueue_transfer(
            TransferState::new(TransferKind::Upload, title, file_name),
            cx,
        );

        let (tx, rx_prog) = async_channel::unbounded::<UploadProgressPayload>();
        let lp_str = local_path.to_string_lossy().to_string();
        let cid_run = connection_id.clone();
        let rx_done = spawn_tokio(async move {
            file::upload_file(Some(tx), cid_run, lp_str, remote_path, true).await
        });

        self.spawn_transfer_progress_loop(task_id.clone(), rx_prog, window, cx);

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx_done.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if resp.success {
                        app.finish_transfer(&task_id, None, false, cx);
                        Self::notify_success(
                            Strings(app.lang).pick("文件上传成功", "File uploaded"),
                            window,
                            cx,
                        );
                        app.refresh_active_tab(window, cx);
                    } else if let Some(err) = resp.error {
                        let is_cancel =
                            err.contains("已取消") || err.to_lowercase().contains("cancel");
                        app.finish_transfer(
                            &task_id,
                            if is_cancel { None } else { Some(err.clone()) },
                            is_cancel,
                            cx,
                        );
                        if is_cancel {
                            Self::notify_info(
                                Strings(app.lang).pick("上传已取消", "Upload cancelled"),
                                window,
                                cx,
                            );
                        } else {
                            Self::notify_error(err, window, cx);
                        }
                    } else {
                        app.finish_transfer(&task_id, None, false, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn trigger_upload_batch_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((cid, target_dir)) = self
            .active_tab()
            .map(|t| (t.connection_id.clone(), t.current_path.clone()))
        else {
            return;
        };
        let rx_pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Select files to batch upload".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx_pick.await {
                if !paths.is_empty() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        app.prepare_batch_upload_plan(cid, target_dir, paths, window, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn prepare_batch_upload_plan(
        &mut self,
        connection_id: String,
        target_dir: String,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = spawn_tokio({
            let cid = connection_id.clone();
            let base = target_dir.clone();
            async move {
                let mut seen_names = HashSet::new();
                let mut items = Vec::with_capacity(paths.len());
                for p in paths {
                    let fname = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "file".to_string());
                    let duplicate = !seen_names.insert(fname.clone());
                    let rp = join_remote_path(&base, &fname);
                    let check = file::check_file_exists(cid.clone(), rp.clone()).await;
                    let (exists, is_dir) = check
                        .data
                        .map(|d| (d.exists, d.is_dir))
                        .unwrap_or((false, false));
                    let action = if exists || duplicate {
                        ConflictAction::Skip
                    } else {
                        ConflictAction::Overwrite
                    };
                    items.push(BatchUploadPlanItem {
                        local_path: p,
                        source_remote_path: String::new(),
                        source_is_dir: false,
                        file_name: fname,
                        remote_path: rp,
                        conflict_exists: exists,
                        conflict_is_dir: is_dir,
                        duplicate_in_batch: duplicate,
                        action,
                    });
                }
                items
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(items) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    let has_conflicts = items.iter().any(|i| i.has_conflict());
                    let plan = BatchConflictModalState {
                        source: BatchConflictSource::LocalUpload,
                        connection_id,
                        target_dir,
                        items,
                    };
                    if has_conflicts {
                        app.batch_conflict = Some(plan);
                        cx.notify();
                    } else {
                        app.execute_batch_upload_plan(plan, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn execute_batch_upload_plan(
        &mut self,
        plan: BatchConflictModalState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total_all = plan.items.len();
        let to_upload: Vec<BatchUploadPlanItem> = plan
            .items
            .into_iter()
            .filter(|i| {
                !i.has_conflict() || (!i.is_locked_skip() && i.action == ConflictAction::Overwrite)
            })
            .collect();
        let skipped = total_all.saturating_sub(to_upload.len());
        if to_upload.is_empty() {
            Self::notify_info(
                Strings(self.lang).pick("已跳过全部冲突文件", "All conflicting files skipped"),
                window,
                cx,
            );
            return;
        }

        let title = Strings(self.lang).batch_upload().to_string();
        let mut t = TransferState::new(TransferKind::Upload, title, to_upload[0].file_name.clone());
        t.file_count = Some(to_upload.len());
        t.file_index = Some(0);
        let task_id = self.enqueue_transfer(t, cx);

        let (tx, rx_prog) = async_channel::unbounded::<UploadProgressPayload>();
        let cid = plan.connection_id.clone();
        let count = to_upload.len();

        let rx_done = spawn_tokio(async move {
            let mut uploaded = 0usize;
            let mut failed = 0usize;
            for (idx, item) in to_upload.into_iter().enumerate() {
                let _ = tx.try_send(UploadProgressPayload {
                    transferred: 0,
                    total: 0,
                    file_name: item.file_name.clone(),
                    file_index: Some(idx),
                    file_count: Some(count),
                    completed: false,
                    error: None,
                    uploaded_count: None,
                    failed_count: None,
                    upload_id: None,
                    cancelled: None,
                });
                let resp = file::upload_file(
                    Some(tx.clone()),
                    cid.clone(),
                    item.local_path.to_string_lossy().to_string(),
                    item.remote_path,
                    true,
                )
                .await;
                if resp.success {
                    uploaded += 1;
                } else {
                    failed += 1;
                }
            }
            (uploaded, failed, skipped, total_all)
        });

        self.spawn_transfer_progress_loop(task_id.clone(), rx_prog, window, cx);

        cx.spawn_in(window, async move |this, cx| {
            if let Ok((uploaded, failed, skipped, total)) = rx_done.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    let msg = match app.lang {
                        Lang::Zh => format!(
                            "批量上传完成：成功 {}，跳过 {}，失败 {}（共 {}）",
                            uploaded, skipped, failed, total
                        ),
                        Lang::En => format!(
                            "Batch upload done: {} uploaded, {} skipped, {} failed ({} total)",
                            uploaded, skipped, failed, total
                        ),
                    };
                    let err_opt = if failed > 0 { Some(msg.clone()) } else { None };
                    app.finish_transfer(&task_id, err_opt, false, cx);
                    if failed == 0 {
                        Self::notify_success(msg, window, cx);
                    } else {
                        Self::notify_warning(msg, window, cx);
                    }
                    app.refresh_active_tab(window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn trigger_upload_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((cid, target_dir)) = self
            .active_tab()
            .map(|t| (t.connection_id.clone(), t.current_path.clone()))
        else {
            return;
        };
        let rx_pick = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select folder to upload".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx_pick.await {
                if let Some(dir_path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        app.start_folder_upload(cid, target_dir, dir_path, window, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn start_folder_upload(
        &mut self,
        connection_id: String,
        target_dir: String,
        local_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir_name = local_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "folder".to_string());
        let title = Strings(self.lang).upload_folder().to_string();
        let task_id = self.enqueue_transfer(
            TransferState::new(TransferKind::Upload, title, dir_name),
            cx,
        );

        let (tx, rx_prog) = async_channel::unbounded::<UploadProgressPayload>();
        let local_str = local_dir.to_string_lossy().to_string();
        let rx_done = spawn_tokio(async move {
            file::upload_directory(Some(tx), connection_id, local_str, target_dir).await
        });

        self.spawn_transfer_progress_loop(task_id.clone(), rx_prog, window, cx);

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx_done.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(cnt) = resp.data {
                        app.finish_transfer(&task_id, None, false, cx);
                        Self::notify_success(
                            match app.lang {
                                Lang::Zh => format!("文件夹上传完成，共上传 {} 个文件", cnt),
                                Lang::En => format!("Folder uploaded ({} files)", cnt),
                            },
                            window,
                            cx,
                        );
                        app.refresh_active_tab(window, cx);
                    } else if let Some(err) = resp.error {
                        let is_cancel =
                            err.contains("已取消") || err.to_lowercase().contains("cancel");
                        app.finish_transfer(
                            &task_id,
                            if is_cancel { None } else { Some(err.clone()) },
                            is_cancel,
                            cx,
                        );
                        if is_cancel {
                            Self::notify_info(
                                Strings(app.lang)
                                    .pick("文件夹上传已取消", "Folder upload cancelled"),
                                window,
                                cx,
                            );
                        } else {
                            Self::notify_error(err, window, cx);
                        }
                        app.refresh_active_tab(window, cx);
                    } else {
                        app.finish_transfer(&task_id, None, false, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn handle_external_os_drop(
        &mut self,
        connection_id: String,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let target_dir = self
            .tabs
            .iter()
            .find(|t| t.connection_id == connection_id)
            .map(|t| t.current_path.clone())
            .unwrap_or_else(|| "/".to_string());

        let mut files = Vec::new();
        let mut dirs = Vec::new();
        for p in paths {
            if p.is_dir() {
                dirs.push(p);
            } else if p.is_file() {
                files.push(p);
            }
        }

        if let Some(dir) = dirs.into_iter().next() {
            self.start_folder_upload(connection_id.clone(), target_dir.clone(), dir, window, cx);
        } else if files.len() == 1 {
            self.upload_single_file_with_conflict_check(
                connection_id,
                target_dir,
                files.remove(0),
                window,
                cx,
            );
        } else if !files.is_empty() {
            self.prepare_batch_upload_plan(connection_id, target_dir, files, window, cx);
        }
    }

    pub fn enqueue_transfer(&mut self, task: TransferState, cx: &mut Context<Self>) -> String {
        let id = task.id.clone();
        self.transfers.insert(0, task);
        self.transfer_dock_open = true;
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
        id
    }

    pub fn finish_transfer(
        &mut self,
        task_id: &str,
        error: Option<String>,
        cancelled: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(t) = self.transfers.iter_mut().find(|t| t.id == task_id) {
            t.completed = true;
            t.cancelled = cancelled || t.cancelled;
            if let Some(err) = error {
                t.error = Some(err);
            } else if !t.cancelled && t.total > 0 {
                t.transferred = t.total;
            }
        }
        // 仅保留最近 20 条已完成记录，防止历史无限增长
        let mut finished_seen = 0usize;
        self.transfers.retain(|t| {
            if t.is_active() {
                true
            } else {
                finished_seen += 1;
                finished_seen <= 20
            }
        });
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
    }

    pub fn remove_transfer(&mut self, task_id: &str, cx: &mut Context<Self>) {
        self.transfers.retain(|t| t.id != task_id);
        if self.transfers.is_empty() {
            self.transfer_dock_open = false;
        }
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
    }

    pub fn clear_finished_transfers(&mut self, cx: &mut Context<Self>) {
        self.transfers.retain(|t| t.is_active());
        if self.transfers.is_empty() {
            self.transfer_dock_open = false;
        }
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
    }

    fn spawn_transfer_progress_loop(
        &self,
        task_id: String,
        rx_prog: async_channel::Receiver<UploadProgressPayload>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let mut last_tray_pct: Option<u8> = None;
            while let Ok(payload) = rx_prog.recv().await {
                let tid = task_id.clone();
                let _ = this.update_in(cx, |app, _window, cx| {
                    if let Some(t) = app.transfers.iter_mut().find(|t| t.id == tid) {
                        t.update_progress(payload.transferred, payload.total);
                        if !payload.file_name.is_empty() {
                            t.file_name = payload.file_name;
                        }
                        if payload.file_index.is_some() {
                            t.file_index = payload.file_index;
                        }
                        if payload.file_count.is_some() {
                            t.file_count = payload.file_count;
                        }
                        if payload.upload_id.is_some() {
                            t.upload_id = payload.upload_id;
                        }
                        if payload.error.is_some() {
                            t.error = payload.error;
                        }
                        if payload.uploaded_count.is_some() {
                            t.uploaded_count = payload.uploaded_count;
                        }
                        if payload.failed_count.is_some() {
                            t.failed_count = payload.failed_count;
                        }
                        if payload.cancelled == Some(true) {
                            t.cancelled = true;
                        }
                        let pct = t.percent().round() as u8;
                        if last_tray_pct.map(|p| pct.abs_diff(p) >= 5).unwrap_or(true) {
                            last_tray_pct = Some(pct);
                            app.sync_menu_bar_snapshot(cx);
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn cancel_transfer_by_id(
        &mut self,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(upload_id) = self
            .transfers
            .iter()
            .find(|t| t.id == task_id && t.is_active())
            .and_then(|t| t.upload_id.clone())
        else {
            return;
        };
        let rx = spawn_tokio(async move { file::cancel_upload(upload_id).await });
        cx.spawn_in(window, async move |this, cx| {
            let _ = rx.recv().await;
            let _ = this.update_in(cx, |app, window, cx| {
                Self::notify_info(
                    Strings(app.lang).pick("正在取消传输...", "Cancelling transfer..."),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    pub fn cancel_active_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(task_id) = self
            .transfers
            .iter()
            .find(|t| t.is_active() && t.upload_id.is_some())
            .map(|t| t.id.clone())
        {
            self.cancel_transfer_by_id(&task_id, window, cx);
        }
    }

    // ==================== Downloads & CLI/curl Commands ====================

    pub fn trigger_download_file(
        &mut self,
        connection_id: String,
        remote_path: String,
        file_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let rx_save = cx.prompt_for_new_path(&default_dir, Some(&file_name));

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(save_path))) = rx_save.await {
                let save_str = save_path.to_string_lossy().to_string();
                let (tx, rx_prog) = async_channel::unbounded::<UploadProgressPayload>();
                let mut task_id_opt: Option<String> = None;
                let _ = this.update_in(cx, |app, window, cx| {
                    let title = Strings(app.lang).download().to_string();
                    let task = TransferState::new(TransferKind::Download, title, file_name.clone())
                        .with_local_path(save_path.clone());
                    let tid = app.enqueue_transfer(task, cx);
                    app.spawn_transfer_progress_loop(tid.clone(), rx_prog, window, cx);
                    task_id_opt = Some(tid);
                });
                let Some(task_id) = task_id_opt else {
                    return;
                };
                let rx_dl = spawn_tokio(async move {
                    file::download_file_with_progress(
                        connection_id,
                        remote_path,
                        save_str,
                        Some(tx),
                    )
                    .await
                });
                if let Ok(resp) = rx_dl.recv().await {
                    let _ = this.update_in(cx, |app, window, cx| {
                        if resp.success {
                            app.finish_transfer(&task_id, None, false, cx);
                            Self::notify_success(
                                match app.lang {
                                    Lang::Zh => format!("下载完成: {}", file_name),
                                    Lang::En => format!("Downloaded: {}", file_name),
                                },
                                window,
                                cx,
                            );
                        } else if let Some(err) = resp.error {
                            let is_cancel =
                                err.contains("已取消") || err.to_lowercase().contains("cancel");
                            app.finish_transfer(
                                &task_id,
                                if is_cancel { None } else { Some(err.clone()) },
                                is_cancel,
                                cx,
                            );
                            if is_cancel {
                                Self::notify_info(
                                    Strings(app.lang).pick("下载已取消", "Download cancelled"),
                                    window,
                                    cx,
                                );
                            } else {
                                Self::notify_error(err, window, cx);
                            }
                        } else {
                            app.finish_transfer(&task_id, None, false, cx);
                        }
                    });
                }
            }
        })
        .detach();
    }

    fn trigger_batch_download_zip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((cid, paths)) = self.active_tab().map(|t| {
            (
                t.connection_id.clone(),
                t.selected_paths.iter().cloned().collect::<Vec<_>>(),
            )
        }) else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let default_dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let zip_name = format!(
            "mpfm-batch-{}.zip",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let rx_save = cx.prompt_for_new_path(&default_dir, Some(&zip_name));

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(save_path))) = rx_save.await {
                let mut task_id_opt: Option<String> = None;
                let _ = this.update_in(cx, |app, _window, cx| {
                    let task = TransferState::new(
                        TransferKind::Download,
                        Strings(app.lang).batch_download(),
                        zip_name.clone(),
                    )
                    .with_local_path(save_path.clone());
                    task_id_opt = Some(app.enqueue_transfer(task, cx));
                });
                let Some(task_id) = task_id_opt else {
                    return;
                };
                let save_str = save_path.to_string_lossy().to_string();
                let rx_dl =
                    spawn_tokio(
                        async move { file::batch_download_files(cid, paths, save_str).await },
                    );
                if let Ok(resp) = rx_dl.recv().await {
                    let _ = this.update_in(cx, |app, window, cx| {
                        if resp.success {
                            if let Some(summary) = resp.data {
                                if summary.is_full_success() {
                                    app.finish_transfer(&task_id, None, false, cx);
                                    let msg = if app.lang == Lang::Zh {
                                        format!("批量 ZIP 下载完成（共 {} 个文件）", summary.succeeded)
                                    } else {
                                        format!(
                                            "Batch ZIP downloaded ({} files)",
                                            summary.succeeded
                                        )
                                    };
                                    Self::notify_success(msg, window, cx);
                                } else {
                                    let preview = summary
                                        .failed_paths
                                        .iter()
                                        .take(3)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join("、");
                                    let suffix = if summary.failed_paths.len() > 3 {
                                        if app.lang == Lang::Zh {
                                            " 等"
                                        } else {
                                            " ..."
                                        }
                                    } else {
                                        ""
                                    };
                                    let msg = if app.lang == Lang::Zh {
                                        format!(
                                            "批量 ZIP 部分完成：成功 {}，失败 {}（{}{suffix}）",
                                            summary.succeeded, summary.failed, preview
                                        )
                                    } else {
                                        format!(
                                            "Batch ZIP partial: {} succeeded, {} failed ({}{suffix})",
                                            summary.succeeded, summary.failed, preview
                                        )
                                    };
                                    app.finish_transfer(&task_id, Some(msg.clone()), false, cx);
                                    Self::notify_warning(msg, window, cx);
                                }
                            } else {
                                app.finish_transfer(&task_id, None, false, cx);
                                Self::notify_success(
                                    Strings(app.lang)
                                        .pick("批量 ZIP 下载完成", "Batch ZIP downloaded"),
                                    window,
                                    cx,
                                );
                            }
                        } else if let Some(err) = resp.error {
                            app.finish_transfer(&task_id, Some(err.clone()), false, cx);
                            Self::notify_error(err, window, cx);
                        } else {
                            app.finish_transfer(&task_id, None, false, cx);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn copy_cli_download_command(
        &mut self,
        connection_id: String,
        remote_path: String,
        shell: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = spawn_tokio(async move {
            file::build_download_command(connection_id, remote_path, shell.to_string()).await
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(cmd) = resp.data {
                        cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                        Self::notify_success(
                            Strings(app.lang).pick("下载命令已复制到剪贴板", "Command copied"),
                            window,
                            cx,
                        );
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn copy_curl_download_command(
        &mut self,
        connection_id: String,
        remote_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = spawn_tokio(async move {
            file::build_download_curl_command(connection_id, remote_path).await
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(cmd) = resp.data {
                        cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                        Self::notify_success(
                            Strings(app.lang)
                                .pick("curl 命令已复制到剪贴板", "curl command copied"),
                            window,
                            cx,
                        );
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    // ==================== Cross-Connection Drag & Drop Copy ====================

    pub fn handle_cross_connection_drop(
        &mut self,
        payload: DragRemoteFilePayload,
        target_connection_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if payload.source_connection_id == target_connection_id || payload.items.is_empty() {
            return;
        }
        let target_base = self
            .tabs
            .iter()
            .find(|t| t.connection_id == target_connection_id)
            .map(|t| t.current_path.clone())
            .or_else(|| self.last_paths.get(&target_connection_id).cloned())
            .unwrap_or_else(|| "/".to_string());

        let source_connection_id = payload.source_connection_id;
        let items: Vec<DragRemoteFileItem> = (*payload.items).clone();

        if items.len() == 1 {
            let item = items.into_iter().next().unwrap();
            let clean_name = item.file_name.trim_end_matches('/').to_string();
            let target_check_path = join_remote_path(&target_base, &clean_name);
            let rx_check = spawn_tokio({
                let tid = target_connection_id.clone();
                let tp = target_check_path.clone();
                async move { file::check_file_exists(tid, tp).await }
            });

            cx.spawn_in(window, async move |this, cx| {
                let exists_info = rx_check.recv().await.ok().and_then(|r| r.data);
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(info) = exists_info {
                        if info.exists && info.is_dir && !item.is_dir {
                            Self::notify_error(
                                Strings(app.lang).pick(
                                    "目标连接已存在同名文件夹，无法覆盖",
                                    "Target folder with same name exists",
                                ),
                                window,
                                cx,
                            );
                            return;
                        }
                        if info.exists && !info.is_dir && item.is_dir {
                            Self::notify_error(
                                Strings(app.lang).pick(
                                    "目标连接已存在同名文件，无法用文件夹覆盖",
                                    "Target file with same name exists; cannot overwrite with folder",
                                ),
                                window,
                                cx,
                            );
                            return;
                        }
                        if info.exists {
                            let lang = app.lang;
                            let entity = cx.entity().clone();
                            let fname = clean_name.clone();
                            window.open_alert_dialog(cx, move |alert, _, _| {
                                let st = Strings(lang);
                                let ent = entity.clone();
                                let src_cid = source_connection_id.clone();
                                let it = item.clone();
                                let tid = target_connection_id.clone();
                                let tb = target_base.clone();
                                alert
                                    .confirm()
                                    .title(st.pick(
                                        "跨连接复制冲突",
                                        "Cross-Connection Copy Conflict",
                                    ))
                                    .description(match lang {
                                        Lang::Zh => {
                                            format!("目标位置已存在 \"{}\"，是否覆盖？", fname)
                                        }
                                        Lang::En => format!(
                                            "\"{}\" already exists at destination. Overwrite?",
                                            fname
                                        ),
                                    })
                                    .ok_text(st.pick("覆盖复制", "Overwrite"))
                                    .ok_variant(ButtonVariant::Danger)
                                    .cancel_text(st.cancel())
                                    .on_ok(move |_, window, cx| {
                                        ent.update(cx, |app, cx| {
                                            app.execute_cross_connection_copy(
                                                src_cid.clone(),
                                                vec![it.clone()],
                                                tid.clone(),
                                                tb.clone(),
                                                true,
                                                0,
                                                window,
                                                cx,
                                            );
                                        });
                                        true
                                    })
                            });
                            return;
                        }
                    }
                    app.execute_cross_connection_copy(
                        source_connection_id,
                        vec![item],
                        target_connection_id,
                        target_base,
                        false,
                        0,
                        window,
                        cx,
                    );
                });
            })
            .detach();
            return;
        }

        // 多项跨连接拖拽：复用单 Operator 批量检查冲突，无冲突直接复制，有冲突弹出批量冲突处理框
        let rx_plan = spawn_tokio({
            let tid = target_connection_id.clone();
            let base = target_base.clone();
            async move {
                let mut seen_names = HashSet::new();
                let mut prepared = Vec::with_capacity(items.len());
                let mut check_paths = Vec::with_capacity(items.len());
                for item in items {
                    let clean_name = item.file_name.trim_end_matches('/').to_string();
                    let duplicate = !seen_names.insert(clean_name.clone());
                    let remote_path = join_remote_path(&base, &clean_name);
                    check_paths.push(remote_path.clone());
                    prepared.push((item, clean_name, remote_path, duplicate));
                }

                let exists_list = file::check_files_exist(tid, check_paths)
                    .await
                    .data
                    .unwrap_or_default();

                prepared
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (item, clean_name, remote_path, duplicate))| {
                        let (exists, is_dir) = exists_list
                            .get(idx)
                            .map(|info| (info.exists, info.is_dir))
                            .unwrap_or((false, false));
                        let action = if exists || duplicate {
                            ConflictAction::Skip
                        } else {
                            ConflictAction::Overwrite
                        };
                        BatchUploadPlanItem {
                            local_path: PathBuf::new(),
                            source_remote_path: item.source_path,
                            source_is_dir: item.is_dir,
                            file_name: clean_name,
                            remote_path,
                            conflict_exists: exists,
                            conflict_is_dir: is_dir,
                            duplicate_in_batch: duplicate,
                            action,
                        }
                    })
                    .collect::<Vec<_>>()
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(plan_items) = rx_plan.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    let has_conflicts = plan_items.iter().any(|i| i.has_conflict());
                    let plan = BatchConflictModalState {
                        source: BatchConflictSource::CrossConnectionCopy {
                            source_connection_id,
                        },
                        connection_id: target_connection_id,
                        target_dir: target_base,
                        items: plan_items,
                    };
                    if has_conflicts {
                        app.batch_conflict = Some(plan);
                        cx.notify();
                    } else {
                        app.execute_cross_connection_copy_plan(plan, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn execute_cross_connection_copy_plan(
        &mut self,
        plan: BatchConflictModalState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let BatchConflictSource::CrossConnectionCopy {
            source_connection_id,
        } = plan.source
        else {
            return;
        };
        let total_all = plan.items.len();
        let to_copy: Vec<BatchUploadPlanItem> = plan
            .items
            .into_iter()
            .filter(|i| {
                !i.has_conflict() || (!i.is_locked_skip() && i.action == ConflictAction::Overwrite)
            })
            .collect();
        let skipped = total_all.saturating_sub(to_copy.len());
        if to_copy.is_empty() {
            Self::notify_info(
                Strings(self.lang).pick("已跳过全部冲突项", "All conflicting items skipped"),
                window,
                cx,
            );
            return;
        }
        let overwrite = to_copy
            .iter()
            .any(|i| i.conflict_exists && i.action == ConflictAction::Overwrite);
        let items: Vec<DragRemoteFileItem> = to_copy
            .into_iter()
            .map(|i| DragRemoteFileItem {
                source_path: i.source_remote_path,
                file_name: i.file_name,
                is_dir: i.source_is_dir,
            })
            .collect();

        self.execute_cross_connection_copy(
            source_connection_id,
            items,
            plan.connection_id,
            plan.target_dir,
            overwrite,
            skipped,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_cross_connection_copy(
        &mut self,
        source_connection_id: String,
        items: Vec<DragRemoteFileItem>,
        target_connection_id: String,
        target_base: String,
        overwrite: bool,
        skipped_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        self.select_or_open_connection(&target_connection_id, window, cx);
        let mut transfer = TransferState::new(
            TransferKind::Copy,
            Strings(self.lang).copy_to_connection(),
            items[0].file_name.trim_end_matches('/').to_string(),
        );
        if items.len() > 1 {
            transfer.file_count = Some(items.len());
            transfer.file_index = Some(0);
        }
        let task_id = self.enqueue_transfer(transfer, cx);

        let (tx, rx_prog) = async_channel::unbounded::<UploadProgressPayload>();
        let tid = target_connection_id.clone();
        let source_paths: Vec<String> = items.into_iter().map(|i| i.source_path).collect();
        let rx_done = spawn_tokio(async move {
            file::copy_files_between_connections(
                Some(tx),
                source_connection_id,
                source_paths,
                tid,
                target_base,
                Some(overwrite),
            )
            .await
        });

        self.spawn_transfer_progress_loop(task_id.clone(), rx_prog, window, cx);

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx_done.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    let mut should_refresh_target = false;
                    if let Some(summary) = resp.data {
                        let msg = if skipped_count > 0 {
                            match app.lang {
                                Lang::Zh => format!(
                                    "跨连接复制完成：成功 {}，失败 {}，已跳过 {} 项冲突",
                                    summary.copied, summary.failed, skipped_count
                                ),
                                Lang::En => format!(
                                    "Cross-connection copy done: {} copied, {} failed, {} conflict(s) skipped",
                                    summary.copied, summary.failed, skipped_count
                                ),
                            }
                        } else {
                            match app.lang {
                                Lang::Zh => format!(
                                    "跨连接复制完成：成功 {}，失败 {}（共 {}）",
                                    summary.copied, summary.failed, summary.total
                                ),
                                Lang::En => format!(
                                    "Cross-connection copy done: {} copied, {} failed ({} total)",
                                    summary.copied, summary.failed, summary.total
                                ),
                            }
                        };
                        let err_opt = if summary.failed > 0 {
                            Some(msg.clone())
                        } else {
                            None
                        };
                        app.finish_transfer(&task_id, err_opt, false, cx);
                        if summary.failed == 0 {
                            Self::notify_success(msg, window, cx);
                        } else {
                            Self::notify_warning(msg, window, cx);
                        }
                        should_refresh_target = true;
                    } else if let Some(err) = resp.error {
                        let is_cancel =
                            err.contains("已取消") || err.to_lowercase().contains("cancel");
                        app.finish_transfer(
                            &task_id,
                            if is_cancel { None } else { Some(err.clone()) },
                            is_cancel,
                            cx,
                        );
                        if is_cancel {
                            Self::notify_info(
                                Strings(app.lang).pick("复制已取消", "Copy cancelled"),
                                window,
                                cx,
                            );
                            should_refresh_target = true;
                        } else {
                            Self::notify_error(err, window, cx);
                        }
                    } else {
                        app.finish_transfer(&task_id, None, false, cx);
                    }
                    if should_refresh_target {
                        if let Some(tab) = app
                            .tabs
                            .iter()
                            .find(|t| t.connection_id == target_connection_id)
                            .cloned()
                        {
                            app.load_tab_files(
                                target_connection_id,
                                tab.current_path,
                                tab.page,
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // ==================== External Editor Sessions ====================

    pub fn refresh_edit_sessions_async(
        &mut self,
        _connection_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = spawn_tokio(async { editor::list_edit_sessions(None).await });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                if resp.success {
                    let sessions = resp.data.unwrap_or_default();
                    let _ = this.update_in(cx, |app, _window, cx| {
                        app.all_active_sessions = sessions;
                        app.sync_tab_sessions();
                        app.sync_menu_bar_snapshot(cx);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub fn start_edit_session_flow(
        &mut self,
        connection_id: String,
        remote_path: String,
        explicit_editor_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor_id) = explicit_editor_id.or_else(|| self.default_editor_id()) else {
            Self::notify_warning(
                Strings(self.lang).pick(
                    "未检测到可用的本地编辑器，请在设置中添加",
                    "No local editor configured. Please add one in Settings.",
                ),
                window,
                cx,
            );
            return;
        };

        let cid = connection_id.clone();
        let rx =
            spawn_tokio(
                async move { editor::start_edit_session(cid, remote_path, editor_id).await },
            );

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(session) = resp.data {
                        Self::notify_info(
                            match app.lang {
                                Lang::Zh => format!(
                                    "已使用 {} 打开 {}，编辑保存后请点击「完成编辑」上传",
                                    session.editor_name, session.file_name
                                ),
                                Lang::En => format!(
                                    "Opened {} in {}. Click Finish Edit when done.",
                                    session.file_name, session.editor_name
                                ),
                            },
                            window,
                            cx,
                        );
                        app.refresh_edit_sessions_async(Some(connection_id), window, cx);
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn finish_edit_session_by_id(
        &mut self,
        session_id: String,
        mode: String,
        save_as_path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = spawn_tokio(async move {
            editor::finish_edit_session(session_id, Some(mode), save_as_path).await
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(result) = resp.data {
                        match result.status {
                            EditSessionStatus::Completed => {
                                let msg = if result.uploaded {
                                    Strings(app.lang)
                                        .pick("编辑已完成并上传至远端", "Edit saved and uploaded")
                                } else {
                                    Strings(app.lang).pick(
                                        "文件内容未变更，已结束编辑会话",
                                        "No changes detected; session closed",
                                    )
                                };
                                Self::notify_success(msg, window, cx);
                                app.refresh_edit_sessions_async(None, window, cx);
                                app.refresh_active_tab(window, cx);
                            }
                            EditSessionStatus::Conflict => {
                                let default_save_as = suggest_save_as_path(&result.remote_path);
                                app.edit_conflict_save_as_input.update(cx, |s, cx| {
                                    s.set_value(default_save_as.clone(), window, cx);
                                });
                                app.edit_conflict = Some(EditConflictModalState {
                                    session: result,
                                    default_save_as,
                                });
                                app.refresh_edit_sessions_async(None, window, cx);
                                cx.notify();
                            }
                            EditSessionStatus::UploadFailed => {
                                let err = result.error.unwrap_or_else(|| "上传失败".to_string());
                                Self::notify_error(err, window, cx);
                                app.refresh_edit_sessions_async(None, window, cx);
                            }
                            _ => {
                                app.refresh_edit_sessions_async(None, window, cx);
                            }
                        }
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn reopen_edit_session_by_id(
        &mut self,
        session_id: String,
        editor_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx =
            spawn_tokio(async move { editor::reopen_edit_session(session_id, editor_id).await });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(res) = resp.data {
                        Self::notify_info(
                            match app.lang {
                                Lang::Zh => {
                                    format!("已重新在 {} 中打开 {}", res.editor_name, res.file_name)
                                }
                                Lang::En => {
                                    format!("Reopened {} in {}", res.file_name, res.editor_name)
                                }
                            },
                            window,
                            cx,
                        );
                        app.refresh_edit_sessions_async(None, window, cx);
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn confirm_abandon_edit_session(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang;
        let entity = cx.entity().clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let st = Strings(lang);
            let ent = entity.clone();
            let sid = session_id.clone();
            alert
                .confirm()
                .title(st.abandon_edit())
                .description(st.pick(
                    "放弃编辑将丢弃本地临时修改副本，远端文件不受影响，确定继续？",
                    "Abandoning will discard local temporary edits. Remote file remains untouched.",
                ))
                .ok_text(st.abandon_edit())
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(st.cancel())
                .on_ok(move |_, window, cx| {
                    let rx = spawn_tokio({
                        let sid = sid.clone();
                        async move { editor::abandon_edit_session(sid).await }
                    });
                    let ent = ent.clone();
                    window
                        .spawn(cx, async move |cx| {
                            if let Ok(resp) = rx.recv().await {
                                let _ = cx.update(|window, cx| {
                                    ent.update(cx, |app, cx| {
                                        if resp.success {
                                            Self::notify_info(
                                                Strings(app.lang).pick(
                                                    "已放弃编辑会话",
                                                    "Edit session abandoned",
                                                ),
                                                window,
                                                cx,
                                            );
                                            app.refresh_edit_sessions_async(None, window, cx);
                                        } else if let Some(err) = resp.error {
                                            Self::notify_error(err, window, cx);
                                        }
                                    });
                                });
                            }
                        })
                        .detach();
                    true
                })
        });
    }
}

fn suggest_save_as_path(remote_path: &str) -> String {
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    if let Some((stem, ext)) = remote_path.rsplit_once('.') {
        if !ext.contains('/') {
            return format!("{}.edit-{}.{}", stem, ts, ext);
        }
    }
    format!("{}.edit-{}", remote_path, ts)
}

fn file_icon_and_color(
    file_name: &str,
    theme: &gpui_kit::component::Theme,
) -> (&'static str, Hsla) {
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tiff" | "tif" => {
            ("image", theme.magenta)
        }
        "xlsx" | "xls" | "xlsm" | "xlsb" | "csv" | "tsv" => ("file-spreadsheet", theme.success),
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "cpp" | "h" | "json"
        | "yaml" | "yml" | "toml" | "html" | "css" | "sql" | "sh" => ("file-code", theme.primary),
        "zip" | "tar" | "gz" | "7z" | "rar" => ("archive", theme.warning),
        "txt" | "md" | "log" | "pdf" | "docx" | "doc" => ("file-text", theme.info),
        _ => ("file", theme.muted_foreground),
    }
}
