package dev.supermessage

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextContains
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performTextInput
import dev.supermessage.RoomHarness.lowerKeyboard
import kotlinx.coroutines.CompletableDeferred
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import uniffi.supermessage_core.SearchResultDto
import uniffi.supermessage_ffi.FfiException

/**
 * [SearchPanel], the port of `apple/Supermessage/Panels/SearchPanel.swift`.
 *
 * Every test drives the composable directly with a fake suspend lambda
 * standing in for `Session.search` — the same shape `RoomInfoTest` already
 * exercises `RoomInfoPanel` with, since this panel has no store either (see
 * [SearchPanel]'s own KDoc on why).
 */
class SearchTest {
    @get:Rule val compose = createComposeRule()

    /** Never hand the next test a keyboard that is still up ([RoomHarness.lowerKeyboard]). */
    @After
    fun keyboardDown() = compose.lowerKeyboard()

    private fun hit(id: String, roomId: String = "!room:example.org", body: String, timestampMs: ULong) =
        SearchResultDto(eventId = id, roomId = roomId, sender = "@alice:example.org", body = body, timestampMs = timestampMs)

    /**
     * `searchMessages` returns hits already ordered; this panel renders that
     * order and computes none of its own.
     *
     * The three hits are handed back **not** sorted by timestamp in either
     * direction (3000, then 1000, then 2000) — deliberately, so that a
     * `SearchPanel` which secretly sorted by time (ascending or descending)
     * would render a different order than the core gave it, failing this
     * assertion. This is the test the brief's mandated mutation targets:
     * see this task's report for the actual failure output from sorting the
     * results client-side.
     */
    @Test
    fun resultsRenderInCoreOrder() {
        val results = listOf(
            hit("1", body = "third one chronologically", timestampMs = 3_000uL),
            hit("2", body = "first one chronologically", timestampMs = 1_000uL),
            hit("3", body = "second one chronologically", timestampMs = 2_000uL),
        )

        compose.setContent {
            SearchPanel(
                scope = null,
                onOpen = {},
                onClose = {},
                search = { _, _ -> results },
            )
        }

        compose.onNodeWithTag("search-field").performTextInput("pager")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()

        val first = compose.onNodeWithText("third one chronologically").fetchSemanticsNode().boundsInRoot.top
        val second = compose.onNodeWithText("first one chronologically").fetchSemanticsNode().boundsInRoot.top
        val third = compose.onNodeWithText("second one chronologically").fetchSemanticsNode().boundsInRoot.top

        assertTrue(
            "expected the core's own order (third, first, second chronologically), not a re-sort: " +
                "top positions were $first, $second, $third",
            first < second && second < third,
        )
    }

    /** A query that ran and found nothing says so, rather than showing a blank pane. */
    @Test
    fun anEmptyResultSaysSo() {
        compose.setContent {
            SearchPanel(scope = null, onOpen = {}, onClose = {}, search = { _, _ -> emptyList() })
        }

        compose.onNodeWithTag("search-field").performTextInput("nothing to find")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()

        compose.onNodeWithTag("search-empty").assertIsDisplayed()
        compose.onNodeWithText("Nothing found for \"nothing to find\".").assertIsDisplayed()
        compose.onNodeWithTag("search-loading").assertDoesNotExist()
        compose.onNodeWithTag("search-results").assertDoesNotExist()
    }

    /**
     * The defect this task fixes: a search that fails must not render as
     * "no results". `search` throwing is what a homeserver error, an
     * expired token or a dropped connection looks like — before this task
     * this panel had no way to tell that apart from `emptyList()`.
     */
    @Test
    fun aFailedSearchIsNotAnEmptyOne() {
        compose.setContent {
            SearchPanel(
                scope = null,
                onOpen = {},
                onClose = {},
                search = { _, _ -> throw FfiException.Network("") },
            )
        }

        compose.onNodeWithTag("search-field").performTextInput("nothing to find")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()

        compose.onNodeWithTag("search-failed").assertIsDisplayed()
        compose.onNodeWithText("Can't reach the homeserver.").assertIsDisplayed()
        compose.onNodeWithTag("search-empty").assertDoesNotExist()
        compose.onNodeWithTag("search-loading").assertDoesNotExist()
        compose.onNodeWithTag("search-results").assertDoesNotExist()
    }

