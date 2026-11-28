import SupermessageFFI
import SupermessageKit
import SwiftUI

/// Start a conversation.
///
/// The version this replaced asked for a raw `@someone:server`, offered the
/// wire format as a placeholder, and had no way at all to start a conversation
/// with an agent — on an app whose whole purpose is talking to agents. The
/// people this account already talks to are now the screen, and typing an
/// address is what you fall back to.
struct NewRoomPanel: View {
    let session: Session
    let onOpen: (String) -> Void
    let onClose: () -> Void

    @State private var people: [PersonDto] = []
    @State private var loading = true
    @State private var query = ""
    @State private var busyWith: String?
    @State private var failure: String?
    @State private var showsAddress = false
    /// A conversation about to be created unencrypted, held until the reader
    /// has been told and has chosen to go on.
    @State private var unencrypted: PendingRoom?

    init(session: Session, onOpen: @escaping (String) -> Void, onClose: @escaping () -> Void) {
        self.session = session
        self.onOpen = onOpen
        self.onClose = onClose
    }

    #if DEBUG
    /// The panel with its people already in hand.
    ///
    /// Both previews of this view were outside the snapshot gate, and for a
    /// reason no amount of care in the preview could fix: `.task` starts
    /// after the first render, and the shutter does not wait for it. Five
    /// renders disagreed by up to 812 pixels — sometimes the list, sometimes
    /// the spinner, decided by which won the race.
    ///
    /// Seeding `loading` to false is what suppresses the reload: `.task`
    /// below runs only while loading, which is what the flag already meant.
    /// No second "is this a preview" flag, and nothing in the shipping build
    /// can reach this.
    init(
        session: Session, people: [PersonDto],
        onOpen: @escaping (String) -> Void, onClose: @escaping () -> Void
    ) {
        self.session = session
        self.onOpen = onOpen
        self.onClose = onClose
        _people = State(initialValue: people)
        _loading = State(initialValue: false)
    }
    #endif

    private var matches: [PersonDto] {
        peopleMatching(people: people, query: query)
    }

