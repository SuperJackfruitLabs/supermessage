package dev.supermessage

import android.content.ComponentName
import android.content.Context
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import androidx.activity.ComponentActivity
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.platform.ViewRootForTest
import androidx.compose.ui.test.ComposeTimeoutException
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.isRoot
import androidx.compose.ui.test.junit4.AndroidComposeTestRule
import androidx.compose.ui.test.junit4.ComposeTestRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.test.platform.app.InstrumentationRegistry
import androidx.datastore.preferences.core.PreferenceDataStoreFactory
import dev.supermessage.kit.CoreClient
import dev.supermessage.kit.Session
import dev.supermessage.kit.StubCore
import dev.supermessage.previews.PreviewFixtures
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import uniffi.supermessage_core.Acknowledgement
import uniffi.supermessage_core.AccountDto
import uniffi.supermessage_core.Counterpart
import uniffi.supermessage_core.ItemView
import uniffi.supermessage_core.Membership
import uniffi.supermessage_core.PersonDto
import uniffi.supermessage_core.RichBlock
import uniffi.supermessage_core.RichInline
import uniffi.supermessage_core.RoomAffordance
import uniffi.supermessage_core.RoomCast
import uniffi.supermessage_core.RoomIdentity
import uniffi.supermessage_core.RoomRow
import uniffi.supermessage_core.RoomSummary
import uniffi.supermessage_core.RuntimeDto
import uniffi.supermessage_core.SpaceSummary
import uniffi.supermessage_core.TimelineRow
import uniffi.supermessage_ffi.EventSink
import uniffi.supermessage_ffi.FfiEvent
import uniffi.supermessage_ffi.RoomsSnapshot
import uniffi.supermessage_ffi.TimelineDiffEnvelope
import uniffi.supermessage_ffi.TimelineDiffOp
import uniffi.supermessage_ffi.TimelineSnapshot

/**
 * One agent room behind the real [AppRoot] and [Session]: a fake core that serves the
 * room's rows, its cast and turn events, and echoes what the reader sends as their own
 * newest row, the way the real core's local echo does. Shared by [KeyboardGapTest] and
 * [StreamingFollowTest]. Its keyboard helpers ([raiseKeyboard], [awaitImeSettled],
 * [lowerKeyboard]) serve every class whose tests raise the real soft keyboard.
 */
internal object RoomHarness {
    const val ROOM = "!atlas:x"
    const val NAME = "Atlas"

    fun room(): RoomRow = RoomRow(
        room = RoomSummary(
            id = ROOM, name = NAME, avatarUrl = null, unread = 0uL, lastMessage = null,
            lastMessageIsOwn = false, lastMessageNamesSender = false, lastEventType = null,
            lastActivityMs = System.currentTimeMillis().toULong() - 60_000uL,
            runtime = RuntimeDto("claude-code", "Ashram"), membership = Membership.JOINED,
        ),
        identity = RoomIdentity(glyph = null, name = NAME, role = null, initial = "A"),
        preview = null,
        affordance = RoomAffordance.COMPOSE,
    )

    fun row(id: String, body: String, own: Boolean): TimelineRow = PreviewFixtures.row(
        PreviewFixtures.item(id, sender = if (own) "@me:x" else "@atlas:x", body = body, isOwn = own),
        ItemView.Bubble(muted = false, blocks = listOf(RichBlock.Paragraph(listOf(RichInline.Text(body)))), voice = null),
        senderName = if (own) "You" else NAME, senderShort = NAME, senderInitial = "A",
    )

    fun history(count: Int): List<TimelineRow> =
        (0 until count).map { row("\$h$it", "older message $it", own = it % 3 == 0) }

    class FakeCore(initial: List<TimelineRow>) : StubCore() {
        val rows = initial.toMutableList()
        private var sink: EventSink? = null
        private var seq = 0uL
        private var sent = 0

