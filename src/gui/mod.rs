pub mod actions;
pub mod app_view;
pub mod file_manager;
pub mod i18n;
pub mod menu_bar;
pub mod models;
pub mod mount_dialog;
pub mod preview;
pub mod preview_modal;
pub mod settings_dialog;
pub mod sidebar;
pub mod updater_ui;

use std::future::Future;
use std::sync::{Arc, OnceLock};

use gpui_kit::component::{Icon, Theme, ThemeMode, TitleBar};
use gpui_kit::*;
use log::{error, info};

/// 内嵌应用图标（icons/icon.png）
pub const APP_ICON_PNG: &[u8] = include_bytes!("../../icons/icon.png");

static APP_ICON_IMAGE: OnceLock<Arc<gpui_kit::Image>> = OnceLock::new();

pub fn app_icon_image() -> Arc<gpui_kit::Image> {
    APP_ICON_IMAGE
        .get_or_init(|| {
            Arc::new(gpui_kit::Image::from_bytes(
                ImageFormat::Png,
                APP_ICON_PNG.to_vec(),
            ))
        })
        .clone()
}

/// 在 macOS 上将 Dock 和 ⌘Tab 应用切换器图标设置为内嵌的 `icons/icon.png`
#[cfg(target_os = "macos")]
fn set_macos_dock_icon() {
    use objc2::AnyThread;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{MainThreadMarker, NSData};

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(APP_ICON_PNG);
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        let app = NSApplication::sharedApplication(mtm);
        unsafe {
            app.setApplicationIconImage(Some(&image));
        }
    }
}

use crate::commands::config::{load_app_settings_sync, AppSettings};
use crate::core::paths::migrate_legacy_tauri_data;

use self::actions::*;
use self::app_view::MpfmApp;
use self::i18n::{Lang, Strings};
use self::menu_bar::{
    init_system_tray, install_app_menus, sync_menus_and_tray, MenuBarSnapshot, MpfmTrayHandle,
};

static TOKIO_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// 获取全局共享的 Tokio 多线程运行时（OpenDAL / reqwest / tokio::process 必须运行在 Tokio 上下文中）
pub fn tokio_runtime() -> &'static tokio::runtime::Runtime {
    TOKIO_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("mpfm-tokio")
            .build()
            .expect("failed to initialize Tokio runtime")
    })
}

/// 在 Tokio 运行时上执行异步 Future，并通过 `async_channel` 桥接回 GPUI 协程
pub fn spawn_tokio<F, T>(future: F) -> async_channel::Receiver<T>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    tokio_runtime().spawn(async move {
        let result = future.await;
        let _ = tx.send(result).await;
    });
    rx
}

/// 从 `gpui-kit-assets::AllAssets` 加载 Lucide SVG 图标的便捷构造器
pub fn lucide(name: &'static str) -> Icon {
    Icon::empty().path(format!("icons/{}.svg", name))
}

/// 全局保存主窗口句柄和根视图实体，方便 macOS 菜单栏 / Tray 随时唤起或派发命令
#[derive(Default)]
pub struct MainWindowState {
    pub window: Option<AnyWindowHandle>,
    pub app_entity: Option<Entity<MpfmApp>>,
    pub close_to_menu_bar: bool,
    pub quitting: bool,
}

impl Global for MainWindowState {}

pub fn apply_theme_mode(mode: &str, window: Option<&mut Window>, cx: &mut App) {
    match mode {
        "light" => Theme::change(ThemeMode::Light, window, cx),
        "dark" => Theme::change(ThemeMode::Dark, window, cx),
        _ => Theme::sync_system_appearance(window, cx),
    }
}

