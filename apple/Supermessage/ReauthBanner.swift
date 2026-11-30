import SupermessageKit
import SwiftUI

/// "Sign in again", over the app, when the homeserver refused this OAuth
/// session (`Session.reauth`).
///
/// Not a sign-out: the rooms and messages stay on screen behind it, and
/// signing in again goes back through the homeserver's own page in an
/// `ASWebAuthenticationSession`, as the first sign-in did. Signing out
/// instead is offered beside it, for someone who would rather not.
struct ReauthBanner: View {
    let session: Session
    let prompt: ReauthPrompt

    @Environment(\.webAuthenticationSession) private var webAuthenticationSession
    @State private var busy = false
    @State private var confirmsSignOut = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(prompt.title)
                .font(.headline)
            Text(prompt.message)
                .font(.subheadline)
                .foregroundStyle(Theme.contentMuted)
                .fixedSize(horizontal: false, vertical: true)
            if let problem = prompt.problem {
                Text(problem)
                    .font(.subheadline)
                    .foregroundStyle(Theme.danger)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: 10) {
                Button {
                    Task { await signInAgain() }
                } label: {
                    if busy {
                        ProgressView().frame(maxWidth: .infinity)
                    } else {
                        Text("Sign in again").frame(maxWidth: .infinity)
                    }
                }
                .buttonStyle(.borderedProminent)
                .tint(Theme.accent)
                .disabled(busy)

                Button("Sign out") { confirmsSignOut = true }
                    .buttonStyle(.bordered)
                    .tint(Theme.contentMuted)
                    .disabled(busy)
            }
            .controlSize(.large)
        }
        .padding(16)
        .background(Theme.surfaceRaised, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).stroke(Theme.border))
        .padding(.horizontal, 12)
        .padding(.bottom, 8)
        .accessibilityElement(children: .contain)
        .confirmationDialog(
            "Sign out of this device?", isPresented: $confirmsSignOut, titleVisibility: .visible
        ) {
            Button("Sign out", role: .destructive) {
                Task { await session.signOut() }
            }
        } message: {
            Text("Messages and keys on this device are removed.")
        }
    }

    private func signInAgain() async {
        busy = true
        defer { busy = false }
        // Shares the browser's cookies, so a homeserver page that still
        // remembers the reader may not need anything typed.
        await session.signInAgain { page, scheme in
            try await webAuthenticationSession.authenticate(using: page, callbackURLScheme: scheme)
        }
    }
}
