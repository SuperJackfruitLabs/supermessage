package dev.supermessage

import org.junit.Assert.assertEquals
import org.junit.Test

/** The type a received file is handed to another app as. */
class ReceivedFilesTest {
    private val byExtension: (String) -> String? = { ext ->
        mapOf("pdf" to "application/pdf", "png" to "image/png", "apk" to APK)[ext]
    }

    @Test
    fun `the sender's type is used when it is a plain type`() {
        assertEquals("application/pdf", viewerType("application/pdf", "report", byExtension))
        assertEquals("image/png", viewerType(" Image/PNG ", "x", byExtension))
    }

    @Test
    fun `without a usable type the extension decides`() {
        assertEquals("application/pdf", viewerType(null, "report.pdf", byExtension))
        assertEquals("image/png", viewerType("not a type", "shot.png", byExtension))
        assertEquals("image/png", viewerType("text/plain; charset=utf-8", "shot.png", byExtension))
    }

    @Test
    fun `an unknown file is plain bytes`() {
        assertEquals(OCTET_STREAM, viewerType(null, "notes", byExtension))
    }

    /** A sender must not be able to aim a tap at the package installer. */
    @Test
    fun `a package is never handed on as one`() {
        assertEquals(OCTET_STREAM, viewerType(APK, "app.bin", byExtension))
        assertEquals(OCTET_STREAM, viewerType(null, "app.apk", byExtension))
        assertEquals(OCTET_STREAM, viewerType("application/pdf", "app.APK", byExtension))
    }

    private companion object {
        const val APK = "application/vnd.android.package-archive"
        const val OCTET_STREAM = "application/octet-stream"
    }
}