pub fn run_desktop_app() {
    // 1. 启动前执行旧版 Tauri (`com.mpfm.app`) 数据无损迁移
    let migration = migrate_legacy_tauri_data();
    if !migration.already_migrated
        && (!migration.migrated_files.is_empty() || !migration.migrated_sessions.is_empty())
    {
        info!(
            "已完成旧版数据迁移: 文件={:?}, 编辑会话={:?}",
            migration.migrated_files, migration.migrated_sessions
        );
    }

    // 预热 Tokio 运行时
    let _ = tokio_runtime();

    // 清理上次异常退出遗留的僵尸挂载（仅清理已死 PID 记录且绝不删除非空目录）
    let cleaned_mounts = crate::mount::MountManager::global().recover_stale_mounts_on_startup();
    if cleaned_mounts > 0 {
        info!("启动时已清理 {} 个异常遗留的本地挂载点", cleaned_mounts);
    }

    let initial_settings = load_app_settings_sync();

    let app = gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .with_quit_mode(QuitMode::Explicit);

    // macOS 点击 Dock 图标时若主窗口已隐藏/关闭，自动重新展示
    app.on_reopen(|cx| {
        let _ = open_or_show_main_window(cx, None);
    });

    app.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        #[cfg(target_os = "macos")]
        set_macos_dock_icon();

        let lang = Lang::from_code(&initial_settings.language);
        apply_theme_mode(&initial_settings.theme_mode, None, cx);

        cx.set_global(MainWindowState {
            window: None,
            app_entity: None,
            close_to_menu_bar: initial_settings.close_to_menu_bar,
            quitting: false,
        });

        cx.set_global(MenuBarSnapshot {
            lang,
            theme_mode: initial_settings.theme_mode.clone(),
            close_to_menu_bar: initial_settings.close_to_menu_bar,
            ..Default::default()
        });

        register_keybindings(cx);
        register_global_actions(cx);
        install_app_menus(cx);
        init_system_tray(cx);

        if let Err(err) = open_or_show_main_window(cx, Some(initial_settings.clone())) {
            error!("打开主窗口失败: {}", err);
            cx.quit();
            return;
        }

        cx.activate(true);
    });
}

