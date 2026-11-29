use std::collections::{HashMap, HashSet};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme, Disableable as _, Sizable as _, TitleBar, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::config::{
    load_app_config_sync, save_app_config_sync, save_app_settings_sync, AppSettings,
};
use crate::commands::connection;
use crate::commands::editor::{self, DetectedEditor, EditSessionResult};
use crate::commands::types::ConnectionInfo;
use crate::VERSION;

use super::i18n::{Lang, Strings};
use super::menu_bar::{sync_menus_and_tray, MenuBarSnapshot};
use super::models::*;
use super::preview::PreviewModalState;
use super::{apply_theme_mode, lucide, spawn_tokio, MainWindowState};

pub struct MpfmApp {
    pub settings: AppSettings,
    pub lang: Lang,
    pub connections: Vec<ConnectionInfo>,
    pub groups: Vec<DirectoryGroup>,
    pub s3_buckets: HashMap<String, S3BucketCache>,
    pub tabs: Vec<FileTabState>,
    pub active_tab_id: Option<String>,
    pub last_paths: HashMap<String, String>,
    pub configured_editors: Vec<DetectedEditor>,
    pub editor_settings: EditorSettingsV3,
    pub all_active_sessions: Vec<EditSessionResult>,
    pub transfer: Option<TransferState>,
    pub batch_conflict: Option<BatchConflictModalState>,
    pub edit_conflict: Option<EditConflictModalState>,
    pub preview: Option<PreviewModalState>,
    pub search_input: Entity<InputState>,
    pub path_input: Entity<InputState>,
    pub edit_conflict_save_as_input: Entity<InputState>,
    pub _subscriptions: Vec<Subscription>,
}