    /**
     * A query in flight is distinguishable from one that returned nothing —
     * both look identical to a query that has yet to run unless the loading
     * state is its own, separate thing.
     */
    @Test
    fun aSearchInFlightIsDistinguishableFromEmpty() {
        val gate = CompletableDeferred<List<SearchResultDto>>()

        compose.setContent {
            SearchPanel(scope = null, onOpen = {}, onClose = {}, search = { _, _ -> gate.await() })
        }

        compose.onNodeWithTag("search-field").performTextInput("pager")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()

        compose.onNodeWithTag("search-loading").assertIsDisplayed()
        compose.onNodeWithText("Searching…").assertIsDisplayed()
        compose.onNodeWithTag("search-empty").assertDoesNotExist()
        compose.onNodeWithTag("search-results").assertDoesNotExist()

        gate.complete(emptyList())
        compose.waitForIdle()

        compose.onNodeWithTag("search-empty").assertIsDisplayed()
        compose.onNodeWithTag("search-loading").assertDoesNotExist()
    }

    /** Before anything is typed, the pane invites a search rather than showing nothing. */
    @Test
    fun idleInvitesASearch() {
        compose.setContent {
            SearchPanel(scope = null, onOpen = {}, onClose = {}, search = { _, _ -> emptyList() })
        }
        compose.waitForIdle()

        compose.onNodeWithTag("search-idle").assertIsDisplayed()
        compose.onNodeWithText("Find a message across your rooms.").assertIsDisplayed()
    }

    /** Typed but not yet submitted is its own state, not the empty-results state. */
    @Test
    fun typedButNotSubmittedIsReadyNotEmpty() {
        compose.setContent {
            SearchPanel(scope = null, onOpen = {}, onClose = {}, search = { _, _ -> emptyList() })
        }

        compose.onNodeWithTag("search-field").performTextInput("pager")
        compose.waitForIdle()

        compose.onNodeWithTag("search-ready").assertIsDisplayed()
        compose.onNodeWithText("Search for pager").assertIsDisplayed()
        compose.onNodeWithTag("search-empty").assertDoesNotExist()
    }

    /** Tapping a result opens its room, and closes the search pane behind it. */
    @Test
    fun tappingAResultOpensItsRoomAndCloses() {
        var opened: String? = null
        var closed = false
        val results = listOf(hit("1", roomId = "!target:example.org", body = "found it", timestampMs = 1_000uL))

        compose.setContent {
            SearchPanel(
                scope = null,
                onOpen = { opened = it },
                onClose = { closed = true },
                search = { _, _ -> results },
            )
        }

        compose.onNodeWithTag("search-field").performTextInput("pager")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()

        compose.onNodeWithTag("search-result-1").performClick()
        compose.waitForIdle()

        assertEquals("!target:example.org", opened)
        assertEquals(true, closed)
    }

    /** As a destination there is nothing to cancel, and opening a result leaves the search where it is. */
    @Test
    fun withoutAnOnCloseThereIsNoCancelAndAResultOnlyOpens() {
        var opened: String? = null
        val results = listOf(hit("1", roomId = "!target:example.org", body = "found it", timestampMs = 1_000uL))
        compose.setContent {
            SearchPanel(scope = null, onOpen = { opened = it }, onClose = null, search = { _, _ -> results })
        }
        compose.onNodeWithTag("search-cancel").assertDoesNotExist()
        compose.onNodeWithTag("search-field").performTextInput("pager")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()
        compose.onNodeWithTag("search-result-1").performClick()
        assertEquals("!target:example.org", opened)
        compose.onNodeWithTag("search-results").assertIsDisplayed()
    }

