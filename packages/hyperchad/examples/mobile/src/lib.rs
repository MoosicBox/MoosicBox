//! A `HyperChad` app shown with native views on Android and iOS.
//!
//! [`router`] holds its pages. Built for Android, the library exports the app to
//! the Android toolkits (`hyperchad_renderer_android::export_app!`), or to
//! Flutter with the `flutter` feature; built for iOS, to the iOS toolkits and
//! Flutter (`hyperchad_renderer_ios::export_app!`).

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use hyperchad::{
    renderer::View,
    router::{RouteRequest, Router},
    template::{Containers, container},
};

#[cfg(all(target_os = "android", not(any(feature = "egui", feature = "flutter"))))]
hyperchad_renderer_android::export_app!(|_: &hyperchad_renderer_android::AppEnvironment| {
    hyperchad_renderer_android::AppConfig {
        routes: hyperchad_renderer_android::AppRoutes::Bundled(router()),
        initial_route: "/".to_owned(),
        background: None,
        live: None,
        responsive_triggers: std::collections::BTreeMap::new(),
    }
});

/// With the `egui` feature on Android: the same pages drawn by the egui
/// renderer, which paints everything itself, in a `GameActivity`.
///
/// # Panics
///
/// * If the app cannot be built or fails while it runs
#[cfg(all(target_os = "android", feature = "egui"))]
// `android-activity` calls it as a Rust function, by this name.
#[allow(clippy::no_mangle_with_rust_abi)]
#[unsafe(no_mangle)]
fn android_main(app: hyperchad::renderer_egui::android::AndroidApp) {
    // The egui build draws with egui; the Android host only sends its logs to
    // logcat.
    hyperchad_renderer_android::logger::init();
    hyperchad::renderer_egui::android::set_app(app);
    // Its own threads run the app's tasks: egui's event loop holds this one.
    let runtime = switchy::unsync::runtime::Builder::new()
        .flavor(switchy::unsync::RuntimeFlavor::MultiThread)
        .worker_threads(2)
        .build()
        .expect("the async runtime");
    hyperchad::app::AppBuilder::new()
        .with_router(router())
        .with_runtime_handle(runtime.handle())
        .with_initial_route("/")
        .with_title("HyperChad".to_owned())
        // The activity's window decides the real size.
        .with_width(400.0)
        .with_height(800.0)
        .build_default_egui()
        .expect("the egui app")
        .handle_serve()
        .expect("the egui app runs");
}

// With the `flutter` feature on Android: the C interface the Flutter toolkit
// loads, as the iOS build always exports.
#[cfg(all(target_os = "android", feature = "flutter"))]
hyperchad_renderer_native::export_ffi_app!(|_: &hyperchad_renderer_native::ffi::AppEnvironment| {
    hyperchad_renderer_native::ffi::AppConfig {
        routes: hyperchad_renderer_native::ffi::AppRoutes::Bundled(router()),
        initial_route: "/".to_owned(),
        background: None,
        live: None,
        responsive_triggers: std::collections::BTreeMap::new(),
    }
});

#[cfg(target_os = "ios")]
hyperchad_renderer_ios::export_app!(|_: &hyperchad_renderer_ios::AppEnvironment| {
    hyperchad_renderer_ios::AppConfig {
        routes: hyperchad_renderer_ios::AppRoutes::Bundled(router()),
        initial_route: "/".to_owned(),
        background: None,
        live: None,
        responsive_triggers: std::collections::BTreeMap::new(),
    }
});

fn page(title: &str, body: &Containers) -> View {
    View::builder()
        .with_primary(container! {
            div width=100% height=100% background=#f4f4f5 {
                div padding-x=20 padding-y=16 background=#4f46e5 {
                    h1 color=#ffffff margin=0 { (title) }
                }
                div padding=20 gap=16 {
                    (body)
                }
            }
        })
        .build()
}

fn card(title: &str, text: &str) -> Containers {
    container! {
        div padding=16 background=#ffffff border-radius=12 border="1, #e4e4e7" gap=6 {
            span font-weight=bold color=#18181b { (title) }
            span color=#52525b { (text) }
        }
    }
}

/// The platform the app runs on, as its pages name it.
const PLATFORM: &str = if cfg!(target_os = "ios") {
    "iOS"
} else {
    "Android"
};

fn home() -> View {
    page(
        &format!("HyperChad on {PLATFORM}"),
        &container! {
            (card(
                "Native views",
                &if cfg!(feature = "egui") {
                    "Every box, line of text and control here is drawn by egui, laid out in Rust.".to_owned()
                } else if cfg!(feature = "flutter") {
                    "Every box, line of text and control here is a Flutter widget, laid out in Rust.".to_owned()
                } else {
                    format!("Every box, line of text and control here is a real {PLATFORM} view, laid out in Rust.")
                },
            ))
            (card(
                "One app, any toolkit",
                "The same routes and views run on the web, on the desktop and here.",
            ))
            div gap=12 {
                anchor href="/list" padding=14 background=#4f46e5 border-radius=10 {
                    span color=#ffffff font-weight=bold { "A long list" }
                }
                anchor href="/form" padding=14 background=#0f766e border-radius=10 {
                    span color=#ffffff font-weight=bold { "A form" }
                }
            }
        },
    )
}

fn list() -> View {
    page(
        "A long list",
        &container! {
            div height=520 overflow-y=auto background=#ffffff border-radius=12 {
                @for row in 1..=60 {
                    div padding-x=16 padding-y=12 border-bottom="1, #f4f4f5" {
                        span color=#27272a { "Row " (row) }
                    }
                }
            }
            anchor href="/" padding=12 { span color=#4f46e5 { "Back home" } }
        },
    )
}

fn form() -> View {
    page(
        "A form",
        &container! {
            form action="/submitted" method="get" gap=12 padding=16 background=#ffffff border-radius=12 {
                span color=#3f3f46 { "Your word" }
                input type=text name="word" placeholder="Type a word" height=44 padding-x=8 border="1, #d4d4d8" border-radius=8;
                div direction=row gap=8 align-items=center {
                    input type=checkbox name="double" width=24 height=24;
                    span color=#3f3f46 { "Double word score" }
                }
                button type=submit padding=14 background=#0f766e border-radius=10 {
                    span color=#ffffff font-weight=bold { "Submit" }
                }
            }
        },
    )
}

fn submitted(request: &RouteRequest) -> View {
    let word = request.query.get("word").cloned().unwrap_or_default();
    let doubled = request.query.contains_key("double");
    page(
        "Submitted",
        &container! {
            (card("Your word", if word.is_empty() { "(nothing)" } else { &word }))
            (card("Double word score", if doubled { "Yes" } else { "No" }))
            anchor href="/" padding=12 { span color=#4f46e5 { "Back home" } }
        },
    )
}

/// The app's pages.
#[must_use]
pub fn router() -> Router {
    Router::new()
        .with_route("/", |_: RouteRequest| async { home() })
        .with_route("/list", |_: RouteRequest| async { list() })
        .with_route("/form", |_: RouteRequest| async { form() })
        .with_route("/submitted", |request: RouteRequest| async move {
            submitted(&request)
        })
}
