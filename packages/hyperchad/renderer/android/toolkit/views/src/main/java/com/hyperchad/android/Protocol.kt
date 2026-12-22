package com.hyperchad.android

import java.io.ByteArrayOutputStream

/**
 * The HyperChad native protocol, mirroring the Rust crate
 * `hyperchad_renderer_native_protocol` field for field. See that crate's `codec`
 * module for the encoding; version 1 is the only one spoken here.
 */
object Protocol {
    const val VERSION = 1
    private const val KIND_FRAME = 1
    private const val KIND_INPUT = 2

    fun decodeFrame(bytes: ByteArray): Frame = Reader(bytes).run {
        header(KIND_FRAME)
        val frame = Frame(
            base = varint(),
            revision = varint(),
            reset = bool(),
            patches = List(len()) { patch() },
        )
        finish()
        frame
    }

    fun encodeInput(input: Input): ByteArray = Writer().run {
        header(KIND_INPUT)
        input(input)
        bytes()
    }
}

class ProtocolException(message: String) : RuntimeException(message)

data class Rect(val x: Float, val y: Float, val width: Float, val height: Float)

/** Straight-alpha RGBA, as Android's ARGB int. */
data class Color(val r: Int, val g: Int, val b: Int, val a: Int) {
    val argb: Int get() = (a shl 24) or (r shl 16) or (g shl 8) or b
}

data class BorderSide(val width: Float, val color: Color)

data class Style(
    val background: Color?,
    /** Top, right, bottom, left. */
    val borders: List<BorderSide>,
    /** Top-left, top-right, bottom-right, bottom-left. */
    val radii: FloatArray,
    /** Top, right, bottom, left. */
    val padding: FloatArray,
    val opacity: Float,
    val visible: Boolean,
    val clip: Boolean,
) {
    override fun equals(other: Any?): Boolean = other is Style && background == other.background &&
        borders == other.borders && radii.contentEquals(other.radii) &&
        padding.contentEquals(other.padding) && opacity == other.opacity &&
        visible == other.visible && clip == other.clip

    override fun hashCode(): Int = background.hashCode() * 31 + radii.contentHashCode()
}

data class Scroll(val x: Boolean, val y: Boolean, val contentWidth: Float, val contentHeight: Float)

enum class TextAlign { START, CENTER, END, JUSTIFY }
enum class TextWrap { WRAP, NO_WRAP, ELLIPSIS }

data class Text(
    val content: String,
    val families: List<String>,
    val size: Float,
    val weight: Int,
    val italic: Boolean,
    val color: Color,
    val lineHeight: Float?,
    val align: TextAlign,
    val wrap: TextWrap,
    val underline: Boolean,
    val strikethrough: Boolean,
)

enum class ImageFit { FILL, CONTAIN, COVER, NONE }

enum class TextFieldKind { TEXT, PASSWORD, EMAIL, NUMBER, TEL, URL, SEARCH, MULTILINE }

sealed class Control {
    data class Button(val enabled: Boolean) : Control()
    data class Link(val href: String) : Control()
    data class TextField(
        val kind: TextFieldKind,
        val value: String,
        val placeholder: String?,
        val enabled: Boolean,
        val text: Text,
    ) : Control()
    data class Checkbox(val checked: Boolean, val enabled: Boolean) : Control()
    data class Select(val options: List<String>, val selected: Int?, val enabled: Boolean, val text: Text) : Control()
}

/**
 * One step of drawing on a canvas, in the canvas's own points from its
 * top-left corner; a canvas's steps are replayed in order onto a transparent
 * layer over its background.
 */
sealed class CanvasOp {
    /** Lines from now on are this wide. */
    data class StrokeWidth(val width: Float) : CanvasOp()
    /** Lines and filled rectangles from now on are this color. */
    data class StrokeColor(val color: Color) : CanvasOp()
    data class Line(val x1: Float, val y1: Float, val x2: Float, val y2: Float) : CanvasOp()
    data class FillRect(val x1: Float, val y1: Float, val x2: Float, val y2: Float) : CanvasOp()
    /** Erases to transparent. */
    data class ClearRect(val x1: Float, val y1: Float, val x2: Float, val y2: Float) : CanvasOp()
}

sealed class Content {
    data object None : Content()
    data class TextRun(val text: Text) : Content()
    data class Image(val source: String, val fit: ImageFit, val alt: String?) : Content()
    data class ControlContent(val control: Control) : Content()
    data class Canvas(val ops: List<CanvasOp>) : Content()
}

data class NodeData(val style: Style, val content: Content, val scroll: Scroll?, val interactive: Boolean)

sealed class Patch {
    data class Insert(val id: Long, val parent: Long?, val index: Int, val rect: Rect, val data: NodeData) : Patch()
    data class Remove(val id: Long) : Patch()
    data class Move(val id: Long, val parent: Long?, val index: Int) : Patch()
    data class Update(val id: Long, val data: NodeData) : Patch()
    data class SetRect(val id: Long, val rect: Rect) : Patch()
    data class SetScroll(val id: Long, val x: Float, val y: Float) : Patch()
    data class SetBackground(val color: Color?) : Patch()
    data class SetTitle(val title: String?) : Patch()
    data class Focus(val id: Long?) : Patch()
}

