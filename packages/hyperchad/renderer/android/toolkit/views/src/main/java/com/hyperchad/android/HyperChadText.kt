package com.hyperchad.android

import android.graphics.Typeface
import android.text.Layout
import android.text.StaticLayout
import android.text.TextPaint
import android.text.TextUtils
import kotlin.math.ceil
import kotlin.math.max

/**
 * Text measurement and layout shared by Rust's layout and the views that draw.
 *
 * Rust lays out with [measure]; text views draw with [layout]. Both build the same
 * [StaticLayout] from the same paint, so the lines Rust measured are the lines
 * Android draws.
 */
object HyperChadText {
    /** Logical points (dp) to pixels; set by [HyperChadView] before any layout. */
    @Volatile
    @JvmStatic
    var density: Float = 1f

    private val typefaces = HashMap<String, Typeface>()

    @JvmStatic
    fun typeface(families: String, weight: Int, italic: Boolean): Typeface = synchronized(typefaces) {
        val key = "$families|$weight|$italic"
        typefaces.getOrPut(key) {
            val family = families.split(',').map { it.trim().trim('"', '\'') }.firstOrNull { it.isNotEmpty() }
            val base = when (family?.lowercase()) {
                null, "", "sans-serif", "system-ui", "-apple-system", "inter", "roboto" -> Typeface.SANS_SERIF
                "serif" -> Typeface.SERIF
                "monospace", "ui-monospace" -> Typeface.MONOSPACE
                else -> Typeface.create(family, Typeface.NORMAL)
            }
            Typeface.create(base, weight.coerceIn(1, 1000), italic)
        }
    }

    fun paint(families: String, weight: Int, italic: Boolean, sizeDp: Float, color: Int = 0xff000000.toInt()): TextPaint =
        TextPaint(TextPaint.ANTI_ALIAS_FLAG or TextPaint.SUBPIXEL_TEXT_FLAG).apply {
            typeface = typeface(families, weight, italic)
            // `density` alone would be TextPaint's own field (always 1) in this scope.
            textSize = sizeDp * HyperChadText.density
            this.color = color
        }

    fun layout(text: CharSequence, paint: TextPaint, widthPx: Int, align: Layout.Alignment, ellipsize: Boolean): StaticLayout =
        StaticLayout.Builder.obtain(text, 0, text.length, paint, max(widthPx, 1))
            .setAlignment(align)
            .setIncludePad(false)
            .setLineSpacing(0f, 1f)
            .apply {
                if (ellipsize) {
                    setEllipsize(TextUtils.TruncateAt.END)
                    setMaxLines(1)
                }
            }
            .build()

    /**
     * The layout a text node draws: [text] in a box [widthDp] logical points
     * wide, with the lines Rust measured. Every Android toolkit draws text
     * nodes with it.
     */
    fun textLayout(text: Text, widthDp: Float): StaticLayout {
        // The measured width, rounded up: rounding the box's width down to whole
        // pixels would make a line that exactly fits break.
        val widthPx = max(1, ceil(widthDp * density).toInt() + 1)
        val paint = paint(text.families.joinToString(","), text.weight, text.italic, text.size, text.color.argb)
        paint.isUnderlineText = text.underline
        paint.isStrikeThruText = text.strikethrough
        val align = when (text.align) {
            TextAlign.CENTER -> Layout.Alignment.ALIGN_CENTER
            TextAlign.END -> Layout.Alignment.ALIGN_OPPOSITE
            else -> Layout.Alignment.ALIGN_NORMAL
        }
        // A run that must not wrap is laid out wide enough for one line.
        val layoutWidth = if (text.wrap == TextWrap.WRAP) widthPx else
            max(widthPx, ceil(paint.measureText(text.content)).toInt() + 1)
        return layout(text.content, paint, layoutWidth, align, text.wrap == TextWrap.ELLIPSIS)
    }

    /**
     * Each line's width and height in logical points, flattened as
     * `[width0, height0, width1, height1, ...]`. Called by Rust's layout.
     */
    @JvmStatic
    fun measure(text: String, families: String, weight: Int, size: Float, wrapWidth: Float, preserve: Boolean): FloatArray {
        val paint = paint(families, weight, false, size)
        val unbounded = wrapWidth.isInfinite() || wrapWidth > 1_000_000f
        val widthPx = if (unbounded) {
            // One line per authored line: wide enough never to wrap.
            ceil(text.split('\n').maxOf { paint.measureText(it) }).toInt() + 1
        } else {
            ceil(wrapWidth * density).toInt()
        }
        val content = if (preserve) text else text.replace('\n', ' ')
        val layout = layout(content, paint, widthPx, Layout.Alignment.ALIGN_NORMAL, ellipsize = false)
        val rows = FloatArray(layout.lineCount * 2)
        for (line in 0 until layout.lineCount) {
            rows[line * 2] = layout.getLineWidth(line) / density
            rows[line * 2 + 1] = (layout.getLineBottom(line) - layout.getLineTop(line)) / density
        }
        return rows
    }
}
