import SupermessageFFI

/// The homeserver refused this OAuth session and it waits for the person to
/// sign in again (`core::auth::oauth::spawn_expiry_watch`).
///
/// Nothing is signed out while it waits: the rooms, the keys and the history
/// stay on the device, and only talking to the homeserver has stopped. The
/// core decides whether signing in again keeps this device, and says so in
/// the connection's `signed_out` state; this only words it.
public struct ReauthPrompt: Equatable, Sendable {
    /// Whether signing in again keeps this device, its keys and the history
    /// it can read. When false the homeserver removed the device, and
    /// signing in again makes a new one.
    public var keepsDevice: Bool
    /// What went wrong with the last attempt, when something did.
    public var problem: String?

    public init(keepsDevice: Bool, problem: String? = nil) {
        self.keepsDevice = keepsDevice
        self.problem = problem
    }

    /// The prompt `connection` asks for, or `nil` when it asks for none. A
    /// password session never asks: only an OAuth session is watched.
    public init?(connection: ConnectionState) {
        guard connection.state == "signed_out" else { return nil }
        self.init(keepsDevice: connection.message != "new_device")
    }

    public var title: String { "Sign in again" }

    public var message: String {
        keepsDevice
            ? "Your homeserver ended this session. Sign in again to keep reading and sending. "
                + "Your messages and this device's keys stay as they are."
            : "Your homeserver removed this device. Sign in again to continue as a new device. "
                + "To read earlier encrypted messages there, you'll need your recovery key."
    }

    /// What is still to ask once signing in again ended with `outcome`:
    /// nothing, or, when the device had been removed after all, one more
    /// sign-in for a new device.
    public static func after(_ outcome: ReauthOutcome) -> ReauthPrompt? {
        switch outcome {
        case .keptDevice, .newDevice:
            return nil
        case .deviceRemoved:
            return ReauthPrompt(
                keepsDevice: false,
                problem: "This device had been removed after all. Sign in once more to continue "
                    + "as a new device.")
        }
    }
}