data class Frame(val base: Long, val revision: Long, val reset: Boolean, val patches: List<Patch>)

data class Modifiers(val alt: Boolean = false, val ctrl: Boolean = false, val shift: Boolean = false, val command: Boolean = false)

enum class PointerPhase { DOWN, MOVE, UP, CANCEL }
enum class PointerButton { PRIMARY, SECONDARY, MIDDLE }

sealed class Input {
    data class Resize(val width: Float, val height: Float, val scale: Float) : Input()
    data class Pointer(
        val gesture: Long,
        val phase: PointerPhase,
        val x: Float,
        val y: Float,
        val button: PointerButton = PointerButton.PRIMARY,
        val touch: Boolean = true,
        val modifiers: Modifiers = Modifiers(),
    ) : Input()
    data class ScrollTo(val id: Long, val x: Float, val y: Float) : Input()
    data class Key(val key: String, val code: String?, val pressed: Boolean, val repeat: Boolean, val modifiers: Modifiers) : Input()
    data class TextChanged(val id: Long, val value: String) : Input()
    data class TextCommitted(val id: Long) : Input()
    data class Toggled(val id: Long, val checked: Boolean) : Input()
    data class Selected(val id: Long, val index: Int) : Input()
    data class Activated(val id: Long) : Input()
    data class Focused(val id: Long?) : Input()
    data object Back : Input()
    data class Lifecycle(val resumed: Boolean) : Input()
    data object ResetRequested : Input()
    /** The keyboard's return (Go, Done) key in a text field: submits its form. */
    data class Submit(val id: Long) : Input()
    /** Go to [url], one of the app's pages: the platform handed the app a link to it. */
    data class Open(val url: String) : Input()
}

private class Reader(private val bytes: ByteArray) {
    private var at = 0

    fun header(kind: Int) {
        for (i in 0 until 4) if (u8() != MAGIC_BYTES[i]) throw ProtocolException("not a HyperChad native protocol message")
        val version = u8() or (u8() shl 8)
        if (version != Protocol.VERSION) throw ProtocolException("unsupported protocol version $version")
        val found = u8()
        if (found != kind) throw ProtocolException("unexpected message kind $found")
    }

    fun finish() {
        if (at != bytes.size) throw ProtocolException("message continues after its end")
    }

    fun u8(): Int {
        if (at >= bytes.size) throw ProtocolException("message ended early")
        return bytes[at++].toInt() and 0xff
    }

    fun bool(): Boolean = when (u8()) {
        0 -> false
        1 -> true
        else -> throw ProtocolException("invalid boolean")
    }

    fun varint(): Long {
        var value = 0L
        var shift = 0
        while (shift < 64) {
            val byte = u8()
            value = value or ((byte and 0x7f).toLong() shl shift)
            if (byte and 0x80 == 0) return value
            shift += 7
        }
        throw ProtocolException("invalid varint")
    }

    fun int(): Int = varint().toInt()

    fun len(): Int {
        val len = varint()
        if (len > bytes.size - at) throw ProtocolException("message ended early")
        return len.toInt()
    }

    fun f32(): Float {
        val bits = u8() or (u8() shl 8) or (u8() shl 16) or (u8() shl 24)
        return java.lang.Float.intBitsToFloat(bits)
    }

    fun str(): String {
        val len = len()
        val value = String(bytes, at, len, Charsets.UTF_8)
        at += len
        return value
    }

    fun <T> option(read: () -> T): T? = when (u8()) {
        0 -> null
        1 -> read()
        else -> throw ProtocolException("invalid option")
    }

    fun id(): Long = varint()

    fun rect() = Rect(f32(), f32(), f32(), f32())

    fun color() = Color(u8(), u8(), u8(), u8())

    fun style(): Style {
        val background = option { color() }
        val borders = List(4) { BorderSide(f32(), color()) }
        val radii = FloatArray(4) { f32() }
        val padding = FloatArray(4) { f32() }
        return Style(background, borders, radii, padding, opacity = f32(), visible = bool(), clip = bool())
    }

    fun text(): Text {
        val content = str()
        val families = List(len()) { str() }
        return Text(
            content = content,
            families = families,
            size = f32(),
            weight = int(),
            italic = bool(),
            color = color(),
            lineHeight = option { f32() },
            align = TextAlign.entries.getOrNull(u8()) ?: throw ProtocolException("invalid text align"),
            wrap = TextWrap.entries.getOrNull(u8()) ?: throw ProtocolException("invalid text wrap"),
            underline = bool(),
            strikethrough = bool(),
        )
    }

    fun control(): Control = when (u8()) {
        0 -> Control.Button(bool())
        1 -> Control.Link(str())
        2 -> Control.TextField(
            kind = TextFieldKind.entries.getOrNull(u8()) ?: throw ProtocolException("invalid text field kind"),
            value = str(),
            placeholder = option { str() },
            enabled = bool(),
            text = text(),
        )
        3 -> Control.Checkbox(bool(), bool())
        4 -> Control.Select(
            options = List(len()) { str() },
            selected = option { int() },
            enabled = bool(),
            text = text(),
        )
        else -> throw ProtocolException("invalid control")
    }

