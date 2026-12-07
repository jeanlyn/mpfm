use std::collections::HashMap;

use gpui_kit::{App, Global, Menu, MenuItem, NoAction, OsAction, SystemMenuType};
use gpui_tray::{Icon as TrayIcon, Tray};
use log::{info, warn};

use crate::commands::editor::EditSessionResult;
use crate::commands::types::ConnectionInfo;
use crate::mount::types::{ActiveMountInfo, MountStatus};

use super::actions::*;
use super::i18n::{Lang, Strings};
use super::models::DirectoryGroup;

/// 同步到原生应用菜单栏与 macOS 状态栏（Tray）的全局快照
#[derive(Debug, Clone, Default)]
pub struct MenuBarSnapshot {
    pub lang: Lang,
    pub theme_mode: String,
    pub close_to_menu_bar: bool,
    pub connections: Vec<ConnectionInfo>,
    pub groups: Vec<DirectoryGroup>,
    pub active_sessions: Vec<EditSessionResult>,
    pub active_mounts: Vec<ActiveMountInfo>,
    /// 含百分比的动态提示（仅用于托盘 tooltip，不触发 NSMenu 重建）
    pub transfer_summary: Option<String>,
    /// 稳定菜单文案（不含频繁跳动的百分比，防止大文件传输期间刷新菜单导致点击失效）
    pub transfer_menu_label: Option<String>,
    pub transfer_percent: Option<u8>,
    pub has_active_transfer: bool,
    pub available_update: Option<String>,
}

impl Global for MenuBarSnapshot {}

/// 决定原生菜单栏与系统托盘菜单结构的指纹：
/// 排除高频变化的吞吐计数（bytes_read/bytes_written/cache_hits/transfer_percent），
/// 避免 1-2s 指标轮询不断调用 `tray.refresh_menu()` 清空已打开 `NSMenu` 的 tag 映射导致点击无响应。
#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuSignature {
    lang: Lang,
    theme_mode: String,
    close_to_menu_bar: bool,
    connections: Vec<(String, String, String, Option<String>)>,
    groups: Vec<(String, String, Vec<String>)>,
    active_sessions: Vec<(String, String, String)>,
    active_mounts: Vec<(String, String, String, bool, MountStatus, bool)>,
    has_active_transfer: bool,
    transfer_menu_label: Option<String>,
    available_update: Option<String>,
}

impl MenuSignature {
    fn from_snapshot(snap: &MenuBarSnapshot) -> Self {
        Self {
            lang: snap.lang,
            theme_mode: snap.theme_mode.clone(),
            close_to_menu_bar: snap.close_to_menu_bar,
            connections: snap
                .connections
                .iter()
                .map(|c| {
                    (
                        c.id.clone(),
                        c.name.clone(),
                        c.protocol_type.clone(),
                        c.config.get("bucket").cloned(),
                    )
                })
                .collect(),
            groups: snap
                .groups
                .iter()
                .map(|g| (g.id.clone(), g.name.clone(), g.connection_ids.clone()))
                .collect(),
            active_sessions: snap
                .active_sessions
                .iter()
                .map(|s| {
                    (
                        s.session_id.clone(),
                        s.file_name.clone(),
                        s.editor_name.clone(),
                    )
                })
                .collect(),
            active_mounts: snap
                .active_mounts
                .iter()
                .map(|m| {
                    let has_pending =
                        !m.read_only && (m.metrics.pending_uploads + m.metrics.active_uploads) > 0;
                    (
                        m.connection_id.clone(),
                        m.connection_name.clone(),
                        m.mount_point.display().to_string(),
                        m.read_only,
                        m.status,
                        has_pending,
                    )
                })
                .collect(),
            has_active_transfer: snap.has_active_transfer,
            transfer_menu_label: snap.transfer_menu_label.clone(),
            available_update: snap.available_update.clone(),
        }
    }
}

struct LastMenuSignature(MenuSignature);

impl Global for LastMenuSignature {}

/// 持有 macOS / 跨平台系统托盘句柄的全局对象（防止 Drop 导致图标消失）
pub struct MpfmTrayHandle(pub Tray);

impl Global for MpfmTrayHandle {}

