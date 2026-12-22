package com.hyperchad.android

/** A node as a toolkit holds it: where it is, what it shows, its children. */
data class SceneNode(
    val parent: Long?,
    val children: List<Long>,
    val rect: Rect,
    val data: NodeData,
    /** The content offset the app last scrolled it to. */
    val scrollX: Float = 0f,
    val scrollY: Float = 0f,
)

class SceneException(message: String) : RuntimeException(message)

/**
 * The tree a toolkit shows, kept up to date by frames: the Kotlin twin of the
 * Rust reference `hyperchad_renderer_native_protocol::scene::Scene`. A
 * declarative toolkit (Compose) renders from it; the parity corpus checks that
 * it reaches the same [dump] as the reference for the same frames.
 *
 * Immutable: [apply] returns the next scene, so a toolkit can hold it in state.
 */
class Scene private constructor(
    val revision: Long,
    val roots: List<Long>,
    val nodes: Map<Long, SceneNode>,
    val background: Color?,
    val title: String?,
    val focus: Long?,
) {
    constructor() : this(0, emptyList(), emptyMap(), null, null, null)

    /** The scene after [frame], all of it or none of it. */
    fun apply(frame: Frame): Scene {
        if (!frame.reset && frame.base != revision) {
            throw SceneException("frame starts at revision ${frame.base}, scene is at $revision")
        }
        val next = Builder(if (frame.reset) Scene() else this)
        for (patch in frame.patches) next.patch(patch)
        return next.build(frame.revision)
    }

    private class Builder(scene: Scene) {
        val roots = scene.roots.toMutableList()
        val nodes = HashMap<Long, SceneNode>(scene.nodes)
        val children = HashMap<Long, MutableList<Long>>().apply {
            for ((id, node) in scene.nodes) put(id, node.children.toMutableList())
        }
        var background = scene.background
        var title = scene.title
        var focus = scene.focus

        fun siblings(parent: Long?): MutableList<Long> =
            if (parent == null) roots else children[parent] ?: throw SceneException("unknown node $parent")

        fun node(id: Long): SceneNode = nodes[id] ?: throw SceneException("unknown node $id")

        fun place(id: Long, parent: Long?, index: Int) {
            val siblings = siblings(parent)
            if (index < 0 || index > siblings.size) throw SceneException("node $id placed past the end at $index")
            siblings.add(index, id)
        }

        fun detach(id: Long) {
            siblings(node(id).parent).remove(id)
        }

        fun removeSubtree(id: Long) {
            nodes.remove(id) ?: return
            if (focus == id) focus = null
            children.remove(id)?.forEach { removeSubtree(it) }
        }

        fun patch(patch: Patch) {
            when (patch) {
                is Patch.Insert -> {
                    if (nodes.containsKey(patch.id)) throw SceneException("node ${patch.id} already exists")
                    place(patch.id, patch.parent, patch.index)
                    nodes[patch.id] = SceneNode(patch.parent, emptyList(), patch.rect, patch.data)
                    children[patch.id] = mutableListOf()
                }
                is Patch.Remove -> {
                    detach(patch.id)
                    removeSubtree(patch.id)
                }
                is Patch.Move -> {
                    node(patch.id)
                    var ancestor = patch.parent
                    while (ancestor != null) {
                        if (ancestor == patch.id) throw SceneException("node ${patch.id} moved into its own subtree")
                        ancestor = node(ancestor).parent
                    }
                    detach(patch.id)
                    place(patch.id, patch.parent, patch.index)
                    nodes[patch.id] = node(patch.id).copy(parent = patch.parent)
                }
                is Patch.Update -> nodes[patch.id] = node(patch.id).copy(data = patch.data)
                is Patch.SetRect -> nodes[patch.id] = node(patch.id).copy(rect = patch.rect)
                is Patch.SetScroll -> nodes[patch.id] = node(patch.id).copy(scrollX = patch.x, scrollY = patch.y)
                is Patch.SetBackground -> background = patch.color
                is Patch.SetTitle -> title = patch.title
                is Patch.Focus -> {
                    patch.id?.let { node(it) }
                    focus = patch.id
                }
            }
        }

        fun build(revision: Long): Scene = Scene(
            revision,
            roots.toList(),
            nodes.mapValues { (id, node) -> node.copy(children = children[id]?.toList() ?: emptyList()) },
            background,
            title,
            focus,
        )
    }

    /** The canonical text form the Rust reference scene's `dump` writes, line for line. */
    fun dump(): String = buildString {
        append("revision $revision\n")
        append("background ${background?.let(::hex) ?: "-"}\n")
        append("title ${title?.let(::quote) ?: "-"}\n")
        append("focus ${focus ?: "-"}\n")
        for (root in roots) dumpNode(root, 0)
    }

    private fun StringBuilder.dumpNode(id: Long, depth: Int) {
        val node = nodes[id] ?: return
        val style = node.data.style
        val rect = node.rect
        append(" ".repeat(depth * 2))
        append("node ${java.lang.Long.toUnsignedString(id)} rect ${bits(rect.x)} ${bits(rect.y)} ${bits(rect.width)} ${bits(rect.height)}")
        append(" scroll ${bits(node.scrollX)} ${bits(node.scrollY)}")
        style.background?.let { append(" bg ${hex(it)}") }
        if (kotlin.math.abs(style.opacity - 1f) > Math.ulp(1f)) append(" opacity ${bits(style.opacity)}")
        if (!style.visible) append(" hidden")
        if (style.clip) append(" clip")
        if (node.data.interactive) append(" interactive")
        node.data.scroll?.let { scroll ->
            val axes = when {
                scroll.x && scroll.y -> "xy"
                scroll.x -> "x"
                scroll.y -> "y"
                else -> "-"
            }
            append(" scrolls $axes ${bits(scroll.contentWidth)} ${bits(scroll.contentHeight)}")
        }
        append(" ${content(node.data.content)}\n")
        for (child in node.children) dumpNode(child, depth + 1)
    }

    companion object {
        private fun bits(value: Float): String = "%08x".format(java.lang.Float.floatToRawIntBits(value))

        private fun hex(color: Color): String = "%02x%02x%02x%02x".format(color.r, color.g, color.b, color.a)

        private fun quote(text: String): String = buildString {
            append('"')
            for (character in text) {
                when (character) {
                    '\\' -> append("\\\\")
                    '"' -> append("\\\"")
                    '\n' -> append("\\n")
                    else -> append(character)
                }
            }
            append('"')
        }

        private fun content(content: Content): String = when (content) {
            Content.None -> "none"
            is Content.TextRun -> content.text.let {
                "text ${quote(it.content)} ${bits(it.size)} ${it.weight} ${hex(it.color)}"
            }
            is Content.Image -> "image ${quote(content.source)}"
            is Content.Canvas -> "canvas ${content.ops.size}"
            is Content.ControlContent -> when (val control = content.control) {
                is Control.Button -> "button ${control.enabled}"
                is Control.Link -> "link ${quote(control.href)}"
                is Control.TextField -> "field ${control.kind.ordinal} ${quote(control.value)}"
                is Control.Checkbox -> "checkbox ${control.checked}"
                is Control.Select -> (listOf("select ${control.selected ?: "-"}") + control.options.map(::quote))
                    .joinToString(" ")
            }
        }

        /** The frames of a parity corpus file: each a little-endian `u32` length and its bytes. */
        fun decodeFrames(bytes: ByteArray): List<Frame> {
            val frames = ArrayList<Frame>()
            var at = 0
            while (at < bytes.size) {
                if (at + 4 > bytes.size) throw ProtocolException("corpus ended early")
                val len = (bytes[at].toInt() and 0xff) or ((bytes[at + 1].toInt() and 0xff) shl 8) or
                    ((bytes[at + 2].toInt() and 0xff) shl 16) or ((bytes[at + 3].toInt() and 0xff) shl 24)
                at += 4
                if (at + len > bytes.size) throw ProtocolException("corpus ended early")
                frames.add(Protocol.decodeFrame(bytes.copyOfRange(at, at + len)))
                at += len
            }
            return frames
        }
    }
}
