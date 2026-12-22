package com.hyperchad.compose

import android.graphics.Bitmap
import android.os.Build
import android.util.Log
import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.AnimationState
import androidx.compose.animation.core.animateDecay
import androidx.compose.animation.splineBasedDecay
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Color as ComposeColor
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.addOutline
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import com.hyperchad.android.BoxPainter
import com.hyperchad.android.CanvasOp
import com.hyperchad.android.Content
import com.hyperchad.android.Control
import com.hyperchad.android.HyperChadSession
import com.hyperchad.android.HyperChadText
import com.hyperchad.android.ImageFit
import com.hyperchad.android.Input
import com.hyperchad.android.NodeData
import com.hyperchad.android.NodeView
import com.hyperchad.android.PointerPhase
import com.hyperchad.android.Scene
import com.hyperchad.android.SceneException
import com.hyperchad.android.SceneNode
import com.hyperchad.android.Style
import com.hyperchad.android.Text
import com.hyperchad.android.TextFieldKind
import com.hyperchad.android.TextWrap
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch

private const val TAG = "HyperChad"

/**
 * A HyperChad app shown with Jetpack Compose: the Compose toolkit.
 *
 * The app's native library must be loaded. The composable starts [session]
 * when it enters the composition and stops it when it leaves, holds the app's
 * scene as state (a [Scene] the session's frames update) and composes one box
 * per node, drawing text with the same layout Rust measured with. Back goes
 * back a page while there is one.
 */
@Composable
fun HyperChad(
    session: HyperChadSession,
    modifier: Modifier = Modifier,
    onTitle: (String?) -> Unit = {},
) {
    var scene by remember(session) { mutableStateOf(Scene()) }
    var canGoBack by remember(session) { mutableStateOf(session.canGoBack) }
    var size by remember(session) { mutableStateOf<IntSize?>(null) }
    val density = LocalDensity.current.density
    val resize = { it: IntSize ->
        session.send(Input.Resize(it.width / density, it.height / density, density))
    }
    DisposableEffect(session) {
        session.onFrame = { frame ->
            val current = scene
            scene = try {
                current.apply(frame)
            } catch (error: SceneException) {
                Log.w(TAG, "${error.message}: resetting")
                session.send(Input.ResetRequested)
                current
            }
        }
        val previous = session.onCanGoBackChanged
        session.onCanGoBackChanged = { previous?.invoke(it); canGoBack = it }
        session.start()
        size?.let(resize)
        onDispose {
            session.onFrame = null
            session.onCanGoBackChanged = previous
            session.stop()
        }
    }
    val title = scene.title
    LaunchedEffect(title) { onTitle(title) }
    BackHandler(enabled = canGoBack) { session.back() }
    val view = LocalView.current
    val background = scene.background
    SideEffect {
        // Keep the system bars' icons readable on the window's color.
        if (Build.VERSION.SDK_INT >= 30) {
            val bars = android.view.WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
                android.view.WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            view.windowInsetsController?.setSystemBarsAppearance(
                if (HyperChadSession.isLight(background)) bars else 0,
                bars,
            )
        }
    }
    Box(modifier.fillMaxSize().background(background.toCompose())) {
        Box(
            Modifier
                .fillMaxSize()
                .windowInsetsPadding(WindowInsets.safeDrawing)
                .onSizeChanged {
                    size = it
                    resize(it)
                }
                .pointerInput(session) { observeTouches(session) },
        ) {
            for (root in scene.roots) {
                key(root) { Node(scene, root, session) }
            }
        }
    }
}

private fun com.hyperchad.android.Color?.toCompose(): ComposeColor =
    this?.let { ComposeColor(it.argb) } ?: ComposeColor.Transparent

/**
 * Reports every touch to the session, before the nodes see it. A press that
 * moves past the touch slop is a scroll or a swipe: it is cancelled, so it
 * never clicks.
 */
private suspend fun PointerInputScope.observeTouches(session: HyperChadSession) {
    var gesture = 0L
    var start: Offset? = null
    var cancelled = false
    awaitPointerEventScope {
        while (true) {
            val event = awaitPointerEvent(PointerEventPass.Initial)
            val change = event.changes.firstOrNull() ?: continue
            val phase = when {
                !change.previousPressed && change.pressed -> {
                    gesture += 1
                    start = change.position
                    cancelled = false
                    PointerPhase.DOWN
                }
                change.previousPressed && !change.pressed -> PointerPhase.UP
                change.pressed -> PointerPhase.MOVE
                else -> null
            } ?: continue
            if (cancelled) continue
            val origin = start
            val finalPhase = if (phase == PointerPhase.MOVE && origin != null &&
                hypot(change.position.x - origin.x, change.position.y - origin.y) > viewConfiguration.touchSlop
            ) {
                cancelled = true
                PointerPhase.CANCEL
            } else {
                phase
            }
            session.send(
                Input.Pointer(
                    gesture,
                    finalPhase,
                    change.position.x / density,
                    change.position.y / density,
                    touch = change.type == androidx.compose.ui.input.pointer.PointerType.Touch,
                ),
            )
        }
    }
}