    fun canvasOp(): CanvasOp = when (val tag = u8()) {
        0 -> CanvasOp.StrokeWidth(f32())
        1 -> CanvasOp.StrokeColor(color())
        2, 3, 4 -> {
            val x1 = f32()
            val y1 = f32()
            val x2 = f32()
            val y2 = f32()
            when (tag) {
                2 -> CanvasOp.Line(x1, y1, x2, y2)
                3 -> CanvasOp.FillRect(x1, y1, x2, y2)
                else -> CanvasOp.ClearRect(x1, y1, x2, y2)
            }
        }
        else -> throw ProtocolException("invalid canvas op")
    }

    fun data(): NodeData {
        val style = style()
        val content = when (u8()) {
            0 -> Content.None
            1 -> Content.TextRun(text())
            2 -> Content.Image(
                source = str(),
                fit = ImageFit.entries.getOrNull(u8()) ?: throw ProtocolException("invalid image fit"),
                alt = option { str() },
            )
            3 -> Content.ControlContent(control())
            4 -> Content.Canvas(List(len()) { canvasOp() })
            else -> throw ProtocolException("invalid content")
        }
        val scroll = option { Scroll(bool(), bool(), f32(), f32()) }
        return NodeData(style, content, scroll, bool())
    }

    fun patch(): Patch = when (u8()) {
        0 -> Patch.Insert(id(), option { id() }, int(), rect(), data())
        1 -> Patch.Remove(id())
        2 -> Patch.Move(id(), option { id() }, int())
        3 -> Patch.Update(id(), data())
        4 -> Patch.SetRect(id(), rect())
        5 -> Patch.SetScroll(id(), f32(), f32())
        6 -> Patch.SetBackground(option { color() })
        7 -> Patch.SetTitle(option { str() })
        8 -> Patch.Focus(option { id() })
        else -> throw ProtocolException("invalid patch")
    }

    companion object {
        val MAGIC_BYTES = intArrayOf('H'.code, 'C'.code, 'N'.code, 'P'.code)
    }
}

private class Writer {
    private val out = ByteArrayOutputStream(64)

    fun bytes(): ByteArray = out.toByteArray()

    fun header(kind: Int) {
        "HCNP".forEach { u8(it.code) }
        u8(Protocol.VERSION and 0xff)
        u8(Protocol.VERSION shr 8)
        u8(kind)
    }

    fun u8(value: Int) = out.write(value and 0xff)

    fun bool(value: Boolean) = u8(if (value) 1 else 0)

    fun varint(value: Long) {
        var rest = value
        while (true) {
            val byte = (rest and 0x7f).toInt()
            rest = rest ushr 7
            if (rest == 0L) {
                u8(byte)
                return
            }
            u8(byte or 0x80)
        }
    }

    fun f32(value: Float) {
        val bits = java.lang.Float.floatToRawIntBits(value)
        u8(bits)
        u8(bits shr 8)
        u8(bits shr 16)
        u8(bits shr 24)
    }

    fun str(value: String) {
        val bytes = value.toByteArray(Charsets.UTF_8)
        varint(bytes.size.toLong())
        out.write(bytes)
    }

    fun modifiers(m: Modifiers) = u8(
        (if (m.alt) 1 else 0) or (if (m.ctrl) 2 else 0) or (if (m.shift) 4 else 0) or (if (m.command) 8 else 0),
    )

    fun input(input: Input) {
        when (input) {
            is Input.Resize -> { u8(0); f32(input.width); f32(input.height); f32(input.scale) }
            is Input.Pointer -> {
                u8(1)
                varint(input.gesture)
                u8(input.phase.ordinal)
                f32(input.x)
                f32(input.y)
                u8(input.button.ordinal)
                bool(input.touch)
                modifiers(input.modifiers)
            }
            is Input.ScrollTo -> { u8(2); varint(input.id); f32(input.x); f32(input.y) }
            is Input.Key -> {
                u8(3)
                str(input.key)
                if (input.code == null) u8(0) else { u8(1); str(input.code) }
                bool(input.pressed)
                bool(input.repeat)
                modifiers(input.modifiers)
            }
            is Input.TextChanged -> { u8(4); varint(input.id); str(input.value) }
            is Input.TextCommitted -> { u8(5); varint(input.id) }
            is Input.Toggled -> { u8(6); varint(input.id); bool(input.checked) }
            is Input.Selected -> { u8(7); varint(input.id); varint(input.index.toLong()) }
            is Input.Activated -> { u8(8); varint(input.id) }
            is Input.Focused -> { u8(9); if (input.id == null) u8(0) else { u8(1); varint(input.id) } }
            Input.Back -> u8(10)
            is Input.Lifecycle -> { u8(11); u8(if (input.resumed) 0 else 1) }
            Input.ResetRequested -> u8(12)
            is Input.Submit -> { u8(13); varint(input.id) }
            is Input.Open -> { u8(14); str(input.url) }
        }
    }
}
