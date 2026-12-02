use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::config::save_app_settings_sync;
use crate::core::updater::{
    self, InstallOutcome, ReleaseUpdateInfo, UpdateCheckOutcome, DEFAULT_UPDATE_REPO,
};
use crate::VERSION;

use super::app_view::MpfmApp;
use super::i18n::{Lang, Strings};
use super::models::format_bytes;
use super::{app_icon_image, lucide, spawn_tokio};

#[derive(Debug, Clone, Default)]
pub enum AppUpdateState {
    #[default]
    Idle,
    Checking {
        silent: bool,
    },
    UpToDate {
        checked_at: String,
    },
    Available(ReleaseUpdateInfo),
    Downloading {
        info: ReleaseUpdateInfo,
        downloaded: u64,
        total: Option<u64>,
    },
    Installing {
        info: ReleaseUpdateInfo,
    },
    ReadyManual {
        info: ReleaseUpdateInfo,
        path: PathBuf,
        reason: String,
    },
    Error(String),
}

impl MpfmApp {
    pub fn available_update_version(&self) -> Option<&str> {
        match &self.update_state {
            AppUpdateState::Available(info)
            | AppUpdateState::Downloading { info, .. }
            | AppUpdateState::Installing { info }
            | AppUpdateState::ReadyManual { info, .. } => Some(info.latest_version.as_str()),
            _ => None,
        }
    }

    pub fn set_auto_check_updates(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.auto_check_updates = enabled;
        let _ = save_app_settings_sync(&self.settings);
        cx.notify();
    }

    /// 启动后静默检查更新（不弹窗、不打扰，离线失败静默忽略）
    pub fn schedule_startup_update_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings.auto_check_updates {
            return;
        }
        self.update_state = AppUpdateState::Checking { silent: true };

