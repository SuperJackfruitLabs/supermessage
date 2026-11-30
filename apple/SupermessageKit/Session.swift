import Foundation
import Observation
import SupermessageFFI

/// Everything the app has: the core, the pump, and the stores the screens read.
///
/// ## The one drain task
///
/// `start` and `signIn` each end by calling `beginDraining`, which spawns
/// **exactly one** task that consumes `pump.events` with `for await` and hands
/// each event to a store. That single consumer is the whole ordering
/// guarantee: `DiffEnvelope` carries a `seq`, and applying diffs out of order
/// corrupts the reader's view in a way that presents as a rendering bug. A
/// second consumer, or a task per event, breaks it.
///
/// The task lives as long as the stream. `EventPump.finish()` on logout ends
/// the `for await`, and the task with it.
@MainActor
@Observable
public final class Session {
    public enum Phase: Equatable {
        /// Before `start()` has answered.
        case starting
        case signedOut
        case signedIn
    }

    public private(set) var phase: Phase = .starting
    /// The last thing worth telling the reader about, or `nil`.
    public private(set) var failure: String?
    /// The homeserver refused this OAuth session and it waits for the reader
    /// to sign in again (`signInAgain`), or `nil`. The phase stays
    /// `.signedIn` meanwhile: nothing is signed out or deleted.
    public private(set) var reauth: ReauthPrompt?

    public let connection = ConnectionStore()
    public let rooms: RoomsStore
    public let spaces: SpacesStore
    public let avatars: AvatarCache
    /// Senders' faces, keyed by `mxc:` URI — see `AvatarCache.forMembers`.
    public let faces: AvatarCache
    public let media: MediaCache
    /// Received files on this device, for QuickLook and the share sheet.
    public let files: MediaFiles
    /// Plays voice notes and audio messages, one at a time.
    public let voice: VoicePlayer
    public let timeline: TimelineStore
    /// The open room's turn, mirrored from the core's record (`core::turns`).
    public let live: LiveStore
    public let typing = TypingStore()
    public let drafts = DraftStore()
    public let replies = ReplyTarget()
    public let edits = EditTarget()
    public let staged: StagedAttachment
    /// Who is blocked, and which messages were reported and hidden (#60).
    public let safety: SafetyStore

    private let client: any SessionClient
    private let pump = EventPump()
    private var drainTask: Task<Void, Never>?
    /// What keeps the App Group's stores closed while the app may be
    /// suspended (`StoreGuard`); `nil` in tests and previews, which have no
    /// stores to close.
    private let storeGuard: StoreGuard?

    /// `defaults` is where the safety store keeps reported-and-hidden messages
    /// across launches; `nil` (tests, previews) keeps them in memory.
    public init(
        client: any SessionClient, defaults: UserDefaults? = nil, storeGuard: StoreGuard? = nil
    ) {
        self.client = client
        self.storeGuard = storeGuard
        // Marking read from the roster — a swipe — is the core's call for a
        // room that is not open. `mark_room_read` (what opening a room makes)
        // refuses every room but the focused one, so the swipe cannot use it.
        rooms = RoomsStore(
            client: client,
            markRead: { [client] roomId in _ = try await client.markRoomReadFromList(roomId: roomId) })
        spaces = SpacesStore(client: client)
        avatars = AvatarCache(client: client)
        faces = AvatarCache.forMembers(client: client)
        media = MediaCache(client: client)
        files = MediaFiles(client: client)
        voice = VoicePlayer(client: client)
        timeline = TimelineStore(client: client, sink: pump)
        live = LiveStore(turns: client)
        staged = StagedAttachment(client: client)
        safety = SafetyStore(defaults: defaults)
        safety.hiddenEventsDidChange = { [weak self] _ in self?.pushHiddenEvents() }
    }

    /// The hidden set is per account: load the one of whoever just reached
    /// signed-in, and hand it to the core. When the account cannot be read
    /// nothing is hidden and nothing is saved.
    private func bindSafety(adoptLegacy: Bool) async {
        safety.bind(owner: await account()?.userId, adoptLegacy: adoptLegacy)
        pushHiddenEvents()
    }

    /// The last push of the hidden set; the next waits for it, so two quick
    /// reports reach the core in the order they were made (each push is the
    /// whole set, and a stale one landing last would unhide a row).
    @ObservationIgnored private var hiddenPush: Task<Void, Never>?

    /// Hand the core the events this device has hidden. At every sign-in (the
    /// core forgets the set when an account starts) and whenever it grows.
    private func pushHiddenEvents() {
        let ids = Array(safety.hiddenEvents)
        let previous = hiddenPush
        hiddenPush = Task { [client] in
            await previous?.value
            await client.setHiddenEvents(eventIds: ids)
        }
    }

    /// A session on the app's one core — the same one a notification action
    /// answers through (`CoreClient.shared`).
    public convenience init() {
        self.init(client: CoreClient.shared, defaults: .standard, storeGuard: .shared)
    }

#if DEBUG
    /// A session with no core behind it, for previews.
    ///
    /// **Why `phase` is a parameter and not something the preview sets
    /// afterwards.** It is `private(set)`, and deliberately so: the only
    /// things allowed to move it are `start()` and `signIn`, which is what
    /// stops a screen from declaring itself signed in. A preview needs a
    /// signed-in session without either of those having run, so it says which
    /// phase it wants at construction and nothing gains a public setter.
    ///
    /// **This does not call `start()`, and must not.** There is no core to
    /// restore from, and `.starting` is itself a state worth previewing —
    /// `RootView` shows a `ProgressView` in it, which is a real screen a
    /// reader sees on a cold launch and has never been looked at outside the
    /// app.
    ///
    /// `#if DEBUG`, so it is absent from a release build of the framework.
    /// `scripts/tests/test_ios_preview_leak.sh` is what proves that rather
    /// than trusting it.
    public convenience init(previewClient: any SessionClient, phase: Phase) {
        self.init(client: previewClient)
        self.phase = phase
    }
#endif

