//! The server's tray icon.
//!
//! [`run`] shows a tray icon on the calling thread, which must be the main thread, and runs
//! the server on a background thread. The icon's menu shows the server's status and has
//! entries to open the server in a browser, turn starting at login on or off, and quit.
//!
//! On Linux and the BSDs the icon is a `StatusNotifierItem` served over D-Bus, which KDE,
//! GNOME (with the `AppIndicator` extension) and most other desktops show. macOS and Windows
//! use their native status bar and notification area.

use std::{panic::AssertUnwindSafe, sync::Arc, thread::JoinHandle};

use tray_icon::{
    TrayIcon, TrayIconBuilder,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

pub use crate::tray_state::ServerStatus;
use crate::{
    icon::{ICON_ICO, IconError, decode_ico},
    tray_state::{MenuAction, TrayEffect, TrayInput, TrayState},
};

type Sink = Arc<dyn Fn(TrayInput) + Send + Sync>;

/// What the tray menu offers.
#[derive(Debug, Default)]
pub struct TrayOptions {
    /// The page "Open in browser" opens. The entry is hidden without one.
    pub browser_url: Option<String>,
    /// Controls starting at login. The entry is hidden without one.
    #[cfg(feature = "autostart")]
    pub start_at_login: Option<crate::autostart::StartAtLogin>,
}

/// Errors from showing the tray icon.
#[derive(Debug, thiserror::Error)]
pub enum TrayError {
    /// The tray menu could not be built.
    #[error(transparent)]
    Menu(#[from] tray_icon::menu::Error),
    /// The icon image could not be decoded.
    #[error(transparent)]
    Icon(#[from] IconError),
    /// The icon image was rejected by the platform.
    #[error(transparent)]
    BadIcon(#[from] tray_icon::BadIcon),
    /// The tray icon could not be created.
    #[error(transparent)]
    Tray(#[from] tray_icon::Error),
}

/// The server's link to the tray icon: reports status to it and hears when the user quits.
#[derive(Clone)]
pub struct TrayHandle {
    sink: Sink,
    stop: flume::Receiver<()>,
}

impl std::fmt::Debug for TrayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrayHandle").finish_non_exhaustive()
    }
}

impl TrayHandle {
    /// Shows `status` in the tray menu.
    pub fn set_status(&self, status: ServerStatus) {
        (self.sink)(TrayInput::Status(status));
    }

    /// Resolves when the user chooses "Quit" in the tray menu. The server should then stop.
    pub async fn stop_requested(&self) {
        if self.stop.recv_async().await.is_err() {
            // The tray is gone without asking to stop, so this never resolves.
            std::future::pending::<()>().await;
        }
    }
}

/// Shows the tray icon on this thread and runs `server` on a background thread until it
/// returns.
///
/// Call this from the main thread: macOS only allows the tray on the main thread. If the
/// icon cannot be shown, a warning is logged and the server runs without it.
///
/// On macOS and Windows the process exits when the server stops, with exit code 1 if it
/// failed, so this does not return there.
///
/// # Errors
///
/// * Returns the error `server` returned
/// * Returns an error if the server thread cannot be started
///
/// # Panics
///
/// * Re-raises a panic from `server`
pub fn run<S>(options: TrayOptions, server: S) -> std::io::Result<()>
where
    S: FnOnce(TrayHandle) -> std::io::Result<()> + Send + 'static,
{
    platform::run(options, server)
}

/// The tray icon and the menu items that change.
struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    start_at_login: Option<CheckMenuItem>,
}

impl Tray {
    fn build(state: &TrayState) -> Result<Self, TrayError> {
        let menu = Menu::new();

        let status = MenuItem::new(state.status().label(), false, None);
        menu.append(&status)?;
        menu.append(&PredefinedMenuItem::separator())?;

        if state.browser_url().is_some() {
            menu.append(&MenuItem::with_id(
                MenuAction::OpenInBrowser.id(),
                "Open in browser",
                true,
                None,
            ))?;
        }

        let start_at_login = state.start_at_login().map(|checked| {
            CheckMenuItem::with_id(
                MenuAction::ToggleStartAtLogin.id(),
                "Start at login",
                true,
                checked,
                None,
            )
        });
        if let Some(item) = &start_at_login {
            menu.append(item)?;
        }

        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&MenuItem::with_id(
            MenuAction::Quit.id(),
            "Quit MoosicBox server",
            true,
            None,
        ))?;

        let image = decode_ico(ICON_ICO)?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(state.tooltip())
            .with_icon(tray_icon::Icon::from_rgba(
                image.pixels,
                image.width,
                image.height,
            )?)
            .build()?;

        Ok(Self {
            icon,
            status,
            start_at_login,
        })
    }

    fn show_status(&self, state: &TrayState) {
        self.status.set_text(state.status().label());
        if let Err(e) = self.icon.set_tooltip(Some(state.tooltip())) {
            log::warn!("Could not update the tray tooltip: {e}");
        }
    }

    fn show_start_at_login(&self, enabled: Option<bool>) {
        if let (Some(item), Some(enabled)) = (&self.start_at_login, enabled) {
            item.set_checked(enabled);
        }
    }
}

/// Applies tray inputs to the state and carries out the effects.
struct Runner {
    state: TrayState,
    tray: Option<Tray>,
    stop: flume::Sender<()>,
    #[cfg(feature = "autostart")]
    start_at_login: Option<crate::autostart::StartAtLogin>,
}

impl Runner {
    fn new(options: TrayOptions, stop: flume::Sender<()>) -> Self {
        #[cfg(feature = "autostart")]
        let (start_at_login, enabled) =
            options
                .start_at_login
                .map_or((None, None), |control| match control.is_enabled() {
                    Ok(enabled) => (Some(control), Some(enabled)),
                    Err(e) => {
                        log::warn!("Could not read whether the server starts at login: {e}");
                        (None, None)
                    }
                });
        #[cfg(not(feature = "autostart"))]
        let enabled = None;

        Self {
            state: TrayState::new(options.browser_url, enabled),
            tray: None,
            stop,
            #[cfg(feature = "autostart")]
            start_at_login,
        }
    }

    fn show(&mut self) {
        match Tray::build(&self.state) {
            Ok(tray) => self.tray = Some(tray),
            Err(e) => log::warn!("Could not show the tray icon, running without it: {e}"),
        }
    }

    /// Handles `input`, returning the exit code once the tray should close.
    fn handle(&mut self, input: TrayInput) -> Option<i32> {
        for effect in self.state.update(input) {
            match effect {
                TrayEffect::ShowStatus(_) => {
                    if let Some(tray) = &self.tray {
                        tray.show_status(&self.state);
                    }
                }
                TrayEffect::OpenUrl(url) => {
                    if let Err(e) = open::that_detached(&url) {
                        log::warn!("Could not open {url}: {e}");
                    }
                }
                TrayEffect::SetStartAtLogin(enabled) => self.set_start_at_login(enabled),
                TrayEffect::StopServer => {
                    log::info!("Stopping the server from the tray menu");
                    let _ = self.stop.send(());
                }
                TrayEffect::Exit(code) => {
                    self.tray = None;
                    return Some(code);
                }
            }
        }
        None
    }

    #[cfg_attr(
        not(feature = "autostart"),
        allow(clippy::needless_pass_by_ref_mut, clippy::unused_self)
    )]
    fn set_start_at_login(&mut self, enabled: bool) {
        #[cfg(feature = "autostart")]
        if let Some(control) = &self.start_at_login {
            match control.set_enabled(enabled) {
                Ok(()) => self.state.set_start_at_login(enabled),
                Err(e) => log::warn!("Could not change whether the server starts at login: {e}"),
            }
        }
        #[cfg(not(feature = "autostart"))]
        let _ = enabled;

        // The menu toggles the check mark itself, so put back the real state if it failed.
        if let Some(tray) = &self.tray {
            tray.show_start_at_login(self.state.start_at_login());
        }
    }
}

