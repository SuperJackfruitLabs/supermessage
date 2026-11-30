package dev.supermessage

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import uniffi.supermessage_core.ItemView
import uniffi.supermessage_core.MediaFileLabel
import uniffi.supermessage_core.RichBlock
import uniffi.supermessage_core.RichInline
import uniffi.supermessage_core.TimelineItemDto
import uniffi.supermessage_core.TimelineRow as TimelineRowDto

/**
 * A received picture or file opens on a tap ([openReceivedFile]); its long
 * press is still the message menu, and nothing else opens on a tap.
 */
class OpenMediaTest {
    @get:Rule val compose = createComposeRule()

    private fun row(view: ItemView, eventId: String? = "1"): TimelineRowDto {
        val item = TimelineItemDto(
            id = "1", eventId = eventId, kind = "message", msgtype = "m.file", detail = null,
            sender = "@agent_quill:x", senderDisplayName = null, senderAvatar = null, body = "report.pdf",
            formattedBody = null, media = null, customPayload = null, timestampMs = 1_000uL,
            isOwn = false, sendState = null, replyTo = null, edited = false,
            reactions = emptyList(), readBy = emptyList(), editable = false, membershipSubject = null,
        )
        return TimelineRowDto(
            item = item, view = view,
            senderName = "Quill", senderShort = "Quill", senderInitial = "Q", membershipVerb = null,
            replyQuote = null, canReplyOrReact = eventId != null, replyPreview = null,
        )
    }

    private val file = ItemView.MediaFile(label = MediaFileLabel.FILE, filename = "report.pdf", size = 4uL, mimetype = "application/pdf")
    private val image = ItemView.Image(alt = "a chart", width = 100uL, height = 50uL, caption = null)
    private val text = ItemView.Bubble(
        muted = false, blocks = listOf(RichBlock.Paragraph(inlines = listOf(RichInline.Text("hi")))), voice = null,
    )

    private fun show(target: TimelineRowDto, opened: MutableList<String?>) {
        compose.setContent {
            Timeline(
                rows = listOf(target), revision = 0uL, isPaginating = false, canPaginate = false,
                onPaginate = {}, onMarkRead = {},
                onOpenMedia = { opened += it.item.eventId },
            )
        }
    }

    @Test
    fun aTapOnAFileOpensIt() {
        val opened = mutableListOf<String?>()
        show(row(file), opened)
        compose.onNodeWithTag("row-1").performClick()
        compose.runOnIdle { assertEquals(listOf<String?>("1"), opened) }
    }

    @Test
    fun aTapOnAPictureOpensIt() {
        val opened = mutableListOf<String?>()
        show(row(image), opened)
        compose.onNodeWithTag("row-1").performClick()
        compose.runOnIdle { assertEquals(listOf<String?>("1"), opened) }
    }

    @Test
    fun aLongPressOnAFileIsStillTheMenu() {
        val opened = mutableListOf<String?>()
        show(row(file), opened)
        compose.onNodeWithTag("row-1").performTouchInput { longClick() }
        compose.onNodeWithTag("message-menu").assertIsDisplayed()
        compose.runOnIdle { assertEquals(emptyList<String?>(), opened) }
    }

    @Test
    fun aTapOnTextOpensNothing() {
        val opened = mutableListOf<String?>()
        show(row(text), opened)
        compose.onNodeWithTag("row-1").performClick()
        compose.runOnIdle { assertEquals(emptyList<String?>(), opened) }
    }

    /** A file still on its way has no event to fetch against. */
    @Test
    fun aFileNotYetSentOpensNothing() {
        val opened = mutableListOf<String?>()
        show(row(file, eventId = null), opened)
        compose.onNodeWithTag("row-1").performClick()
        compose.runOnIdle { assertEquals(emptyList<String?>(), opened) }
    }
}
