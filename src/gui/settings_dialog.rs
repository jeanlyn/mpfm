use std::collections::HashSet;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::diagnostics;
use crate::commands::editor::{self, DetectedEditor};
use crate::commands::mount as mount_cmd;
use crate::core::paths::{app_config_dir, default_mount_root};
use crate::utils::logger::log_file_path;
use crate::VERSION;

use super::app_view::MpfmApp;
use super::i18n::{Lang, Strings};
use super::mount_dialog::format_human_bytes;
use super::{lucide, spawn_tokio};

impl MpfmApp {
    pub fn open_about_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().clone();
        let lang = self.lang;
        let cfg_dir = app_config_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "-".to_string());

        window.open_dialog(cx, move |dialog, _, cx| {
            let st = Strings(lang);
            let theme = cx.theme();
            let ent_upd = entity.clone();
            dialog
                .title(st.pick("关于 MPFM", "About MPFM"))
                .w(px(440.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    img(super::app_icon_image())
                                        .size(px(48.0))
                                        .rounded_lg()
                                        .object_fit(ObjectFit::Contain),
                                )
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("MPFM v{}", VERSION)),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(st.pick(
                                    "基于 Apache OpenDAL 与 GPUI Kit 构建的原生高性能多协议文件管理器，支持 S3 / 本地文件系统 / FTP。",
                                    "Native high-performance multi-protocol file manager built with Apache OpenDAL and GPUI Kit. Supports S3, Local FS, and FTP.",
                                )),
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(theme.muted)
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .child(format!(
                                    "{}: {}",
                                    st.pick("数据目录", "Data Directory"),
                                    cfg_dir
                                )),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("about-check-updates")
                                .small()
                                .icon(lucide("refresh-cw"))
                                .label(st.pick("检查更新", "Check for Updates"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    ent_upd.update(cx, |app, cx| {
                                        app.check_for_updates_manual(window, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("about-close")
                                .primary()
                                .small()
                                .label(st.close())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                )
        });
    }

    pub fn open_settings_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().clone();
        let show_add_editor_state = cx.new(|_| false);
        let discovered_apps_state = cx.new(|_| Vec::<DetectedEditor>::new());

        window.open_dialog(cx, move |dialog, _, cx| {
            let app_read = entity.read(cx);
            let lang = app_read.lang;
            let theme_mode = app_read.settings.theme_mode.clone();
            let close_to_menu_bar = app_read.settings.close_to_menu_bar;
            let auto_check_updates = app_read.settings.auto_check_updates;
            let mount_cache_max_mb = app_read.settings.mount_cache_max_mb;
            let mount_root_display = app_read
                .settings
                .mount_root_dir
                .clone()
                .or_else(|| default_mount_root().ok().map(|p| p.display().to_string()))
                .unwrap_or_else(|| "~/MPFM".to_string());
            let mount_disk_cache_used = mount_cmd::total_mount_disk_cache_bytes();
            let available_update = app_read.available_update_version().map(str::to_string);
            let editors = app_read.configured_editors.clone();
            let default_editor_id = app_read.editor_settings.default_editor_id.clone();
            let st = Strings(lang);
            let theme = cx.theme();
            let show_picker = *show_add_editor_state.read(cx);
            let discovered_apps = discovered_apps_state.read(cx).clone();
            let existing_ids: HashSet<String> = editors.iter().map(|e| e.id.clone()).collect();
            let available_apps: Vec<DetectedEditor> = discovered_apps
                .into_iter()
                .filter(|a| !existing_ids.contains(&a.id))
                .collect();

            let log_path_text = log_file_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "-".to_string());

            dialog
                .title(st.settings())
                .w(px(580.0))
                .child(
                    div()
                        .id("settings-dialog-body")
                        .max_h(px(520.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .pr_2()
                        // 1. 语言设置
                        .child(
                            section_block(st.language(), theme).child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        Button::new("set-lang-zh")
                                            .small()
                                            .with_variant(if lang == Lang::Zh {
                                                ButtonVariant::Primary
                                            } else {
                                                ButtonVariant::Default
                                            })
                                            .label("简体中文")
                                            .on_click({
                                                let ent = entity.clone();
                                                move |_, window, cx| {
                                                    ent.update(cx, |app, cx| {
                                                        app.set_language(Lang::Zh, window, cx);
                                                    });
                                                }
                                            }),
                                    )
                                    .child(
                                        Button::new("set-lang-en")
                                            .small()
                                            .with_variant(if lang == Lang::En {
                                                ButtonVariant::Primary
                                            } else {
                                                ButtonVariant::Default
                                            })
                                            .label("English")
                                            .on_click({
                                                let ent = entity.clone();
                                                move |_, window, cx| {
                                                    ent.update(cx, |app, cx| {
                                                        app.set_language(Lang::En, window, cx);
                                                    });
                                                }
                                            }),
                                    ),
                            ),
                        )
                        // 2. 主题设置
                        .child(
                            section_block(st.theme(), theme).child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .children(
                                        [
                                            ("system", st.theme_system()),
                                            ("light", st.theme_light()),
                                            ("dark", st.theme_dark()),
                                        ]
                                        .into_iter()
                                        .enumerate()
                                        .map(|(idx, (code, label))| {
                                            let ent = entity.clone();
                                            let active = theme_mode == code;
                                            Button::new(("set-theme", idx))
                                                .small()
                                                .with_variant(if active {
                                                    ButtonVariant::Primary
                                                } else {
                                                    ButtonVariant::Default
                                                })
                                                .label(label)
                                                .on_click(move |_, window, cx| {
                                                    ent.update(cx, |app, cx| {
                                                        app.set_theme_mode(code, window, cx);
                                                    });
                                                })
                                        }),
                                    ),
                            ),
                        )
                        // 3. macOS 菜单栏行为
                        .child(
                            section_block(st.menu_bar_settings(), theme).child(
                                Switch::new("set-close-to-menubar")
                                    .checked(close_to_menu_bar)
                                    .label(st.close_to_menu_bar())
                                    .on_change({
                                        let ent = entity.clone();
                                        move |checked, _, cx| {
                                            let val = *checked;
                                            ent.update(cx, |app, cx| {
                                                app.set_close_to_menu_bar(val, cx);
                                            });
                                        }
                                    }),
                            ),
                        )
                        // 3.2 本地挂载与缓存
                        .child(
                            section_block(
                                st.pick("本地挂载（Finder / 文件管理器）", "Local Mount"),
                                theme,
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{}: {} ({})",
                                        st.pick("默认挂载根目录", "Default Mount Root"),
                                        mount_root_display,
                                        st.pick(
                                            "新建挂载默认只读，防误删远端数据",
                                            "New mounts default to Read-Only for safety"
                                        )
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .pt_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(st.pick("磁盘读缓存上限", "Disk Read Cache Quota")),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap_1()
                                            .children(
                                                [
                                                    (1024u64, "1 GB"),
                                                    (4096u64, "4 GB"),
                                                    (10240u64, "10 GB"),
                                                    (20480u64, "20 GB"),
                                                ]
                                                .into_iter()
                                                .enumerate()
                                                .map(|(i, (mb, label))| {
                                                    let ent = entity.clone();
                                                    Button::new(("set-mount-cache", i))
                                                        .xsmall()
                                                        .with_variant(if mount_cache_max_mb == mb {
                                                            ButtonVariant::Primary
                                                        } else {
                                                            ButtonVariant::Default
                                                        })
                                                        .label(label)
                                                        .on_click(move |_, _, cx| {
                                                            ent.update(cx, |app, cx| {
                                                                app.settings.mount_cache_max_mb =
                                                                    mb;
                                                                app.persist_settings();
                                                                cx.notify();
                                                            });
                                                        })
                                                }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .pt_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "{}: {}",
                                                st.pick("当前缓存占用", "Current Cache Usage"),
                                                format_human_bytes(mount_disk_cache_used)
                                            )),
                                    )
                                    .child(
                                        Button::new("set-clear-mount-cache")
                                            .small()
                                            .icon(lucide("trash"))
                                            .label(st.pick("清理读缓存", "Clear Read Cache"))
                                            .on_click({
                                                let ent = entity.clone();
                                                move |_, window, cx| {
                                                    match mount_cmd::clear_all_mount_read_caches() {
                                                        Ok(freed) => {
                                                            ent.update(cx, |app, cx| {
                                                                let msg = match app.lang {
                                                                    Lang::Zh => format!(
                                                                        "已清理本地挂载读缓存（释放 {}）",
                                                                        format_human_bytes(freed)
                                                                    ),
                                                                    Lang::En => format!(
                                                                        "Cleared mount read cache ({} freed)",
                                                                        format_human_bytes(freed)
                                                                    ),
                                                                };
                                                                MpfmApp::notify_success(
                                                                    msg, window, cx,
                                                                );
                                                                cx.notify();
                                                            });
                                                        }
                                                        Err(err) => {
                                                            MpfmApp::notify_error(err, window, cx);
                                                        }
                                                    }
                                                }
                                            }),
                                    ),
                            ),
                        )
                        // 3.5 软件更新
                        .child(
                            section_block(st.pick("软件更新", "Software Updates"), theme)
                                .child(
                                    Switch::new("set-auto-check-updates")
                                        .checked(auto_check_updates)
                                        .label(st.pick(
                                            "启动时自动检查新版本",
                                            "Automatically check for updates on launch",
                                        ))
                                        .on_change({
                                            let ent = entity.clone();
                                            move |checked, _, cx| {
                                                let val = *checked;
                                                ent.update(cx, |app, cx| {
                                                    app.set_auto_check_updates(val, cx);
                                                });
                                            }
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .pt_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(if available_update.is_some() {
                                                    theme.primary
                                                } else {
                                                    theme.muted_foreground
                                                })
                                                .child(match &available_update {
                                                    Some(ver) => match lang {
                                                        Lang::Zh => {
                                                            format!("发现新版本 v{}（当前 v{}）", ver, VERSION)
                                                        }
                                                        Lang::En => {
                                                            format!("Update v{} available (current v{})", ver, VERSION)
                                                        }
                                                    },
                                                    None => match lang {
                                                        Lang::Zh => format!("当前版本：v{}", VERSION),
                                                        Lang::En => format!("Current version: v{}", VERSION),
                                                    },
                                                }),
                                        )
                                        .child(
                                            Button::new("set-check-updates-now")
                                                .small()
                                                .icon(lucide("refresh-cw"))
                                                .label(if available_update.is_some() {
                                                    st.pick("查看更新", "View Update")
                                                } else {
                                                    st.pick("立即检查更新", "Check Now")
                                                })
                                                .on_click({
                                                    let ent = entity.clone();
                                                    move |_, window, cx| {
                                                        window.close_dialog(cx);
                                                        ent.update(cx, |app, cx| {
                                                            app.check_for_updates_manual(
                                                                window, cx,
                                                            );
                                                        });
                                                    }
                                                }),
                                        ),
                                ),
                        )
                        // 4. 本地编辑器管理
                        .child(
                            section_block(st.local_editors(), theme)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .children(editors.iter().enumerate().map(|(i, ed)| {
                                            let is_default =
                                                default_editor_id.as_deref() == Some(ed.id.as_str());
                                            let ed_id_def = ed.id.clone();
                                            let ed_id_rem = ed.id.clone();
                                            let ent_def = entity.clone();
                                            let ent_up = entity.clone();
                                            let ent_dn = entity.clone();
                                            let ent_rem = entity.clone();
                                            let total_ed = editors.len();

                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .px_2()
                                                .py_1()
                                                .rounded_md()
                                                .bg(if is_default {
                                                    theme.primary.opacity(0.1)
                                                } else {
                                                    theme.muted.opacity(0.4)
                                                })
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(
                                                            Button::new(("ed-set-def", i))
                                                                .ghost()
                                                                .xsmall()
                                                                .icon(lucide(if is_default {
                                                                    "check"
                                                                } else {
                                                                    "pencil"
                                                                }))
                                                                .label(ed.name.clone())
                                                                .on_click(move |_, _, cx| {
                                                                    ent_def.update(cx, |app, cx| {
                                                                        app.editor_settings
                                                                            .default_editor_id =
                                                                            Some(ed_id_def.clone());
                                                                        app.save_editor_settings();
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                        )
                                                        .when(is_default, |el| {
                                                            el.child(
                                                                div()
                                                                    .px(px(5.0))
                                                                    .rounded_sm()
                                                                    .bg(theme.primary.opacity(0.18))
                                                                    .text_color(theme.primary)
                                                                    .text_xs()
                                                                    .child(st.pick("默认", "Default")),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(2.0))
                                                        .child(
                                                            Button::new(("ed-up", i))
                                                                .ghost()
                                                                .xsmall()
                                                                .disabled(i == 0)
                                                                .icon(lucide("arrow-up"))
                                                                .on_click(move |_, _, cx| {
                                                                    ent_up.update(cx, |app, cx| {
                                                                        app.move_editor_order(i, i - 1, cx);
                                                                    });
                                                                }),
                                                        )
                                                        .child(
                                                            Button::new(("ed-dn", i))
                                                                .ghost()
                                                                .xsmall()
                                                                .disabled(i + 1 >= total_ed)
                                                                .icon(lucide("arrow-down"))
                                                                .on_click(move |_, _, cx| {
                                                                    ent_dn.update(cx, |app, cx| {
                                                                        app.move_editor_order(i, i + 1, cx);
                                                                    });
                                                                }),
                                                        )
                                                        .when(ed.removable, |el| {
                                                            el.child(
                                                                Button::new(("ed-del", i))
                                                                    .ghost()
                                                                    .xsmall()
                                                                    .icon(lucide("trash").text_color(theme.danger))
                                                                    .on_click(move |_, window, cx| {
                                                                        ent_rem.update(cx, |app, cx| {
                                                                            app.remove_custom_editor(
                                                                                ed_id_rem.clone(),
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        });
                                                                    }),
                                                            )
                                                        }),
                                                )
                                        })),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .mt_1()
                                        .child(
                                            Button::new("ed-discover-btn")
                                                .small()
                                                .icon(lucide("plus"))
                                                .label(st.add_editor())
                                                .on_click({
                                                    let show_st = show_add_editor_state.clone();
                                                    let apps_st = discovered_apps_state.clone();
                                                    move |_, _, cx| {
                                                        let next = !*show_st.read(cx);
                                                        if next {
                                                            let apps = editor::list_local_applications()
                                                                .data
                                                                .unwrap_or_default();
                                                            apps_st.update(cx, |list, cx| {
                                                                *list = apps;
                                                                cx.notify();
                                                            });
                                                        }
                                                        show_st.update(cx, |v, cx| {
                                                            *v = next;
                                                            cx.notify();
                                                        });
                                                    }
                                                }),
                                        )
                                        .child(
                                            Button::new("ed-choose-disk")
                                                .small()
                                                .icon(lucide("folder-open"))
                                                .label(st.choose_editor_from_disk())
                                                .on_click({
                                                    let ent = entity.clone();
                                                    move |_, window, cx| {
                                                        ent.update(cx, |app, cx| {
                                                            app.choose_and_register_editor_from_disk(
                                                                window, cx,
                                                            );
                                                        });
                                                    }
                                                }),
                                        ),
                                )
                                .when(show_picker, |el| {
                                    el.child(
                                        div()
                                            .mt_2()
                                            .p_2()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(theme.border)
                                            .flex()
                                            .flex_wrap()
                                            .gap_1()
                                            .when(available_apps.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child(st.pick(
                                                            "未发现更多可添加的文本编辑器",
                                                            "No additional text editors discovered",
                                                        )),
                                                )
                                            })
                                            .children(available_apps.into_iter().enumerate().map(
                                                |(idx, candidate)| {
                                                    let cid = candidate.id.clone();
                                                    let ent = entity.clone();
                                                    Button::new(("ed-cand", idx))
                                                        .xsmall()
                                                        .icon(lucide("plus"))
                                                        .label(candidate.name)
                                                        .on_click(move |_, window, cx| {
                                                            ent.update(cx, |app, cx| {
                                                                app.add_detected_editor(
                                                                    cid.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            });
                                                        })
                                                },
                                            )),
                                    )
                                }),
                        )
                        // 5. 诊断与日志
                        .child(
                            section_block(st.diagnostics(), theme)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_color(theme.muted_foreground)
                                        .child(log_path_text),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .mt_1()
                                        .child(
                                            Button::new("diag-copy")
                                                .small()
                                                .icon(lucide("copy"))
                                                .label(st.copy_diagnostics())
                                                .on_click({
                                                    let ent = entity.clone();
                                                    move |_, window, cx| {
                                                        ent.update(cx, |app, cx| {
                                                            app.copy_diagnostics_flow(window, cx);
                                                        });
                                                    }
                                                }),
                                        )
                                        .child(
                                            Button::new("diag-export")
                                                .small()
                                                .icon(lucide("download"))
                                                .label(st.export_diagnostics())
                                                .on_click({
                                                    let ent = entity.clone();
                                                    move |_, window, cx| {
                                                        ent.update(cx, |app, cx| {
                                                            app.export_diagnostics_flow(window, cx);
                                                        });
                                                    }
                                                }),
                                        )
                                        .child(
                                            Button::new("diag-open-logs")
                                                .small()
                                                .icon(lucide("folder-open"))
                                                .label(st.open_logs_folder())
                                                .on_click(|_, _, cx| {
                                                    if let Some(dir) =
                                                        crate::utils::logger::log_dir()
                                                    {
                                                        let _ = std::fs::create_dir_all(&dir);
                                                        cx.reveal_path(&dir);
                                                    }
                                                }),
                                        ),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new().child(
                        Button::new("settings-close")
                            .primary()
                            .small()
                            .label(st.close())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    fn move_editor_order(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from < self.configured_editors.len() && to < self.configured_editors.len() {
            self.configured_editors.swap(from, to);
            self.editor_settings.editor_order = self
                .configured_editors
                .iter()
                .map(|e| e.id.clone())
                .collect();
            self.save_editor_settings();
            cx.notify();
        }
    }

    fn add_detected_editor(
        &mut self,
        editor_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resp = editor::register_detected_editor(editor_id);
        if resp.success {
            self.load_editor_settings_and_detect();
            self.save_editor_settings();
            Self::notify_success(
                Strings(self.lang).pick("编辑器已添加", "Editor added"),
                window,
                cx,
            );
            cx.notify();
        } else if let Some(err) = resp.error {
            Self::notify_error(err, window, cx);
        }
    }

    fn remove_custom_editor(
        &mut self,
        editor_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resp = editor::remove_registered_editor(editor_id);
        if resp.success {
            self.load_editor_settings_and_detect();
            self.save_editor_settings();
            Self::notify_success(
                Strings(self.lang).pick("编辑器已移除", "Editor removed"),
                window,
                cx,
            );
            cx.notify();
        } else if let Some(err) = resp.error {
            Self::notify_error(err, window, cx);
        }
    }

    fn choose_and_register_editor_from_disk(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: cfg!(target_os = "macos"), // macOS .app 是目录包
            multiple: false,
            prompt: Some("Choose local text editor application".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        let resp = editor::register_local_editor_path(path);
                        if resp.success {
                            app.load_editor_settings_and_detect();
                            app.save_editor_settings();
                            Self::notify_success(
                                Strings(app.lang).pick("编辑器已添加", "Editor added"),
                                window,
                                cx,
                            );
                            cx.notify();
                        } else if let Some(err) = resp.error {
                            Self::notify_error(err, window, cx);
                        }
                    });
                }
            }
        })
        .detach();
    }

    pub fn copy_diagnostics_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = spawn_tokio(async { diagnostics::get_diagnostics_report().await });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(data) = resp.data {
                        cx.write_to_clipboard(ClipboardItem::new_string(data.report));
                        Self::notify_success(
                            Strings(app.lang).pick("诊断报告已复制到剪贴板", "Diagnostics copied"),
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

    pub fn export_diagnostics_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let default_name = format!(
            "mpfm-diagnostics-{}.txt",
            chrono::Local::now().format("%Y-%m-%d")
        );
        let rx_save = cx.prompt_for_new_path(&dir, Some(&default_name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx_save.await {
                let p_str = path.to_string_lossy().to_string();
                let rx_exp =
                    spawn_tokio(async move { diagnostics::export_diagnostics_report(p_str).await });
                if let Ok(resp) = rx_exp.recv().await {
                    let _ = this.update_in(cx, |app, window, cx| {
                        if resp.success {
                            Self::notify_success(
                                Strings(app.lang).pick("诊断报告导出成功", "Diagnostics exported"),
                                window,
                                cx,
                            );
                        } else if let Some(err) = resp.error {
                            Self::notify_error(err, window, cx);
                        }
                    });
                }
            }
        })
        .detach();
    }
}

fn section_block(title: &str, theme: &gpui_kit::component::Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title.to_string()),
        )
}
