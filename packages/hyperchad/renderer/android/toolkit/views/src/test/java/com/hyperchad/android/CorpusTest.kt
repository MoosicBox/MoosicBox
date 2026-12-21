package com.hyperchad.android

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Replays the parity corpus (`hyperchad_renderer_native_protocol`'s
 * `fixtures/corpus`, which the Rust host records) and checks that this scene
 * model reaches the scene the Rust reference reaches, line for line.
 */
class CorpusTest {
    private val corpus = File("../../../native/protocol/fixtures/corpus")

    private fun replay(name: String) {
        val frames = Scene.decodeFrames(corpus.resolve("$name.frames").readBytes())
        assertTrue(frames.isNotEmpty())
        val scene = frames.fold(Scene()) { scene, frame -> scene.apply(frame) }
        assertEquals(name, corpus.resolve("$name.scene").readText(), scene.dump())
    }

    @Test fun navigation() = replay("navigation")

    @Test fun forms() = replay("forms")

    @Test fun updates() = replay("updates")

    @Test
    fun aFrameForAnotherRevisionIsRefused() {
        val frames = Scene.decodeFrames(corpus.resolve("updates.frames").readBytes())
        val scene = Scene().apply(frames[0])
        assertThrows(SceneException::class.java) { scene.apply(frames[2]) }
    }
}
