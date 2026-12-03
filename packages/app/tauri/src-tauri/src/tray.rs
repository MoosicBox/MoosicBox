//! The system tray icon, which keeps the app reachable while its window is
//! hidden, and keeping the app running there when the window closes.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{
    AppHandle, Manager as _, Window, WindowEvent,
    menu::{Menu, MenuItem},
    tray::{MouseButton, TrayIconBuilder, TrayIconEvent},
};

/// Whether the tray icon was added.
static AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Whether the tray icon is there to bring back a hidden window.
pub fn available() -> bool {
    AVAILABLE.load(Ordering::SeqCst)
}

/// Adds the tray icon, whose menu shows the window or quits.
///
/// # Errors
///
/// * If the tray icon or its menu can't be created
pub fn init(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Show MoosicBox", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;

    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("MoosicBox")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    AVAILABLE.store(true, Ordering::SeqCst);

    Ok(())
}

/// Hides the window instead of closing it when the app keeps running in the
/// tray, as long as the tray is there to bring it back.
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    if !available() {
        return;
    }
    api.prevent_close();

    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        let keep_running = crate::STATE.close_to_tray().await.unwrap_or_else(|e| {
            log::warn!("Couldn't read the close to tray setting: {e:?}");
            false
        });
        let result = if keep_running {
            window.hide()
        } else {
            window.destroy()
        };
        if let Err(e) = result {
            log::error!("Failed to close the window: {e:?}");
        }
    });
}

fn show_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Err(e) = window
        .show()
        .and_then(|()| window.unminimize())
        .and_then(|()| window.set_focus())
    {
        log::error!("Failed to show the window: {e:?}");
    }
}
