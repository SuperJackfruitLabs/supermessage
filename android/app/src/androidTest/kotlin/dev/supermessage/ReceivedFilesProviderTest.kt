package dev.supermessage

import androidx.core.content.FileProvider
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

/**
 * The FileProvider hands out the received-files folder and nothing else. A
 * mismatch between `res/xml/received_files.xml`, the manifest's authority and
 * [receivedFilesFolder] would make every tap throw; this is where it shows.
 */
class ReceivedFilesProviderTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test
    fun aReceivedFileHasAContentUri() {
        val file = File(receivedFilesFolder(context), "abc/report.pdf").apply {
            parentFile?.mkdirs()
            writeText("%PDF")
        }
        val uri = FileProvider.getUriForFile(context, receivedFilesAuthority(context), file)
        assertEquals("content", uri.scheme)
        assertEquals("%PDF", context.contentResolver.openInputStream(uri)!!.use { it.readBytes().decodeToString() })
        file.delete()
    }

    @Test
    fun nothingElseInTheCacheIsHandedOut() {
        val other = File(context.cacheDir, "voice/note.ogg").apply {
            parentFile?.mkdirs()
            writeText("x")
        }
        assertThrows(IllegalArgumentException::class.java) {
            FileProvider.getUriForFile(context, receivedFilesAuthority(context), other)
        }
        other.delete()
    }
}