    /// Restore a stored session, if there is one.
    ///
    /// Credentials live in the iOS Data Protection keychain, which the core
    /// configures — this app never sees them.
    ///
    /// `presence` is where the app was launched. On screen, sync and the
    /// streams start at once. In the background — iOS launched the app to
    /// hand it a Live Activity token, run a widget's button or refresh the
    /// widgets, and connected a scene for it — the session is restored
    /// **quietly** (`BackgroundPolicy.restore`): the client only, enough to
    /// relay tokens and to answer, inside a `StoreGuard` hold that closes
    /// the stores again when it ends. The streams start when the app comes
    /// to the foreground (`scenePhaseChanged`). Build 40 started sync here
    /// and was killed 2.3 s later, suspended mid-write (`0xdead10cc`).
    @discardableResult
    public func start(presence: AppPresence = .foreground) async -> Bool {
        SessionHooks.willStart?(self)  // platform services attach (Notifications/)
        sceneActive = presence == .foreground
        do {
            prepareForNewSession()
            switch BackgroundPolicy.restore(in: presence) {
            case .withStreams:
                let restored = try await client.restoreSession(sink: pump)
                phase = restored ? .signedIn : .signedOut
                // Nothing restored means no account is signed in; whatever this
                // device remembered about one must not reach the next.
                if !restored {
                    safety.clearAll()
                    files.clear()
                }
                if restored {
                    await bindSafety(adoptLegacy: true)
                    beginDraining()
                    await load()
                }
                return restored
            case .quietly:
                let restored = try await holdingStores("Restoring the session") {
                    try await self.client.restoreSessionQuietly()
                }
                streamsDeferred = restored
                phase = restored ? .signedIn : .signedOut
                if !restored {
                    safety.clearAll()
                    files.clear()
                }
                if restored { await bindSafety(adoptLegacy: true) }
                // The reader opened the app while the restore ran: the
                // foreground's `scenePhaseChanged` found no session to start
                // then, so start it now.
                if restored, sceneActive { await startDeferredStreams() }
                return restored
            }
        } catch {
            // A failure to *restore* is not a failure to sign in: there may
            // simply be nothing stored. Either way the answer is the login
            // screen, and saying more than that would be guessing.
            phase = .signedOut
            // No account, so no account's files (a sign-out the app was
            // killed in the middle of left them).
            files.clear()
            return false
        }
    }

    /// Whether the session was restored quietly in a background launch and
    /// its sync and streams wait for the foreground.
    public private(set) var streamsDeferred = false

    /// Start what a quiet restore left for the foreground, on the client it
    /// built (`restore_and_start` reuses it and reopens its stores).
    private func startDeferredStreams() async {
        guard streamsDeferred else { return }
        streamsDeferred = false
        do {
            guard try await client.restoreSession(sink: pump) else {
                phase = .signedOut
                return
            }
            pushHiddenEvents()
            beginDraining()
            await load()
        } catch {
            // Tried again on the next foreground.
            streamsDeferred = true
        }
    }

    /// `work` under the store guard's hold, or plainly without one.
    private func holdingStores<T: Sendable>(
        _ name: String, _ work: @MainActor () async throws -> T
    ) async throws -> T {
        guard let storeGuard else { return try await work() }
        let result: Result<T, any Error> = await storeGuard.hold(name) {
            do { return .success(try await work()) } catch { return .failure(error) }
        }
        return try result.get()
    }

    public func signIn(homeserver: String, username: String, password: String) async {
        SessionHooks.willStart?(self)  // platform services attach (Notifications/)
        failure = nil
        do {
            prepareForNewSession()
            try await client.login(
                homeserver: homeserver, username: username, password: password, sink: pump)
            phase = .signedIn
            await bindSafety(adoptLegacy: false)
            beginDraining()
            await load()
            setUpRecoveryIfNeeded()
        } catch let error as FfiError {
            failure = ErrorPresenter.message(for: error)
        } catch {
            failure = "Couldn't sign in."
        }
    }

    /// How `homeserver` lets people sign in: password always, OAuth when it
    /// advertises it. Password alone when the homeserver cannot be asked.
    public func loginOptions(homeserver: String) async -> LoginOptions {
        (try? await client.loginOptions(homeserver: homeserver))
            ?? LoginOptions(password: true, oauth: false)
    }

    /// Signs in with OAuth 2.0 through the homeserver's own page.
    ///
    /// `authenticate` is the platform's web authentication session — the
    /// view's `webAuthenticationSession`, since this layer imports no
    /// SwiftUI: it opens the page and returns the URL the browser was sent
    /// back to on `callbackScheme`. Cancelling it ends the attempt quietly.
    public func signInWithOAuth(
        homeserver: String,
        authenticate: (_ page: URL, _ callbackScheme: String) async throws -> URL
    ) async {
        SessionHooks.willStart?(self)  // platform services attach (Notifications/)
        failure = nil
        do {
            let start = try await client.oauthLoginStart(homeserver: homeserver)
            guard let page = URL(string: start.url) else {
                await client.oauthLoginAbort()
                failure = "The homeserver sent something this app didn't understand."
                return
            }
            let callback: URL
            do {
                callback = try await authenticate(page, start.callbackScheme)
            } catch {
                // Closed or cancelled: not a failure worth a message.
                await client.oauthLoginAbort()
                return
            }
            prepareForNewSession()
            try await client.oauthLoginFinish(callbackUrl: callback.absoluteString, sink: pump)
            phase = .signedIn
            await bindSafety(adoptLegacy: false)
            beginDraining()
            await load()
            setUpRecoveryIfNeeded()
        } catch let error as FfiError {
            if case .Auth = error {
                failure = "Sign-in was not completed."
            } else {
                failure = ErrorPresenter.message(for: error)
            }
        } catch {
            failure = "Couldn't sign in."
        }
    }

