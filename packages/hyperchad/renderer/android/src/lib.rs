//! The Android host for `HyperChad` apps.
//!
//! The app's routes, layout and actions run in Rust on the shared native runtime;
//! an Android toolkit (the bundled Views toolkit, or Compose, Flutter, ...) mirrors
//! the result with real Android views. The two speak the native protocol through
//! one Kotlin class, `com.hyperchad.android.HyperChadNative`, whose static native
//! methods an app's library provides with [`export_app!`]:
//!
//! ```rust,ignore
//! use hyperchad_renderer_android::{AppConfig, AppEnvironment, AppRoutes};
//!
//! hyperchad_renderer_android::export_app!(|_env: &AppEnvironment| AppConfig {
//!     routes: AppRoutes::Bundled(my_app::router()),
//!     initial_route: "/".to_owned(),
//!     background: None,
//! });
//! ```
//!
//! The toolkit wakes on the session's wake descriptor, calls `frame`, applies the
//! returned frame to its views and passes user input back with `input`.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod logger;
pub mod session;
pub mod text;

use std::path::PathBuf;
use std::sync::Mutex;

pub use jni;
use jni::objects::{JByteArray, JClass, JObject, JString};
use jni::sys::{jint, jlong};
use jni::{Env, EnvUnowned};
pub use session::{ANDROID_CALCULATOR_DEFAULTS, AppConfig, AppRoutes, InputQueue, Session};

/// What the platform tells an app when it starts.
#[derive(Clone, Debug)]
pub struct AppEnvironment {
    /// The app's private files directory, for state it keeps across restarts
    /// (such as a remote origin's cookie file).
    pub data_dir: PathBuf,
}

/// Why a native call failed; thrown to Kotlin as a `RuntimeException`.
#[derive(Debug)]
pub struct HostError(String);

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HostError {}

impl From<jni::errors::Error> for HostError {
    fn from(error: jni::errors::Error) -> Self {
        Self(error.to_string())
    }
}

type Policy = jni::errors::ThrowRuntimeExAndDefault;

/// What a handle the toolkit holds points to. Input goes to the queue, so the
/// toolkit's UI thread never waits for a frame its frame thread is running.
struct Handle {
    session: Mutex<Session>,
    inputs: InputQueue,
    /// The app's own images, loaded without waiting for frames.
    images: hyperchad_renderer_native::images::AppImages,
}

/// The handle behind a value the toolkit holds.
///
/// # Safety
///
/// `handle` must come from [`create`] and not have been passed to [`destroy`].
unsafe fn handle<'a>(handle: jlong) -> Result<&'a Handle, HostError> {
    if handle == 0 {
        return Err(HostError("no session".to_owned()));
    }
    // SAFETY: the caller guarantees `handle` is a live `create` result.
    Ok(unsafe { &*(handle as *const Handle) })
}

/// The session behind a handle the toolkit holds.
///
/// # Safety
///
/// As [`handle`].
unsafe fn session<'a>(value: jlong) -> Result<&'a Mutex<Session>, HostError> {
    // SAFETY: forwarded from the caller.
    Ok(&unsafe { handle(value) }?.session)
}

/// Hands `ndk-context` the process's JVM and the app's context, once: Rust
/// crates that reach Android APIs themselves (audio output through `AAudio`,
/// TLS verification, ...) find them there, as in an app `android-activity`
/// starts.
#[cfg(target_os = "android")]
fn init_ndk_context(env: &Env<'_>, context: &JObject<'_>) -> Result<(), HostError> {
    static INITIALIZED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if INITIALIZED.get().is_some() {
        return Ok(());
    }
    let vm = env.get_java_vm()?;
    // The application context lives as long as the process: its global
    // reference is never released.
    let context = env.new_global_ref(context)?.into_raw();
    INITIALIZED.get_or_init(|| {
        // SAFETY: a JVM and a global reference that outlive the process's use of
        // them; set once.
        unsafe { ndk_context::initialize_android_context(vm.get_raw().cast(), context.cast()) };
    });
    Ok(())
}

fn lock(session: &Mutex<Session>) -> std::sync::MutexGuard<'_, Session> {
    session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `HyperChadNative.create(context, textClass, dataDir)`: starts the app `app`
/// builds and returns the session's handle.
///
/// `context` is the application's `Context`, `textClass` the toolkit's
/// `HyperChadText` class and `dataDir` the app's private files directory.
#[must_use]
pub fn create(
    env: EnvUnowned<'_>,
    context: &JObject<'_>,
    text_class: &JClass<'_>,
    data_dir: &JString<'_>,
    app: impl FnOnce(&AppEnvironment) -> AppConfig,
) -> jlong {
    create_with(env, context, text_class, data_dir, app, |_| {})
}

