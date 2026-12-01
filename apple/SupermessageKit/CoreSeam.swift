import Foundation
import SupermessageFFI

// The seam that lets a store be built without the Rust core behind it.
//
// **Narrow on purpose, one protocol per consumer.** A single protocol over
// all of `CoreClient`'s surface was the obvious shape and is the wrong one.
// `CoreClient.swift`'s own comment is that *"nothing above this file holds a
// `Core` reference. That is the point — a view that could reach one could
// freeze the app from inside `body`."* Every call in it goes to a
// `DispatchQueue` rather than the cooperative pool, because they all block,
// and the failure mode of getting that wrong is a hang under load rather than
// a test failure. A wide protocol is an invitation to supply an
// implementation that forgets; a two-method protocol used by one cache is
// not.
//
// This is the shape the web side already has: `AvatarCacheDeps` and
// `RoomsStoreDeps` in `src/lib/stores/` are exactly this, which is what lets
// the frontend suite stub them. iOS never got the same treatment; this is
// that treatment.
//
// **Every requirement is `async`, and that is load-bearing rather than
// stylistic.** `CoreClient` is an actor, so its members are actor-isolated; a
// synchronous protocol requirement cannot be satisfied by an isolated method,
// and marking one `nonisolated` to fit would put a blocking call back on
// whatever thread called it. `async` is the only signature both a real client
// and a stub can honestly meet — a store wanting a synchronous accessor
// cannot have one through this seam.
//
// **Each protocol carries exactly what its consumer calls.** The grep that
// produced these lists is worth keeping runnable:
//
//     grep -oE "client\.[a-zA-Z]+" SupermessageKit/Stores/*.swift
//
// Two of `CoreClient`'s public methods appear in no protocol below, and it
// is not an oversight: `connectionState()` and `inviteUser(roomId:userId:)`
// have no callers anywhere in the Kit, the app, or the tests. Every other
// public method is in exactly one protocol, which is the arithmetic that says
// nothing was missed by accident.

// MARK: - What the stores call

/// `AvatarCache`, both of them — the room one and `forMembers`.
public protocol AvatarFetching: Sendable {
    func roomAvatar(roomId: String) async throws -> String?
    func memberAvatar(mxcUri: String) async throws -> String?
}

/// `MediaCache`.
public protocol MediaFetching: Sendable {
    func mediaFetch(eventId: String) async throws -> String?
}

/// `VoicePlayer`.
public protocol AudioFetching: Sendable {
    /// An audio message's file, ready for `AVAudioPlayer`. `opusInCaf` asks
    /// the core to remux an Ogg/Opus note into CAF, the only container
    /// AVFoundation plays Opus from.
    func mediaAudio(eventId: String, opusInCaf: Bool) async throws -> PlayableAudio?
}

extension AudioFetching {
    /// A seam with no audio behind it: every note fails to load, which is
    /// what a preview or a stub that never asked for audio should show.
    public func mediaAudio(eventId: String, opusInCaf: Bool) async throws -> PlayableAudio? { nil }
}

/// `MediaFiles`.
public protocol MediaFileFetching: Sendable {
    /// A media message's whole file, decrypted into `cacheDir`. `nil` when
    /// `eventId` is not a media message in the open room.
    func mediaFile(eventId: String, cacheDir: String) async throws -> MediaFile?
}

extension MediaFileFetching {
    /// A seam with no files behind it: nothing opens, which is what a preview
    /// or a stub that never asked for a file should show.
    public func mediaFile(eventId: String, cacheDir: String) async throws -> MediaFile? { nil }
}

/// `RoomsStore`.
public protocol RoomsSnapshotting: Sendable {
    func roomsSnapshot() async throws -> RoomsSnapshot
}

/// `SpacesStore`.
public protocol SpaceSelecting: Sendable {
    func spacesList() async throws -> [SpaceSummary]
    func spaceSelect(spaceId: String?) async throws
}

/// `StagedAttachment`.
public protocol AttachmentStaging: Sendable {
    func attachmentStagePath(roomId: String, path: String) async throws -> StagedFile
    /// `caption` travels in the same event as the file (MSC2530).
    ///
    /// Returns the core's outcome: a failure after the token was taken carries
    /// a fresh `restaged` file the chip can retry with. Throws only for a
    /// refusal before the token was taken.
    func attachmentSend(roomId: String, token: String, caption: String?) async throws -> AttachmentSendOutcome
    func attachmentDiscard(token: String) async
    /// Mark a staged recording as a voice message: its length and waveform.
    func attachmentMarkVoice(roomId: String, token: String, durationMs: UInt64, waveform: [Float]) async throws
}

