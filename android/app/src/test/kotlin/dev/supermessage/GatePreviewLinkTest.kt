package dev.supermessage

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.supermessage_core.GatePreviewBlock

/**
 * A preview's link shows where it goes, not only what it calls itself: the
 * label is the sender's words, and a person approves what the card shows.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class GatePreviewLinkTest {
    @get:Rule val compose = createComposeRule()

    @Test
    fun aLinkShowsItsAddressUnderItsLabel() {
        val url = "https://library.example.org/artifacts/a7f3/plan"
        compose.setContent {
            SupermessageTheme {
                GatePreviewBlocks(listOf(GatePreviewBlock.Link(label = "Approved design doc", url = url)))
            }
        }
        compose.onNodeWithText("Approved design doc ↗").assertIsDisplayed()
        compose.onNodeWithTag("gate-preview-link-url", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithText(url, useUnmergedTree = true).assertIsDisplayed()
    }
}
