package dev.supermessage.kit

import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import uniffi.supermessage_core.MediaFile

/** What the timeline opens a received file through. */
class ReceivedFileTest {
    private class Core(private val answer: (String, String) -> MediaFile?) : StubCore() {
        override fun mediaFile(eventId: String, cacheDir: String): MediaFile? = answer(eventId, cacheDir)
    }

    private fun session(core: StubCore, scope: kotlinx.coroutines.CoroutineScope) =
        Session(CoreClient(core = core, dispatcher = Dispatchers.Unconfined), scope)

    @Test
    fun `the file is asked for in the folder given`() = runTest {
        val folder = File("/tmp/received")
        val core = Core { _, dir -> MediaFile(path = "$dir/abc/report.pdf", filename = "report.pdf", mimetype = "application/pdf", size = 4uL) }
        val file = session(core, this).receivedFile("\$e:x", folder)
        assertEquals("/tmp/received/abc/report.pdf", file?.path)
    }

    @Test
    fun `a file that cannot be fetched opens nothing`() = runTest {
        val core = Core { _, _ -> throw IllegalStateException("offline") }
        assertNull(session(core, this).receivedFile("\$e:x", File("/tmp/received")))
    }
}