extension AttachmentStaging {
    /// A seam that does not know voice messages sends recordings as plain
    /// audio files — what every seam did before voice messages existed.
    public func attachmentMarkVoice(roomId: String, token: String, durationMs: UInt64, waveform: [Float]) async throws {}
}

/// `LiveStore`: a room's turn record, asked of the core when the room opens.
public protocol TurnFetching: Sendable {
    func turn(roomId: String) async -> TurnSnapshot?
}

extension TurnFetching {
    /// A seam with no core behind it has no turns: a preview or a stub that
    /// never asked for one opens every room on a clean card.
    public func turn(roomId: String) async -> TurnSnapshot? { nil }
}

/// `TimelineStore`.
public protocol TimelineSubscribing: Sendable {
    func timelineSubscribe(roomId: String, sink: any CoreEventSink) async throws
    func timelineResync() async throws -> TimelineSnapshot
    func timelinePaginateBack(roomId: String, count: UInt16) async throws -> Bool
    func markRoomRead(roomId: String) async throws
}

// MARK: - What Session itself calls

// `Session` is the wide consumer — 23 of the 36 — so these are split by the
// panel that drives them rather than lumped. That split is not cosmetic: it
// is the decomposition route D would need. If `RoomInfoPanel` is ever
// refactored to take what it uses instead of the whole `Session`, the thing
// it should take is `RoomAdministering`, and it already exists.

/// Sign-in, restore and sign-out. `LoginView` and `Session.start()`.
public protocol SessionAuthenticating: Sendable {
    func login(
        homeserver: String, username: String, password: String, sink: any CoreEventSink
    ) async throws
    func restoreSession(sink: any CoreEventSink) async throws -> Bool
    func logout() async throws
}

/// OAuth 2.0 sign-in, offered beside password when the homeserver advertises
/// it. `LoginView`.
public protocol OAuthSigningIn: Sendable {
    /// How `homeserver` lets people sign in.
    func loginOptions(homeserver: String) async throws -> LoginOptions
    /// Registers with `homeserver`; the page to open and the scheme it
    /// redirects back on.
    func oauthLoginStart(homeserver: String) async throws -> OAuthStart
    /// Finishes with the URL the web authentication session came back with.
    func oauthLoginFinish(callbackUrl: String, sink: any CoreEventSink) async throws
    func oauthLoginAbort() async
    /// The homeserver refused this session: sign it in again with the
    /// client id it registered, keeping this device when the homeserver
    /// still has it. Aborted with `oauthLoginAbort`.
    func oauthReauthStart() async throws -> OAuthStart
    /// Finishes signing in again and restarts the streams on `sink`.
    func oauthReauthFinish(callbackUrl: String, sink: any CoreEventSink) async throws
        -> ReauthOutcome
}

/// A conformer without OAuth (a preview, a test double) offers password only.
extension OAuthSigningIn {
    public func loginOptions(homeserver: String) async throws -> LoginOptions {
        LoginOptions(password: true, oauth: false)
    }
    public func oauthLoginStart(homeserver: String) async throws -> OAuthStart {
        throw CancellationError()
    }
    public func oauthLoginFinish(callbackUrl: String, sink: any CoreEventSink) async throws {
        throw CancellationError()
    }
    public func oauthLoginAbort() async {}
    public func oauthReauthStart() async throws -> OAuthStart {
        throw CancellationError()
    }
    public func oauthReauthFinish(callbackUrl: String, sink: any CoreEventSink) async throws
        -> ReauthOutcome
    {
        throw CancellationError()
    }
}

