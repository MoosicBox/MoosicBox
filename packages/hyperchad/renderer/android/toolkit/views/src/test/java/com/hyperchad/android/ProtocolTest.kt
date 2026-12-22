package com.hyperchad.android

import java.io.File
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Decodes the frame the Rust codec encodes in
 * `hyperchad_renderer_native_protocol`'s `every_patch_encodes_to_the_shared_fixture`,
 * so the two codecs can never drift apart.
 */
class ProtocolTest {
    private val fixture = File("../../../native/protocol/fixtures/frame-v1.bin")

    @Test
    fun decodesEveryPatchTheRustCodecWrites() {
        val frame = Protocol.decodeFrame(fixture.readBytes())
        assertEquals(7L, frame.base)
        assertEquals(8L, frame.revision)
        assertTrue(frame.reset)
        assertEquals(18, frame.patches.size)

        val root = frame.patches[0] as Patch.Insert
        assertEquals(1L, root.id)
        assertEquals(null, root.parent)
        assertEquals(Rect(1f, -2f, 300.25f, 0f), root.rect)
        val style = root.data.style
        assertEquals(Color(10, 20, 30, 128), style.background)
        assertArrayEquals(floatArrayOf(1f, 2f, 3f, 4f), style.radii, 0f)
        assertArrayEquals(floatArrayOf(5f, 6f, 7f, 8f), style.padding, 0f)
        assertEquals(0.5f, style.opacity)
        assertEquals(Scroll(false, true, 100f, 900f), root.data.scroll)
        assertTrue(root.data.interactive)

        val text = ((frame.patches[1] as Patch.Insert).data.content as Content.TextRun).text
        assertEquals("héllo", text.content)
        assertEquals(listOf("Inter", "sans-serif"), text.families)
        assertEquals(600, text.weight)
        assertEquals(TextAlign.CENTER, text.align)
        assertEquals(TextWrap.ELLIPSIS, text.wrap)
        assertEquals(20f, text.lineHeight)

        val select = (frame.patches[7] as Patch.Insert).data.content as Content.ControlContent
        assertEquals(Control.Select(listOf("a", "b"), 1, true, (select.control as Control.Select).text), select.control)

        assertEquals(Patch.Remove(-1L), frame.patches[8])
        assertEquals(Patch.SetTitle("Words"), frame.patches[14])
        assertEquals(Patch.Focus(6L), frame.patches[15])

        val canvas = (frame.patches[16] as Patch.Insert).data.content as Content.Canvas
        assertEquals(
            listOf(
                CanvasOp.StrokeWidth(2.5f),
                CanvasOp.StrokeColor(Color(1, 2, 3, 4)),
                CanvasOp.Line(0f, 1f, 2f, 3.5f),
                CanvasOp.FillRect(4f, 5f, 6f, 7f),
                CanvasOp.ClearRect(8f, 9f, 10f, 11f),
            ),
            canvas.ops,
        )
        assertEquals(Content.Canvas(emptyList()), (frame.patches[17] as Patch.Insert).data.content)
    }

    @Test
    fun inputsEncodeAsTheRustCodecDecodes() {
        // Resize(411, 914, 2.625): tag 0 then three little-endian floats.
        val bytes = Protocol.encodeInput(Input.Resize(411f, 914f, 2.625f))
        assertEquals(listOf('H', 'C', 'N', 'P').map { it.code.toByte() }, bytes.take(4))
        assertEquals(1, bytes[4].toInt())
        assertEquals(2, bytes[6].toInt())
        assertEquals(0, bytes[7].toInt())
        assertEquals(8 + 12, bytes.size)
    }
}