    /// Signs this session in again after the homeserver refused it
    /// (`reauth`), through the homeserver's own page, as `signInWithOAuth`
    /// does. The core keeps this device when the homeserver still has it,
    /// so its keys and history stay; otherwise it makes a new one.
    ///
    /// The streams restart on the new tokens, so the stores take them as at
    /// a sign-in: the room list is seeded again rather than carried across
    /// a sequence the core restarted. A new device starts its stores afresh.
    public func signInAgain(
        authenticate: (_ page: URL, _ callbackScheme: String) async throws -> URL
    ) async {
        guard reauth != nil else { return }
        reauth?.problem = nil
        do {
            let start = try await client.oauthReauthStart()
            guard let page = URL(string: start.url) else {
                await client.oauthLoginAbort()
                reauth?.problem = "The homeserver sent something this app didn't understand."
                return
            }
            let callback: URL
            do {
                callback = try await authenticate(page, start.callbackScheme)
            } catch {
                // Closed or cancelled: the prompt stays, with nothing to add.
                await client.oauthLoginAbort()
                return
            }
            // The core restarts the streams on this sink as it finishes, so
            // the drain ends first and the pump is fresh before it does.
            pump.finish()
            drainTask?.cancel()
            drainTask = nil
            rooms.clear()
            prepareForNewSession()
            let outcome: ReauthOutcome
            do {
                outcome = try await client.oauthReauthFinish(
                    callbackUrl: callback.absoluteString, sink: pump)
            } catch {
                beginDraining()
                await load()
                throw error
            }
            if outcome == .newDevice { forgetOldDevice() }
            reauth = ReauthPrompt.after(outcome)
            beginDraining()
            await load()
            if outcome == .newDevice { setUpRecoveryIfNeeded() }
        } catch let error as FfiError {
            if case .Auth(let message) = error, message.hasPrefix("Sign in as") {
                reauth?.problem = message
            } else if case .Auth = error {
                reauth?.problem = "Sign-in was not completed."
            } else {
                reauth?.problem = ErrorPresenter.message(for: error)
            }
        } catch {
            reauth?.problem = "Couldn't sign in."
        }
    }

    /// What the old device's stores were showing: a new device starts its
    /// own, and the open room's timeline belonged to the old client.
    private func forgetOldDevice() {
        timeline.clear()
        timeline.resume()
        live.clear()
        typing.focus(nil)
        spaces.clear()
        avatars.clear()
        faces.clear()
    }

    /// Send what is in the composer: the text, the attachment, or both.
    ///
    /// The order and its failure rules are `Outbox`'s: the attachment first,
    /// and the text only if the attachment went, so a caption never arrives
    /// without its picture. Mentions are the core's — `collectMentions`
    /// produces the `m.mentions` an agent reads to decide a message in a room
    /// full of agents was addressed to it, and this app must not have a second
    /// opinion about that. `members` is who *could* be addressed: the room's
    /// people, as the composer's `@` picker offered them. With none, nobody is.
    public func send(
        text: String, in roomId: String, mentioning members: [Mentionable] = []
    ) async -> SendResult {
        let result = await Outbox.send(
            text: text, in: roomId, mentioning: members, staged: staged, replies: replies,
            client: client)
        if result.delivered {
            await setTyping(false, in: roomId)
        }
        return result
    }

    /// Tell the room whether this account is typing.
    ///
    /// Failures are swallowed: a typing notice nobody saw is not worth an
    /// alert, and the composer is the last place to interrupt someone.
    public func setTyping(_ typing: Bool, in roomId: String) async {
        try? await client.setTyping(roomId: roomId, typing: typing)
    }

    /// Foreground and background.
    ///
    /// **The one thing iOS needs that desktop never did.** A suspended app
    /// loses its sockets, and the `sm://` channels only speak when something
    /// *changes* — so a store that came back to a quiet account would sit
    /// empty until the next message, which in these rooms can be hours. This
    /// is exactly what `seed()` was written for, after a webview reload left
    /// the desktop roster empty with a perfectly healthy core behind it.
    /// Whether a scene is in the foreground, as `scenePhaseChanged` (or a
    /// launch's `start`) last heard.
    private var sceneActive = true

    /// Sync stops whenever the app leaves the screen, and not here: the
    /// `StoreGuard` does it, closing the stores with it
    /// (`Session::suspend`), inside a background task, on
    /// `didEnterBackground`. The app's encryption sync holds the stores'
    /// cross-process lock across each long poll, and its writes hold
    /// SQLite's locks in the App Group — the first keeps the Notification
    /// Service Extension waiting, the second gets the app killed when iOS
    /// suspends it (`0xdead10cc`). Coming back, this starts it again: the
    /// streams a background launch deferred, or the sync the guard stopped
    /// (`syncResume`, which reopens the stores first, in the core).
    public func scenePhaseChanged(to active: Bool) async {
        sceneActive = active
        guard phase == .signedIn else { return }
        if active {
            if streamsDeferred {
                await startDeferredStreams()
            } else if let pausing = client as? any SyncPausing {
                await pausing.syncResume()
            }
            await rooms.seed()
            await timeline.seed()
            await spaces.refresh()
        } else if let roomId = timeline.roomId {
            // Leaving a typing notice on when the app goes away tells the room
            // someone is writing who is not even looking at it.
            await setTyping(false, in: roomId)
        }
    }

