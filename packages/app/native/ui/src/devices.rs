//! The settings section for the devices signed in to the server: approving
//! new devices that are pairing, signing devices out, and whether the server
//! requires sign-in.

use hyperchad::template::{Containers, container};
use moosicbox_auth_models::{Device, DeviceRights, Devices, PendingDevice};
use moosicbox_date_utils::chrono::{DateTime, Local};

use crate::{albums::encode_query_value, confirm_delete_url, rights};

/// DOM element ID of the devices section.
pub const DEVICES_ID: &str = "settings-devices-section";
/// DOM element ID of the list of devices waiting to be approved.
pub const PENDING_DEVICES_ID: &str = "settings-pending-devices";
/// Where the devices section is loaded (`GET`), and requiring sign-in is
/// turned on or off (`POST` with `requireSignIn` in the query).
pub const DEVICES_ROUTE: &str = "/settings/devices";
/// Where the devices waiting to be approved are checked for (`GET`).
pub const PENDING_DEVICES_ROUTE: &str = "/settings/devices/pending";
/// Where a pairing device is approved (`POST`, with the `rights` it gets) or
/// turned down (`DELETE`), by its `code`.
pub const PENDING_DEVICE_ROUTE: &str = "/settings/devices/pending/device";
/// Where a device gets other `rights` (`PATCH`) or is signed out (`DELETE`),
/// by its `id`.
pub const DEVICE_ROUTE: &str = "/settings/devices/device";

/// What the devices section can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicesView {
    /// The server doesn't have device sign-in, so there's nothing to show.
    Unsupported,
    /// This app isn't signed in, so it can't see the server's devices.
    SignedOut {
        /// Whether everyone on the server's network can use it.
        open: bool,
    },
    /// This app's device has limited rights, so it can't see the others.
    Limited(DeviceRights),
    /// The server's devices.
    Devices {
        /// The devices, and whether sign-in is required.
        devices: Devices,
        /// Whether everyone on the server's network can use it.
        open: bool,
        /// Whether devices can have fewer rights than full ones. On a server
        /// from before there were rights, they can't.
        has_rights: bool,
    },
}

/// Renders the empty devices section, which loads itself from the server.
#[must_use]
pub fn devices_section_loader() -> Containers {
    container! {
        div id=(DEVICES_ID) hx-get=(DEVICES_ROUTE) hx-trigger="load" {}
    }
}

/// Renders the devices section.
#[must_use]
pub fn devices_content(view: &DevicesView) -> Containers {
    container! {
        div id=(DEVICES_ID) gap=10 {
            @match view {
                DevicesView::Unsupported => {}
                DevicesView::SignedOut { open } => {
                    h2 { "Devices" }
                    @if *open {
                        (open_server_hint())
                    }
                    div color=#aaa {
                        "Sign this app in to the server, under Connections, to approve new devices and see which ones are signed in."
                    }
                }
                DevicesView::Limited(rights) => {
                    h2 { "Devices" }
                    div { "Rights of this app: " (rights::label(*rights)) }
                    div color=#aaa { (rights.refusal()) "." }
                }
                DevicesView::Devices { devices, open, has_rights } => {
                    h2 { "Devices" }
                    @if *open {
                        (open_server_hint())
                    }
                    (require_sign_in(devices.require_sign_in))
                    (pending_devices(&devices.pending, *has_rights))
                    @for device in &devices.devices {
                        (device_row(device, *has_rights))
                    }
                }
            }
        }
    }
}

/// Renders the hint that a server lets everyone on its network in.
fn open_server_hint() -> Containers {
    container! {
        div color=#c84 {
            "Everyone on this server's network can use it. Pair your devices, then turn on \"Require sign-in\" here to only let those in."
        }
    }
}

/// Renders the switch for requiring sign-in, with what it means.
fn require_sign_in(on: bool) -> Containers {
    container! {
        div gap=5 {
            (crate::settings::setting_switch("Require sign-in", DEVICES_ROUTE, "requireSignIn", on))
            div color=#aaa {
                "When it's on, only signed-in devices can use this server. New devices pair by showing a code that you approve here."
            }
        }
    }
}

/// Renders the devices waiting to be approved, checking for new ones every
/// few seconds. Without `has_rights`, there's no choice of what they may do.
#[must_use]
pub fn pending_devices(pending: &[PendingDevice], has_rights: bool) -> Containers {
    container! {
        div id=(PENDING_DEVICES_ID) gap=5 {
            @if !pending.is_empty() {
                h3 { "Waiting to pair" }
                div color=#aaa {
                    "Approve a device only if it shows the same code."
                }
                @for device in pending {
                    (pending_device_row(device, has_rights))
                }
            }
            div hx-get=(PENDING_DEVICES_ROUTE) hx-trigger="load delay:3s" {}
        }
    }
}