fn forward_menu_events(sink: Sink) {
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if let Some(action) = MenuAction::from_id(event.id().as_ref()) {
            sink(TrayInput::Menu(action));
        }
    })));
}

/// Runs `server` on its own thread and reports to `sink` when it stops, even by panicking.
fn spawn_server<S>(
    server: S,
    handle: TrayHandle,
    sink: Sink,
) -> std::io::Result<JoinHandle<std::io::Result<()>>>
where
    S: FnOnce(TrayHandle) -> std::io::Result<()> + Send + 'static,
{
    std::thread::Builder::new()
        .name("moosicbox server".to_string())
        .spawn(
            move || match std::panic::catch_unwind(AssertUnwindSafe(|| server(handle))) {
                Ok(result) => {
                    sink(TrayInput::ServerExited {
                        error: result.as_ref().err().map(ToString::to_string),
                    });
                    result
                }
                Err(panic) => {
                    sink(TrayInput::ServerExited {
                        error: Some("the server panicked".to_string()),
                    });
                    std::panic::resume_unwind(panic)
                }
            },
        )
}

/// Linux and the BSDs: the D-Bus tray needs no event loop, so this thread just waits for
/// menu events and server updates.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use std::sync::Arc;

    use super::{Runner, Sink, TrayHandle, TrayOptions, forward_menu_events, spawn_server};

    pub fn run<S>(options: TrayOptions, server: S) -> std::io::Result<()>
    where
        S: FnOnce(TrayHandle) -> std::io::Result<()> + Send + 'static,
    {
        let (tx, rx) = flume::unbounded();
        let sink: Sink = Arc::new(move |input| {
            let _ = tx.send(input);
        });
        forward_menu_events(sink.clone());

        let (stop_tx, stop_rx) = flume::unbounded();
        let mut runner = Runner::new(options, stop_tx);
        runner.show();

        let handle = TrayHandle {
            sink: sink.clone(),
            stop: stop_rx,
        };
        let server = spawn_server(server, handle, sink)?;

        while let Ok(input) = rx.recv() {
            if runner.handle(input).is_some() {
                break;
            }
        }
        drop(runner);

        server
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}

