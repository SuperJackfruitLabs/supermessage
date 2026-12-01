package dev.supermessage.kit

import dev.supermessage.kit.notify.NotificationAnswering
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.supermessage_core.Acknowledgement
import uniffi.supermessage_core.AccountDto
import uniffi.supermessage_core.MediaFile
import uniffi.supermessage_core.AttentionV2Decision
import uniffi.supermessage_core.ChecksWaitingDecision
import uniffi.supermessage_core.GateV2Decision
import uniffi.supermessage_core.PermissionAnswersV2
import uniffi.supermessage_core.PermissionV2Decision
import uniffi.supermessage_core.QuestionV2Decision
import uniffi.supermessage_core.NotificationDto
import uniffi.supermessage_core.NotificationMode
import uniffi.supermessage_core.PersonDto
import uniffi.supermessage_core.PlayableAudio
import uniffi.supermessage_core.PushRegistration
import uniffi.supermessage_core.RoomCast
import uniffi.supermessage_core.RoomInfoDto
import uniffi.supermessage_core.RoomMemberDto
import uniffi.supermessage_core.SearchResultDto
import uniffi.supermessage_core.SpaceSummary
import uniffi.supermessage_core.TurnSnapshot
import uniffi.supermessage_ffi.AttachmentSendOutcome
import uniffi.supermessage_ffi.ConnectionState
import uniffi.supermessage_ffi.CoreInterface
import uniffi.supermessage_ffi.EventSink
import uniffi.supermessage_ffi.LoginOptions
import uniffi.supermessage_ffi.OAuthStart
import uniffi.supermessage_ffi.ReauthOutcome
import uniffi.supermessage_ffi.RoomsSnapshot
import uniffi.supermessage_ffi.StagedFile
import uniffi.supermessage_ffi.TimelineSnapshot

/**
 * The only thing in this app that holds a `Core`.
 *
 * **Every method on `Core` blocks the calling thread.** They are synchronous
 * Rust functions that `block_on` a tokio runtime, so a call takes as long as
 * the homeserver does and does nothing else while it waits.
 *
 * ## Why a dedicated dispatcher and not `Dispatchers.Default`
 *
 * The obvious wrapper is `withContext(Dispatchers.Default) { body(core) }`,
 * and it is wrong for a reason that does not show up until the app is busy.
 * `Dispatchers.Default` is Kotlin's cooperative pool — sized to the core
 * count and built on the assumption that a coroutine never blocks, only
 * suspends. A handful of concurrent blocking calls therefore occupy the
 * whole pool, and everything else dispatched to it, including work with no
 * interest in the network, stops. The failure mode is a hang, not a stall,
 * and it arrives under load rather than in a test — exactly the trap the
 * iOS port fell into with `Task.detached`, which runs on Swift's own
 * cooperative pool for the same reason.
 *
 * `GlobalScope` is the wrong answer too, and for a different reason:
 * launching there detaches a call from any lifecycle, so nothing cancels it
 * on logout. This class never launches its own scope — it only switches the
 * *calling* coroutine's dispatcher, so cancelling the caller cancels the
 * call.
 *
 * So the blocking call goes to [Dispatchers.IO], a real thread pool that
 * expects to be blocked, via `withContext` — which is what keeps the
 * blocking off every dispatcher that matters without detaching the work
 * from whatever scope invoked it.
 *
 * ## Where this differs from `apple/SupermessageKit/CoreClient.swift`
 *
 * Swift's `CoreClient` is an `actor` that owns a `Core` it constructs from a
 * `dataDirectory: String`, and it exposes a `static dataDirectory()` that
 * asks `FileManager` for the app's own container. Neither survives the port
 * unchanged:
 *
 * - **No actor.** A Kotlin class with no shared mutable state needs no
 *   serialising wrapper — every method here only reads its own `core` and
 *   `dispatcher`, both `val`, so there is nothing for an actor to protect.
 * - **Takes [CoreInterface], not a directory.** Deciding where the core's
 *   SQLite stores live means asking Android for its own files directory,
 *   which needs a `Context` — a concern this module deliberately does not
 *   take on (`:kit` has no Android framework dependency beyond `:core`).
 *   That decision, and constructing the real `Core`, belongs to whichever
 *   layer has a `Context` to ask; this class takes the already-built
 *   [CoreInterface] (or, in a test, a fake) instead.
 * - **The dispatcher is a constructor parameter**, not implied by being an
 *   actor. Injecting it — defaulting to [Dispatchers.IO] — is what lets a
 *   test supply a probe dispatcher instead of exercising a real thread pool,
 *   and it is what will let every later store built on this class be tested
 *   the same way, without a real `Core`. It is `internal val`, not
 *   `private`, for exactly one reason: a test in this module needs to read
 *   the default back to assert it is actually [Dispatchers.IO] rather than
 *   [Dispatchers.Default] — a change no test that only exercises an
 *   explicitly-injected dispatcher could ever catch.
 * - **No `CoreEventSink`-equivalent marker protocol.** Swift's `login`,
 *   `restoreSession` and `timelineSubscribe` take a `CoreEventSink`, a local
 *   protocol that adds nothing but `Sendable` to the generated `EventSink` —
 *   needed only because Swift 6 strict concurrency requires a value crossing
 *   into `Task.detached` to be provably safe to hand across threads. The
 *   JVM has no compile-time equivalent to enforce, so the wrappers below
 *   take the generated [EventSink] directly.
 *
 * Nothing above this class holds a [CoreInterface] reference. That is the
 * point — code that could reach one directly could block a thread it does
 * not own from inside a suspend function that looks safe to call anywhere.
 */
