package com.hyperchad.platform

import android.app.Activity
import android.app.Application
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log

/**
 * The plugin host: the app's [HyperChadPlugin]s and the channel to its Rust.
 *
 * The app registers its plugins, then [attach]es once its Rust library is
 * loaded; activity lifecycle reaches the plugins from then on, and new intents
 * through [newIntent].
 */
object HyperChadPlugins {
    private val plugins = linkedMapOf<String, HyperChadPlugin>()
    private val main = Handler(Looper.getMainLooper())
    private var attached = false

    /**
     * Whether the app's Rust is connected: false in a process Android started
     * for a plugin's service or receiver (a pushed message) without the app.
     */
    val isAttached: Boolean
        get() = attached

    /** Adds [plugin]; call before [attach]. */
    fun register(plugin: HyperChadPlugin) {
        plugins[plugin.name] = plugin
    }

    /** The plugin named [name], if registered. */
    fun plugin(name: String): HyperChadPlugin? = plugins[name]

    /**
     * Connects the plugins to the app's Rust, whose library must be loaded,
     * from [activity]'s `onCreate`. Only the first call does anything but
     * report [activity] created.
     */
    fun attach(activity: Activity) {
        if (!attached) {
            attached = true
            val application = activity.application
            plugins.values.forEach { it.onAttach(application) }
            application.registerActivityLifecycleCallbacks(Lifecycle)
            nativeAttach()
        }
        plugins.values.forEach { it.onActivityCreated(activity) }
    }

    /**
     * Hands the app's Rust the process's JVM and [context] for Rust crates that
     * reach Android APIs themselves (audio output, TLS verification). The
     * Views, Compose and egui toolkits do it; an app whose session is Flutter's
     * calls it once its library is loaded.
     */
    fun provideContext(context: Context) {
        nativeProvideContext(context.applicationContext)
    }

    /** Hands [intent], from the activity's `onNewIntent`, to the plugins. */
    fun newIntent(activity: Activity, intent: Intent) {
        plugins.values.forEach { it.onNewIntent(activity, intent) }
    }

    /**
     * An intent that opens the app at [page] (a path, such as `/games/42`),
     * starting it if it isn't running: for a notification's tap, say. The
     * app's activity opens the page whichever toolkit shows it.
     */
    fun pageIntent(context: Context, page: String): Intent {
        val launch = context.packageManager.getLaunchIntentForPackage(context.packageName)
            ?: Intent().setPackage(context.packageName)
        return launch
            .setAction(ACTION_OPEN_PAGE)
            .putExtra(EXTRA_PAGE, page)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
    }

    /** The page [intent] opens, if it's a [pageIntent]. */
    fun page(intent: Intent?): String? = intent?.getStringExtra(EXTRA_PAGE)

    private const val HOST = "hyperchad"
    private const val ACTION_OPEN_PAGE = "com.hyperchad.action.OPEN_PAGE"
    private const val EXTRA_PAGE = "com.hyperchad.page"

    /** Sends the app's Rust an event from [plugin]; [payload] is JSON. */
    fun emit(plugin: String, event: String, payload: String = "null") {
        nativeEmit(plugin, event, payload)
    }

    /** A message from the app's Rust, on any thread. */
    @JvmStatic
    fun dispatch(plugin: String, method: String, payload: String) {
        main.post {
            if (plugin == HOST) {
                host(method, payload)
            } else {
                plugins[plugin]?.onMessage(method, payload)
                    ?: Log.w("HyperChadPlugins", "no plugin $plugin for $method")
            }
        }
    }

    /** A message about the whole app (`hyperchad_platform::HOST`), for every plugin. */
    private fun host(method: String, payload: String) {
        when (method) {
            "pageShown" -> {
                val page = org.json.JSONArray("[$payload]").getString(0)
                plugins.values.forEach { it.onPageShown(page) }
            }
            else -> Log.w("HyperChadPlugins", "unknown host message $method")
        }
    }

    @JvmStatic private external fun nativeAttach()

    @JvmStatic private external fun nativeProvideContext(context: Context)

    @JvmStatic private external fun nativeEmit(plugin: String, event: String, payload: String)

    private object Lifecycle : Application.ActivityLifecycleCallbacks {
        override fun onActivityCreated(activity: Activity, state: Bundle?) {}

        override fun onActivityStarted(activity: Activity) =
            plugins.values.forEach { it.onActivityStarted(activity) }

        override fun onActivityResumed(activity: Activity) {}

        override fun onActivityPaused(activity: Activity) {}

        override fun onActivityStopped(activity: Activity) =
            plugins.values.forEach { it.onActivityStopped(activity) }

        override fun onActivitySaveInstanceState(activity: Activity, state: Bundle) {}

        override fun onActivityDestroyed(activity: Activity) =
            plugins.values.forEach { it.onActivityDestroyed(activity) }
    }
}
