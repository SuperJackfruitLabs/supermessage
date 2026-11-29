import SupermessageKit
import SwiftUI

/// Sign-in.
///
/// Username and password, always. When the homeserver advertises OAuth 2.0
/// sign-in (`Session.loginOptions`, asked whenever the address changes), a
/// second button signs in through the homeserver's own page in an
/// `ASWebAuthenticationSession`, which waits for the core's redirect scheme.
/// Nothing here names what is behind that page.
struct LoginView: View {
    let session: Session

    @Environment(\.webAuthenticationSession) private var webAuthenticationSession
    /// Whether the homeserver in the field offers OAuth sign-in.
    @State private var offersOAuth = false

    /// Remembered between attempts.
    ///
    /// It was `@State`, so a failed sign-in — a typo in the password, a
    /// homeserver that was briefly down — threw the address away and made the
    /// reader type it again to try the thing that was nearly right.
    @AppStorage("login.homeserver") private var homeserver = "https://id.agentpod.dev"
    @State private var username = ""
    @State private var password = ""
    @State private var busy = false
    /// The homeserver is tucked away: nearly everyone signs in to the
    /// default, and a URL field first on the form reads as a setup step.
    @State private var showsAdvanced = false

    private enum Field { case username, password }
    @FocusState private var focus: Field?

    var body: some View {
        VStack(spacing: 20) {
            Image("Mark")
                .resizable()
                .scaledToFit()
                .frame(width: 72)
                .accessibilityHidden(true)
            Text("Sign in")
                .font(.title.weight(.bold))

            VStack(spacing: 12) {
                TextField("Username", text: $username)
                    .textContentType(.username)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($focus, equals: .username)
                    .submitLabel(.next)
                    .onSubmit { focus = .password }
                SecureField("Password", text: $password)
                    .textContentType(.password)
                    .focused($focus, equals: .password)
                    .submitLabel(.go)
                    .onSubmit { Task { await signIn() } }
            }
            .textFieldStyle(.roundedBorder)

            DisclosureGroup(isExpanded: $showsAdvanced) {
                VStack(alignment: .leading, spacing: 6) {
                    TextField("Homeserver", text: $homeserver)
                        .textContentType(.URL)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .textFieldStyle(.roundedBorder)
                    Text("The Matrix server your account lives on.")
                        .metaFace()
                        .foregroundStyle(Theme.contentMuted)
                }
                .padding(.top, 8)
            } label: {
                HStack {
                    Text("Advanced").font(.subheadline)
                    Spacer()
                    if !showsAdvanced {
                        Text(host)
                            .metaFace()
                            .foregroundStyle(Theme.contentFaint)
                            .lineLimit(1)
                    }
                }
            }
            .tint(Theme.contentMuted)

            if let failure = session.failure {
                Text(failure)
                    .font(.footnote)
                    .foregroundStyle(Theme.danger)
                    .multilineTextAlignment(.center)
            }

            Button {
                Task { await signIn() }
            } label: {
                if busy {
                    ProgressView()
                } else {
                    Text("Sign in").frame(maxWidth: .infinity)
                        .foregroundStyle(Theme.accentContent)
                }
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .tint(Theme.accent)
            .disabled(busy || username.isEmpty || password.isEmpty)

            if offersOAuth {
                Button {
                    Task { await signInWithOAuth() }
                } label: {
                    Text("Sign in with your homeserver").frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .controlSize(.large)
                .tint(Theme.contentMuted)
                .disabled(busy)
            }
        }
        // Asked again whenever the address changes, after a pause, so typing
        // a URL does not ask at every keystroke. Cancelled with the task.
        .task(id: homeserver) {
            offersOAuth = false
            try? await Task.sleep(for: .milliseconds(400))
            guard !Task.isCancelled else { return }
            let options = await session.loginOptions(homeserver: homeserver)
            guard !Task.isCancelled else { return }
            offersOAuth = options.oauth
        }
        .padding(28)
        .frame(maxWidth: 420)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.surface.ignoresSafeArea())
    }

    /// The homeserver as a reader would say it — the host, without the scheme.
    private var host: String {
        URL(string: homeserver)?.host() ?? homeserver
    }

    private func signInWithOAuth() async {
        busy = true
        defer { busy = false }
        // Shares the browser's cookies, so a sign-in the homeserver's page
        // already remembers is reused.
        await session.signInWithOAuth(homeserver: homeserver) { page, scheme in
            try await webAuthenticationSession.authenticate(using: page, callbackURLScheme: scheme)
        }
        if session.phase == .signedIn {
            UserDefaults.standard.set(true, forKey: FirstRun.demoPendingKey)
        }
    }

    private func signIn() async {
        busy = true
        defer { busy = false }
        await session.signIn(homeserver: homeserver, username: username, password: password)
        // Only an interactive sign-in queues the demo: a restored session is
        // someone opening the app they already use. Written to the defaults
        // directly: by now this view has usually been replaced by the signed-in
        // one, which is observing the same key.
        if session.phase == .signedIn {
            UserDefaults.standard.set(true, forKey: FirstRun.demoPendingKey)
        }
    }
}

#if DEBUG
#Preview("Light") {
    LoginView(session: PreviewFixtures.session(phase: .signedOut))
        .previewChrome()
}

// Dark, because this is the first screen anyone sees and the only one they
// see before the palette has any content to be judged against.
#Preview("Dark") {
    LoginView(session: PreviewFixtures.session(phase: .signedOut))
        .preferredColorScheme(.dark)
        .previewChrome()
}
#endif