    /// Catch up for a background refresh (`BGAppRefreshTask`): run sync for
    /// `duration` — starting the streams if a background launch deferred
    /// them — and read the roster before and after.
    ///
    /// **The caller holds the stores** (`StoreGuard.hold`): it is what keeps
    /// the app awake for this and closes the stores, stopping sync, when it
    /// ends — unless the reader brought the app forward meanwhile. Short on
    /// purpose: while sync runs it holds the stores' lock, and a push
    /// arriving then waits for it in the Notification Service Extension.
    /// Returns whether there was a signed-in session to catch up.
    @discardableResult
    public func catchUpInBackground(for duration: Duration) async -> Bool {
        guard phase == .signedIn else { return false }
        if streamsDeferred {
            await startDeferredStreams()
        } else if let pausing = client as? any SyncPausing {
            await pausing.syncResume()
        }
        await rooms.seed()
        try? await Task.sleep(for: duration)
        await rooms.seed()
        return true
    }

    /// Told when a decision is answered from its card in the room and the
    /// answer landed: `(roomId, eventId, optionId)`. The platform marks the
    /// widgets' copy sent, so a widget stops offering a gate the reader just
    /// approved in the app. Only gates: a permission's answer is a message,
    /// which the widgets read back from the room (`widget::apply_timeline`).
    public var decisionAnswered: (@MainActor (String, String, String) -> Void)?

    /// The commands the panels drive.
    ///
    /// Each returns a message on refusal rather than throwing, because a panel
    /// shows the failure inline rather than propagating it — the reader is in
    /// the middle of something and an alert would take the room away.

    public func joinRoom(_ roomId: String) async -> String? {
        await refusal { try await client.joinRoom(roomId: roomId) }
    }

    public func leaveRoom(_ roomId: String) async -> String? {
        await refusal { try await client.leaveRoom(roomId: roomId) }
    }

    // MARK: - Block and report (issue #60)
    //
    // Each returns a message on refusal, like `joinRoom` above, because the
    // sheet or panel that asked shows it inline.

    /// Block someone — a person or an agent. Their messages stop reaching this
    /// account everywhere; an agent keeps running.
    public func block(_ userId: String) async -> String? {
        let refused = await safetyRefusal { try await client.ignoreUser(userId: userId) }
        if refused == nil { safety.noteBlocked(userId) }
        return refused
    }

    public func unblock(_ userId: String) async -> String? {
        let refused = await safetyRefusal { try await client.unignoreUser(userId: userId) }
        if refused == nil { safety.noteUnblocked(userId) }
        return refused
    }

    /// Everyone blocked, named by the core. Empty when it cannot be read — the
    /// account screen then shows no list rather than an error about a list.
    public func blockedUsers() async -> [RoomMemberDto] {
        (try? await client.ignoredUsers()) ?? []
    }

    /// Send a report, then hide the message and block the sender if asked.
    ///
    /// The order is the point. The report goes first and alone decides
    /// success: a message is hidden only once the homeserver has it, so a
    /// failed report never leaves the reader believing something was sent.
    /// Blocking afterwards is a second, separate request; if it fails the
    /// report still stands, and the refusal says which half did not happen.
    public func report(_ subject: ReportSubject, reason: String, alsoBlock: Bool) async -> String? {
        let generation = safety.generation
        let refused: String? = await safetyRefusal {
            switch subject {
            case let .message(roomId, eventId, _, _, _):
                try await client.reportEvent(roomId: roomId, eventId: eventId, reason: reason)
            case let .room(roomId, _):
                try await client.reportRoom(roomId: roomId, reason: reason)
            case let .user(userId, _, _):
                try await client.reportUser(userId: userId, reason: reason)
            }
        }
        if let refused { return refused }
        if case let .message(_, eventId, _, _, _) = subject {
            safety.hide(eventId: eventId, generation: generation)
        }
        if alsoBlock, let target = subject.blockable, !safety.isBlocked(target.userId) {
            if let blockRefused = await block(target.userId) {
                return "Reported, but blocking didn't work: \(blockRefused)"
            }
        }
        return nil
    }

    private func safetyRefusal(_ body: () async throws -> Void) async -> String? {
        do {
            try await body()
            return nil
        } catch let error as FfiError {
            return ErrorPresenter.message(for: error)
        } catch {
            return "That didn't work."
        }
    }

    /// Add or remove one of this account's reactions.
    ///
    /// Takes the **event** id: a reaction is an `m.annotation` pointing at an
    /// event, and a message the server has not acknowledged has none. The
    /// affordance is hidden in that state (`canReplyOrReact`), so `nil` here
    /// means something raced, and doing nothing is the honest answer rather
    /// than sending against an id the homeserver never issued.
    public func toggleReaction(_ eventId: String?, key: String, in roomId: String) async {
        guard let eventId else { return }
        _ = try? await client.toggleReaction(roomId: roomId, eventId: eventId, key: key)
    }

