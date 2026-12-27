//! First-run setup.
//!
//! Setup walks through connecting to a server and choosing music. Each step
//! replaces the previous one in the setup container:
//!
//! 1. Welcome.
//! 2. Server: pick a server found on the network, or type an address. A
//!    bundled app runs its own server and skips this step. The app pairs
//!    with the server: a new server's first device is signed in straight
//!    away, and on a server with signed-in devices the app shows a code to
//!    approve from one of them. Without such a device, it takes a setup code
//!    or a sign-in link from the server.
//! 3. Music: add music folders and sign in to music services. A server
//!    without the connection's profile asks for one first.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};

use crate::{page, state::State};

/// DOM element ID for the current setup step.
pub const SETUP_ID: &str = "setup";
/// DOM element ID for the list of servers found on the network.
pub const SETUP_SERVERS_ID: &str = "setup-servers";

/// Renders the setup page, starting at the welcome step.
#[must_use]
pub fn setup(state: &State, bundled: bool) -> Containers {
    page(state, &welcome_step(bundled))
}

/// Renders the welcome step.
#[must_use]
pub fn welcome_step(bundled: bool) -> Containers {
    let next = if bundled {
        "/setup/music"
    } else {
        "/setup/server"
    };

    step(
        "Welcome to MoosicBox",
        &container! {
            div color=#aaa {
                "Let's get your music playing. This only takes a minute."
            }
            div direction=row {
                (setup_button("Get started", next))
            }
        },
    )
}

/// Renders the server step: servers found on the network, and a form to
/// type in an address.
#[must_use]
pub fn server_step(servers: &[(String, String)]) -> Containers {
    step(
        "Connect to a server",
        &container! {
            div color=#aaa { "Pick a MoosicBox server on your network, or enter its address." }
            (discovered_servers(servers))
            form hx-post="/setup/server" direction=row gap=5 {
                input type=text name="url" placeholder="http://localhost:8000" flex=1;
                button
                    type=submit
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "Connect"
                }
            }
            anchor href="/" color=#888 { "Skip for now" }
        },
    )
}

/// Renders the servers found on the network so far, checking for more every
/// couple of seconds.
#[must_use]
pub fn discovered_servers(servers: &[(String, String)]) -> Containers {
    container! {
        div id=(SETUP_SERVERS_ID) gap=5 {
            @if servers.is_empty() {
                div color=#888 { "Looking for servers on your network…" }
            }
            @for (name, url) in servers {
                form hx-post="/setup/server" direction=row gap=10 align-items=center {
                    input type=hidden name="name" value=(name);
                    input type=hidden name="url" value=(url);
                    div flex=1 { (name) " - " (url) }
                    button
                        type=submit
                        border-radius=5
                        background=#26292b
                        border="1, #3a3d40"
                        padding-x=10
                        padding-y=5
                    {
                        "Select"
                    }
                }
            }
            div hx-get="/setup/servers" hx-trigger="load delay:2s" {}
        }
    }
}

/// Where setup's pairing step checks whether the app was approved (`GET`)
/// and pairs again (`POST`).
///
/// With the form field `code`, it uses that setup code or sign-in link.
pub const SETUP_PAIR_ROUTE: &str = "/setup/pair";

/// Where setup asks for a setup code or a sign-in link.
pub const SETUP_CODE_ROUTE: &str = "/setup/pair-code";

/// Renders the pairing step: the code to approve from a device that's
/// already signed in, checking back every few seconds until it is. Pairing
/// can be skipped where the server doesn't require sign-in.
#[must_use]
pub fn pairing_step(user_code: &str) -> Containers {
    step(
        "Sign in to the server",
        &container! {
            (crate::settings::pairing_code(user_code))
            div hx-get=(SETUP_PAIR_ROUTE) hx-trigger="load delay:3s" {}
            div direction=row { (crate::settings::enter_code_button(SETUP_CODE_ROUTE)) }
            (skip_pairing())
        },
    )
}

/// Renders why pairing didn't work, with buttons to try again or skip it.
#[must_use]
pub fn pairing_failed_step(message: &str) -> Containers {
    step(
        "Sign in to the server",
        &container! {
            div color=#c66 { (message) }
            div direction=row gap=10 {
                button
                    hx-post=(SETUP_PAIR_ROUTE)
                    border-radius=5
                    background=#fff
                    color=#000
                    padding-x=15
                    padding-y=8
                {
                    "Try again"
                }
                (crate::settings::enter_code_button(SETUP_CODE_ROUTE))
            }
            (skip_pairing())
        },
    )
}

/// Renders the step that takes a setup code or a sign-in link, for someone
/// without a signed-in device to approve this app from.
#[must_use]
pub fn enter_code_step() -> Containers {
    step(
        "Sign in to the server",
        &container! {
            (crate::settings::enter_code(SETUP_PAIR_ROUTE))
            (skip_pairing())
        },
    )
}

/// Renders the link that moves on without pairing.
fn skip_pairing() -> Containers {
    container! {
        button type=button hx-get="/setup/music" color=#888 {
            "Skip for now. You can pair later in Settings."
        }
    }
}

/// Renders the music step: the music folders to scan and the music services
/// to sign in to, loaded from their settings sections. A device without full
/// rights is done instead.
#[must_use]
pub fn music_step() -> Containers {
    if crate::rights::current() != moosicbox_auth_models::DeviceRights::Full {
        return step("You're connected", &container! { (finish()) });
    }

    step(
        "Add your music",
        &container! {
            // Gapless, so the prompt takes no room until it's shown
            div {
                (crate::profile::profile_prompt_loader())
                div color=#aaa {
                    "Choose the folders your music is in, and sign in to any streaming services you use."
                }
            }
            section hx-get="/settings/scan-settings" hx-trigger="load" {
                div #settings-scan-settings-section {}
            }
            section {
                (crate::settings::music_api_settings_loader(&[]))
            }
            (finish())
        },
    )
}

/// Renders the link that ends setup.
fn finish() -> Containers {
    container! {
        div direction=row {
            anchor
                href="/albums"
                border-radius=5
                background=#fff
                color=#000
                padding-x=15
                padding-y=8
            {
                "Finish"
            }
        }
    }
}

/// Renders a setup step in the setup container.
fn step(title: &str, body: &Containers) -> Containers {
    container! {
        div id=(SETUP_ID) padding-x=30 padding-y=30 gap=20 max-width=700 {
            h1 { (title) }
            (body)
        }
    }
}

/// Renders a button that moves setup to the step at `route`.
fn setup_button(label: &str, route: &str) -> Containers {
    container! {
        button
            hx-get=(route)
            border-radius=5
            background=#fff
            color=#000
            padding-x=15
            padding-y=8
        {
            (label)
        }
    }
}