        override fun setHiddenEvents(eventIds: List<String>) {}
        override fun restoreSession(sink: EventSink): Boolean = true
        override fun roomsSnapshot() = RoomsSnapshot(seq = 0uL, rooms = listOf(room()))
        override fun spacesList() = emptyList<SpaceSummary>()
        override fun account() = AccountDto(userId = "@me:x", homeserver = "https://x")
        override fun knownPeople() = emptyList<PersonDto>()
        override fun roomAvatar(roomId: String): String? = null
        override fun turn(roomId: String): uniffi.supermessage_core.TurnSnapshot? = null
        override fun roomCast(roomId: String) = RoomCast(
            roomId = roomId,
            people = listOf(PersonDto("@atlas:x", NAME, "A", null, null), PersonDto("@k:x", "Krishna", "K", null, null)),
            counterpart = Counterpart("@atlas:x", NAME),
            agentIds = listOf("@atlas:x"), addressee = "@atlas:x", mentionables = emptyList(),
        )
        override fun markRoomRead(roomId: String) {}
        override fun timelinePaginateBack(roomId: String, count: UShort) = false
        override fun setTyping(roomId: String, typing: Boolean) {}
        override fun timelineResync() = TimelineSnapshot(roomId = ROOM, seq = 0uL, items = emptyList())
        override fun logout() {}
        override fun acknowledgement(
            roomId: String, addressee: String?, agentIds: List<String>,
            typingAgents: List<String>, turnInProgress: Boolean,
        ): Acknowledgement? = null

        override fun timelineSubscribe(roomId: String, sink: EventSink) {
            this.sink = sink
            seq = 0uL
            push(TimelineDiffOp.Append(rows.toList()))
        }

        /** The local echo of a send: the reader's words, as their own newest row. */
        override fun sendMessage(roomId: String, body: String, mentions: List<String>) {
            sent += 1
            append(row("\$sent$sent", body, own = true))
        }

        private fun push(op: TimelineDiffOp) {
            seq += 1uL
            sink!!.onEvent(FfiEvent.TimelineDiff(TimelineDiffEnvelope(channel = "timeline", subject = ROOM, seq = seq, ops = listOf(op))))
        }

        fun append(row: TimelineRow) {
            rows += row
            push(TimelineDiffOp.Append(listOf(row)))
        }

        fun event(e: FfiEvent) = sink!!.onEvent(e)
    }

    /** A session over [core], its calls answered on the calling thread. */
    fun session(core: FakeCore): Session = Session(
        client = CoreClient(core = core, dispatcher = Dispatchers.Unconfined, resumeOn = null),
        scope = CoroutineScope(Dispatchers.Unconfined),
    )

    fun prefs(): RosterPreferences {
        val file = File.createTempFile("room-harness", ".preferences_pb")
        return RosterPreferences(PreferenceDataStoreFactory.create(scope = CoroutineScope(Dispatchers.Unconfined)) { file })
    }

    fun mainActivitySoftInputMode(context: Context): Int =
        context.packageManager.getActivityInfo(ComponentName(context, MainActivity::class.java), 0).softInputMode

