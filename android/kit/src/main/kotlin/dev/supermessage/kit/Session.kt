package dev.supermessage.kit

import dev.supermessage.kit.stores.AvatarCache
import dev.supermessage.kit.stores.ConnectionStore
import dev.supermessage.kit.stores.DockStore
import dev.supermessage.kit.stores.DraftStore
import dev.supermessage.kit.stores.EditTarget
import dev.supermessage.kit.stores.HiddenEventStorage
import dev.supermessage.kit.stores.InMemoryHiddenEvents
import dev.supermessage.kit.stores.LiveStore
import dev.supermessage.kit.stores.MediaCache
import dev.supermessage.kit.stores.ReplyTarget
import dev.supermessage.kit.stores.RoomsStore
import dev.supermessage.kit.stores.SafetyStore
import dev.supermessage.kit.stores.SpacesStore
import dev.supermessage.kit.stores.StagedAttachment
import dev.supermessage.kit.stores.TimelineStore
import dev.supermessage.kit.stores.TypingStore
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.async
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import uniffi.supermessage_core.AttentionV2Decision
import uniffi.supermessage_core.ChecksWaitingDecision
import uniffi.supermessage_core.GateV2Decision
import uniffi.supermessage_core.PermissionV2Decision
import uniffi.supermessage_core.QuestionV2Decision
import uniffi.supermessage_core.AccountDto
import uniffi.supermessage_core.Mentionable
import uniffi.supermessage_core.NotificationMode
import uniffi.supermessage_core.PersonDto
import uniffi.supermessage_core.MediaFile
import uniffi.supermessage_core.PlayableAudio
import uniffi.supermessage_core.Acknowledgement
import uniffi.supermessage_core.RoomCast
import uniffi.supermessage_core.RoomInfoDto
import uniffi.supermessage_core.RoomMemberDto
import uniffi.supermessage_core.SearchResultDto
import uniffi.supermessage_core.TimelineRow
import uniffi.supermessage_ffi.ConnectionState
import uniffi.supermessage_ffi.FfiEvent
import uniffi.supermessage_ffi.FfiException
import uniffi.supermessage_ffi.LoginOptions
import uniffi.supermessage_ffi.ReauthOutcome
import uniffi.supermessage_ffi.collectMentions

/**
 * Everything the app has: the core, the pump, and the stores the screens
 * read.
 *
 * ## The one drain task
 *
 * [start] and [signIn] each end by calling [beginDraining], which launches
 * **exactly one** coroutine that collects [EventPump.events] and hands each
 * event to a store. That single collector is the whole ordering guarantee:
 * a `DiffEnvelope` carries a `seq`, and applying diffs out of order corrupts
 * the reader's view in a way that presents as a rendering bug. A second
 * collector, or a coroutine launched per event, breaks it — see `EventPump`'s
 * own doc comment, and this class's own `SessionTest` for the burst that
 * pins it.
 *
 * The job lives as long as the stream. [EventPump.finish] on logout ends the
 * collection, and the job with it.
 *
 * ## Where this differs from `apple/SupermessageKit/Session.swift`
 *
 * - **`@MainActor @Observable` becomes [phase] and [failure] exposed as
 *   [StateFlow]s**, matching every store under `stores/` (`RoomsStore`,
 *   `TypingStore`, `SpacesStore`, and the rest) — see [DraftStore]'s doc
 *   comment for why `@MainActor` becomes a documented, not checked,
 *   invariant here rather than a compiler-enforced one. `Session` itself is
 *   the same translation at the top of the object graph that every store
 *   already carries at the leaves.
 * - **Takes a built [CoreClient], not a data directory.** Swift's
 *   `convenience init()` calls `CoreClient(dataDirectory: CoreClient.dataDirectory())`,
 *   which asks `FileManager` for the app's own container — a decision
 *   `CoreClient`'s own port (Task 7) already pushed out of `:kit` entirely,
 *   since answering it needs a `Context` this module deliberately does not
 *   depend on. There is therefore no Android equivalent of that convenience
 *   initializer here: whichever layer has a `Context` (`:app`) builds the
 *   real [uniffi.supermessage_ffi.CoreInterface], wraps it in a [CoreClient],
 *   and hands the already-built client to this constructor — the same shape
 *   [CoreClient] itself already takes a [uniffi.supermessage_ffi.CoreInterface]
 *   rather than a directory.
 * - **Takes a [CoroutineScope]**, where Swift's `@MainActor` class needs
 *   none: every `Task` on iOS is implicitly attached to the actor. Kotlin has
 *   no compiler-enforced main-thread isolation to mirror that with, so
 *   [scope] is the explicit stand-in — the same role it plays for
 *   `RoomsStore`, `TimelineStore` and `MediaCache`, all of which this class
 *   constructs and supplies it to. It is where [beginDraining] launches the
 *   one drain job, and a test controls it directly so it can assert on that
 *   job's lifecycle rather than guessing at it. **Confinement is
 *   documented, not checked**, the same discipline every store under
 *   `stores/` already carries: every method here that touches [phase],
 *   [failure] or [drainJob] is meant to run on the same single thread of
 *   execution [scope] supplies, including the drain job calling back into
 *   [handle].
 * - **`CancellationException` is rethrown before the broad catch**, in every
 *   place Swift's untyped `catch {}` or `try?` would otherwise be mirrored
 *   by a Kotlin `catch (e: Exception)` wide enough to swallow it. This is
 *   the same divergence `SpacesStore` and `TimelineStore` already document:
 *   `CancellationException` is itself an `Exception` on the JVM, and
 *   catching it here would let a cancelled coroutine report as having
 *   completed normally.
 * - **[pump] and [drainJob] are `internal val`/`internal var`, not
 *   `private`**, for the reason `CoreClient.dispatcher` already is: a test
 *   needs to push events directly into the pump to exercise the drain, and
 *   needs to read the job back to assert it actually finishes on `signOut`
 *   and actually restarts on a later `signIn`. Nothing outside this module
 *   sees either.
 * - **[start] and [signIn] both undo a prior `signOut`'s teardown — or a
 *   still-active drain, if there was no `signOut` at all — before handing
 *   anything back to the core** — `pump.finish()`, `drainJob?.cancel()` and
 *   `drainJob = null` (the same three lines `signOut` itself runs), then
 *   `pump.reset()` and `rooms.resume()`, all before [pump] is registered via
 *   `restoreSession`/`login`. Three independent instances of the same defect
 *   class, all absent from Swift, all confirmed rather than assumed:
 *   - **`pump.reset()`.** Swift's [pump] is a `private let` built once and
 *     never touched again — `apple/SupermessageKit/Session.swift:48` —
 *     because a Swift `AsyncStream` has no equivalent gap to fall into
 *     here. A Kotlin `Channel`, once [EventPump.finish] closes it on
 *     `signOut`, cannot be reopened: re-registering the same,
 *     already-finished [pump] with the core on a later [signIn] would
 *     produce a collector that completes immediately over a dead channel,
 *     with no error and no crash — just silence, on every event from then
 *     on. `EventPump.reset` recreates only the pump's internal channel, not
 *     the [EventPump] object itself, so [timeline]'s own captured `sink`
 *     reference (set once, at construction) never goes stale and never
 *     needs to be reconstructed. See `EventPump`'s own KDoc for the full
 *     reasoning. iOS carries the identical latent bug: a single `Session`
 *     living for the app's process lifetime
 *     (`apple/Supermessage/RootView.swift:12`), signing out and back in on
 *     that same instance (`apple/Supermessage/Panels/AccountPanel.swift:67`),
 *     with nothing in `EventPump.swift` that plays [reset]'s role.
 *   - **The `pump.finish()`/`drainJob?.cancel()`/`drainJob = null` teardown
 *     ahead of `pump.reset()`.** A narrower, later find than the two above:
 *     [reset] by itself only swaps [EventPump]'s channel, and does nothing
 *     about whichever coroutine is still collecting the old one. Calling
 *     [start] or [signIn] on a `Session` that is already signed in and
 *     draining — no `signOut` in between — left that collector suspended on
 *     the orphaned old channel forever, while [beginDraining]'s own
 *     `drainJob != null` guard saw a still-non-null, still-active job and
 *     never started a new one on the fresh channel. Every event pushed
 *     afterward landed in a channel nobody was reading — the identical
 *     silent-failure shape as the `pump.reset()` defect above, one call
 *     earlier. Running `signOut`'s own teardown unconditionally here closes
 *     it: `finish`, `cancel` and setting [drainJob] to `null` are each
 *     idempotent on an already-torn-down pump, so repeating them costs
 *     nothing when a real `signOut` already ran. See `EventPump.reset`'s own
 *     KDoc for the full reasoning.
 *   - **`rooms.resume()`.** [rooms] and [timeline] are each built once, here,
 *     for this object's whole lifetime, and each owns a `GapSync` whose
 *     `stop()` — called from `clear()` on every `signOut` — was, until this
 *     fix, one-way: nothing ever cleared it, so a later `signIn`'s `seed`
 *     silently did nothing, forever, on both stores. `GapSync.resume` (and
 *     the `stop`/`resetForNewSubscription` it now integrates with) is where
 *     the actual fix lives; see that class's KDoc for the full reasoning,
 *     including why `timeline` needed no equivalent call here —
 *     `TimelineStore.subscribeTo` already reaches the same recovery through
 *     `resetForNewSubscription`, on every room it opens, including the
 *     first one after a sign-in. This too is confirmed present on iOS, on
 *     both stores: `GapSync.swift` has no `resume` equivalent either, and
 *     `apple/SupermessageKit/Stores/RoomsStore.swift` and
 *     `.../TimelineStore.swift` each build their one `GapSync` once, inside
 *     `init`, never rebuilt.
 *
 *   This class's `SessionTest` proves the pump fix and the timeline half of
 *   the latch fix end to end — the sign-out/sign-in cycle it drives pushes
 *   both a `Connection` event (isolating the pump fix from the latch fix)
 *   and a `TimelineDiff` (the actual symptom a reader would notice: sign
 *   out, sign back in, open a room, see nothing) — and a second test drives
 *   the sign-in/sign-in cycle the same way to pin the drain-teardown fix.
 *   **It does not exercise [rooms] directly**, so it is not evidence for
 *   `RoomsStore.resume`; that half is `RoomsStoreTest`'s and `GapSyncTest`'s
 *   to prove, and they do.
 *
 * Thirteen stores are constructed below, not twelve — [avatars] and [faces]
 * are two separate [AvatarCache] instances, one keyed by room id and one
 * (via [AvatarCache.forMembers]) by a message sender's `mxc:` URI.
 */
