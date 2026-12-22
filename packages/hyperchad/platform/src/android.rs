//! The Android side of the channel: `com.hyperchad.platform.HyperChadPlugins`
//! (the `platform` module of `HyperChad`'s Android toolkit) over JNI.

use std::sync::OnceLock;

use jni::{
    Env, EnvUnowned, JavaVM,
    objects::{Global, JClass, JObject, JString, JValue},
};

/// `HyperChadPlugins`, which `attach` hands over from the app's main thread (a
/// native thread can't find the app's classes).
static PLUGINS: OnceLock<(JavaVM, Global<JClass<'static>>)> = OnceLock::new();

/// `HyperChadPlugins.nativeAttach()`: connects the channel to Kotlin.
pub fn attach(mut env: EnvUnowned<'_>, class: &JClass<'_>) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let vm = env.get_java_vm()?;
        let class = env.new_global_ref(class)?;
        if PLUGINS.set((vm, class)).is_ok() {
            super::attach(dispatch);
        }
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

/// Hands `ndk-context` the process's JVM and the app's `context`, once.
///
/// Rust crates that reach Android APIs themselves (audio output through
/// `AAudio`, TLS verification) find them there, as in an app
/// `android-activity` starts. The Android host does it when it creates a session; an app whose session
/// isn't the host's (Flutter's) through `HyperChadPlugins.provideContext`.
///
/// # Errors
///
/// * If the JVM or a global reference to `context` can't be had
pub fn init_ndk_context(env: &Env<'_>, context: &JObject<'_>) -> jni::errors::Result<()> {
    static INITIALIZED: OnceLock<()> = OnceLock::new();
    if INITIALIZED.get().is_some() {
        return Ok(());
    }
    let vm = env.get_java_vm()?;
    // The application context lives as long as the process: its global
    // reference is never released.
    let context = env.new_global_ref(context)?.into_raw();
    INITIALIZED.get_or_init(|| {
        // SAFETY: a JVM and a global reference that outlive the process's use
        // of them; set once.
        unsafe { ndk_context::initialize_android_context(vm.get_raw().cast(), context.cast()) };
    });
    Ok(())
}

/// `HyperChadPlugins.nativeProvideContext(context)`: see [`init_ndk_context`].
pub fn provide_context(mut env: EnvUnowned<'_>, context: &JObject<'_>) {
    env.with_env(|env| init_ndk_context(env, context))
        .resolve::<jni::errors::LogErrorAndDefault>();
}

/// `HyperChadPlugins.nativeEmit(plugin, event, payload)`: a plugin's event.
pub fn emit(
    mut env: EnvUnowned<'_>,
    plugin: &JString<'_>,
    event: &JString<'_>,
    payload: &JString<'_>,
) {
    let (plugin, event, payload) = env
        .with_env(|_| -> jni::errors::Result<(String, String, String)> {
            Ok((plugin.to_string(), event.to_string(), payload.to_string()))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    if !plugin.is_empty() {
        super::emit(&plugin, &event, &payload);
    }
}

/// Hands a message to `HyperChadPlugins.dispatch`, from any thread.
fn dispatch(plugin: &str, method: &str, payload: &str) {
    let Some((vm, class)) = PLUGINS.get() else {
        return;
    };
    let result = vm.attach_current_thread(|env| {
        let plugin = env.new_string(plugin)?;
        let method = env.new_string(method)?;
        let payload = env.new_string(payload)?;
        env.call_static_method(
            class,
            jni::jni_str!("dispatch"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
            &[
                JValue::Object(&plugin),
                JValue::Object(&method),
                JValue::Object(&payload),
            ],
        )?;
        Ok::<_, jni::errors::Error>(())
    });
    if let Err(e) = result {
        log::error!("hyperchad_platform: dispatch {plugin}.{method}: {e}");
    }
}

/// Exports the JNI functions `com.hyperchad.platform.HyperChadPlugins` calls.
///
/// From the app's library: the Android host's `export_app!` (and the C
/// interface's, for Flutter) invoke it; an app with its own entry point (the
/// egui toolkit's `android_main`) invokes it once.
#[macro_export]
macro_rules! export_android_bridge {
    () => {
        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_platform_HyperChadPlugins_nativeAttach<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            class: $crate::jni::objects::JClass<'local>,
        ) {
            $crate::android::attach(env, &class);
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_platform_HyperChadPlugins_nativeProvideContext<
            'local,
        >(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            context: $crate::jni::objects::JObject<'local>,
        ) {
            $crate::android::provide_context(env, &context);
        }

        #[unsafe(no_mangle)]
        pub extern "system" fn Java_com_hyperchad_platform_HyperChadPlugins_nativeEmit<'local>(
            env: $crate::jni::EnvUnowned<'local>,
            _class: $crate::jni::objects::JClass<'local>,
            plugin: $crate::jni::objects::JString<'local>,
            event: $crate::jni::objects::JString<'local>,
            payload: $crate::jni::objects::JString<'local>,
        ) {
            $crate::android::emit(env, &plugin, &event, &payload);
        }
    };
}