    /// Answer a superpipeline approval gate.
    ///
    /// Takes the **event** id for the same reason `toggleReaction` does: the
    /// decision references the gate event, and a gate the homeserver has not
    /// acknowledged has no id to reference. `nil` means something raced, and
    /// doing nothing is the honest answer — an approval sent against an id the
    /// homeserver never issued would resolve nothing while looking like it had.
    ///
    /// Returns whether it landed, so the card can stay answerable rather than
    /// leaving a reader believing they approved something.
    @discardableResult
    public func answerGate(
        _ eventId: String?, gateId: String, optionId: String, comment: String?,
        prompt: String, in roomId: String
    ) async -> Bool {
        guard let eventId else { return false }
        do {
            try await client.sendGateDecision(
                roomId: roomId, gateId: gateId, optionId: optionId, comment: comment,
                inReplyTo: eventId, prompt: prompt)
            decisionAnswered?(roomId, eventId, optionId)
            return true
        } catch {
            return false
        }
    }

    /// Answer a gate.v2 from its card.
    ///
    /// `gate` is the card's `CustomEventDecision.gateV2`, handed back as the
    /// core drew it: the core checks the answer against what the reader was
    /// shown and binds it to the subject they saw. Same contract as
    /// `answerGate` otherwise — the event id, and a result that says whether
    /// it landed. `chosenVariant` is the version picked on a gate that offers
    /// a choice of them; an approval of such a gate is refused without one.
    @discardableResult
    public func answerGateV2(
        _ eventId: String?, gate: GateV2Decision, optionId: String,
        chosenVariant: String? = nil, comment: String?, in roomId: String
    ) async -> Bool {
        guard let eventId else { return false }
        do {
            try await client.sendGateDecisionV2(
                roomId: roomId, gate: gate, optionId: optionId, chosenVariant: chosenVariant,
                comment: comment, inReplyTo: eventId)
            decisionAnswered?(roomId, eventId, optionId)
            return true
        } catch {
            return false
        }
    }

    /// Pull a held approval back (`core::gate_release`) with the reader's
    /// `comment`. superpipeline judges whether the reader may, and the hub
    /// says so in the room. False when it could not be sent.
    @discardableResult
    public func pullBackGate(
        _ eventId: String?, gateId: String, comment: String, in roomId: String
    ) async -> Bool {
        guard let eventId else { return false }
        do {
            try await client.sendGatePullBack(
                roomId: roomId, gateId: gateId, comment: comment, inReplyTo: eventId)
            return true
        } catch {
            return false
        }
    }

    /// Override a check on a card of overdue checks (`core::gate_checks`)
    /// with the reader's `comment`. superpipeline judges whether the reader
    /// may — a workspace owner or admin — and the hub says so in the room.
    /// False when it could not be sent.
    @discardableResult
    public func overrideCheck(
        _ eventId: String?, checks: ChecksWaitingDecision, checkName: String, comment: String,
        in roomId: String
    ) async -> Bool {
        guard let eventId else { return false }
        do {
            try await client.sendCheckOverride(
                roomId: roomId, checks: checks, checkName: checkName, comment: comment,
                inReplyTo: eventId)
            return true
        } catch {
            return false
        }
    }

    /// Answer a question.v2 from its card. `optionId` `nil` answers a
    /// free-text question with `text`; otherwise `text` is the chosen
    /// option's input, when it asks for one. Same contract as `answerGateV2`.
    @discardableResult
    public func answerQuestionV2(
        _ eventId: String?, question: QuestionV2Decision, optionId: String?, text: String?,
        in roomId: String
    ) async -> Bool {
        guard let eventId else { return false }
        do {
            try await client.sendQuestionAnswerV2(
                roomId: roomId, question: question, optionId: optionId, text: text,
                inReplyTo: eventId)
            decisionAnswered?(roomId, eventId, optionId ?? "")
            return true
        } catch {
            return false
        }
    }

    /// Answer a manual-delivery follow-up from its card: the live link as
    /// `text`, or `switch_to_automatic`. Same contract as `answerGateV2`.
    @discardableResult
    public func answerDeliveryV2(
        _ eventId: String?, delivery: GateV2Decision, optionId: String, text: String?,
        in roomId: String
    ) async -> Bool {
        guard let eventId else { return false }
        do {
            try await client.sendDeliveryAnswerV2(
                roomId: roomId, delivery: delivery, optionId: optionId, text: text,
                inReplyTo: eventId)
            decisionAnswered?(roomId, eventId, optionId)
            return true
        } catch {
            return false
        }
    }

    /// Rewrite a message this account sent.
    ///
    /// Takes the **event** id for the same reason `toggleReaction` does: an
    /// edit is a relation pointing at an event, and a message the homeserver
    /// has not acknowledged has none.
    ///
    /// Returns whether it landed, so a caller can leave the reader's text in
    /// the composer rather than discarding it into a failure.
    @discardableResult
    public func edit(_ eventId: String?, body: String, in roomId: String) async -> Bool {
        guard let eventId else { return false }
        do {
            try await client.editMessage(roomId: roomId, eventId: eventId, body: body)
            return true
        } catch {
            return false
        }
    }

    /// Delete a message. A Matrix redaction: permanent, and visible to
    /// everyone in the room.
    @discardableResult
    public func delete(_ eventId: String?, in roomId: String) async -> Bool {
        guard let eventId else { return false }
        do {
            try await client.deleteMessage(roomId: roomId, eventId: eventId)
            return true
        } catch {
            return false
        }
    }

    /// Set how loudly a room may interrupt.
    ///
    /// `.default` unsets this room's own rule rather than writing today's
    /// account default into it — see `Session::set_room_notification_mode`.
    /// Returns whether it landed, so a control can put itself back rather
    /// than showing a setting the homeserver never accepted.
    @discardableResult
    public func setNotifications(_ mode: NotificationMode, in roomId: String) async -> Bool {
        do {
            try await client.setRoomNotifications(roomId: roomId, mode: mode)
            return true
        } catch {
            return false
        }
    }

