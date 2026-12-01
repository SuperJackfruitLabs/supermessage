package dev.supermessage

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.supermessage.kit.CoreClient
import dev.supermessage.kit.NavigationRequests
import dev.supermessage.kit.Session
import dev.supermessage.kit.notify.NotificationCoordinator
import dev.supermessage.notify.AndroidPoster
import dev.supermessage.notify.NotificationFeed
import dev.supermessage.kit.stores.HiddenEventStorage
import dev.supermessage.kit.stores.InMemoryHiddenEvents
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import uniffi.supermessage_ffi.CoreInterface

/**
 * Owns the app's `Session`. The Rust **core** is not built here: it is
 * process-wide, in [AppCore], so that a notification receiver or a push
 * service, which run with no Activity, reach the same core and never open a
 * second one over the same store. The `Session` stays ViewModel-scoped, for
 * the reasons that follow.
 *
 * The filesystem location the core uses is named once, in [AppCore].
 *
 * A `ViewModel` rather than a `remember` or an `Application` singleton. The
 * manifest suppresses recreation for `orientation|screenSize|screenLayout|
 * keyboardHidden` and nothing else — a locale change, a dark-mode toggle, a
 * font-scale change or process death all recreate the Activity, and under
 * `remember` each of those would rebuild the Rust core and reopen SQLite
 * while the previous `Session`'s drain outlived it. `viewModelScope` also
 * cancels at a defined moment, which a process-scoped session never does.
 *
 * ## Why [onCleared] does nothing beyond `super`
 *
 * `onCleared` only runs when this ViewModel's owner is genuinely finishing
 * — not on any of the recreations the paragraph above lists, since a
 * `ViewModel` is exactly what survives those. Signing the session out here
 * would mean closing the app (the back button, a swiped-away recent-apps
 * entry) silently logs the reader out, which is not a rule this app has
 * anywhere else and would be a regression, not a feature. So there is
 * deliberately nothing to run — and separately, by the time `onCleared` is
 * called, [viewModelScope] is already being cancelled (`ViewModel.clear()`
 * closes its `Closeable`s — what tears `viewModelScope` down — strictly
 * before calling `onCleared()`), so launching a sign-out on it here would
 * not reliably run to completion even if it were the right thing to do.
 * A real "sign out" is a reader action a later task wires to
 * [Session.signOut] directly, not something this lifecycle hook infers.
 */
class SessionViewModel(app: Application) : AndroidViewModel(app) {
    val session: Session = build(
        AppCore.core(app),
        viewModelScope,
        HiddenEventsPreferences(app),
    )

    /**
     * Rooms asked for from outside (a `supermessage://` link). Held here, not in the Activity, so
     * a link that has not been shown yet survives the Activity being recreated.
     */
    val requests = NavigationRequests()

    /**
     * Deliberately empty beyond `super.onCleared()`. See this class's own
     * KDoc above for why a genuine clear must not mean "signed out".
     *
     * **If you are here to add `session.signOut()` because clearing feels
     * like it should sign out: don't.** No test in `SessionViewModelTest`
     * asserts that, and none should — `theSessionReachesTheCoreItWasBuiltWith`
     * is what this class's coverage actually pins (that [build] wires the
     * given `CoreInterface` through to the `Session` it returns), not that
     * clearing the ViewModel signs anyone out. An earlier draft of that
     * suite had exactly that test, asserting a fake `logout()` was called
     * once a test-only teardown ran — it passed by exercising the test
     * harness, not this method, and it was removed once that was noticed.
     */
    override fun onCleared() {
        super.onCleared()
        feed?.stop()
        // Only ours: a newer ViewModel may already have published its own.
        if (AppCore.coordinator === notifications) AppCore.coordinator = null
    }

    private val poster = AndroidPoster(app)

    /** Lifecycle state for local notifications; survives Activity recreation, like [session]. */
    internal val notifications = NotificationCoordinator(
        poster = poster,
        modeOf = session::notificationMode,
        now = System::currentTimeMillis,
    )

    init {
        // A pusher registered earlier in this process still stands; and a push
        // consults this coordinator about the room on screen and what was posted.
        notifications.setRemotePush(AppCore.registrar(app).remotePush)
        AppCore.coordinator = notifications
        // Received files are decrypted copies: the next account on this
        // device must not be able to open the last one's (ReceivedFiles.kt).
        // Emptied at sign-out, and at every start, which also catches a
        // sign-out the app was killed in the middle of. A cache, so a file
        // opened again is simply fetched again.
        val clearReceived = {
            viewModelScope.launch(Dispatchers.IO) { receivedFilesFolder(app).deleteRecursively() }
        }
        clearReceived()
        session.onSignedOut {
            receivedFilesFence.signedOut()
            clearReceived()
        }
    }

    private var feed: NotificationFeed? = null

    /**
     * Starts feeding local notifications, once. It runs on [AppCore.scope], so
     * a change after the Activity stops still posts, and ends here with the
     * ViewModel. (Not a sign-out: it only stops posting.)
     */
    fun startNotifications() {
        if (feed != null) return
        feed = NotificationFeed(session, notifications, poster, getApplication(), AppCore.scope).also { it.start() }
    }

    companion object {
        internal fun build(
            core: CoreInterface,
            scope: CoroutineScope,
            hiddenEvents: HiddenEventStorage = InMemoryHiddenEvents(),
        ): Session = Session(client = CoreClient(core), scope = scope, hiddenEvents = hiddenEvents)

        /**
         * The JVM-only construction path [SessionViewModelTest] drives.
         *
         * The public constructor above needs a live `Application` (for
         * `filesDir`) and constructs a real `Core`, which loads Rust's
         * native library and opens SQLite — none of which exists on a plain
         * unit test JVM, and Robolectric is deliberately not reached for
         * here (see the Task 1 brief). [forTest] skips both: the same
         * [build] factory the real constructor uses, handed a fake
         * [CoreInterface] and an ordinary [CoroutineScope] instead of
         * `viewModelScope`, wrapped in [Harness] so the test can read
         * [Harness.session] without ever touching `Application` or `Core`.
         */
        internal fun forTest(
            core: CoreInterface,
            scope: CoroutineScope = CoroutineScope(Dispatchers.Unconfined),
        ): Harness = Harness(core = core, scope = scope)
    }

    /**
     * The seam [forTest] hands back. `internal`, not `private` — it exists
     * for this module's tests, not for `:app` at large.
     */
    internal class Harness internal constructor(
        private val core: CoreInterface,
        private val scope: CoroutineScope,
    ) {
        /** Built once, from the same [build] factory the real ViewModel uses. */
        val session: Session = build(core, scope)
    }
}
