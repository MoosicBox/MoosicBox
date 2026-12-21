package com.hyperchad.android

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.MessageQueue
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Log
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher

/**
 * A running HyperChad app, for any toolkit to show: the app's native session,
 * the frame thread that produces and decodes its frames, its input queue and
 * its effects. The toolkit gets each frame on the main thread ([onFrame]) and
 * sends the user's input with [send].
 *
 * Frames are produced (routing, layout, diffing) and decoded on the frame
 * thread; the main thread only applies them, so input stays responsive while a
 * large page lays out.
 */
class HyperChadSession(private val context: Context) {
    @Volatile private var handle = 0L
    private var wakeFd: ParcelFileDescriptor? = null
    private val main = Handler(Looper.getMainLooper())
    private var worker: HandlerThread? = null
    @Volatile private var frames: Handler? = null
    private val frameRunnable = Runnable { runFrame() }

    /** Called on the main thread with each frame, to apply to the toolkit's tree. */
    var onFrame: ((Frame) -> Unit)? = null

    /** Called for a custom action the app's host handles. */
    var onAction: ((String) -> Unit)? = null

    /** Whether the app has a page to go back to. */
    var canGoBack = false
        private set

    /** Called when [canGoBack] changes. */
    var onCanGoBackChanged: ((Boolean) -> Unit)? = null

    /** Whether the app is running. */
    val started: Boolean get() = handle != 0L

    /** Starts the app; its native library must already be loaded. */
    fun start() {
        if (handle != 0L) return
        HyperChadText.density = context.resources.displayMetrics.density
        handle = HyperChadNative.create(context.applicationContext, HyperChadText::class.java, context.filesDir.absolutePath)
        val thread = HandlerThread("HyperChad frames").apply { start() }
        worker = thread
        val frames = Handler(thread.looper)
        this.frames = frames
        val fd = ParcelFileDescriptor.fromFd(HyperChadNative.wakeFd(handle))
        wakeFd = fd
        thread.looper.queue.addOnFileDescriptorEventListener(
            fd.fileDescriptor,
            MessageQueue.OnFileDescriptorEventListener.EVENT_INPUT,
        ) { _, _ ->
            runFrame()
            MessageQueue.OnFileDescriptorEventListener.EVENT_INPUT
        }
        frames.post(frameRunnable)
    }

    /** Stops the app and releases its session. */
    fun stop() {
        val session = handle
        if (session == 0L) return
        handle = 0L
        worker?.let { thread ->
            wakeFd?.let { thread.looper.queue.removeOnFileDescriptorEventListener(it.fileDescriptor) }
            // A frame in progress finishes before the session goes away.
            thread.quitSafely()
            thread.join()
        }
        wakeFd?.close()
        wakeFd = null
        worker = null
        frames = null
        main.removeCallbacksAndMessages(null)
        HyperChadNative.destroy(session)
    }

    /**
     * The encoded image the app ships at [source], fitting [width] by [height]
     * pixels, or null. Call off the main thread.
     */
    fun appImage(source: String, width: Int, height: Int): ByteArray? {
        val session = handle
        if (session == 0L) return null
        return HyperChadNative.image(session, source, width, height)
    }

    /** Queues [input]; the session wakes the frame thread to apply it. */
    fun send(input: Input) {
        val session = handle
        if (session == 0L) return
        HyperChadNative.input(session, Protocol.encodeInput(input))
    }

    /**
     * The platform's back action: goes back a page and returns true, or returns
     * false on the first page, where the platform's own back (leaving the app)
     * applies.
     */
    fun back(): Boolean {
        if (!canGoBack) return false
        send(Input.Back)
        return true
    }

    /**
     * Takes [activity]'s back gesture only while the app has a page to go back
     * to, so on the first page Android's own back, with its predictive
     * animation, leaves the app. Call from `onCreate`; before Android 13, call
     * [back] from `onBackPressed` and fall back to the default when it returns
     * false.
     */
    fun handleBack(activity: Activity) {
        if (Build.VERSION.SDK_INT < 33) return
        val callback = OnBackInvokedCallback { back() }
        var registered = false
        val update = { can: Boolean ->
            if (can && !registered) {
                activity.onBackInvokedDispatcher.registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    callback,
                )
                registered = true
            } else if (!can && registered) {
                activity.onBackInvokedDispatcher.unregisterOnBackInvokedCallback(callback)
                registered = false
            }
        }
        val previous = onCanGoBackChanged
        onCanGoBackChanged = { previous?.invoke(it); update(it) }
        update(canGoBack)
    }

    /** On the frame thread: produces and decodes a frame, then hands it to the main thread. */
    private fun runFrame() {
        val session = handle
        val frames = frames
        if (session == 0L || frames == null) return
        frames.removeCallbacks(frameRunnable)
        val now = SystemClock.uptimeMillis()
        val started = SystemClock.elapsedRealtimeNanos()
        val bytes = HyperChadNative.frame(session, now)
        val produced = SystemClock.elapsedRealtimeNanos()
        val frame = bytes?.let {
            try {
                Protocol.decodeFrame(it)
            } catch (error: ProtocolException) {
                Log.e(TAG, "bad frame: ${error.message}")
                HyperChadNative.input(session, Protocol.encodeInput(Input.ResetRequested))
                null
            }
        }
        val decoded = SystemClock.elapsedRealtimeNanos()
        val effects = HyperChadNative.takeEffects(session)
        val deadline = HyperChadNative.nextDeadline(session)
        if (frame != null || effects.isNotEmpty()) {
            main.post {
                if (handle != session) return@post
                if (frame != null) {
                    val applying = SystemClock.elapsedRealtimeNanos()
                    onFrame?.invoke(frame)
                    val applied = SystemClock.elapsedRealtimeNanos()
                    // A frame that misses its vsync says where its time went.
                    if (applied - applying > SLOW_FRAME_NS || decoded - started > SLOW_FRAME_NS) {
                        Log.d(
                            TAG,
                            "slow frame: native ${(produced - started) / 1_000_000}ms, " +
                                "decode ${(decoded - produced) / 1_000_000}ms (frame thread), " +
                                "apply ${(applied - applying) / 1_000_000}ms (UI thread) " +
                                "(${frame.patches.size} patches, ${bytes?.size} bytes)",
                        )
                    }
                }
                effects(effects)
            }
        }
        if (deadline >= 0) frames.postDelayed(frameRunnable, (deadline - now).coerceAtLeast(0))
    }

    private fun effects(effects: String) {
        if (effects.isEmpty()) return
        for (effect in effects.split('\n')) {
            when {
                effect.startsWith("open:") -> runCatching {
                    context.startActivity(
                        Intent(Intent.ACTION_VIEW, Uri.parse(effect.removePrefix("open:")))
                            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                    )
                }.onFailure { Log.w(TAG, "cannot open ${effect.removePrefix("open:")}: $it") }
                effect.startsWith("action:") -> onAction?.invoke(effect.removePrefix("action:"))
                effect.startsWith("back:") -> {
                    val can = effect == "back:1"
                    if (can != canGoBack) {
                        canGoBack = can
                        onCanGoBackChanged?.invoke(can)
                    }
                }
            }
        }
    }

    companion object {
        private const val TAG = "HyperChad"
        private const val SLOW_FRAME_NS = 16_000_000L

        /**
         * Whether [color] is light enough for dark system bar icons; a missing
         * or translucent color shows the light theme.
         */
        fun isLight(color: Color?): Boolean = color == null || color.a < 128 ||
            (0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b) / 255 > 0.5
    }
}
