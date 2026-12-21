package com.hyperchad.android

import android.app.Activity
import android.content.Context
import android.os.Build
import android.content.Intent
import android.graphics.Bitmap
import android.net.Uri
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.MessageQueue
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Log
import android.view.MotionEvent
import android.view.WindowInsets
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher
import kotlin.math.max

/**
 * A HyperChad app shown with Android views.
 *
 * Load the app's native library, add this view to an activity and call [start].
 * Forward the activity's back press to [back], and call [stop] when the activity
 * is destroyed.
 *
 * Frames are produced (routing, layout, diffing) and decoded on a frame thread;
 * the UI thread only applies them to the views, so input stays responsive
 * while a large page lays out.
 */
class HyperChadView(context: Context) : NodeLayout(context), NodeHost {
    @Volatile private var handle = 0L
    private var wakeFd: ParcelFileDescriptor? = null
    private val main = Handler(Looper.getMainLooper())
    private var worker: HandlerThread? = null
    @Volatile private var frames: Handler? = null
    private val nodes = HashMap<Long, NodeView>()
    private var revision = 0L
    private var gesture = 0L
    private val frameRunnable = Runnable { runFrame() }

    /** Space the system bars, display cutout and keyboard take: left, top, right, bottom. */
    private var insets = intArrayOf(0, 0, 0, 0)

    /** Called when the app names a window title. */
    var onTitle: ((String?) -> Unit)? = null

    /** Called for a custom action the app's host handles. */
    var onAction: ((String) -> Unit)? = null

    /** Whether the app has a page to go back to. */
    var canGoBack = false
        private set

    /** Called when [canGoBack] changes. */
    var onCanGoBackChanged: ((Boolean) -> Unit)? = null

    init {
        HyperChadText.density = resources.displayMetrics.density
        isFocusable = true
        isFocusableInTouchMode = true
    }