    /// Pin or unpin a room. The `m.favourite` tag, so it travels to other
    /// clients rather than living only on this phone.
    @discardableResult
    public func setPinned(_ pinned: Bool, in roomId: String) async -> Bool {
        do {
            try await client.setRoomPinned(roomId: roomId, pinned: pinned)
            return true
        } catch {
            return false
        }
    }

    /// Who invited this account to `roomId`, or `nil`.
    public func inviter(of roomId: String) async -> String? {
        (try? await client.roomInviter(roomId: roomId)) ?? nil
    }

    /// Who this app is signed in as, and where.
    public func account() async -> AccountDto? {
        try? await client.account()
    }

    /// The Super Jackfruit Accounts this account links to, or `nil` when there
    /// is none — then the account screen shows no link row.
    public func accountLinkOrigin(accountsURL: String) async -> String? {
        (try? await client.accountLinkOrigin(accountsUrl: AccountLink.override(accountsURL))) ?? nil
    }

    /// Whether this account is already linked to its Super Jackfruit account.
    /// `false` on any doubt, so the screen keeps offering the link. Asked each
    /// time the screen opens; nothing is kept.
    public func accountLinked(accountsURL: String) async -> Bool {
        (try? await client.accountLinked(accountsUrl: AccountLink.override(accountsURL))) ?? false
    }

    /// The Accounts page to open in a web authentication session. Its fragment
    /// carries a fresh OpenID token: never log or keep this URL. Throws with the
    /// words to show when the homeserver issues no token.
    public func accountLinkURL(accountsURL: String) async throws -> URL {
        let raw: String
        do {
            raw = try await client.accountLinkUrl(accountsUrl: AccountLink.override(accountsURL))
        } catch let error as FfiError {
            throw AccountLinkFailure(message: ErrorPresenter.message(for: error))
        }
        guard let url = URL(string: raw) else { throw AccountLinkFailure(message: "That didn't work.") }
        return url
    }

    public func roomInfo(_ roomId: String) async throws -> RoomInfoDto {
        try await client.roomInfo(roomId: roomId)
    }

    /// Search for `term`, in `roomId` when one is given and across every room
    /// this account can see otherwise.
    ///
    /// Unlike most of this file's read paths, a failure here is not
    /// swallowed — the same contract `roomInfo` above already keeps. A
    /// homeserver error, an expired token or a dropped connection must not
    /// render as "no results": it is `SearchPanel`, not this function, that
    /// can tell a reader apart from an empty list, and it does, by catching
    /// this and mapping it through `ErrorPresenter` into `SearchState.failed`.
    public func search(_ term: String, in roomId: String? = nil) async throws -> [SearchResultDto] {
        try await client.searchMessages(term: term, roomId: roomId)
    }

    public enum Outcome {
        case success(String)
        case failure(String)
    }

    /// A room's avatar at its original size, for looking at the picture.
    ///
    /// Not the roster's cache: that holds a 96px thumbnail, which is right
    /// for a circle in a list and four times too small the moment someone
    /// opens it. Fetched on demand, and the SDK's media store means opening
    /// the same picture twice hits the network once.
    public func fullAvatar(of roomId: String) async -> String? {
        (try? await client.roomAvatarFull(roomId: roomId)) ?? nil
    }

    /// Everyone this account shares a room with, agents first.
    public func people() async -> [PersonDto] {
        (try? await client.knownPeople()) ?? []
    }

    /// Who is in `roomId`, as the core works it out; `nil` when it could not.
    public func roomCast(_ roomId: String) async -> RoomCast? {
        try? await client.roomCast(roomId: roomId)
    }

    /// What the dock above the composer says for `roomId`, from the core's own
    /// timeline rows and its own record of what this account has sent. No rows
    /// cross. `nil` when there is nothing to say, when the focused room is not
    /// `roomId`, or when the core could not answer.
    public func acknowledgement(
        in roomId: String, addressee: String?, agentIds: [String],
        typingAgents: [String], turnInProgress: Bool
    ) async -> Acknowledgement? {
        try? await client.acknowledgement(
            roomId: roomId, addressee: addressee, agentIds: agentIds,
            typingAgents: typingAgents, turnInProgress: turnInProgress)
    }

    /// Open the conversation with `person`, creating it only if there is not
    /// one already.
    ///
    /// Reusing an existing one-to-one is the whole point: tapping an agent's
    /// name twice should return the reader to the conversation they had, not
    /// leave a roster of identically named rooms with the history scattered
    /// between them.
    /// The conversation this account already has with `person`, if any.
    ///
    /// Asked on its own by a screen that has something to say before a new
    /// room is made (`NewRoomPanel`'s unencrypted-room notice): an existing
    /// conversation is opened without it.
    public func existingConversation(with person: PersonDto) async -> String? {
        try? await client.directRoomWith(userId: person.userId)
    }

    public func openConversation(with person: PersonDto) async -> Outcome {
        if let roomId = try? await client.directRoomWith(userId: person.userId) {
            return .success(roomId)
        }
        return await createRoom(name: person.name, invite: [person.userId])
    }

    public func createRoom(name: String, invite: [String]) async -> Outcome {
        do {
            let roomId = try await client.createRoom(
                name: name, invite: invite, isDirect: !invite.isEmpty)
            await load()
            return .success(roomId)
        } catch let error as FfiError {
            return .failure(ErrorPresenter.message(for: error))
        } catch {
            return .failure("Couldn't create that room.")
        }
    }