        let rx = spawn_tokio(async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            updater::check_for_updates().await
        });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(result) = rx.recv().await {
                let _ = this.update_in(cx, |app, _window, cx| {
                    // 若用户期间已手动打开或开始下载，不覆盖最新状态
                    if !matches!(app.update_state, AppUpdateState::Checking { silent: true }) {
                        return;
                    }
                    match result {
                        Ok(UpdateCheckOutcome::UpdateAvailable(info)) => {
                            let info = *info;
                            let skipped = app.settings.skipped_update_version.as_deref()
                                == Some(info.latest_version.as_str());
                            if skipped {
                                app.update_state = AppUpdateState::Idle;
                            } else {
                                app.update_state = AppUpdateState::Available(info);
                                app.sync_menu_bar_snapshot(cx);
                            }
                            cx.notify();
                        }
                        Ok(UpdateCheckOutcome::UpToDate { .. }) | Err(_) => {
                            app.update_state = AppUpdateState::Idle;
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
    }

    /// 用户主动触发检查更新（菜单栏 / 设置 / 关于 / 命令面板 / 徽章点击）
    pub fn check_for_updates_manual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_modal_open = true;
        self.edit_sessions_popover_open = false;
        self.command_palette_open = false;
        self.focus_handle.focus(window, cx);

        if matches!(
            self.update_state,
            AppUpdateState::Available(_)
                | AppUpdateState::Downloading { .. }
                | AppUpdateState::Installing { .. }
                | AppUpdateState::ReadyManual { .. }
        ) {
            cx.notify();
            return;
        }

        self.run_update_check_now(window, cx);
    }

    pub fn run_update_check_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_state = AppUpdateState::Checking { silent: false };
        cx.notify();

        let rx = spawn_tokio(async { updater::check_for_updates().await });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(result) = rx.recv().await {
                let _ = this.update_in(cx, |app, _window, cx| {
                    match result {
                        Ok(UpdateCheckOutcome::UpdateAvailable(info)) => {
                            // 手动检查时即使此前跳过该版本，也展示给用户选择
                            app.update_state = AppUpdateState::Available(*info);
                            app.sync_menu_bar_snapshot(cx);
                        }
                        Ok(UpdateCheckOutcome::UpToDate { .. }) => {
                            let checked_at = chrono::Local::now().format("%H:%M:%S").to_string();
                            app.update_state = AppUpdateState::UpToDate { checked_at };
                            app.sync_menu_bar_snapshot(cx);
                        }
                        Err(err) => {
                            app.update_state = AppUpdateState::Error(err);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn skip_update_version(&mut self, version: String, cx: &mut Context<Self>) {
        self.settings.skipped_update_version = Some(version);
        let _ = save_app_settings_sync(&self.settings);
        self.update_state = AppUpdateState::Idle;
        self.update_modal_open = false;
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
    }

    pub fn start_update_download_and_install(
        &mut self,
        info: ReleaseUpdateInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial_total = info
            .asset
            .as_ref()
            .and_then(|a| (a.size > 0).then_some(a.size));
        self.update_state = AppUpdateState::Downloading {
            info: info.clone(),
            downloaded: 0,
            total: initial_total,
        };
        cx.notify();

        let (prog_tx, prog_rx) = async_channel::unbounded::<(u64, Option<u64>)>();
        let info_for_dl = info.clone();

        let dl_rx = spawn_tokio(async move {
            let mut last_reported: u64 = 0;
            updater::download_update_asset(&info_for_dl, |downloaded, total| {
                let reached_end = total.map(|t| downloaded >= t).unwrap_or(false);
                if downloaded == 0
                    || reached_end
                    || downloaded.saturating_sub(last_reported) >= 64 * 1024
                {
                    last_reported = downloaded;
                    let _ = prog_tx.try_send((downloaded, total));
                }
            })
            .await
        });

        // 实时将下载进度刷新到界面
        cx.spawn_in(window, async move |this, cx| {
            while let Ok((downloaded, total)) = prog_rx.recv().await {
                let keep_going = this
                    .update_in(cx, |app, _window, cx| {
                        if let AppUpdateState::Downloading {
                            downloaded: ref mut d,
                            total: ref mut t,
                            ..
                        } = app.update_state
                        {
                            *d = downloaded;
                            if total.is_some() {
                                *t = total;
                            }
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        let info_after_dl = info;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(dl_result) = dl_rx.recv().await else {
                return;
            };
            match dl_result {
                Ok(downloaded) => {
                    let _ = this.update_in(cx, |app, _window, cx| {
                        app.update_state = AppUpdateState::Installing {
                            info: info_after_dl.clone(),
                        };
                        cx.notify();
                    });

                    let install_rx = spawn_tokio(async move {
                        tokio::task::spawn_blocking(move || {
                            updater::install_downloaded_update(&downloaded)
                        })
                        .await
                        .map_err(|e| format!("安装任务异常终止: {}", e))?
                    });

                    if let Ok(install_res) = install_rx.recv().await {
                        let _ = this.update_in(cx, |app, window, cx| match install_res {
                            Ok(InstallOutcome::Restarting) => {
                                Self::notify_success(
                                    Strings(app.lang).pick(
                                        "更新包校验通过，正在自动替换并重启 MPFM...",
                                        "Update verified. Restarting MPFM to apply update...",
                                    ),
                                    window,
                                    cx,
                                );
                                let quit_rx = spawn_tokio(async {
                                    tokio::time::sleep(Duration::from_millis(650)).await;
                                });
                                cx.spawn_in(window, async move |_this, cx| {
                                    let _ = quit_rx.recv().await;
                                    let _ = cx.update(|_window, cx| cx.quit());
                                })
                                .detach();
                            }
                            Ok(InstallOutcome::OpenedInstaller { path, reason }) => {
                                app.update_state = AppUpdateState::ReadyManual {
                                    info: info_after_dl.clone(),
                                    path,
                                    reason,
                                };
                                cx.notify();
                            }
                            Err(err) => {
                                app.update_state = AppUpdateState::Error(err);
                                cx.notify();
                            }
                        });
                    }
                }
                Err(err) => {
                    let _ = this.update_in(cx, |app, _window, cx| {
                        app.update_state = AppUpdateState::Error(err);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub fn render_update_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = Strings(self.lang);
        let can_dismiss = !matches!(self.update_state, AppUpdateState::Installing { .. });
        let releases_page_url = format!("https://github.com/{DEFAULT_UPDATE_REPO}/releases");

        div()
            .id("update-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.45))
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_click(cx.listener(move |this, _, _, cx| {
                if can_dismiss {
                    this.update_modal_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("update-modal-card")
                    .w(px(540.0))
                    .max_h(px(560.0))
                    .rounded_xl()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_2xl()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    // 头部
                    .child(
                        div()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.65))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        img(app_icon_image())
                                            .size(px(36.0))
                                            .rounded_lg()
                                            .object_fit(ObjectFit::Contain),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.foreground)
                                                    .child(s.pick("软件更新", "Software Update")),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!(
                                                        "{}: v{}",
                                                        s.pick("当前版本", "Current version"),
                                                        VERSION
                                                    )),
                                            ),
                                    ),
                            )
                            .when(can_dismiss, |el| {
                                el.child(
                                    Button::new("update-modal-close")
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("x"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.update_modal_open = false;
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    // 主内容区
                    .child(self.render_update_modal_body(&theme, &releases_page_url, cx)),
            )
    }

    fn render_update_modal_body(
        &self,
        theme: &gpui_kit::component::Theme,
        releases_page_url: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = Strings(self.lang);

        match &self.update_state {
            AppUpdateState::Idle | AppUpdateState::Checking { .. } => div()
                .p_6()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .child(lucide("refresh-cw").large().text_color(theme.primary))
                .child(div().text_sm().text_color(theme.foreground).child(s.pick(
                    "正在检查 GitHub Releases 最新版本...",
                    "Checking GitHub Releases for updates...",
                )))
                .into_any_element(),

            AppUpdateState::UpToDate { checked_at } => div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .p_6()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .child(lucide("circle-check").large().text_color(theme.success))
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(s.pick("当前已是最新版本", "You're up to date")),
                        )
                        .child(div().text_xs().text_color(theme.muted_foreground).child(
                            match self.lang {
                                Lang::Zh => format!(
                                    "MPFM v{} 已是最新正式版 · 检查于 {}",
                                    VERSION, checked_at
                                ),
                                Lang::En => format!(
                                    "MPFM v{} is the latest release · checked at {}",
                                    VERSION, checked_at
                                ),
                            },
                        )),
                )
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.65))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("update-recheck-btn")
                                .small()
                                .icon(lucide("refresh-cw"))
                                .label(s.pick("重新检查", "Check Again"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_update_check_now(window, cx);
                                })),
                        )
                        .child(
                            Button::new("update-uptodate-close")
                                .primary()
                                .small()
                                .label(s.close())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.update_modal_open = false;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),

            AppUpdateState::Available(info) => {
                let info_dl = info.clone();
                let skip_ver = info.latest_version.clone();
                let html_url = info.html_url.clone();
                let html_url_fallback = info.html_url.clone();
                let has_asset = info.asset.is_some();
                let asset_meta = info.asset.as_ref().map(|a| {
                    if a.size > 0 {
                        format!("{} ({})", a.name, format_bytes(a.size))
                    } else {
                        a.name.clone()
                    }
                });
                let published = info
                    .published_at
                    .as_deref()
                    .and_then(|s| s.get(0..10))
                    .map(|d| d.to_string());
                let notes_lines: Vec<String> = if info.release_notes.trim().is_empty() {
                    vec![s
                        .pick(
                            "该版本暂无更新日志。",
                            "No release notes provided for this version.",
                        )
                        .to_string()]
                } else {
                    info.release_notes.lines().map(|l| l.to_string()).collect()
                };

                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_3()
                            // 版本号对比条
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py(px(2.0))
                                                    .rounded_full()
                                                    .bg(theme.primary.opacity(0.14))
                                                    .text_color(theme.primary)
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(format!(
                                                        "v{} → v{}",
                                                        info.current_version, info.latest_version
                                                    )),
                                            )
                                            .when_some(published, |el, date| {
                                                el.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child(date),
                                                )
                                            }),
                                    )
                                    .when(info.checksums_url.is_some(), |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .px_2()
                                                .py(px(2.0))
                                                .rounded_full()
                                                .bg(theme.success.opacity(0.14))
                                                .text_color(theme.success)
                                                .text_size(px(11.0))
                                                .child(lucide("shield-check").xsmall())
                                                .child("SHA-256"),
                                        )
                                    }),
                            )
                            // 安装包信息
                            .when_some(asset_meta, |el, meta| {
                                el.child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .rounded_lg()
                                        .bg(theme.muted.opacity(0.5))
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .child(
                                            lucide("package")
                                                .xsmall()
                                                .text_color(theme.muted_foreground),
                                        )
                                        .child(
                                            div()
                                                .font_family(theme.mono_font_family.clone())
                                                .truncate()
                                                .child(meta),
                                        ),
                                )
                            })
                            // 更新日志滚动区
                            .child(
                                div()
                                    .id("update-notes-scroll")
                                    .h(px(220.0))
                                    .rounded_lg()
                                    .border_1()
                                    .border_color(theme.border.opacity(0.75))
                                    .bg(theme.sidebar)
                                    .overflow_y_scrollbar()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_shrink_0()
                                            .p_3()
                                            .gap(px(4.0))
                                            .children(notes_lines.into_iter().map(|line| {
                                                let trimmed = line.trim_start();
                                                let is_heading = trimmed.starts_with('#');
                                                let display = if is_heading {
                                                    trimmed
                                                        .trim_start_matches('#')
                                                        .trim()
                                                        .to_string()
                                                } else {
                                                    line
                                                };
                                                div()
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .font_weight(if is_heading {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::NORMAL
                                                    })
                                                    .text_color(if is_heading {
                                                        theme.foreground
                                                    } else {
                                                        theme.muted_foreground
                                                    })
                                                    .child(if display.is_empty() {
                                                        " ".to_string()
                                                    } else {
                                                        display
                                                    })
                                            })),
                                    ),
                            ),
                    )
                    // 底部操作区
                    .child(
                        div()
                            .px_4()
                            .py_3()
                            .border_t_1()
                            .border_color(theme.border.opacity(0.65))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("update-skip-btn")
                                            .ghost()
                                            .xsmall()
                                            .label(s.pick("跳过此版本", "Skip Version"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.skip_update_version(skip_ver.clone(), cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("update-github-btn")
                                            .ghost()
                                            .xsmall()
                                            .icon(lucide("external-link"))
                                            .label("GitHub")
                                            .on_click(move |_, _, cx| {
                                                cx.open_url(&html_url);
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("update-later-btn")
                                            .small()
                                            .label(s.pick("稍后提醒", "Later"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.update_modal_open = false;
                                                cx.notify();
                                            })),
                                    )
                                    .when(has_asset, |el| {
                                        let info_btn = info_dl.clone();
                                        el.child(
                                            Button::new("update-download-btn")
                                                .primary()
                                                .small()
                                                .icon(lucide("download"))
                                                .label(
                                                    s.pick("立即下载并更新", "Download & Update"),
                                                )
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.start_update_download_and_install(
                                                            info_btn.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                    })
                                    .when(!has_asset, |el| {
                                        el.child(
                                            Button::new("update-manual-github-btn")
                                                .primary()
                                                .small()
                                                .icon(lucide("external-link"))
                                                .label(
                                                    s.pick(
                                                        "前往 GitHub 下载",
                                                        "Download on GitHub",
                                                    ),
                                                )
                                                .on_click(move |_, _, cx| {
                                                    cx.open_url(&html_url_fallback);
                                                }),
                                        )
                                    }),
                            ),
                    )
                    .into_any_element()
            }

            AppUpdateState::Downloading {
                info,
                downloaded,
                total,
            } => {
                let pct = match total {
                    Some(t) if *t > 0 => {
                        ((*downloaded as f64 / *t as f64) * 100.0).min(100.0) as f32
                    }
                    _ => 0.0,
                };
                let status_text = match total {
                    Some(t) if *t > 0 => format!(
                        "{} / {} ({:.0}%)",
                        format_bytes(*downloaded),
                        format_bytes(*t),
                        pct
                    ),
                    _ => format_bytes(*downloaded),
                };

                div()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(match self.lang {
                                        Lang::Zh => format!("正在下载 MPFM v{}...", info.latest_version),
                                        Lang::En => format!("Downloading MPFM v{}...", info.latest_version),
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(status_text),
                            ),
                    )
                    .child(Progress::new("update-download-progress").value(pct))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(s.pick(
                                "下载完成后将自动校验 SHA-256 并启动更新，您可以先隐藏此窗口继续使用。",
                                "SHA-256 will be verified automatically after download. You may hide this dialog while downloading.",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .pt_2()
                            .child(
                                Button::new("update-bg-btn")
                                    .small()
                                    .label(s.pick("后台下载", "Hide"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.update_modal_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element()
            }

            AppUpdateState::Installing { info } => div()
                .p_6()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .child(lucide("rocket").large().text_color(theme.primary))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(match self.lang {
                            Lang::Zh => {
                                format!("正在安装 MPFM v{} 并准备重启...", info.latest_version)
                            }
                            Lang::En => format!(
                                "Installing MPFM v{} and preparing restart...",
                                info.latest_version
                            ),
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(s.pick(
                            "请稍候，完成后将自动重新打开应用。",
                            "Please wait, the app will relaunch automatically.",
                        )),
                )
                .into_any_element(),

            AppUpdateState::ReadyManual { info, path, reason } => {
                let reveal_path = path.clone();
                let path_str = path.display().to_string();
                let reason_text = reason.clone();
                let latest_ver = info.latest_version.clone();

                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .p_5()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(lucide("circle-check").small().text_color(theme.success))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(match self.lang {
                                                Lang::Zh => {
                                                    format!("MPFM v{} 安装包已下载完成", latest_ver)
                                                }
                                                Lang::En => format!(
                                                    "MPFM v{} installer downloaded",
                                                    latest_ver
                                                ),
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(reason_text),
                            )
                            .child(
                                div()
                                    .p_2()
                                    .rounded_md()
                                    .bg(theme.muted.opacity(0.6))
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(path_str),
                            ),
                    )
                    .child(
                        div()
                            .px_4()
                            .py_3()
                            .border_t_1()
                            .border_color(theme.border.opacity(0.65))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("update-reveal-btn")
                                    .small()
                                    .icon(lucide("folder-open"))
                                    .label(s.pick("显示安装包位置", "Reveal Installer"))
                                    .on_click(move |_, _, cx| {
                                        cx.reveal_path(&reveal_path);
                                    }),
                            )
                            .child(
                                Button::new("update-manual-close")
                                    .primary()
                                    .small()
                                    .label(s.close())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.update_modal_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element()
            }

            AppUpdateState::Error(err) => {
                let err_msg = err.clone();
                let url = releases_page_url.to_string();

                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .p_5()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .child(lucide("triangle-alert").large().text_color(theme.danger))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(s.pick("检查或更新失败", "Update failed")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_center()
                                    .text_color(theme.danger)
                                    .child(err_msg),
                            ),
                    )
                    .child(
                        div()
                            .px_4()
                            .py_3()
                            .border_t_1()
                            .border_color(theme.border.opacity(0.65))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Button::new("update-err-github")
                                    .ghost()
                                    .small()
                                    .icon(lucide("external-link"))
                                    .label(s.pick("前往 GitHub Releases", "Open GitHub Releases"))
                                    .on_click(move |_, _, cx| {
                                        cx.open_url(&url);
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        Button::new("update-err-retry")
                                            .small()
                                            .icon(lucide("refresh-cw"))
                                            .label(s.pick("重试", "Retry"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.run_update_check_now(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("update-err-close")
                                            .primary()
                                            .small()
                                            .label(s.close())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.update_modal_open = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
        }
    }
}