    var body: some View {
        NavigationStack {
            List {
                Group {
                    if let failure {
                        Section {
                            Text(failure).metaFace().foregroundStyle(Theme.danger)
                        }
                    }

                    if loading {
                        Section { ProgressRow(label: "Looking for who you know") }
                    } else if matches.isEmpty {
                        Section {
                            ContentUnavailableView(
                                query.isEmpty ? "Nobody yet" : "No one matching \(query)",
                                systemImage: "person.2",
                                description: Text(
                                    query.isEmpty
                                        ? "Agents and people you share a room with appear here."
                                        : "Try a name, a machine, or a full address."))
                        }
                    } else {
                        Section(query.isEmpty ? "Who you know" : "Matches") {
                            ForEach(matches, id: \.userId) { person in
                                Button { Task { await open(person) } } label: {
                                    PersonRow(person: person, busy: busyWith == person.userId)
                                }
                                .buttonStyle(.plain)
                                .disabled(busyWith != nil)
                            }
                        }
                    }

                    Section {
                        // A row that opens a screen, not a form squeezed into a
                        // list: joining by address is the rare path, and giving it
                        // equal weight was half of why this screen read as a
                        // settings page rather than a way to start talking.
                        Button { showsAddress = true } label: {
                            Label("Join by address", systemImage: "number")
                        }
                    }
                }
                .listRowBackground(Theme.surface)
            }
            .paletteGroupedGround()
            .navigationTitle("New conversation")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) { Button("Cancel", action: onClose) }
            }
        }
        .searchable(text: $query, prompt: "Name, machine, or @user:server")
        // Only while loading. A preview that arrives with its people already
        // seeded sets `loading` false, and this does not fire — so there is
        // no async hop for the shutter to race.
        .task { if loading { await load() } }
        .sheet(isPresented: $showsAddress) {
            JoinByAddress(session: session, onOpen: onOpen, onDone: { showsAddress = false })
                .presentationDetents([.medium])
        }
        // Said once, before the room exists, where the reader can still
        // decide not to make it. After that the room's header says it.
        .alert(
            unencrypted?.notice.title ?? "",
            isPresented: Binding(get: { unencrypted != nil }, set: { if !$0 { unencrypted = nil } }),
            presenting: unencrypted
        ) { pending in
            Button("Start conversation") {
                let person = pending.person
                Task { await create(person) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { pending in
            Text(pending.notice.body)
        }
    }

    private func load() async {
        people = await session.people()
        loading = false
    }

    /// Open the conversation with `person`. One that already exists opens
    /// at once. A new one that the core will create unencrypted
    /// (`newRoomNotice`) waits for the reader to be told first; any other is
    /// created straight away, as before.
    private func open(_ person: PersonDto) async {
        busyWith = person.userId
        if let roomId = await session.existingConversation(with: person) {
            busyWith = nil
            onOpen(roomId)
            onClose()
            return
        }
        if let notice = newRoomNotice(invite: [person.userId]) {
            busyWith = nil
            unencrypted = PendingRoom(person: person, notice: notice)
            return
        }
        busyWith = nil
        await create(person)
    }

    private func create(_ person: PersonDto) async {
        busyWith = person.userId
        defer { busyWith = nil }
        switch await session.openConversation(with: person) {
        case let .success(roomId):
            onOpen(roomId)
            onClose()
        case let .failure(message):
            failure = message
        }
    }
}

/// A person whose new conversation would be unencrypted, and what to say.
private struct PendingRoom {
    let person: PersonDto
    let notice: NewRoomNotice
}

/// One row of the directory: who they are, and where they run.
private struct PersonRow: View {
    let person: PersonDto
    let busy: Bool

    var body: some View {
        HStack(spacing: 10) {
            // The glyph when the suite gave them one, the generic symbol
            // when it did not.
            //
            // Not a straight swap: `person.fill` against `cpu` is the only
            // thing on this row that says *which kind* of correspondent this
            // is, and the app exists for talking to agents. So the glyph —
            // which is itself an agent's mark — takes the disc where there is
            // one, and the symbol keeps saying it where there is not.
            //
            // `initial` rather than `name.first`, for the reason the roster
            // and the timeline both learned: the first character of a name
            // that still held its glyph *was* the glyph, drawn twice.
            ZStack {
                Circle().fill(Theme.surfaceRaised)
                if let glyph = person.initial.first, !glyph.isLetter, !glyph.isNumber {
                    Text(String(glyph))
                        .font(.system(size: 14))
                } else {
                    Image(systemName: person.runtime == nil ? "person.fill" : "cpu")
                        .imageScale(.small)
                        .foregroundStyle(Theme.contentMuted)
                }
            }
            .frame(width: 30, height: 30)

            VStack(alignment: .leading, spacing: 1) {
                Text(person.name).foregroundStyle(Theme.content)
                // The runtime where there is one, the address where there is
                // not. Both answer "which one is this" — an agent by the
                // machine it runs on, a person by where their account lives.
                Text(subtitle)
                    .metaFace()
                    .foregroundStyle(Theme.contentMuted)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }

            Spacer(minLength: 8)

            // Busy on the row that is busy, not a spinner over the whole
            // screen: a slow homeserver should not make the other rows look
            // broken.
            if busy {
                ProgressView()
            } else {
                Image(systemName: "chevron.right")
                    .imageScale(.small)
                    .foregroundStyle(Theme.contentFaint)
            }
        }
        .contentShape(Rectangle())
    }

    private var subtitle: String {
        guard let runtime = person.runtime else { return person.userId }
        return "\(runtime.harness) on \(runtime.host)"
    }
}

/// Join a room you already know the address of.
///
/// Its own sheet because it is the rare path. The placeholder is an example
/// rather than the grammar — `#room:server or !id:server` is the wire format,
/// which tells a reader who already knows nothing.
private struct JoinByAddress: View {
    let session: Session
    let onOpen: (String) -> Void
    let onDone: () -> Void

    @State private var address = ""
    @State private var busy = false
    @State private var failure: String?
    @FocusState private var focused: Bool

    var body: some View {
        NavigationStack {
            Form {
                Group {
                    Section {
                        TextField("#general:supermessage.dev", text: $address)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .focused($focused)
                            .onSubmit { Task { await join() } }
                    } header: {
                        Text("Room address")
                    } footer: {
                        Text("An alias like #general:supermessage.dev, or a room id starting with !.")
                    }

                    if let failure {
                        Text(failure).metaFace().foregroundStyle(Theme.danger)
                    }

                    Section {
                        Button {
                            Task { await join() }
                        } label: {
                            HStack {
                                Text("Join")
                                Spacer()
                                // A busy state on the action itself. Without one,
                                // a slow homeserver is indistinguishable from a
                                // dead button.
                                if busy { ProgressView() }
                            }
                        }
                        .disabled(busy || address.trimmingCharacters(in: .whitespaces).isEmpty)
                    }
                }
                .listRowBackground(Theme.surface)
            }
            .paletteGroupedGround()
            .navigationTitle("Join a room")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) { Button("Cancel", action: onDone) }
            }
            .task { focused = true }
        }
    }

    private func join() async {
        let trimmed = address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        busy = true
        defer { busy = false }
        switch await session.joinByAlias(trimmed) {
        case let .success(roomId):
            onOpen(roomId)
            onDone()
        case let .failure(message):
            failure = message
        }
    }
}

/// A list row that is working on something.
private struct ProgressRow: View {
    let label: String

    var body: some View {
        HStack(spacing: 10) {
            ProgressView()
            Text(label).metaFace().foregroundStyle(Theme.contentMuted)
        }
    }
}

#if DEBUG
// The people this account knows, including one with no display name yet.
//
// That last row falls back to the raw `@9247e5a1b3c4:id.agentpod.dev`, which
// is both real and the longest thing the row will ever have to hold. An agent
// that has not published a profile looks exactly like this.
#Preview("Known people") {
    NewRoomPanel(
        session: PreviewFixtures.session(), people: PreviewFixtures.people,
        onOpen: { _ in }, onClose: {})
        .previewChrome()
}

// An account that knows nobody, which is where the "join by address" route
// stops being an alternative and becomes the only way forward.
#Preview("Nobody yet") {
    NewRoomPanel(
        session: PreviewFixtures.session(.empty), people: [],
        onOpen: { _ in }, onClose: {})
        .previewChrome()
}
#endif
