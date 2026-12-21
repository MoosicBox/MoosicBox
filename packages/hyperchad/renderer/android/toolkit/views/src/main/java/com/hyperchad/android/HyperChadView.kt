package com.hyperchad.android

import android.app.Activity
import android.content.Context
import android.graphics.Bitmap
import android.os.Build
import android.util.Log
import android.view.MotionEvent
import android.view.WindowInsets
import kotlin.math.max

/**
 * A HyperChad app shown with Android views.
 *
 * Load the app's native library, add this view to an activity and call [start].
 * Forward the activity's back press to [back] (or call [handleBack] from
 * `onCreate`), and call [stop] when the activity is destroyed.
 *
 * The app runs in a [HyperChadSession]; this view applies its frames to one
 * Android view per node.
 */
class HyperChadView(context: Context) : NodeLayout(context), NodeHost {
    /** The running app. */
    val session = HyperChadSession(context)
    private val nodes = HashMap<Long, NodeView>()
    private var revision = 0L
    private var gesture = 0L

    /** Space the system bars, display cutout and keyboard take: left, top, right, bottom. */
    private var insets = intArrayOf(0, 0, 0, 0)

    /** Called when the app names a window title. */
    var onTitle: ((String?) -> Unit)? = null

    /** Called for a custom action the app's host handles. */
    var onAction: ((String) -> Unit)?
        get() = session.onAction
        set(value) { session.onAction = value }

    /** Whether the app has a page to go back to. */
    val canGoBack: Boolean get() = session.canGoBack

    /** Called when [canGoBack] changes. */
    var onCanGoBackChanged: ((Boolean) -> Unit)?
        get() = session.onCanGoBackChanged
        set(value) { session.onCanGoBackChanged = value }

    init {
        HyperChadText.density = resources.displayMetrics.density
        isFocusable = true
        isFocusableInTouchMode = true
        session.onFrame = ::apply
    }

    /** Starts the app; its native library must already be loaded. */
    fun start() {
        if (session.started) return
        session.start()
        if (width > 0) sendResize(width, height)
    }

    /** Stops the app and releases its session. */
    fun stop() = session.stop()

    /** See [HyperChadSession.back]. */
    fun back(): Boolean = session.back()

    /** See [HyperChadSession.handleBack]. */
    fun handleBack(activity: Activity) = session.handleBack(activity)

    /** Queues [input]; the session wakes the frame thread to apply it. */
    override fun send(input: Input) = session.send(input)

    override fun loadImage(source: String, into: (Bitmap?) -> Unit) {
        if (source.startsWith("http://") || source.startsWith("https://")) {
            NodeView.loadWebImage(source, into)
        } else {
            Log.w(TAG, "app images are not loaded yet: $source")
            into(null)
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
        val light = HyperChadSession.isLight(color)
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
    }
}