    /** Starts the app; its native library must already be loaded. */
    fun start() {
        if (handle != 0L) return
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
        if (width > 0) sendResize(width, height)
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

    /** Queues [input]; the session wakes the frame thread to apply it. */
    override fun send(input: Input) {
        val session = handle
        if (session == 0L) return
        HyperChadNative.input(session, Protocol.encodeInput(input))
    }

    override fun loadImage(source: String, into: (Bitmap?) -> Unit) {
        if (source.startsWith("http://") || source.startsWith("https://")) {
            NodeView.loadWebImage(source, into)
        } else {
            Log.w(TAG, "app images are not loaded yet: $source")
            into(null)
        }
    }

    /** On the frame thread: produces and decodes a frame, then hands it to the UI thread. */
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
                    apply(frame)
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

    private fun container(parent: Long?): NodeLayout = parent?.let { nodes[it]?.children } ?: this

    private fun forget(view: NodeView) {
        nodes.remove(view.nodeId)
        val children = view.children
        for (i in 0 until children.childCount) {
            (children.getChildAt(i) as? NodeView)?.let { forget(it) }
        }
    }

    private fun apply(frame: Frame) {
        if (!frame.reset && frame.base != revision) {
            Log.w(TAG, "frame for revision ${frame.base}, views at $revision: resetting")
            send(Input.ResetRequested)
            return
        }
        if (frame.reset) {
            nodes.values.toList().forEach { (it.parent as? NodeLayout)?.removeView(it) }
            nodes.clear()
            removeAllViews()
        }
        for (patch in frame.patches) {
            when (patch) {
                is Patch.Insert -> {
                    val view = NodeView(context, patch.id, this)
                    view.rect = patch.rect
                    view.bind(patch.data)
                    nodes[patch.id] = view
                    val parent = container(patch.parent)
                    parent.addView(view, viewIndex(parent, patch.index))
                }
                is Patch.Remove -> nodes[patch.id]?.let { view ->
                    (view.parent as? NodeLayout)?.removeView(view)
                    forget(view)
                }
                is Patch.Move -> nodes[patch.id]?.let { view ->
                    (view.parent as? NodeLayout)?.removeView(view)
                    val parent = container(patch.parent)
                    parent.addView(view, viewIndex(parent, patch.index))
                }
                is Patch.Update -> nodes[patch.id]?.bind(patch.data)
                is Patch.SetRect -> nodes[patch.id]?.let { it.rect = patch.rect; it.requestLayout() }
                is Patch.SetScroll -> nodes[patch.id]?.scrollContentTo(patch.x, patch.y)
                is Patch.SetBackground -> setWindowBackground(patch.color)
                is Patch.SetTitle -> onTitle?.invoke(patch.title)
                is Patch.Focus -> {
                    if (patch.id == null) nodes.values.forEach { it.focusField(false) }
                    else nodes[patch.id]?.focusField(true)
                }
            }
        }
        revision = frame.revision
        requestLayout()
    }

    /**
     * Paints the window, system bars included, and keeps the bars' icons
     * readable on it: dark icons on a light color, light icons on a dark one.
     */
    private fun setWindowBackground(color: Color?) {
        setBackgroundColor(color?.argb ?: 0)
        if (Build.VERSION.SDK_INT < 30) return
        // Relative luminance, roughly: a transparent window shows the light theme.
        val light = color == null || color.a < 128 ||
            (0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b) / 255 > 0.5
        val bars = android.view.WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
            android.view.WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
        windowInsetsController?.setSystemBarsAppearance(if (light) bars else 0, bars)
    }

    /** The view position of node child [index]; a widget or scroller may come first. */
    private fun viewIndex(parent: NodeLayout, index: Int): Int {
        var seen = 0
        for (position in 0 until parent.childCount) {
            if (parent.getChildAt(position) is NodeView) {
                if (seen == index) return position
                seen += 1
            }
        }
        return parent.childCount
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        sendResize(w, h)
    }

    override fun onApplyWindowInsets(windowInsets: WindowInsets): WindowInsets {
        val next = if (android.os.Build.VERSION.SDK_INT >= 30) {
            val bars = windowInsets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
            val ime = windowInsets.getInsets(WindowInsets.Type.ime())
            intArrayOf(bars.left, bars.top, bars.right, max(bars.bottom, ime.bottom))
        } else {
            @Suppress("DEPRECATION")
            intArrayOf(
                windowInsets.systemWindowInsetLeft,
                windowInsets.systemWindowInsetTop,
                windowInsets.systemWindowInsetRight,
                windowInsets.systemWindowInsetBottom,
            )
        }
        if (!next.contentEquals(insets)) {
            insets = next
            if (width > 0) sendResize(width, height)
            requestLayout()
        }
        return windowInsets
    }

    /** The app gets the window minus the insets; root nodes start inside them. */
    private fun sendResize(w: Int, h: Int) {
        val density = HyperChadText.density
        val width = (w - insets[0] - insets[2]).coerceAtLeast(0)
        val height = (h - insets[1] - insets[3]).coerceAtLeast(0)
        send(Input.Resize(width / density, height / density, density))
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        for (i in 0 until childCount) {
            val child = getChildAt(i)
            if (child is NodeView) {
                val left = insets[0] + px(child.rect.x)
                val top = insets[1] + px(child.rect.y)
                child.layout(left, top, left + px(child.rect.width), top + px(child.rect.height))
            }
        }
    }

    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        val phase = when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> { gesture += 1; PointerPhase.DOWN }
            MotionEvent.ACTION_MOVE -> PointerPhase.MOVE
            MotionEvent.ACTION_UP -> PointerPhase.UP
            MotionEvent.ACTION_CANCEL -> PointerPhase.CANCEL
            else -> null
        }
        if (phase != null) {
            val density = HyperChadText.density
            send(
                Input.Pointer(
                    gesture,
                    phase,
                    (event.x - insets[0]) / density,
                    (event.y - insets[1]) / density,
                    touch = event.getToolType(0) == MotionEvent.TOOL_TYPE_FINGER,
                ),
            )
        }
        return super.dispatchTouchEvent(event) || phase != null
    }

    override fun onDetachedFromWindow() {
        super.onDetachedFromWindow()
        stop()
    }

    companion object {
        private const val TAG = "HyperChad"
        private const val SLOW_FRAME_NS = 16_000_000L
    }
}
