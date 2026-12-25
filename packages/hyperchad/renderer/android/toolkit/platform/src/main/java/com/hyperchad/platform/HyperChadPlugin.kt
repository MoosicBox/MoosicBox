package com.hyperchad.platform

import android.app.Activity
import android.content.Context
import android.content.Intent

/**
 * A platform plugin: Kotlin that does what only the platform can for a
 * HyperChad app (a media session, the lock screen's controls). The app's Rust
 * sends it messages with `hyperchad_platform::send`, and it sends events back
 * with [HyperChadPlugins.emit]; both carry a JSON payload.
 *
 * Every callback runs on the main thread.
 */
interface HyperChadPlugin {
    /** The plugin's name, which the app's Rust addresses it by. */
    val name: String

    /** Once, before anything else, with the application's context. */
    fun onAttach(context: Context) {}

    /** A message from the app's Rust. */
    fun onMessage(method: String, payload: String) {}

    fun onActivityCreated(activity: Activity) {}

    /**
     * The app now shows [page] (a path, with any query), whichever way the
     * user got there.
     */
    fun onPageShown(page: String) {}

    /** The app's activity got a new intent (a link opened while it runs). */
    fun onNewIntent(activity: Activity, intent: Intent) {}

    fun onActivityStarted(activity: Activity) {}

    fun onActivityStopped(activity: Activity) {}

    fun onActivityDestroyed(activity: Activity) {}
}