/// Everything that puts something in a room. `ComposerView`, `TimelineView`.
public protocol MessageSending: Sendable {
    func sendMessage(roomId: String, body: String, mentions: [String]) async throws
    func sendReply(roomId: String, body: String, inReplyTo: String) async throws
    func editMessage(roomId: String, eventId: String, body: String) async throws
    func deleteMessage(roomId: String, eventId: String) async throws
    func toggleReaction(roomId: String, eventId: String, key: String) async throws -> Bool
    func sendGateDecision(
        roomId: String, gateId: String, optionId: String, comment: String?,
        inReplyTo: String, prompt: String
    ) async throws
    func sendGateDecisionV2(
        roomId: String, gate: GateV2Decision, optionId: String, chosenVariant: String?,
        comment: String?, inReplyTo: String
    ) async throws
    func sendQuestionAnswerV2(
        roomId: String, question: QuestionV2Decision, optionId: String?, text: String?,
        inReplyTo: String
    ) async throws
    func sendDeliveryAnswerV2(
        roomId: String, delivery: GateV2Decision, optionId: String, text: String?,
        inReplyTo: String
    ) async throws
    func sendGatePullBack(roomId: String, gateId: String, comment: String, inReplyTo: String) async throws
    func sendCheckOverride(
        roomId: String, checks: ChecksWaitingDecision, checkName: String, comment: String,
        inReplyTo: String
    ) async throws
    func setTyping(roomId: String, typing: Bool) async throws
}

/// Getting into and out of rooms. `NewRoomPanel`, `InvitationView`.
public protocol RoomMembership: Sendable {
    func joinRoom(roomId: String) async throws
    func joinRoomByAlias(aliasOrId: String) async throws -> String
    func leaveRoom(roomId: String) async throws
    func createRoom(name: String, invite: [String], isDirect: Bool) async throws -> String
    /// "enabled", "disabled", "incomplete" or "unknown" — see `RecoveryView`.
    func recoveryState() async throws -> String
    /// Returns the recovery key, once. Never store or log it.
    func enableRecovery() async throws -> String
    func recoverWithKey(recoveryKey: String) async throws
    /// The key to show once at sign-in, or nil when there was nothing to do.
    func ensureRecovery() async throws -> String?
    /// Destructive: replaces the identity and returns a new key.
    func resetRecovery(password: String) async throws -> String
    func directRoomWith(userId: String) async throws -> String?
    func roomInviter(roomId: String) async throws -> String?
}

/// Per-room settings and detail. `RoomInfoPanel`.
public protocol RoomAdministering: Sendable {
    func setRoomNotifications(roomId: String, mode: NotificationMode) async throws
    func setRoomPinned(roomId: String, pinned: Bool) async throws
    /// Mark a room read without opening it (the roster's swipe). Whether a
    /// receipt was sent.
    func markRoomReadFromList(roomId: String) async throws -> Bool
    func roomInfo(roomId: String) async throws -> RoomInfoDto
    func roomAvatarFull(roomId: String) async throws -> String?
}

/// Who exists and what was said. `AccountPanel`, `SearchPanel`.
public protocol AccountDirectory: Sendable {
    func account() async throws -> AccountDto
    func knownPeople() async throws -> [PersonDto]
    /// Who is in `roomId`, as the composer, typing line and dock need it.
    func roomCast(roomId: String) async throws -> RoomCast
    /// What the dock above the composer says, from the core's own focused
    /// timeline and its record of what this account sent. The host sends no
    /// rows. `nil` when the focused room is not `roomId`.
    func acknowledgement(
        roomId: String, addressee: String?, agentIds: [String],
        typingAgents: [String], turnInProgress: Bool
    ) async throws -> Acknowledgement?
    /// The events the reader hid on this device. The core groups the focused
    /// timeline as if they were absent and marks their rows `hidden`. The full
    /// set, pushed at sign-in and whenever it changes.
    func setHiddenEvents(eventIds: [String]) async
    func searchMessages(term: String, roomId: String?) async throws -> [SearchResultDto]
}

/// Answers sent with no room open: a notification's actions
/// (`NotificationAnswerer`), and `Session.answerPermission`.
///
/// Everything in `MessageSending` goes through the focused timeline and
/// fails unless its room is the one on screen. These go to the room
/// directly, need no sync, and return only once the homeserver has the
/// event — so "sent" means sent.
public protocol NotificationAnswering: Sendable {
    /// Restore the stored session **without starting sync**; `true` at once
    /// when one is already live. `false` when nothing is stored.
    func restoreSessionQuietly() async throws -> Bool
    func sendPermissionAnswer(roomId: String, optionId: String) async throws
    func sendGateDecisionTo(
        roomId: String, gateId: String, optionId: String, comment: String?,
        inReplyTo: String, prompt: String
    ) async throws
    /// A gate.v2's decision.v2, with no room open — a notification's
    /// `NotificationAnswer.gateV2`, whose `gate` the core rebuilt.
    func sendGateDecisionV2To(
        roomId: String, gate: GateV2Decision, optionId: String, comment: String?,
        inReplyTo: String
    ) async throws
    /// A harness permission.v2's bound answer, from its card — which needs
    /// no focused timeline, as `sendPermissionAnswer` does not.
    func sendPermissionAnswerV2(
        roomId: String, permission: PermissionV2Decision, optionId: String, inReplyTo: String
    ) async throws
    /// A harness permission.v2's bound reject, from a notification — its
    /// `NotificationAnswer.permissionRejectV2`, referencing the prose message
    /// that asked. Never an allow.
    func sendPermissionRejectV2To(
        roomId: String, answers: PermissionAnswersV2, inReplyTo: String
    ) async throws
    /// A card waiting on a person (attention.v2), answered from its card —
    /// which needs no focused timeline either.
    func sendAttentionAnswerV2(
        roomId: String, attention: AttentionV2Decision, optionId: String, text: String?,
        inReplyTo: String
    ) async throws
}

