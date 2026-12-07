use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::mount as mount_cmd;
use crate::core::mount_config::{MountBackendKind, MountConfigEntry};
use crate::core::paths::default_mount_root;
use crate::mount::types::{ActiveMountInfo, MountStatus};

use super::app_view::MpfmApp;
use super::i18n::{Lang, Strings};
use super::{lucide, spawn_tokio};

impl MpfmApp {
    pub fn active_mount_for(&self, connection_id: &str) -> Option<&ActiveMountInfo> {
        self.active_mounts
            .iter()
            .find(|m| m.connection_id == connection_id)
    }

    pub fn refresh_active_mounts(&mut self, cx: &mut Context<Self>) {
        self.active_mounts = mount_cmd::list_active_mounts();
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
    }

    pub fn toggle_mounts_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mounts_popover_open = !self.mounts_popover_open;
        if self.mounts_popover_open {
            self.command_palette_open = false;
            self.edit_sessions_popover_open = false;
            self.focus_handle.focus(window, cx);
            self.refresh_active_mounts(cx);
        } else {
            cx.notify();
        }
    }

    /// 轻量轮询器：有活跃上传时每 1 秒刷新一次字节进度与速率，空闲或无挂载时每 2 秒低开销轮询
    pub fn start_mount_metrics_poller(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| loop {
            let has_active_uploads = this
                .read_with(cx, |app, _| {
                    app.active_mounts
                        .iter()
                        .any(|m| m.metrics.active_uploads > 0)
                })
                .unwrap_or(false);
            let interval = if has_active_uploads {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(2)
            };
            cx.background_executor().timer(interval).await;
            let updated = this.update(cx, |app, cx| {
                let latest = mount_cmd::list_active_mounts();
                let structural_changed = latest.len() != app.active_mounts.len()
                    || latest.iter().zip(app.active_mounts.iter()).any(|(a, b)| {
                        a.connection_id != b.connection_id
                            || a.status != b.status
                            || a.read_only != b.read_only
                            || a.mount_point != b.mount_point
                            || a.metrics.pending_uploads != b.metrics.pending_uploads
                            || a.metrics.active_uploads != b.metrics.active_uploads
                            || a.metrics.failed_uploads != b.metrics.failed_uploads
                            || a.metrics.conflicts.len() != b.metrics.conflicts.len()
                    });
                let live_uploading = latest.iter().any(|m| m.metrics.active_uploads > 0);
                let metrics_changed = app.mounts_popover_open
                    && latest.iter().zip(app.active_mounts.iter()).any(|(a, b)| {
                        a.metrics.bytes_read != b.metrics.bytes_read
                            || a.metrics.bytes_written != b.metrics.bytes_written
                            || a.metrics.cache_hits != b.metrics.cache_hits
                            || a.metrics.cache_misses != b.metrics.cache_misses
                    });

                if structural_changed || live_uploading || metrics_changed {
                    app.active_mounts = latest;
                    if structural_changed || live_uploading {
                        app.sync_menu_bar_snapshot(cx);
                    }
                    cx.notify();
                }
            });
            if updated.is_err() {
                break;
            }
        })
        .detach();
    }

    /// 启动时自动挂载已勾选 `auto_mount = true` 的连接
    pub fn auto_mount_configured_connections(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = mount_cmd::list_all_saved_mount_configs();
        let to_mount: Vec<MountConfigEntry> = saved
            .into_iter()
            .filter(|c| c.auto_mount && self.connection_by_id(&c.connection_id).is_some())
            .collect();
        for mut cfg in to_mount {
            // 自动挂载默认不反复弹出 Finder 窗口打扰用户
            cfg.reveal_on_mount = false;
            self.execute_mount_connection(cfg, window, cx);
        }
    }

    /// 一键快速挂载（首次默认只读 + 拦截 OS 垃圾文件，安全防误删）
    pub fn quick_mount_connection(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection_by_id(connection_id).cloned() else {
            return;
        };

        // 本地 FS 连接无需走 VFS 环回挂载，直接在系统文件管理器打开
        if conn.protocol_type == "fs" {
            if let Some(root) = conn.config.get("root_dir").filter(|s| !s.is_empty()) {
                let p = PathBuf::from(root);
                match mount_cmd::reveal_mount_in_file_manager(&p) {
                    Ok(()) => {
                        let s = Strings(self.lang);
                        Self::notify_info(
                            s.pick(
                                "本地连接已是本机目录，已在文件管理器中打开",
                                "Local FS connection is already on disk — opened in file manager",
                            ),
                            window,
                            cx,
                        );
                    }
                    Err(err) => Self::notify_error(err, window, cx),
                }
            }
            return;
        }

        if self.active_mount_for(connection_id).is_some() {
            self.reveal_mount_by_connection(connection_id, window, cx);
            return;
        }

        let mut cfg = mount_cmd::load_mount_config_for_connection(&conn.id, &conn.name);
        cfg.read_cache_max_mb = self.settings.mount_cache_max_mb.max(256);
        self.execute_mount_connection(cfg, window, cx);
    }

    pub fn execute_mount_connection(
        &mut self,
        cfg: MountConfigEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang;
        let conn_id = cfg.connection_id.clone();
        let mount_name = cfg.mount_name.clone();
        let read_only = cfg.read_only;
        let custom_root = self
            .settings
            .mount_root_dir
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);

        let rx =
            spawn_tokio(
                async move { mount_cmd::mount_connection(conn_id, cfg, custom_root).await },
            );

        let s = Strings(lang);
        Self::notify_info(
            match lang {
                Lang::Zh => format!("正在挂载 \"{}\"...", mount_name),
                Lang::En => format!("Mounting \"{}\"...", mount_name),
            },
            window,
            cx,
        );
        let _ = s;

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(result) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| match result {
                    Ok(info) => {
                        app.refresh_active_mounts(cx);
                        let mode_str = if read_only {
                            Strings(app.lang).pick("只读", "Read-Only")
                        } else {
                            Strings(app.lang).pick("读写", "Read-Write")
                        };
                        let msg = match app.lang {
                            Lang::Zh => format!(
                                "已挂载 \"{}\" ({}) → {}",
                                info.connection_name,
                                mode_str,
                                info.mount_point.display()
                            ),
                            Lang::En => format!(
                                "Mounted \"{}\" ({}) → {}",
                                info.connection_name,
                                mode_str,
                                info.mount_point.display()
                            ),
                        };
                        Self::notify_success(msg, window, cx);
                    }
                    Err(err) => {
                        app.refresh_active_mounts(cx);
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// 打开连接挂载选项配置弹窗
    pub fn open_mount_options_dialog(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.connection_by_id(connection_id).cloned() else {
            return;
        };
        if conn.protocol_type == "fs" {
            let s = Strings(self.lang);
            Self::notify_info(
                s.pick(
                    "本地 FS 连接本身已是本机目录，无需挂载",
                    "Local FS connections are already local directories",
                ),
                window,
                cx,
            );
            return;
        }

        self.mounts_popover_open = false;
        self.edit_sessions_popover_open = false;
        self.command_palette_open = false;
        cx.notify();

        let initial = mount_cmd::load_mount_config_for_connection(&conn.id, &conn.name);
        let is_currently_mounted = self.active_mount_for(&conn.id).is_some()
            || mount_cmd::list_active_mounts()
                .iter()
                .any(|m| m.connection_id == conn.id);
        let entity = cx.entity().clone();
        let lang = self.lang;
        let conn_id = conn.id.clone();
        let conn_name = conn.name.clone();
        let default_root = self
            .settings
            .mount_root_dir
            .clone()
            .or_else(|| default_mount_root().ok().map(|p| p.display().to_string()))
            .unwrap_or_else(|| "~/MPFM".to_string());

        let name_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Volume Name");
            s.set_value(initial.mount_name.clone(), window, cx);
            s
        });
        let prefix_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("/");
            s.set_value(initial.sub_prefix.clone(), window, cx);
            s
        });
        let path_placeholder = if cfg!(target_os = "windows") {
            Strings(lang)
                .pick(
                    "留空自动分配盘符 (如 M:)",
                    "Leave blank for auto drive (e.g. M:)",
                )
                .to_string()
        } else {
            format!("{}/{}", default_root, initial.mount_name)
        };
        let path_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(path_placeholder);
            if let Some(mp) = &initial.mount_point {
                s.set_value(mp.display().to_string(), window, cx);
            }
            s
        });

        let read_only_state = cx.new(|_| initial.read_only);
        let reveal_state = cx.new(|_| initial.reveal_on_mount);
        let auto_mount_state = cx.new(|_| initial.auto_mount);
        let ignore_junk_state = cx.new(|_| initial.ignore_os_junk);
        let backend_state = cx.new(|_| initial.backend);
        let cache_max_mb = self.settings.mount_cache_max_mb.max(256);

        window.open_dialog(cx, move |dialog, _, cx| {
            let st = Strings(lang);
            let theme = cx.theme();
            let read_only = *read_only_state.read(cx);
            let reveal = *reveal_state.read(cx);
            let auto_mount = *auto_mount_state.read(cx);
            let ignore_junk = *ignore_junk_state.read(cx);
            let backend = *backend_state.read(cx);

            let build_entry = {
                let conn_id = conn_id.clone();
                let conn_name = conn_name.clone();
                let name_in = name_input.clone();
                let prefix_in = prefix_input.clone();
                let path_in = path_input.clone();
                let ro_s = read_only_state.clone();
                let rev_s = reveal_state.clone();
                let auto_s = auto_mount_state.clone();
                let junk_s = ignore_junk_state.clone();
                let bk_s = backend_state.clone();
                move |cx: &App| {
                    let raw_name = name_in.read(cx).value().trim().to_string();
                    let raw_prefix = prefix_in.read(cx).value().trim().to_string();
                    let raw_path = path_in.read(cx).value().trim().to_string();
                    MountConfigEntry {
                        connection_id: conn_id.clone(),
                        mount_name: crate::core::mount_config::sanitize_mount_name(
                            if raw_name.is_empty() {
                                &conn_name
                            } else {
                                &raw_name
                            },
                        ),
                        mount_point: if raw_path.is_empty() {
                            None
                        } else {
                            Some(PathBuf::from(raw_path))
                        },
                        sub_prefix: if raw_prefix.is_empty() {
                            "/".to_string()
                        } else {
                            raw_prefix
                        },
                        read_only: *ro_s.read(cx),
                        auto_mount: *auto_s.read(cx),
                        reveal_on_mount: *rev_s.read(cx),
                        ignore_os_junk: *junk_s.read(cx),
                        backend: *bk_s.read(cx),
                        dir_cache_ttl_secs: initial.dir_cache_ttl_secs,
                        read_cache_max_mb: cache_max_mb,
                    }
                }
            };

            let build_for_save = build_entry.clone();
            let build_for_mount = build_entry;
            let ent_save = entity.clone();
            let ent_mount = entity.clone();

            dialog
                .title(st.pick("本地挂载选项", "Local Mount Options"))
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
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(st.pick("挂载目录名 / 卷标", "Mount Name")),
                                )
                                .child(Input::new(&name_input).small()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(st.pick(
                                            "挂载子路径前缀（可选，例如 /datasets/2026）",
                                            "Remote Sub-Path Prefix (optional, e.g. /datasets/2026)",
                                        )),
                                )
                                .child(Input::new(&prefix_input).small()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(st.pick(
                                            "自定义挂载路径（留空使用默认空目录，不会覆盖已有文件）",
                                            "Custom Mount Point (blank = safe default empty folder)",
                                        )),
                                )
                                .child(Input::new(&path_input).small()),
                        )
                        // 读写权限模式选择
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_2()
                                .rounded_md()
                                .bg(theme.muted.opacity(0.45))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(st.pick("访问权限模式", "Access Mode")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            Button::new("mount-mode-ro")
                                                .small()
                                                .icon(lucide("shield-check"))
                                                .with_variant(if read_only {
                                                    ButtonVariant::Primary
                                                } else {
                                                    ButtonVariant::Default
                                                })
                                                .label(st.pick(
                                                    "只读模式（默认，防误删）",
                                                    "Read-Only (Default, Safe)",
                                                ))
                                                .on_click({
                                                    let ro = read_only_state.clone();
                                                    move |_, _, cx| {
                                                        ro.update(cx, |v, cx| {
                                                            *v = true;
                                                            cx.notify();
                                                        });
                                                    }
                                                }),
                                        )
                                        .child(
                                            Button::new("mount-mode-rw")
                                                .small()
                                                .icon(lucide("pencil"))
                                                .with_variant(if !read_only {
                                                    ButtonVariant::Warning
                                                } else {
                                                    ButtonVariant::Default
                                                })
                                                .label(st.pick(
                                                    "读写模式（本地写回 + 冲突保护）",
                                                    "Read-Write (Write-Back + Conflict Guard)",
                                                ))
                                                .on_click({
                                                    let ro = read_only_state.clone();
                                                    move |_, _, cx| {
                                                        ro.update(cx, |v, cx| {
                                                            *v = false;
                                                            cx.notify();
                                                        });
                                                    }
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(if read_only {
                                            theme.muted_foreground
                                        } else {
                                            theme.warning
                                        })
                                        .child(if read_only {
                                            st.pick(
                                                "Finder 仅可浏览、预览与拷贝出文件，彻底防止误删或误改远端数据。",
                                                "Browse, QuickLook, and copy out safely. All remote writes/deletes are blocked.",
                                            )
                                        } else {
                                            st.pick(
                                                "支持在 Finder/编辑器中直接修改与删除文件；写入经本地暂存异步回写，远端冲突时另存副本。",
                                                "Allows editing/deleting from Finder/editors via local write-back spool with ETag conflict copies.",
                                            )
                                        }),
                                ),
                        )
                        // 后端引擎选择
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(st.pick("挂载引擎", "Mount Backend")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .children(
                                            [
                                                (
                                                    MountBackendKind::Auto,
                                                    st.pick("自动（推荐）", "Auto (Recommended)"),
                                                ),
                                                (MountBackendKind::NfsLoopback, "NFSv3 (macOS)"),
                                                (MountBackendKind::Fuse, "FUSE3 (Linux)"),
                                                (MountBackendKind::WebDavLoopback, "WebDAV (Win)"),
                                            ]
                                            .into_iter()
                                            .enumerate()
                                            .map(|(i, (kind, label))| {
                                                let bk = backend_state.clone();
                                                Button::new(("mount-bk", i))
                                                    .xsmall()
                                                    .with_variant(if backend == kind {
                                                        ButtonVariant::Primary
                                                    } else {
                                                        ButtonVariant::Default
                                                    })
                                                    .label(label)
                                                    .on_click(move |_, _, cx| {
                                                        bk.update(cx, |v, cx| {
                                                            *v = kind;
                                                            cx.notify();
                                                        });
                                                    })
                                            }),
                                        ),
                                ),
                        )
                        // 行为开关
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    Switch::new("mount-opt-reveal")
                                        .checked(reveal)
                                        .label(st.pick(
                                            "挂载成功后在 Finder / 文件管理器中打开",
                                            "Open in Finder / File Manager after mounting",
                                        ))
                                        .on_change({
                                            let rev = reveal_state.clone();
                                            move |checked, _, cx| {
                                                let v = *checked;
                                                rev.update(cx, |s, cx| {
                                                    *s = v;
                                                    cx.notify();
                                                });
                                            }
                                        }),
                                )
                                .child(
                                    Switch::new("mount-opt-auto")
                                        .checked(auto_mount)
                                        .label(st.pick(
                                            "启动 MPFM 时自动挂载此连接",
                                            "Auto-mount this connection on launch",
                                        ))
                                        .on_change({
                                            let a = auto_mount_state.clone();
                                            move |checked, _, cx| {
                                                let v = *checked;
                                                a.update(cx, |s, cx| {
                                                    *s = v;
                                                    cx.notify();
                                                });
                                            }
                                        }),
                                )
                                .child(
                                    Switch::new("mount-opt-junk")
                                        .checked(ignore_junk)
                                        .label(st.pick(
                                            "拦截系统垃圾文件（不上传 .DS_Store / ._* / 阻止 Spotlight 扫桶）",
                                            "Filter OS junk (.DS_Store / ._* / block Spotlight indexing)",
                                        ))
                                        .on_change({
                                            let j = ignore_junk_state.clone();
                                            move |checked, _, cx| {
                                                let v = *checked;
                                                j.update(cx, |s, cx| {
                                                    *s = v;
                                                    cx.notify();
                                                });
                                            }
                                        }),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("mount-opt-cancel")
                                .small()
                                .label(st.cancel())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("mount-opt-save")
                                .small()
                                .label(st.pick("仅保存", "Save"))
                                .on_click(move |_, window, cx| {
                                    let entry = build_for_save(cx);
                                    match mount_cmd::save_mount_config(entry) {
                                        Ok(()) => {
                                            window.close_dialog(cx);
                                            ent_save.update(cx, |app, cx| {
                                                let msg = if is_currently_mounted {
                                                    Strings(app.lang).pick(
                                                        "挂载配置已保存（重新挂载后生效）",
                                                        "Mount options saved (takes effect on remount)",
                                                    )
                                                } else {
                                                    Strings(app.lang).pick(
                                                        "挂载配置已保存",
                                                        "Mount options saved",
                                                    )
                                                };
                                                Self::notify_success(msg, window, cx);
                                            });
                                        }
                                        Err(err) => Self::notify_error(err, window, cx),
                                    }
                                }),
                        )
                        .child(
                            Button::new("mount-opt-save-mount")
                                .primary()
                                .small()
                                .icon(lucide(if is_currently_mounted {
                                    "refresh-cw"
                                } else {
                                    "hard-drive"
                                }))
                                .label(if is_currently_mounted {
                                    st.pick("保存并重新挂载", "Save & Remount")
                                } else {
                                    st.pick("保存并挂载", "Save & Mount")
                                })
                                .on_click(move |_, window, cx| {
                                    let entry = build_for_mount(cx);
                                    if let Err(err) = mount_cmd::save_mount_config(entry.clone()) {
                                        Self::notify_error(err, window, cx);
                                        return;
                                    }
                                    window.close_dialog(cx);
                                    ent_mount.update(cx, |app, cx| {
                                        if is_currently_mounted {
                                            app.remount_connection_with_config(entry, window, cx);
                                        } else {
                                            app.execute_mount_connection(entry, window, cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 先安全卸载当前挂载，再用最新配置立即重新挂载（用于切换 RO/RW、路径前缀等场景）
    pub fn remount_connection_with_config(
        &mut self,
        cfg: MountConfigEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cid = cfg.connection_id.clone();
        let name = self
            .active_mount_for(&cid)
            .map(|m| m.connection_name.clone())
            .unwrap_or_else(|| cfg.mount_name.clone());
        let lang = self.lang;
        Self::notify_info(
            match lang {
                Lang::Zh => format!("正在重新挂载 \"{}\"...", name),
                Lang::En => format!("Remounting \"{}\"...", name),
            },
            window,
            cx,
        );

        let rx = spawn_tokio({
            let cid = cid.clone();
            async move { mount_cmd::unmount_connection(cid, false).await }
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| match res {
                    Ok(()) => {
                        app.refresh_active_mounts(cx);
                        app.execute_mount_connection(cfg, window, cx);
                    }
                    Err(err) => {
                        app.refresh_active_mounts(cx);
                        app.open_force_unmount_confirm_dialog(cid, name, err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// 安全卸载流程（若被 Finder/终端占用，提供清晰的“强制安全弹出”二次确认）
    pub fn unmount_connection_flow(
        &mut self,
        connection_id: &str,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cid = connection_id.to_string();
        let name = self
            .active_mount_for(connection_id)
            .map(|m| m.connection_name.clone())
            .unwrap_or_else(|| cid.clone());

        let rx =
            spawn_tokio(async move { mount_cmd::unmount_connection(cid.clone(), force).await });
        let cid_retry = connection_id.to_string();

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| match res {
                    Ok(()) => {
                        app.refresh_active_mounts(cx);
                        let msg = match app.lang {
                            Lang::Zh => format!("已安全弹出 \"{}\"", name),
                            Lang::En => format!("Safely ejected \"{}\"", name),
                        };
                        Self::notify_success(msg, window, cx);
                    }
                    Err(err) => {
                        app.refresh_active_mounts(cx);
                        if !force {
                            app.open_force_unmount_confirm_dialog(
                                cid_retry.clone(),
                                name.clone(),
                                err,
                                window,
                                cx,
                            );
                        } else {
                            Self::notify_error(err, window, cx);
                        }
                    }
                });
            }
        })
        .detach();
    }

    fn open_force_unmount_confirm_dialog(
        &mut self,
        connection_id: String,
        name: String,
        reason: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 若由状态栏托盘在隐藏主窗口状态下触发「安全弹出」且卷正被占用，必须唤起主窗口让用户看到强制弹出确认弹窗
        cx.activate(true);
        window.activate_window();

        let entity = cx.entity().clone();
        let lang = self.lang;
        window.open_dialog(cx, move |dialog, _, cx| {
            let st = Strings(lang);
            let theme = cx.theme();
            let cid = connection_id.clone();
            let ent = entity.clone();

            dialog
                .title(st.pick("挂载卷正在被占用", "Mounted Volume is Busy"))
                .w(px(440.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.foreground)
                                .child(match lang {
                                    Lang::Zh => format!(
                                        "\"{}\" 可能正被 Finder 窗口、编辑器或终端占用，无法常规弹出。",
                                        name
                                    ),
                                    Lang::En => format!(
                                        "\"{}\" appears to be in use by Finder, an editor, or a terminal.",
                                        name
                                    ),
                                }),
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(theme.muted)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(reason.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.warning)
                                .child(st.pick(
                                    "强制弹出仅断开虚拟挂载，不会删除任何远端或本地用户文件。",
                                    "Force eject only detaches the virtual mount and never deletes remote or local files.",
                                )),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("force-umount-cancel")
                                .small()
                                .label(st.cancel())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("force-umount-confirm")
                                .danger()
                                .small()
                                .label(st.pick("强制安全弹出", "Force Eject"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    ent.update(cx, |app, cx| {
                                        app.unmount_connection_flow(&cid, true, window, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    pub fn unmount_all_mounts_flow(
        &mut self,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = spawn_tokio(async move { mount_cmd::unmount_all_connections(force).await });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(errors) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    app.refresh_active_mounts(cx);
                    if errors.is_empty() {
                        Self::notify_success(
                            Strings(app.lang)
                                .pick("已安全弹出全部挂载卷", "Ejected all mounted volumes"),
                            window,
                            cx,
                        );
                    } else {
                        let summary = errors
                            .into_iter()
                            .map(|(id, e)| format!("{}: {}", id, e))
                            .collect::<Vec<_>>()
                            .join("; ");
                        Self::notify_warning(summary, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn reveal_mount_by_connection(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mount_point = self
            .active_mount_for(connection_id)
            .map(|m| m.mount_point.clone())
            .or_else(|| {
                mount_cmd::list_active_mounts()
                    .into_iter()
                    .find(|m| m.connection_id == connection_id)
                    .map(|m| m.mount_point)
            });
        let Some(mp) = mount_point else {
            Self::notify_warning(
                Strings(self.lang).pick("未找到该连接的活跃挂载点", "Active mount not found"),
                window,
                cx,
            );
            return;
        };

        let rx = spawn_tokio(async move {
            tokio::task::spawn_blocking(move || mount_cmd::reveal_mount_in_file_manager(&mp))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
        });
        cx.spawn_in(window, async move |_this, cx| {
            if let Ok(Err(err)) = rx.recv().await {
                let _ = cx.update(|window, cx| {
                    Self::notify_error(err, window, cx);
                });
            }
        })
        .detach();
    }

    pub fn copy_mount_path(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mount_point = self
            .active_mount_for(connection_id)
            .map(|m| m.mount_point.clone())
            .or_else(|| {
                mount_cmd::list_active_mounts()
                    .into_iter()
                    .find(|m| m.connection_id == connection_id)
                    .map(|m| m.mount_point)
            });
        if let Some(mp) = mount_point {
            let text = mp.display().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            Self::notify_info(
                match self.lang {
                    Lang::Zh => format!("已复制挂载路径: {}", text),
                    Lang::En => format!("Copied mount path: {}", text),
                },
                window,
                cx,
            );
        }
    }

    pub fn flush_mount_flow(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cid = connection_id.to_string();
        let rx = spawn_tokio(async move { mount_cmd::flush_mount(cid).await });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    app.refresh_active_mounts(cx);
                    match res {
                        Ok(()) => Self::notify_success(
                            Strings(app.lang)
                                .pick("已同步本地写回队列", "Flushed write-back queue"),
                            window,
                            cx,
                        ),
                        Err(err) => Self::notify_error(err, window, cx),
                    }
                });
            }
        })
        .detach();
    }

    pub fn retry_mount_uploads_flow(
        &mut self,
        connection_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cid = connection_id.to_string();
        let rx = spawn_tokio(async move { mount_cmd::retry_failed_uploads(cid).await });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(res) = rx.recv().await {
                let _ = this.update_in(cx, |app, window, cx| {
                    app.refresh_active_mounts(cx);
                    if let Err(err) = res {
                        Self::notify_error(err, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// 渲染顶部栏右侧「已挂载卷」活动浮层（实时指标、冲突列表、快捷打开/刷新/弹出）
    pub fn render_mounts_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);
        let mounts = self.active_mounts.clone();

        div()
            .id("mounts-popover-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.mounts_popover_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("mounts-popover-card")
                    .absolute()
                    .top(px(42.0))
                    .right(px(16.0))
                    .w(px(440.0))
                    .max_h(px(520.0))
                    .rounded_xl()
                    .bg(theme.popover)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_xl()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .border_b_1()
                            .border_color(theme.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(lucide("hard-drive").xsmall().text_color(theme.success))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(match self.lang {
                                                Lang::Zh => format!("本地已挂载卷 ({})", mounts.len()),
                                                Lang::En => format!("Mounted Volumes ({})", mounts.len()),
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .when(!mounts.is_empty(), |el| {
                                        el.child(
                                            Button::new("mounts-eject-all")
                                                .ghost()
                                                .xsmall()
                                                .label(s.pick("全部弹出", "Eject All"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.unmount_all_mounts_flow(false, window, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new("mounts-popover-close")
                                            .ghost()
                                            .xsmall()
                                            .icon(lucide("x"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mounts_popover_open = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("mounts-popover-list")
                            .flex_1()
                            .overflow_y_scroll()
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .when(mounts.is_empty(), |el| {
                                el.child(
                                    div()
                                        .py_6()
                                        .text_center()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(s.pick(
                                            "暂无活跃挂载，可在左侧连接列表中点击挂载图标快速挂载到 Finder",
                                            "No active mounts. Click the mount icon on any connection in the sidebar.",
                                        )),
                                )
                            })
                            .children(mounts.into_iter().enumerate().map(|(i, m)| {
                                let cid_open = m.connection_id.clone();
                                let cid_copy = m.connection_id.clone();
                                let cid_ref = m.connection_id.clone();
                                let cid_flush = m.connection_id.clone();
                                let cid_retry = m.connection_id.clone();
                                let cid_eject = m.connection_id.clone();
                                let dot_color = match m.status {
                                    MountStatus::Mounted => theme.success,
                                    MountStatus::Syncing | MountStatus::Mounting => theme.warning,
                                    MountStatus::Degraded | MountStatus::Error => theme.danger,
                                    _ => theme.muted_foreground,
                                };
                                let total_reqs = m.metrics.cache_hits + m.metrics.cache_misses;
                                let hit_pct = (m.metrics.cache_hits * 100)
                                    .checked_div(total_reqs)
                                    .unwrap_or(100);
                                let pending_total =
                                    m.metrics.pending_uploads + m.metrics.active_uploads;

                                div()
                                    .p_2()
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(theme.border.opacity(0.8))
                                    .bg(theme.background.opacity(0.6))
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .size(px(8.0))
                                                            .rounded_full()
                                                            .bg(dot_color)
                                                            .flex_shrink_0(),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(theme.foreground)
                                                            .truncate()
                                                            .child(m.connection_name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .px(px(5.0))
                                                            .py(px(1.0))
                                                            .rounded_sm()
                                                            .bg(if m.read_only {
                                                                theme.muted
                                                            } else {
                                                                theme.warning.opacity(0.18)
                                                            })
                                                            .text_size(px(10.0))
                                                            .text_color(if m.read_only {
                                                                theme.muted_foreground
                                                            } else {
                                                                theme.warning
                                                            })
                                                            .child(if m.read_only { "RO" } else { "RW" }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.0))
                                                    .child(
                                                        Button::new(("mp-open", i))
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(lucide("folder-open"))
                                                            .tooltip(s.pick(
                                                                "在 Finder / 文件管理器中打开",
                                                                "Reveal in Finder / File Manager",
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.reveal_mount_by_connection(
                                                                        &cid_open, window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("mp-copy", i))
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(lucide("copy"))
                                                            .tooltip(s.pick("复制路径", "Copy Path"))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.copy_mount_path(
                                                                        &cid_copy, window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("mp-refresh", i))
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(lucide("refresh-cw"))
                                                            .tooltip(s.pick(
                                                                "刷新目录缓存",
                                                                "Refresh Directory Cache",
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    mount_cmd::refresh_mount_cache(
                                                                        &cid_ref,
                                                                    );
                                                                    Self::notify_info(
                                                                        Strings(this.lang).pick(
                                                                            "已刷新挂载目录缓存",
                                                                            "Refreshed mount metadata cache",
                                                                        ),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new(("mp-eject", i))
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(lucide("x").text_color(theme.danger))
                                                            .tooltip(s.pick("安全弹出", "Safe Eject"))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.unmount_connection_flow(
                                                                        &cid_eject, false, window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child(m.mount_point.display().to_string()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .text_size(px(11.0))
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "↓ {} · ↑ {} · {}: {}%",
                                                format_human_bytes(m.metrics.bytes_read),
                                                format_human_bytes(m.metrics.bytes_written),
                                                s.pick("缓存命中", "Cache Hit"),
                                                hit_pct
                                            ))
                                            .child(m.backend.display_name().to_string()),
                                    )
                                    .when(pending_total > 0 || m.metrics.failed_uploads > 0, |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .pt_1()
                                                .border_t_1()
                                                .border_color(theme.border.opacity(0.5))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(if m.metrics.failed_uploads > 0 {
                                                            theme.danger
                                                        } else {
                                                            theme.warning
                                                        })
                                                        .child(match self.lang {
                                                            Lang::Zh => format!(
                                                                "回写队列: {} 进行/待传, {} 失败",
                                                                pending_total,
                                                                m.metrics.failed_uploads
                                                            ),
                                                            Lang::En => format!(
                                                                "Write-back: {} pending, {} failed",
                                                                pending_total,
                                                                m.metrics.failed_uploads
                                                            ),
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .gap_1()
                                                        .when(pending_total > 0, |b| {
                                                            b.child(
                                                                Button::new(("mp-flush", i))
                                                                    .xsmall()
                                                                    .label(s.pick("立即同步", "Flush"))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, window, cx| {
                                                                            this.flush_mount_flow(
                                                                                &cid_flush, window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        })
                                                        .when(m.metrics.failed_uploads > 0, |b| {
                                                            b.child(
                                                                Button::new(("mp-retry", i))
                                                                    .xsmall()
                                                                    .warning()
                                                                    .label(s.pick("重试", "Retry"))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, window, cx| {
                                                                            this.retry_mount_uploads_flow(
                                                                                &cid_retry, window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        }),
                                                ),
                                        )
                                    })
                                    .when(!m.metrics.active_upload_items.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .pt_1()
                                                .border_t_1()
                                                .border_color(theme.border.opacity(0.5))
                                                .children(
                                                    m.metrics
                                                        .active_upload_items
                                                        .iter()
                                                        .enumerate()
                                                        .map(|(ui, item)| {
                                                            let pct = if item.total_bytes > 0 {
                                                                ((item.uploaded_bytes as f64
                                                                    / item.total_bytes as f64)
                                                                    * 100.0)
                                                                    .clamp(0.0, 100.0)
                                                                    as f32
                                                            } else {
                                                                0.0
                                                            };
                                                            let fname = item
                                                                .vfs_path
                                                                .rsplit('/')
                                                                .next()
                                                                .unwrap_or(&item.vfs_path)
                                                                .to_string();
                                                            let speed_suffix =
                                                                if item.bytes_per_sec > 0 {
                                                                    format!(
                                                                        " · {}/s",
                                                                        format_human_bytes(
                                                                            item.bytes_per_sec
                                                                        )
                                                                    )
                                                                } else {
                                                                    String::new()
                                                                };
                                                            div()
                                                                .flex()
                                                                .flex_col()
                                                                .gap(px(2.0))
                                                                .child(
                                                                    div()
                                                                        .flex()
                                                                        .items_center()
                                                                        .justify_between()
                                                                        .gap_2()
                                                                        .text_size(px(11.0))
                                                                        .child(
                                                                            div()
                                                                                .text_color(
                                                                                    theme.foreground,
                                                                                )
                                                                                .truncate()
                                                                                .child(fname),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .text_color(
                                                                                    theme.muted_foreground,
                                                                                )
                                                                                .flex_shrink_0()
                                                                                .child(format!(
                                                                                    "{} / {} ({:.0}%){}",
                                                                                    format_human_bytes(
                                                                                        item.uploaded_bytes
                                                                                    ),
                                                                                    format_human_bytes(
                                                                                        item.total_bytes
                                                                                    ),
                                                                                    pct,
                                                                                    speed_suffix
                                                                                )),
                                                                        ),
                                                                )
                                                                .child(
                                                                    Progress::new((
                                                                        "mp-up-prog",
                                                                        i * 100 + ui,
                                                                    ))
                                                                    .value(pct),
                                                                )
                                                        }),
                                                ),
                                        )
                                    })
                                    .when(!m.metrics.conflicts.is_empty(), |el| {
                                        let cid_conf = m.connection_id.clone();
                                        el.child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .pt_1()
                                                .border_t_1()
                                                .border_color(theme.border.opacity(0.5))
                                                .children(m.metrics.conflicts.iter().enumerate().map(
                                                    |(ci, c)| {
                                                        let cid_d = cid_conf.clone();
                                                        let cp = c.conflict_path.clone();
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(theme.danger)
                                                                    .truncate()
                                                                    .child(format!(
                                                                        "{} → {}",
                                                                        c.remote_path,
                                                                        c.conflict_path
                                                                    )),
                                                            )
                                                            .child(
                                                                Button::new(("mp-conf-dismiss", i * 100 + ci))
                                                                    .ghost()
                                                                    .xsmall()
                                                                    .icon(lucide("check"))
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            mount_cmd::dismiss_mount_conflict(&cid_d, &cp);
                                                                            this.refresh_active_mounts(cx);
                                                                        },
                                                                    )),
                                                            )
                                                    },
                                                )),
                                        )
                                    })
                            })),
                    ),
            )
    }
}

pub fn format_human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}
