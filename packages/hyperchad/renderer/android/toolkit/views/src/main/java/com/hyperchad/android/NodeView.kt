package com.hyperchad.android

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Outline
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PorterDuff
import android.graphics.PorterDuffXfermode
import android.graphics.RectF
import android.os.Handler
import android.os.Looper
import android.text.Editable
import android.text.InputType
import android.text.StaticLayout
import android.text.TextWatcher
import android.util.LruCache
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewOutlineProvider
import android.view.inputmethod.EditorInfo
import android.widget.AdapterView
import android.widget.ArrayAdapter
import android.widget.CheckBox
import android.widget.EditText
import android.widget.HorizontalScrollView
import android.widget.ScrollView
import android.widget.Spinner
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Executors
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** Children positioned at their protocol rects, in logical points. */
open class NodeLayout(context: Context) : ViewGroup(context) {
    init {
        clipChildren = false
        clipToPadding = false
    }

    protected fun px(dp: Float): Int = (dp * HyperChadText.density).roundToInt()

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        for (i in 0 until childCount) {
            val child = getChildAt(i)
            if (child is NodeView) {
                child.measure(
                    MeasureSpec.makeMeasureSpec(px(child.rect.width), MeasureSpec.EXACTLY),
                    MeasureSpec.makeMeasureSpec(px(child.rect.height), MeasureSpec.EXACTLY),
                )
            }
        }
        setMeasuredDimension(
            MeasureSpec.getSize(widthMeasureSpec),
            MeasureSpec.getSize(heightMeasureSpec),
        )
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        for (i in 0 until childCount) {
            val child = getChildAt(i)
            if (child is NodeView) {
                val left = px(child.rect.x)
                val top = px(child.rect.y)
                child.layout(left, top, left + px(child.rect.width), top + px(child.rect.height))
            }
        }
    }

    override fun shouldDelayChildPressedState(): Boolean = false
}

/** The scrolled content of a scroll container: as large as its children reach. */
class ScrollContent(context: Context) : NodeLayout(context) {
    var contentWidth = 0f
    var contentHeight = 0f

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
        setMeasuredDimension(
            max(px(contentWidth), MeasureSpec.getSize(widthMeasureSpec)),
            max(px(contentHeight), MeasureSpec.getSize(heightMeasureSpec)),
        )
    }
}

/** How a node talks back to the session. */
interface NodeHost {
    fun send(input: Input)
    fun loadImage(source: String, width: Int, height: Int, into: (Bitmap?) -> Unit)
}

/** One protocol node: its style, its content and its children. */
@SuppressLint("ViewConstructor")
class NodeView(context: Context, val nodeId: Long, private val host: NodeHost) : NodeLayout(context) {
    var rect = Rect(0f, 0f, 0f, 0f)
    var data: NodeData? = null
        private set

    /** Where this node's children live: itself, or its scrolled content. */
    var children: NodeLayout = this
        private set

    private var scroller: ViewGroup? = null
    private var widget: View? = null
    private var binding = false
    private var textLayout: StaticLayout? = null
    private var textLayoutKey: Any? = null
    private var bitmap: Bitmap? = null
    private var imageSource: String? = null
    private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
    private val path = Path()
    private val bounds = RectF()

    init {
        setWillNotDraw(false)
    }

    fun bind(next: NodeData) {
        val previous = data
        data = next
        binding = true
        try {
            bindStyle(next.style)
            bindScroll(next.scroll)
            bindContent(previous?.content, next.content)
            if (next.interactive && next.content !is Content.ControlContent || next.content.isPressable()) {
                isClickable = true
                setOnClickListener { host.send(Input.Activated(nodeId)) }
            } else if (!next.interactive) {
                setOnClickListener(null)
                isClickable = false
            }
        } finally {
            binding = false
        }
        invalidate()
    }

    private fun Content.isPressable(): Boolean = this is Content.ControlContent &&
        (control is Control.Button || control is Control.Link)

