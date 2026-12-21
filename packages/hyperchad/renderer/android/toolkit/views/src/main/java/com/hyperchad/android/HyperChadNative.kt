package com.hyperchad.android

/**
 * The native methods an app's Rust library exports with
 * `hyperchad_renderer_android::export_app!`. Load the library (for example with
 * `System.loadLibrary("my_app")`) before creating a [HyperChadView].
 */
object HyperChadNative {
    /**
     * Starts the app and returns its session handle; [context] is the
     * application's context, [textClass] measures text and [dataDir] is the
     * app's private files directory.
     */
    @JvmStatic external fun create(context: android.content.Context, textClass: Class<*>, dataDir: String): Long

    /** The descriptor that becomes readable when the session wants a frame. */
    @JvmStatic external fun wakeFd(handle: Long): Int

    /** One encoded [Input]. */
    @JvmStatic external fun input(handle: Long, bytes: ByteArray)

    /** The encoded [Frame] that brings the views up to date, or null. */
    @JvmStatic external fun frame(handle: Long, nowMs: Long): ByteArray?

    /** When to run a frame unprompted, on the frame clock, or -1. */
    @JvmStatic external fun nextDeadline(handle: Long): Long

    /**
     * The encoded image the app ships at [source] (one not on the web), SVGs
     * rasterized to fit [width] by [height] pixels; null if it has none. Never
     * waits for a frame.
     */
    @JvmStatic external fun image(handle: Long, source: String, width: Int, height: Int): ByteArray?

    /** Newline-separated `open:<url>` and `action:<name>` effects. */
    @JvmStatic external fun takeEffects(handle: Long): String

    /** Stops the app; the handle is invalid afterwards. */
    @JvmStatic external fun destroy(handle: Long)
}
