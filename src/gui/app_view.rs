use std::collections::{HashMap, HashSet};

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme, Disableable as _, Sizable as _, TitleBar, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::config::{
    load_app_config_sync, save_app_config_sync, save_app_settings_sync, AppSettings,
};
use crate::commands::connection;
use crate::commands::editor::{self, DetectedEditor, EditSessionResult};
use crate::commands::types::ConnectionInfo;
use crate::mount::types::{ActiveMountInfo, MountStatus};

use super::i18n::{Lang, Strings};
use super::menu_bar::{sync_menus_and_tray, MenuBarSnapshot};
use super::models::*;
use super::preview::PreviewModalState;
use super::sidebar::protocol_icon_and_color;
use super::updater_ui::AppUpdateState;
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
    pub active_mounts: Vec<ActiveMountInfo>,
    pub transfers: Vec<TransferState>,
    pub transfer_dock_open: bool,
    pub batch_conflict: Option<BatchConflictModalState>,
    pub edit_conflict: Option<EditConflictModalState>,
    pub preview: Option<PreviewModalState>,
    pub update_state: AppUpdateState,
    pub update_modal_open: bool,
    pub edit_sessions_popover_open: bool,
    pub mounts_popover_open: bool,
    pub command_palette_open: bool,
    pub focus_handle: FocusHandle,
    pub command_palette_input: Entity<InputState>,
    pub sidebar_filter_input: Entity<InputState>,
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
        let sidebar_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(s.pick("筛选连接...", "Filter connections..."))
                .clean_on_escape()
        });
        let command_palette_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(s.pick(
                "搜索连接、编辑会话或快捷命令...",
                "Search connections, sessions, or commands...",
            ))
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
            &sidebar_filter_input,
            window,
            |_this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &command_palette_input,
            window,
            |this, state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let q = state.read(cx).value().trim().to_lowercase();
                    if let Some(conn) = this
                        .connections
                        .iter()
                        .find(|c| {
                            q.is_empty()
                                || c.name.to_lowercase().contains(&q)
                                || c.protocol_type.to_lowercase().contains(&q)
                                || c.config
                                    .get("bucket")
                                    .map(|b| b.to_lowercase().contains(&q))
                                    .unwrap_or(false)
                        })
                        .cloned()
                    {
                        this.command_palette_open = false;
                        this.select_or_open_connection(&conn.id, window, cx);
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

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        // 窗口级按键拦截：在 GPUI 焦点路径与 KeyBinding 之前运行，确保 Esc 关闭自定义浮层/预览
        // 以及预览弹窗快捷键在任何焦点状态（包括焦点丢失、点击按钮、滚动容器内）下都 100% 生效。
        let weak_self = cx.entity().downgrade();
        subscriptions.push(cx.intercept_keystrokes(move |event, window, cx| {
            let Some(entity) = weak_self.upgrade() else {
                return;
            };
            let is_main_window = cx
                .try_global::<MainWindowState>()
                .and_then(|s| s.window)
                .map(|h| h == window.window_handle())
                .unwrap_or(true);
            if !is_main_window {
                return;
            }
            // 若当前有 gpui-component 原生 Dialog（设置/关于/新增连接/删除确认等），
            // 交给 Dialog 及其内部的 Select / PopupMenu / Input 优先处理。
            if window.has_active_dialog(cx) {
                return;
            }
            let handled = entity.update(cx, |app, cx| {
                app.handle_intercepted_keystroke(&event.keystroke, &event.context_stack, window, cx)
            });
            if handled {
                cx.stop_propagation();
            }
        }));

        // 兜底监听：若 gpui-component Dialog 打开时焦点意外移出（例如点击了标题栏），
        // 导致 Esc 未被 Dialog 自身消费，则由观察器直接关闭顶层 Dialog。
        subscriptions.push(cx.observe_keystrokes(|_this, event, window, cx| {
            let is_main_window = cx
                .try_global::<MainWindowState>()
                .and_then(|s| s.window)
                .map(|h| h == window.window_handle())
                .unwrap_or(true);
            if !is_main_window {
                return;
            }
            let mods = &event.keystroke.modifiers;
            let no_mods =
                !mods.platform && !mods.control && !mods.alt && !mods.shift && !mods.function;
            if event.action.is_none()
                && no_mods
                && event.keystroke.key.eq_ignore_ascii_case("escape")
                && window.has_active_dialog(cx)
            {
                window.close_dialog(cx);
            }
        }));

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
            active_mounts: crate::commands::mount::list_active_mounts(),
            transfers: Vec::new(),
            transfer_dock_open: false,
            batch_conflict: None,
            edit_conflict: None,
            preview: None,
            update_state: AppUpdateState::Idle,
            update_modal_open: false,
            edit_sessions_popover_open: false,
            mounts_popover_open: false,
            command_palette_open: false,
            focus_handle,
            command_palette_input,
            sidebar_filter_input,
            search_input,
            path_input,
            edit_conflict_save_as_input,
            _subscriptions: subscriptions,
        };

        app.load_initial_data(window, cx);
        app.start_mount_metrics_poller(window, cx);
        app.schedule_startup_update_check(window, cx);
        app
    }

    pub fn has_any_overlay_open(&self) -> bool {
        self.command_palette_open
            || self.edit_sessions_popover_open
            || self.mounts_popover_open
            || self.update_modal_open
            || self.preview.is_some()
            || self.batch_conflict.is_some()
            || self.edit_conflict.is_some()
            || self.active_tab().map(|t| t.path_editing).unwrap_or(false)
    }

    pub fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette_open = !self.command_palette_open;
        if self.command_palette_open {
            self.edit_sessions_popover_open = false;
            self.mounts_popover_open = false;
            self.command_palette_input.update(cx, |s, cx| {
                s.set_value("", window, cx);
                s.focus(window, cx);
            });
        } else {
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    pub fn toggle_edit_sessions_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_sessions_popover_open = !self.edit_sessions_popover_open;
        if self.edit_sessions_popover_open {
            self.command_palette_open = false;
            self.mounts_popover_open = false;
            self.focus_handle.focus(window, cx);
            // 打开面板时刷新一次最新外部编辑状态（检测是否已保存修改）
            self.refresh_edit_sessions_async(None, window, cx);
        }
        cx.notify();
    }

    pub fn close_top_overlay(&mut self, cx: &mut Context<Self>) {
        if self.command_palette_open {
            self.command_palette_open = false;
            cx.notify();
        } else if self.mounts_popover_open {
            self.mounts_popover_open = false;
            cx.notify();
        } else if self.edit_sessions_popover_open {
            self.edit_sessions_popover_open = false;
            cx.notify();
        } else if self.update_modal_open {
            if !matches!(self.update_state, AppUpdateState::Installing { .. }) {
                self.update_modal_open = false;
                cx.notify();
            }
        } else if self.preview.is_some() {
            self.preview = None;
            cx.notify();
        } else if self.batch_conflict.is_some() {
            self.batch_conflict = None;
            cx.notify();
        } else if self.edit_conflict.is_some() {
            self.edit_conflict = None;
            cx.notify();
        } else if let Some(tab) = self.active_tab_mut() {
            if tab.path_editing {
                tab.path_editing = false;
                cx.notify();
            }
        }
    }

    fn handle_intercepted_keystroke(
        &mut self,
        keystroke: &Keystroke,
        context_stack: &[KeyContext],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = &keystroke.modifiers;
        let no_mods = !mods.platform && !mods.control && !mods.alt && !mods.shift && !mods.function;

        if no_mods && keystroke.key.eq_ignore_ascii_case("escape") && self.has_any_overlay_open() {
            self.close_top_overlay(cx);
            self.focus_handle.focus(window, cx);
            return true;
        }

        if self.preview.is_some()
            && !self.command_palette_open
            && !self.edit_sessions_popover_open
            && !self.update_modal_open
            && self.handle_preview_keystroke(keystroke, window, cx)
        {
            return true;
        }

        // 浏览器风格 Backspace（后退）/ Shift+Backspace（前进）：
        // 仅在无浮层、且当前焦点不在输入框或下拉菜单内时触发，绝不影响输入删字。
        if !self.has_any_overlay_open() && keystroke.key.eq_ignore_ascii_case("backspace") {
            let in_interactive_control = context_stack.iter().any(|ctx| {
                ctx.contains("Input")
                    || ctx.contains("Dialog")
                    || ctx.contains("PopupMenu")
                    || ctx.contains("Select")
                    || ctx.contains("Combobox")
            });
            if !in_interactive_control
                && !mods.platform
                && !mods.control
                && !mods.alt
                && !mods.function
            {
                if mods.shift {
                    self.navigate_active_tab_forward(window, cx);
                } else {
                    self.navigate_active_tab_back(window, cx);
                }
                return true;
            }
        }

        false
    }

    fn load_initial_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_editor_settings_and_detect();

        let rx_conns = spawn_tokio(async { connection::get_connections().await });
        let rx_sessions = spawn_tokio(async { editor::list_edit_sessions(None).await });

        cx.spawn_in(window, async move |this, cx| {
            if let Ok(resp) = rx_conns.recv().await {
                if resp.success {
                    let connections = resp.data.unwrap_or_default();
                    let _ = this.update_in(cx, |app, window, cx| {
                        app.connections = connections;
                        app.load_groups_from_disk();
                        app.sync_menu_bar_snapshot(cx);
                        app.auto_mount_configured_connections(window, cx);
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

        for group in &mut parsed {
            group
                .connection_ids
                .retain(|id| valid_set.contains(id.as_str()));
        }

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
        let active_transfers: Vec<&TransferState> =
            self.transfers.iter().filter(|t| t.is_active()).collect();
        let (has_active_transfer, transfer_summary, transfer_menu_label, transfer_percent) =
            if active_transfers.is_empty() {
                (false, None, None, None)
            } else if active_transfers.len() == 1 {
                let t = active_transfers[0];
                let pct = t.percent().round() as u8;
                let summary = format!("{} · {} ({}%)", t.title, t.file_name, pct);
                let stable_label = format!("{} · {}", t.title, t.file_name);
                (true, Some(summary), Some(stable_label), Some(pct))
            } else {
                let avg_pct = (active_transfers
                    .iter()
                    .map(|t| t.percent() as f64)
                    .sum::<f64>()
                    / active_transfers.len() as f64)
                    .round() as u8;
                let summary = match self.lang {
                    Lang::Zh => {
                        format!("{} 个传输任务进行中 ({}%)", active_transfers.len(), avg_pct)
                    }
                    Lang::En => {
                        format!("{} active transfers ({}%)", active_transfers.len(), avg_pct)
                    }
                };
                let stable_label = match self.lang {
                    Lang::Zh => format!("{} 个传输任务进行中...", active_transfers.len()),
                    Lang::En => format!("{} active transfers...", active_transfers.len()),
                };
                (true, Some(summary), Some(stable_label), Some(avg_pct))
            };

        cx.set_global(MenuBarSnapshot {
            lang: self.lang,
            theme_mode: self.settings.theme_mode.clone(),
            close_to_menu_bar: self.settings.close_to_menu_bar,
            connections: self.connections.clone(),
            groups: self.groups.clone(),
            active_sessions: self.all_active_sessions.clone(),
            active_mounts: self.active_mounts.clone(),
            transfer_summary,
            transfer_menu_label,
            transfer_percent,
            has_active_transfer,
            available_update: self.available_update_version().map(str::to_string),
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

    /// Codex / Linear 风格集成式顶部栏：左侧品牌与侧边栏开关 + 居中 `⌘K` 快捷命令胶囊 + 右侧状态与工具
    pub fn render_title_bar(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let s = Strings(self.lang);
        let theme = cx.theme();
        let active_conn = self
            .active_tab_id
            .as_deref()
            .and_then(|id| self.connection_by_id(id));

        let active_conn_badge = active_conn.map(|c| {
            let label = if c.protocol_type == "s3" {
                if let Some(bucket) = c.config.get("bucket").filter(|b| !b.is_empty()) {
                    format!("{} · {}", c.name, bucket)
                } else {
                    c.name.clone()
                }
            } else {
                c.name.clone()
            };
            let (_, color) = protocol_icon_and_color(&c.protocol_type, theme);
            (label, color)
        });

        let active_transfers: Vec<&TransferState> =
            self.transfers.iter().filter(|t| t.is_active()).collect();
        let transfer_pill: Option<(String, bool)> = if !active_transfers.is_empty() {
            let label = if active_transfers.len() == 1 {
                let t = active_transfers[0];
                let pct = t.percent().round() as u32;
                if let Some(spd) = t.speed_bytes_per_sec() {
                    format!("{}% · {}/s", pct, format_bytes(spd))
                } else {
                    format!("{} · {}%", t.file_name, pct)
                }
            } else {
                let avg_pct = (active_transfers
                    .iter()
                    .map(|t| t.percent() as f64)
                    .sum::<f64>()
                    / active_transfers.len() as f64)
                    .round() as u32;
                match self.lang {
                    Lang::Zh => format!("{} 传输中 · {}%", active_transfers.len(), avg_pct),
                    Lang::En => format!("{} active · {}%", active_transfers.len(), avg_pct),
                }
            };
            Some((label, true))
        } else if !self.transfers.is_empty() {
            let label = match self.lang {
                Lang::Zh => format!("传输 ({})", self.transfers.len()),
                Lang::En => format!("Transfers ({})", self.transfers.len()),
            };
            Some((label, false))
        } else {
            None
        };

        let is_dark = theme.is_dark();
        let sidebar_collapsed = self.settings.sidebar_collapsed;
        let active_edit_count = self.all_active_sessions.len();

        let update_badge: Option<String> = match &self.update_state {
            AppUpdateState::Available(info) | AppUpdateState::ReadyManual { info, .. } => {
                Some(match self.lang {
                    Lang::Zh => format!("升级 v{}", info.latest_version),
                    Lang::En => format!("Update v{}", info.latest_version),
                })
            }
            AppUpdateState::Downloading {
                downloaded, total, ..
            } => {
                let pct = match total {
                    Some(t) if *t > 0 => ((*downloaded as f64 / *t as f64) * 100.0).min(100.0),
                    _ => 0.0,
                };
                Some(match self.lang {
                    Lang::Zh => format!("下载更新 {:.0}%", pct),
                    Lang::En => format!("Updating {:.0}%", pct),
                })
            }
            AppUpdateState::Installing { .. } => {
                Some(s.pick("正在安装更新...", "Installing...").to_string())
            }
            _ => None,
        };

        TitleBar::new().h(px(38.0)).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .pr_3()
                // 左侧：侧边栏开关 + 品牌图标 + 当前连接胶囊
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
                            img(super::app_icon_image())
                                .size(px(18.0))
                                .rounded_sm()
                                .object_fit(ObjectFit::Contain),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("MPFM"),
                        )
                        .when_some(active_conn_badge, |el, (label, dot_color)| {
                            el.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(theme.muted.opacity(0.65))
                                    .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                                    .child(
                                        div()
                                            .max_w(px(180.0))
                                            .text_xs()
                                            .text_color(theme.foreground.opacity(0.85))
                                            .truncate()
                                            .child(label),
                                    ),
                            )
                        }),
                )
                // 居中：Codex / Raycast 风格 ⌘K 快速切换与命令面板入口
                .child(
                    div()
                        .id("titlebar-cmd-k-trigger")
                        .w(px(280.0))
                        .h(px(26.0))
                        .px_3()
                        .rounded_lg()
                        .bg(theme.muted.opacity(0.55))
                        .border_1()
                        .border_color(theme.border.opacity(0.65))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .hover(|st| st.bg(theme.muted.opacity(0.9)).border_color(theme.border))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_command_palette(window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(lucide("search").xsmall().text_color(theme.muted_foreground))
                                .child(div().text_xs().text_color(theme.muted_foreground).child(
                                    s.pick(
                                        "快速切换连接或命令...",
                                        "Jump to connection or command...",
                                    ),
                                )),
                        )
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(theme.background.opacity(0.8))
                                .border_1()
                                .border_color(theme.border.opacity(0.6))
                                .text_color(theme.muted_foreground)
                                .text_size(px(10.0))
                                .child("⌘K"),
                        ),
                )
                // 右侧：编辑中提示 + 传输状态 + 升级按钮 + 主题 + 语言 + 设置
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(active_edit_count > 0, |el| {
                            let badge_label = if active_edit_count == 1 {
                                let fname = &self.all_active_sessions[0].file_name;
                                match self.lang {
                                    Lang::Zh => format!("编辑中 · {}", fname),
                                    Lang::En => format!("Editing · {}", fname),
                                }
                            } else {
                                match self.lang {
                                    Lang::Zh => format!("{} 个文件编辑中", active_edit_count),
                                    Lang::En => format!("{} files editing", active_edit_count),
                                }
                            };
                            let tooltip_list = self
                                .all_active_sessions
                                .iter()
                                .map(|sess| {
                                    let conn_name = self
                                        .connection_by_id(&sess.connection_id)
                                        .map(|c| c.name.as_str())
                                        .unwrap_or(&sess.connection_id);
                                    format!(
                                        "{} ({} · {})",
                                        sess.file_name, conn_name, sess.remote_path
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n");
                            el.child(
                                Button::new("titlebar-active-edits")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide("pencil").text_color(theme.warning))
                                    .label(badge_label)
                                    .tooltip(tooltip_list)
                                    .bg(theme.warning.opacity(0.14))
                                    .text_color(theme.warning)
                                    .rounded_full()
                                    .max_w(px(210.0))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_edit_sessions_popover(window, cx);
                                    })),
                            )
                        })
                        .when(!self.active_mounts.is_empty(), |el| {
                            let count = self.active_mounts.len();
                            let syncing = self
                                .active_mounts
                                .iter()
                                .any(|m| matches!(m.status, MountStatus::Syncing));
                            let degraded = self.active_mounts.iter().any(|m| {
                                matches!(m.status, MountStatus::Degraded | MountStatus::Error)
                            });
                            let pill_color = if degraded {
                                theme.danger
                            } else if syncing {
                                theme.warning
                            } else {
                                theme.success
                            };
                            let label = match self.lang {
                                Lang::Zh => {
                                    if syncing {
                                        format!("{} 已挂载 · 同步中", count)
                                    } else {
                                        format!("{} 已挂载", count)
                                    }
                                }
                                Lang::En => {
                                    if syncing {
                                        format!("{} Mounted · Syncing", count)
                                    } else {
                                        format!("{} Mounted", count)
                                    }
                                }
                            };
                            let tip = self
                                .active_mounts
                                .iter()
                                .map(|m| {
                                    format!(
                                        "{} [{}] → {}",
                                        m.connection_name,
                                        if m.read_only { "RO" } else { "RW" },
                                        m.mount_point.display()
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n");
                            el.child(
                                Button::new("titlebar-active-mounts")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide("hard-drive").text_color(pill_color))
                                    .label(label)
                                    .tooltip(tip)
                                    .bg(pill_color.opacity(0.14))
                                    .text_color(pill_color)
                                    .rounded_full()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_mounts_popover(window, cx);
                                    })),
                            )
                        })
                        .when_some(transfer_pill, |el, (text, is_active)| {
                            let pill_color = if is_active {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            };
                            let icon_name = if is_active {
                                match self
                                    .transfers
                                    .iter()
                                    .find(|t| t.is_active())
                                    .map(|t| t.kind)
                                {
                                    Some(TransferKind::Download) => "download",
                                    Some(TransferKind::Copy) => "copy",
                                    _ => "upload",
                                }
                            } else {
                                "circle-check"
                            };
                            el.child(
                                Button::new("titlebar-transfers-btn")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide(icon_name).text_color(pill_color))
                                    .label(text)
                                    .tooltip(s.pick("展开 / 收起传输队列", "Toggle Transfer Queue"))
                                    .bg(pill_color.opacity(0.14))
                                    .text_color(pill_color)
                                    .rounded_full()
                                    .max_w(px(200.0))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.transfer_dock_open = !this.transfer_dock_open;
                                        cx.notify();
                                    })),
                            )
                        })
                        .when_some(update_badge, |el, text| {
                            el.child(
                                Button::new("titlebar-update-btn")
                                    .primary()
                                    .xsmall()
                                    .icon(lucide("circle-arrow-up"))
                                    .label(text)
                                    .tooltip(s.pick(
                                        "发现新版本，点击查看并升级",
                                        "New version available — click to update",
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.check_for_updates_manual(window, cx);
                                    })),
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

    /// 右上角“编辑中”弹窗面板：清晰列出所有外部编辑会话（文件名、连接、完整远端路径、编辑器、定位/重新打开/完成上传/放弃）
    fn render_edit_sessions_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = Strings(self.lang);
        let sessions = self.all_active_sessions.clone();

        div()
            .id("edit-sessions-popover-backdrop")
            .absolute()
            .inset_0()
            .on_click(cx.listener(|this, _, _, cx| {
                this.edit_sessions_popover_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .id("edit-sessions-popover-card")
                    .absolute()
                    .top(px(42.0))
                    .right(px(16.0))
                    .w(px(460.0))
                    .max_h(px(460.0))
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
                                    .gap_2()
                                    .child(lucide("pencil").xsmall().text_color(theme.warning))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(match self.lang {
                                                Lang::Zh => {
                                                    format!("正在编辑的文件 ({})", sessions.len())
                                                }
                                                Lang::En => {
                                                    format!(
                                                        "Active Edit Sessions ({})",
                                                        sessions.len()
                                                    )
                                                }
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded_sm()
                                            .bg(theme.muted)
                                            .text_size(px(10.0))
                                            .text_color(theme.muted_foreground)
                                            .child("⇧⌘E"),
                                    )
                                    .child(
                                        Button::new("edit-popover-close")
                                            .ghost()
                                            .xsmall()
                                            .icon(lucide("x"))
                                            .tooltip(s.pick("关闭 (Esc)", "Close (Esc)"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.edit_sessions_popover_open = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    // 内容列表
                    .child(if sessions.is_empty() {
                        div()
                            .p_6()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(
                                s.pick("当前没有进行中的外部编辑会话", "No active edit sessions"),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .id("edit-sessions-popover-scroll")
                            .flex_1()
                            .max_h(px(390.0))
                            .overflow_y_scrollbar()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_shrink_0()
                                    .p_2()
                                    .gap_2()
                                    .children(sessions.into_iter().enumerate().map(
                                        |(idx, sess)| {
                                            let conn_info =
                                                self.connection_by_id(&sess.connection_id);
                                            let conn_label = conn_info
                                                .map(|c| {
                                                    format!(
                                                        "[{}] {}",
                                                        c.protocol_type.to_uppercase(),
                                                        c.name
                                                    )
                                                })
                                                .unwrap_or_else(|| sess.connection_id.clone());
                                            let cid_jump = sess.connection_id.clone();
                                            let rp_jump = sess.remote_path.clone();
                                            let sid_reopen = sess.session_id.clone();
                                            let sid_finish = sess.session_id.clone();
                                            let sid_abandon = sess.session_id.clone();

                                            div()
                                        .id(("edit-sess-card", idx))
                                        .flex_shrink_0()
                                        .p_3()
                                        .rounded_lg()
                                        .bg(theme.sidebar)
                                        .border_1()
                                        .border_color(theme.border.opacity(0.65))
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
                                                        .flex_1()
                                                        .child(
                                                            div()
                                                                .text_sm()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(theme.foreground)
                                                                .truncate()
                                                                .child(sess.file_name.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .px(px(6.0))
                                                                .py(px(1.0))
                                                                .rounded_full()
                                                                .bg(if sess.dirty {
                                                                    theme.warning.opacity(0.18)
                                                                } else {
                                                                    theme.muted
                                                                })
                                                                .text_color(if sess.dirty {
                                                                    theme.warning
                                                                } else {
                                                                    theme.muted_foreground
                                                                })
                                                                .text_size(px(10.0))
                                                                .child(if sess.dirty {
                                                                    s.pick("已修改", "Modified")
                                                                } else {
                                                                    s.pick("编辑中", "Editing")
                                                                }),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(px(11.0))
                                                        .text_color(theme.muted_foreground)
                                                        .child(sess.editor_name.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(theme.muted_foreground)
                                                .truncate()
                                                .child(format!(
                                                    "{} · {}",
                                                    conn_label, sess.remote_path
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_end()
                                                .gap_1()
                                                .child(
                                                    Button::new(("edit-pop-jump", idx))
                                                        .ghost()
                                                        .xsmall()
                                                        .icon(lucide("folder-open"))
                                                        .label(s.pick("定位文件", "Locate"))
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.jump_to_edit_session(
                                                                    &cid_jump, &rp_jump, window, cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new(("edit-pop-reopen", idx))
                                                        .ghost()
                                                        .xsmall()
                                                        .icon(lucide("external-link"))
                                                        .tooltip(s.reopen_edit())
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.reopen_edit_session_by_id(
                                                                    sid_reopen.clone(),
                                                                    None,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new(("edit-pop-finish", idx))
                                                        .primary()
                                                        .xsmall()
                                                        .icon(lucide("check"))
                                                        .label(s.finish_edit())
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.edit_sessions_popover_open =
                                                                    false;
                                                                this.finish_edit_session_by_id(
                                                                    sid_finish.clone(),
                                                                    "normal".to_string(),
                                                                    None,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new(("edit-pop-abandon", idx))
                                                        .ghost()
                                                        .xsmall()
                                                        .icon(
                                                            lucide("trash")
                                                                .text_color(theme.danger),
                                                        )
                                                        .tooltip(s.abandon_edit())
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.edit_sessions_popover_open =
                                                                    false;
                                                                this.confirm_abandon_edit_session(
                                                                    sid_abandon.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )
                                        },
                                    )),
                            )
                            .into_any_element()
                    }),
            )
    }

    /// Codex / Raycast 风格全局命令面板 (`⌘K`)
    fn render_command_palette_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = Strings(self.lang);
        let query = self
            .command_palette_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();

        let matched_conns: Vec<ConnectionInfo> = self
            .connections
            .iter()
            .filter(|c| {
                query.is_empty()
                    || c.name.to_lowercase().contains(&query)
                    || c.protocol_type.to_lowercase().contains(&query)
                    || c.config
                        .get("bucket")
                        .map(|b| b.to_lowercase().contains(&query))
                        .unwrap_or(false)
                    || c.config
                        .get("host")
                        .map(|h| h.to_lowercase().contains(&query))
                        .unwrap_or(false)
            })
            .take(10)
            .cloned()
            .collect();

        let matched_sessions: Vec<EditSessionResult> = self
            .all_active_sessions
            .iter()
            .filter(|sess| {
                query.is_empty()
                    || sess.file_name.to_lowercase().contains(&query)
                    || sess.remote_path.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        let has_active_tab = self.active_tab_id.is_some();

        div()
            .id("cmd-palette-backdrop")
            .absolute()
            .inset_0()
            .bg(black().opacity(0.4))
            .flex()
            .justify_center()
            .items_start()
            .pt(px(88.0))
            .on_click(cx.listener(|this, _, _, cx| {
                this.command_palette_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .id("cmd-palette-card")
                    .w(px(560.0))
                    .max_h(px(500.0))
                    .rounded_xl()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_2xl()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    // 顶部搜索输入
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.65))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(lucide("search").small().text_color(theme.muted_foreground))
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.command_palette_input).appearance(false),
                                ),
                            )
                            .child(
                                Button::new("cmd-palette-close")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide("x"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.command_palette_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    // 滚动结果区
                    .child(
                        div()
                            .id("cmd-palette-scroll")
                            .flex_1()
                            .max_h(px(400.0))
                            .overflow_y_scrollbar()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_shrink_0()
                                    .p_2()
                                    .gap_2()
                                    // 连接匹配
                                    .when(!matched_conns.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .px_2()
                                                        .py_1()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.muted_foreground)
                                                        .child(s.connections()),
                                                )
                                                .children(
                                                    matched_conns.into_iter().enumerate().map(
                                                        |(idx, conn)| {
                                                            let (icon_name, color) =
                                                                protocol_icon_and_color(
                                                                    &conn.protocol_type,
                                                                    &theme,
                                                                );
                                                            let sub = connection_subtitle(&conn);
                                                            let cid = conn.id.clone();
                                                            div()
                                                            .id(("cmd-conn", idx))
                                                            .flex()
                                                            .flex_shrink_0()
                                                            .items_center()
                                                            .justify_between()
                                                            .px_2()
                                                            .py(px(7.0))
                                                            .rounded_lg()
                                                            .cursor_pointer()
                                                            .hover(|st| st.bg(theme.list_hover))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.command_palette_open =
                                                                        false;
                                                                    this.select_or_open_connection(
                                                                        &cid, window, cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .gap_2()
                                                                    .child(
                                                                        div()
                                                                            .size(px(24.0))
                                                                            .rounded_md()
                                                                            .bg(color.opacity(0.14))
                                                                            .flex()
                                                                            .items_center()
                                                                            .justify_center()
                                                                            .child(
                                                                                lucide(icon_name)
                                                                                    .xsmall()
                                                                                    .text_color(
                                                                                        color,
                                                                                    ),
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_sm()
                                                                            .text_color(
                                                                                theme.foreground,
                                                                            )
                                                                            .child(conn.name),
                                                                    ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        theme.muted_foreground,
                                                                    )
                                                                    .child(sub),
                                                            )
                                                        },
                                                    ),
                                                ),
                                        )
                                    })
                                    // 活跃编辑会话
                                    .when(!matched_sessions.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .px_2()
                                                        .py_1()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.muted_foreground)
                                                        .child(s.pick(
                                                            "正在编辑的文件",
                                                            "Active Edit Sessions",
                                                        )),
                                                )
                                                .children(
                                                    matched_sessions.into_iter().enumerate().map(
                                                        |(i, sess)| {
                                                            let sid = sess.session_id.clone();
                                                            div()
                                                            .id(("cmd-sess", i))
                                                            .flex()
                                                            .flex_shrink_0()
                                                            .items_center()
                                                            .justify_between()
                                                            .px_2()
                                                            .py(px(7.0))
                                                            .rounded_lg()
                                                            .cursor_pointer()
                                                            .hover(|st| st.bg(theme.list_hover))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.command_palette_open =
                                                                        false;
                                                                    this.finish_edit_session_by_id(
                                                                        sid.clone(),
                                                                        "normal".to_string(),
                                                                        None,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .gap_2()
                                                                    .child(
                                                                        lucide("pencil")
                                                                            .xsmall()
                                                                            .text_color(
                                                                                theme.warning,
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_sm()
                                                                            .child(format!(
                                                                                "{} · {}",
                                                                                s.finish_edit(),
                                                                                sess.file_name
                                                                            )),
                                                                    ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        theme.muted_foreground,
                                                                    )
                                                                    .child(sess.editor_name),
                                                            )
                                                        },
                                                    ),
                                                ),
                                        )
                                    })
                                    // 快捷命令
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py_1()
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.muted_foreground)
                                                    .child(s.pick("快捷命令", "Commands")),
                                            )
                                            .child(palette_action_row(
                                                "cmd-act-new-conn",
                                                "plus",
                                                s.add_connection(),
                                                "⌘N",
                                                &theme,
                                                cx.listener(|this, _, window, cx| {
                                                    this.command_palette_open = false;
                                                    this.open_add_connection_dialog(
                                                        None, window, cx,
                                                    );
                                                }),
                                            ))
                                            .when(has_active_tab, |el| {
                                                el.child(palette_action_row(
                                                    "cmd-act-upload",
                                                    "upload",
                                                    s.upload_file(),
                                                    "⌘U",
                                                    &theme,
                                                    cx.listener(|this, _, window, cx| {
                                                        this.command_palette_open = false;
                                                        this.trigger_upload_single_file(window, cx);
                                                    }),
                                                ))
                                                .child(palette_action_row(
                                                    "cmd-act-mkdir",
                                                    "folder-plus",
                                                    s.create_folder(),
                                                    "⇧⌘N",
                                                    &theme,
                                                    cx.listener(|this, _, window, cx| {
                                                        this.command_palette_open = false;
                                                        this.open_create_directory_dialog(
                                                            window, cx,
                                                        );
                                                    }),
                                                ))
                                            })
                                            .child(palette_action_row(
                                                "cmd-act-settings",
                                                "settings",
                                                s.settings(),
                                                "⌘,",
                                                &theme,
                                                cx.listener(|this, _, window, cx| {
                                                    this.command_palette_open = false;
                                                    this.open_settings_dialog(window, cx);
                                                }),
                                            ))
                                            .child(palette_action_row(
                                                "cmd-act-updates",
                                                "circle-arrow-up",
                                                s.pick("检查软件更新", "Check for Updates"),
                                                "",
                                                &theme,
                                                cx.listener(|this, _, window, cx| {
                                                    this.command_palette_open = false;
                                                    this.check_for_updates_manual(window, cx);
                                                }),
                                            ))
                                            .child(palette_action_row(
                                                "cmd-act-diag",
                                                "info",
                                                s.export_diagnostics(),
                                                "",
                                                &theme,
                                                cx.listener(|this, _, window, cx| {
                                                    this.command_palette_open = false;
                                                    this.export_diagnostics_flow(window, cx);
                                                }),
                                            )),
                                    ),
                            ),
                    ),
            )
    }

    /// 非阻塞右下角传输队列浮层：允许在多文件/大文件传输期间继续自由浏览目录、切换标签页与发起新任务
    fn render_transfer_dock(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = Strings(self.lang);
        let tasks = self.transfers.clone();
        let active_count = tasks.iter().filter(|t| t.is_active()).count();
        let finished_count = tasks.len().saturating_sub(active_count);

        let header_title = if active_count > 0 {
            match self.lang {
                Lang::Zh => format!("传输队列（{} 进行中）", active_count),
                Lang::En => format!("Transfers ({} active)", active_count),
            }
        } else {
            match self.lang {
                Lang::Zh => format!("传输记录（{}）", tasks.len()),
                Lang::En => format!("Transfers ({})", tasks.len()),
            }
        };

        div()
            .id("transfer-dock-card")
            .absolute()
            .bottom(px(16.0))
            .right(px(16.0))
            .w(px(400.0))
            .max_h(px(420.0))
            .rounded_xl()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .shadow_2xl()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                lucide(if active_count > 0 {
                                    "upload"
                                } else {
                                    "circle-check"
                                })
                                .xsmall()
                                .text_color(if active_count > 0 {
                                    theme.primary
                                } else {
                                    theme.success
                                }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(header_title),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(finished_count > 0, |el| {
                                el.child(
                                    Button::new("transfer-clear-done")
                                        .ghost()
                                        .xsmall()
                                        .label(s.pick("清除已完成", "Clear Done"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_finished_transfers(cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("transfer-dock-minimize")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide("chevron-down"))
                                    .tooltip(s.pick("收起到顶部栏", "Minimize to Title Bar"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.transfer_dock_open = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id("transfer-dock-scroll")
                    .flex_1()
                    .max_h(px(360.0))
                    .overflow_y_scrollbar()
                    .child(div().flex().flex_col().p_2().gap_2().children(
                        tasks.into_iter().enumerate().map(|(idx, task)| {
                            let pct = task.percent();
                            let is_active = task.is_active();
                            let can_cancel = is_active && task.upload_id.is_some();
                            let can_reveal = task.completed
                                && !task.cancelled
                                && task.error.is_none()
                                && task.local_path.is_some();

                            let icon_name = match task.kind {
                                TransferKind::Upload => "upload",
                                TransferKind::Download => "download",
                                TransferKind::Copy => "copy",
                            };
                            let icon_color = if task.error.is_some() {
                                theme.danger
                            } else if task.cancelled {
                                theme.muted_foreground
                            } else if task.completed {
                                theme.success
                            } else {
                                theme.primary
                            };

                            let mut detail = if task.total > 0 {
                                format!(
                                    "{} / {} ({:.0}%)",
                                    format_bytes(task.transferred),
                                    format_bytes(task.total),
                                    pct
                                )
                            } else if let (Some(fi), Some(fc)) = (task.file_index, task.file_count)
                            {
                                format!("{} / {}", (fi + 1).min(fc), fc)
                            } else if is_active {
                                s.pick("准备中...", "Preparing...").to_string()
                            } else {
                                format!("{:.0}%", pct)
                            };

                            if is_active {
                                if let Some(speed) = task.speed_bytes_per_sec() {
                                    detail.push_str(&format!(" · {}/s", format_bytes(speed)));
                                }
                                if let Some(eta) = task.eta_seconds() {
                                    detail.push_str(&format!(
                                        " · {} {}",
                                        s.pick("剩余", "ETA"),
                                        format_eta(eta)
                                    ));
                                }
                            }

                            let status_text = if task.cancelled {
                                s.pick("已取消", "Cancelled").to_string()
                            } else if task.error.is_some() {
                                s.pick("失败", "Failed").to_string()
                            } else if task.completed {
                                s.pick("已完成", "Done").to_string()
                            } else {
                                task.title.clone()
                            };

                            let task_id_cancel = task.id.clone();
                            let task_id_dismiss = task.id.clone();
                            let local_path_reveal = task.local_path.clone();

                            div()
                                .p_2()
                                .rounded_lg()
                                .border_1()
                                .border_color(theme.border.opacity(0.75))
                                .bg(theme.background.opacity(0.65))
                                .flex()
                                .flex_col()
                                .gap_1()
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
                                                .flex_1()
                                                .child(
                                                    lucide(icon_name)
                                                        .xsmall()
                                                        .text_color(icon_color)
                                                        .flex_shrink_0(),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.foreground)
                                                        .truncate()
                                                        .child(task.file_name.clone()),
                                                )
                                                .when_some(task.file_count, |el, count| {
                                                    let cur = task
                                                        .file_index
                                                        .map(|i| i + 1)
                                                        .unwrap_or(count);
                                                    el.child(
                                                        div()
                                                            .px(px(5.0))
                                                            .py(px(1.0))
                                                            .rounded_full()
                                                            .bg(theme.muted)
                                                            .text_size(px(10.0))
                                                            .text_color(theme.muted_foreground)
                                                            .flex_shrink_0()
                                                            .child(format!(
                                                                "{}/{}",
                                                                cur.min(count),
                                                                count
                                                            )),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(2.0))
                                                .flex_shrink_0()
                                                .when(can_cancel, |el| {
                                                    el.child(
                                                        Button::new(("tr-cancel", idx))
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(
                                                                lucide("x")
                                                                    .text_color(theme.danger),
                                                            )
                                                            .tooltip(s.pick(
                                                                "取消传输",
                                                                "Cancel Transfer",
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.cancel_transfer_by_id(
                                                                        &task_id_cancel,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                })
                                                .when(can_reveal, |el| {
                                                    let path = local_path_reveal.clone();
                                                    el.child(
                                                        Button::new(("tr-reveal", idx))
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(lucide("folder-open"))
                                                            .tooltip(s.pick(
                                                                "在 Finder / 文件管理器中显示",
                                                                "Reveal in Finder / File Manager",
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |_, _, _, cx| {
                                                                    if let Some(p) = &path {
                                                                        cx.reveal_path(p);
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                })
                                                .when(!is_active, |el| {
                                                    el.child(
                                                        Button::new(("tr-dismiss", idx))
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(lucide("x"))
                                                            .tooltip(s.pick("移除", "Dismiss"))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.remove_transfer(
                                                                        &task_id_dismiss,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                }),
                                        ),
                                )
                                .child(Progress::new(("transfer-prog", idx)).value(pct))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .text_size(px(11.0))
                                        .text_color(theme.muted_foreground)
                                        .child(div().truncate().child(detail))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(if task.error.is_some() {
                                                    theme.danger
                                                } else if task.completed && !task.cancelled {
                                                    theme.success
                                                } else {
                                                    theme.muted_foreground
                                                })
                                                .child(status_text),
                                        ),
                                )
                                .when_some(task.error.clone(), |el, err| {
                                    el.child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .rounded_md()
                                            .bg(theme.danger.opacity(0.12))
                                            .text_color(theme.danger)
                                            .text_size(px(11.0))
                                            .child(err),
                                    )
                                })
                        }),
                    )),
            )
    }

    fn render_batch_conflict_overlay(
        &self,
        conflict: &BatchConflictModalState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let s = Strings(self.lang);
        let is_cross_copy = matches!(
            conflict.source,
            BatchConflictSource::CrossConnectionCopy { .. }
        );
        let modal_title = if is_cross_copy {
            s.pick("跨连接复制冲突处理", "Cross-Connection Copy Conflicts")
        } else {
            s.pick("批量上传冲突处理", "Batch Upload Conflicts")
        };
        let confirm_label = if is_cross_copy {
            s.pick("开始复制", "Start Copy")
        } else {
            s.pick("开始上传", "Start Upload")
        };

        let conflict_rows: Vec<(usize, BatchUploadPlanItem)> = conflict
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.has_conflict())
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
                    .rounded_xl()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_2xl()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(modal_title),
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
                                    "检测到 {} 个冲突项（类型不匹配或重名项将强制跳过），请选择处理方式：",
                                    conflict_rows.len()
                                ),
                                Lang::En => format!(
                                    "{} conflict(s) detected (type mismatches and duplicates are forced to Skip):",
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
                                                        if item.has_conflict() {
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
                                                        if item.has_conflict()
                                                            && !item.is_locked_skip()
                                                        {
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
                            .rounded_lg()
                            .children(conflict_rows.into_iter().map(|(idx, item)| {
                                let reason = if item.duplicate_in_batch {
                                    s.pick("批量队列中文件名重复", "Duplicate in batch")
                                } else if item.conflict_is_dir && !item.source_is_dir {
                                    s.pick(
                                        "远端存在同名目录（不可用文件覆盖）",
                                        "Remote directory exists (cannot overwrite with file)",
                                    )
                                } else if !item.conflict_is_dir && item.source_is_dir {
                                    s.pick(
                                        "远端存在同名文件（不可用目录覆盖）",
                                        "Remote file exists (cannot overwrite with folder)",
                                    )
                                } else if item.conflict_is_dir && item.source_is_dir {
                                    s.pick(
                                        "远端已存在同名目录（覆盖将合并内容）",
                                        "Remote directory exists (overwrite merges contents)",
                                    )
                                } else {
                                    s.pick("远端已存在同名文件", "Remote file exists")
                                };
                                let locked_skip = item.is_locked_skip();
                                div()
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_between()
                                    .px_3()
                                    .py_2()
                                    .border_b_1()
                                    .border_color(theme.border.opacity(0.6))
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
                                                    .with_variant(
                                                        if item.action == ConflictAction::Skip {
                                                            ButtonVariant::Primary
                                                        } else {
                                                            ButtonVariant::Default
                                                        },
                                                    )
                                                    .label(s.pick("跳过", "Skip"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(c) =
                                                            this.batch_conflict.as_mut()
                                                        {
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
                                                    .with_variant(
                                                        if item.action == ConflictAction::Overwrite
                                                        {
                                                            ButtonVariant::Danger
                                                        } else {
                                                            ButtonVariant::Default
                                                        },
                                                    )
                                                    .label(s.pick("覆盖", "Overwrite"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(c) =
                                                            this.batch_conflict.as_mut()
                                                        {
                                                            if let Some(it) = c.items.get_mut(idx) {
                                                                it.action =
                                                                    ConflictAction::Overwrite;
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
                                    .label(confirm_label)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(plan) = this.batch_conflict.take() {
                                            match plan.source {
                                                BatchConflictSource::LocalUpload => {
                                                    this.execute_batch_upload_plan(
                                                        plan, window, cx,
                                                    );
                                                }
                                                BatchConflictSource::CrossConnectionCopy {
                                                    ..
                                                } => {
                                                    this.execute_cross_connection_copy_plan(
                                                        plan, window, cx,
                                                    );
                                                }
                                            }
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
                    .rounded_xl()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_2xl()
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
                            .p_3()
                            .rounded_lg()
                            .bg(theme.warning.opacity(0.14))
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

pub fn connection_subtitle(conn: &ConnectionInfo) -> String {
    match conn.protocol_type.as_str() {
        "s3" => conn
            .config
            .get("bucket")
            .cloned()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "S3".to_string()),
        "ftp" => conn
            .config
            .get("host")
            .cloned()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "FTP".to_string()),
        "fs" => conn
            .config
            .get("root_dir")
            .cloned()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "Local FS".to_string()),
        other => other.to_uppercase(),
    }
}

fn palette_action_row(
    id: &'static str,
    icon_name: &'static str,
    label: &str,
    shortcut: &str,
    theme: &gpui_kit::component::Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .px_2()
        .py(px(7.0))
        .rounded_lg()
        .cursor_pointer()
        .hover(|st| st.bg(theme.list_hover))
        .on_click(on_click)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    lucide(icon_name)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.foreground)
                        .child(label.to_string()),
                ),
        )
        .when(!shortcut.is_empty(), |el| {
            el.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded_sm()
                    .bg(theme.muted)
                    .text_size(px(11.0))
                    .text_color(theme.muted_foreground)
                    .child(shortcut.to_string()),
            )
        })
}

impl Render for MpfmApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let show_transfer_dock = self.transfer_dock_open && !self.transfers.is_empty();
        let batch_conflict = self.batch_conflict.clone();
        let edit_conflict = self.edit_conflict.clone();
        let preview = self.preview.clone();
        let palette_open = self.command_palette_open;
        let edit_popover_open = self.edit_sessions_popover_open;
        let mounts_popover_open = self.mounts_popover_open;
        let update_modal_open = self.update_modal_open;

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .track_focus(&self.focus_handle)
            .key_context("MpfmApp")
            // 在捕获阶段监听鼠标侧键（Windows XButton1/XButton2、macOS 侧键及鼠标轻扫、Linux 侧键），
            // 确保鼠标指针悬停在文件行、滚动区、按钮或预览弹窗任意位置时都能像浏览器一样前进/后退。
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                match event.button {
                    MouseButton::Navigate(NavigationDirection::Back) => {
                        if window.has_active_dialog(cx) {
                            window.close_dialog(cx);
                        } else if this.has_any_overlay_open() {
                            this.close_top_overlay(cx);
                            this.focus_handle.focus(window, cx);
                        } else {
                            this.navigate_active_tab_back(window, cx);
                        }
                        cx.stop_propagation();
                    }
                    MouseButton::Navigate(NavigationDirection::Forward) => {
                        if !window.has_active_dialog(cx) && !this.has_any_overlay_open() {
                            this.navigate_active_tab_forward(window, cx);
                        }
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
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
            .when_some(preview, |el, preview_state| {
                el.child(self.render_preview_overlay(&preview_state, window, cx))
            })
            .when_some(batch_conflict, |el, conflict| {
                el.child(self.render_batch_conflict_overlay(&conflict, cx))
            })
            .when_some(edit_conflict, |el, conflict| {
                el.child(self.render_edit_conflict_overlay(&conflict, cx))
            })
            .when(show_transfer_dock, |el| {
                el.child(self.render_transfer_dock(cx))
            })
            .when(update_modal_open, |el| {
                el.child(self.render_update_overlay(cx))
            })
            .when(edit_popover_open, |el| {
                el.child(self.render_edit_sessions_popover(cx))
            })
            .when(mounts_popover_open, |el| {
                el.child(self.render_mounts_popover(cx))
            })
            .when(palette_open, |el| {
                el.child(self.render_command_palette_overlay(cx))
            })
    }
}