/// [`create`], then `setup` with the session before its first frame.
///
/// A bundled app hands the session its action handler, element defaults and UI
/// states there, and takes its renderer ([`Session::renderer`]) for what it
/// pushes.
#[must_use]
pub fn create_with(
    mut env: EnvUnowned<'_>,
    context: &JObject<'_>,
    text_class: &JClass<'_>,
    data_dir: &JString<'_>,
    app: impl FnOnce(&AppEnvironment) -> AppConfig,
    setup: impl FnOnce(&mut Session),
) -> jlong {
    logger::init();
    env.with_env(|env: &mut Env<'_>| -> Result<jlong, HostError> {
        // HTTPS to a remote origin is verified by Android's trust store, which
        // the verifier reaches through the app's context.
        #[cfg(all(feature = "remote", target_os = "android"))]
        {
            let context = env.new_local_ref(context)?;
            rustls_platform_verifier::android::init_with_env(env, context)?;
        }
        #[cfg(not(all(feature = "remote", target_os = "android")))]
        let _ = context;
        #[cfg(target_os = "android")]
        init_ndk_context(env, context)?;
        let vm = env.get_java_vm()?;
        let class = env.new_global_ref(text_class)?;
        let metrics = text::AndroidFontMetrics::new(vm, class);
        let environment = AppEnvironment {
            data_dir: PathBuf::from(data_dir.to_string()),
        };
        let mut session = session::start(app(&environment), metrics).map_err(HostError)?;
        setup(&mut session);
        let inputs = session.input_queue();
        let images = session.images();
        Ok(Box::into_raw(Box::new(Handle {
            session: Mutex::new(session),
            inputs,
            images,
        })) as jlong)
    })
    .resolve::<Policy>()
}

/// `HyperChadNative.wakeFd(handle)`: the descriptor to watch for wakes.
///
/// # Safety
///
/// `handle` must be a live session handle.
#[must_use]
pub unsafe fn wake_fd(mut env: EnvUnowned<'_>, handle: jlong) -> jint {
    env.with_env(|_| -> Result<jint, HostError> {
        // SAFETY: forwarded from the caller.
        Ok(lock(unsafe { session(handle) }?).wake_fd())
    })
    .resolve::<Policy>()
}

/// `HyperChadNative.input(handle, bytes)`: one encoded input, applied by the
/// next frame. Safe to call while another thread runs a frame.
///
/// # Safety
///
/// `handle` must be a live session handle.
pub unsafe fn input(mut env: EnvUnowned<'_>, value: jlong, bytes: &JByteArray<'_>) {
    env.with_env(|env: &mut Env<'_>| -> Result<(), HostError> {
        let bytes = env.convert_byte_array(bytes)?;
        // SAFETY: forwarded from the caller.
        unsafe { handle(value) }?
            .inputs
            .push(&bytes)
            .map_err(|error| HostError(error.to_string()))
    })
    .resolve::<Policy>();
}

/// `HyperChadNative.frame(handle, nowMs)`: the encoded frame, or null when
/// nothing changed.
///
/// # Safety
///
/// `handle` must be a live session handle.
#[must_use]
pub unsafe fn frame<'local>(
    mut env: EnvUnowned<'local>,
    handle: jlong,
    now_ms: jlong,
) -> JByteArray<'local> {
    env.with_env(
        |env: &mut Env<'local>| -> Result<JByteArray<'local>, HostError> {
            // SAFETY: forwarded from the caller.
            let frame = lock(unsafe { session(handle) }?).frame(u64::try_from(now_ms).unwrap_or(0));
            match frame {
                Some(bytes) => Ok(env.byte_array_from_slice(&bytes)?),
                None => Ok(JByteArray::default()),
            }
        },
    )
    .resolve::<Policy>()
}

/// `HyperChadNative.image(handle, source, width, height)`: an app image, or null.
///
/// The encoded image the app ships at `source` (see
/// [`hyperchad_renderer_native::images::AppImages::load`]). Called from the
/// toolkit's image threads; never waits for a frame.
///
/// # Safety
///
/// `handle` must be a live session handle.
#[must_use]
pub unsafe fn image<'local>(
    mut env: EnvUnowned<'local>,
    handle: jlong,
    source: &JString<'local>,
    width: jint,
    height: jint,
) -> JByteArray<'local> {
    env.with_env(
        |env: &mut Env<'local>| -> Result<JByteArray<'local>, HostError> {
            // SAFETY: forwarded from the caller.
            let images = &unsafe { self::handle(handle) }?.images;
            let size = |value: jint| u32::try_from(value).unwrap_or(0);
            match images.load(&source.to_string(), size(width), size(height)) {
                Some(bytes) => Ok(env.byte_array_from_slice(&bytes)?),
                None => Ok(JByteArray::default()),
            }
        },
    )
    .resolve::<Policy>()
}