fn register_keybindings(cx: &mut App) {
    // 跨平台主修饰键：macOS 使用 Cmd，Windows / Linux 使用 Ctrl
    #[cfg(target_os = "macos")]
    let mut bindings = vec![
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new("cmd-k", ToggleCommandPalette, None),
        KeyBinding::new("cmd-p", ToggleCommandPalette, None),
        KeyBinding::new("cmd-shift-e", ToggleEditSessions, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-n", NewConnection, None),
        KeyBinding::new("cmd-r", RefreshFiles, None),
        KeyBinding::new("cmd-r", ReloadConnections, Some("Sidebar")),
        KeyBinding::new("cmd-u", UploadSingleFile, None),
        KeyBinding::new("cmd-shift-n", CreateDirectory, None),
        KeyBinding::new("cmd-f", FocusSearch, None),
        KeyBinding::new("cmd-shift-c", CopyCurrentPath, None),
        KeyBinding::new("cmd-w", CloseActiveTab, None),
        KeyBinding::new("cmd-shift-w", CloseAllTabs, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("cmd-[", NavigateBack, None),
        KeyBinding::new("cmd-left", NavigateBack, Some("!Input")),
        KeyBinding::new("cmd-]", NavigateForward, None),
        KeyBinding::new("cmd-right", NavigateForward, Some("!Input")),
        KeyBinding::new("cmd-up", NavigateUp, None),
        KeyBinding::new("cmd-shift-h", NavigateRoot, None),
        KeyBinding::new("cmd-l", EditPath, None),
        KeyBinding::new("cmd-shift-[", PreviousTab, None),
        KeyBinding::new("cmd-shift-]", NextTab, None),
        KeyBinding::new("cmd-1", ActivateTabByIndex { index: 0 }, None),
        KeyBinding::new("cmd-2", ActivateTabByIndex { index: 1 }, None),
        KeyBinding::new("cmd-3", ActivateTabByIndex { index: 2 }, None),
        KeyBinding::new("cmd-4", ActivateTabByIndex { index: 3 }, None),
        KeyBinding::new("cmd-5", ActivateTabByIndex { index: 4 }, None),
        KeyBinding::new("cmd-6", ActivateTabByIndex { index: 5 }, None),
        KeyBinding::new("cmd-7", ActivateTabByIndex { index: 6 }, None),
        KeyBinding::new("cmd-8", ActivateTabByIndex { index: 7 }, None),
        KeyBinding::new("cmd-9", ActivateTabByIndex { index: 8 }, None),
        KeyBinding::new("cmd-m", MinimizeWindow, None),
    ];

    #[cfg(not(target_os = "macos"))]
    let mut bindings = vec![
        KeyBinding::new("ctrl-q", QuitApp, None),
        KeyBinding::new("ctrl-k", ToggleCommandPalette, None),
        KeyBinding::new("ctrl-p", ToggleCommandPalette, None),
        KeyBinding::new("ctrl-shift-e", ToggleEditSessions, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("ctrl-n", NewConnection, None),
        KeyBinding::new("ctrl-r", RefreshFiles, None),
        KeyBinding::new("ctrl-r", ReloadConnections, Some("Sidebar")),
        KeyBinding::new("ctrl-u", UploadSingleFile, None),
        KeyBinding::new("ctrl-shift-n", CreateDirectory, None),
        KeyBinding::new("ctrl-f", FocusSearch, None),
        KeyBinding::new("ctrl-shift-c", CopyCurrentPath, None),
        KeyBinding::new("ctrl-w", CloseActiveTab, None),
        KeyBinding::new("ctrl-shift-w", CloseAllTabs, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-[", NavigateBack, None),
        KeyBinding::new("ctrl-]", NavigateForward, None),
        KeyBinding::new("ctrl-up", NavigateUp, None),
        KeyBinding::new("ctrl-shift-h", NavigateRoot, None),
        KeyBinding::new("ctrl-l", EditPath, None),
        KeyBinding::new("ctrl-shift-[", PreviousTab, None),
        KeyBinding::new("ctrl-shift-]", NextTab, None),
        KeyBinding::new("ctrl-1", ActivateTabByIndex { index: 0 }, None),
        KeyBinding::new("ctrl-2", ActivateTabByIndex { index: 1 }, None),
        KeyBinding::new("ctrl-3", ActivateTabByIndex { index: 2 }, None),
        KeyBinding::new("ctrl-4", ActivateTabByIndex { index: 3 }, None),
        KeyBinding::new("ctrl-5", ActivateTabByIndex { index: 4 }, None),
        KeyBinding::new("ctrl-6", ActivateTabByIndex { index: 5 }, None),
        KeyBinding::new("ctrl-7", ActivateTabByIndex { index: 6 }, None),
        KeyBinding::new("ctrl-8", ActivateTabByIndex { index: 7 }, None),
        KeyBinding::new("ctrl-9", ActivateTabByIndex { index: 8 }, None),
    ];

    // 全平台通用浏览器 / 文件管理器导航快捷键
    bindings.extend([
        KeyBinding::new("f5", RefreshFiles, None),
        KeyBinding::new("alt-left", NavigateBack, None),
        KeyBinding::new("alt-right", NavigateForward, None),
        KeyBinding::new("alt-up", NavigateUp, None),
        KeyBinding::new("alt-home", NavigateRoot, None),
        KeyBinding::new("alt-d", EditPath, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
    ]);

    cx.bind_keys(bindings);
}

pub fn open_or_show_main_window(
    cx: &mut App,
    initial_settings: Option<AppSettings>,
) -> gpui_kit::Result<()> {
    if let Some(handle) = cx
        .try_global::<MainWindowState>()
        .and_then(|state| state.window)
    {
        let alive = cx
            .update_window(handle, |_, window, cx| {
                cx.activate(true);
                window.activate_window();
            })
            .is_ok();
        if alive {
            return Ok(());
        }
    }

    let settings = initial_settings.unwrap_or_else(load_app_settings_sync);
    let lang = Lang::from_code(&settings.language);
    let window_title = Strings(lang).app_title().to_string();

    let bounds = Bounds::centered(None, size(px(1240.0), px(820.0)), cx);
    let mut options = TitleBar::window_options();
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    options.window_min_size = Some(size(px(860.0), px(600.0)));
    if let Some(tb) = options.titlebar.as_mut() {
        tb.title = Some(window_title.clone().into());
    }

    let (window_handle, app_entity) = gpui_kit::open_window(options, cx, |window, cx| {
        window.set_window_title(&window_title);
        apply_theme_mode(&settings.theme_mode, Some(window), cx);

        // 关闭主窗口时：如果开启了“驻留菜单栏”，则隐藏应用而不是直接退出
        window.on_window_should_close(cx, |_window, cx| {
            let state = cx.try_global::<MainWindowState>();
            let quitting = state.map(|s| s.quitting).unwrap_or(false);
            let close_to_menu_bar = state.map(|s| s.close_to_menu_bar).unwrap_or(false);
            if !quitting && close_to_menu_bar {
                #[cfg(target_os = "macos")]
                {
                    cx.hide();
                    return false;
                }
                #[cfg(not(target_os = "macos"))]
                {
                    return true;
                }
            }
            if !quitting {
                // 未开启驻留菜单栏时，关闭主窗口即退出应用：先安全卸载所有活跃挂载
                unmount_all_before_quit();
                if let Some(tray) = cx.try_global::<MpfmTrayHandle>().map(|h| h.0.clone()) {
                    let _ = tray.close(cx);
                }
                cx.quit();
            }
            true
        });

        cx.new(|cx| MpfmApp::new(settings, window, cx))
    })?;

    cx.update_global::<MainWindowState, _>(|state, _| {
        state.window = Some(window_handle);
        state.app_entity = Some(app_entity);
    });

    cx.activate(true);
    Ok(())
}

fn dispatch_to_app(
    cx: &mut App,
    show_window: bool,
    f: impl FnOnce(&mut MpfmApp, &mut Window, &mut Context<MpfmApp>) + 'static,
) {
    // GPUI 在派发窗口内快捷键 / 菜单 Action 时，当前窗口已通过 `Option::take()` 从 `cx.windows`
    // 借出；若在 `cx.on_action` 中同步调用 `cx.update_window` 会必然返回 `window not found`。
    // 必须通过 `cx.defer` 延迟到当前 `App::update` 周期结束、窗口归还 `cx.windows` 后再执行。
    cx.defer(move |cx| {
        if show_window {
            let _ = open_or_show_main_window(cx, None);
        }
        let Some((handle, entity)) = cx
            .try_global::<MainWindowState>()
            .and_then(|state| state.window.zip(state.app_entity.clone()))
        else {
            return;
        };
        let _ = cx.update_window(handle, |_, window, cx| {
            entity.update(cx, |app, cx| f(app, window, cx));
        });
    });
}

fn unmount_all_before_quit() {
    let active = crate::mount::MountManager::global().list_active();
    if active.is_empty() {
        return;
    }
    info!(
        "退出 MPFM 前正在刷盘并安全弹出 {} 个本地挂载卷...",
        active.len()
    );
    tokio_runtime().block_on(async {
        // 先执行优雅卸载（等待所有活跃及待传写回完成，不强制截断上传）
        let graceful = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            crate::mount::MountManager::global().unmount_all(false),
        )
        .await;

        let need_force = match graceful {
            Ok(errs) if errs.is_empty() => false,
            Ok(errs) => {
                log::warn!("优雅弹出部分挂载未完成（可能正被占用）: {:?}", errs);
                true
            }
            Err(_) => {
                log::warn!("等待挂载体刷盘超时（15s），未完成上传的修改已持久化保存在本地 spool-manifest.json，重挂后自动恢复");
                true
            }
        };

        if need_force {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(4),
                crate::mount::MountManager::global().unmount_all(true),
            )
            .await;
        }
    });
}

fn register_global_actions(cx: &mut App) {
    cx.on_action(|_: &QuitApp, cx| {
        cx.update_global::<MainWindowState, _>(|state, _| {
            state.quitting = true;
        });
        unmount_all_before_quit();
        if let Some(tray) = cx.try_global::<MpfmTrayHandle>().map(|h| h.0.clone()) {
            let _ = tray.close(cx);
        }
        cx.quit();
    });

    cx.on_action(|_: &ShowMainWindow, cx| {
        cx.defer(|cx| {
            let _ = open_or_show_main_window(cx, None);
        });
    });

    cx.on_action(|_: &AboutApp, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.open_about_dialog(window, cx);
        });
    });

    cx.on_action(|_: &CheckForUpdates, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.check_for_updates_manual(window, cx);
        });
    });

    cx.on_action(|_: &OpenSettings, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.open_settings_dialog(window, cx);
        });
    });

    cx.on_action(|_: &ToggleCommandPalette, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.toggle_command_palette(window, cx);
        });
    });

    cx.on_action(|_: &ToggleEditSessions, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.toggle_edit_sessions_popover(window, cx);
        });
    });

    cx.on_action(|_: &ToggleMountsPopover, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.toggle_mounts_popover(window, cx);
        });
    });

    cx.on_action(|_: &UnmountAllMounts, cx| {
        let has_window = cx
            .try_global::<MainWindowState>()
            .and_then(|s| s.window)
            .is_some();
        if has_window {
            dispatch_to_app(cx, false, |app, window, cx| {
                app.unmount_all_mounts_flow(false, window, cx);
            });
        } else {
            let rx =
                spawn_tokio(
                    async move { crate::commands::mount::unmount_all_connections(false).await },
                );
            cx.spawn(async move |cx| {
                let _ = rx.recv().await;
                cx.update(|cx| {
                    let latest = crate::commands::mount::list_active_mounts();
                    cx.update_global::<MenuBarSnapshot, _>(|snap, _| {
                        snap.active_mounts = latest;
                    });
                    sync_menus_and_tray(cx);
                });
            })
            .detach();
        }
    });

    cx.on_action(|action: &MountConnectionAction, cx| {
        let cid = action.connection_id.clone();
        dispatch_to_app(cx, false, move |app, window, cx| {
            app.quick_mount_connection(&cid, window, cx);
        });
    });

    cx.on_action(|action: &UnmountConnectionAction, cx| {
        let cid = action.connection_id.clone();
        let has_window = cx
            .try_global::<MainWindowState>()
            .and_then(|s| s.window)
            .is_some();
        if has_window {
            dispatch_to_app(cx, false, move |app, window, cx| {
                app.unmount_connection_flow(&cid, false, window, cx);
            });
        } else {
            let rx =
                spawn_tokio(
                    async move { crate::commands::mount::unmount_connection(cid, false).await },
                );
            cx.spawn(async move |cx| {
                if let Ok(Err(err)) = rx.recv().await {
                    log::warn!("后台安全弹出挂载失败: {}", err);
                }
                cx.update(|cx| {
                    let latest = crate::commands::mount::list_active_mounts();
                    cx.update_global::<MenuBarSnapshot, _>(|snap, _| {
                        snap.active_mounts = latest;
                    });
                    sync_menus_and_tray(cx);
                });
            })
            .detach();
        }
    });

    cx.on_action(|action: &RevealMountAction, cx| {
        let cid = action.connection_id.clone();
        // 直接从 MountManager 查询最新挂载路径并在后台线程唤起 Finder/文件管理器，
        // 不依赖主窗口是否显示，也不会阻塞 GPUI 主事件循环。
        let mount_point = crate::commands::mount::list_active_mounts()
            .into_iter()
            .find(|m| m.connection_id == cid)
            .map(|m| m.mount_point);
        let Some(mp) = mount_point else {
            log::warn!("未能找到连接 {} 的活跃挂载点", cid);
            return;
        };
        let rx = spawn_tokio(async move {
            tokio::task::spawn_blocking(move || {
                crate::commands::mount::reveal_mount_in_file_manager(&mp)
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r)
        });
        cx.spawn(async move |cx| {
            if let Ok(Err(err)) = rx.recv().await {
                log::warn!("在文件管理器中打开挂载目录失败: {}", err);
                cx.update(|cx| {
                    dispatch_to_app(cx, false, move |_app, window, cx| {
                        MpfmApp::notify_error(err, window, cx);
                    });
                });
            }
        })
        .detach();
    });

    cx.on_action(|action: &CopyMountPathAction, cx| {
        let cid = action.connection_id.clone();
        if let Some(m) = crate::commands::mount::list_active_mounts()
            .into_iter()
            .find(|m| m.connection_id == cid)
        {
            let text = m.mount_point.display().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            dispatch_to_app(cx, false, move |app, window, cx| {
                let msg = match app.lang {
                    Lang::Zh => format!("已复制挂载路径: {}", text),
                    Lang::En => format!("Copied mount path: {}", text),
                };
                MpfmApp::notify_info(msg, window, cx);
            });
        }
    });

    cx.on_action(|action: &RefreshMountCacheAction, cx| {
        let cid = action.connection_id.clone();
        crate::commands::mount::refresh_mount_cache(&cid);
        dispatch_to_app(cx, false, |app, window, cx| {
            MpfmApp::notify_info(
                Strings(app.lang).pick("已刷新挂载目录缓存", "Refreshed mount metadata cache"),
                window,
                cx,
            );
        });
    });

    cx.on_action(|action: &FlushMountAction, cx| {
        let cid = action.connection_id.clone();
        let has_window = cx
            .try_global::<MainWindowState>()
            .and_then(|s| s.window)
            .is_some();
        if has_window {
            dispatch_to_app(cx, false, move |app, window, cx| {
                app.flush_mount_flow(&cid, window, cx);
            });
        } else {
            let rx = spawn_tokio(async move { crate::commands::mount::flush_mount(cid).await });
            cx.spawn(async move |cx| {
                if let Ok(Err(err)) = rx.recv().await {
                    log::warn!("后台同步挂载写回队列失败: {}", err);
                }
                cx.update(|cx| {
                    let latest = crate::commands::mount::list_active_mounts();
                    cx.update_global::<MenuBarSnapshot, _>(|snap, _| {
                        snap.active_mounts = latest;
                    });
                    sync_menus_and_tray(cx);
                });
            })
            .detach();
        }
    });

    cx.on_action(|action: &OpenMountOptionsAction, cx| {
        let cid = action.connection_id.clone();
        dispatch_to_app(cx, true, move |app, window, cx| {
            app.open_mount_options_dialog(&cid, window, cx);
        });
    });

    cx.on_action(|action: &ActivateTabByIndex, cx| {
        let index = action.index;
        dispatch_to_app(cx, false, move |app, window, cx| {
            app.activate_tab_by_index(index, window, cx);
        });
    });

    cx.on_action(|_: &ToggleSidebar, cx| {
        dispatch_to_app(cx, false, |app, _window, cx| {
            app.toggle_sidebar(cx);
        });
    });

    cx.on_action(|_: &ToggleCloseToMenuBar, cx| {
        let new_val = !cx
            .try_global::<MainWindowState>()
            .map(|s| s.close_to_menu_bar)
            .unwrap_or(true);
        cx.update_global::<MainWindowState, _>(|state, _| {
            state.close_to_menu_bar = new_val;
        });
        dispatch_to_app(cx, false, move |app, _window, cx| {
            app.set_close_to_menu_bar(new_val, cx);
        });
        cx.update_global::<MenuBarSnapshot, _>(|snap, _| {
            snap.close_to_menu_bar = new_val;
        });
        sync_menus_and_tray(cx);
    });

    cx.on_action(|_: &NewConnection, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.open_add_connection_dialog(None, window, cx);
        });
    });

    cx.on_action(|_: &ReloadConnections, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.reload_connections_async(window, cx);
        });
    });

    cx.on_action(|_: &ImportConnections, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.open_import_connections_dialog(window, cx);
        });
    });

    cx.on_action(|_: &ExportConnections, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.confirm_and_export_all_connections(window, cx);
        });
    });

    cx.on_action(|action: &OpenConnectionAction, cx| {
        let conn_id = action.connection_id.clone();
        dispatch_to_app(cx, true, move |app, window, cx| {
            app.select_or_open_connection(&conn_id, window, cx);
        });
    });

    cx.on_action(|action: &FinishEditSessionAction, cx| {
        let session_id = action.session_id.clone();
        dispatch_to_app(cx, true, move |app, window, cx| {
            app.finish_edit_session_by_id(session_id, "normal".to_string(), None, window, cx);
        });
    });

    cx.on_action(|action: &ReopenEditSessionAction, cx| {
        let session_id = action.session_id.clone();
        dispatch_to_app(cx, false, move |app, window, cx| {
            app.reopen_edit_session_by_id(session_id, None, window, cx);
        });
    });

    cx.on_action(|_: &UploadSingleFile, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.trigger_upload_single_file(window, cx);
        });
    });

    cx.on_action(|_: &UploadBatchFiles, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.trigger_upload_batch_files(window, cx);
        });
    });

    cx.on_action(|_: &UploadFolder, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.trigger_upload_folder(window, cx);
        });
    });

    cx.on_action(|_: &CreateDirectory, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.open_create_directory_dialog(window, cx);
        });
    });

    cx.on_action(|_: &RefreshFiles, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.refresh_active_tab(window, cx);
        });
    });

    cx.on_action(|_: &NavigateBack, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.navigate_active_tab_back(window, cx);
        });
    });

    cx.on_action(|_: &NavigateForward, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.navigate_active_tab_forward(window, cx);
        });
    });

    cx.on_action(|_: &NavigateUp, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.navigate_active_tab_up(window, cx);
        });
    });

    cx.on_action(|_: &NavigateRoot, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.navigate_active_tab_to("/".to_string(), window, cx);
        });
    });

    cx.on_action(|_: &EditPath, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.start_inline_path_edit(window, cx);
        });
    });

    cx.on_action(|_: &PreviousTab, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.switch_active_tab_relative(-1, window, cx);
        });
    });

    cx.on_action(|_: &NextTab, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.switch_active_tab_relative(1, window, cx);
        });
    });

    cx.on_action(|_: &CloseOverlay, cx| {
        dispatch_to_app(cx, false, |app, _window, cx| {
            app.close_top_overlay(cx);
        });
    });

    cx.on_action(|_: &FocusSearch, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.focus_search_input(window, cx);
        });
    });

    cx.on_action(|_: &CopyCurrentPath, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.copy_active_path(window, cx);
        });
    });

    cx.on_action(|_: &CloseActiveTab, cx| {
        dispatch_to_app(cx, false, |app, _window, cx| {
            app.close_active_tab(cx);
        });
    });

    cx.on_action(|_: &CloseOtherTabs, cx| {
        dispatch_to_app(cx, false, |app, _window, cx| {
            app.close_other_tabs(cx);
        });
    });

    cx.on_action(|_: &CloseAllTabs, cx| {
        dispatch_to_app(cx, false, |app, _window, cx| {
            app.close_all_tabs(cx);
        });
    });

    cx.on_action(|_: &CancelActiveTransfer, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.cancel_active_transfer(window, cx);
        });
    });

    cx.on_action(|_: &ExportDiagnostics, cx| {
        dispatch_to_app(cx, true, |app, window, cx| {
            app.export_diagnostics_flow(window, cx);
        });
    });

    cx.on_action(|_: &CopyDiagnostics, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.copy_diagnostics_flow(window, cx);
        });
    });

    cx.on_action(|_: &OpenLogsFolder, cx| {
        if let Some(dir) = crate::utils::logger::log_dir() {
            let _ = std::fs::create_dir_all(&dir);
            cx.reveal_path(&dir);
        }
    });

    cx.on_action(|_: &SetLanguageZh, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.set_language(Lang::Zh, window, cx);
        });
    });

    cx.on_action(|_: &SetLanguageEn, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.set_language(Lang::En, window, cx);
        });
    });

    cx.on_action(|_: &SetThemeSystem, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.set_theme_mode("system", window, cx);
        });
    });

    cx.on_action(|_: &SetThemeLight, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.set_theme_mode("light", window, cx);
        });
    });

    cx.on_action(|_: &SetThemeDark, cx| {
        dispatch_to_app(cx, false, |app, window, cx| {
            app.set_theme_mode("dark", window, cx);
        });
    });

    cx.on_action(|_: &MinimizeWindow, cx| {
        cx.defer(|cx| {
            if let Some(handle) = cx.try_global::<MainWindowState>().and_then(|s| s.window) {
                let _ = cx.update_window(handle, |_, window, _| {
                    window.minimize_window();
                });
            }
        });
    });

    cx.on_action(|_: &ZoomWindow, cx| {
        cx.defer(|cx| {
            if let Some(handle) = cx.try_global::<MainWindowState>().and_then(|s| s.window) {
                let _ = cx.update_window(handle, |_, window, _| {
                    window.zoom_window();
                });
            }
        });
    });
}