    /** A term the caller keeps is the one the field shows, and typing goes back to the caller. */
    @Test
    fun aHoistedTermIsTheCallersTerm() {
        var term by androidx.compose.runtime.mutableStateOf("kept")
        compose.setContent {
            SearchPanel(
                scope = null, onOpen = {}, onClose = null, search = { _, _ -> emptyList() },
                hoistedTerm = term, onTermChange = { term = it },
            )
        }
        compose.onNodeWithTag("search-field").assertTextContains("kept")
        compose.onNodeWithTag("search-field").performTextInput("er")
        compose.waitForIdle()
        assertTrue("typing reached the caller: $term", term.length == 6 && term.contains("er") && term.contains("kept"))
    }

    /**
     * Opened from inside a room, a search starts narrowed to it — and
     * narrowing again re-asks rather than leaving the wide search's results
     * under the narrow label, or vice versa.
     */
    @Test
    fun narrowingToARoomReRunsWithItsId() {
        var lastRoomId = "unset"
        compose.setContent {
            SearchPanel(
                scope = SearchPanelScope(roomId = "!ops:example.org", name = "Ops Room"),
                onOpen = {},
                onClose = {},
                search = { _, roomId -> lastRoomId = roomId ?: "null"; emptyList() },
            )
        }

        compose.onNodeWithTag("search-field").performTextInput("pager")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()

        assertEquals("started narrowed to the room search was opened from", "!ops:example.org", lastRoomId)

        compose.onNodeWithTag("search-scope-all").performClick()
        compose.waitForIdle()

        assertEquals("switching to All rooms re-ran unscoped", "null", lastRoomId)
    }

    /** A scope change after a failure asks again, in the new scope. */
    @Test
    fun changingTheScopeReRunsAFailedSearch() {
        val asked = mutableListOf<String?>()
        compose.setContent {
            SearchPanel(
                scope = SearchPanelScope(roomId = "!ops:example.org", name = "Ops Room"),
                onOpen = {},
                onClose = {},
                search = { _, roomId ->
                    asked += roomId
                    if (roomId != null) throw FfiException.Network("") else emptyList()
                },
            )
        }
        compose.onNodeWithTag("search-field").performTextInput("pager")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()
        compose.onNodeWithTag("search-failed").assertIsDisplayed()

        compose.onNodeWithTag("search-scope-all").performClick()
        compose.waitForIdle()

        assertEquals(listOf("!ops:example.org", null), asked)
        compose.onNodeWithTag("search-empty").assertIsDisplayed()
        compose.onNodeWithTag("search-failed").assertDoesNotExist()
    }

    /** The older scope's slow answer must not replace the newer scope's. */
    @Test
    fun aStaleAnswerDoesNotOverwriteTheNewerScope() {
        val narrow = CompletableDeferred<List<SearchResultDto>>()
        compose.setContent {
            SearchPanel(
                scope = SearchPanelScope(roomId = "!ops:example.org", name = "Ops Room"),
                onOpen = {},
                onClose = {},
                search = { _, roomId ->
                    if (roomId != null) narrow.await()
                    else listOf(hit("wide", body = "from every room", timestampMs = 1_000uL))
                },
            )
        }
        compose.onNodeWithTag("search-field").performTextInput("pager")
        compose.onNodeWithTag("search-field").performImeAction()
        compose.waitForIdle()
        compose.onNodeWithTag("search-loading").assertIsDisplayed()

        compose.onNodeWithTag("search-scope-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("search-result-wide").assertIsDisplayed()

        // The narrowed search finally answers, with nothing.
        narrow.complete(emptyList())
        compose.waitForIdle()

        compose.onNodeWithTag("search-result-wide").assertIsDisplayed()
        compose.onNodeWithTag("search-empty").assertDoesNotExist()
    }
}