/// What a device can be allowed, from the most to the least.
fn choices() -> impl Iterator<Item = DeviceRights> {
    DeviceRights::ALL.into_iter().rev()
}

/// Renders a device waiting to be approved, with buttons to approve it with
/// the rights it gets, or turn it down.
fn pending_device_row(device: &PendingDevice, has_rights: bool) -> Containers {
    let url = format!(
        "{PENDING_DEVICE_ROUTE}?code={}",
        encode_query_value(&device.user_code)
    );

    container! {
        div direction=row gap=10 align-items=center {
            div flex=1 { (device.name) }
            div font-weight=bold { (device.user_code) }
            @if has_rights {
                div color=#aaa { "Approve as" }
                @for choice in choices() {
                    (crate::settings::settings_button(
                        rights::label(choice),
                        Some(&format!("{url}&rights={}", choice.as_str())),
                    ))
                }
            } @else {
                (crate::settings::settings_button(
                    "Approve",
                    Some(&format!("{url}&rights={}", DeviceRights::Full.as_str())),
                ))
            }
            (crate::settings::settings_delete_button("Turn down", &url))
        }
    }
}

/// Renders the choice of what a signed-in device may do, where `url` changes
/// it.
fn rights_choice(current: DeviceRights, url: &str) -> Containers {
    container! {
        div direction=row gap=6 {
            @for choice in choices() {
                button
                    type=button
                    hx-patch=(format!("{url}&rights={}", choice.as_str()))
                    border-radius=5
                    background=(if choice == current { "#2a5" } else { "#111" })
                    border="2, #222"
                    padding-x=10
                    padding-y=5
                {
                    (rights::label(choice))
                }
            }
        }
    }
}

/// Renders a signed-in device, with what it may do and a button to sign it
/// out that asks first.
fn device_row(device: &Device, has_rights: bool) -> Containers {
    let url = format!("{DEVICE_ROUTE}?id={}", encode_query_value(&device.id));
    let question = if device.current {
        "Sign this app out of the server?".to_string()
    } else if device.shared {
        "Sign out everyone who used one of these magic links? The tunnel then connects again with a new access token.".to_string()
    } else {
        format!("Sign {} out of the server?", device.name)
    };
    let details = if device.shared {
        format!(
            "Everyone who used one shares an access token from {}",
            date_text(device.created)
        )
    } else {
        format!(
            "Paired {}, last used {}",
            date_text(device.created),
            date_text(device.last_used)
        )
    };
    let mut labels = vec![];
    if device.current {
        labels.push("This app");
    }
    if device.owner {
        labels.push("Owner");
    }
    if device.expired {
        labels.push("Sign-in expired");
    }

    container! {
        div direction=row gap=10 align-items=center {
            div flex=1 gap=2 {
                div { (device.name) }
                div color=#888 { (details) }
            }
            @if !labels.is_empty() {
                div color=#aaa { (labels.join(", ")) }
            }
            @if has_rights && !device.expired {
                (rights_choice(device.rights, &url))
            }
            (crate::settings::settings_danger_button("Sign out…", &confirm_delete_url(&question, &url)))
        }
    }
}

/// A day, in local time, from seconds since the Unix epoch.
fn date_text(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || "at an unknown time".to_string(),
            |x| x.with_timezone(&Local).format("%B %-d, %Y").to_string(),
        )
}

#[cfg(test)]
mod tests {

    use super::*;

    fn render(containers: &Containers) -> String {
        containers.iter().map(ToString::to_string).collect()
    }

    fn devices() -> Devices {
        Devices {
            devices: vec![
                Device {
                    id: "laptop".to_string(),
                    name: "Laptop".to_string(),
                    owner: true,
                    created: 1_700_000_000,
                    last_used: 1_700_000_000,
                    current: true,
                    shared: false,
                    expired: false,
                    rights: DeviceRights::Full,
                },
                Device {
                    id: "phone".to_string(),
                    name: "Phone".to_string(),
                    owner: false,
                    created: 1_700_000_000,
                    last_used: 1_700_000_000,
                    current: false,
                    shared: false,
                    expired: false,
                    rights: DeviceRights::Player,
                },
                Device {
                    id: "shared-1".to_string(),
                    name: "Magic links".to_string(),
                    owner: false,
                    created: 1_700_000_000,
                    last_used: 1_700_000_000,
                    current: false,
                    shared: true,
                    expired: false,
                    rights: DeviceRights::Full,
                },
            ],
            pending: vec![PendingDevice {
                user_code: "BCDF-GHJK".to_string(),
                name: "Tablet".to_string(),
                expires_in: 500,
            }],
            require_sign_in: false,
        }
    }

