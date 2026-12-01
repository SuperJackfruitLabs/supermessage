package dev.supermessage

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithText
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.supermessage_core.CheckProvider
import uniffi.supermessage_core.CheckStatus
import uniffi.supermessage_core.GateCheck

/**
 * A check's "Open the result" shows where it goes, on a waiting card's checks
 * and on the receipt of a card a failure sent back: the label is ours, but the
 * address is the board's, and a reader should see it before following it.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class CheckResultLinkTest {
    @get:Rule val compose = createComposeRule()

    private val url = "https://forge.example/acme/app/actions/runs/413"
    private val failed = GateCheck(
        name = "build", provider = CheckProvider.CI, status = CheckStatus.FAILED, url = url,
        line = "build (CI) — failed", overridable = true, detail = "lint: failure",
    )

    @Test
    fun aWaitingCardsCheckShowsItsLinksAddress() {
        compose.setContent { SupermessageTheme { CheckLines(listOf(failed)) } }
        compose.onNodeWithText("lint: failure").assertIsDisplayed()
        compose.onNodeWithText("Open the result").assertIsDisplayed()
        compose.onNodeWithText(url, useUnmergedTree = true).assertIsDisplayed()
        assertEquals(1, compose.onAllNodesWithTag("decision-check-link-url", useUnmergedTree = true).fetchSemanticsNodes().size)
    }

    @Test
    fun aReceiptsFailedCheckShowsItsLinksAddress() {
        compose.setContent { SupermessageTheme { FailedCheckResult(failed) } }
        compose.onNodeWithText("lint: failure").assertIsDisplayed()
        compose.onNodeWithText(url, useUnmergedTree = true).assertIsDisplayed()
    }

    @Test
    fun aCheckWithoutAResultOffersNoLink() {
        compose.setContent { SupermessageTheme { CheckLines(listOf(failed.copy(url = null))) } }
        assertEquals(0, compose.onAllNodesWithTag("decision-check-link-url", useUnmergedTree = true).fetchSemanticsNodes().size)
    }
}