    public func joinByAlias(_ aliasOrId: String) async -> Outcome {
        do {
            let roomId = try await client.joinRoomByAlias(aliasOrId: aliasOrId)
            await load()
            return .success(roomId)
        } catch let error as FfiError {
            return .failure(ErrorPresenter.message(for: error))
        } catch {
            return .failure("Couldn't join that room.")
        }
    }

    private func refusal(_ body: () async throws -> Void) async -> String? {
        do {
            try await body()
            await load()
            return nil
        } catch let error as FfiError {
            return ErrorPresenter.message(for: error)
        } catch {
            return "That didn't work."
        }
    }

    /// Open a room: the timeline subscribes, and the transient stores are
    /// re-pointed so nothing from the last room survives the switch.
    public func open(roomId: String) async {
        await live.focus(roomId)
        typing.focus(roomId)
        await timeline.subscribeTo(roomId)
    }

    /// Ask for the state the channels will not volunteer.
    ///
    /// The diff channels only speak when something *changes*, so a store built
    /// after the core has already emitted its opening state would sit empty
    /// until the next message — minutes, in a quiet account. Seeding is how it
    /// asks. See `GapSync.seed()`.
    private func load() async {
        await rooms.seed()
        await spaces.refresh()
    }

    // MARK: - Notification hooks (P1, P2 — see Notifications/)
    //
    // Kept apart from the send path above on purpose: these are what a
    // notification action and the APNs token reach, and neither may change
    // how the composer sends.

    /// Answer an AgentPod permission request with one of its options.
    ///
    /// A **plain message** carrying the option's name, exactly as the desktop
    /// answers one (`decisionReply.ts`) and as Element would: the hub's
    /// matcher reads the room, and a permission request has no gate to
    /// resolve. Returns whether it landed.
    ///
    /// Sent to the room directly (`sendPermissionAnswer`), not through the
    /// focused timeline the composer uses. That path failed unless the room
    /// was the one open, and it only queued the message, so "landed" meant
    /// "queued". This one awaits the homeserver, so the card keeps offering
    /// the choice when the answer did not arrive; the answer shows in the
    /// timeline when it syncs back, a moment later, rather than as a local
    /// echo first.
    @discardableResult
    public func answerPermission(optionId: String, in roomId: String) async -> Bool {
        guard phase == .signedIn else { return false }
        do {
            try await client.sendPermissionAnswer(roomId: roomId, optionId: optionId)
            return true
        } catch {
            return false
        }
    }

    /// Answer a harness permission.v2 from its card: the bound
    /// `dev.agentpod.permission.answer.v2` referencing the permission's
    /// prose message. Same contract as `answerQuestionV2`; sent to the room
    /// directly, as `answerPermission` is.
    @discardableResult
    public func answerPermissionV2(
        _ eventId: String?, permission: PermissionV2Decision, optionId: String,
        in roomId: String
    ) async -> Bool {
        guard phase == .signedIn, let eventId else { return false }
        do {
            try await client.sendPermissionAnswerV2(
                roomId: roomId, permission: permission, optionId: optionId, inReplyTo: eventId)
            decisionAnswered?(roomId, eventId, optionId)
            return true
        } catch {
            return false
        }
    }

    /// Answer a card waiting on a person (attention.v2) from its card: the
    /// `dev.superpipeline.attention.answer.v2` naming the wait, with a
    /// resume's instruction as `text`, referencing the card's prose message.
    /// Same contract as `answerPermissionV2`.
    @discardableResult
    public func answerAttentionV2(
        _ eventId: String?, attention: AttentionV2Decision, optionId: String, text: String?,
        in roomId: String
    ) async -> Bool {
        guard phase == .signedIn, let eventId else { return false }
        do {
            try await client.sendAttentionAnswerV2(
                roomId: roomId, attention: attention, optionId: optionId, text: text,
                inReplyTo: eventId)
            decisionAnswered?(roomId, eventId, optionId)
            return true
        } catch {
            return false
        }
    }

    /// Register this device's APNs pusher. Returns whether it landed; `false`
    /// also when the client behind this session cannot register one.
    @discardableResult
    public func registerPusher(_ registration: PushRegistration) async -> Bool {
        guard phase == .signedIn, let pushes = client as? any PushRegistering else { return false }
        do {
            try await pushes.registerPusher(registration: registration)
            return true
        } catch {
            return false
        }
    }

    /// The core's calls that hand the fleet Live Activity's tokens to the
    /// hub, or `nil` when the client behind this session cannot make them.
    public var liveActivityTokenClient: (any LiveActivityTokenRegistering)? {
        client as? any LiveActivityTokenRegistering
    }

    /// The core's call that fetches an agent room's agent and picture, for
    /// the fleet Live Activity's avatars, or `nil` when the client behind
    /// this session cannot make it.
    public var agentAvatarClient: (any AgentAvatarFetching)? {
        client as? any AgentAvatarFetching
    }

    /// A room's notification setting, or `nil` when it cannot be read.
    public func notificationMode(of roomId: String) async -> NotificationMode? {
        try? await client.roomInfo(roomId: roomId).notifications
    }

    // MARK: - Encryption recovery
    //
    // Thin pass-throughs: the decisions all live in the core, and a screen that
    // has to interpret them would be a second place to get them wrong.

    /// "enabled", "disabled", "incomplete" or "unknown".
    public func recoveryState() async throws -> String {
        try await client.recoveryState()
    }

    /// Turn recovery on and return the key, once. Never store or log it.
    public func enableRecovery() async throws -> String {
        try await client.enableRecovery()
    }

    /// Use a recovery key on this device.
    public func recoverWithKey(_ key: String) async throws {
        try await client.recoverWithKey(recoveryKey: key)
    }