/** Whether a tap activates the node: interactive boxes, buttons and links, not form fields. */
private fun activatable(data: NodeData): Boolean = when (val content = data.content) {
    is Content.ControlContent -> content.control is Control.Button || content.control is Control.Link
    else -> data.interactive
}

private fun shape(radii: FloatArray) = RoundedCornerShape(
    topStart = radii[0].dp,
    topEnd = radii[1].dp,
    bottomEnd = radii[2].dp,
    bottomStart = radii[3].dp,
)

@Composable
private fun Node(scene: Scene, id: Long, session: HyperChadSession) {
    val node = scene.nodes[id] ?: return
    val data = node.data
    val style = data.style
    val rect = node.rect
    val rounded = style.radii.any { it > 0f }
    var modifier = Modifier
        .offset(rect.x.dp, rect.y.dp)
        .size(rect.width.dp, rect.height.dp)
    if (!style.visible || style.opacity < 1f) modifier = modifier.alpha(if (style.visible) style.opacity else 0f)
    if (style.clip) modifier = modifier.clip(if (rounded) shape(style.radii) else androidx.compose.ui.graphics.RectangleShape)
    // An image takes the box's rounded shape, under its borders.
    val image = data.content is Content.Image
    modifier = modifier.drawWithContent {
        if (image) {
            drawIntoCanvas { BoxPainter.draw(it.nativeCanvas, style, size.width, size.height, density) { drawContent() } }
        } else {
            drawBox(style)
            drawContent()
        }
    }
    if (style.visible && activatable(data)) {
        modifier = modifier.clickable(
            interactionSource = remember { MutableInteractionSource() },
            indication = null,
        ) { session.send(Input.Activated(id)) }
    }
    Box(modifier) {
        when (val content = data.content) {
            is Content.TextRun -> TextNode(content.text, rect.width)
            is Content.Image -> ImageNode(session, content.source, content.fit, rect.width, rect.height)
            is Content.ControlContent -> ControlNode(scene, id, content.control, style, session)
            is Content.Canvas -> CanvasNode(content.ops)
            Content.None -> {}
        }
        if (data.scroll != null) {
            ScrollNode(scene, id, node, session)
        } else {
            for (child in node.children) {
                key(child) { Node(scene, child, session) }
            }
        }
    }
}

/** Background and borders, painted as the Views toolkit paints them. */
private fun DrawScope.drawBox(style: Style) {
    drawIntoCanvas { BoxPainter.draw(it.nativeCanvas, style, size.width, size.height, density) }
}

@Composable
private fun TextNode(text: Text, widthDp: Float) {
    val layout = remember(text, widthDp) { HyperChadText.textLayout(text, widthDp) }
    val clip = if (text.wrap != TextWrap.WRAP) Modifier.clipToBounds() else Modifier
    Canvas(Modifier.fillMaxSize().then(clip)) {
        drawIntoCanvas { layout.draw(it.nativeCanvas) }
    }
}

@Composable
private fun CanvasNode(ops: List<CanvasOp>) {
    // Offscreen, so erasing leaves the background behind it.
    Canvas(Modifier.fillMaxSize().clipToBounds().graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)) {
        val d = density
        var width = 1f
        var color = ComposeColor.Black
        fun corners(x1: Float, y1: Float, x2: Float, y2: Float) =
            Offset(minOf(x1, x2) * d, minOf(y1, y2) * d) to Size(kotlin.math.abs(x2 - x1) * d, kotlin.math.abs(y2 - y1) * d)
        for (op in ops) {
            when (op) {
                is CanvasOp.StrokeWidth -> width = op.width
                is CanvasOp.StrokeColor -> color = ComposeColor(op.color.argb)
                is CanvasOp.Line ->
                    drawLine(color, Offset(op.x1 * d, op.y1 * d), Offset(op.x2 * d, op.y2 * d), strokeWidth = width * d)
                is CanvasOp.FillRect -> corners(op.x1, op.y1, op.x2, op.y2).let { (at, size) -> drawRect(color, at, size) }
                is CanvasOp.ClearRect -> corners(op.x1, op.y1, op.x2, op.y2).let { (at, size) ->
                    drawRect(ComposeColor.Transparent, at, size, blendMode = BlendMode.Clear)
                }
            }
        }
    }
}

