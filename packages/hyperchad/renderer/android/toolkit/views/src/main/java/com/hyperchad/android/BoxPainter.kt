package com.hyperchad.android

import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import kotlin.math.max
import kotlin.math.min

/**
 * Paints a box's background and borders as a browser does. The borders fill
 * the band between the box's rounded outline and its inner edge, whose corners
 * shrink by the borders' widths; each side reaches the lines joining the outer
 * corners to the inner ones. So a round button's thick bottom border is a
 * crescent, and a thin border on a circle is a ring.
 */
object BoxPainter {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.FILL }
    private val outer = Path()
    private val inner = Path()
    private val ring = Path()
    private val wedge = Path()
    private val rect = RectF()

    /**
     * Draws [style]'s background and borders in a [w] by [h] pixel box, and
     * between them, [content] (such as an image), clipped to the box's rounded
     * outline.
     */
    fun draw(canvas: Canvas, style: Style, w: Float, h: Float, density: Float, content: (() -> Unit)? = null) {
        if (w <= 0f || h <= 0f) return
        val r = radii(style.radii, w, h, density)
        outer.reset()
        rect.set(0f, 0f, w, h)
        outer.addRoundRect(rect, floatArrayOf(r[0], r[0], r[1], r[1], r[2], r[2], r[3], r[3]), Path.Direction.CW)
        style.background?.let {
            paint.color = it.argb
            canvas.drawPath(outer, paint)
        }
        if (content != null) {
            canvas.save()
            canvas.clipPath(outer)
            content()
            canvas.restore()
        }
        val widths = FloatArray(4) { style.borders[it].width * density }
        val sides = (0..3).filter { widths[it] > 0f }
        if (sides.isEmpty()) return
        val (t, rt, b, l) = widths.toList()
        inner.reset()
        if (w - l - rt > 0f && h - t - b > 0f) {
            rect.set(l, t, w - rt, h - b)
            inner.addRoundRect(
                rect,
                floatArrayOf(
                    max(0f, r[0] - l), max(0f, r[0] - t),
                    max(0f, r[1] - rt), max(0f, r[1] - t),
                    max(0f, r[2] - rt), max(0f, r[2] - b),
                    max(0f, r[3] - l), max(0f, r[3] - b),
                ),
                Path.Direction.CW,
            )
        }
        ring.set(outer)
        ring.op(inner, Path.Op.DIFFERENCE)
        if (sides.map { style.borders[it].color }.distinct().size == 1) {
            paint.color = style.borders[sides[0]].color.argb
            canvas.drawPath(ring, paint)
            return
        }
        for (side in sides) {
            when (side) {
                0 -> wedge(w, h, t, l, rt) { x, y -> x to y }
                1 -> wedge(h, w, rt, t, b) { x, y -> w - y to x }
                2 -> wedge(w, h, b, l, rt) { x, y -> x to h - y }
                else -> wedge(h, w, l, t, b) { x, y -> y to x }
            }
            wedge.op(ring, Path.Op.INTERSECT)
            paint.color = style.borders[side].color.argb
            canvas.drawPath(wedge, paint)
        }
    }

    /** The corners' radii in pixels, scaled down together where they'd overlap. */
    private fun radii(radii: FloatArray, w: Float, h: Float, density: Float): FloatArray {
        val r = FloatArray(4) { max(0f, radii[it]) * density }
        var scale = 1f
        for ((sum, side) in listOf(r[0] + r[1] to w, r[3] + r[2] to w, r[0] + r[3] to h, r[1] + r[2] to h)) {
            if (sum > side) scale = min(scale, side / sum)
        }
        return FloatArray(4) { r[it] * scale }
    }

    /**
     * Sets [wedge] to one side's part of the box: along a side [length] long, of
     * width [own], toward the box's middle ([depth] away is the far side),
     * bounded by the lines from its outer corners through the inner ones (where
     * the neighboring sides are [start] and [end] wide). [at] maps the side's own
     * coordinates (along it, into the box) to the box's.
     */
    private inline fun wedge(
        length: Float,
        depth: Float,
        own: Float,
        start: Float,
        end: Float,
        at: (Float, Float) -> Pair<Float, Float>,
    ) {
        val middle = depth / 2
        val first = start * middle / own
        val last = length - end * middle / own
        val points = if (first <= last) {
            listOf(0f to 0f, length to 0f, last to middle, first to middle)
        } else {
            // The joins meet before the middle.
            val reach = length / (start + end)
            listOf(0f to 0f, length to 0f, start * reach to own * reach)
        }
        wedge.reset()
        points.forEachIndexed { index, (x, y) ->
            val (px, py) = at(x, y)
            if (index == 0) wedge.moveTo(px, py) else wedge.lineTo(px, py)
        }
        wedge.close()
    }
}