    /**
     * Raises the real soft keyboard on the composer and waits until it is on screen.
     *
     * Android drops a show request from a window that does not have input focus yet (logcat:
     * `ImeTracker onFailed at PHASE_SERVER_UPDATE_CLIENT_VISIBILITY`); CI's software-rendered
     * AVD hit that right after the room opened, and a single request never recovered. So this
     * waits for window focus, taps the field, and asks again every two seconds until the
     * keyboard shows, waiting twice as long before each new ask (2 s, 4 s, 8 s ...) so a show
     * that is slow but still coming is not cancelled by the next one. The first show on a cold
     * emulator also starts the keyboard app, which has taken over 10s there.
     *
     * Asking again means hiding and then showing. A second `show(ime())` alone is dropped by
     * the window itself, because the IME is already in its requested-visible types: CI logged
     * `onCancelled at PHASE_CLIENT_REPORT_REQUESTED_VISIBLE_TYPES` 59 times in 30 s while a
     * first request that the keyboard app never answered (no `onShown`) timed out in
     * system_server. The hide clears that state, so the show after it is a new request.
     */
    fun AndroidComposeTestRule<*, out ComponentActivity>.raiseKeyboard(timeoutMillis: Long = 30_000) {
        fun focused(): Boolean {
            var f = false
            runOnUiThread { f = activity.hasWindowFocus() }
            return f
        }
        if (!focused()) {
            clearWhatSitsAbove()
        }
        var cleared = SystemClock.uptimeMillis()
        try {
            waitUntil(timeoutMillis) {
                val f = focused()
                if (!f && SystemClock.uptimeMillis() - cleared >= 5_000) {
                    cleared = SystemClock.uptimeMillis()
                    clearWhatSitsAbove()
                }
                f
            }
        } catch (e: ComposeTimeoutException) {
            val holder = shell("dumpsys window displays").lines()
                .filter { "mCurrentFocus" in it || "mFocusedApp" in it }
                .joinToString("; ") { it.trim() }
            throw AssertionError("the window never got input focus, so no keyboard can show ($holder)", e)
        }
        onNodeWithTag("composer-text").performClick()
        var asked = 0L
        var wait = 2_000L
        try {
            waitUntil(timeoutMillis) {
                var shown = false
                runOnUiThread {
                    val host = activity.findViewById<ViewGroup>(android.R.id.content).getChildAt(0)
                    shown = ViewCompat.getRootWindowInsets(host)?.isVisible(WindowInsetsCompat.Type.ime()) == true
                    if (!shown && SystemClock.uptimeMillis() - asked >= wait) {
                        val controller = WindowCompat.getInsetsController(activity.window, host)
                        // The first pass only marks the time: the tap above is the first request.
                        if (asked != 0L) {
                            controller.hide(WindowInsetsCompat.Type.ime())
                            // Posted to a later turn of the main loop, so the show is a request
                            // of its own after the hide rather than part of the same pass.
                            host.post { controller.show(WindowInsetsCompat.Type.ime()) }
                            wait *= 2
                        }
                        asked = SystemClock.uptimeMillis()
                    }
                }
                if (!shown) Thread.sleep(100)
                shown
            }
        } catch (e: ComposeTimeoutException) {
            throw AssertionError("the soft keyboard never showed (window focused: ${focused()})", e)
        }
    }

    /**
     * The windows the rule's content is drawn in: the activity's, and any dialog's (a
     * `ModalBottomSheet` is one), since the keyboard belongs to whichever has the field.
     */
    private fun ComposeTestRule.windows(): List<View> {
        val roots = runCatching {
            onAllNodes(isRoot()).fetchSemanticsNodes(atLeastOneRootRequired = false)
                .mapNotNull { (it.root as? ViewRootForTest)?.view }
        }.getOrDefault(emptyList())
        val activity = runCatching { (this as AndroidComposeTestRule<*, *>).activity.window.decorView }.getOrNull()
        return (listOfNotNull(activity) + roots).distinct()
    }

    /** Whether the soft keyboard is up over any of [views], and its tallest inset. */
    private fun ComposeTestRule.ime(views: List<View> = windows()): Pair<Boolean, Int> = runOnUiThread {
        val insets = views.mapNotNull { ViewCompat.getRootWindowInsets(it) }
        insets.any { it.isVisible(WindowInsetsCompat.Type.ime()) } to
            (insets.maxOfOrNull { it.getInsets(WindowInsetsCompat.Type.ime()).bottom } ?: 0)
    }

