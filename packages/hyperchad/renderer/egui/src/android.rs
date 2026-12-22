//! Running the egui renderer on Android, in a `GameActivity`.
//!
//! The app's library exports `android_main(app: AndroidApp)`, which calls
//! [`set_app`] and then runs the app as on the desktop: the renderer opens its
//! window in the activity, and shows the soft keyboard while egui wants text.
//! The activity is the egui toolkit's `com.hyperchad.egui.HyperChadEguiActivity`,
//! whose back gesture goes back a page while the app has one, through the JNI
//! methods here.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use eframe::egui::Key;

use crate::keyboard::{key, text_events};
pub use winit::platform::android::activity::AndroidApp;
use winit::platform::android::activity::input::{TextInputState, TextSpan};

static APP: OnceLock<AndroidApp> = OnceLock::new();

/// The activity the renderer runs in; call before running the app.
pub fn set_app(app: AndroidApp) {
    let _ = APP.set(app);
}

/// The activity [`set_app`] installed.
pub(crate) fn app() -> Option<AndroidApp> {
    APP.get().cloned()
}

/// Shows the soft keyboard while a text field has focus and hides it after,
/// and types what the keyboard enters.
///
/// winit passes on only key and motion events, not `GameActivity`'s text input:
/// each pass compares the keyboard's text with what it had and sends egui the
/// difference, as text and backspaces.
pub(crate) fn follow_keyboard(ctx: &eframe::egui::Context) {
    set_context(ctx);
    let Some(app) = app() else {
        return;
    };
    let shown = Arc::new(AtomicBool::new(false));
    let typed = Arc::new(Mutex::new(String::new()));
    {
        let app = app.clone();
        let shown = shown.clone();
        ctx.on_begin_pass(
            "hyperchad-android-text",
            Arc::new(move |ui| {
                let ctx = ui.ctx();
                if shown.load(Ordering::Relaxed) {
                    let text = app.text_input_state().text;
                    let events = {
                        let mut typed = typed
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let events = text_events(&typed, &text);
                        *typed = text;
                        events
                    };
                    if !events.is_empty() {
                        ctx.input_mut(|input| input.events.extend(events));
                    }
                    // The keyboard's text arrives without waking egui.
                    ctx.request_repaint_after(KEYBOARD_POLL);
                }
                // After the text, so Enter submits what was typed.
                let enters = ENTER_REQUESTS.swap(0, Ordering::Relaxed);
                if enters > 0 {
                    ctx.input_mut(|input| {
                        for _ in 0..enters {
                            input.events.push(key(Key::Enter, true));
                            input.events.push(key(Key::Enter, false));
                        }
                    });
                }
            }),
        );
    }
    ctx.on_end_pass(
        "hyperchad-android-keyboard",
        Arc::new(move |ui| {
            let ctx = ui.ctx();
            // A focused text editor asks for the IME; a focused checkbox or
            // button wants keys too, but not a keyboard.
            let wants = ctx.output(|output| output.ime.is_some());
            if wants != shown.swap(wants, Ordering::Relaxed) {
                if wants {
                    app.set_text_input_state(TextInputState {
                        text: String::new(),
                        selection: TextSpan { start: 0, end: 0 },
                        compose_region: None,
                    });
                    app.show_soft_input(true);
                    ctx.request_repaint_after(KEYBOARD_POLL);
                } else {
                    app.hide_soft_input(true);
                }
            }
        }),
    );
}

/// How often the keyboard's text is read while it shows.
const KEYBOARD_POLL: Duration = Duration::from_millis(30);

static CAN_GO_BACK: AtomicBool = AtomicBool::new(false);
static BACK_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static ENTER_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static OPEN_REQUESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CONTEXT: OnceLock<eframe::egui::Context> = OnceLock::new();

/// Records whether the app has a page to go back to, for the activity.
pub(crate) fn set_can_go_back(can: bool) {
    CAN_GO_BACK.store(can, Ordering::Relaxed);
}

/// The back steps the activity asked for since the last frame.
pub(crate) fn take_back_requests() -> usize {
    BACK_REQUESTS.swap(0, Ordering::Relaxed)
}

// Platform plugins: an egui app's library has no host export macro to carry
// their JNI functions, so the renderer does.
hyperchad_platform::export_android_bridge!();

/// The pages the activity asked to open since the last frame (deep links).
pub(crate) fn take_open_requests() -> Vec<String> {
    std::mem::take(
        &mut *OPEN_REQUESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// Keeps a page to open until the app's first page arrives.
pub(crate) fn defer_open(url: String) {
    OPEN_REQUESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(url);
}

/// Lets the activity's back requests wake egui.
pub(crate) fn set_context(ctx: &eframe::egui::Context) {
    let _ = CONTEXT.set(ctx.clone());
}

/// `HyperChadEguiActivity.canGoBack()`: whether back goes back a page rather
/// than leaving the app.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_hyperchad_egui_HyperChadEguiActivity_canGoBack<'local>(
    _env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
) -> jni::sys::jboolean {
    CAN_GO_BACK.load(Ordering::Relaxed)
}

/// `HyperChadEguiActivity.goBack()`: goes back a page on the next frame.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_hyperchad_egui_HyperChadEguiActivity_goBack<'local>(
    _env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
) {
    BACK_REQUESTS.fetch_add(1, Ordering::Relaxed);
    if let Some(ctx) = CONTEXT.get() {
        ctx.request_repaint();
    }
}

/// `HyperChadEguiActivity.open(url)`: goes to one of the app's pages on the
/// next frame (a link the app was opened with).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_hyperchad_egui_HyperChadEguiActivity_open<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    url: jni::objects::JString<'local>,
) {
    let url = env
        .with_env(|_| -> jni::errors::Result<String> { Ok(url.to_string()) })
        .resolve::<jni::errors::LogErrorAndDefault>();
    if !url.is_empty() {
        defer_open(url);
        if let Some(ctx) = CONTEXT.get() {
            ctx.request_repaint();
        }
    }
}

/// `HyperChadEguiActivity.enter()`: the keyboard's Enter or action key, which
/// `GameActivity`'s text input takes before winit sees it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_hyperchad_egui_HyperChadEguiActivity_enter<'local>(
    _env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
) {
    ENTER_REQUESTS.fetch_add(1, Ordering::Relaxed);
    if let Some(ctx) = CONTEXT.get() {
        ctx.request_repaint();
    }
}