class Session(
    private val client: CoreClient,
    private val scope: CoroutineScope,
    hiddenEvents: HiddenEventStorage = InMemoryHiddenEvents(),
) {
    enum class Phase {
        /** Before [start] has answered. */
        STARTING,
        SIGNED_OUT,
        SIGNED_IN,
    }

    private val _phase = MutableStateFlow(Phase.STARTING)
    val phase: StateFlow<Phase> = _phase.asStateFlow()

    private val signedOutHooks = java.util.concurrent.CopyOnWriteArrayList<() -> Unit>()

    /**
     * Runs [hook] each time this session leaves `SIGNED_IN` for `SIGNED_OUT`,
     * wherever that happens: it needs no Activity to be collecting [phase].
     * Local notifications are withdrawn here, so the next account never sees
     * the last one's. The returned function removes the hook.
     */
    fun onSignedOut(hook: () -> Unit): () -> Unit {
        signedOutHooks += hook
        return { signedOutHooks -= hook }
    }

    private fun setPhase(next: Phase) {
        val before = _phase.value
        _phase.value = next
        if (before == Phase.SIGNED_IN && next == Phase.SIGNED_OUT) signedOutHooks.forEach { it() }
    }

    /** The last thing worth telling the reader about, or `null`. */
    private val _failure = MutableStateFlow<String?>(null)
    val failure: StateFlow<String?> = _failure.asStateFlow()

    /**
     * The homeserver refused this OAuth session and it waits for the reader to sign in again
     * ([beginSignInAgain]), or `null`. The phase stays `SIGNED_IN` meanwhile: nothing is signed
     * out or deleted.
     */
    private val _reauth = MutableStateFlow<ReauthPrompt?>(null)
    val reauth: StateFlow<ReauthPrompt?> = _reauth.asStateFlow()

    val connection = ConnectionStore()
    val rooms: RoomsStore = RoomsStore(client = client, scope = scope)
    val spaces: SpacesStore = SpacesStore(client = client, onSelected = { rooms.supersede(); rooms.seed() })
    val avatars: AvatarCache = AvatarCache(client = client)

    /** Senders' faces, keyed by `mxc:` URI — see [AvatarCache.forMembers]. */
    val faces: AvatarCache = AvatarCache.forMembers(client = client)
    val media: MediaCache = MediaCache(client = client, scope = scope)

    /** See this class's KDoc for why [pump] is `internal`, not `private`. */
    internal val pump = EventPump()
    val timeline: TimelineStore = TimelineStore(client = client, sink = pump, scope = scope)
    val live = LiveStore(scope)

    private val _turnUpdates = MutableSharedFlow<uniffi.supermessage_core.TurnUpdate>(extraBufferCapacity = 64)

    /**
     * Every turn update the core sends, for every room, not only the open one ([live] keeps the
     * open room's). The ongoing notification of a running turn reads it; nothing here changes
     * what [live] does with the same update.
     */
    val turnUpdates: SharedFlow<uniffi.supermessage_core.TurnUpdate> = _turnUpdates.asSharedFlow()
    val typing = TypingStore()
    val dock = DockStore()
    val drafts = DraftStore()
    val replies = ReplyTarget()
    val edits = EditTarget()
    val staged: StagedAttachment = StagedAttachment(client = client)

    /** Blocked people (the core's list) and messages hidden on this device. */
    val safety = SafetyStore(hiddenEvents)

    /** See this class's KDoc for why [drainJob] is `internal`, not `private`. */
    internal var drainJob: Job? = null
        private set

    /**
     * Restore a stored session, if there is one.
     *
     * Credentials live wherever the platform's own secure storage is — the
     * core configures it, and this app never sees them.
     */
    suspend fun start(): Boolean {
        return try {
            // Undo whatever a prior signOut tore down, before anything
            // from the core can possibly arrive: a fresh channel (see
            // EventPump.reset's KDoc for why a pump a prior signOut already
            // finish()ed must not be handed back to the core as-is), and a
            // roster no longer permanently latched off (see
            // RoomsStore.resume's KDoc — timeline needs no equivalent call
            // here; see GapSync.resume's KDoc for why).
            //
            // The teardown below — finish, cancel, clear — runs
            // unconditionally, not only after a signOut: `EventPump.reset`
            // alone only swaps the channel, and if this Session was already
            // signed in and draining when start()/signIn() ran again, the
            // old collector would be left suspended on an orphaned channel
            // forever, with `drainJob` still non-null so `beginDraining`
            // below would never start a new one — silence, not a crash. This
            // is the exact same teardown `signOut` performs, made safe to
            // repeat here because `finish`, `cancel` and `drainJob = null`
            // are each idempotent on an already-torn-down pump.
            pump.finish()
            drainJob?.cancel()
            drainJob = null
            pump.reset()
            rooms.resume()
            val restored = client.restoreSession(sink = pump)
            setPhase(if (restored) Phase.SIGNED_IN else Phase.SIGNED_OUT)
            // Nothing restored means no account is signed in; whatever this
            // device remembered about one must not reach the next.
            if (!restored) safety.clearAll()
            if (restored) {
                bindSafety(adoptLegacy = true)
                beginDraining()
                load()
            }
            restored
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // A failure to *restore* is not a failure to sign in: there may
            // simply be nothing stored. Either way the answer is the login
            // screen, and saying more than that would be guessing. What was
            // hidden stays stored under its account: an error says nothing
            // about that account, and only a sign-out or a definite "nothing
            // stored" forgets it. Whoever signs in next gets their own set.
            setPhase(Phase.SIGNED_OUT)
            false
        }
    }

    /**
     * The hidden set is per account: load the one of whoever just reached
     * signed-in. When the account cannot be read, nothing is hidden and
     * nothing is saved, rather than guessing whose set this is.
     */
    private suspend fun bindSafety(adoptLegacy: Boolean) {
        safety.bind(account()?.userId, adoptLegacy)
        pushHiddenEvents()
    }

    /** The last push of the hidden set; the next waits for it (see [pushHiddenEvents]). */
    private var hiddenPush: Job? = null

    /**
     * Hand the core the events this device has hidden: the bound account's
     * whole set, at sign-in and after every hide. The core groups as if those
     * rows were absent and marks them `hidden`; the timeline skips them.
     *
     * Pushes run one after another, each waiting for the one before, so a
     * slow first push cannot land after a later one and leave the core with
     * the older set. A push begun for an account that has since signed out
     * (the store's generation moved on) is dropped; the core forgets its set
     * itself at sign-out. Not awaited by callers: a failed push leaves the
     * core with the previous set, and the next hide pushes again.
     */
    @Synchronized
    private fun pushHiddenEvents() {
        val ids = safety.hidden.value.toList()
        val generation = safety.generation
        val previous = hiddenPush
        hiddenPush = scope.launch {
            previous?.join()
            if (generation != safety.generation) return@launch
            try {
                client.setHiddenEvents(ids)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                // Keep what the core had.
            }
        }
    }

    suspend fun signIn(homeserver: String, username: String, password: String) {
        _failure.value = null
        // Not settled from the first moment of a sign-in, so nothing waiting on the recovery key (the
        // demo, behind a stale "pending") can show before the core has said whether one is coming.
        _recoverySettled.value = false
        var handedOff = false
        try {
            // Same reason as start(): undo a prior signOut's teardown — or a
            // still-active drain, if this is called again without one —
            // before the core can possibly start talking again. See start()'s
            // own comment for why this runs unconditionally rather than only
            // after a signOut.
            pump.finish()
            drainJob?.cancel()
            drainJob = null
            pump.reset()
            rooms.resume()
            client.login(homeserver = homeserver, username = username, password = password, sink = pump)
            setPhase(Phase.SIGNED_IN)
            bindSafety(adoptLegacy = false)
            beginDraining()
            load()
            handedOff = true
            setUpRecoveryIfNeeded()
        } catch (e: CancellationException) {
            throw e
        } catch (e: FfiException) {
            _failure.value = ErrorPresenter.message(e)
        } catch (e: Exception) {
            _failure.value = "Couldn't sign in."
        } finally {
            // A sign-in that never got as far as asking for a key has nothing to wait for.
            if (!handedOff) _recoverySettled.value = true
        }
    }

    /**
     * How [homeserver] lets people sign in: password always, OAuth when it advertises it. Password
     * alone when the homeserver cannot be asked; the password attempt reports what is wrong.
     */
    suspend fun loginOptions(homeserver: String): LoginOptions =
        try {
            client.loginOptions(homeserver)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            LoginOptions(password = true, oauth = false)
        }

    /** The redirect scheme of the OAuth sign-in under way, or `null` when there is none. */
    private var oauthScheme: String? = null

    /**
     * Starts an OAuth 2.0 sign-in: registers with [homeserver] and returns the page for a Custom Tab
     * to open, or `null` (with [failure] set) when it could not start. The sign-in ends when the
     * browser is redirected back and the activity hands that link to [finishOAuth].
     */
    suspend fun beginOAuth(homeserver: String): String? {
        _failure.value = null
        return try {
            val start = client.oauthLoginStart(homeserver)
            oauthScheme = start.callbackScheme
            start.url
        } catch (e: CancellationException) {
            throw e
        } catch (e: FfiException) {
            _failure.value = ErrorPresenter.message(e)
            null
        } catch (e: Exception) {
            _failure.value = "Couldn't sign in."
            null
        }
    }

    /** Whether [link] is the redirect that ends the OAuth sign-in under way. */
    fun isOAuthCallback(link: String): Boolean {
        val scheme = oauthScheme ?: return false
        return link.startsWith("$scheme:")
    }

    /** Whether the OAuth sign-in under way is a sign-in again ([beginSignInAgain]). */
    private var signingInAgain = false

    /**
     * Starts signing this session in again after the homeserver refused it ([reauth]): the page
     * for a Custom Tab to open, or `null` (with [reauth]'s problem set) when it could not start.
     * The core keeps this device when the homeserver still has it. It ends as a first sign-in
     * does: the activity hands the redirect to [finishOAuth].
     */
    suspend fun beginSignInAgain(): String? {
        val prompt = _reauth.value ?: return null
        _reauth.value = prompt.copy(problem = null)
        return try {
            val start = client.oauthReauthStart()
            oauthScheme = start.callbackScheme
            signingInAgain = true
            start.url
        } catch (e: CancellationException) {
            throw e
        } catch (e: FfiException) {
            _reauth.value = prompt.copy(problem = ErrorPresenter.message(e))
            null
        } catch (e: Exception) {
            _reauth.value = prompt.copy(problem = "Couldn't sign in.")
            null
        }
    }

    /**
     * Finishes signing in again with [link]. The core restarts the streams on the new tokens, so
     * the stores take them as at a sign-in: the room list is seeded again rather than carried
     * across a sequence the core restarted. A new device starts its stores afresh.
     */
    private suspend fun finishSignInAgain(link: String) {
        signingInAgain = false
        val prompt = _reauth.value ?: ReauthPrompt(keepsDevice = true)
        pump.finish()
        drainJob?.cancel()
        drainJob = null
        rooms.clear()
        pump.reset()
        rooms.resume()
        try {
            val outcome = client.oauthReauthFinish(callbackUrl = link, sink = pump)
            if (outcome == ReauthOutcome.NEW_DEVICE) forgetOldDevice()
            _reauth.value = ReauthPrompt.after(outcome)
            if (outcome == ReauthOutcome.NEW_DEVICE) setUpRecoveryIfNeeded()
        } catch (e: CancellationException) {
            throw e
        } catch (e: FfiException) {
            val detail = (e as? FfiException.Auth)?.detail
            _reauth.value = prompt.copy(
                problem = when {
                    detail != null && detail.startsWith("Sign in as") -> detail
                    e is FfiException.Auth -> "Sign-in was not completed."
                    else -> ErrorPresenter.message(e)
                },
            )
        } catch (e: Exception) {
            _reauth.value = prompt.copy(problem = "Couldn't sign in.")
        } finally {
            beginDraining()
            load()
        }
    }

    /** What the old device's stores were showing: a new device starts its own. */
    private fun forgetOldDevice() {
        timeline.clear()
        live.clear()
        typing.focus(null)
        dock.clear()
        spaces.clear()
        avatars.clear()
        faces.clear()
    }

    /** Finishes the OAuth sign-in with the link the browser was redirected to, as [signIn] would. */
    suspend fun finishOAuth(link: String) {
        if (!isOAuthCallback(link)) return
        oauthScheme = null
        if (signingInAgain) return finishSignInAgain(link)
        _failure.value = null
        _recoverySettled.value = false
        var handedOff = false
        try {
            pump.finish()
            drainJob?.cancel()
            drainJob = null
            pump.reset()
            rooms.resume()
            client.oauthLoginFinish(callbackUrl = link, sink = pump)
            setPhase(Phase.SIGNED_IN)
            bindSafety(adoptLegacy = false)
            beginDraining()
            load()
            handedOff = true
            setUpRecoveryIfNeeded()
        } catch (e: CancellationException) {
            throw e
        } catch (e: FfiException) {
            // The person declined, or the code is stale: not a wrong password.
            _failure.value = if (e is FfiException.Auth) "Sign-in was not completed." else ErrorPresenter.message(e)
        } catch (e: Exception) {
            _failure.value = "Couldn't sign in."
        } finally {
            if (!handedOff) _recoverySettled.value = true
        }
    }

    /**
     * Send what is in the composer: the text, the attachment, or both, in the
     * order `Outbox.send` fixes (`Outbox.swift:39-71`).
     *
     * The text rides with the file as its caption (one event, so the words
     * never arrive without their picture). A reply is the exception: a caption
     * cannot carry one. If the attachment fails, **the text does not go
     * either** ([SendResult.AttachmentFailed]); the reason is on the chip.
     *
     * Mentions are the core's: [collectMentions] produces the `m.mentions` an
     * agent reads, given who [mentioning] says could be addressed.
     */
    suspend fun send(
        text: String,
        roomId: String,
        mentioning: List<Mentionable> = emptyList(),
    ): SendResult {
        val body = text.trim()
        val hasAttachment = staged.isPresent(roomId)
        val replying = replies.pending(roomId) != null
        val caption = if (hasAttachment && !replying && body.isNotEmpty()) body else null

        if (hasAttachment) {
            val failure = staged.send(roomId = roomId, caption = caption)
            if (failure != null) return SendResult.AttachmentFailed(failure)
        }
        // The words went with the file.
        if (caption != null) return SendResult.Sent
        if (body.isEmpty()) return if (hasAttachment) SendResult.Sent else SendResult.NothingToSend

        return try {
            val reply = replies.pending(roomId)
            if (reply != null) {
                client.sendReply(roomId = roomId, body = body, inReplyTo = reply.eventId)
                replies.cancel(roomId)
            } else {
                val mentions = collectMentions(text = body, members = mentioning)
                client.sendMessage(roomId = roomId, body = body, mentions = mentions)
            }
            setTyping(false, roomId)
            SendResult.Sent
        } catch (e: CancellationException) {
            throw e
        } catch (e: FfiException) {
            SendResult.TextFailed(ErrorPresenter.message(e))
        } catch (e: Exception) {
            SendResult.TextFailed("Couldn't send that.")
        }
    }

    /**
     * Send a finished recording as a voice message: stage the file through the
     * path a picked file takes, mark it as voice with its length and waveform,
     * then send with empty text (`ComposerView.swift:304-317`). The order is
     * the contract: marked before it goes, because sent as a bare file Element
     * draws a file row and Hermes never transcribes it.
     *
     * A refused stage leaves the failure on the chip, as for any file. A refused
     * mark throws the staged file away rather than sending it as a plain file.
     * The recording's folder is deleted once it has gone; a failed send keeps it
     * for Retry.
     */
    suspend fun sendVoice(recording: VoiceRecording.Recording, roomId: String): SendResult {
        val refusal = staged.stage(path = recording.file.absolutePath, roomId = roomId)
        if (refusal != null) {
            recording.delete()
            return SendResult.AttachmentFailed(refusal)
        }
        if (!staged.markVoice(recording.durationMs, recording.waveform, roomId)) {
            staged.discard()
            recording.delete()
            return SendResult.AttachmentFailed("Couldn't send that voice message.")
        }
        val result = send(text = "", roomId = roomId)
        if (result.delivered) recording.delete()
        return result
    }

    /**
     * Tell the room whether this account is typing.
     *
     * Failures are swallowed: a typing notice nobody saw is not worth an
     * alert, and the composer is the last place to interrupt someone.
     */
    suspend fun setTyping(typing: Boolean, roomId: String) {
        try {
            client.setTyping(roomId = roomId, typing = typing)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // Mirrors Swift's `try?`.
        }
    }

    /**
     * Foreground and background.
     *
     * **The one thing a phone needs that desktop never did.** A suspended
     * app loses its sockets, and the `sm://` channels only speak when
     * something *changes* — so a store that came back to a quiet account
     * would sit empty until the next message, which in these rooms can be
     * hours. This is exactly what `seed()` was written for.
     */
    suspend fun scenePhaseChanged(active: Boolean) {
        if (_phase.value != Phase.SIGNED_IN) return
        if (active) {
            rooms.seed()
            timeline.seed()
            spaces.refresh()
        } else {
            val roomId = timeline.roomId.value
            if (roomId != null) {
                // Leaving a typing notice on when the app goes away tells
                // the room someone is writing who is not even looking at it.
                setTyping(false, roomId)
            }
        }
    }

    // The commands the panels drive.
    //
    // Each returns a message on refusal rather than throwing, because a
    // panel shows the failure inline rather than propagating it — the
    // reader is in the middle of something and an alert would take the
    // room away.

    suspend fun joinRoom(roomId: String): String? = refusal { client.joinRoom(roomId) }

    suspend fun leaveRoom(roomId: String): String? = refusal { client.leaveRoom(roomId) }

    /**
     * Add or remove one of this account's reactions.
     *
     * Takes the **event** id: a reaction is an `m.annotation` pointing at an
     * event, and a message the server has not acknowledged has none. The
     * affordance is hidden in that state (`canReplyOrReact`), so `null` here
     * means something raced, and doing nothing is the honest answer rather
     * than sending against an id the homeserver never issued.
     */
    /**
     * Answer a Superpipeline approval gate.
     *
     * Takes the **event** id for the same reason [toggleReaction] does: the
     * decision references the gate event, and a gate the homeserver has not
     * acknowledged has no id to reference. `null` means something raced, and
     * doing nothing is the honest answer — an approval sent against an id the
     * homeserver never issued would resolve nothing while looking like it had.
     *
     * Returns whether it landed, so the card can stay answerable rather than
     * leaving a reader believing they approved something.
     */
    suspend fun answerGate(
        eventId: String?,
        gateId: String,
        optionId: String,
        comment: String?,
        prompt: String,
        roomId: String,
    ): Boolean {
        if (eventId == null) return false
        return try {
            client.sendGateDecision(
                roomId = roomId,
                gateId = gateId,
                optionId = optionId,
                comment = comment,
                inReplyTo = eventId,
                prompt = prompt,
            )
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Answer a gate.v2 from its card. [gate] is the card's
     * `CustomEventDecision.gateV2`, handed back as the core drew it: the core
     * checks the answer against what the reader was shown and binds it to the
     * subject they saw. Otherwise as [answerGate]. [chosenVariant] is the
     * version picked on a gate that offers a choice of them; an approval of
     * such a gate is refused without one.
     */
    suspend fun answerGateV2(
        eventId: String?,
        gate: GateV2Decision,
        optionId: String,
        comment: String?,
        roomId: String,
        chosenVariant: String? = null,
    ): Boolean {
        if (eventId == null) return false
        return try {
            client.sendGateDecisionV2(
                roomId = roomId,
                gate = gate,
                optionId = optionId,
                chosenVariant = chosenVariant,
                comment = comment,
                inReplyTo = eventId,
            )
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Pull a held approval back (`core::gate_release`) with the reader's
     * [comment]. superpipeline judges whether the reader may, and the hub
     * says so in the room. False when it could not be sent.
     */
    suspend fun pullBackGate(eventId: String?, gateId: String, comment: String, roomId: String): Boolean {
        if (eventId == null) return false
        return try {
            client.sendGatePullBack(roomId = roomId, gateId = gateId, comment = comment, inReplyTo = eventId)
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Override a check on a card of overdue checks (`core::gate_checks`) with
     * the reader's [comment]. superpipeline judges whether the reader may — a
     * workspace owner or admin — and the hub says so in the room. False when
     * it could not be sent.
     */
    suspend fun overrideCheck(eventId: String?, checks: ChecksWaitingDecision, checkName: String, comment: String, roomId: String): Boolean {
        if (eventId == null) return false
        return try {
            client.sendCheckOverride(roomId = roomId, checks = checks, checkName = checkName, comment = comment, inReplyTo = eventId)
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Answer a question.v2 from its card. [optionId] null answers a free-text
     * question with [text]; otherwise [text] is the chosen option's input,
     * when it asks for one. Otherwise as [answerGateV2].
     */
    suspend fun answerQuestionV2(
        eventId: String?,
        question: QuestionV2Decision,
        optionId: String?,
        text: String?,
        roomId: String,
    ): Boolean {
        if (eventId == null) return false
        return try {
            client.sendQuestionAnswerV2(
                roomId = roomId,
                question = question,
                optionId = optionId,
                text = text,
                inReplyTo = eventId,
            )
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Answer a harness permission.v2 from its card with one of its options,
     * bound to the request the card showed. Otherwise as [answerGateV2].
     */
    suspend fun answerPermissionV2(
        eventId: String?,
        permission: PermissionV2Decision,
        optionId: String,
        roomId: String,
    ): Boolean {
        if (eventId == null) return false
        return try {
            client.sendPermissionAnswerV2(
                roomId = roomId,
                permission = permission,
                optionId = optionId,
                inReplyTo = eventId,
            )
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Answer a card waiting on a person (attention.v2) from its card with one
     * of its options, naming the wait the card showed; a resume's instruction
     * is [text]. Otherwise as [answerGateV2].
     */
    suspend fun answerAttentionV2(
        eventId: String?,
        attention: AttentionV2Decision,
        optionId: String,
        text: String?,
        roomId: String,
    ): Boolean {
        if (eventId == null) return false
        return try {
            client.sendAttentionAnswerV2(
                roomId = roomId,
                attention = attention,
                optionId = optionId,
                text = text,
                inReplyTo = eventId,
            )
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Answer a manual-delivery follow-up from its card: the live link as
     * [text], or `switch_to_automatic`. Otherwise as [answerGateV2].
     */
    suspend fun answerDeliveryV2(
        eventId: String?,
        delivery: GateV2Decision,
        optionId: String,
        text: String?,
        roomId: String,
    ): Boolean {
        if (eventId == null) return false
        return try {
            client.sendDeliveryAnswerV2(
                roomId = roomId,
                delivery = delivery,
                optionId = optionId,
                text = text,
                inReplyTo = eventId,
            )
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Answer an agent's permission request (a decision with no gate subject)
     * with [optionId]. Mirrors iOS `Session.swift:633` (`answerPermission`).
     *
     * Returns whether it landed, so the card stays answerable when the send
     * fails or the session is not signed in, rather than showing a receipt
     * for an answer nobody received.
     */
    suspend fun answerPermission(optionId: String, roomId: String): Boolean {
        if (_phase.value != Phase.SIGNED_IN) return false
        return try {
            client.sendPermissionAnswer(roomId = roomId, optionId = optionId)
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    suspend fun toggleReaction(eventId: String?, key: String, roomId: String) {
        if (eventId == null) return
        try {
            client.toggleReaction(roomId = roomId, eventId = eventId, key = key)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // Mirrors Swift's `_ = try?`.
        }
    }

    /**
     * Rewrite a message this account sent.
     *
     * Takes the **event** id for the same reason [toggleReaction] does: an
     * edit is a relation pointing at an event, and a message the homeserver
     * has not acknowledged has none.
     *
     * Returns whether it landed, so a caller can leave the reader's text in
     * the composer rather than discarding it into a failure.
     */
    suspend fun edit(eventId: String?, body: String, roomId: String): Boolean {
        if (eventId == null) return false
        return try {
            client.editMessage(roomId = roomId, eventId = eventId, body = body)
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Delete a message. A Matrix redaction: permanent, and visible to
     * everyone in the room.
     */
    suspend fun delete(eventId: String?, roomId: String): Boolean {
        if (eventId == null) return false
        return try {
            client.deleteMessage(roomId = roomId, eventId = eventId)
            true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }

    /**
     * Set how loudly a room may interrupt.
     *
     * [NotificationMode.DEFAULT] unsets this room's own rule rather than
     * writing today's account default into it. Returns whether it landed,
     * so a control can put itself back rather than showing a setting the
     * homeserver never accepted.
     */
    suspend fun setNotifications(mode: NotificationMode, roomId: String): Boolean = try {
        client.setRoomNotifications(roomId = roomId, mode = mode)
        true
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        false
    }

    /**
     * Pin or unpin a room. The `m.favourite` tag, so it travels to other
     * clients rather than living only on this phone.
     */
    suspend fun setPinned(pinned: Boolean, roomId: String): Boolean = try {
        client.setRoomPinned(roomId = roomId, pinned = pinned)
        true
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        false
    }

    /** Who invited this account to [roomId], or `null`. */
    suspend fun inviter(roomId: String): String? = try {
        client.roomInviter(roomId)
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        null
    }

    // MARK: - Block and report (`Session.swift:332-392`)

    /** Block [userId]. Returns the refusal, or `null` when it landed. */
    suspend fun block(userId: String): String? {
        val generation = safety.generation
        return safetyRefusal {
            client.ignoreUser(userId)
            safety.noteBlocked(userId, generation)
        }
    }

    suspend fun unblock(userId: String): String? {
        val generation = safety.generation
        return safetyRefusal {
            client.unignoreUser(userId)
            safety.noteUnblocked(userId, generation)
        }
    }

    /** Who this account has blocked; empty when the list cannot be read. */
    suspend fun blockedUsers(): List<RoomMemberDto> = loadBlockedUsers() ?: emptyList()

    /** Like [blockedUsers], but `null` when the list cannot be read, so a caller can keep what it had. */
    suspend fun loadBlockedUsers(): List<RoomMemberDto>? = try {
        client.ignoredUsers()
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        null
    }

    /**
     * Report [subject] to the homeserver's administrators.
     *
     * The report alone decides success: it goes first, and a failure hides
     * nothing and blocks no one. Only then is a message hidden, and, when
     * asked and not already blocked, its sender blocked. A block that fails
     * after a landed report says which half failed.
     */
    suspend fun report(subject: ReportSubject, reason: String, alsoBlock: Boolean): String? =
        // In the session's scope, not the caller's: leaving the room closes the
        // sheet and cancels its coroutine, but a report that landed must still
        // hide the message and carry out its block.
        scope.async { doReport(subject, reason, alsoBlock) }.await()

    private suspend fun doReport(subject: ReportSubject, reason: String, alsoBlock: Boolean): String? {
        val generation = safety.generation
        val refused = safetyRefusal {
            when (subject) {
                is ReportSubject.Message -> client.reportEvent(subject.roomId, subject.eventId, reason)
                is ReportSubject.Room -> client.reportRoom(subject.roomId, reason)
                is ReportSubject.User -> client.reportUser(subject.userId, reason)
            }
        }
        if (refused != null) return refused
        if (subject is ReportSubject.Message) {
            safety.hide(subject.eventId, generation)
            pushHiddenEvents()
        }
        val target = subject.blockable
        if (alsoBlock && target != null && !safety.isBlocked(target.userId)) {
            val blockRefused = safetyRefusal {
                client.ignoreUser(target.userId)
                safety.noteBlocked(target.userId, generation)
            }
            if (blockRefused != null) return "$REPORTED_BUT_PREFIX $blockRefused"
        }
        return null
    }

    /**
     * What a report of [row] is about, or `null` when it has no event id
     * (not acknowledged yet) or no sender. Whether the sender is an agent is
     * the member's flag from the room, the core's own rule; a room that
     * cannot be asked reads as a person.
     */
    suspend fun reportSubjectFor(row: TimelineRow, roomId: String): ReportSubject? {
        val eventId = row.item.eventId ?: return null
        val sender = row.item.sender ?: return null
        val isAgent = try {
            client.roomInfo(roomId).members.firstOrNull { it.userId == sender }?.isAgent ?: false
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
        return ReportSubject.Message(
            roomId = roomId,
            eventId = eventId,
            senderId = sender,
            senderName = row.senderShort,
            isAgent = isAgent,
        )
    }

    /** Unlike [refusal], this does not reload the roster: nothing here changes it. */
    private suspend fun safetyRefusal(body: suspend () -> Unit): String? = try {
        body()
        null
    } catch (e: CancellationException) {
        throw e
    } catch (e: FfiException) {
        ErrorPresenter.message(e)
    } catch (e: Exception) {
        "That didn't work."
    }

    /** Who this app is signed in as, and where. */
    suspend fun account(): AccountDto? = try {
        client.account()
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        null
    }

    suspend fun roomInfo(roomId: String): RoomInfoDto = client.roomInfo(roomId)

    /**
     * A room's notification setting, or `null` when it cannot be read
     * (`Session.notificationMode(of:)`): the core's `delivers` takes `nil` as
     * "no setting known".
     */
    suspend fun notificationMode(roomId: String): NotificationMode? = try {
        client.roomInfo(roomId).notifications
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        null
    }

    /**
     * Search for [term], in [roomId] when one is given and across every
     * room this account can see otherwise.
     *
     * Unlike most of this file's read paths, a failure here is **not**
     * swallowed: it is [roomInfo]'s own contract, not [people]'s or
     * [account]'s. A homeserver error, an expired token or a dropped
     * connection must not render as "no results" — the caller (`SearchPanel`
     * on both platforms) is the one that can tell a reader apart from an
     * empty list, and it does, by catching this and mapping it through
     * `ErrorPresenter` into `SearchState.Failed`.
     */
    suspend fun search(term: String, roomId: String? = null): List<SearchResultDto> =
        client.searchMessages(term = term, roomId = roomId)

    sealed class Outcome {
        data class Success(val roomId: String) : Outcome()
        data class Failure(val message: String) : Outcome()
    }

    /**
     * A room's avatar at its original size, for looking at the picture.
     *
     * Not the roster's cache: that holds a 96px thumbnail, which is right
     * for a circle in a list and four times too small the moment someone
     * opens it. Fetched on demand, and the SDK's media store means opening
     * the same picture twice hits the network once.
     */
    suspend fun fullAvatar(roomId: String): String? = try {
        client.roomAvatarFull(roomId)
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        null
    }

    /**
     * An audio message's bytes, ready for `MediaPlayer`: Ogg/Opus stays Ogg,
     * because Android's player opens it natively (`opusInCaf = false` — the
     * remux exists for AVFoundation). Throws what the core throws; the player
     * ([VoicePlayback]) turns any failure into "Can't play".
     */
    suspend fun playableAudio(eventId: String): PlayableAudio? =
        client.mediaAudio(eventId = eventId, opusInCaf = false)

    /**
     * A received picture's or file's whole file, decrypted into [folder], for
     * another app to open or for the share sheet. `null` when it is not a
     * media message in the open room or could not be fetched. [folder] holds
     * decrypted copies: the app keeps it in its cache and empties it at
     * sign-out.
     */
    suspend fun receivedFile(eventId: String, folder: File): MediaFile? = try {
        client.mediaFile(eventId = eventId, cacheDir = folder.path)
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        null
    }

    /** Everyone this account shares a room with, agents first. */
    suspend fun people(): List<PersonDto> = try {
        client.knownPeople()
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        emptyList()
    }

    /**
     * What the core says about the room's last send — "Sent to Atlas", "Atlas
     * is on it…" — from the facts the host holds: the cast's addressee and
     * agents, who is typing, whether a turn is on (iOS `TimelineView.swift:177-195`).
     * `null` when there is nothing to say, and also when the core refuses
     * (the focus moved while the question was out): no dock is the safe answer.
     */
    suspend fun acknowledgement(
        roomId: String,
        addressee: String?,
        agentIds: List<String>,
        typingAgents: List<String>,
        turnInProgress: Boolean,
    ): Acknowledgement? = try {
        client.acknowledgement(roomId, addressee, agentIds, typingAgents, turnInProgress)
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        null
    }

    /**
     * Who is in [roomId], as the core joins it: the composer's people, its
     * agents, and the names a message here can address. `null` when the core
     * cannot answer (no session yet), which leaves the `@` picker empty.
     */
    suspend fun roomCast(roomId: String): RoomCast? = try {
        client.roomCast(roomId)
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        null
    }

    /**
     * Open the conversation with [person], creating it only if there is not
     * one already.
     *
     * Reusing an existing one-to-one is the whole point: tapping an agent's
     * name twice should return the reader to the conversation they had, not
     * leave a roster of identically named rooms with the history scattered
     * between them.
     *
     * When there is no existing room this falls through to [createRoom],
     * which — on success — reconciles rooms and spaces via `load()` before
     * returning. Reusing an existing room does not: only the create path
     * does.
     */
    suspend fun openConversation(person: PersonDto): Outcome {
        val existing = try {
            client.directRoomWith(person.userId)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            null
        }
        if (existing != null) return Outcome.Success(existing)
        return createRoom(name = person.name, invite = listOf(person.userId))
    }

    /**
     * Create a room named [name], inviting [invite].
     *
     * On success this also calls `load()`, reconciling rooms and spaces —
     * a side effect that is easy to miss because nothing in the return type
     * says so: a caller reading only [Outcome] would not learn that the
     * roster and space list were just re-seeded.
     */
    suspend fun createRoom(name: String, invite: List<String>): Outcome = try {
        val roomId = client.createRoom(name = name, invite = invite, isDirect = invite.isNotEmpty())
        load()
        Outcome.Success(roomId)
    } catch (e: CancellationException) {
        throw e
    } catch (e: FfiException) {
        Outcome.Failure(ErrorPresenter.message(e))
    } catch (e: Exception) {
        Outcome.Failure("Couldn't create that room.")
    }

    suspend fun joinByAlias(aliasOrId: String): Outcome = try {
        val roomId = client.joinRoomByAlias(aliasOrId)
        load()
        Outcome.Success(roomId)
    } catch (e: CancellationException) {
        throw e
    } catch (e: FfiException) {
        Outcome.Failure(ErrorPresenter.message(e))
    } catch (e: Exception) {
        Outcome.Failure("Couldn't join that room.")
    }

    private suspend fun refusal(body: suspend () -> Unit): String? = try {
        body()
        load()
        null
    } catch (e: CancellationException) {
        throw e
    } catch (e: FfiException) {
        ErrorPresenter.message(e)
    } catch (e: Exception) {
        "That didn't work."
    }

    /**
     * Open a room: the timeline subscribes, and the transient stores are
     * re-pointed so nothing from the last room survives the switch.
     *
     * Idempotent for the room already open — [TimelineStore.subscribeTo]'s
     * own guard, not one repeated here.
     */
    suspend fun open(roomId: String) {
        live.focus(roomId) { id ->
            // No record is not a reason to refuse to open a room.
            try {
                client.turn(id)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                null
            }
        }
        typing.focus(roomId)
        dock.focus(roomId)
        timeline.subscribeTo(roomId)
    }

    /**
     * Leave the open room, for a phone coming back to the roster.
     *
     * Deselecting alone leaves the timeline subscribed and the live and
     * typing stores focused on the room, so everything still composed for it
     * (the pane the scaffold keeps at zero size) goes on reading them. iOS
     * pops the room's view; this is the same: nothing is focused afterwards,
     * and [open] points everything at a room again.
     */
    fun closeRoom() {
        rooms.deselect()
        live.select(null)
        typing.focus(null)
        dock.clear()
        timeline.clear()
    }

    /**
     * Ask for the state the channels will not volunteer.
     *
     * The diff channels only speak when something *changes*, so a store
     * built after the core has already emitted its opening state would sit
     * empty until the next message — minutes, in a quiet account. Seeding is
     * how it asks. See `GapSync.seed`.
     */
    private suspend fun load() {
        rooms.seed()
        spaces.refresh()
    }

    // Encryption recovery: thin pass-throughs. The decisions live in the core,
    // and a screen that had to interpret them would be a second place to get
    // them wrong.

    /** "enabled", "disabled", "incomplete" or "unknown". */
    suspend fun recoveryState(): String = client.recoveryState()

    /** Turn recovery on and return the key, once. Never store or log it. */
    suspend fun enableRecovery(): String = client.enableRecovery()

    /** Use a recovery key on this device. */
    suspend fun recoverWithKey(key: String) = client.recoverWithKey(key)

    /**
     * A key just generated at sign-in, waiting to be shown once.
     *
     * Non-null for exactly as long as it takes the reader to write it down;
     * the screen that shows it calls [clearNewRecoveryKey] and nothing else
     * keeps a copy.
     */
    private val _newRecoveryKey = MutableStateFlow<String?>(null)
    val newRecoveryKey: StateFlow<String?> = _newRecoveryKey.asStateFlow()

    fun clearNewRecoveryKey() {
        _newRecoveryKey.value = null
    }

    /**
     * Generate a recovery key at sign-in when the account has none.
     *
     * `auto_enable_backups` creates a key backup but not the secret storage
     * holding that backup's key, so an account with only the former has a
     * backup nothing can restore from. Setting it up in a settings screen does
     * not fix that, because the people who most need the key never open it.
     *
     * Failures are silent: this is offered on the user's behalf rather than
     * asked for, and an error about something they did not request would be
     * noise on the screen they just signed in to.
     */
    fun setUpRecoveryIfNeeded() {
        _recoverySettled.value = false
        scope.launch {
            try {
                val key = runCatching { client.ensureRecovery() }.getOrNull()
                if (!key.isNullOrEmpty()) _newRecoveryKey.value = key
            } finally {
                _recoverySettled.value = true
            }
        }
    }

    private val _recoverySettled = MutableStateFlow(true)

    /**
     * `false` from a sign-in until the core has said whether a new recovery key is coming, so that
     * something which must wait for the key (the first-run demo, `RootView.swift:89-139`) cannot slip
     * in ahead of it. `true` otherwise, including for a restored session, which makes no key.
     */
    val recoverySettled: StateFlow<Boolean> = _recoverySettled.asStateFlow()

    /** Destructive: replaces the identity and returns a new key. */
    suspend fun resetRecovery(password: String): String = client.resetRecovery(password)

    suspend fun signOut() {
        try {
            client.logout()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // Mirrors Swift's `try?`.
        }
        pump.finish()
        drainJob?.cancel()
        drainJob = null
        rooms.clear()
        timeline.clear()
        live.clear()
        typing.focus(null)
        dock.clear()
        drafts.clearAll()
        replies.clearAll()
        staged.discard()
        spaces.clear()
        avatars.clear()
        faces.clear()
        edits.clearAll()
        safety.clear()
        _reauth.value = null
        setPhase(Phase.SIGNED_OUT)
    }

    companion object {
        /**
         * What [report] says first when the report went and the block did not.
         * A screen tells that apart from a refused report by this prefix: the
         * first must never be offered again, the second can be retried.
         */
        const val REPORTED_BUT_LEAD = "Reported, but "
        const val REPORTED_BUT_PREFIX = REPORTED_BUT_LEAD + "blocking didn't work:"
    }

    /** The single collector. See this class's KDoc on ordering. */
    private fun beginDraining() {
        if (drainJob != null) return
        drainJob = scope.launch {
            pump.events.collect { event -> handle(event) }
        }
    }

    /**
     * Route one event to the store that owns it.
     *
     * An exhaustive `when` used as an expression, with no `else`: a new
     * variant on the boundary should break this build rather than be
     * dropped on the floor, the same discipline [DiffApply]'s `.generic`
     * conversions already use, and the same reason the Rust side's
     * `CoreEvent` is a closed enum.
     */
    private fun handle(event: FfiEvent): Unit = when (event) {
        is FfiEvent.Connection -> {
            // The homeserver ended an OAuth session and refreshing could not bring it back
            // (`core::auth::oauth::spawn_expiry_watch`). Nothing is signed out: the reader is asked
            // to sign in again, and what is on screen stays. The prompt says why, so the bar says
            // only that nothing is coming in.
            val prompt = ReauthPrompt.from(event.state)
            if (prompt != null) {
                if (phase.value == Phase.SIGNED_IN) _reauth.value = prompt
                connection.apply(ConnectionState(state = "offline", message = null))
            } else {
                connection.apply(event.state)
            }
            Unit
        }
        is FfiEvent.RoomsDiff -> rooms.handle(event.envelope)
        is FfiEvent.TimelineDiff -> {
            timeline.handle(event.envelope)
            // A message from someone is better evidence that they stopped
            // typing than the server-side timeout on the notice — see
            // `TypingStore.messagesArrived`. Own messages are excluded: this
            // reader's own send says nothing about who else is writing.
            // **Ids, not names.** `TimelineRow.senderName` is the composed
            // attribution — "Super Chotu (Hermes on Guild)" — and the typing
            // store holds whichever `label` the core gave it ("Super
            // Chotu"). Matching one of those two strings against the other
            // is how the indicator got stuck for minutes after the reply
            // landed on iOS; `item.sender`, the raw user id, is what both
            // sides can actually agree on.
            val spoke = event.envelope.ops
                .map { it.generic }
                .flatMap { opValues(it) }
                .filter { !it.item.isOwn }
                .mapNotNull { it.item.sender }
            if (spoke.isNotEmpty()) typing.messagesArrived(spoke) else Unit
        }
        is FfiEvent.Typing -> typing.handle(roomId = event.roomId, users = event.users)
        is FfiEvent.Live ->
            live.handleLive(roomId = event.roomId, seq = event.seq, text = event.text, done = event.done)
        is FfiEvent.Thought ->
            live.handleThought(roomId = event.roomId, seq = event.seq, text = event.text, done = event.done)
        // Steps arrive on `FfiEvent.Turn` (M1b C3: the book emits them, and
        // refuses stale ones), so a tool report touches nothing here. Listed
        // rather than swept into an `else` so a new variant on the boundary
        // still breaks this build.
        is FfiEvent.Tool -> Unit
        is FfiEvent.Turn -> {
            live.apply(event.update)
            _turnUpdates.tryEmit(event.update)
            Unit
        }
        is FfiEvent.AttachmentStaged -> {
            // Handled by the composer, which owns the staged strip. Listed
            // rather than swept into an `else` so a new variant on the
            // boundary still breaks this build.
        }
        // The core sends the whole sorted list once at session start and
        // after every change from any device (`core/event.rs:62-65`), so it
        // replaces ours rather than adding to it.
        is FfiEvent.IgnoredUsers -> safety.apply(event.userIds)
    }
}
