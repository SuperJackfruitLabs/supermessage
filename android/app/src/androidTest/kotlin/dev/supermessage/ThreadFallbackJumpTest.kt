package dev.supermessage

import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import uniffi.supermessage_core.ItemView
import uniffi.supermessage_core.ReplyQuoteView
import uniffi.supermessage_core.ReplyToDto
import uniffi.supermessage_core.RichBlock
import uniffi.supermessage_core.RichInline
import uniffi.supermessage_core.TimelineItemDto
import uniffi.supermessage_core.TimelineRow as TimelineRowDto

/**
 * A reply in a thread whose quote is only its thread's fallback keeps its
 * relation (`replyTo`) but draws no quote, so TalkBack must not be offered a
 * jump to a quote nobody can see. A drawn quote keeps it.
 */
class ThreadFallbackJumpTest {
    @get:Rule val compose = createComposeRule()

    private fun row(id: String, replyTo: String?, quote: ReplyQuoteView?): TimelineRowDto {
        val item = TimelineItemDto(
            id = id, eventId = id, kind = "message", msgtype = "m.text", detail = null,
            sender = "@a:x", senderDisplayName = null, senderAvatar = null, body = "hi",
            formattedBody = null, media = null, customPayload = null, timestampMs = 1_000uL,
            isOwn = false, sendState = null,
            replyTo = replyTo?.let { ReplyToDto(eventId = it, available = true, sender = "@a:x", senderDisplayName = null, excerpt = "parent", label = null) },
            edited = false, reactions = emptyList(), readBy = emptyList(), editable = false, membershipSubject = null,
            threadRoot = "root",
        )
        return TimelineRowDto(
            item = item,
            view = ItemView.Bubble(muted = false, blocks = listOf(RichBlock.Paragraph(inlines = listOf(RichInline.Text("hi")))), voice = null),
            senderName = "A", senderShort = "A", senderInitial = "A", membershipVerb = null,
            replyQuote = quote, canReplyOrReact = true, replyPreview = null, threadNote = "In a thread",
        )
    }

    private fun actionLabels(tag: String): List<String> =
        compose.onNodeWithTag(tag).fetchSemanticsNode().config.getOrNull(SemanticsActions.CustomActions)
            .orEmpty().map { it.label }

    @Test
    fun aFallbackQuoteOffersNoJump() {
        val parent = row("p", replyTo = null, quote = null)
        val fallback = row("f", replyTo = "p", quote = null)
        compose.setContent {
            Timeline(rows = listOf(fallback, parent), revision = 0uL, isPaginating = false, canPaginate = false, onPaginate = {}, onMarkRead = {})
        }
        assertEquals(false, actionLabels("row-f").contains("Show original message"))
    }

    @Test
    fun aDrawnQuoteOffersTheJump() {
        val parent = row("p", replyTo = null, quote = null)
        val reply = row("r", replyTo = "p", quote = ReplyQuoteView.Available(sender = "A", senderId = "@a:x", excerpt = "parent", label = null))
        compose.setContent {
            Timeline(rows = listOf(reply, parent), revision = 0uL, isPaginating = false, canPaginate = false, onPaginate = {}, onMarkRead = {})
        }
        assertEquals(true, actionLabels("row-r").contains("Show original message"))
    }
}
