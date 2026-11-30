package dev.supermessage

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.core.content.FileProvider
import dev.supermessage.kit.Session
import java.io.File

/**
 * Received files: a picture's or a file's whole file, decrypted by the core
 * into the app's cache and handed to another app to open — a gallery zooms a
 * picture, a player plays a video, a reader opens a PDF or a log.
 *
 * The timeline only ever had a 640px thumbnail of a picture and a labelled row
 * for anything else, so a report an agent sent could be seen to exist and
 * nothing more.
 *
 * The folder holds decrypted copies of what may be encrypted messages: it is
 * in `cacheDir`, which the system may clear and never backs up, and it is
 * emptied at sign-out. Shared only through [FileProvider], with a read grant
 * for the one app the reader chose.
 */
internal fun receivedFilesFolder(context: Context): File = File(context.cacheDir, "received-files")

/** The [FileProvider] authority, declared in the manifest beside `res/xml/received_files.xml`. */
internal fun receivedFilesAuthority(context: Context): String = "${context.packageName}.files"

private const val OCTET_STREAM = "application/octet-stream"
private val PLAIN_TYPE = Regex("^[a-z0-9][a-z0-9.+-]*/[a-z0-9][a-z0-9.+-]*$")

/**
 * The types a received file may be handed on as: ones a viewer shows. Not a
 * page a browser would run, a contact card the importer would add, a
 * certificate the installer would trust, or a package.
 */
private fun viewable(type: String): Boolean =
    // An SVG is a picture that can carry script, and a browser opens it.
    (type.startsWith("image/") && type != "image/svg+xml") ||
        type.startsWith("video/") || type.startsWith("audio/") ||
        type == "application/pdf" || type == "text/plain"

/**
 * The type a received file is handed to another app as.
 *
 * The sender chooses both the name and the declared type. The name is what
 * the row shows, so its extension's type comes first; the declared type is
 * used only when the name has none. Either way it must be [viewable], or the
 * file goes as plain bytes, which no handler acts on. A name ending `.apk`
 * is plain bytes whatever is declared.
 */
internal fun viewerType(declared: String?, filename: String, byExtension: (String) -> String?): String {
    val extension = filename.substringAfterLast('.', "").lowercase()
    if (extension == "apk") return OCTET_STREAM
    val named = extension.takeIf { it.isNotEmpty() }?.let(byExtension)?.lowercase()
    val claimed = declared?.trim()?.lowercase()?.takeIf(PLAIN_TYPE::matches)
    val type = named ?: claimed ?: return OCTET_STREAM
    return if (viewable(type)) type else OCTET_STREAM
}

/**
 * Sign-outs, counted, so a file that finishes downloading after one is not
 * opened: it belongs to the account that has gone.
 */
internal class SignOutFence {
    private val count = java.util.concurrent.atomic.AtomicLong()

    fun ticket(): Long = count.get()

    fun holds(ticket: Long): Boolean = count.get() == ticket

    fun signedOut() {
        count.incrementAndGet()
    }
}

/** The app's one fence, marked by the sign-out hook in [SessionViewModel]. */
internal val receivedFilesFence = SignOutFence()

/**
 * Fetch the message's file and offer it to the app that opens its type; when
 * no app does, offer the share sheet instead. A file that cannot be fetched
 * says so rather than doing nothing.
 */
internal suspend fun openReceivedFile(context: Context, session: Session, eventId: String) {
    val ticket = receivedFilesFence.ticket()
    val file = session.receivedFile(eventId, receivedFilesFolder(context))
    if (file != null && !receivedFilesFence.holds(ticket)) {
        File(file.path).delete()
        return
    }
    if (file == null) {
        Toast.makeText(context, "Couldn’t open this file. Try again in a moment.", Toast.LENGTH_SHORT).show()
        return
    }
    val uri = FileProvider.getUriForFile(context, receivedFilesAuthority(context), File(file.path))
    val type = viewerType(file.mimetype, file.filename) { ext ->
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
    }
    val view = Intent(Intent.ACTION_VIEW)
        .setDataAndType(uri, type)
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    try {
        context.startActivity(view)
    } catch (e: ActivityNotFoundException) {
        val send = Intent(Intent.ACTION_SEND)
            .setType(type)
            .putExtra(Intent.EXTRA_STREAM, uri)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        context.startActivity(Intent.createChooser(send, file.filename))
    }
}
