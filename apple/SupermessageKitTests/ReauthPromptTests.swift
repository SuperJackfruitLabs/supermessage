import Testing

@testable import SupermessageKit
import SupermessageFFI

/// What the app asks when the homeserver refuses an OAuth session
/// (`core::auth::oauth::spawn_expiry_watch`): sign in again, keeping the
/// device when the core says the homeserver still has it.
struct ReauthPromptTests {
    @Test("a refused session asks to sign in again, keeping the device when the core says so")
    func signedOutAsksToSignInAgain() {
        let keeps = ReauthPrompt(connection: ConnectionState(state: "signed_out", message: "keeps_device"))
        #expect(keeps == ReauthPrompt(keepsDevice: true))
        let removed = ReauthPrompt(connection: ConnectionState(state: "signed_out", message: "new_device"))
        #expect(removed == ReauthPrompt(keepsDevice: false))
    }

    @Test("no other connection state asks anything")
    func otherStatesAskNothing() {
        for raw in ["live", "connecting", "offline", "error", "syncing"] {
            #expect(ReauthPrompt(connection: ConnectionState(state: raw, message: nil)) == nil, "for \(raw)")
        }
    }

    @Test("a new device is told it needs the recovery key; a kept one that nothing changes")
    func wording() {
        #expect(ReauthPrompt(keepsDevice: false).message.contains("recovery key"))
        #expect(!ReauthPrompt(keepsDevice: true).message.contains("recovery key"))
        #expect(ReauthPrompt(keepsDevice: true).message.contains("stay"))
    }

    @Test("signing in again ends the prompt, unless the device turned out to be gone")
    func afterAnOutcome() {
        #expect(ReauthPrompt.after(.keptDevice) == nil)
        #expect(ReauthPrompt.after(.newDevice) == nil)
        let again = ReauthPrompt.after(.deviceRemoved)
        #expect(again?.keepsDevice == false)
        #expect(again?.problem != nil)
    }
}