impl MpfmApp {
    pub fn new(settings: AppSettings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lang = Lang::from_code(&settings.language);
        let s = Strings(lang);

        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(s.search_placeholder())
                .clean_on_escape()
        });
        let path_input = cx.new(|cx| InputState::new(window, cx).placeholder("/"));
        let edit_conflict_save_as_input = cx.new(|cx| InputState::new(window, cx));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &search_input,
            window,
            |this, state, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let q = state.read(cx).value().to_string();
                    this.submit_search(q, window, cx);
                }
                InputEvent::Change => {
                    let q = state.read(cx).value().to_string();
                    if q.is_empty() {
                        if let Some(tab) = this.active_tab() {
                            if tab.is_searching {
                                this.clear_search(window, cx);
                            }
                        }
                    }
                }
                _ => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &path_input,
            window,
            |this, state, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let raw = state.read(cx).value().to_string();
                    this.commit_inline_path_edit(raw, window, cx);
                }
                InputEvent::Blur => {
                    if let Some(tab) = this.active_tab_mut() {
                        tab.path_editing = false;
                        cx.notify();
                    }
                }
                _ => {}
            },
        ));

        let mut app = Self {
            settings,
            lang,
            connections: Vec::new(),
            groups: Vec::new(),
            s3_buckets: HashMap::new(),
            tabs: Vec::new(),
            active_tab_id: None,
            last_paths: HashMap::new(),
            configured_editors: Vec::new(),
            editor_settings: EditorSettingsV3::default(),
            all_active_sessions: Vec::new(),
            transfer: None,
            batch_conflict: None,
            edit_conflict: None,
            preview: None,
            search_input,
            path_input,
            edit_conflict_save_as_input,
            _subscriptions: subscriptions,
        };

        // 初始同步加载配置、编辑器和连接
        app.load_initial_data(window, cx);
        app
    }

    fn load_initial_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 1. 加载编辑器设置与已配置的本地编辑器
        self.load_editor_settings_and_detect();

        // 2. 异步加载连接列表、分组与恢复编辑会话
        let rx_conns = spawn_tokio(async { connection::get_connections().await });
        let rx_sessions = spawn_tokio(async { editor::list_edit_sessions(None).await });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx_conns.recv().await {
                if resp.success {
                    let connections = resp.data.unwrap_or_default();
                    let _ = this.update_in(cx, |app, _window, cx| {
                        app.connections = connections;
                        app.load_groups_from_disk();
                        app.sync_menu_bar_snapshot(cx);
                        cx.notify();
                    });
                }
            }
            if let Ok(resp) = rx_sessions.recv().await {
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

    pub fn load_editor_settings_and_detect(&mut self) {
        let detected = editor::detect_local_editors().data.unwrap_or_default();
        let saved: EditorSettingsV3 = load_app_config_sync("editor-settings")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        // 按保存顺序排列，未在 editor_order 中的附加到末尾
        let mut order_map: HashMap<&str, usize> = HashMap::new();
        for (idx, id) in saved.editor_order.iter().enumerate() {
            order_map.insert(id.as_str(), idx);
        }
        let mut sorted = detected;
        sorted.sort_by_key(|e| order_map.get(e.id.as_str()).copied().unwrap_or(usize::MAX));

        let valid_ids: HashSet<String> = sorted.iter().map(|e| e.id.clone()).collect();
        let default_editor_id = saved
            .default_editor_id
            .filter(|id| valid_ids.contains(id))
            .or_else(|| {
                sorted
                    .iter()
                    .find(|e| e.legacy_default)
                    .map(|e| e.id.clone())
            })
            .or_else(|| sorted.first().map(|e| e.id.clone()));

        let editor_order = sorted.iter().map(|e| e.id.clone()).collect();
        self.configured_editors = sorted;
        self.editor_settings = EditorSettingsV3 {
            version: 3,
            default_editor_id,
            editor_order,
        };
    }

    pub fn save_editor_settings(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.editor_settings) {
            let _ = save_app_config_sync("editor-settings", &json);
        }
    }

    pub fn default_editor_id(&self) -> Option<String> {
        self.editor_settings
            .default_editor_id
            .clone()
            .or_else(|| self.configured_editors.first().map(|e| e.id.clone()))
    }

    pub fn load_groups_from_disk(&mut self) {
        let raw = load_app_config_sync("directories").unwrap_or_default();
        let mut parsed: Vec<DirectoryGroup> = if raw.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(&raw).unwrap_or_default()
        };

        let all_ids: Vec<String> = self.connections.iter().map(|c| c.id.clone()).collect();
        let valid_set: HashSet<&str> = all_ids.iter().map(String::as_str).collect();

        // 清理已删除连接 ID
        for group in &mut parsed {
            group
                .connection_ids
                .retain(|id| valid_set.contains(id.as_str()));
        }

        // 确保 default 分组存在且始终镜像所有连接
        if let Some(default_group) = parsed.iter_mut().find(|g| g.id == "default") {
            default_group.connection_ids = all_ids;
        } else {
            parsed.insert(
                0,
                DirectoryGroup::default_group(Strings(self.lang).default_group_name(), all_ids),
            );
        }

        self.groups = parsed;
    }

    pub fn save_groups_to_disk(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.groups) {
            let _ = save_app_config_sync("directories", &json);
        }
    }

    pub fn sync_tab_sessions(&mut self) {
        for tab in &mut self.tabs {
            tab.active_sessions = self
                .all_active_sessions
                .iter()
                .filter(|s| s.connection_id == tab.connection_id)
                .cloned()
                .collect();
        }
    }

    pub fn sync_menu_bar_snapshot(&self, cx: &mut App) {
        let (has_active_transfer, transfer_summary, transfer_percent) = match &self.transfer {
            Some(t) if !t.completed => {
                let pct = t.percent().round() as u8;
                let summary = format!("{} · {} ({}%)", t.title, t.file_name, pct);
                (true, Some(summary), Some(pct))
            }
            _ => (false, None, None),
        };

        cx.set_global(MenuBarSnapshot {
            lang: self.lang,
            theme_mode: self.settings.theme_mode.clone(),
            close_to_menu_bar: self.settings.close_to_menu_bar,
            connections: self.connections.clone(),
            groups: self.groups.clone(),
            active_sessions: self.all_active_sessions.clone(),
            transfer_summary,
            transfer_percent,
            has_active_transfer,
        });
        sync_menus_and_tray(cx);
    }

    pub fn persist_settings(&self) {
        let _ = save_app_settings_sync(&self.settings);
    }

    pub fn set_language(&mut self, lang: Lang, window: &mut Window, cx: &mut Context<Self>) {
        self.lang = lang;
        self.settings.language = lang.code().to_string();
        self.persist_settings();
        let s = Strings(lang);
        window.set_window_title(s.app_title());
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
    }

    pub fn set_theme_mode(&mut self, mode: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.theme_mode = mode.to_string();
        self.persist_settings();
        apply_theme_mode(mode, Some(window), cx);
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
    }

    pub fn set_close_to_menu_bar(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.close_to_menu_bar = enabled;
        self.persist_settings();
        cx.update_global::<MainWindowState, _>(|state, _| {
            state.close_to_menu_bar = enabled;
        });
        self.sync_menu_bar_snapshot(cx);
        cx.notify();
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.settings.sidebar_collapsed = !self.settings.sidebar_collapsed;
        self.persist_settings();
        cx.notify();
    }

    pub fn connection_by_id(&self, id: &str) -> Option<&ConnectionInfo> {
        self.connections.iter().find(|c| c.id == id)
    }

    pub fn active_tab(&self) -> Option<&FileTabState> {
        let id = self.active_tab_id.as_deref()?;
        self.tabs.iter().find(|t| t.connection_id == id)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut FileTabState> {
        let id = self.active_tab_id.clone()?;
        self.tabs.iter_mut().find(|t| t.connection_id == id)
    }

    pub fn notify_info(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        window.push_notification(Notification::info(msg), cx);
    }

    pub fn notify_success(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        window.push_notification(Notification::success(msg), cx);
    }

    pub fn notify_warning(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        window.push_notification(Notification::warning(msg), cx);
    }

    pub fn notify_error(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        window.push_notification(Notification::error(msg), cx);
    }

    pub fn render_title_bar(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let s = Strings(self.lang);
        let theme = cx.theme();
        let active_conn_label = self
            .active_tab_id
            .as_deref()
            .and_then(|id| self.connection_by_id(id))
            .map(|c| {
                if c.protocol_type == "s3" {
                    if let Some(bucket) = c.config.get("bucket").filter(|b| !b.is_empty()) {
                        return format!("{} · {}", c.name, bucket);
                    }
                }
                format!("{} ({})", c.name, c.protocol_type.to_uppercase())
            });

        let transfer_badge = self.transfer.as_ref().filter(|t| !t.completed).map(|t| {
            let pct = t.percent().round() as u32;
            format!("{} {}%", t.file_name, pct)
        });

        let is_dark = theme.is_dark();
        let sidebar_collapsed = self.settings.sidebar_collapsed;

        TitleBar::new().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .pr_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("titlebar-toggle-sidebar")
                                .ghost()
                                .xsmall()
                                .icon(lucide("panel-left"))
                                .tooltip(if sidebar_collapsed {
                                    s.pick("展开侧边栏 (⌘B)", "Expand Sidebar (⌘B)")
                                } else {
                                    s.pick("折叠侧边栏 (⌘B)", "Collapse Sidebar (⌘B)")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_sidebar(cx);
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("MPFM"),
                        )
                        .when_some(active_conn_label, |el, label| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("/ {}", label)),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when_some(transfer_badge, |el, text| {
                            el.child(
                                div()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(theme.primary.opacity(0.15))
                                    .text_color(theme.primary)
                                    .text_xs()
                                    .child(text),
                            )
                        })
                        .child(
                            Button::new("titlebar-theme-toggle")
                                .ghost()
                                .xsmall()
                                .icon(lucide(if is_dark { "sun" } else { "moon" }))
                                .tooltip(s.theme())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let next = if is_dark { "light" } else { "dark" };
                                    this.set_theme_mode(next, window, cx);
                                })),
                        )
                        .child(
                            Button::new("titlebar-lang-toggle")
                                .ghost()
                                .xsmall()
                                .label(if self.lang == Lang::Zh { "EN" } else { "中" })
                                .tooltip(s.language())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let next = if this.lang == Lang::Zh {
                                        Lang::En
                                    } else {
                                        Lang::Zh
                                    };
                                    this.set_language(next, window, cx);
                                })),
                        )
                        .child(
                            Button::new("titlebar-settings-btn")
                                .ghost()
                                .xsmall()
                                .icon(lucide("settings"))
                                .tooltip(s.settings())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_settings_dialog(window, cx);
                                })),
                        ),
                ),
        )
    }

    pub fn render_status_bar(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);

        let left_info = if let Some(tab) = self.active_tab() {
            let selected = tab.selected_paths.len();
            if selected > 0 {
                match self.lang {
                    Lang::Zh => format!("共 {} 项 · 已选 {} 项", tab.total, selected),
                    Lang::En => format!("{} items · {} selected", tab.total, selected),
                }
            } else {
                match self.lang {
                    Lang::Zh => format!("共 {} 项", tab.total),
                    Lang::En => format!("{} items", tab.total),
                }
            }
        } else {
            match self.lang {
                Lang::Zh => format!("已配置 {} 个存储连接", self.connections.len()),
                Lang::En => format!("{} connections configured", self.connections.len()),
            }
        };

        let edit_count = self.all_active_sessions.len();

        div()
            .h(px(26.0))
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.status_bar)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().flex().items_center().gap_3().child(left_info).when(
                edit_count > 0,
                |el| {
                    el.child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded_sm()
                            .bg(theme.warning.opacity(0.18))
                            .text_color(theme.warning)
                            .child(match self.lang {
                                Lang::Zh => format!("{} 个文件正在外部编辑", edit_count),
                                Lang::En => format!("{} active edit session(s)", edit_count),
                            }),
                    )
                },
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id("statusbar-settings")
                            .cursor_pointer()
                            .hover(|st| st.text_color(theme.foreground))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings_dialog(window, cx);
                            }))
                            .child(s.settings()),
                    )
                    .child(format!("v{} · GPUI", VERSION)),
            )
    }

    fn render_transfer_overlay(
        &self,
        transfer: &TransferState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);
        let pct = transfer.percent();
        let can_cancel = !transfer.completed && transfer.upload_id.is_some();

        let progress_detail = if transfer.total > 0 {
            let mut text = format!(
                "{} / {} ({:.0}%)",
                format_bytes(transfer.transferred),
                format_bytes(transfer.total),
                pct
            );
            if let Some(speed) = transfer.speed_bytes_per_sec() {
                text.push_str(&format!(" · {}/s", format_bytes(speed)));
            }
            text
        } else if let (Some(idx), Some(count)) = (transfer.file_index, transfer.file_count) {
            format!("{} / {}", idx + 1, count)
        } else {
            format!("{:.0}%", pct)
        };

        div()
            .absolute()
            .inset_0()
            .bg(black().opacity(0.45))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(440.0))
                    .p_5()
                    .rounded_lg()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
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
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(transfer.title.clone()),
                            )
                            .when_some(transfer.file_count, |el, count| {
                                let idx = transfer.file_index.map(|i| i + 1).unwrap_or(count);
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{}/{}", idx.min(count), count)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(transfer.file_name.clone()),
                    )
                    .child(Progress::new("transfer-progress-bar").value(pct))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(progress_detail)
                            .child(if transfer.cancelled {
                                s.pick("已取消", "Cancelled").to_string()
                            } else if transfer.completed {
                                s.pick("已完成", "Completed").to_string()
                            } else {
                                s.pick("传输中...", "Transferring...").to_string()
                            }),
                    )
                    .when_some(transfer.error.clone(), |el, err| {
                        el.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(theme.danger.opacity(0.12))
                                .text_color(theme.danger)
                                .text_xs()
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_1()
                            .when(can_cancel, |el| {
                                el.child(
                                    Button::new("cancel-transfer-btn")
                                        .danger()
                                        .small()
                                        .label(s.pick("取消传输", "Cancel Transfer"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.cancel_active_transfer(window, cx);
                                        })),
                                )
                            })
                            .when(transfer.completed, |el| {
                                el.child(
                                    Button::new("close-transfer-btn")
                                        .primary()
                                        .small()
                                        .label(s.close())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.transfer = None;
                                            this.sync_menu_bar_snapshot(cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
    }

    fn render_batch_conflict_overlay(
        &self,
        conflict: &BatchConflictModalState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);

        let conflict_rows: Vec<(usize, BatchUploadPlanItem)> = conflict
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.conflict_exists || item.duplicate_in_batch)
            .map(|(i, item)| (i, item.clone()))
            .collect();

        div()
            .absolute()
            .inset_0()
            .bg(black().opacity(0.45))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(620.0))
                    .max_h(px(520.0))
                    .p_5()
                    .rounded_lg()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(s.pick("批量上传冲突处理", "Batch Upload Conflicts")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(match self.lang {
                                Lang::Zh => format!(
                                    "检测到 {} 个冲突文件（同名目录将强制跳过），请选择处理方式：",
                                    conflict_rows.len()
                                ),
                                Lang::En => format!(
                                    "{} conflict(s) detected (directory conflicts are forced to Skip):",
                                    conflict_rows.len()
                                ),
                            })
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(
                                        Button::new("batch-all-skip")
                                            .xsmall()
                                            .label(s.pick("全部跳过", "Skip All"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(c) = this.batch_conflict.as_mut() {
                                                    for item in &mut c.items {
                                                        if item.conflict_exists || item.duplicate_in_batch {
                                                            item.action = ConflictAction::Skip;
                                                        }
                                                    }
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("batch-all-overwrite")
                                            .xsmall()
                                            .label(s.pick("全部覆盖", "Overwrite All"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(c) = this.batch_conflict.as_mut() {
                                                    for item in &mut c.items {
                                                        if item.conflict_exists && !item.conflict_is_dir {
                                                            item.action = ConflictAction::Overwrite;
                                                        }
                                                    }
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("batch-conflict-list")
                            .flex_1()
                            .max_h(px(300.0))
                            .overflow_y_scroll()
                            .border_1()
                            .border_color(theme.border)
                            .rounded_md()
                            .children(conflict_rows.into_iter().map(|(idx, item)| {
                                let reason = if item.conflict_is_dir {
                                    s.pick("远端存在同名目录", "Remote directory exists")
                                } else if item.duplicate_in_batch {
                                    s.pick("批量队列中文件名重复", "Duplicate in batch")
                                } else {
                                    s.pick("远端已存在同名文件", "Remote file exists")
                                };
                                let locked_skip = item.conflict_is_dir || item.duplicate_in_batch;
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px_3()
                                    .py_2()
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(theme.foreground)
                                                    .child(item.file_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.warning)
                                                    .child(reason),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap_1()
                                            .child(
                                                Button::new(("conflict-skip", idx))
                                                    .xsmall()
                                                    .with_variant(if item.action == ConflictAction::Skip {
                                                        gpui_kit::component::button::ButtonVariant::Primary
                                                    } else {
                                                        gpui_kit::component::button::ButtonVariant::Default
                                                    })
                                                    .label(s.pick("跳过", "Skip"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(c) = this.batch_conflict.as_mut() {
                                                            if let Some(it) = c.items.get_mut(idx) {
                                                                it.action = ConflictAction::Skip;
                                                                cx.notify();
                                                            }
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new(("conflict-overwrite", idx))
                                                    .xsmall()
                                                    .disabled(locked_skip)
                                                    .with_variant(if item.action == ConflictAction::Overwrite {
                                                        gpui_kit::component::button::ButtonVariant::Danger
                                                    } else {
                                                        gpui_kit::component::button::ButtonVariant::Default
                                                    })
                                                    .label(s.pick("覆盖", "Overwrite"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(c) = this.batch_conflict.as_mut() {
                                                            if let Some(it) = c.items.get_mut(idx) {
                                                                it.action = ConflictAction::Overwrite;
                                                                cx.notify();
                                                            }
                                                        }
                                                    })),
                                            ),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("batch-conflict-cancel")
                                    .small()
                                    .label(s.cancel())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.batch_conflict = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("batch-conflict-continue")
                                    .primary()
                                    .small()
                                    .label(s.pick("开始上传", "Start Upload"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(plan) = this.batch_conflict.take() {
                                            this.execute_batch_upload_plan(plan, window, cx);
                                        }
                                    })),
                            ),
                    ),
            )
    }

    fn render_edit_conflict_overlay(
        &self,
        conflict: &EditConflictModalState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);
        let session_id = conflict.session.session_id.clone();
        let err_msg = conflict.session.error.clone().unwrap_or_else(|| {
            s.pick("远端文件已发生变化", "Remote file changed")
                .to_string()
        });

        div()
            .absolute()
            .inset_0()
            .bg(black().opacity(0.45))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(520.0))
                    .p_5()
                    .rounded_lg()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(s.pick("编辑提交冲突", "Edit Commit Conflict")),
                    )
                    .child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(theme.warning.opacity(0.15))
                            .text_color(theme.warning)
                            .text_xs()
                            .child(err_msg),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(s.pick("另存为远端路径：", "Save As Remote Path:")),
                            )
                            .child(Input::new(&self.edit_conflict_save_as_input).small()),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .mt_2()
                            .child(
                                Button::new("edit-conflict-back")
                                    .small()
                                    .label(s.pick("返回", "Back"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.edit_conflict = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("edit-conflict-save-as")
                                    .primary()
                                    .small()
                                    .label(s.pick("另存为", "Save As"))
                                    .on_click(cx.listener({
                                        let sid = session_id.clone();
                                        move |this, _, window, cx| {
                                            let path = this
                                                .edit_conflict_save_as_input
                                                .read(cx)
                                                .value()
                                                .to_string();
                                            this.edit_conflict = None;
                                            this.finish_edit_session_by_id(
                                                sid.clone(),
                                                "saveAs".to_string(),
                                                Some(path),
                                                window,
                                                cx,
                                            );
                                        }
                                    })),
                            )
                            .child(
                                Button::new("edit-conflict-overwrite")
                                    .danger()
                                    .small()
                                    .label(s.pick("强制覆盖远端", "Force Overwrite"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_conflict = None;
                                        this.finish_edit_session_by_id(
                                            session_id.clone(),
                                            "overwrite".to_string(),
                                            None,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
    }
}

impl Render for MpfmApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let transfer = self.transfer.clone();
        let batch_conflict = self.batch_conflict.clone();
        let edit_conflict = self.edit_conflict.clone();
        let preview = self.preview.clone();

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.render_title_bar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.render_sidebar(window, cx))
                    .child(self.render_main_workspace(window, cx)),
            )
            .child(self.render_status_bar(window, cx))
            .when_some(preview, |el, preview_state| {
                el.child(self.render_preview_overlay(&preview_state, window, cx))
            })
            .when_some(batch_conflict, |el, conflict| {
                el.child(self.render_batch_conflict_overlay(&conflict, cx))
            })
            .when_some(edit_conflict, |el, conflict| {
                el.child(self.render_edit_conflict_overlay(&conflict, cx))
            })
            .when_some(transfer, |el, t| {
                el.child(self.render_transfer_overlay(&t, cx))
            })
    }
}
