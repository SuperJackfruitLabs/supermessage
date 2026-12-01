import Foundation
import SupermessageFFI

/// A sink the core may be handed across a thread boundary.
///
/// `EventSink` as generated is `AnyObject` and says nothing about concurrency,
/// but a sink is handed to the core from inside `Task.detached` and then
/// called back on whatever thread the core likes. Requiring `Sendable` here is
/// how that fact becomes the compiler's problem rather than a comment's.
public protocol CoreEventSink: EventSink, Sendable {}

/// The only thing in this app that holds a `Core`.
///
/// **Every method on `Core` blocks the calling thread.** They are synchronous
/// Rust functions that `block_on` a tokio runtime, so a call takes as long as
/// the homeserver does and does nothing else while it waits.
///
/// ## Why a dispatch queue and not `Task.detached`
///
/// The obvious wrapper is `try await Task.detached { try body(core) }.value`,
/// and it is wrong for a reason that does not show up until the app is busy.
/// A detached task still runs on Swift's **cooperative** thread pool, which is
/// sized to the core count and built on the assumption that a task never
/// blocks — it yields. A handful of concurrent blocking calls therefore
/// occupy the whole pool, and everything else in the app, including work with
/// no interest in the network, stops. The failure mode is a hang, not a stall,
/// and it arrives under load rather than in a test.
///
/// So the blocking call goes to a `DispatchQueue`, which is a real thread pool
/// that expects to be blocked, and the result comes back through a
/// continuation. Being an actor is what serialises access to the object;
/// the queue is what keeps the blocking off every thread that matters.
///
/// Nothing above this file holds a `Core` reference. That is the point — a
/// view that could reach one could freeze the app from inside `body`.
public actor CoreClient {
    private let core: Core
    private let queue: DispatchQueue

    /// The queue's label, so a test can prove a call actually landed on it.
    static let queueLabel = "dev.supermessage.core"

    public init(dataDirectory: String) {
        self.init(core: Core(dataDir: dataDirectory))
    }

    /// A core over stores another process shares — see `CoreLocation`.
    public init(options: CoreOptions) {
        self.init(core: Core.withOptions(options: options))
    }

    private init(core: Core) {
        self.core = core
        // Concurrent, not serial: the core is `Send + Sync` and serialising
        // here would make a slow media fetch block a keystroke's typing
        // notification. `.userInitiated` because everything behind this is
        // something a person is waiting to see.
        queue = DispatchQueue(
            label: Self.queueLabel, qos: .userInitiated, attributes: .concurrent)
    }

    /// The app's one core.
    ///
    /// One per process, because the core holds the account's one
    /// `matrix_sdk::Client` and a second over the same store and device is
    /// the failure `restore_and_start` exists to prevent. Two things reach
    /// it: the `Session` the views run on, and the app delegate answering a
    /// notification action — possibly in a process iOS launched in the
    /// background with no scene, and so no `Session`, at all. Sharing this
    /// is what lets the second restore quietly and the first later start
    /// sync on that same client.
    ///
    /// Built as the `main` holder of the stores' cross-process lock, in the
    /// App Group when the build has one, so the Notification Service
    /// Extension (the `nse` holder) can read the same stores. The first launch
    /// with the group moves an earlier build's stores and keychain items
    /// there — in the core, before any client is built — so nobody is signed
    /// out by the update.
    public static let shared = CoreClient(
        options: CoreLocation.current(.app)
            ?? CoreOptions(
                dataDir: dataDirectory(), processName: CoreLocation.Process.app.rawValue,
                legacyDataDir: nil, keychainAccessGroup: nil, legacyKeychainAccessGroup: nil))

    /// Where a core with no App Group keeps its SQLite stores: the app's own
    /// Application Support, which is also where every earlier build kept
    /// them. Tests use it for a core that never signs in.
    public static func dataDirectory() -> String {
        CoreLocation.legacyDirectory().path
    }

    /// Run one blocking call on the dedicated queue.
    private func run<T: Sendable>(_ body: @escaping @Sendable (Core) throws -> T) async throws -> T {
        let core = self.core
        let queue = self.queue
        return try await withCheckedThrowingContinuation { continuation in
            queue.async {
                continuation.resume(with: Result { try body(core) })
            }
        }
    }

    /// The non-throwing form, for the `Core` methods that cannot fail.
    private func run<T: Sendable>(_ body: @escaping @Sendable (Core) -> T) async -> T {
        let core = self.core
        let queue = self.queue
        return await withCheckedContinuation { continuation in
            queue.async { continuation.resume(returning: body(core)) }
        }
    }

    /// Where a wrapped call actually runs, for the test that pins it.
    ///
    /// The queue label rather than `Thread.isMainThread`: an actor is already
    /// off the main thread, so "not main" is true of every plausible
    /// implementation and proves nothing. The label distinguishes *this*
    /// queue from the cooperative pool, which is the distinction that matters.
    func probeQueueLabel() async -> String {
        await run { _ in
            String(cString: __dispatch_queue_get_label(nil))
        }
    }

    // MARK: - Session

    public func login(
        homeserver: String, username: String, password: String, sink: any CoreEventSink
    ) async throws {
        try await run { try $0.login(homeserver: homeserver, username: username, password: password, sink: sink) }
    }

    public func loginOptions(homeserver: String) async throws -> LoginOptions {
        try await run { try $0.loginOptions(homeserver: homeserver) }
    }

    public func oauthLoginStart(homeserver: String) async throws -> OAuthStart {
        try await run { try $0.oauthLoginStart(homeserver: homeserver) }
    }

    public func oauthLoginFinish(callbackUrl: String, sink: any CoreEventSink) async throws {
        try await run { try $0.oauthLoginFinish(callbackUrl: callbackUrl, sink: sink) }
    }

    public func oauthLoginAbort() async {
        await run { $0.oauthLoginAbort() }
    }

    public func oauthReauthStart() async throws -> OAuthStart {
        try await run { try $0.oauthReauthStart() }
    }

    public func oauthReauthFinish(callbackUrl: String, sink: any CoreEventSink) async throws
        -> ReauthOutcome
    {
        try await run { try $0.oauthReauthFinish(callbackUrl: callbackUrl, sink: sink) }
    }

    public func restoreSession(sink: any CoreEventSink) async throws -> Bool {
        try await run { try $0.restoreSession(sink: sink) }
    }

    public func logout() async throws {
        try await run { try $0.logout() }
    }

    public func connectionState() async -> ConnectionState {
        await run { $0.connectionState() }
    }

    // MARK: - Rooms

    public func roomsSnapshot() async throws -> RoomsSnapshot {
        try await run { try $0.roomsSnapshot() }
    }

    public func joinRoom(roomId: String) async throws {
        try await run { try $0.joinRoom(roomId: roomId) }
    }

    public func joinRoomByAlias(aliasOrId: String) async throws -> String {
        try await run { try $0.joinRoomByAlias(aliasOrId: aliasOrId) }
    }

    public func leaveRoom(roomId: String) async throws {
        try await run { try $0.leaveRoom(roomId: roomId) }
    }

    public func createRoom(name: String, invite: [String], isDirect: Bool) async throws -> String {
        try await run { try $0.createRoom(name: name, invite: invite, isDirect: isDirect) }
    }

    public func recoveryState() async throws -> String {
        try await run { try $0.recoveryState() }
    }

    public func enableRecovery() async throws -> String {
        try await run { try $0.enableRecovery() }
    }

    public func recoverWithKey(recoveryKey: String) async throws {
        try await run { try $0.recoverWithKey(recoveryKey: recoveryKey) }
    }

    public func ensureRecovery() async throws -> String? {
        try await run { try $0.ensureRecovery() }
    }

    public func resetRecovery(password: String) async throws -> String {
        try await run { try $0.resetRecovery(password: password) }
    }

    public func inviteUser(roomId: String, userId: String) async throws {
        try await run { try $0.inviteUser(roomId: roomId, userId: userId) }
    }

    public func roomInviter(roomId: String) async throws -> String? {
        try await run { try $0.roomInviter(roomId: roomId) }
    }

    public func account() async throws -> AccountDto {
        try await run { try $0.account() }
    }

    public func roomAvatarFull(roomId: String) async throws -> String? {
        try await run { try $0.roomAvatarFull(roomId: roomId) }
    }

    public func knownPeople() async throws -> [PersonDto] {
        try await run { try $0.knownPeople() }
    }

    public func roomCast(roomId: String) async throws -> RoomCast {
        try await run { try $0.roomCast(roomId: roomId) }
    }

    public func acknowledgement(
        roomId: String, addressee: String?, agentIds: [String],
        typingAgents: [String], turnInProgress: Bool
    ) async throws -> Acknowledgement? {
        try await run {
            try $0.acknowledgement(
                roomId: roomId, addressee: addressee, agentIds: agentIds,
                typingAgents: typingAgents, turnInProgress: turnInProgress)
        }
    }

    public func setHiddenEvents(eventIds: [String]) async {
        await run { $0.setHiddenEvents(eventIds: eventIds) }
    }

    /// A room's agent turn, whole — the core's record, kept for every room.
    public func turn(roomId: String) async -> TurnSnapshot? {
        await run { $0.turn(roomId: roomId) }
    }

    public func directRoomWith(userId: String) async throws -> String? {
        try await run { try $0.directRoomWith(userId: userId) }
    }

    public func roomInfo(roomId: String) async throws -> RoomInfoDto {
        try await run { try $0.roomInfo(roomId: roomId) }
    }

    public func markRoomRead(roomId: String) async throws {
        try await run { try $0.markRoomRead(roomId: roomId) }
    }

    // MARK: - Spaces

    public func spacesList() async throws -> [SpaceSummary] {
        try await run { try $0.spacesList() }
    }

    public func spaceSelect(spaceId: String?) async throws {
        try await run { try $0.spaceSelect(spaceId: spaceId) }
    }

    // MARK: - Timeline

    public func timelineSubscribe(roomId: String, sink: any CoreEventSink) async throws {
        try await run { try $0.timelineSubscribe(roomId: roomId, sink: sink) }
    }

    public func timelineResync() async throws -> TimelineSnapshot {
        try await run { try $0.timelineResync() }
    }

    public func timelinePaginateBack(roomId: String, count: UInt16) async throws -> Bool {
        try await run { try $0.timelinePaginateBack(roomId: roomId, count: count) }
    }

    // MARK: - Sending

    public func sendMessage(roomId: String, body: String, mentions: [String]) async throws {
        try await run { try $0.sendMessage(roomId: roomId, body: body, mentions: mentions) }
    }

    public func sendReply(roomId: String, body: String, inReplyTo: String) async throws {
        try await run { try $0.sendReply(roomId: roomId, body: body, inReplyTo: inReplyTo) }
    }

    public func setRoomNotifications(roomId: String, mode: NotificationMode) async throws {
        try await run { try $0.setRoomNotifications(roomId: roomId, mode: mode) }
    }

    public func setRoomPinned(roomId: String, pinned: Bool) async throws {
        try await run { try $0.setRoomPinned(roomId: roomId, pinned: pinned) }
    }

    public func markRoomReadFromList(roomId: String) async throws -> Bool {
        try await run { try $0.markRoomReadFromList(roomId: roomId) }
    }

    public func editMessage(roomId: String, eventId: String, body: String) async throws {
        try await run { try $0.editMessage(roomId: roomId, eventId: eventId, body: body) }
    }

    public func deleteMessage(roomId: String, eventId: String) async throws {
        try await run { try $0.deleteMessage(roomId: roomId, eventId: eventId) }
    }

    public func toggleReaction(roomId: String, eventId: String, key: String) async throws -> Bool {
        try await run { try $0.toggleReaction(roomId: roomId, eventId: eventId, key: key) }
    }

    /// Answer a superpipeline approval gate.
    ///
    /// `optionId` must be one of `approve`, `request_changes`, `reject`; the
    /// core refuses anything else before it reaches the room. `prompt` is the
    /// gate's question, not the finished sentence — the line left in the room
    /// is derived in Rust so this platform and Android cannot word the durable
    /// record differently.
    public func sendGateDecision(
        roomId: String, gateId: String, optionId: String, comment: String?,
        inReplyTo: String, prompt: String
    ) async throws {
        try await run {
            try $0.sendGateDecision(
                roomId: roomId, gateId: gateId, optionId: optionId, comment: comment,
                inReplyTo: inReplyTo, prompt: prompt)
        }
    }

    /// Answer a gate.v2. `gate` is the card's own `CustomEventDecision.gateV2`,
    /// handed back unchanged: the core checks the answer against it (offered,
    /// not withheld, a comment where one is needed) and copies its subject
    /// binding into the decision it sends. `chosenVariant` is the version
    /// picked on a gate that offers a choice of them (`gate.variants`): an
    /// approval must name one the core marked approvable, and `nil` on any
    /// other gate.
    public func sendGateDecisionV2(
        roomId: String, gate: GateV2Decision, optionId: String, chosenVariant: String?,
        comment: String?, inReplyTo: String
    ) async throws {
        try await run {
            try $0.sendGateDecisionV2(
                roomId: roomId, gate: gate, optionId: optionId, chosenVariant: chosenVariant,
                comment: comment, inReplyTo: inReplyTo)
        }
    }

    /// Answer a question.v2. `question` is the card's own
    /// `CustomEventDecision.questionV2`; `optionId` is one of its options
    /// (with `text` when that option asks for input), or `nil` for a
    /// free-text answer. The core refuses what the card should not have sent.
    public func sendQuestionAnswerV2(
        roomId: String, question: QuestionV2Decision, optionId: String?, text: String?,
        inReplyTo: String
    ) async throws {
        try await run {
            try $0.sendQuestionAnswerV2(
                roomId: roomId, question: question, optionId: optionId, text: text,
                inReplyTo: inReplyTo)
        }
    }

    /// Answer a manual-delivery follow-up: the live link as `text` for
    /// `record_live_url`, or `switch_to_automatic`. `delivery` is the card's
    /// own `CustomEventDecision.deliveryV2`.
    /// Pull a held approval back with the reader's `comment` saying why
    /// (`core::gate_release`). `inReplyTo` is the gate card's event.
    public func sendGatePullBack(roomId: String, gateId: String, comment: String, inReplyTo: String) async throws {
        try await run {
            try $0.sendGatePullBack(roomId: roomId, gateId: gateId, comment: comment, inReplyTo: inReplyTo)
        }
    }

    /// Override `checkName` on a card of overdue checks with the reader's
    /// `comment` saying why (`core::gate_checks`). `checks` is the card's own
    /// `CustomEventDecision.checksWaiting`; `inReplyTo` the card's event.
    public func sendCheckOverride(
        roomId: String, checks: ChecksWaitingDecision, checkName: String, comment: String,
        inReplyTo: String
    ) async throws {
        try await run {
            try $0.sendCheckOverride(
                roomId: roomId, checks: checks, checkName: checkName, comment: comment,
                inReplyTo: inReplyTo)
        }
    }

    public func sendDeliveryAnswerV2(
        roomId: String, delivery: GateV2Decision, optionId: String, text: String?,
        inReplyTo: String
    ) async throws {
        try await run {
            try $0.sendDeliveryAnswerV2(
                roomId: roomId, delivery: delivery, optionId: optionId, text: text,
                inReplyTo: inReplyTo)
        }
    }

    public func setTyping(roomId: String, typing: Bool) async throws {
        try await run { try $0.setTyping(roomId: roomId, typing: typing) }
    }

    // MARK: - Answers with no room open (NotificationAnswering)

    public func restoreSessionQuietly() async throws -> Bool {
        try await run { try $0.restoreSessionQuietly() }
    }

    public func sendPermissionAnswer(roomId: String, optionId: String) async throws {
        try await run { try $0.sendPermissionAnswer(roomId: roomId, optionId: optionId) }
    }

    /// Answer a harness permission.v2. `permission` is the card's own
    /// `CustomEventDecision.permissionV2`; the core refuses an option it did
    /// not offer and an allow it withheld, and copies the binding.
    public func sendPermissionAnswerV2(
        roomId: String, permission: PermissionV2Decision, optionId: String, inReplyTo: String
    ) async throws {
        try await run {
            try $0.sendPermissionAnswerV2(
                roomId: roomId, permission: permission, optionId: optionId, inReplyTo: inReplyTo)
        }
    }

    /// Answer a card waiting on a person (attention.v2). `attention` is the
    /// card's own `CustomEventDecision.attentionV2`; the core refuses an
    /// option it did not offer and a resume with no instruction or one over
    /// its limit, and copies the board, card and wait.
    public func sendAttentionAnswerV2(
        roomId: String, attention: AttentionV2Decision, optionId: String, text: String?,
        inReplyTo: String
    ) async throws {
        try await run {
            try $0.sendAttentionAnswerV2(
                roomId: roomId, attention: attention, optionId: optionId, text: text,
                inReplyTo: inReplyTo)
        }
    }

    public func sendGateDecisionTo(
        roomId: String, gateId: String, optionId: String, comment: String?,
        inReplyTo: String, prompt: String
    ) async throws {
        try await run {
            try $0.sendGateDecisionTo(
                roomId: roomId, gateId: gateId, optionId: optionId, comment: comment,
                inReplyTo: inReplyTo, prompt: prompt)
        }
    }

    public func sendGateDecisionV2To(
        roomId: String, gate: GateV2Decision, optionId: String, comment: String?,
        inReplyTo: String
    ) async throws {
        try await run {
            try $0.sendGateDecisionV2To(
                roomId: roomId, gate: gate, optionId: optionId, comment: comment,
                inReplyTo: inReplyTo)
        }
    }

    /// Reject a harness permission.v2 from a notification. `answers` is what
    /// the notification carried; the core checks it and sends what the card
    /// sends for that option.
    public func sendPermissionRejectV2To(
        roomId: String, answers: PermissionAnswersV2, inReplyTo: String
    ) async throws {
        try await run {
            try $0.sendPermissionRejectV2To(roomId: roomId, answers: answers, inReplyTo: inReplyTo)
        }
    }

    // MARK: - Media and attachments

    public func roomAvatar(roomId: String) async throws -> String? {
        try await run { try $0.roomAvatar(roomId: roomId) }
    }

    /// The agent behind an agent's room and its picture, for the fleet
    /// Live Activity's cache (`AgentAvatarCache`).
    public func agentAvatar(roomId: String) async throws -> AgentAvatar? {
        try await run { try $0.agentAvatar(roomId: roomId) }
    }

    public func memberAvatar(mxcUri: String) async throws -> String? {
        try await run { try $0.memberAvatar(mxcUri: mxcUri) }
    }

    public func mediaFetch(eventId: String) async throws -> String? {
        try await run { try $0.mediaFetch(eventId: eventId) }
    }

    public func mediaFile(eventId: String, cacheDir: String) async throws -> MediaFile? {
        try await run { try $0.mediaFile(eventId: eventId, cacheDir: cacheDir) }
    }

    public func mediaAudio(eventId: String, opusInCaf: Bool) async throws -> PlayableAudio? {
        try await run { try $0.mediaAudio(eventId: eventId, opusInCaf: opusInCaf) }
    }

    public func attachmentStagePath(roomId: String, path: String) async throws -> StagedFile {
        try await run { try $0.attachmentStagePath(roomId: roomId, path: path) }
    }

    public func attachmentSend(roomId: String, token: String, caption: String?) async throws -> AttachmentSendOutcome {
        try await run { try $0.attachmentSend(roomId: roomId, token: token, caption: caption) }
    }

    public func attachmentDiscard(token: String) async {
        await run { $0.attachmentDiscard(token: token) }
    }

    public func attachmentMarkVoice(roomId: String, token: String, durationMs: UInt64, waveform: [Float]) async throws {
        try await run {
            try $0.attachmentMarkVoice(roomId: roomId, token: token, durationMs: durationMs, waveform: waveform)
        }
    }

    // MARK: - Block and report (issue #60)

    public func ignoreUser(userId: String) async throws {
        try await run { try $0.ignoreUser(userId: userId) }
    }

    public func unignoreUser(userId: String) async throws {
        try await run { try $0.unignoreUser(userId: userId) }
    }

    public func accountLinkOrigin(accountsUrl: String?) async throws -> String? {
        try await run { try $0.accountLinkOrigin(accountsUrl: accountsUrl) }
    }

    public func accountLinkUrl(accountsUrl: String?) async throws -> String {
        try await run { try $0.accountLinkUrl(accountsUrl: accountsUrl) }
    }

    public func accountLinked(accountsUrl: String?) async throws -> Bool {
        try await run { try $0.accountLinked(accountsUrl: accountsUrl) }
    }

    public func ignoredUsers() async throws -> [RoomMemberDto] {
        try await run { try $0.ignoredUsers() }
    }

    public func reportEvent(roomId: String, eventId: String, reason: String) async throws {
        try await run { try $0.reportEvent(roomId: roomId, eventId: eventId, reason: reason) }
    }

    public func reportRoom(roomId: String, reason: String) async throws {
        try await run { try $0.reportRoom(roomId: roomId, reason: reason) }
    }

    public func reportUser(userId: String, reason: String) async throws {
        try await run { try $0.reportUser(userId: userId, reason: reason) }
    }

    // MARK: - Search

    public func searchMessages(term: String, roomId: String?) async throws -> [SearchResultDto] {
        try await run { try $0.searchMessages(term: term, roomId: roomId) }
    }

    // MARK: - Push (see Notifications/PushConfiguration.swift)

    public func unregisterPusher() async throws {
        try await run { try $0.unregisterPusher() }
    }

    public func syncPause() async {
        await run { $0.syncPause() }
    }

    public func syncResume() async {
        await run { $0.syncResume() }
    }

    // MARK: - Suspension (see Lifecycle/StoreGuard.swift)

    /// Stop sync and close the account's stores (`Core::suspend`). A failure
    /// has nothing to fall back on — the stores stay as they were — so it is
    /// not thrown at a caller that could only ignore it.
    public func suspendStores() async {
        _ = try? await run { try $0.suspend() }
    }

    /// Reopen the stores `suspendStores` closed (`Core::resume`). A store
    /// that did not reopen fails the calls that need it, each on its own.
    public func resumeStores() async {
        _ = try? await run { try $0.resume() }
    }

    public func registerPusher(registration: PushRegistration) async throws {
        try await run { try $0.registerPusher(registration: registration) }
    }

    // MARK: - The fleet Live Activity (see Notifications/LiveActivityTokens.swift)

    public func registerLiveActivityToken(gatewayUrl: String, token: LiveActivityToken) async throws {
        try await run { try $0.registerLiveActivityToken(gatewayUrl: gatewayUrl, token: token) }
    }

    public func unregisterLiveActivityToken(
        gatewayUrl: String, kind: LiveActivityTokenKind, activityId: String?
    ) async throws {
        try await run {
            try $0.unregisterLiveActivityToken(gatewayUrl: gatewayUrl, kind: kind, activityId: activityId)
        }
    }
}