/// 安装原生应用顶部菜单栏（macOS 左侧 App Menu Bar / 其他平台应用菜单）
pub fn install_app_menus(cx: &mut App) {
    let snap = cx
        .try_global::<MenuBarSnapshot>()
        .cloned()
        .unwrap_or_default();
    let s = Strings(snap.lang);

    let mut conn_quick_items: Vec<MenuItem> = snap
        .connections
        .iter()
        .map(|conn| {
            MenuItem::action(
                format_connection_menu_label(conn),
                OpenConnectionAction {
                    connection_id: conn.id.clone(),
                },
            )
        })
        .collect();
    if conn_quick_items.is_empty() {
        conn_quick_items.push(
            MenuItem::action(s.pick("暂无已保存连接", "No saved connections"), NoAction)
                .disabled(true),
        );
    }

    let update_menu_label = match &snap.available_update {
        Some(ver) => match snap.lang {
            Lang::Zh => format!("发现新版本 v{}...", ver),
            Lang::En => format!("Update Available (v{})...", ver),
        },
        None => s.pick("检查更新...", "Check for Updates...").to_string(),
    };

    let app_menu = Menu::new("MPFM").items([
        MenuItem::action(s.pick("关于 MPFM", "About MPFM"), AboutApp),
        MenuItem::action(update_menu_label, CheckForUpdates),
        MenuItem::separator(),
        MenuItem::action(s.pick("偏好设置...", "Settings..."), OpenSettings),
        MenuItem::submenu(Menu::new(s.language()).items([
            MenuItem::action("简体中文", SetLanguageZh).checked(snap.lang == Lang::Zh),
            MenuItem::action("English", SetLanguageEn).checked(snap.lang == Lang::En),
        ])),
        MenuItem::submenu(Menu::new(s.theme()).items([
            MenuItem::action(s.theme_system(), SetThemeSystem).checked(snap.theme_mode == "system"),
            MenuItem::action(s.theme_light(), SetThemeLight).checked(snap.theme_mode == "light"),
            MenuItem::action(s.theme_dark(), SetThemeDark).checked(snap.theme_mode == "dark"),
        ])),
        MenuItem::separator(),
        MenuItem::os_submenu(s.pick("服务", "Services"), SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action(s.pick("退出 MPFM", "Quit MPFM"), QuitApp),
    ]);

    let file_menu = Menu::new(s.pick("文件", "File")).items([
        MenuItem::action(s.upload_file(), UploadSingleFile),
        MenuItem::action(s.batch_upload(), UploadBatchFiles),
        MenuItem::action(s.upload_folder(), UploadFolder),
        MenuItem::separator(),
        MenuItem::action(s.create_folder(), CreateDirectory),
        MenuItem::action(s.refresh(), RefreshFiles),
        MenuItem::separator(),
        MenuItem::action(s.pick("关闭当前标签页", "Close Tab"), CloseActiveTab),
        MenuItem::action(s.pick("关闭其他标签页", "Close Other Tabs"), CloseOtherTabs),
        MenuItem::action(s.pick("关闭全部标签页", "Close All Tabs"), CloseAllTabs),
    ]);

    let edit_menu = Menu::new(s.pick("编辑", "Edit")).items([
        MenuItem::os_action(
            s.pick("撤销", "Undo"),
            gpui_kit::component::input::Undo,
            OsAction::Undo,
        ),
        MenuItem::os_action(
            s.pick("重做", "Redo"),
            gpui_kit::component::input::Redo,
            OsAction::Redo,
        ),
        MenuItem::separator(),
        MenuItem::os_action(
            s.pick("剪切", "Cut"),
            gpui_kit::component::input::Cut,
            OsAction::Cut,
        ),
        MenuItem::os_action(
            s.pick("复制", "Copy"),
            gpui_kit::component::input::Copy,
            OsAction::Copy,
        ),
        MenuItem::os_action(
            s.pick("粘贴", "Paste"),
            gpui_kit::component::input::Paste,
            OsAction::Paste,
        ),
        MenuItem::os_action(
            s.pick("全选", "Select All"),
            gpui_kit::component::input::SelectAll,
            OsAction::SelectAll,
        ),
        MenuItem::separator(),
        MenuItem::action(
            s.pick("搜索当前目录...", "Find in Directory..."),
            FocusSearch,
        ),
        MenuItem::action(s.pick("复制当前路径", "Copy Current Path"), CopyCurrentPath),
    ]);

    let mut mount_menu_items: Vec<MenuItem> = snap
        .active_mounts
        .iter()
        .map(|m| {
            let mode = if m.read_only { "RO" } else { "RW" };
            let title = format!("● {} [{}]", m.connection_name, mode);
            MenuItem::submenu(Menu::new(title).items(build_mount_submenu_items(m, s)))
        })
        .collect();
    if mount_menu_items.is_empty() {
        mount_menu_items.push(
            MenuItem::action(s.pick("暂无已挂载卷", "No mounted volumes"), NoAction).disabled(true),
        );
    } else {
        mount_menu_items.push(MenuItem::separator());
        mount_menu_items.push(MenuItem::action(
            s.pick("全部安全弹出", "Eject All Volumes"),
            UnmountAllMounts,
        ));
    }

    let connection_menu = Menu::new(s.pick("连接", "Connection")).items([
        MenuItem::action(s.add_connection(), NewConnection),
        MenuItem::action(s.reload_connections(), ReloadConnections),
        MenuItem::separator(),
        MenuItem::submenu(
            Menu::new(s.pick("快速打开连接", "Quick Open Connection")).items(conn_quick_items),
        ),
        MenuItem::submenu(
            Menu::new(s.pick("本地已挂载卷", "Mounted Volumes")).items(mount_menu_items),
        ),
        MenuItem::separator(),
        MenuItem::action(s.import_connections(), ImportConnections),
        MenuItem::action(s.export_all_connections(), ExportConnections),
    ]);

    let view_menu = Menu::new(s.pick("视图", "View")).items([
        MenuItem::action(s.pick("显示/隐藏侧边栏", "Toggle Sidebar"), ToggleSidebar),
        MenuItem::separator(),
        MenuItem::action(s.pick("后退", "Back"), NavigateBack),
        MenuItem::action(s.pick("前进", "Forward"), NavigateForward),
        MenuItem::action(s.parent_dir(), NavigateUp),
        MenuItem::action(s.root_dir(), NavigateRoot),
        MenuItem::action(s.pick("编辑路径", "Edit Path"), EditPath),
        MenuItem::separator(),
        MenuItem::action(s.pick("上一个标签页", "Previous Tab"), PreviousTab),
        MenuItem::action(s.pick("下一个标签页", "Next Tab"), NextTab),
    ]);

    let window_menu = Menu::new(s.pick("窗口", "Window")).items([
        MenuItem::action(s.pick("显示主窗口", "Show Main Window"), ShowMainWindow),
        MenuItem::action(s.pick("最小化", "Minimize"), MinimizeWindow),
        MenuItem::action(s.pick("缩放", "Zoom"), ZoomWindow),
    ]);

    let help_menu = Menu::new(s.pick("帮助", "Help")).items([
        MenuItem::action(s.export_diagnostics(), ExportDiagnostics),
        MenuItem::action(s.copy_diagnostics(), CopyDiagnostics),
        MenuItem::action(s.open_logs_folder(), OpenLogsFolder),
    ]);

    cx.set_menus(vec![
        app_menu,
        file_menu,
        edit_menu,
        connection_menu,
        view_menu,
        window_menu,
        help_menu,
    ]);

    // macOS Dock 菜单：快速打开主窗口与常用连接
    #[cfg(target_os = "macos")]
    {
        let mut dock_items = vec![
            MenuItem::action(s.pick("显示主窗口", "Show Main Window"), ShowMainWindow),
            MenuItem::action(s.add_connection(), NewConnection),
        ];
        if !snap.connections.is_empty() {
            dock_items.push(MenuItem::separator());
            for conn in snap.connections.iter().take(8) {
                dock_items.push(MenuItem::action(
                    format_connection_menu_label(conn),
                    OpenConnectionAction {
                        connection_id: conn.id.clone(),
                    },
                ));
            }
        }
        cx.set_dock_menu(dock_items);
    }
}

/// 初始化 macOS 右上角状态栏图标（Menu Bar Extra）及其他平台系统托盘
pub fn init_system_tray(cx: &mut App) {
    let icon = match build_tray_icon() {
        Ok(icon) => icon,
        Err(err) => {
            warn!("构建菜单栏图标失败: {}", err);
            return;
        }
    };

    match Tray::builder()
        .icon(icon)
        .tooltip("MPFM - Multi-Protocol File Manager")
        .menu(build_tray_menu)
        .build(cx)
    {
        Ok(tray) => {
            info!("系统菜单栏图标已初始化");
            cx.set_global(MpfmTrayHandle(tray));
        }
        Err(err) => {
            warn!("初始化系统菜单栏图标失败: {}", err);
        }
    }
}

/// 刷新原生应用菜单栏 + macOS 状态栏图标标题与菜单内容
///
/// 关键保障：仅当菜单结构/文案真正变化时才重建 `NSMenu`（`install_app_menus` & `tray.refresh_menu`），
/// 避免后台 1-2s 吞吐轮询或进度百分比刷新清空正在展开的托盘菜单 `tag` 映射，导致点击按钮无响应。
pub fn sync_menus_and_tray(cx: &mut App) {
    let snap = cx
        .try_global::<MenuBarSnapshot>()
        .cloned()
        .unwrap_or_default();
    let new_sig = MenuSignature::from_snapshot(&snap);
    let menu_changed = cx
        .try_global::<LastMenuSignature>()
        .map(|last| last.0 != new_sig)
        .unwrap_or(true);

    if menu_changed {
        cx.set_global(LastMenuSignature(new_sig));
        install_app_menus(cx);
    }

    let (title, tooltip) = if snap.has_active_transfer {
        let title = snap
            .transfer_percent
            .map(|p| format!("{}%", p))
            .or_else(|| Some("↑↓".to_string()));
        let tip = snap
            .transfer_summary
            .clone()
            .unwrap_or_else(|| "MPFM - Transferring...".to_string());
        (title, tip)
    } else if snap
        .active_mounts
        .iter()
        .any(|m| matches!(m.status, MountStatus::Syncing))
    {
        let mut uploaded_sum = 0u64;
        let mut total_sum = 0u64;
        for m in &snap.active_mounts {
            for item in &m.metrics.active_upload_items {
                uploaded_sum = uploaded_sum.saturating_add(item.uploaded_bytes);
                total_sum = total_sum.saturating_add(item.total_bytes);
            }
        }
        if total_sum > 0 {
            let pct = ((uploaded_sum as f64 / total_sum as f64) * 100.0).round() as u8;
            (
                Some(format!("↑{}%", pct.min(100))),
                format!("MPFM - Syncing mounted volumes ({}%)...", pct.min(100)),
            )
        } else {
            (
                Some("↑".to_string()),
                "MPFM - Syncing mounted volumes...".to_string(),
            )
        }
    } else if !snap.active_mounts.is_empty() {
        (
            None,
            format!("MPFM - {} mounted volume(s)", snap.active_mounts.len()),
        )
    } else {
        (None, "MPFM - Multi-Protocol File Manager".to_string())
    };

    if let Some(tray) = cx.try_global::<MpfmTrayHandle>().map(|h| h.0.clone()) {
        let _ = tray.set_title(title, cx);
        let _ = tray.set_tooltip(Some(tooltip), cx);
        if menu_changed {
            let _ = tray.refresh_menu(cx);
        }
    }
}

fn build_mount_submenu_items(m: &ActiveMountInfo, s: Strings) -> Vec<MenuItem> {
    let mut sub = vec![
        MenuItem::action(m.mount_point.display().to_string(), NoAction).disabled(true),
        MenuItem::separator(),
        MenuItem::action(
            s.pick("在 Finder / 文件管理器中打开", "Reveal in File Manager"),
            RevealMountAction {
                connection_id: m.connection_id.clone(),
            },
        ),
        MenuItem::action(
            s.pick("复制本地挂载路径", "Copy Mount Path"),
            CopyMountPathAction {
                connection_id: m.connection_id.clone(),
            },
        ),
        MenuItem::action(
            s.pick("刷新目录缓存", "Refresh Directory Cache"),
            RefreshMountCacheAction {
                connection_id: m.connection_id.clone(),
            },
        ),
    ];
    if !m.read_only && (m.metrics.pending_uploads + m.metrics.active_uploads) > 0 {
        sub.push(MenuItem::action(
            s.pick("立即同步写回队列", "Flush Write-Back Queue"),
            FlushMountAction {
                connection_id: m.connection_id.clone(),
            },
        ));
    }
    sub.push(MenuItem::separator());
    sub.push(MenuItem::action(
        s.pick("挂载选项...", "Mount Options..."),
        OpenMountOptionsAction {
            connection_id: m.connection_id.clone(),
        },
    ));
    sub.push(MenuItem::action(
        s.pick("安全弹出", "Safe Eject"),
        UnmountConnectionAction {
            connection_id: m.connection_id.clone(),
        },
    ));
    sub
}

fn build_tray_menu(cx: &mut App) -> Vec<MenuItem> {
    let snap = cx
        .try_global::<MenuBarSnapshot>()
        .cloned()
        .unwrap_or_default();
    let s = Strings(snap.lang);
    let mut items = Vec::new();

    // 1. 状态栏顶部：实时传输状态（借鉴 Mountain Duck）
    if snap.has_active_transfer {
        let label = snap
            .transfer_menu_label
            .clone()
            .or_else(|| snap.transfer_summary.clone())
            .unwrap_or_else(|| s.pick("正在传输...", "Transferring...").to_string());
        items.push(MenuItem::action(label, NoAction).disabled(true));
        items.push(MenuItem::action(
            s.pick("取消当前传输", "Cancel Active Transfer"),
            CancelActiveTransfer,
        ));
    } else {
        let status = match snap.lang {
            Lang::Zh => {
                if snap.active_mounts.is_empty() {
                    format!("MPFM · 已配置 {} 个连接", snap.connections.len())
                } else {
                    format!(
                        "MPFM · {} 个已挂载 · {} 个连接",
                        snap.active_mounts.len(),
                        snap.connections.len()
                    )
                }
            }
            Lang::En => {
                if snap.active_mounts.is_empty() {
                    format!("MPFM · {} Connections", snap.connections.len())
                } else {
                    format!(
                        "MPFM · {} Mounted · {} Connections",
                        snap.active_mounts.len(),
                        snap.connections.len()
                    )
                }
            }
        };
        items.push(MenuItem::action(status, NoAction).disabled(true));
    }

    // 1.5 本地已挂载卷（Mountain Duck 风格顶部快捷区）
    if !snap.active_mounts.is_empty() {
        items.push(MenuItem::separator());
        items.push(
            MenuItem::action(
                match snap.lang {
                    Lang::Zh => format!("已挂载卷 ({})", snap.active_mounts.len()),
                    Lang::En => format!("Mounted Volumes ({})", snap.active_mounts.len()),
                },
                NoAction,
            )
            .disabled(true),
        );
        for m in &snap.active_mounts {
            let mode = if m.read_only { "RO" } else { "RW" };
            let sync_suffix = match m.status {
                MountStatus::Syncing => " ↑",
                MountStatus::Degraded | MountStatus::Error => " !",
                _ => "",
            };
            let label = format!("● {} [{}]{}", m.connection_name, mode, sync_suffix);
            items.push(MenuItem::submenu(
                Menu::new(label).items(build_mount_submenu_items(m, s)),
            ));
        }
        if snap.active_mounts.len() > 1 {
            items.push(MenuItem::action(
                s.pick("全部安全弹出", "Eject All Volumes"),
                UnmountAllMounts,
            ));
        }
    }

    items.push(MenuItem::separator());
    items.push(MenuItem::action(
        s.pick("显示主窗口", "Show Main Window"),
        ShowMainWindow,
    ));
    items.push(MenuItem::action(s.add_connection(), NewConnection));

    // 2. 快捷连接列表（按分组或平铺列出，借鉴 Mountain Duck + ForkLift Mini）
    items.push(MenuItem::separator());
    if snap.connections.is_empty() {
        items.push(
            MenuItem::action(s.pick("暂无已保存连接", "No saved connections"), NoAction)
                .disabled(true),
        );
    } else {
        let conn_map: HashMap<&str, &ConnectionInfo> = snap
            .connections
            .iter()
            .map(|c| (c.id.as_str(), c))
            .collect();
        let custom_groups: Vec<&DirectoryGroup> = snap
            .groups
            .iter()
            .filter(|g| g.id != "default" && !g.connection_ids.is_empty())
            .collect();

        if !custom_groups.is_empty() {
            // 有自定义分组时，每个分组作为子菜单，同时提供“全部连接”子菜单
            for group in &custom_groups {
                let mut sub_items = Vec::new();
                let mut group_conns: Vec<&ConnectionInfo> = group
                    .connection_ids
                    .iter()
                    .filter_map(|id| conn_map.get(id.as_str()).copied())
                    .collect();
                group_conns.sort_by_key(|a| a.name.to_lowercase());
                for conn in group_conns {
                    sub_items.push(MenuItem::action(
                        format_connection_menu_label(conn),
                        OpenConnectionAction {
                            connection_id: conn.id.clone(),
                        },
                    ));
                }
                if !sub_items.is_empty() {
                    items.push(MenuItem::submenu(
                        Menu::new(format!("{} ({})", group.name, sub_items.len())).items(sub_items),
                    ));
                }
            }
            let mut all_sorted = snap.connections.clone();
            all_sorted.sort_by_key(|a| a.name.to_lowercase());
            let all_items: Vec<MenuItem> = all_sorted
                .iter()
                .map(|conn| {
                    MenuItem::action(
                        format_connection_menu_label(conn),
                        OpenConnectionAction {
                            connection_id: conn.id.clone(),
                        },
                    )
                })
                .collect();
            items.push(MenuItem::submenu(
                Menu::new(format!(
                    "{} ({})",
                    s.default_group_name(),
                    snap.connections.len()
                ))
                .items(all_items),
            ));
        } else {
            let mut sorted = snap.connections.clone();
            sorted.sort_by_key(|a| a.name.to_lowercase());
            let show_inline = sorted.len() <= 10;
            if show_inline {
                items.push(
                    MenuItem::action(s.pick("快捷连接", "Quick Connections"), NoAction)
                        .disabled(true),
                );
                for conn in &sorted {
                    items.push(MenuItem::action(
                        format_connection_menu_label(conn),
                        OpenConnectionAction {
                            connection_id: conn.id.clone(),
                        },
                    ));
                }
            } else {
                let sub: Vec<MenuItem> = sorted
                    .iter()
                    .map(|conn| {
                        MenuItem::action(
                            format_connection_menu_label(conn),
                            OpenConnectionAction {
                                connection_id: conn.id.clone(),
                            },
                        )
                    })
                    .collect();
                items.push(MenuItem::submenu(
                    Menu::new(format!(
                        "{} ({})",
                        s.pick("快捷连接", "Quick Connections"),
                        sorted.len()
                    ))
                    .items(sub),
                ));
            }
        }
    }

    // 3. 活跃外部编辑会话快捷控制
    if !snap.active_sessions.is_empty() {
        items.push(MenuItem::separator());
        items.push(
            MenuItem::action(
                match snap.lang {
                    Lang::Zh => format!("正在编辑的文件 ({})", snap.active_sessions.len()),
                    Lang::En => format!("Active Edit Sessions ({})", snap.active_sessions.len()),
                },
                NoAction,
            )
            .disabled(true),
        );
        for session in &snap.active_sessions {
            let label = format!("{} ({})", session.file_name, session.editor_name);
            items.push(MenuItem::submenu(Menu::new(label).items([
                MenuItem::action(
                    s.pick("完成编辑并上传", "Finish Edit & Upload"),
                    FinishEditSessionAction {
                        session_id: session.session_id.clone(),
                    },
                ),
                MenuItem::action(
                    s.reopen_edit(),
                    ReopenEditSessionAction {
                        session_id: session.session_id.clone(),
                    },
                ),
            ])));
        }
    }

    // 4. 快捷操作与偏好设置
    items.push(MenuItem::separator());
    let tray_update_label = match &snap.available_update {
        Some(ver) => match snap.lang {
            Lang::Zh => format!("发现新版本 v{}...", ver),
            Lang::En => format!("Update Available (v{})...", ver),
        },
        None => s.pick("检查更新...", "Check for Updates...").to_string(),
    };
    items.push(MenuItem::action(tray_update_label, CheckForUpdates));
    items.push(
        MenuItem::action(s.close_to_menu_bar(), ToggleCloseToMenuBar)
            .checked(snap.close_to_menu_bar),
    );
    items.push(MenuItem::action(s.settings(), OpenSettings));
    items.push(MenuItem::action(s.export_diagnostics(), ExportDiagnostics));
    items.push(MenuItem::separator());
    items.push(MenuItem::action(s.pick("退出 MPFM", "Quit MPFM"), QuitApp));

    items
}

fn format_connection_menu_label(conn: &ConnectionInfo) -> String {
    let proto = conn.protocol_type.to_uppercase();
    if conn.protocol_type == "s3" {
        if let Some(bucket) = conn.config.get("bucket").filter(|b| !b.is_empty()) {
            return format!("[{}] {} · {}", proto, conn.name, bucket);
        }
    }
    format!("[{}] {}", proto, conn.name)
}

fn build_tray_icon() -> gpui_tray::Result<TrayIcon> {
    #[cfg(target_os = "macos")]
    {
        use gpui_tray::{SymbolScale, SymbolWeight};
        if let Ok(icon) = TrayIcon::system_symbol("externaldrive.connected.to.line.below")
            .accessibility_description("MPFM")
            .point_size(15.0)
            .weight(SymbolWeight::Medium)
            .scale(SymbolScale::Medium)
            .build()
        {
            return Ok(icon);
        }
        if let Ok(icon) = TrayIcon::system_symbol("externaldrive")
            .accessibility_description("MPFM")
            .point_size(15.0)
            .weight(SymbolWeight::Medium)
            .scale(SymbolScale::Medium)
            .build()
        {
            return Ok(icon);
        }
    }

    // Windows / Linux 系统托盘使用内嵌应用图标（32x32 RGBA）
    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(decoded) = image::load_from_memory(super::APP_ICON_PNG) {
            let resized = decoded
                .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
                .to_rgba8();
            let (width, height) = resized.dimensions();
            if let Ok(icon) = TrayIcon::from_rgba(resized.into_raw(), width, height).build() {
                return Ok(icon);
            }
        }
    }

    // 兜底：32x32 模板图标
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 6..26 {
        for x in 4..28 {
            let is_tab = y < 10 && x < 14;
            let is_body = y >= 10;
            let is_border = (y == 6 && x < 14)
                || (y == 10 && x >= 14)
                || y == 25
                || x == 4
                || (x == 27 && y >= 10)
                || (x == 13 && y < 10);
            if (is_tab || is_body)
                && (is_border || ((12..=23).contains(&y) && (6..=25).contains(&x)))
            {
                let offset = ((y * SIZE + x) * 4) as usize;
                rgba[offset..offset + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }

    let builder = TrayIcon::from_rgba(rgba, SIZE, SIZE);
    #[cfg(target_os = "macos")]
    let builder = builder.scale_factor(2.0).template(true);
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::mount_config::MountBackendKind;
    use crate::mount::types::{ActiveMountUpload, MountMetricsSnapshot};
    use std::path::PathBuf;

    fn sample_mount(bytes_read: u64, status: MountStatus, read_only: bool) -> ActiveMountInfo {
        ActiveMountInfo {
            mount_id: "mount-1".to_string(),
            connection_id: "conn-s3".to_string(),
            connection_name: "DSP_S3".to_string(),
            protocol_type: "s3".to_string(),
            mount_point: PathBuf::from("/Users/test/MPFM/DSP_S3"),
            sub_prefix: "/".to_string(),
            read_only,
            backend: MountBackendKind::NfsLoopback,
            status,
            mounted_at: "2026-12-07T00:00:00Z".to_string(),
            metrics: MountMetricsSnapshot {
                bytes_read,
                bytes_written: bytes_read / 2,
                cache_hits: bytes_read / 4096,
                cache_misses: 3,
                disk_cache_bytes: 0,
                pending_uploads: 0,
                active_uploads: 0,
                failed_uploads: 0,
                active_upload_items: vec![ActiveMountUpload {
                    vfs_path: "/big.bin".to_string(),
                    uploaded_bytes: bytes_read,
                    total_bytes: 100_000_000,
                    bytes_per_sec: 12_000_000,
                }],
                conflicts: Vec::new(),
            },
            last_error: None,
        }
    }

    #[test]
    fn menu_signature_ignores_volatile_metrics_and_progress_ticks() {
        let mut snap1 = MenuBarSnapshot {
            active_mounts: vec![sample_mount(1024, MountStatus::Mounted, true)],
            has_active_transfer: true,
            transfer_summary: Some("Upload · big.zip (25%)".to_string()),
            transfer_menu_label: Some("Upload · big.zip".to_string()),
            transfer_percent: Some(25),
            ..Default::default()
        };
        let mut snap2 = snap1.clone();
        snap2.active_mounts = vec![sample_mount(999_999, MountStatus::Mounted, true)];
        snap2.transfer_summary = Some("Upload · big.zip (80%)".to_string());
        snap2.transfer_percent = Some(80);

        // Volatile throughput/progress ticks MUST NOT change MenuSignature (which would wipe open NSMenu mappings)
        assert_eq!(
            MenuSignature::from_snapshot(&snap1),
            MenuSignature::from_snapshot(&snap2)
        );

        // Structural changes (RO -> RW, status change, mount removed) MUST change MenuSignature
        snap1.active_mounts[0].read_only = false;
        assert_ne!(
            MenuSignature::from_snapshot(&snap1),
            MenuSignature::from_snapshot(&snap2)
        );
    }
}