    /** [tag]'s bounds have stopped changing: the same over four reads 100 ms apart. */
    fun ComposeTestRule.awaitStill(tag: String, timeoutMillis: Long = 10_000) {
        var last: Rect? = null
        var steady = 0
        try {
            waitUntil(timeoutMillis) {
                Thread.sleep(100)
                val now = onAllNodes(hasTestTag(tag), useUnmergedTree = true).fetchSemanticsNodes().firstOrNull()?.boundsInRoot
                steady = if (now != null && now == last) steady + 1 else 0
                last = now
                steady >= 4
            }
        } catch (e: ComposeTimeoutException) {
            throw AssertionError("$tag never stopped moving (last at $last)", e)
        }
        waitForIdle()
    }

    /**
     * Waits until the soft keyboard is up and [tag] has stopped moving with it.
     *
     * `waitForIdle` does not wait for the keyboard. On CI it was shown 250-300 ms after the
     * field took focus, and its inset animation ran for some frames after that (`FrameTracker
     * CUJ=J<IME_INSETS_SHOW_ANIMATION>` with missed frames). The composer sits on `imePadding()`,
     * so everything in and above it moves up during that time. A layout read in that window
     * reads a position that is about to change, and a touch click in it can lose its press.
     *
     * The same 30 s as [raiseKeyboard]: the first show on a cold emulator starts the keyboard
     * app, which has taken over 10 s.
     */
    fun ComposeTestRule.awaitImeSettled(tag: String = "composer-capsule", timeoutMillis: Long = 30_000) {
        try {
            waitUntil(timeoutMillis) { ime().first }
        } catch (e: ComposeTimeoutException) {
            throw AssertionError("the soft keyboard never showed", e)
        }
        awaitStill(tag, timeoutMillis)
    }

    /**
     * Puts the soft keyboard away and waits until it is gone, inset and all. Called from an
     * `@After` in every class whose tests raise it, so the activity is never torn down with
     * the keyboard up.
     *
     * A test that ends with the keyboard up hands it to whatever window comes next. On CI the
     * launcher briefly took it, the hide finished only after the next test's activity had
     * resumed, and the keyboard app was left believing its view was up: the next test's show
     * request was never answered (no `onShown`) and timed out in system_server, so that test
     * never got a keyboard.
     *
     * A hide that has not finished in time is logged rather than failed: the test itself has
     * passed, and the next test's [raiseKeyboard] asks afresh if it finds the keyboard stuck.
     */
    fun ComposeTestRule.lowerKeyboard(timeoutMillis: Long = 10_000) {
        val views = windows()
        if (views.isEmpty()) return
        // Unconditional: a show that is asked but not answered yet is not visible either.
        runOnUiThread {
            views.forEach { it.windowInsetsController?.hide(android.view.WindowInsets.Type.ime()) }
        }
        try {
            waitUntil(timeoutMillis) { ime(views) == (false to 0) }
        } catch (e: ComposeTimeoutException) {
            android.util.Log.w("RoomHarness", "the soft keyboard did not go away after the test (${ime(views)})", e)
        }
    }

    /**
     * What can hold window focus above a test's activity: a sleeping screen, the keyguard,
     * an expanded notification shade, and a system dialog. On CI it was System UI's
     * "isn't responding" dialog (CI also turns error dialogs off); CLOSE_SYSTEM_DIALOGS
     * dismisses one already showing.
     */
    private fun clearWhatSitsAbove() {
        shell("input keyevent KEYCODE_WAKEUP")
        shell("wm dismiss-keyguard")
        shell("cmd statusbar collapse")
        shell("am broadcast -a android.intent.action.CLOSE_SYSTEM_DIALOGS")
    }

    /** Runs [command] as the shell user and returns what it printed. */
    private fun shell(command: String): String =
        InstrumentationRegistry.getInstrumentation().uiAutomation.executeShellCommand(command)
            .let { pfd -> android.os.ParcelFileDescriptor.AutoCloseInputStream(pfd).use { it.reader().readText() } }

    fun AndroidComposeTestRule<*, *>.count(tag: String): Int =
        onAllNodes(hasTestTag(tag), useUnmergedTree = true).fetchSemanticsNodes().size
}
