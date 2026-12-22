package com.hyperchad.android

import android.annotation.SuppressLint
import android.content.Context
import android.view.MotionEvent
import android.view.VelocityTracker
import android.view.ViewConfiguration
import android.widget.FrameLayout
import android.widget.OverScroller
import kotlin.math.abs
import kotlin.math.max

/**
 * Scrolls its one child both ways at once, as a browser's `overflow: auto` on
 * both axes does: a drag pans in any direction and a fling carries on. Android's
 * own scroll views each move along one axis only.
 *
 * Its children keep their taps: it takes a gesture over only once it has moved
 * further than a tap can.
 */
open class PanView(context: Context) : FrameLayout(context) {
    private val scroller = OverScroller(context)
    private val config = ViewConfiguration.get(context)
    private val slop = config.scaledTouchSlop
    private val minFling = config.scaledMinimumFlingVelocity.toFloat()
    private val maxFling = config.scaledMaximumFlingVelocity.toFloat()
    private var velocity: VelocityTracker? = null
    private var downX = 0f
    private var downY = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var dragging = false

    private val rangeX get() = max(0, (if (childCount > 0) getChildAt(0).width else 0) - width)
    private val rangeY get() = max(0, (if (childCount > 0) getChildAt(0).height else 0) - height)

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val width = MeasureSpec.getSize(widthMeasureSpec)
        val height = MeasureSpec.getSize(heightMeasureSpec)
        if (childCount > 0) {
            // Unbounded both ways, but told the viewport's size, so the child
            // is as large as its content or the viewport, whichever is larger.
            getChildAt(0).measure(
                MeasureSpec.makeMeasureSpec(width, MeasureSpec.UNSPECIFIED),
                MeasureSpec.makeMeasureSpec(height, MeasureSpec.UNSPECIFIED),
            )
        }
        setMeasuredDimension(width, height)
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        if (childCount > 0) {
            val child = getChildAt(0)
            child.layout(0, 0, child.measuredWidth, child.measuredHeight)
        }
        // A smaller child may leave the old offset past the end.
        scrollTo(scrollX, scrollY)
    }

    override fun scrollTo(x: Int, y: Int) {
        super.scrollTo(x.coerceIn(0, rangeX), y.coerceIn(0, rangeY))
    }

    override fun computeScroll() {
        if (scroller.computeScrollOffset()) {
            scrollTo(scroller.currX, scroller.currY)
            postInvalidateOnAnimation()
        }
    }

    override fun onInterceptTouchEvent(event: MotionEvent): Boolean {
        track(event)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                down(event)
                // A touch while flinging stops it, and is the pan's, not a tap.
                dragging = !scroller.isFinished
                scroller.forceFinished(true)
            }
            MotionEvent.ACTION_MOVE -> if (!dragging) startDrag(event)
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> endDrag()
        }
        return dragging
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (event.actionMasked == MotionEvent.ACTION_DOWN) {
            velocity?.clear()
            down(event)
            scroller.forceFinished(true)
        }
        track(event)
        when (event.actionMasked) {
            MotionEvent.ACTION_MOVE -> {
                if (!dragging) startDrag(event)
                if (dragging) {
                    scrollBy((lastX - event.x).toInt(), (lastY - event.y).toInt())
                    lastX = event.x
                    lastY = event.y
                }
            }
            MotionEvent.ACTION_UP -> {
                if (dragging) {
                    velocity?.let { tracker ->
                        tracker.computeCurrentVelocity(1000, maxFling)
                        val vx = if (abs(tracker.xVelocity) >= minFling) tracker.xVelocity else 0f
                        val vy = if (abs(tracker.yVelocity) >= minFling) tracker.yVelocity else 0f
                        if (vx != 0f || vy != 0f) {
                            scroller.fling(scrollX, scrollY, -vx.toInt(), -vy.toInt(), 0, rangeX, 0, rangeY)
                            postInvalidateOnAnimation()
                        }
                    }
                }
                endDrag()
            }
            MotionEvent.ACTION_CANCEL -> endDrag()
        }
        return true
    }

    private fun down(event: MotionEvent) {
        downX = event.x
        downY = event.y
        lastX = event.x
        lastY = event.y
    }

    /** Takes the gesture over once it moves past a tap along an axis that scrolls. */
    private fun startDrag(event: MotionEvent) {
        val dx = abs(event.x - downX)
        val dy = abs(event.y - downY)
        if ((dx > slop && rangeX > 0) || (dy > slop && rangeY > 0)) {
            dragging = true
            parent?.requestDisallowInterceptTouchEvent(true)
            lastX = event.x
            lastY = event.y
        }
    }

    private fun track(event: MotionEvent) {
        val tracker = velocity ?: VelocityTracker.obtain().also { velocity = it }
        tracker.addMovement(event)
    }

    private fun endDrag() {
        dragging = false
        velocity?.recycle()
        velocity = null
    }
}