/// `HyperChadNative.nextDeadline(handle)`: when to run a frame unprompted, or -1.
///
/// # Safety
///
/// `handle` must be a live session handle.
#[must_use]
pub unsafe fn next_deadline(mut env: EnvUnowned<'_>, handle: jlong) -> jlong {
    env.with_env(|_| -> Result<jlong, HostError> {
        // SAFETY: forwarded from the caller.
        let deadline = lock(unsafe { session(handle) }?).next_deadline();
        Ok(deadline.map_or(-1, |deadline| {
            jlong::try_from(deadline).unwrap_or(jlong::MAX)
        }))
    })
    .resolve::<Policy>()
}

/// `HyperChadNative.takeEffects(handle)`: newline-separated effects (see
/// [`Session::take_effects`]), empty when there are none.
///
/// # Safety
///
/// `handle` must be a live session handle.
#[must_use]
pub unsafe fn take_effects<'local>(mut env: EnvUnowned<'local>, handle: jlong) -> JString<'local> {
    env.with_env(
        |env: &mut Env<'local>| -> Result<JString<'local>, HostError> {
            // SAFETY: forwarded from the caller.
            let effects = lock(unsafe { session(handle) }?).take_effects().join("\n");
            Ok(env.new_string(effects)?)
        },
    )
    .resolve::<Policy>()
}

/// `HyperChadNative.destroy(handle)`: stops the app and frees its session.
///
/// # Safety
///
/// `handle` must be a live session handle and is invalid afterwards.
pub unsafe fn destroy(mut env: EnvUnowned<'_>, handle: jlong) {
    env.with_env(|_| -> Result<(), HostError> {
        if handle != 0 {
            // SAFETY: the caller hands back ownership of a `create` result.
            drop(unsafe { Box::from_raw(handle as *mut Handle) });
        }
        Ok(())
    })
    .resolve::<Policy>();
}

/// Exports the JNI methods of `com.hyperchad.android.HyperChadNative` for an app.
///
/// `$app` is an expression of type `impl FnOnce(&AppEnvironment) -> AppConfig`,
/// exported from the app's own `cdylib`. An optional `$setup`
/// (`impl FnOnce(&mut Session)`) runs before the first frame, as in
/// [`create_with`].
#[macro_export]
macro_rules! export_app {
    ($app:expr) => {
        $crate::export_app!($app, |_: &mut $crate::Session| {});
    };
    ($app:expr, $setup:expr) => {
        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_android_HyperChadNative_create<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            context: $crate::jni::objects::JObject<'local>,
            text_class: $crate::jni::objects::JClass<'local>,
            data_dir: $crate::jni::objects::JString<'local>,
        ) -> $crate::jni::sys::jlong {
            $crate::create_with(env, &context, &text_class, &data_dir, $app, $setup)
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_android_HyperChadNative_wakeFd<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            handle: $crate::jni::sys::jlong,
        ) -> $crate::jni::sys::jint {
            // SAFETY: the toolkit passes the handle `create` returned until `destroy`.
            unsafe { $crate::wake_fd(env, handle) }
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_android_HyperChadNative_input<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            handle: $crate::jni::sys::jlong,
            bytes: $crate::jni::objects::JByteArray<'local>,
        ) {
            // SAFETY: as above.
            unsafe { $crate::input(env, handle, &bytes) }
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_android_HyperChadNative_frame<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            handle: $crate::jni::sys::jlong,
            now_ms: $crate::jni::sys::jlong,
        ) -> $crate::jni::objects::JByteArray<'local> {
            // SAFETY: as above.
            unsafe { $crate::frame(env, handle, now_ms) }
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_android_HyperChadNative_nextDeadline<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            handle: $crate::jni::sys::jlong,
        ) -> $crate::jni::sys::jlong {
            // SAFETY: as above.
            unsafe { $crate::next_deadline(env, handle) }
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_android_HyperChadNative_image<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            handle: $crate::jni::sys::jlong,
            source: $crate::jni::objects::JString<'local>,
            width: $crate::jni::sys::jint,
            height: $crate::jni::sys::jint,
        ) -> $crate::jni::objects::JByteArray<'local> {
            // SAFETY: as above.
            unsafe { $crate::image(env, handle, &source, width, height) }
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_android_HyperChadNative_takeEffects<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            handle: $crate::jni::sys::jlong,
        ) -> $crate::jni::objects::JString<'local> {
            // SAFETY: as above.
            unsafe { $crate::take_effects(env, handle) }
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_android_HyperChadNative_destroy<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            handle: $crate::jni::sys::jlong,
        ) {
            // SAFETY: as above; the toolkit never uses the handle again.
            unsafe { $crate::destroy(env, handle) }
        }
    };
}