    #[test_log::test]
    fn devices_waiting_to_pair_show_their_code_and_can_be_approved() {
        let html = render(&devices_content(&DevicesView::Devices {
            devices: devices(),
            open: false,
            has_rights: true,
        }));

        assert!(html.contains("Tablet"), "{html}");
        assert!(html.contains("BCDF-GHJK"), "{html}");
        assert!(
            html.contains("/settings/devices/pending/device?code=BCDF-GHJK"),
            "{html}"
        );
        for rights in ["FULL", "PLAYER", "LISTEN_ONLY"] {
            assert!(
                html.contains(&format!("code=BCDF-GHJK&amp;rights={rights}")),
                "{rights}: {html}"
            );
        }
    }

    #[test_log::test]
    fn a_server_without_rights_only_approves() {
        let html = render(&devices_content(&DevicesView::Devices {
            devices: devices(),
            open: false,
            has_rights: false,
        }));
        assert!(html.contains("code=BCDF-GHJK&amp;rights=FULL"), "{html}");
        assert!(html.contains(">Approve<"), "{html}");
        for text in ["Approve as", "Listen only", "hx-patch"] {
            assert!(!html.contains(text), "{text}: {html}");
        }
    }

    #[test_log::test]
    fn an_expired_sign_in_shows_and_can_only_be_signed_out() {
        let device = Device {
            expired: true,
            ..devices().devices[1].clone()
        };
        let html = render(&device_row(&device, true));

        assert!(html.contains("Sign-in expired"), "{html}");
        assert!(html.contains("Sign out"), "{html}");
        assert!(!html.contains("hx-patch"), "{html}");
    }

    #[test_log::test]
    fn a_devices_rights_show_and_can_be_changed() {
        let html: String = device_row(&devices().devices[1], true)
            .iter()
            .map(ToString::to_string)
            .collect();
        for rights in ["FULL", "PLAYER", "LISTEN_ONLY"] {
            assert!(
                html.contains(&format!(
                    "hx-patch=\"/settings/devices/device?id=phone&amp;rights={rights}\""
                )),
                "{rights}: {html}"
            );
        }
    }

    #[test_log::test]
    fn a_limited_device_sees_its_own_rights_alone() {
        let html = render(&devices_content(&DevicesView::Limited(
            DeviceRights::Player,
        )));
        assert!(html.contains("Rights of this app: Player"), "{html}");
        assert!(!html.contains("<button"), "{html}");
    }

    #[test_log::test]
    fn signed_in_devices_can_be_signed_out_and_say_which_is_this_app() {
        let html = render(&devices_content(&DevicesView::Devices {
            devices: devices(),
            open: false,
            has_rights: true,
        }));

        assert!(html.contains("This app, Owner"), "{html}");
        assert!(
            html.contains("Sign%20Phone%20out%20of%20the%20server"),
            "{html}"
        );
        assert!(html.contains("Sign%20this%20app%20out"), "{html}");
        assert!(html.contains("shares an access token from"), "{html}");
        assert!(html.contains("Sign%20out%20everyone"), "{html}");
        assert!(html.contains("Require sign-in"), "{html}");
    }

    #[test_log::test]
    fn a_server_without_device_sign_in_shows_nothing() {
        let html = render(&devices_content(&DevicesView::Unsupported));
        assert!(!html.contains("Devices"), "{html}");

        let html = render(&devices_content(&DevicesView::SignedOut { open: false }));
        assert!(html.contains("Sign this app in"), "{html}");
    }

    #[test_log::test]
    fn an_open_server_shows_a_hint() {
        for open in [true, false] {
            for view in [
                DevicesView::SignedOut { open },
                DevicesView::Devices {
                    devices: devices(),
                    open,
                    has_rights: true,
                },
            ] {
                let html = render(&devices_content(&view));
                assert_eq!(html.contains("Everyone on this server"), open, "{html}");
            }
        }
    }

    #[test_log::test]
    fn the_waiting_list_keeps_checking_when_empty() {
        let html = render(&pending_devices(&[], true));
        assert!(!html.contains("Waiting to pair"), "{html}");
        assert!(html.contains(PENDING_DEVICES_ROUTE), "{html}");
    }

    #[test_log::test]
    fn dates_are_days() {
        assert_eq!(date_text(u64::MAX), "at an unknown time");
    }
}