class CoreClient(
    private val core: CoreInterface,
    internal val dispatcher: CoroutineDispatcher = Dispatchers.IO,
    /**
     * Where the caller resumes once the call returns or throws; `null` is wherever its own
     * dispatcher puts it. The app passes nothing: its callers run on the main thread
     * (`viewModelScope`, Compose's own dispatcher), so they come back there anyway.
     *
     * A Compose UI test is the exception. Its effects run on an unconfined test dispatcher, so a
     * caller resumes on the thread that finished the call — an IO worker — and that worker goes on
     * to apply the state it writes and draw a whole frame. The first `LazyColumn` composed there
     * asks for the worker's `Choreographer`, which it does not have ("The current thread must have
     * a looper!", `RosterReachabilityTest` on CI, 2026-10-23). A test over a real thread pool
     * passes `Dispatchers.Main.immediate` here, so its callers come back to the main thread as the
     * app's do.
     */
    private val resumeOn: CoroutineDispatcher? = null,
) : NotificationAnswering {

    /** Run one blocking call on [dispatcher], and come back on [resumeOn] when one is given. */
    private suspend fun <T> run(body: (CoreInterface) -> T): T {
        val resume = resumeOn ?: return withContext(dispatcher) { body(core) }
        // The outer switch is what the inner one returns to: the result, or the exception, reaches
        // the caller from `resume`'s thread rather than from the worker's.
        return withContext(resume) { withContext(dispatcher) { body(core) } }
    }

    // MARK: - Session

    suspend fun login(homeserver: String, username: String, password: String, sink: EventSink) {
        run { it.login(homeserver, username, password, sink) }
    }

    suspend fun loginOptions(homeserver: String): LoginOptions = run { it.loginOptions(homeserver) }

    suspend fun oauthLoginStart(homeserver: String): OAuthStart = run { it.oauthLoginStart(homeserver) }

    suspend fun oauthLoginFinish(callbackUrl: String, sink: EventSink) {
        run { it.oauthLoginFinish(callbackUrl, sink) }
    }

    suspend fun oauthLoginAbort() {
        run { it.oauthLoginAbort() }
    }

    suspend fun oauthReauthStart(): OAuthStart = run { it.oauthReauthStart() }

    suspend fun oauthReauthFinish(callbackUrl: String, sink: EventSink): ReauthOutcome =
        run { it.oauthReauthFinish(callbackUrl, sink) }

    suspend fun restoreSession(sink: EventSink): Boolean = run { it.restoreSession(sink) }

    suspend fun logout() {
        run { it.logout() }
    }

    suspend fun connectionState(): ConnectionState = run { it.connectionState() }

    // MARK: - Rooms

    suspend fun roomsSnapshot(): RoomsSnapshot = run { it.roomsSnapshot() }

    suspend fun joinRoom(roomId: String) {
        run { it.joinRoom(roomId) }
    }

    suspend fun joinRoomByAlias(aliasOrId: String): String = run { it.joinRoomByAlias(aliasOrId) }

    suspend fun leaveRoom(roomId: String) {
        run { it.leaveRoom(roomId) }
    }

    suspend fun createRoom(name: String, invite: List<String>, isDirect: Boolean): String =
        run { it.createRoom(name, invite, isDirect) }

    /** "enabled", "disabled", "incomplete" or "unknown". */
    suspend fun recoveryState(): String = run { it.recoveryState() }

    /** Turn recovery on and return the key, once. Never store or log it. */
    suspend fun enableRecovery(): String = run { it.enableRecovery() }

    /** Use a recovery key on this device. */
    /** The key to show once at sign-in, or null when there was nothing to do. */
    suspend fun ensureRecovery(): String? = run { it.ensureRecovery() }

    /** Destructive: replaces the identity and returns a new key. */
    suspend fun resetRecovery(password: String): String = run { it.resetRecovery(password) }

    suspend fun recoverWithKey(recoveryKey: String) {
        run { it.recoverWithKey(recoveryKey) }
    }

    suspend fun inviteUser(roomId: String, userId: String) {
        run { it.inviteUser(roomId, userId) }
    }

    suspend fun roomInviter(roomId: String): String? = run { it.roomInviter(roomId) }

    suspend fun account(): AccountDto = run { it.account() }

    suspend fun roomAvatarFull(roomId: String): String? = run { it.roomAvatarFull(roomId) }

    suspend fun knownPeople(): List<PersonDto> = run { it.knownPeople() }

    suspend fun roomCast(roomId: String): RoomCast = run { it.roomCast(roomId) }

    /** The core's record of the room's latest turn, or `null` when it has none. */
    suspend fun turn(roomId: String): TurnSnapshot? = run { it.turn(roomId) }

    /** The core's sentence for the room's last send, or `null` when it has none to say. */
    suspend fun acknowledgement(
        roomId: String,
        addressee: String?,
        agentIds: List<String>,
        typingAgents: List<String>,
        turnInProgress: Boolean,
    ): Acknowledgement? = run { it.acknowledgement(roomId, addressee, agentIds, typingAgents, turnInProgress) }

    suspend fun directRoomWith(userId: String): String? = run { it.directRoomWith(userId) }

    suspend fun roomInfo(roomId: String): RoomInfoDto = run { it.roomInfo(roomId) }

    suspend fun markRoomRead(roomId: String) {
        run { it.markRoomRead(roomId) }
    }

    /**
     * Mark any room read up to its latest event — the roster's swipe, which the open room's
     * [markRoomRead] cannot serve. `true` when a receipt was sent, `false` when there was
     * nothing newer to acknowledge.
     */
    suspend fun markRoomReadFromList(roomId: String): Boolean = run { it.markRoomReadFromList(roomId) }

    /**
     * The events the reader hid on this device. The core groups the timeline as
     * if they were absent and marks their rows `hidden`; push the full set at
     * sign-in and whenever it changes.
     */
    suspend fun setHiddenEvents(eventIds: List<String>) {
        run { it.setHiddenEvents(eventIds) }
    }

    // MARK: - Spaces

    suspend fun spacesList(): List<SpaceSummary> = run { it.spacesList() }

    suspend fun spaceSelect(spaceId: String?) {
        run { it.spaceSelect(spaceId) }
    }

    // MARK: - Timeline

    suspend fun timelineSubscribe(roomId: String, sink: EventSink) {
        run { it.timelineSubscribe(roomId, sink) }
    }

    suspend fun timelineResync(): TimelineSnapshot = run { it.timelineResync() }

    suspend fun timelinePaginateBack(roomId: String, count: UShort): Boolean =
        run { it.timelinePaginateBack(roomId, count) }

    // MARK: - Sending

    suspend fun sendMessage(roomId: String, body: String, mentions: List<String>) {
        run { it.sendMessage(roomId, body, mentions) }
    }

    suspend fun sendReply(roomId: String, body: String, inReplyTo: String) {
        run { it.sendReply(roomId, body, inReplyTo) }
    }

    suspend fun setRoomNotifications(roomId: String, mode: NotificationMode) {
        run { it.setRoomNotifications(roomId, mode) }
    }

    suspend fun setRoomPinned(roomId: String, pinned: Boolean) {
        run { it.setRoomPinned(roomId, pinned) }
    }

    // MARK: - Notifications and push

    /**
     * Restores the stored session without starting the sync or touching the
     * UI sink: what a background process (a notification action, a push) may
     * safely do. Returns whether a session was restored.
     */
    override suspend fun restoreSessionQuietly(): Boolean = run { it.restoreSessionQuietly() }

    suspend fun notificationFor(roomId: String, eventId: String): NotificationDto =
        run { it.notificationFor(roomId, eventId) }

    suspend fun registerPusher(registration: PushRegistration) {
        run { it.registerPusher(registration) }
    }

    suspend fun unregisterPusher() {
        run { it.unregisterPusher() }
    }

    override suspend fun sendGateDecisionTo(
        roomId: String,
        gateId: String,
        optionId: String,
        comment: String?,
        inReplyTo: String,
        prompt: String,
    ) {
        run { it.sendGateDecisionTo(roomId, gateId, optionId, comment, inReplyTo, prompt) }
    }

    override suspend fun sendGateDecisionV2To(
        roomId: String,
        gate: GateV2Decision,
        optionId: String,
        comment: String?,
        inReplyTo: String,
    ) {
        run { it.sendGateDecisionV2To(roomId, gate, optionId, comment, inReplyTo) }
    }

    override suspend fun sendPermissionRejectV2To(
        roomId: String,
        answers: PermissionAnswersV2,
        inReplyTo: String,
    ) {
        run { it.sendPermissionRejectV2To(roomId, answers, inReplyTo) }
    }

    // MARK: - Block and report

    suspend fun ignoreUser(userId: String) {
        run { it.ignoreUser(userId) }
    }

    suspend fun unignoreUser(userId: String) {
        run { it.unignoreUser(userId) }
    }

    suspend fun ignoredUsers(): List<RoomMemberDto> = run { it.ignoredUsers() }

    suspend fun reportEvent(roomId: String, eventId: String, reason: String) {
        run { it.reportEvent(roomId, eventId, reason) }
    }

    suspend fun reportRoom(roomId: String, reason: String) {
        run { it.reportRoom(roomId, reason) }
    }

    suspend fun reportUser(userId: String, reason: String) {
        run { it.reportUser(userId, reason) }
    }

    suspend fun editMessage(roomId: String, eventId: String, body: String) {
        run { it.editMessage(roomId, eventId, body) }
    }

    suspend fun deleteMessage(roomId: String, eventId: String) {
        run { it.deleteMessage(roomId, eventId) }
    }

    suspend fun toggleReaction(roomId: String, eventId: String, key: String): Boolean =
        run { it.toggleReaction(roomId, eventId, key) }

    /**
     * Answer a Superpipeline approval gate.
     *
     * `optionId` must be one of `approve`, `request_changes`, `reject`; the
     * core refuses anything else before it reaches the room. `prompt` is the
     * gate's question, not the finished sentence — the line left in the room
     * is derived in Rust so this platform and iOS cannot word the durable
     * record differently.
     */
    suspend fun sendGateDecision(
        roomId: String,
        gateId: String,
        optionId: String,
        comment: String?,
        inReplyTo: String,
        prompt: String,
    ) {
        run { it.sendGateDecision(roomId, gateId, optionId, comment, inReplyTo, prompt) }
    }

    /**
     * Answer a gate.v2. [gate] is the card's own `CustomEventDecision.gateV2`,
     * handed back unchanged: the core checks the answer against it and copies
     * its subject binding into the decision it sends. [chosenVariant] is the
     * version picked on a gate that offers a choice of them (`gate.variants`):
     * an approval must name one the core marked approvable; null otherwise.
     */
    suspend fun sendGateDecisionV2(
        roomId: String,
        gate: GateV2Decision,
        optionId: String,
        chosenVariant: String?,
        comment: String?,
        inReplyTo: String,
    ) {
        run { it.sendGateDecisionV2(roomId, gate, optionId, chosenVariant, comment, inReplyTo) }
    }

    /**
     * Pull a held approval back with the reader's [comment] saying why
     * (`core::gate_release`). [inReplyTo] is the gate card's event.
     */
    suspend fun sendGatePullBack(roomId: String, gateId: String, comment: String, inReplyTo: String) {
        run { it.sendGatePullBack(roomId, gateId, comment, inReplyTo) }
    }

    /**
     * Override [checkName] on a card of overdue checks with the reader's
     * [comment] saying why (`core::gate_checks`). [checks] is the card's own
     * `CustomEventDecision.checksWaiting`; [inReplyTo] the card's event.
     */
    suspend fun sendCheckOverride(roomId: String, checks: ChecksWaitingDecision, checkName: String, comment: String, inReplyTo: String) {
        run { it.sendCheckOverride(roomId, checks, checkName, comment, inReplyTo) }
    }

    /**
     * Answer a question.v2. [question] is the card's own
     * `CustomEventDecision.questionV2`; [optionId] is one of its options (with
     * [text] when that option asks for input), or null for a free-text answer.
     */
    suspend fun sendQuestionAnswerV2(
        roomId: String,
        question: QuestionV2Decision,
        optionId: String?,
        text: String?,
        inReplyTo: String,
    ) {
        run { it.sendQuestionAnswerV2(roomId, question, optionId, text, inReplyTo) }
    }

    /**
     * Answer a harness permission.v2. [permission] is the card's own
     * `CustomEventDecision.permissionV2`; the core refuses an option it did
     * not offer and an allowing option on an incomplete preview. The room
     * need not be open.
     */
    suspend fun sendPermissionAnswerV2(
        roomId: String,
        permission: PermissionV2Decision,
        optionId: String,
        inReplyTo: String,
    ) {
        run { it.sendPermissionAnswerV2(roomId, permission, optionId, inReplyTo) }
    }

    /**
     * Answer a card waiting on a person (attention.v2). [attention] is the
     * card's own `CustomEventDecision.attentionV2`; [text] is a resume's
     * instruction. The core refuses an option the card did not offer and a
     * resume with no instruction or one over its limit. The room need not be
     * open.
     */
    suspend fun sendAttentionAnswerV2(
        roomId: String,
        attention: AttentionV2Decision,
        optionId: String,
        text: String?,
        inReplyTo: String,
    ) {
        run { it.sendAttentionAnswerV2(roomId, attention, optionId, text, inReplyTo) }
    }

    /**
     * Answer a manual-delivery follow-up: the live link as [text] for
     * `record_live_url`, or `switch_to_automatic`.
     */
    suspend fun sendDeliveryAnswerV2(
        roomId: String,
        delivery: GateV2Decision,
        optionId: String,
        text: String?,
        inReplyTo: String,
    ) {
        run { it.sendDeliveryAnswerV2(roomId, delivery, optionId, text, inReplyTo) }
    }

    /**
     * Answer an agent's permission request with one of its option ids. A
     * permission request has no gate; the core resolves it from the room.
     */
    override suspend fun sendPermissionAnswer(roomId: String, optionId: String) {
        run { it.sendPermissionAnswer(roomId, optionId) }
    }

    suspend fun setTyping(roomId: String, typing: Boolean) {
        run { it.setTyping(roomId, typing) }
    }

    // MARK: - Media and attachments

    suspend fun roomAvatar(roomId: String): String? = run { it.roomAvatar(roomId) }

    suspend fun memberAvatar(mxcUri: String): String? = run { it.memberAvatar(mxcUri) }

    suspend fun mediaFetch(eventId: String): String? = run { it.mediaFetch(eventId) }

    /**
     * A media message's whole file, decrypted into [cacheDir]; `null` when
     * [eventId] is not a media message in the open room.
     */
    suspend fun mediaFile(eventId: String, cacheDir: String): MediaFile? =
        run { it.mediaFile(eventId, cacheDir) }

    /**
     * An audio message's file, typed from its bytes. [opusInCaf] is `false`
     * on Android: `MediaPlayer` opens Ogg/Opus as it is, so nothing is remuxed.
     */
    suspend fun mediaAudio(eventId: String, opusInCaf: Boolean): PlayableAudio? =
        run { it.mediaAudio(eventId, opusInCaf) }

    suspend fun attachmentStagePath(roomId: String, path: String): StagedFile =
        run { it.attachmentStagePath(roomId, path) }

    suspend fun attachmentMarkVoice(roomId: String, token: String, durationMs: ULong, waveform: List<Float>) {
        run { it.attachmentMarkVoice(roomId, token, durationMs, waveform) }
    }

    suspend fun attachmentSend(roomId: String, token: String, caption: String?): AttachmentSendOutcome =
        run { it.attachmentSend(roomId, token, caption) }

    suspend fun attachmentDiscard(token: String) {
        run { it.attachmentDiscard(token) }
    }

    // MARK: - Search

    suspend fun searchMessages(term: String, roomId: String?): List<SearchResultDto> =
        run { it.searchMessages(term, roomId) }
}
