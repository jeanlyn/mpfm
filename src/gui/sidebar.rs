use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::connection;
use crate::commands::types::ConnectionInfo;

use super::app_view::MpfmApp;
use super::i18n::{Lang, Strings};
use super::models::*;
use super::{lucide, spawn_tokio};

#[derive(Clone)]
struct ConnectionDragPreview {
    name: String,
}

impl Render for ConnectionDragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.primary)
            .shadow_md()
            .text_xs()
            .text_color(theme.foreground)
            .child(self.name.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConnectionModalMode {
    Add,
    Edit,
    Copy,
}

impl MpfmApp {
    pub fn render_sidebar(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = Strings(self.lang);

        if self.settings.sidebar_collapsed {
            return div()
                .w(px(48.0))
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .py_2()
                .gap_2()
                .bg(theme.sidebar)
                .border_r_1()
                .border_color(theme.sidebar_border)
                .child(
                    Button::new("sidebar-collapsed-add")
                        .primary()
                        .xsmall()
                        .icon(lucide("plus"))
                        .tooltip(s.add_connection())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_add_connection_dialog(None, window, cx);
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .children(self.connections.iter().enumerate().map(|(i, conn)| {
                            let conn_id = conn.id.clone();
                            let active = self.active_tab_id.as_deref() == Some(conn.id.as_str());
                            let (icon_name, color) =
                                protocol_icon_and_color(&conn.protocol_type, &theme);
                            Button::new(("collapsed-conn", i))
                                .with_variant(if active {
                                    ButtonVariant::Secondary
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .xsmall()
                                .icon(lucide(icon_name).text_color(color))
                                .tooltip(conn.name.clone())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_or_open_connection(&conn_id, window, cx);
                                }))
                        })),
                )
                .child(
                    Button::new("sidebar-collapsed-settings")
                        .ghost()
                        .xsmall()
                        .icon(lucide("settings"))
                        .tooltip(s.settings())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings_dialog(window, cx);
                        })),
                )
                .into_any_element();
        }

        let filter_query = self
            .sidebar_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();

        let conn_map: HashMap<&str, &ConnectionInfo> = self
            .connections
            .iter()
            .filter(|c| {
                filter_query.is_empty()
                    || c.name.to_lowercase().contains(&filter_query)
                    || c.protocol_type.to_lowercase().contains(&filter_query)
                    || c.config
                        .get("bucket")
                        .map(|b| b.to_lowercase().contains(&filter_query))
                        .unwrap_or(false)
                    || c.config
                        .get("host")
                        .map(|h| h.to_lowercase().contains(&filter_query))
                        .unwrap_or(false)
            })
            .map(|c| (c.id.as_str(), c))
            .collect();

        let groups_snapshot = self.groups.clone();

        div()
            .w(px(272.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border.opacity(0.65))
            .child(
                // Codex / Linear 风格侧边栏头部：标题 + 新建与工具按钮 + 实时过滤框
                div()
                    .px_3()
                    .pt_3()
                    .pb_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(s.connections()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .child(
                                        Button::new("sidebar-add-conn")
                                            .ghost()
                                            .xsmall()
                                            .icon(lucide("plus"))
                                            .tooltip(s.add_connection())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_add_connection_dialog(None, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("sidebar-reload")
                                            .ghost()
                                            .xsmall()
                                            .icon(lucide("refresh-cw"))
                                            .tooltip(s.reload_connections())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.reload_connections_async(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("sidebar-import")
                                            .ghost()
                                            .xsmall()
                                            .icon(lucide("upload"))
                                            .tooltip(s.import_connections())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_import_connections_dialog(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("sidebar-export")
                                            .ghost()
                                            .xsmall()
                                            .icon(lucide("download"))
                                            .tooltip(s.export_all_connections())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.confirm_and_export_all_connections(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        Input::new(&self.sidebar_filter_input)
                            .small()
                            .cleanable(true)
                            .prefix(lucide("search").xsmall().text_color(theme.muted_foreground)),
                    ),
            )
            .child(
                // 分组与连接列表（非挤压滚动容器）
                div()
                    .id("sidebar-groups-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .px_2()
                            .pb_3()
                            .gap_3()
                            .children(groups_snapshot.into_iter().enumerate().map(
                                |(g_idx, group)| {
                                    let is_default = group.id == "default";
                                    let group_id = group.id.clone();
                                    let group_id_drop = group.id.clone();
                                    let group_name = if is_default {
                                        s.default_group_name().to_string()
                                    } else {
                                        group.name.clone()
                                    };

                                    let mut group_conns: Vec<ConnectionInfo> = group
                                        .connection_ids
                                        .iter()
                                        .filter_map(|id| {
                                            conn_map.get(id.as_str()).map(|c| (*c).clone())
                                        })
                                        .collect();
                                    group_conns.sort_by_key(|a| a.name.to_lowercase());
                                    let count = group_conns.len();
                                    let expanded = group.expanded || !filter_query.is_empty();

                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_shrink_0()
                                        .gap(px(2.0))
                                        .child(
                                            // 分组头部（支持拖拽连接放入）
                                            div()
                                                .id(("group-header", g_idx))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .px_2()
                                                .py(px(4.0))
                                                .rounded_md()
                                                .cursor_pointer()
                                                .hover(|st| st.bg(theme.list_hover.opacity(0.6)))
                                                .drag_over::<DragConnectionPayload>(
                                                    move |st, _, _, cx| {
                                                        st.bg(cx.theme().primary.opacity(0.16))
                                                            .border_1()
                                                            .border_color(cx.theme().primary)
                                                    },
                                                )
                                                .on_drop::<DragConnectionPayload>(cx.listener(
                                                    move |this,
                                                          payload: &DragConnectionPayload,
                                                          window,
                                                          cx| {
                                                        this.move_connection_to_group(
                                                            &payload.connection_id,
                                                            &group_id_drop,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                ))
                                                .on_click(cx.listener({
                                                    let gid = group_id.clone();
                                                    move |this, _, _, cx| {
                                                        this.toggle_group_expanded(&gid, cx);
                                                    }
                                                }))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(5.0))
                                                        .min_w_0()
                                                        .child(
                                                            lucide(if expanded {
                                                                "chevron-down"
                                                            } else {
                                                                "chevron-right"
                                                            })
                                                            .xsmall()
                                                            .text_color(theme.muted_foreground),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.0))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(theme.muted_foreground)
                                                                .truncate()
                                                                .child(group_name),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(10.0))
                                                                .text_color(
                                                                    theme.muted_foreground
                                                                        .opacity(0.75),
                                                                )
                                                                .child(count.to_string()),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(2.0))
                                                        .child(
                                                            Button::new(("group-add-conn", g_idx))
                                                                .ghost()
                                                                .xsmall()
                                                                .icon(lucide("plus"))
                                                                .tooltip(s.add_connection())
                                                                .on_click(cx.listener({
                                                                    let gid = group_id.clone();
                                                                    move |this, _, window, cx| {
                                                                        this.open_add_connection_dialog(
                                                                            Some(gid.clone()),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    }
                                                                })),
                                                        )
                                                        .when(!is_default, |el| {
                                                            let gid_edit = group_id.clone();
                                                            let gid_del = group_id.clone();
                                                            el.child(
                                                                Button::new(("group-edit", g_idx))
                                                                    .ghost()
                                                                    .xsmall()
                                                                    .icon(lucide("pencil"))
                                                                    .tooltip(s.edit_group())
                                                                    .on_click(cx.listener(
                                                                        move |this, _, window, cx| {
                                                                            this.open_group_dialog(
                                                                                Some(gid_edit.clone()),
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                            .child(
                                                                Button::new(("group-del", g_idx))
                                                                    .ghost()
                                                                    .xsmall()
                                                                    .icon(lucide("trash"))
                                                                    .tooltip(s.delete_group())
                                                                    .on_click(cx.listener(
                                                                        move |this, _, window, cx| {
                                                                            this.confirm_delete_group(
                                                                                gid_del.clone(),
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        }),
                                                ),
                                        )
                                        .when(expanded, |el| {
                                            el.child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .children(group_conns.into_iter().enumerate().map(
                                                        |(c_idx, conn)| {
                                                            self.render_connection_row(
                                                                g_idx * 1000 + c_idx,
                                                                conn,
                                                                cx,
                                                            )
                                                        },
                                                    )),
                                            )
                                        })
                                },
                            ))
                            .child(
                                div().pt_1().child(
                                    Button::new("sidebar-new-group")
                                        .ghost()
                                        .small()
                                        .w_full()
                                        .icon(lucide("folder-plus"))
                                        .label(s.add_group())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_group_dialog(None, window, cx);
                                        })),
                                ),
                            ),
                    ),
            )
            .child(
                // 底部快捷设置入口
                div()
                    .px_2()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.sidebar_border.opacity(0.65))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        Button::new("sidebar-footer-settings")
                            .ghost()
                            .small()
                            .icon(lucide("settings"))
                            .label(s.settings())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings_dialog(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("sidebar-footer-version")
                                    .ghost()
                                    .xsmall()
                                    .label(format!("v{}", crate::VERSION))
                                    .tooltip(s.pick("检查软件更新", "Check for Updates"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.check_for_updates_manual(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("sidebar-footer-diag")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide("info"))
                                    .tooltip(s.diagnostics())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.export_diagnostics_flow(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_connection_row(
        &self,
        row_key: usize,
        conn: ConnectionInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);
        let active = self.active_tab_id.as_deref() == Some(conn.id.as_str());
        let is_s3 = conn.protocol_type == "s3";
        let is_fs = conn.protocol_type == "fs";
        let active_mount = self.active_mount_for(&conn.id).cloned();
        let is_mounted = active_mount.is_some();
        let current_bucket = conn.config.get("bucket").cloned().unwrap_or_default();
        let (icon_name, icon_color) = protocol_icon_and_color(&conn.protocol_type, theme);
        let bucket_cache = self.s3_buckets.get(&conn.id).cloned();

        let conn_id_click = conn.id.clone();
        let conn_id_drop = conn.id.clone();
        let conn_id_edit = conn.id.clone();
        let conn_id_copy = conn.id.clone();
        let conn_id_share = conn.id.clone();
        let conn_id_del = conn.id.clone();
        let conn_id_bucket = conn.id.clone();
        let conn_id_mount = conn.id.clone();
        let conn_id_mount_opt = conn.id.clone();
        let conn_id_unmount = conn.id.clone();
        let conn_id_reveal = conn.id.clone();
        let conn_id_copy_mp = conn.id.clone();
        let entity = cx.entity().clone();

        let drag_payload = DragConnectionPayload {
            connection_id: conn.id.clone(),
            connection_name: conn.name.clone(),
        };

        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(2.0))
            .child(
                div()
                    .id(("conn-row", row_key))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py(px(7.0))
                    .rounded_lg()
                    .border_1()
                    .border_color(if active {
                        theme.border.opacity(0.75)
                    } else {
                        theme.transparent
                    })
                    .cursor_pointer()
                    .bg(if active {
                        theme.background
                    } else {
                        theme.transparent
                    })
                    .hover(|st| {
                        st.bg(if active {
                            theme.background
                        } else {
                            theme.list_hover.opacity(0.75)
                        })
                    })
                    .on_drag(drag_payload, |payload, _pos, _window, cx| {
                        cx.new(|_| ConnectionDragPreview {
                            name: payload.connection_name.clone(),
                        })
                    })
                    .drag_over::<DragRemoteFilePayload>(|st, _, _, cx| {
                        st.bg(cx.theme().primary.opacity(0.2))
                            .border_1()
                            .border_color(cx.theme().primary)
                    })
                    .on_drop::<DragRemoteFilePayload>(cx.listener(
                        move |this, payload: &DragRemoteFilePayload, window, cx| {
                            this.handle_cross_connection_drop(
                                payload.clone(),
                                conn_id_drop.clone(),
                                window,
                                cx,
                            );
                        },
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_or_open_connection(&conn_id_click, window, cx);
                    }))
                    .context_menu({
                        let ent = entity.clone();
                        let id_edit = conn_id_edit.clone();
                        let id_copy = conn_id_copy.clone();
                        let id_share = conn_id_share.clone();
                        let id_del = conn_id_del.clone();
                        let id_mount = conn_id_mount.clone();
                        let id_mount_opt = conn_id_mount_opt.clone();
                        let id_unmount = conn_id_unmount.clone();
                        let id_reveal = conn_id_reveal.clone();
                        let id_copy_mp = conn_id_copy_mp.clone();
                        let lang = self.lang;
                        move |menu, _window, _cx| {
                            let st = Strings(lang);
                            let menu = if is_fs {
                                menu
                            } else if is_mounted {
                                menu.item(
                                    PopupMenuItem::new(st.pick(
                                        "在 Finder / 文件管理器中打开",
                                        "Reveal in File Manager",
                                    ))
                                    .icon(lucide("folder-open"))
                                    .on_click({
                                        let ent = ent.clone();
                                        let id = id_reveal.clone();
                                        move |_, window, cx| {
                                            ent.update(cx, |app, cx| {
                                                app.reveal_mount_by_connection(&id, window, cx);
                                            });
                                        }
                                    }),
                                )
                                .item(
                                    PopupMenuItem::new(
                                        st.pick("复制本地挂载路径", "Copy Mount Path"),
                                    )
                                    .icon(lucide("copy"))
                                    .on_click({
                                        let ent = ent.clone();
                                        let id = id_copy_mp.clone();
                                        move |_, window, cx| {
                                            ent.update(cx, |app, cx| {
                                                app.copy_mount_path(&id, window, cx);
                                            });
                                        }
                                    }),
                                )
                                .item(
                                    PopupMenuItem::new(st.pick("挂载选项...", "Mount Options..."))
                                        .icon(lucide("settings"))
                                        .on_click({
                                            let ent = ent.clone();
                                            let id = id_mount_opt.clone();
                                            move |_, window, cx| {
                                                ent.update(cx, |app, cx| {
                                                    app.open_mount_options_dialog(&id, window, cx);
                                                });
                                            }
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(st.pick("安全弹出", "Safe Eject"))
                                        .icon(lucide("x"))
                                        .on_click({
                                            let ent = ent.clone();
                                            let id = id_unmount.clone();
                                            move |_, window, cx| {
                                                ent.update(cx, |app, cx| {
                                                    app.unmount_connection_flow(
                                                        &id, false, window, cx,
                                                    );
                                                });
                                            }
                                        }),
                                )
                                .separator()
                            } else {
                                menu.item(
                                    PopupMenuItem::new(st.pick(
                                        "挂载到本地（默认只读）",
                                        "Mount Locally (Read-Only)",
                                    ))
                                    .icon(lucide("hard-drive"))
                                    .on_click({
                                        let ent = ent.clone();
                                        let id = id_mount.clone();
                                        move |_, window, cx| {
                                            ent.update(cx, |app, cx| {
                                                app.quick_mount_connection(&id, window, cx);
                                            });
                                        }
                                    }),
                                )
                                .item(
                                    PopupMenuItem::new(st.pick("挂载选项...", "Mount Options..."))
                                        .icon(lucide("settings"))
                                        .on_click({
                                            let ent = ent.clone();
                                            let id = id_mount_opt.clone();
                                            move |_, window, cx| {
                                                ent.update(cx, |app, cx| {
                                                    app.open_mount_options_dialog(&id, window, cx);
                                                });
                                            }
                                        }),
                                )
                                .separator()
                            };
                            menu.item(
                                PopupMenuItem::new(st.edit_connection())
                                    .icon(lucide("pencil"))
                                    .on_click({
                                        let ent = ent.clone();
                                        let id = id_edit.clone();
                                        move |_, window, cx| {
                                            ent.update(cx, |app, cx| {
                                                app.open_edit_connection_dialog(
                                                    &id,
                                                    ConnectionModalMode::Edit,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new(st.copy_connection())
                                    .icon(lucide("copy"))
                                    .on_click({
                                        let ent = ent.clone();
                                        let id = id_copy.clone();
                                        move |_, window, cx| {
                                            ent.update(cx, |app, cx| {
                                                app.open_edit_connection_dialog(
                                                    &id,
                                                    ConnectionModalMode::Copy,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new(st.share_connection())
                                    .icon(lucide("share"))
                                    .on_click({
                                        let ent = ent.clone();
                                        let id = id_share.clone();
                                        move |_, window, cx| {
                                            ent.update(cx, |app, cx| {
                                                app.confirm_and_share_connection(&id, window, cx);
                                            });
                                        }
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new(st.delete_connection())
                                    .icon(lucide("trash"))
                                    .on_click({
                                        let ent = ent.clone();
                                        let id = id_del.clone();
                                        move |_, window, cx| {
                                            ent.update(cx, |app, cx| {
                                                app.confirm_delete_connection(
                                                    id.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                        }
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .size(px(26.0))
                                    .flex_shrink_0()
                                    .rounded_md()
                                    .bg(icon_color.opacity(0.14))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(lucide(icon_name).xsmall().text_color(icon_color)),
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
                                            .font_weight(if active {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(theme.foreground)
                                            .truncate()
                                            .child(conn.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child(super::app_view::connection_subtitle(&conn)),
                                    )
                                    .when_some(active_mount.as_ref(), |el, m| {
                                        let dot_color = match m.status {
                                            crate::mount::types::MountStatus::Syncing => {
                                                theme.warning
                                            }
                                            crate::mount::types::MountStatus::Degraded
                                            | crate::mount::types::MountStatus::Error => {
                                                theme.danger
                                            }
                                            _ => theme.success,
                                        };
                                        let mode_tag = if m.read_only { "RO" } else { "RW" };
                                        el.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .pt(px(2.0))
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .size(px(6.0))
                                                        .rounded_full()
                                                        .bg(dot_color)
                                                        .flex_shrink_0(),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(dot_color)
                                                        .flex_shrink_0()
                                                        .child(mode_tag),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .text_color(theme.muted_foreground)
                                                        .truncate()
                                                        .child(m.mount_point.display().to_string()),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .when(!is_fs && is_mounted, |el| {
                                let cid_rev = conn_id_reveal.clone();
                                let cid_um = conn_id_unmount.clone();
                                el.child(
                                    Button::new(("conn-mount-open", row_key))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("folder-open").text_color(theme.success))
                                        .tooltip(s.pick(
                                            "在 Finder / 文件管理器中打开挂载目录",
                                            "Reveal Mounted Folder",
                                        ))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.reveal_mount_by_connection(&cid_rev, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("conn-mount-eject", row_key))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("x").text_color(theme.muted_foreground))
                                        .tooltip(s.pick("安全弹出挂载", "Safe Eject"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.unmount_connection_flow(
                                                &cid_um, false, window, cx,
                                            );
                                        })),
                                )
                            })
                            .when(!is_fs && !is_mounted, |el| {
                                let cid_m = conn_id_mount.clone();
                                el.child(
                                    Button::new(("conn-mount-btn", row_key))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("hard-drive"))
                                        .tooltip(s.pick(
                                            "挂载到本地（默认只读）",
                                            "Mount Locally (Read-Only)",
                                        ))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.quick_mount_connection(&cid_m, window, cx);
                                        })),
                                )
                            })
                            .when(is_s3, |el| {
                                let expanded =
                                    bucket_cache.as_ref().map(|b| b.expanded).unwrap_or(false);
                                el.child(
                                    Button::new(("s3-buckets-toggle", row_key))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide(if expanded {
                                            "chevron-down"
                                        } else {
                                            "chevron-right"
                                        }))
                                        .tooltip(s.pick("切换 S3 桶", "Switch S3 Bucket"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.toggle_s3_bucket_panel(
                                                &conn_id_bucket,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new(("conn-edit-btn", row_key))
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide("pencil"))
                                    .tooltip(s.edit_connection())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_edit_connection_dialog(
                                            &conn_id_edit,
                                            ConnectionModalMode::Edit,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            // S3 内联桶切换面板
            .when_some(bucket_cache.filter(|b| is_s3 && b.expanded), |el, cache| {
                let cid = conn.id.clone();
                let cur_b = current_bucket.clone();
                el.child(
                    div()
                        .ml_4()
                        .p_2()
                        .rounded_md()
                        .bg(theme.background.opacity(0.6))
                        .border_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(s.pick("存储桶列表", "Buckets")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(2.0))
                                        .child(
                                            Button::new(("s3-refresh", row_key))
                                                .ghost()
                                                .xsmall()
                                                .icon(lucide("refresh-cw"))
                                                .tooltip(s.refresh())
                                                .on_click(cx.listener({
                                                    let cid = cid.clone();
                                                    move |this, _, window, cx| {
                                                        this.fetch_s3_buckets(&cid, window, cx);
                                                    }
                                                })),
                                        )
                                        .child(
                                            Button::new(("s3-create", row_key))
                                                .ghost()
                                                .xsmall()
                                                .icon(lucide("plus"))
                                                .tooltip(s.pick("新建存储桶", "Create Bucket"))
                                                .on_click(cx.listener({
                                                    let cid = cid.clone();
                                                    move |this, _, window, cx| {
                                                        this.open_create_s3_bucket_dialog(
                                                            cid.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                })),
                                        ),
                                ),
                        )
                        .when(cache.loading, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(s.pick("正在加载存储桶...", "Loading buckets...")),
                            )
                        })
                        .when_some(cache.error.clone(), |el, err| {
                            el.child(div().text_xs().text_color(theme.warning).child(err))
                        })
                        .children(
                            cache
                                .buckets
                                .into_iter()
                                .enumerate()
                                .map(|(b_idx, bucket)| {
                                    let is_cur = bucket == cur_b;
                                    let cid_sw = cid.clone();
                                    let b_name = bucket.clone();
                                    div()
                                        .id(("s3-bucket-item", row_key * 1000 + b_idx))
                                        .px_2()
                                        .py(px(3.0))
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .text_xs()
                                        .bg(if is_cur {
                                            theme.primary.opacity(0.14)
                                        } else {
                                            theme.transparent
                                        })
                                        .text_color(if is_cur {
                                            theme.primary
                                        } else {
                                            theme.foreground
                                        })
                                        .hover(|st| st.bg(theme.list_hover))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if !is_cur {
                                                this.switch_s3_bucket(
                                                    &cid_sw,
                                                    b_name.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }
                                        }))
                                        .child(div().truncate().child(bucket))
                                        .when(is_cur, |el| {
                                            el.child(
                                                lucide("check").xsmall().text_color(theme.primary),
                                            )
                                        })
                                }),
                        ),
                )
            })
    }

    pub fn reload_connections_async(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = spawn_tokio(async { connection::reload_connections().await });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    let s = Strings(app.lang);
                    if resp.success {
                        app.connections = resp.data.unwrap_or_default();
                        app.load_groups_from_disk();
                        app.sync_menu_bar_snapshot(cx);
                        Self::notify_success(
                            s.pick("已重新加载连接列表", "Connections reloaded"),
                            window,
                            cx,
                        );
                        cx.notify();
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn toggle_group_expanded(&mut self, group_id: &str, cx: &mut Context<Self>) {
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == group_id) {
            group.expanded = !group.expanded;
            self.save_groups_to_disk();
            cx.notify();
        }
    }

    fn move_connection_to_group(
        &mut self,
        connection_id: &str,
        target_group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target_group_id == "default" {
            // 移出所有自定义分组
            for g in &mut self.groups {
                if g.id != "default" {
                    g.connection_ids.retain(|id| id != connection_id);
                }
            }
        } else {
            for g in &mut self.groups {
                if g.id == "default" {
                    continue;
                }
                if g.id == target_group_id {
                    if !g.connection_ids.iter().any(|id| id == connection_id) {
                        g.connection_ids.push(connection_id.to_string());
                    }
                    g.expanded = true;
                } else {
                    g.connection_ids.retain(|id| id != connection_id);
                }
            }
        }
        self.save_groups_to_disk();
        self.sync_menu_bar_snapshot(cx);
        let s = Strings(self.lang);
        Self::notify_success(
            s.pick("已更新连接分组", "Connection moved to group"),
            window,
            cx,
        );
        cx.notify();
    }

    fn toggle_s3_bucket_panel(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry = self
            .s3_buckets
            .entry(connection_id.to_string())
            .or_default();
        entry.expanded = !entry.expanded;
        let should_fetch = entry.expanded && entry.buckets.is_empty() && !entry.loading;
        cx.notify();
        if should_fetch {
            self.fetch_s3_buckets(connection_id, window, cx);
        }
    }

    fn fetch_s3_buckets(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection_by_id(connection_id).cloned() else {
            return;
        };
        let region = conn.config.get("region").cloned().unwrap_or_default();
        let endpoint = conn
            .config
            .get("endpoint")
            .cloned()
            .filter(|v| !v.trim().is_empty());
        let access_key = conn.config.get("access_key").cloned().unwrap_or_default();
        let secret_key = conn.config.get("secret_key").cloned().unwrap_or_default();

        let entry = self
            .s3_buckets
            .entry(connection_id.to_string())
            .or_default();
        entry.loading = true;
        entry.error = None;
        cx.notify();

        let cid = connection_id.to_string();
        let rx = spawn_tokio(async move {
            connection::list_s3_buckets(region, endpoint, access_key, secret_key).await
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, _window, cx| {
                    let cache = app.s3_buckets.entry(cid).or_default();
                    cache.loading = false;
                    if resp.success {
                        cache.buckets = resp.data.unwrap_or_default();
                        cache.error = None;
                    } else {
                        cache.error = resp.error;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn switch_s3_bucket(
        &mut self,
        connection_id: &str,
        new_bucket: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut conn) = self.connection_by_id(connection_id).cloned() else {
            return;
        };
        conn.config.insert("bucket".to_string(), new_bucket.clone());
        let cid = conn.id.clone();
        let name = conn.name.clone();
        let proto = conn.protocol_type.clone();
        let cfg = conn.config.clone();

        let rx =
            spawn_tokio(async move { connection::update_connection(cid, name, proto, cfg).await });

        let cid_after = connection_id.to_string();
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(updated) = resp.data {
                        if let Some(slot) = app.connections.iter_mut().find(|c| c.id == updated.id)
                        {
                            *slot = updated;
                        }
                        // 如果该连接标签页已打开，重置路径与导航历史至 `/` 并刷新
                        let was_open = app.tabs.iter().any(|t| t.connection_id == cid_after);
                        if let Some(tab) =
                            app.tabs.iter_mut().find(|t| t.connection_id == cid_after)
                        {
                            tab.current_path = "/".to_string();
                            tab.reset_history();
                            tab.page = 0;
                            tab.selected_paths.clear();
                        }
                        app.last_paths.insert(cid_after.clone(), "/".to_string());
                        app.select_or_open_connection(&cid_after, window, cx);
                        if was_open {
                            app.load_tab_files_with_options(
                                cid_after.clone(),
                                "/".to_string(),
                                0,
                                true,
                                window,
                                cx,
                            );
                        }
                        app.sync_menu_bar_snapshot(cx);
                        Self::notify_success(format!("已切换至存储桶: {}", new_bucket), window, cx);
                        cx.notify();
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn open_create_s3_bucket_dialog(
        &mut self,
        connection_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let s = Strings(self.lang);
        let bucket_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(s.pick("输入新存储桶名称", "Enter bucket name"))
        });
        let entity = cx.entity().clone();
        let lang = self.lang;

        window.open_dialog(cx, move |dialog, _window, _cx| {
            let st = Strings(lang);
            let input_ref = bucket_input.clone();
            let ent = entity.clone();
            let cid = connection_id.clone();

            dialog
                .title(st.pick("创建 S3 存储桶", "Create S3 Bucket"))
                .w(px(400.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .child(st.pick("存储桶名称：", "Bucket Name:")),
                        )
                        .child(Input::new(&bucket_input).small()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("create-bucket-cancel")
                                .small()
                                .label(st.cancel())
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("create-bucket-ok")
                                .primary()
                                .small()
                                .label(st.confirm())
                                .on_click(move |_, window, cx| {
                                    let bname = input_ref.read(cx).value().trim().to_string();
                                    if bname.is_empty() {
                                        return;
                                    }
                                    window.close_dialog(cx);
                                    ent.update(cx, |app, cx| {
                                        app.create_and_switch_s3_bucket(
                                            cid.clone(),
                                            bname,
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    fn create_and_switch_s3_bucket(
        &mut self,
        connection_id: String,
        bucket_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection_by_id(&connection_id).cloned() else {
            return;
        };
        let region = conn.config.get("region").cloned().unwrap_or_default();
        let endpoint = conn
            .config
            .get("endpoint")
            .cloned()
            .filter(|v| !v.trim().is_empty());
        let access_key = conn.config.get("access_key").cloned().unwrap_or_default();
        let secret_key = conn.config.get("secret_key").cloned().unwrap_or_default();
        let bname = bucket_name.clone();

        let rx = spawn_tokio(async move {
            connection::create_s3_bucket(bname, region, endpoint, access_key, secret_key).await
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if resp.success {
                        app.fetch_s3_buckets(&connection_id, window, cx);
                        app.switch_s3_bucket(&connection_id, bucket_name, window, cx);
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn open_add_connection_dialog(
        &mut self,
        target_group_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_connection_form_dialog(
            ConnectionModalMode::Add,
            None,
            target_group_id,
            window,
            cx,
        );
    }

    pub fn open_edit_connection_dialog(
        &mut self,
        connection_id: &str,
        mode: ConnectionModalMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conn = self.connection_by_id(connection_id).cloned();
        let existing_group = self
            .groups
            .iter()
            .find(|g| g.id != "default" && g.connection_ids.iter().any(|id| id == connection_id))
            .map(|g| g.id.clone());
        self.open_connection_form_dialog(mode, conn, existing_group, window, cx);
    }

    fn open_connection_form_dialog(
        &mut self,
        mode: ConnectionModalMode,
        existing: Option<ConnectionInfo>,
        default_group: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang;
        let s = Strings(lang);

        let initial_name = match (mode, &existing) {
            (ConnectionModalMode::Edit, Some(c)) => c.name.clone(),
            (ConnectionModalMode::Copy, Some(c)) => {
                format!("{}{}", c.name, s.pick(" - 副本", " - Copy"))
            }
            _ => String::new(),
        };
        let initial_proto = existing
            .as_ref()
            .map(|c| c.protocol_type.clone())
            .unwrap_or_else(|| "s3".to_string());
        let cfg = existing
            .as_ref()
            .map(|c| c.config.clone())
            .unwrap_or_default();

        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(s.pick("例如：生产环境 S3", "e.g., Production S3"))
                .default_value(initial_name)
        });
        let s3_bucket = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("my-bucket")
                .default_value(cfg.get("bucket").cloned().unwrap_or_default())
        });
        let s3_region = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("us-east-1")
                .default_value(
                    cfg.get("region")
                        .cloned()
                        .unwrap_or_else(|| "us-east-1".to_string()),
                )
        });
        let s3_endpoint = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://s3.example.com (可选 / Optional)")
                .default_value(cfg.get("endpoint").cloned().unwrap_or_default())
        });
        let s3_ak = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Access Key ID")
                .default_value(cfg.get("access_key").cloned().unwrap_or_default())
        });
        let s3_sk = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Secret Access Key")
                .masked(true)
                .default_value(cfg.get("secret_key").cloned().unwrap_or_default())
        });
        let fs_root = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/Users/name/Documents")
                .default_value(cfg.get("root_dir").cloned().unwrap_or_default())
        });
        let ftp_host = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("ftp.example.com")
                .default_value(cfg.get("host").cloned().unwrap_or_default())
        });
        let ftp_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("21")
                .default_value(cfg.get("port").cloned().unwrap_or_else(|| "21".to_string()))
        });
        let ftp_user = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("username")
                .default_value(cfg.get("username").cloned().unwrap_or_default())
        });
        let ftp_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("password")
                .masked(true)
                .default_value(cfg.get("password").cloned().unwrap_or_default())
        });
        let ftp_root = cx.new(|cx| {
            InputState::new(window, cx).placeholder("/").default_value(
                cfg.get("root_dir")
                    .or_else(|| cfg.get("root"))
                    .cloned()
                    .unwrap_or_else(|| "/".to_string()),
            )
        });

        let proto_state = cx.new(|_| initial_proto);
        let ftp_secure_state = cx.new(|_| {
            cfg.get("secure")
                .map(|v| v.eq_ignore_ascii_case("true"))
                .unwrap_or(false)
        });
        let selected_group_state =
            cx.new(|_| default_group.unwrap_or_else(|| "default".to_string()));

        let custom_groups: Vec<(String, String)> = self
            .groups
            .iter()
            .filter(|g| g.id != "default")
            .map(|g| (g.id.clone(), g.name.clone()))
            .collect();

        let existing_id = existing.map(|c| c.id);
        let entity = cx.entity().clone();

        window.open_dialog(cx, move |dialog, _window, cx| {
            let st = Strings(lang);
            let proto = proto_state.read(cx).clone();
            let ftp_secure = *ftp_secure_state.read(cx);
            let sel_group = selected_group_state.read(cx).clone();

            let title = match mode {
                ConnectionModalMode::Add => st.add_connection(),
                ConnectionModalMode::Edit => st.edit_connection(),
                ConnectionModalMode::Copy => st.copy_connection(),
            };

            let proto_bar = div().flex().gap_2().children(
                [("s3", "S3"), ("fs", "Local FS"), ("ftp", "FTP / FTPS")]
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (code, label))| {
                        let is_sel = proto == code;
                        let ps = proto_state.clone();
                        let code_s = code.to_string();
                        Button::new(("proto-btn", idx))
                            .small()
                            .with_variant(if is_sel {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Default
                            })
                            .label(label)
                            .on_click(move |_, _, cx| {
                                ps.update(cx, |p, cx| {
                                    *p = code_s.clone();
                                    cx.notify();
                                });
                            })
                    }),
            );

            let fs_root_browse = fs_root.clone();
            let protocol_fields = match proto.as_str() {
                "fs" => div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(field_label(
                        st.pick("本地根目录路径 *", "Local Root Directory *"),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&fs_root).small()))
                            .child(
                                Button::new("fs-browse-dir")
                                    .small()
                                    .label(st.pick("选择目录...", "Browse..."))
                                    .on_click(move |_, window, cx| {
                                        let receiver = cx.prompt_for_paths(PathPromptOptions {
                                            files: false,
                                            directories: true,
                                            multiple: false,
                                            prompt: Some("Select root directory".into()),
                                        });
                                        let input_ent = fs_root_browse.clone();
                                        window
                                            .spawn(cx, async move |cx| {
                                                if let Ok(Ok(Some(paths))) = receiver.await {
                                                    if let Some(path) = paths.into_iter().next() {
                                                        let p_str =
                                                            path.to_string_lossy().to_string();
                                                        let _ = cx.update(|window, cx| {
                                                            input_ent.update(cx, |s, cx| {
                                                                s.set_value(p_str, window, cx);
                                                            });
                                                        });
                                                    }
                                                }
                                            })
                                            .detach();
                                    }),
                            ),
                    )
                    .into_any_element(),
                "ftp" => {
                    let secure_ent = ftp_secure_state.clone();
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label(st.pick("主机地址 *", "Host *")))
                                        .child(Input::new(&ftp_host).small()),
                                )
                                .child(
                                    div()
                                        .w(px(100.0))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label(st.pick("端口", "Port")))
                                        .child(Input::new(&ftp_port).small()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label(st.pick("用户名 *", "Username *")))
                                        .child(Input::new(&ftp_user).small()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label(st.pick("密码 *", "Password *")))
                                        .child(Input::new(&ftp_pass).small().mask_toggle()),
                                ),
                        )
                        .child(field_label(st.pick("根目录", "Root Directory")))
                        .child(Input::new(&ftp_root).small())
                        .child(
                            Checkbox::new("ftp-secure-cb")
                                .checked(ftp_secure)
                                .label(st.pick("启用 FTPS 安全传输 (TLS)", "Use FTPS (TLS)"))
                                .on_change(move |checked, _, cx| {
                                    let val = *checked;
                                    secure_ent.update(cx, |s, cx| {
                                        *s = val;
                                        cx.notify();
                                    });
                                }),
                        )
                        .into_any_element()
                }
                _ => div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(st.pick("存储桶 (Bucket) *", "Bucket *")))
                                    .child(Input::new(&s3_bucket).small()),
                            )
                            .child(
                                div()
                                    .w(px(150.0))
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(st.pick("区域 (Region) *", "Region *")))
                                    .child(Input::new(&s3_region).small()),
                            ),
                    )
                    .child(field_label(st.pick(
                        "自定义 Endpoint（可选，MinIO/R2/OSS）",
                        "Endpoint (Optional, MinIO/R2/OSS)",
                    )))
                    .child(Input::new(&s3_endpoint).small())
                    .child(field_label("Access Key *"))
                    .child(Input::new(&s3_ak).small())
                    .child(field_label("Secret Key *"))
                    .child(Input::new(&s3_sk).small().mask_toggle())
                    .into_any_element(),
            };

            let submit_ent = entity.clone();
            let submit_name = name_input.clone();
            let submit_proto = proto_state.clone();
            let submit_s3_bucket = s3_bucket.clone();
            let submit_s3_region = s3_region.clone();
            let submit_s3_endpoint = s3_endpoint.clone();
            let submit_s3_ak = s3_ak.clone();
            let submit_s3_sk = s3_sk.clone();
            let submit_fs_root = fs_root.clone();
            let submit_ftp_host = ftp_host.clone();
            let submit_ftp_port = ftp_port.clone();
            let submit_ftp_user = ftp_user.clone();
            let submit_ftp_pass = ftp_pass.clone();
            let submit_ftp_root = ftp_root.clone();
            let submit_ftp_secure = ftp_secure_state.clone();
            let submit_group = selected_group_state.clone();
            let submit_existing_id = existing_id.clone();

            dialog
                .title(title)
                .w(px(520.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label(st.pick("连接名称 *", "Connection Name *")))
                                .child(Input::new(&name_input).small()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label(st.pick("存储协议", "Protocol")))
                                .child(proto_bar),
                        )
                        .when(!custom_groups.is_empty(), |el| {
                            let sgs = selected_group_state.clone();
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(st.pick("所属分组", "Group")))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap_1()
                                            .child({
                                                let sgs = sgs.clone();
                                                Button::new("conn-grp-default")
                                                    .xsmall()
                                                    .with_variant(if sel_group == "default" {
                                                        ButtonVariant::Primary
                                                    } else {
                                                        ButtonVariant::Default
                                                    })
                                                    .label(st.default_group_name())
                                                    .on_click(move |_, _, cx| {
                                                        sgs.update(cx, |g, cx| {
                                                            *g = "default".to_string();
                                                            cx.notify();
                                                        });
                                                    })
                                            })
                                            .children(custom_groups.iter().enumerate().map(
                                                |(idx, (gid, gname))| {
                                                    let is_sel = sel_group == *gid;
                                                    let sgs = sgs.clone();
                                                    let gid_c = gid.clone();
                                                    Button::new(("conn-grp", idx))
                                                        .xsmall()
                                                        .with_variant(if is_sel {
                                                            ButtonVariant::Primary
                                                        } else {
                                                            ButtonVariant::Default
                                                        })
                                                        .label(gname.clone())
                                                        .on_click(move |_, _, cx| {
                                                            sgs.update(cx, |g, cx| {
                                                                *g = gid_c.clone();
                                                                cx.notify();
                                                            });
                                                        })
                                                },
                                            )),
                                    ),
                            )
                        })
                        .child(protocol_fields),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("conn-form-cancel")
                                .small()
                                .label(st.cancel())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("conn-form-submit")
                                .primary()
                                .small()
                                .label(st.save())
                                .on_click(move |_, window, cx| {
                                    let name = submit_name.read(cx).value().trim().to_string();
                                    if name.is_empty() {
                                        MpfmApp::notify_warning(
                                            Strings(lang).pick(
                                                "请输入连接名称",
                                                "Please enter a connection name",
                                            ),
                                            window,
                                            cx,
                                        );
                                        return;
                                    }
                                    let proto = submit_proto.read(cx).clone();
                                    let mut config = HashMap::new();
                                    match proto.as_str() {
                                        "s3" => {
                                            let bucket = submit_s3_bucket
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            let region = submit_s3_region
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            let endpoint = submit_s3_endpoint
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            let ak =
                                                submit_s3_ak.read(cx).value().trim().to_string();
                                            let sk =
                                                submit_s3_sk.read(cx).value().trim().to_string();
                                            if bucket.is_empty()
                                                || region.is_empty()
                                                || ak.is_empty()
                                                || sk.is_empty()
                                            {
                                                MpfmApp::notify_warning(
                                                    Strings(lang).pick(
                                                        "请完整填写 S3 必填项",
                                                        "Please fill all required S3 fields",
                                                    ),
                                                    window,
                                                    cx,
                                                );
                                                return;
                                            }
                                            config.insert("bucket".to_string(), bucket);
                                            config.insert("region".to_string(), region);
                                            if !endpoint.is_empty() {
                                                config.insert("endpoint".to_string(), endpoint);
                                            }
                                            config.insert("access_key".to_string(), ak);
                                            config.insert("secret_key".to_string(), sk);
                                        }
                                        "fs" => {
                                            let root =
                                                submit_fs_root.read(cx).value().trim().to_string();
                                            if root.is_empty() {
                                                MpfmApp::notify_warning(
                                                    Strings(lang).pick(
                                                        "请填写本地根目录",
                                                        "Please enter a local root directory",
                                                    ),
                                                    window,
                                                    cx,
                                                );
                                                return;
                                            }
                                            config.insert("root_dir".to_string(), root);
                                        }
                                        "ftp" => {
                                            let host =
                                                submit_ftp_host.read(cx).value().trim().to_string();
                                            let port =
                                                submit_ftp_port.read(cx).value().trim().to_string();
                                            let user =
                                                submit_ftp_user.read(cx).value().trim().to_string();
                                            let pass =
                                                submit_ftp_pass.read(cx).value().trim().to_string();
                                            let mut root =
                                                submit_ftp_root.read(cx).value().trim().to_string();
                                            if host.is_empty() || user.is_empty() || pass.is_empty()
                                            {
                                                MpfmApp::notify_warning(
                                                    Strings(lang).pick(
                                                        "请完整填写 FTP 必填项",
                                                        "Please fill all required FTP fields",
                                                    ),
                                                    window,
                                                    cx,
                                                );
                                                return;
                                            }
                                            if root.is_empty() {
                                                root = "/".to_string();
                                            } else if !root.starts_with('/') {
                                                root = format!("/{}", root);
                                            }
                                            config.insert("host".to_string(), host);
                                            config.insert(
                                                "port".to_string(),
                                                if port.is_empty() {
                                                    "21".to_string()
                                                } else {
                                                    port
                                                },
                                            );
                                            config.insert("username".to_string(), user);
                                            config.insert("password".to_string(), pass);
                                            config.insert("root_dir".to_string(), root);
                                            config.insert(
                                                "secure".to_string(),
                                                if *submit_ftp_secure.read(cx) {
                                                    "true".to_string()
                                                } else {
                                                    "false".to_string()
                                                },
                                            );
                                        }
                                        _ => {}
                                    }

                                    let group_id = submit_group.read(cx).clone();
                                    window.close_dialog(cx);
                                    submit_ent.update(cx, |app, cx| {
                                        app.save_connection_from_form(
                                            mode,
                                            submit_existing_id.clone(),
                                            name,
                                            proto,
                                            config,
                                            group_id,
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn save_connection_from_form(
        &mut self,
        mode: ConnectionModalMode,
        existing_id: Option<String>,
        name: String,
        protocol_type: String,
        config: HashMap<String, String>,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 对于新增/复制的 S3 连接，先检查 bucket 是否存在
        if matches!(mode, ConnectionModalMode::Add | ConnectionModalMode::Copy)
            && protocol_type == "s3"
        {
            let bucket = config.get("bucket").cloned().unwrap_or_default();
            let region = config.get("region").cloned().unwrap_or_default();
            let endpoint = config.get("endpoint").cloned();
            let ak = config.get("access_key").cloned().unwrap_or_default();
            let sk = config.get("secret_key").cloned().unwrap_or_default();

            let rx = spawn_tokio({
                let bucket = bucket.clone();
                let region = region.clone();
                let endpoint = endpoint.clone();
                let ak = ak.clone();
                let sk = sk.clone();
                async move { connection::check_s3_bucket_exists(bucket, region, endpoint, ak, sk).await }
            });

            cx.spawn_in(window, async move |this, cx| {
                let exists = match rx.recv().await {
                    Ok(resp) if resp.success => resp.data.unwrap_or(true),
                    _ => true, // 校验异常不阻断保存
                };
                let _ = this.update_in(cx, |app, window, cx| {
                    if !exists {
                        let entity = cx.entity().clone();
                        let lang = app.lang;
                        let b_title = bucket.clone();
                        let cfg_ok = config.clone();
                        let name_ok = name.clone();
                        let gid_ok = group_id.clone();
                        window.open_alert_dialog(cx, move |alert, _, _| {
                            let st = Strings(lang);
                            let ent1 = entity.clone();
                            let ent2 = entity.clone();
                            let cfg1 = cfg_ok.clone();
                            let cfg2 = cfg_ok.clone();
                            let n1 = name_ok.clone();
                            let n2 = name_ok.clone();
                            let g1 = gid_ok.clone();
                            let g2 = gid_ok.clone();
                            let b = bucket.clone();
                            let r = region.clone();
                            let ep = endpoint.clone();
                            let ak = ak.clone();
                            let sk = sk.clone();
                            alert
                                .confirm()
                                .title(st.pick("存储桶不存在", "Bucket Does Not Exist"))
                                .description(match lang {
                                    Lang::Zh => format!(
                                        "存储桶 \"{}\" 不存在，是否自动创建该存储桶并保存连接？",
                                        b_title
                                    ),
                                    Lang::En => format!(
                                        "Bucket \"{}\" does not exist. Create it automatically and save the connection?",
                                        b_title
                                    ),
                                })
                                .ok_text(st.pick("创建并保存", "Create & Save"))
                                .cancel_text(st.pick("仅保存连接", "Save Only"))
                                .on_ok(move |_, window, cx| {
                                    let rx_c = spawn_tokio({
                                        let b = b.clone();
                                        let r = r.clone();
                                        let ep = ep.clone();
                                        let ak = ak.clone();
                                        let sk = sk.clone();
                                        async move {
                                            connection::create_s3_bucket(b, r, ep, ak, sk).await
                                        }
                                    });
                                    let ent = ent1.clone();
                                    let n = n1.clone();
                                    let cfg = cfg1.clone();
                                    let g = g1.clone();
                                    window
                                        .spawn(cx, async move |cx| {
                                            let _ = rx_c.recv().await;
                                            let _ = cx.update(|window, cx| {
                                                ent.update(cx, |app, cx| {
                                                    app.commit_save_connection(
                                                        mode,
                                                        None,
                                                        n,
                                                        "s3".to_string(),
                                                        cfg,
                                                        g,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            });
                                        })
                                        .detach();
                                    true
                                })
                                .on_cancel(move |_, window, cx| {
                                    ent2.update(cx, |app, cx| {
                                        app.commit_save_connection(
                                            mode,
                                            None,
                                            n2.clone(),
                                            "s3".to_string(),
                                            cfg2.clone(),
                                            g2.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                    true
                                })
                        });
                    } else {
                        app.commit_save_connection(
                            mode,
                            existing_id,
                            name,
                            protocol_type,
                            config,
                            group_id,
                            window,
                            cx,
                        );
                    }
                });
            })
            .detach();
            return;
        }

        self.commit_save_connection(
            mode,
            existing_id,
            name,
            protocol_type,
            config,
            group_id,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_save_connection(
        &mut self,
        mode: ConnectionModalMode,
        existing_id: Option<String>,
        name: String,
        protocol_type: String,
        config: HashMap<String, String>,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = spawn_tokio(async move {
            match (mode, existing_id) {
                (ConnectionModalMode::Edit, Some(id)) => {
                    connection::update_connection(id, name, protocol_type, config).await
                }
                _ => connection::add_connection(name, protocol_type, config).await,
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    let s = Strings(app.lang);
                    if let Some(saved) = resp.data {
                        let saved_id = saved.id.clone();
                        if let Some(slot) = app.connections.iter_mut().find(|c| c.id == saved.id) {
                            *slot = saved;
                        } else {
                            app.connections.push(saved);
                        }
                        app.load_groups_from_disk();
                        // 更新自定义分组归属
                        for g in &mut app.groups {
                            if g.id == "default" {
                                continue;
                            }
                            if g.id == group_id {
                                if !g.connection_ids.iter().any(|id| id == &saved_id) {
                                    g.connection_ids.push(saved_id.clone());
                                }
                            } else {
                                g.connection_ids.retain(|id| id != &saved_id);
                            }
                        }
                        app.save_groups_to_disk();
                        app.sync_menu_bar_snapshot(cx);
                        Self::notify_success(s.pick("连接已保存", "Connection saved"), window, cx);
                        cx.notify();
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn confirm_delete_connection(
        &mut self,
        connection_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_mount_for(&connection_id).is_some() {
            let s = Strings(self.lang);
            Self::notify_warning(
                s.pick(
                    "该连接当前正在本地挂载中，请先安全弹出后再删除",
                    "This connection is currently mounted. Please eject it safely before deleting.",
                ),
                window,
                cx,
            );
            return;
        }
        let conn_name = self
            .connection_by_id(&connection_id)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let entity = cx.entity().clone();
        let lang = self.lang;

        window.open_alert_dialog(cx, move |alert, _, _| {
            let st = Strings(lang);
            let ent = entity.clone();
            let cid = connection_id.clone();
            alert
                .confirm()
                .title(st.delete_connection())
                .description(match lang {
                    Lang::Zh => format!("确定要删除连接 \"{}\" 吗？此操作无法撤销。", conn_name),
                    Lang::En => format!(
                        "Delete connection \"{}\"? This cannot be undone.",
                        conn_name
                    ),
                })
                .ok_text(st.delete())
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(st.cancel())
                .on_ok(move |_, window, cx| {
                    ent.update(cx, |app, cx| {
                        app.delete_connection_async(cid.clone(), window, cx);
                    });
                    true
                })
        });
    }

    fn delete_connection_async(
        &mut self,
        connection_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cid = connection_id.clone();
        let rx = spawn_tokio(async move { connection::remove_connection(cid).await });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    let s = Strings(app.lang);
                    if resp.success {
                        app.connections.retain(|c| c.id != connection_id);
                        app.tabs.retain(|t| t.connection_id != connection_id);
                        if app.active_tab_id.as_deref() == Some(connection_id.as_str()) {
                            app.active_tab_id = app.tabs.first().map(|t| t.connection_id.clone());
                        }
                        app.s3_buckets.remove(&connection_id);
                        app.load_groups_from_disk();
                        app.save_groups_to_disk();
                        app.sync_menu_bar_snapshot(cx);
                        Self::notify_success(
                            s.pick("连接已删除", "Connection deleted"),
                            window,
                            cx,
                        );
                        cx.notify();
                    } else if let Some(err) = resp.error {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn open_group_dialog(
        &mut self,
        edit_group_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang;
        let s = Strings(lang);
        let existing = edit_group_id
            .as_deref()
            .and_then(|id| self.groups.iter().find(|g| g.id == id).cloned());

        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(s.group_name())
                .default_value(
                    existing
                        .as_ref()
                        .map(|g| g.name.clone())
                        .unwrap_or_default(),
                )
        });
        let selected_ids: HashSet<String> = existing
            .as_ref()
            .map(|g| g.connection_ids.iter().cloned().collect())
            .unwrap_or_default();
        let selected_state = cx.new(|_| selected_ids);
        let all_conns = self.connections.clone();
        let entity = cx.entity().clone();

        window.open_dialog(cx, move |dialog, _, cx| {
            let st = Strings(lang);
            let title = if edit_group_id.is_some() {
                st.edit_group()
            } else {
                st.add_group()
            };
            let current_selected = selected_state.read(cx).clone();
            let sel_submit = selected_state.clone();
            let name_submit = name_input.clone();
            let ent = entity.clone();
            let gid_opt = edit_group_id.clone();

            dialog
                .title(title)
                .w(px(440.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label(st.group_name()))
                                .child(Input::new(&name_input).small()),
                        )
                        .when(!all_conns.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(
                                        st.pick("包含的连接", "Included Connections"),
                                    ))
                                    .child(
                                        div()
                                            .id("group-conn-picker")
                                            .max_h(px(220.0))
                                            .overflow_y_scroll()
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .rounded_md()
                                            .p_2()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .children(all_conns.iter().enumerate().map(
                                                |(i, c)| {
                                                    let checked = current_selected.contains(&c.id);
                                                    let cid = c.id.clone();
                                                    let ss = selected_state.clone();
                                                    Checkbox::new(("grp-conn-cb", i))
                                                        .checked(checked)
                                                        .label(format!(
                                                            "{} ({})",
                                                            c.name,
                                                            c.protocol_type.to_uppercase()
                                                        ))
                                                        .on_change(move |val, _, cx| {
                                                            let checked = *val;
                                                            let cid = cid.clone();
                                                            ss.update(cx, |set, cx| {
                                                                if checked {
                                                                    set.insert(cid);
                                                                } else {
                                                                    set.remove(&cid);
                                                                }
                                                                cx.notify();
                                                            });
                                                        })
                                                },
                                            )),
                                    ),
                            )
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("grp-cancel")
                                .small()
                                .label(st.cancel())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("grp-save")
                                .primary()
                                .small()
                                .label(st.save())
                                .on_click(move |_, window, cx| {
                                    let name = name_submit.read(cx).value().trim().to_string();
                                    if name.is_empty() {
                                        return;
                                    }
                                    let ids: Vec<String> =
                                        sel_submit.read(cx).iter().cloned().collect();
                                    window.close_dialog(cx);
                                    ent.update(cx, |app, cx| {
                                        if let Some(gid) = gid_opt.clone() {
                                            if let Some(g) =
                                                app.groups.iter_mut().find(|g| g.id == gid)
                                            {
                                                g.name = name;
                                                g.connection_ids = ids;
                                            }
                                        } else {
                                            let ts = chrono::Utc::now().timestamp_millis();
                                            app.groups.push(DirectoryGroup {
                                                id: format!("dir_{}", ts),
                                                name,
                                                connection_ids: ids,
                                                expanded: true,
                                            });
                                        }
                                        app.save_groups_to_disk();
                                        app.sync_menu_bar_snapshot(cx);
                                        cx.notify();
                                    });
                                }),
                        ),
                )
        });
    }

    fn confirm_delete_group(
        &mut self,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .groups
            .iter()
            .find(|g| g.id == group_id)
            .map(|g| g.name.clone())
            .unwrap_or_default();
        let entity = cx.entity().clone();
        let lang = self.lang;

        window.open_alert_dialog(cx, move |alert, _, _| {
            let st = Strings(lang);
            let ent = entity.clone();
            let gid = group_id.clone();
            alert
                .confirm()
                .title(st.delete_group())
                .description(match lang {
                    Lang::Zh => format!("删除分组 \"{}\"？（不会删除分组内的连接）", name),
                    Lang::En => format!(
                        "Delete group \"{}\"? (Connections inside will be kept.)",
                        name
                    ),
                })
                .ok_text(st.delete())
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(st.cancel())
                .on_ok(move |_, _, cx| {
                    ent.update(cx, |app, cx| {
                        app.groups.retain(|g| g.id != gid);
                        app.save_groups_to_disk();
                        app.sync_menu_bar_snapshot(cx);
                        cx.notify();
                    });
                    true
                })
        });
    }

    pub fn confirm_and_share_connection(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection_by_id(connection_id).cloned() else {
            return;
        };
        self.confirm_and_show_export_dialog(vec![conn], window, cx);
    }

    pub fn confirm_and_export_all_connections(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connections.is_empty() {
            Self::notify_warning(
                Strings(self.lang).pick("暂无可导出的连接", "No connections to export"),
                window,
                cx,
            );
            return;
        }
        self.confirm_and_show_export_dialog(self.connections.clone(), window, cx);
    }

    fn confirm_and_show_export_dialog(
        &mut self,
        conns: Vec<ConnectionInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang;
        let entity = cx.entity().clone();

        window.open_alert_dialog(cx, move |alert, _, _| {
            let st = Strings(lang);
            let ent = entity.clone();
            let conns = conns.clone();
            alert
                .confirm()
                .title(st.pick("安全提醒", "Security Warning"))
                .description(st.pick(
                    "导出的 JSON 将包含明文密钥/密码，请妥善保管，勿上传至公共仓库。",
                    "Exported JSON contains plaintext keys/passwords. Keep it safe and never share publicly.",
                ))
                .ok_text(st.pick("继续导出", "Continue"))
                .cancel_text(st.cancel())
                .on_ok(move |_, window, cx| {
                    ent.update(cx, |app, cx| {
                        app.open_export_json_dialog(conns.clone(), window, cx);
                    });
                    true
                })
        });
    }

    fn open_export_json_dialog(
        &mut self,
        conns: Vec<ConnectionInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang;
        let export_file = ConnectionExportFile::from_connections(&conns);
        let json_str = serde_json::to_string_pretty(&export_file).unwrap_or_default();
        let json_rc = Rc::new(json_str);
        let suggested_name = if conns.len() == 1 {
            format!("mpfm-connection-{}.json", conns[0].name.replace(' ', "_"))
        } else {
            format!(
                "mpfm-connections-{}.json",
                chrono::Local::now().format("%Y%m%d")
            )
        };

        window.open_dialog(cx, move |dialog, _, cx| {
            let st = Strings(lang);
            let json_copy = json_rc.clone();
            let json_save = json_rc.clone();
            let fname = suggested_name.clone();

            dialog
                .title(st.pick("导出连接配置", "Export Connections"))
                .w(px(560.0))
                .child(
                    div()
                        .id("export-json-preview")
                        .max_h(px(320.0))
                        .overflow_y_scroll()
                        .p_3()
                        .rounded_md()
                        .bg(cx.theme().muted)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .child((*json_rc).clone()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("export-copy-btn")
                                .small()
                                .icon(lucide("copy"))
                                .label(st.pick("复制 JSON", "Copy JSON"))
                                .on_click(move |_, window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        (*json_copy).clone(),
                                    ));
                                    MpfmApp::notify_success(
                                        Strings(lang).pick("已复制到剪贴板", "Copied to clipboard"),
                                        window,
                                        cx,
                                    );
                                }),
                        )
                        .child(
                            Button::new("export-save-btn")
                                .primary()
                                .small()
                                .icon(lucide("download"))
                                .label(st.pick("保存为 JSON 文件", "Save as JSON"))
                                .on_click(move |_, window, cx| {
                                    let dir = dirs::download_dir()
                                        .or_else(dirs::home_dir)
                                        .unwrap_or_else(|| std::path::PathBuf::from("."));
                                    let rx = cx.prompt_for_new_path(&dir, Some(&fname));
                                    let content = (*json_save).clone();
                                    window
                                        .spawn(cx, async move |cx| {
                                            if let Ok(Ok(Some(path))) = rx.await {
                                                let res = std::fs::write(&path, content);
                                                let _ = cx.update(|window, cx| match res {
                                                    Ok(_) => MpfmApp::notify_success(
                                                        Strings(lang)
                                                            .pick("已保存导出文件", "Export saved"),
                                                        window,
                                                        cx,
                                                    ),
                                                    Err(e) => MpfmApp::notify_error(
                                                        format!("保存失败: {}", e),
                                                        window,
                                                        cx,
                                                    ),
                                                });
                                            }
                                        })
                                        .detach();
                                }),
                        )
                        .child(
                            Button::new("export-close-btn")
                                .small()
                                .label(st.close())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                )
        });
    }

    pub fn open_import_connections_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang;
        let s = Strings(lang);
        let json_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(s.pick(
                "粘贴导出的 JSON 配置，或点击下方选择文件...",
                "Paste exported JSON or choose a file...",
            ))
        });
        let entity = cx.entity().clone();

        window.open_dialog(cx, move |dialog, _, _| {
            let st = Strings(lang);
            let input_pick = json_input.clone();
            let input_submit = json_input.clone();
            let ent = entity.clone();

            dialog
                .title(st.import_connections())
                .w(px(520.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            Button::new("import-pick-file")
                                .small()
                                .icon(lucide("folder-open"))
                                .label(st.pick("选择 .json 文件...", "Choose .json File..."))
                                .on_click(move |_, window, cx| {
                                    let rx = cx.prompt_for_paths(PathPromptOptions {
                                        files: true,
                                        directories: false,
                                        multiple: false,
                                        prompt: Some("Select connection export JSON".into()),
                                    });
                                    let inp = input_pick.clone();
                                    window
                                        .spawn(cx, async move |cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await {
                                                if let Some(p) = paths.into_iter().next() {
                                                    if let Ok(text) = std::fs::read_to_string(&p) {
                                                        let _ = cx.update(|window, cx| {
                                                            inp.update(cx, |s, cx| {
                                                                s.set_value(text, window, cx);
                                                            });
                                                        });
                                                    }
                                                }
                                            }
                                        })
                                        .detach();
                                }),
                        )
                        .child(Input::new(&json_input).small()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("import-cancel")
                                .small()
                                .label(st.cancel())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("import-ok")
                                .primary()
                                .small()
                                .label(st.pick("验证并导入", "Validate & Import"))
                                .on_click(move |_, window, cx| {
                                    let raw = input_submit.read(cx).value().to_string();
                                    match serde_json::from_str::<ConnectionExportFile>(&raw) {
                                        Ok(parsed) => match parsed.validate() {
                                            Ok(()) => {
                                                window.close_dialog(cx);
                                                ent.update(cx, |app, cx| {
                                                    app.import_connections_batch(
                                                        parsed.connections,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                            Err(err) => MpfmApp::notify_error(err, window, cx),
                                        },
                                        Err(err) => MpfmApp::notify_error(
                                            format!("JSON 解析失败: {}", err),
                                            window,
                                            cx,
                                        ),
                                    }
                                }),
                        ),
                )
        });
    }

    fn import_connections_batch(
        &mut self,
        items: Vec<ConnectionExportItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut existing_names: HashSet<String> =
            self.connections.iter().map(|c| c.name.clone()).collect();
        let suffix = Strings(self.lang)
            .pick(" - 导入", " - Imported")
            .to_string();

        let mut prepared = Vec::with_capacity(items.len());
        for item in items {
            let mut candidate = item.name.clone();
            if existing_names.contains(&candidate) {
                candidate = format!("{}{}", item.name, suffix);
                let mut n = 2usize;
                while existing_names.contains(&candidate) {
                    candidate = format!("{}{}({})", item.name, suffix, n);
                    n += 1;
                }
            }
            existing_names.insert(candidate.clone());
            prepared.push((candidate, item.protocol_type, item.config));
        }

        let rx = spawn_tokio(async move {
            let mut imported = Vec::new();
            let mut failed = 0usize;
            for (name, proto, cfg) in prepared {
                let resp = connection::add_connection(name, proto, cfg).await;
                if let Some(conn) = resp.data {
                    imported.push(conn);
                } else {
                    failed += 1;
                }
            }
            (imported, failed)
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok((imported, failed)) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    let count = imported.len();
                    app.connections.extend(imported);
                    app.load_groups_from_disk();
                    app.save_groups_to_disk();
                    app.sync_menu_bar_snapshot(cx);
                    if failed == 0 {
                        Self::notify_success(
                            match app.lang {
                                Lang::Zh => format!("成功导入 {} 个连接", count),
                                Lang::En => format!("Imported {} connection(s)", count),
                            },
                            window,
                            cx,
                        );
                    } else {
                        Self::notify_warning(
                            match app.lang {
                                Lang::Zh => format!("成功导入 {} 个，失败 {} 个", count, failed),
                                Lang::En => format!("Imported {}, failed {}", count, failed),
                            },
                            window,
                            cx,
                        );
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

fn field_label(text: &str) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .child(text.to_string())
}

pub fn protocol_icon_and_color(
    protocol: &str,
    theme: &gpui_kit::component::Theme,
) -> (&'static str, Hsla) {
    match protocol {
        "s3" => ("cloud", theme.warning),
        "fs" => ("hard-drive", theme.success),
        "ftp" => ("database", theme.info),
        _ => ("globe", theme.muted_foreground),
    }
}
