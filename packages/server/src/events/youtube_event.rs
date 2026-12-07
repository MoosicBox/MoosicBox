//! `YouTube` sign-in health events and WebSocket broadcasting.
//!
//! When a profile's `YouTube` sign-in stops working (its cookies were rotated
//! away or signed out, its OAuth sign-in revoked) or works again, every
//! connected client hears a `YOUTUBE_AUTH_HEALTH` event naming the profile,
//! so the app can show its "reconnect" prompt right away.

use moosicbox_youtube::{models::health::AuthHealthEvent, profiles::YoutubeProfiles};

use crate::WS_SERVER_HANDLE;

/// Broadcasts each change of a profile's `YouTube` sign-in health to the
/// connected WebSocket clients.
pub fn init(profiles: &YoutubeProfiles) {
    profiles
        .auths()
        .add_health_listener(std::sync::Arc::new(|event: &AuthHealthEvent| {
            let event = event.clone();
            switchy_async::runtime::Handle::current().spawn_with_name(
                "server: broadcast YouTube sign-in health",
                async move {
                    let handle = WS_SERVER_HANDLE.read().await.clone();
                    let Some(handle) = handle else {
                        log::debug!("No websocket server yet to tell about the YouTube sign-in");
                        return;
                    };
                    if let Err(err) =
                        moosicbox_ws::send_youtube_auth_health_event(&handle, &event).await
                    {
                        log::error!("Failed to broadcast the YouTube sign-in health: {err:?}");
                    }
                },
            );
        }));
}
