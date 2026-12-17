package io.theuth.push

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PushTapTest {
    @Test
    fun ownTapCarriesActionAndMetadata() {
        val extras = mapOf(
            PushTap.EXTRA_MARKER to "true",
            PushTap.EXTRA_ACTION to "theuth.call_me",
            "category" to "theuth.needs_you",
            "session" to "sess-1",
            "turn" to "7",
            "attention" to "ask:sess-1:q1",
            "engine" to "eng-a",
            "enc" to "ciphertext-not-forwarded",
        )
        assertTrue(PushTap.isPushTap { it in extras })
        assertEquals(
            mapOf(
                "action" to "theuth.call_me",
                "category" to "theuth.needs_you",
                "session" to "sess-1",
                "turn" to "7",
                "attention" to "ask:sess-1:q1",
                "engine" to "eng-a",
            ),
            PushTap.payload { extras[it] },
        )
    }

    @Test
    fun systemBuiltLegacyTapDefaultsActionAndDropsBlanks() {
        val extras = mapOf(
            "google.message_id" to "0:123",
            "from" to "1234",
            "category" to "theuth.needs_you",
            "session" to "  ",
            "attention" to "decision:task-1:k",
        )
        assertTrue(PushTap.isPushTap { it in extras })
        assertEquals(
            mapOf(
                "action" to "default",
                "category" to "theuth.needs_you",
                "attention" to "decision:task-1:k",
            ),
            PushTap.payload { extras[it] },
        )
    }

    @Test
    fun launcherIntentIsNotAPushTap() {
        assertFalse(PushTap.isPushTap { false })
    }

    @Test
    fun actionsMirrorIosCategoriesAndNeedASession() {
        assertEquals(listOf("theuth.call_me"), PushTap.actionsFor("theuth.needs_you", "s"))
        assertEquals(listOf("theuth.read_aloud"), PushTap.actionsFor("theuth.response_ready", "s"))
        assertEquals(emptyList<String>(), PushTap.actionsFor("theuth.turn_failed", "s"))
        assertEquals(emptyList<String>(), PushTap.actionsFor("theuth.needs_you", null))
        assertEquals("Call me", PushTap.actionTitle("theuth.call_me"))
        assertEquals("Read aloud", PushTap.actionTitle("theuth.read_aloud"))
    }

    @Test
    fun notificationFieldsFallBackFromCategory() {
        val needs = mapOf("category" to "theuth.needs_you")
        assertEquals("needs_you", PushTap.channelFor(needs))
        assertEquals("theuth", PushTap.titleFor(needs))
        assertEquals("Needs you", PushTap.bodyFor(needs))
        val relay = mapOf("channel" to "turns", "title" to "theuth", "body" to "Response ready", "tag" to "e1")
        assertEquals("turns", PushTap.channelFor(relay))
        assertEquals("Response ready", PushTap.bodyFor(relay))
        assertEquals("e1", PushTap.tagFor(relay))
        assertTrue(PushTap.requestCode("e2", "default") != PushTap.requestCode("e2", "theuth.call_me"))
    }
}