    private fun bindStyle(style: Style) {
        alpha = style.opacity
        visibility = if (style.visible) View.VISIBLE else View.INVISIBLE
        // Overflow clips what's inside a box to the box, as in CSS: its own
        // outline clips it and its descendants. (A ViewGroup's clipChildren
        // would instead clip each child to the child's own bounds, cutting off
        // a child's child moved past them, such as a lifted tile.)
        if (style.clip) {
            val rounded = style.radii.any { it > 0f }
            outlineProvider = object : ViewOutlineProvider() {
                override fun getOutline(view: View, outline: Outline) {
                    if (rounded) {
                        roundedPath(view.width.toFloat(), view.height.toFloat(), style.radii)
                        outline.setPath(path)
                    } else {
                        outline.setRect(0, 0, view.width, view.height)
                    }
                }
            }
            clipToOutline = true
        } else {
            clipToOutline = false
            outlineProvider = ViewOutlineProvider.BACKGROUND
        }
    }

    private fun bindScroll(scroll: Scroll?) {
        val existing = scroller
        if (scroll == null) {
            if (existing != null) {
                val content = children
                removeView(existing)
                (existing as ViewGroup).removeAllViews()
                while (content.childCount > 0) {
                    val child = content.getChildAt(0)
                    content.removeViewAt(0)
                    addView(child)
                }
                scroller = null
                children = this
            }
            return
        }
        val content = (children as? ScrollContent) ?: ScrollContent(context)
        content.contentWidth = scroll.contentWidth
        content.contentHeight = scroll.contentHeight
        val both = scroll.x && scroll.y
        val horizontal = scroll.x && !scroll.y
        val matches = when (existing) {
            null -> false
            is PanView -> both
            is HorizontalScrollView -> horizontal
            else -> !both && !horizontal
        }
        if (!matches) {
            existing?.let { (it as ViewGroup).removeView(content); removeView(it) }
            val view: ViewGroup = if (both) {
                object : PanView(context) {
                    override fun onScrollChanged(l: Int, t: Int, oldl: Int, oldt: Int) {
                        super.onScrollChanged(l, t, oldl, oldt)
                        host.send(Input.ScrollTo(nodeId, l / HyperChadText.density, t / HyperChadText.density))
                    }
                }
            } else if (horizontal) {
                object : HorizontalScrollView(context) {
                    override fun onScrollChanged(l: Int, t: Int, oldl: Int, oldt: Int) {
                        super.onScrollChanged(l, t, oldl, oldt)
                        host.send(Input.ScrollTo(nodeId, l / HyperChadText.density, t / HyperChadText.density))
                    }
                }.apply { isFillViewport = true }
            } else {
                object : ScrollView(context) {
                    override fun onScrollChanged(l: Int, t: Int, oldl: Int, oldt: Int) {
                        super.onScrollChanged(l, t, oldl, oldt)
                        host.send(Input.ScrollTo(nodeId, l / HyperChadText.density, t / HyperChadText.density))
                    }
                }.apply { isFillViewport = true }
            }
            view.overScrollMode = View.OVER_SCROLL_IF_CONTENT_SCROLLS
            // Move the children the node already has into the scrolled content.
            if (children === this) {
                val moved = (0 until childCount).map { getChildAt(it) }.filterIsInstance<NodeView>()
                moved.forEach { removeView(it); content.addView(it) }
            }
            view.addView(content, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
            addView(view, 0)
            scroller = view
        }
        children = content
        content.requestLayout()
    }

    /** An offset that came before the scroller was laid out, for after. */
    private var pendingScroll: Pair<Int, Int>? = null

    fun scrollContentTo(x: Float, y: Float) {
        val offset = (x * HyperChadText.density).roundToInt() to (y * HyperChadText.density).roundToInt()
        val view = scroller ?: return
        // A scroller clamps to its content, which it has none of until laid out.
        if (view.isLaidOut && !view.isLayoutRequested) {
            view.scrollTo(offset.first, offset.second)
        } else {
            pendingScroll = offset
        }
    }

    private fun bindContent(previous: Content?, content: Content) {
        when (content) {
            is Content.Image -> {
                setWidget(null)
                if (content.source != imageSource) {
                    imageSource = content.source
                    bitmap = null
                    val density = HyperChadText.density
                    host.loadImage(
                        content.source,
                        (rect.width * density).roundToInt(),
                        (rect.height * density).roundToInt(),
                    ) { loaded ->
                        if (imageSource == content.source) {
                            bitmap = loaded
                            invalidate()
                        }
                    }
                }
                contentDescription = content.alt
            }
            is Content.ControlContent -> bindControl(previous, content.control)
            else -> {
                setWidget(null)
                imageSource = null
                bitmap = null
            }
        }
        if (content is Content.TextRun) {
            contentDescription = content.text.content
        }
    }

    private fun setWidget(view: View?) {
        if (widget === view) return
        widget?.let { removeView(it) }
        widget = view
        view?.let { addView(it, 0) }
    }

    private fun applyText(view: EditText, text: Text) {
        view.typeface = HyperChadText.typeface(text.families.joinToString(","), text.weight, text.italic)
        view.textSize = text.size
        view.setTextColor(text.color.argb)
        view.gravity = Gravity.CENTER_VERTICAL or when (text.align) {
            TextAlign.CENTER -> Gravity.CENTER_HORIZONTAL
            TextAlign.END -> Gravity.END
            else -> Gravity.START
        }
    }

    private fun bindControl(previous: Content?, control: Control) {
        when (control) {
            is Control.TextField -> {
                val field = (widget as? EditText) ?: EditText(context).also { field ->
                    field.background = null
                    field.setPadding(0, 0, 0, 0)
                    field.addTextChangedListener(object : TextWatcher {
                        override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
                        override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
                        override fun afterTextChanged(s: Editable?) {
                            if (!binding) host.send(Input.TextChanged(nodeId, s?.toString() ?: ""))
                        }
                    })
                    field.setOnFocusChangeListener { _, focused ->
                        host.send(Input.Focused(if (focused) nodeId else null))
                        if (!focused) host.send(Input.TextCommitted(nodeId))
                    }
                    field.setOnEditorActionListener { _, action, _ ->
                        if (action == EditorInfo.IME_ACTION_DONE || action == EditorInfo.IME_ACTION_GO) {
                            // Return submits the field's form, as Enter does in a browser.
                            host.send(Input.TextCommitted(nodeId))
                            host.send(Input.Submit(nodeId))
                        }
                        false
                    }
                    setWidget(field)
                }
                field.inputType = when (control.kind) {
                    TextFieldKind.PASSWORD -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
                    TextFieldKind.EMAIL -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS
                    TextFieldKind.NUMBER -> InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_FLAG_DECIMAL
                    TextFieldKind.TEL -> InputType.TYPE_CLASS_PHONE
                    TextFieldKind.URL -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
                    TextFieldKind.MULTILINE -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
                    else -> InputType.TYPE_CLASS_TEXT
                }
                field.isSingleLine = control.kind != TextFieldKind.MULTILINE
                field.hint = control.placeholder
                field.isEnabled = control.enabled
                applyText(field, control.text)
                // The user's edits stand until the app itself changes the value.
                val before = ((previous as? Content.ControlContent)?.control as? Control.TextField)?.value
                if ((before == null || before != control.value) && field.text.toString() != control.value) {
                    field.setText(control.value)
                }
            }
            is Control.Checkbox -> {
                val box = (widget as? CheckBox) ?: CheckBox(context).also { box ->
                    box.setOnCheckedChangeListener { _, checked ->
                        if (!binding) host.send(Input.Toggled(nodeId, checked))
                    }
                    setWidget(box)
                }
                val before = ((previous as? Content.ControlContent)?.control as? Control.Checkbox)?.checked
                if (before == null || before != control.checked) box.isChecked = control.checked
                box.isEnabled = control.enabled
            }
            is Control.Select -> {
                val spinner = (widget as? Spinner) ?: Spinner(context).also { spinner ->
                    spinner.background = null
                    spinner.onItemSelectedListener = object : AdapterView.OnItemSelectedListener {
                        override fun onItemSelected(parent: AdapterView<*>?, view: View?, position: Int, rowId: Long) {
                            if (!binding) host.send(Input.Selected(nodeId, position))
                        }
                        override fun onNothingSelected(parent: AdapterView<*>?) {}
                    }
                    setWidget(spinner)
                }
                val previousOptions = ((previous as? Content.ControlContent)?.control as? Control.Select)?.options
                if (previousOptions != control.options || spinner.adapter == null) {
                    spinner.adapter = ArrayAdapter(context, android.R.layout.simple_spinner_dropdown_item, control.options)
                }
                val before = ((previous as? Content.ControlContent)?.control as? Control.Select)?.selected
                if (before == null || before != control.selected) {
                    control.selected?.let { if (it != spinner.selectedItemPosition) spinner.setSelection(it, false) }
                }
                spinner.isEnabled = control.enabled
            }
            is Control.Button, is Control.Link -> setWidget(null)
        }
    }

    fun focusField(focused: Boolean) {
        val field = widget as? EditText ?: return
        if (focused) field.requestFocus() else field.clearFocus()
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        super.onLayout(changed, l, t, r, b)
        val style = data?.style
        // A control's content sits inside the borders and padding.
        val inset = style?.let { s -> IntArray(4) { px(s.borders[it].width + s.padding[it]) } } ?: IntArray(4)
        widget?.let {
            it.measure(
                MeasureSpec.makeMeasureSpec(max(0, r - l - inset[1] - inset[3]), MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(max(0, b - t - inset[0] - inset[2]), MeasureSpec.EXACTLY),
            )
            it.layout(inset[3], inset[0], r - l - inset[1], b - t - inset[2])
        }
        scroller?.let {
            it.measure(
                MeasureSpec.makeMeasureSpec(r - l, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(b - t, MeasureSpec.EXACTLY),
            )
            it.layout(0, 0, r - l, b - t)
            pendingScroll?.let { (x, y) ->
                pendingScroll = null
                it.scrollTo(x, y)
            }
        }
        invalidateOutline()
    }

    private fun roundedPath(width: Float, height: Float, radii: FloatArray) {
        val d = HyperChadText.density
        path.reset()
        bounds.set(0f, 0f, width, height)
        val r = radii.map { it * d }
        path.addRoundRect(bounds, floatArrayOf(r[0], r[0], r[1], r[1], r[2], r[2], r[3], r[3]), Path.Direction.CW)
    }

    override fun onDraw(canvas: Canvas) {
        val data = data ?: return
        val style = data.style
        val w = width.toFloat()
        val h = height.toFloat()
        val content = data.content
        // An image takes the box's rounded shape, under its borders.
        val image = (content as? Content.Image)?.let { { drawImage(canvas, it.fit) } }
        BoxPainter.draw(canvas, style, w, h, HyperChadText.density, image)
        when (content) {
            is Content.TextRun -> drawText(canvas, content.text)
            is Content.Canvas -> drawCanvas(canvas, content.ops, w, h)
            else -> {}
        }
    }

    private val canvasPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val clearPaint = Paint().apply { xfermode = PorterDuffXfermode(PorterDuff.Mode.CLEAR) }

    /** Replays what the app drew, onto a layer so erasing leaves the background. */
    private fun drawCanvas(canvas: Canvas, ops: List<CanvasOp>, w: Float, h: Float) {
        if (ops.isEmpty()) return
        val d = HyperChadText.density
        val layer = canvas.saveLayer(0f, 0f, w, h, null)
        canvas.clipRect(0f, 0f, w, h)
        canvas.scale(d, d)
        canvasPaint.strokeWidth = 1f
        canvasPaint.color = android.graphics.Color.BLACK
        for (op in ops) {
            when (op) {
                is CanvasOp.StrokeWidth -> canvasPaint.strokeWidth = op.width
                is CanvasOp.StrokeColor -> canvasPaint.color = op.color.argb
                is CanvasOp.Line -> {
                    canvasPaint.style = Paint.Style.STROKE
                    canvas.drawLine(op.x1, op.y1, op.x2, op.y2, canvasPaint)
                }
                is CanvasOp.FillRect -> {
                    canvasPaint.style = Paint.Style.FILL
                    canvas.drawRect(minOf(op.x1, op.x2), minOf(op.y1, op.y2), maxOf(op.x1, op.x2), maxOf(op.y1, op.y2), canvasPaint)
                }
                is CanvasOp.ClearRect ->
                    canvas.drawRect(minOf(op.x1, op.x2), minOf(op.y1, op.y2), maxOf(op.x1, op.x2), maxOf(op.y1, op.y2), clearPaint)
            }
        }
        canvas.restoreToCount(layer)
    }

    private fun drawText(canvas: Canvas, text: Text) {
        // The measured width, rounded up: rounding the view's width down to whole
        // pixels would make a line that exactly fits break.
        val key = Pair(text, rect.width)
        val layout = if (textLayoutKey == key) {
            textLayout
        } else {
            HyperChadText.textLayout(text, rect.width).also {
                textLayout = it
                textLayoutKey = key
            }
        } ?: return
        canvas.save()
        if (text.wrap != TextWrap.WRAP) canvas.clipRect(0, 0, width, height)
        layout.draw(canvas)
        canvas.restore()
    }

    private fun drawImage(canvas: Canvas, fit: ImageFit) {
        val image = bitmap ?: return
        val w = width.toFloat()
        val h = height.toFloat()
        val iw = image.width.toFloat()
        val ih = image.height.toFloat()
        val target = when (fit) {
            ImageFit.FILL -> RectF(0f, 0f, w, h)
            ImageFit.CONTAIN, ImageFit.COVER -> {
                val scale = if (fit == ImageFit.CONTAIN) min(w / iw, h / ih) else max(w / iw, h / ih)
                val sw = iw * scale
                val sh = ih * scale
                RectF((w - sw) / 2, (h - sh) / 2, (w + sw) / 2, (h + sh) / 2)
            }
            ImageFit.NONE -> RectF((w - iw) / 2, (h - ih) / 2, (w + iw) / 2, (h + ih) / 2)
        }
        canvas.save()
        canvas.clipRect(0f, 0f, w, h)
        canvas.drawBitmap(image, null, target, fill.apply { style = Paint.Style.FILL; color = -1 })
        canvas.restore()
    }

    companion object {
        private val executor = Executors.newFixedThreadPool(4)
        private val main = Handler(Looper.getMainLooper())
        private val cache = object : LruCache<String, Bitmap>(32 * 1024 * 1024) {
            override fun sizeOf(key: String, value: Bitmap): Int = value.byteCount
        }
        /** The callers waiting on each image being loaded; the main thread's. */
        private val loading = HashMap<String, MutableList<(Bitmap?) -> Unit>>()

        /**
         * Loads an image [source] off the main thread, caching decoded bitmaps:
         * from the web, or else one the app ships, from [session] at [width] by
         * [height] pixels.
         */
        fun loadImage(session: HyperChadSession, source: String, width: Int, height: Int, into: (Bitmap?) -> Unit) {
            if (source.startsWith("http://") || source.startsWith("https://")) {
                return loadWebImage(source, into)
            }
            load("$source@${width}x$height", into) {
                session.appImage(source, width, height)?.let { BitmapFactory.decodeByteArray(it, 0, it.size) }
            }
        }

        /** Loads a web image off the main thread, caching decoded bitmaps. */
        fun loadWebImage(source: String, into: (Bitmap?) -> Unit) = load(source, into) {
            val connection = URL(source).openConnection() as HttpURLConnection
            connection.connectTimeout = 10_000
            connection.readTimeout = 20_000
            connection.inputStream.use { BitmapFactory.decodeStream(it) }
        }

        /**
         * The bitmap cached under [key], or else [decode]'s off the main thread.
         * Callers asking for a key already loading wait for that load: a page
         * showing one image many times (an avatar in every row) fetches it once.
         * Call on the main thread.
         */
        private fun load(key: String, into: (Bitmap?) -> Unit, decode: () -> Bitmap?) {
            cache.get(key)?.let { return into(it) }
            loading[key]?.let { it.add(into); return }
            loading[key] = mutableListOf(into)
            executor.execute {
                val bitmap = runCatching(decode).getOrNull()
                main.post {
                    bitmap?.let { cache.put(key, it) }
                    loading.remove(key)?.forEach { it(bitmap) }
                }
            }
        }
    }
}
