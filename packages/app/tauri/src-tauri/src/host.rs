//! What the desktop and mobile shell can do for the `HyperChad` app: the
//! system folder and file pickers, the servers found on the local network, and the
//! system tray.

use moosicbox_app_native::host::{DiscoveredServer, Host, HostFuture};
use tauri::AppHandle;

/// The Tauri shell, registered with the `HyperChad` app at startup.
pub struct TauriHost {
    #[cfg_attr(not(desktop), allow(dead_code))]
    app: AppHandle,
}

impl TauriHost {
    /// Creates the host for the app with the given handle.
    #[must_use]
    pub const fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl Host for TauriHost {
    fn can_pick_folders(&self) -> bool {
        cfg!(desktop)
    }

    fn pick_folder<'a>(&'a self, title: &'a str) -> HostFuture<'a, Option<String>> {
        Box::pin(async move {
            #[cfg(desktop)]
            {
                use tauri_plugin_dialog::DialogExt as _;

                let (tx, rx) = flume::bounded(1);
                self.app
                    .dialog()
                    .file()
                    .set_title(title)
                    .pick_folder(move |folder| {
                        let _ = tx.send(folder);
                    });

                rx.recv_async()
                    .await
                    .ok()
                    .flatten()
                    .and_then(|folder| folder.into_path().ok())
                    .map(|path| path.to_string_lossy().into_owned())
            }

            // Mobile platforms have no folder picker
            #[cfg(not(desktop))]
            {
                let _ = title;
                None
            }
        })
    }

    fn can_pick_files(&self) -> bool {
        cfg!(desktop)
    }

    fn pick_file<'a>(
        &'a self,
        title: &'a str,
        extensions: &'a [&'a str],
    ) -> HostFuture<'a, Option<String>> {
        Box::pin(async move {
            #[cfg(desktop)]
            {
                use tauri_plugin_dialog::DialogExt as _;

                let (tx, rx) = flume::bounded(1);
                let mut dialog = self.app.dialog().file().set_title(title);
                if !extensions.is_empty() {
                    dialog = dialog.add_filter(title, extensions);
                }
                dialog.pick_file(move |file| {
                    let _ = tx.send(file);
                });

                rx.recv_async()
                    .await
                    .ok()
                    .flatten()
                    .and_then(|file| file.into_path().ok())
                    .map(|path| path.to_string_lossy().into_owned())
            }

            // Mobile platforms have no file picker here
            #[cfg(not(desktop))]
            {
                let _ = (title, extensions);
                None
            }
        })
    }

    fn has_tray(&self) -> bool {
        #[cfg(desktop)]
        return crate::tray::available();
        #[cfg(not(desktop))]
        false
    }

    fn discovered_servers(&self) -> HostFuture<'_, Vec<DiscoveredServer>> {
        Box::pin(async {
            crate::mdns::discovered_servers()
                .await
                .into_iter()
                .map(|server| DiscoveredServer {
                    name: server.name,
                    url: server.host,
                })
                .collect()
        })
    }
}
