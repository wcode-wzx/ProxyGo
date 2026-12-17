use crate::AppState;
use serde::Serialize;
use std::{sync::atomic::Ordering, time::Duration};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Manager, WindowEvent, Wry,
};
use tauri_plugin_autostart::ManagerExt;

const TRAY_ID: &str = "proxygo";

pub fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event {
        // Never hide the only window if the desktop couldn't create a tray.
        if window.label() == "main"
            && window.app_handle().tray_by_id(TRAY_ID).is_some()
            && window.hide().is_ok()
        {
            api.prevent_close();
        }
    }
}

fn create_tray(app: &AppHandle) -> tauri::Result<MenuItem<Wry>> {
    let status = MenuItem::new(app, "暂无运行中的隧道", false, None::<&str>)?;
    let show = MenuItem::with_id(app, "show-main", "打开 ProxyGo", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit-app", "退出并停止全部隧道", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&status, &show, &separator, &quit])?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(tauri::include_image!("icons/icon.png"))
        .tooltip("ProxyGo")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show-main" => show_main(app),
            "quit-app" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(status)
}

pub fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let status = create_tray(&handle)
        .map_err(|error| eprintln!("无法创建系统托盘：{error}"))
        .ok();
    let restored = app.state::<AppState>().restore_tunnels();
    if status.is_none() || restored.is_err() || !std::env::args().any(|arg| arg == "--autostart") {
        show_main(&handle);
    }
    std::thread::spawn(move || {
        let state = handle.state::<AppState>();
        let mut previous = (0, 0);
        while state.monitor_running.load(Ordering::Relaxed) {
            let counts = state.monitor_tunnels();
            if counts != previous {
                if let Some(item) = &status {
                    let (connected, pending) = counts;
                    let _ = item.set_text(format!("已连接 {connected} 条隧道 · 连接中 {pending}"));
                }
                previous = counts;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    Ok(())
}

#[derive(Serialize)]
pub struct StartupSettings {
    autostart: bool,
    tray: bool,
}

#[tauri::command]
pub fn startup_settings(app: AppHandle) -> Result<StartupSettings, String> {
    Ok(StartupSettings {
        autostart: app
            .autolaunch()
            .is_enabled()
            .map_err(|e| format!("读取登录启动设置失败：{e}"))?,
        tray: app.tray_by_id(TRAY_ID).is_some(),
    })
}

#[tauri::command]
pub fn set_autostart(app: AppHandle, enabled: bool) -> Result<StartupSettings, String> {
    let launcher = app.autolaunch();
    if enabled {
        launcher.enable()
    } else {
        launcher.disable()
    }
    .map_err(|e| format!("修改登录启动设置失败：{e}"))?;
    startup_settings(app)
}
