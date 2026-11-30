package dev.supermessage

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * The type a received file is handed to another app as. The sender chooses
 * both the name and the declared type, so neither may aim the tap at a
 * handler that acts rather than shows: a browser, the installer, the contacts
 * importer, the certificate installer.
 */
class ReceivedFilesTest {
    private val byExtension: (String) -> String? = { ext ->
        mapOf(
            "pdf" to "application/pdf", "png" to "image/png", "mp4" to "video/mp4",
            "txt" to "text/plain", "html" to "text/html", "apk" to APK, "vcf" to "text/x-vcard",
            "svg" to "image/svg+xml",
        )[ext]
    }

    @Test
    fun `a viewable type is used`() {
        assertEquals("application/pdf", viewerType("application/pdf", "report.pdf", byExtension))
        assertEquals("image/png", viewerType(" Image/PNG ", "shot.png", byExtension))
        assertEquals("video/mp4", viewerType(null, "clip.mp4", byExtension))
        assertEquals("text/plain", viewerType("text/plain", "run.log", byExtension))
    }

    @Test
    fun `the name's type wins when the two disagree`() {
        assertEquals("application/pdf", viewerType("image/png", "report.pdf", byExtension))
    }

    /** A row showing `report.pdf` must not open a browser on a page the sender wrote. */
    @Test
    fun `a type that acts rather than shows is plain bytes`() {
        assertEquals(OCTET_STREAM, viewerType("text/html", "report.pdf.html", byExtension))
        assertEquals(OCTET_STREAM, viewerType("text/html", "notes", byExtension))
        assertEquals(OCTET_STREAM, viewerType("text/x-vcard", "card.vcf", byExtension))
        assertEquals(OCTET_STREAM, viewerType("application/x-pkcs12", "cert", byExtension))
    }

    /** An SVG is a picture that can carry script, and a browser opens it. */
    @Test
    fun `an svg is plain bytes`() {
        assertEquals(OCTET_STREAM, viewerType(null, "chart.svg", byExtension))
        assertEquals(OCTET_STREAM, viewerType("image/svg+xml", "chart", byExtension))
    }

    @Test
    fun `a declared viewable type over an unviewable name is plain bytes`() {
        assertEquals(OCTET_STREAM, viewerType("application/pdf", "page.html", byExtension))
    }

    @Test
    fun `an unknown file is plain bytes`() {
        assertEquals(OCTET_STREAM, viewerType(null, "notes", byExtension))
        assertEquals(OCTET_STREAM, viewerType("not a type", "notes", byExtension))
    }

    @Test
    fun `a package is never handed on as one`() {
        assertEquals(OCTET_STREAM, viewerType(APK, "app.bin", byExtension))
        assertEquals(OCTET_STREAM, viewerType(null, "app.apk", byExtension))
        assertEquals(OCTET_STREAM, viewerType("application/pdf", "app.APK", byExtension))
    }

    /** A sign-out while a file downloaded: the file belongs to the account that has gone. */
    @Test
    fun `a sign-out voids a download already under way`() {
        val fence = SignOutFence()
        val before = fence.ticket()
        assertEquals(true, fence.holds(before))
        fence.signedOut()
        assertEquals(false, fence.holds(before))
        assertEquals(true, fence.holds(fence.ticket()))
    }

    private companion object {
        const val APK = "application/vnd.android.package-archive"
        const val OCTET_STREAM = "application/octet-stream"
    }
}