@Composable
private fun ImageNode(session: HyperChadSession, source: String, fit: ImageFit, widthDp: Float, heightDp: Float) {
    var bitmap by remember(source) { mutableStateOf<Bitmap?>(null) }
    val density = LocalDensity.current.density
    LaunchedEffect(source, widthDp, heightDp) {
        NodeView.loadImage(session, source, (widthDp * density).roundToInt(), (heightDp * density).roundToInt()) {
            bitmap = it
        }
    }
    Canvas(Modifier.fillMaxSize().clipToBounds()) {
        val image = bitmap ?: return@Canvas
        val (w, h) = size.width to size.height
        val (iw, ih) = image.width.toFloat() to image.height.toFloat()
        val (dw, dh) = when (fit) {
            ImageFit.FILL -> w to h
            ImageFit.CONTAIN -> min(w / iw, h / ih).let { iw * it to ih * it }
            ImageFit.COVER -> max(w / iw, h / ih).let { iw * it to ih * it }
            ImageFit.NONE -> iw to ih
        }
        drawImage(
            image.asImageBitmap(),
            dstOffset = IntOffset(((w - dw) / 2).toInt(), ((h - dh) / 2).toInt()),
            dstSize = IntSize(dw.toInt(), dh.toInt()),
        )
    }
}

@Composable
private fun ScrollNode(scene: Scene, id: Long, node: SceneNode, session: HyperChadSession) {
    val scroll = node.data.scroll ?: return
    val xState = rememberScrollState()
    val yState = rememberScrollState()
    val density = LocalDensity.current.density
    // The app scrolled it (say, into view, or kept it where it was when a
    // swap replaced it).
    LaunchedEffect(node.scrollX, node.scrollY) {
        val x = (node.scrollX * density).toInt()
        val y = (node.scrollY * density).toInt()
        if (scroll.x && xState.value != x) xState.scrollTo(x)
        if (scroll.y && yState.value != y) yState.scrollTo(y)
    }
    // The user scrolled it.
    LaunchedEffect(xState, yState) {
        snapshotFlow { xState.value to yState.value }.collect { (x, y) ->
            session.send(Input.ScrollTo(id, x / density, y / density))
        }
    }
    val scrolling = when {
        // Both ways at once, as a browser pans: Compose's scroll modifiers each
        // take a drag along their own axis only.
        scroll.x && scroll.y -> Modifier
            .pan(xState, yState)
            .horizontalScroll(xState, enabled = false)
            .verticalScroll(yState, enabled = false)
        scroll.x -> Modifier.horizontalScroll(xState)
        else -> Modifier.verticalScroll(yState)
    }
    Box(Modifier.fillMaxSize().then(scrolling)) {
        Box(Modifier.size(scroll.contentWidth.dp, scroll.contentHeight.dp)) {
            for (child in node.children) {
                key(child) { Node(scene, child, session) }
            }
        }
    }
}

/** Drags scroll both states at once; a fling carries on along both. */
private fun Modifier.pan(xState: ScrollState, yState: ScrollState) = pointerInput(xState, yState) {
    val decay = splineBasedDecay<Float>(this)
    coroutineScope {
        val tracker = VelocityTracker()
        detectDragGestures(
            onDragStart = { tracker.resetTracking() },
            onDrag = { change, amount ->
                change.consume()
                tracker.addPosition(change.uptimeMillis, change.position)
                xState.dispatchRawDelta(-amount.x)
                yState.dispatchRawDelta(-amount.y)
            },
            onDragEnd = {
                val velocity = tracker.calculateVelocity()
                for ((state, speed) in listOf(xState to -velocity.x, yState to -velocity.y)) {
                    launch {
                        state.scroll {
                            var last = 0f
                            AnimationState(0f, speed).animateDecay(decay) {
                                scrollBy(value - last)
                                last = value
                            }
                        }
                    }
                }
            },
        )
    }
}

/** A control's content sits inside its borders and padding. */
private fun inset(style: Style) = PaddingValues(
    start = (style.borders[3].width + style.padding[3]).dp,
    top = (style.borders[0].width + style.padding[0]).dp,
    end = (style.borders[1].width + style.padding[1]).dp,
    bottom = (style.borders[2].width + style.padding[2]).dp,
)