/// A conformer that predates gate.v2 notifications — a test double — answers
/// nothing with them, and says so, rather than failing to compile.
extension NotificationAnswering {
    public func sendGateDecisionV2To(
        roomId: String, gate: GateV2Decision, optionId: String, comment: String?,
        inReplyTo: String
    ) async throws {
        throw CancellationError()
    }

    public func sendPermissionAnswerV2(
        roomId: String, permission: PermissionV2Decision, optionId: String, inReplyTo: String
    ) async throws {
        throw CancellationError()
    }

    public func sendPermissionRejectV2To(
        roomId: String, answers: PermissionAnswersV2, inReplyTo: String
    ) async throws {
        throw CancellationError()
    }

    public func sendAttentionAnswerV2(
        roomId: String, attention: AttentionV2Decision, optionId: String, text: String?,
        inReplyTo: String
    ) async throws {
        throw CancellationError()
    }
}

/// Blocking and reporting (issue #60). `RoomInfoPanel`, `AccountPanel`,
/// `ReportSheet`, the message menu.
public protocol SafetyActions: Sendable {
    func ignoreUser(userId: String) async throws
    func unignoreUser(userId: String) async throws
    /// Everyone blocked, named by the core, each with `isIgnored` set.
    func ignoredUsers() async throws -> [RoomMemberDto]
    /// `reason` may be empty; the core refuses one over its limit.
    func reportEvent(roomId: String, eventId: String, reason: String) async throws
    func reportRoom(roomId: String, reason: String) async throws
    func reportUser(userId: String, reason: String) async throws
}

/// Linking this account to the person's Super Jackfruit account. `AccountPanel`.
public protocol AccountLinking: Sendable {
    /// The Accounts origin this account links to, or `nil`: then no row.
    func accountLinkOrigin(accountsUrl: String?) async throws -> String?
    /// The Accounts page with a fresh OpenID token in its fragment.
    func accountLinkUrl(accountsUrl: String?) async throws -> String
    /// Whether Accounts already has this account linked; `false` when it
    /// cannot say.
    func accountLinked(accountsUrl: String?) async throws -> Bool
}

/// A conformer without linking (a preview, a test double) has nothing to
/// link to, so the account screen shows no row for it.
extension AccountLinking {
    public func accountLinkOrigin(accountsUrl: String?) async throws -> String? { nil }
    public func accountLinkUrl(accountsUrl: String?) async throws -> String { throw CancellationError() }
    public func accountLinked(accountsUrl: String?) async throws -> Bool { false }
}

// MARK: - The composition Session takes

/// Everything a `Session` needs, which is everything above.
///
/// `Session` builds all seven of its client-backed stores in its initialiser,
/// so it is the one place that has to hold the union. Stating it as a
/// composition rather than one flat protocol is what keeps each store's
/// dependency honest: `MediaCache` takes `any MediaFetching` and cannot
/// reach a room list through it.
public typealias SessionClient = AvatarFetching & MediaFetching & MediaFileFetching & AudioFetching
    & RoomsSnapshotting
    & SpaceSelecting & AttachmentStaging & TimelineSubscribing & SessionAuthenticating
    & MessageSending & RoomMembership & RoomAdministering & AccountDirectory
    & NotificationAnswering & SafetyActions & TurnFetching & AccountLinking & OAuthSigningIn

// MARK: - The one real conformer

// Every method is already declared on `CoreClient` with these exact
// signatures, so each conformance is empty. That is the point: the seam adds
// no code to the path that talks to the core, and no branch to it either.
extension CoreClient: SessionClient {}