    /// A key just generated at sign-in, waiting to be shown once.
    ///
    /// Non-nil for exactly as long as it takes the reader to write it down:
    /// the screen that shows it calls ``clearNewRecoveryKey()`` on dismissal
    /// and nothing else keeps a copy.
    public private(set) var newRecoveryKey: String?

    /// Forget the key once it has been shown.
    public func clearNewRecoveryKey() { newRecoveryKey = nil }

    /// Generate a recovery key at sign-in when the account has none.
    ///
    /// Deliberately not awaited by ``signIn(homeserver:username:password:)``:
    /// the answer depends on the first sync, and a sign-in that sat waiting
    /// for it would look broken. The key surfaces a moment later instead.
    ///
    /// A failure is silent by design. This is an improvement offered on the
    /// user's behalf, not something they asked for, and an error about a thing
    /// they did not request — on the screen they have just signed in to — would
    /// be noise. The recovery screen states the position plainly whenever they
    /// go looking.
    private func setUpRecoveryIfNeeded() {
        Task { [weak self] in
            guard let self else { return }
            if let key = try? await self.client.ensureRecovery(), !key.isEmpty {
                self.newRecoveryKey = key
            }
        }
    }

    /// Set recovery up at sign-in if this account has none.
    ///
    /// Returns the key to show once. `nil` means there was nothing to do,
    /// which is every sign-in after the first.
    public func ensureRecovery() async throws -> String? {
        try await client.ensureRecovery()
    }

    /// Throw the old identity away and start again, returning the new key.
    ///
    /// Destructive: the old backup is deleted and the cross-signing identity
    /// replaced. Only offered where the alternative is a dead end.
    public func resetRecovery(password: String) async throws -> String {
        try await client.resetRecovery(password: password)
    }

    public func signOut() async {
        try? await client.logout()
        pump.finish()
        drainTask?.cancel()
        drainTask = nil
        rooms.clear()
        timeline.clear()
        live.clear()
        typing.focus(nil)
        drafts.clearAll()
        replies.clearAll()
        await staged.discard()
        voice.stop()
        files.clear()
        spaces.clear()
        avatars.clear()
        faces.clear()
        edits.clearAll()
        safety.clear()
        streamsDeferred = false
        reauth = nil
        phase = .signedOut
    }

    /// Make a session that has been signed out usable again.
    ///
    /// Called BEFORE the core is handed the sink, which is the whole ordering
    /// question. `login` and `restoreSession` may emit as soon as they have
    /// it, and anything emitted into the channel this is about to replace
    /// would be dropped — which is the very failure it exists to fix.
    ///
    /// Harmless on a first sign-in: the pump's channel is fresh, and resuming
    /// a sync that was never stopped only bumps a generation nobody is
    /// waiting on. Cheap enough not to be worth a flag saying which case this
    /// is, and a flag would be a second thing to get wrong (#28).
    private func prepareForNewSession() {
        pump.reset()
        rooms.resume()
        timeline.resume()
    }

    /// The single consumer. See this type's note on ordering.
    private func beginDraining() {
        guard drainTask == nil else { return }
        drainTask = Task { [pump] in
            for await event in pump.events {
                handle(event)
            }
        }
    }

    /// Route one event to the store that owns it.
    ///
    /// An exhaustive switch with no `default`: a new variant on the boundary
    /// should break this build rather than be dropped on the floor, which is
    /// the same reason the Rust side's `CoreEvent` is a closed enum.
    private func handle(_ event: FfiEvent) {
        switch event {
        case let .connection(state):
            // The homeserver ended an OAuth session and refreshing could not
            // bring it back (`core::auth::oauth::spawn_expiry_watch`). Nothing
            // is signed out: the reader is asked to sign in again, and what is
            // on screen stays. The prompt says why, so the bar says only that
            // nothing is coming in.
            if let prompt = ReauthPrompt(connection: state) {
                if phase == .signedIn { reauth = prompt }
                connection.apply(ConnectionState(state: "offline", message: nil))
            } else {
                connection.apply(state)
            }
        case let .roomsDiff(envelope):
            rooms.handle(envelope)
        case let .timelineDiff(envelope):
            timeline.handle(envelope)
            // A message from someone is better evidence that they stopped
            // typing than the server-side timeout on the notice — see
            // `TypingStore.messagesArrived`. Own messages are excluded: this
            // reader's own send says nothing about who else is writing.
            // **Ids, not names.** `senderName` is the composed attribution
            // — "Super Chotu (Hermes on Guild)" — and the typing store holds
            // whatever the profile said. Matching those two strings is how
            // the indicator got stuck for minutes after the reply landed.
            let spoke = envelope.ops
                .map(\.generic)
                .flatMap(opValues)
                .filter { !$0.item.isOwn }
                .compactMap(\.item.sender)
            if !spoke.isEmpty { typing.messagesArrived(from: spoke) }
        case let .typing(roomId, users):
            typing.handle(roomId: roomId, users: users)
        case let .live(roomId, seq, text, done):
            live.handleLive(roomId: roomId, seq: seq, text: text, done: done)
        case let .thought(roomId, seq, text, done):
            live.handleThought(roomId: roomId, seq: seq, text: text, done: done)
        case .tool:
            // Steps arrive on `.turn` now: the core merges them by call id,
            // drops a report the network delivered late, and tells us only
            // what changed. The raw event still flows for hosts that want it.
            break
        case let .turn(update):
            live.apply(update)
        case .attachmentStaged:
            // Handled by the composer, which owns the staged strip. Listed
            // rather than swept into a `default` so a new variant on the
            // boundary still breaks this build.
            break
        case let .ignoredUsers(userIds):
            safety.apply(ignored: userIds)
        }
    }
}