/// macOS and Windows: the tray needs the platform event loop running on the main thread.
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod platform {
    use std::sync::{Arc, Mutex};

    use tao::{
        event::{Event, StartCause},
        event_loop::{ControlFlow, EventLoopBuilder},
    };

    use super::{Runner, Sink, TrayHandle, TrayOptions, forward_menu_events, spawn_server};
    use crate::tray_state::TrayInput;

    pub fn run<S>(options: TrayOptions, server: S) -> std::io::Result<()>
    where
        S: FnOnce(TrayHandle) -> std::io::Result<()> + Send + 'static,
    {
        #[allow(unused_mut)]
        let mut event_loop = EventLoopBuilder::<TrayInput>::with_user_event().build();

        // Keep the server out of the Dock and the app switcher; it only has the tray icon.
        #[cfg(target_os = "macos")]
        {
            use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS as _};
            event_loop.set_activation_policy(ActivationPolicy::Accessory);
        }

        let proxy = Mutex::new(event_loop.create_proxy());
        let sink: Sink = Arc::new(move |input| {
            if let Ok(proxy) = proxy.lock() {
                let _ = proxy.send_event(input);
            }
        });
        forward_menu_events(sink.clone());

        let (stop_tx, stop_rx) = flume::unbounded();
        let mut runner = Runner::new(options, stop_tx);
        let mut pending = Some((
            server,
            TrayHandle {
                sink: sink.clone(),
                stop: stop_rx,
            },
            sink,
        ));

        event_loop.run(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;

            match event {
                // The tray can only be created once the event loop is running.
                Event::NewEvents(StartCause::Init) => {
                    runner.show();
                    if let Some((server, handle, sink)) = pending.take()
                        && let Err(e) = spawn_server(server, handle, sink.clone())
                    {
                        sink(TrayInput::ServerExited {
                            error: Some(format!("Could not start the server thread: {e}")),
                        });
                    }
                }
                Event::UserEvent(input) => {
                    if let TrayInput::ServerExited { error: Some(error) } = &input {
                        log::error!("Server stopped: {error}");
                    }
                    if let Some(code) = runner.handle(input) {
                        *control_flow = ControlFlow::ExitWithCode(code);
                    }
                }
                _ => {}
            }
        })
    }
}