@Composable
private fun textStyle(text: Text): TextStyle {
    val density = LocalDensity.current
    return TextStyle(
        color = ComposeColor(text.color.argb),
        // Logical points, as Rust measured them, whatever the font scale.
        fontSize = with(density) { text.size.dp.toSp() },
        fontFamily = FontFamily(HyperChadText.typeface(text.families.joinToString(","), text.weight, text.italic)),
    )
}

@Composable
private fun ControlNode(scene: Scene, id: Long, control: Control, style: Style, session: HyperChadSession) {
    when (control) {
        is Control.TextField -> TextFieldNode(scene, id, control, style, session)
        is Control.Checkbox -> {
            var checked by remember(id) { mutableStateOf(control.checked) }
            LaunchedEffect(control.checked) { checked = control.checked }
            Box(Modifier.fillMaxSize().padding(inset(style)), contentAlignment = Alignment.Center) {
                Checkbox(
                    checked = checked,
                    onCheckedChange = {
                        checked = it
                        session.send(Input.Toggled(id, it))
                    },
                    enabled = control.enabled,
                )
            }
        }
        is Control.Select -> {
            var expanded by remember(id) { mutableStateOf(false) }
            val label = control.selected?.let { control.options.getOrNull(it) } ?: ""
            Box(
                Modifier
                    .fillMaxSize()
                    .padding(inset(style))
                    .clickable(enabled = control.enabled) { expanded = true },
                contentAlignment = Alignment.CenterStart,
            ) {
                BasicText("$label ▾", style = textStyle(control.text))
                DropdownMenu(expanded = expanded, onDismissRequest = { expanded = false }) {
                    control.options.forEachIndexed { index, option ->
                        DropdownMenuItem(
                            text = { BasicText(option) },
                            onClick = {
                                expanded = false
                                session.send(Input.Selected(id, index))
                            },
                        )
                    }
                }
            }
        }
        is Control.Button, is Control.Link -> {}
    }
}

@Composable
private fun TextFieldNode(scene: Scene, id: Long, control: Control.TextField, style: Style, session: HyperChadSession) {
    var value by remember(id) { mutableStateOf(TextFieldValue(control.value, TextRange(control.value.length))) }
    // The user's edits stand until the app itself changes the value.
    LaunchedEffect(control.value) {
        if (value.text != control.value) value = TextFieldValue(control.value, TextRange(control.value.length))
    }
    val requester = remember(id) { FocusRequester() }
    var focused by remember(id) { mutableStateOf(false) }
    val focus = scene.focus == id
    LaunchedEffect(focus) { if (focus) requester.requestFocus() }
    val multiline = control.kind == TextFieldKind.MULTILINE
    val keyboard = when (control.kind) {
        TextFieldKind.PASSWORD -> KeyboardType.Password
        TextFieldKind.EMAIL -> KeyboardType.Email
        TextFieldKind.NUMBER -> KeyboardType.Decimal
        TextFieldKind.TEL -> KeyboardType.Phone
        TextFieldKind.URL -> KeyboardType.Uri
        else -> KeyboardType.Text
    }
    val style0 = textStyle(control.text)
    BasicTextField(
        value = value,
        onValueChange = {
            val changed = it.text != value.text
            value = it
            if (changed) session.send(Input.TextChanged(id, it.text))
        },
        modifier = Modifier
            .fillMaxSize()
            .padding(inset(style))
            .focusRequester(requester)
            .onFocusChanged {
                if (it.isFocused && !focused) {
                    session.send(Input.Focused(id))
                } else if (!it.isFocused && focused) {
                    session.send(Input.Focused(null))
                    session.send(Input.TextCommitted(id))
                }
                focused = it.isFocused
            },
        enabled = control.enabled,
        textStyle = style0,
        singleLine = !multiline,
        keyboardOptions = KeyboardOptions(
            keyboardType = keyboard,
            imeAction = if (multiline) ImeAction.Default else ImeAction.Go,
        ),
        // Return submits the field's form, as Enter does in a browser.
        keyboardActions = KeyboardActions(onGo = {
            session.send(Input.TextCommitted(id))
            session.send(Input.Submit(id))
        }),
        visualTransformation = if (control.kind == TextFieldKind.PASSWORD) {
            PasswordVisualTransformation()
        } else {
            VisualTransformation.None
        },
        decorationBox = { field ->
            Box(contentAlignment = if (multiline) Alignment.TopStart else Alignment.CenterStart) {
                if (value.text.isEmpty() && control.placeholder != null) {
                    BasicText(control.placeholder!!, style = style0.copy(color = ComposeColor(0xff9ca3af.toInt())))
                }
                field()
            }
        },
    )
}
