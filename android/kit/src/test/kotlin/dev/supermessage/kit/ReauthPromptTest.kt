package dev.supermessage.kit

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.supermessage_ffi.ConnectionState
import uniffi.supermessage_ffi.ReauthOutcome

/** iOS's `ReauthPromptTests`, case for case. */
class ReauthPromptTest {
    @Test
    fun `a refused session asks to sign in again, keeping the device when the core says so`() {
        assertEquals(ReauthPrompt(keepsDevice = true), ReauthPrompt.from(ConnectionState("signed_out", "keeps_device")))
        assertEquals(ReauthPrompt(keepsDevice = false), ReauthPrompt.from(ConnectionState("signed_out", "new_device")))
    }

    @Test
    fun `no other connection state asks anything`() {
        for (raw in listOf("live", "connecting", "offline", "error", "syncing")) {
            assertNull(raw, ReauthPrompt.from(ConnectionState(raw, null)))
        }
    }

    @Test
    fun `a new device is told it needs the recovery key and a kept one that nothing changes`() {
        assertTrue(ReauthPrompt(keepsDevice = false).message.contains("recovery key"))
        assertFalse(ReauthPrompt(keepsDevice = true).message.contains("recovery key"))
        assertTrue(ReauthPrompt(keepsDevice = true).message.contains("stay"))
    }

    @Test
    fun `signing in again ends the prompt unless the device turned out to be gone`() {
        assertNull(ReauthPrompt.after(ReauthOutcome.KEPT_DEVICE))
        assertNull(ReauthPrompt.after(ReauthOutcome.NEW_DEVICE))
        val again = ReauthPrompt.after(ReauthOutcome.DEVICE_REMOVED)
        assertNotNull(again)
        assertFalse(again!!.keepsDevice)
        assertNotNull(again.problem)
    }
}
