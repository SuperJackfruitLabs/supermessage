import Foundation
import SupermessageFFI

/// A widget's Allow / Reject / Approve button, answered with no room open.
///
/// Runs in the app's process (see `AnswerDecisionIntent`): the snapshot says
/// whether the decision is still owed and what the button means, the tap is
/// marked sent at once so the widget stops offering it, the answer goes the
/// way a notification's does (`NotificationAnswerer`), and a failed send makes
/// the decision owed again.
public enum WidgetAnswering {
    public enum Outcome: Equatable, Sendable {
        /// Delivered. For a gate that is *answered*; the board's receipt
        /// is what resolves it.
        case sent
        /// The snapshot does not owe this answer — resolved, already sent, or
        /// not a button's to send. Nothing went to the room.
        case notOwed
        /// It did not land. The decision is owed again.
        case failed
        /// The device is locked. Nothing was read, marked or sent; the
        /// decision is still owed and the widget still offers it.
        case locked
    }

    /// Answer, and say how it went. `reload` is called whenever the snapshot
    /// changed, so the widgets redraw from it.
    ///
    /// `unlocked` is whether the device's protected data is available. The
    /// intent already asks the system to authenticate before it runs
    /// (`AnswerDecisionIntent.authenticationPolicy`); this is the second
    /// check, in the app: the stored session can be read while the device is
    /// locked (background sync and the notification extension need that), so
    /// without it a tap that reached here locked would still send.
    public static func answer(
        roomId: String, eventId: String, optionId: String, unlocked: Bool, feed: WidgetFeed,
        via client: any NotificationAnswering, within budget: Duration = NotificationAnswerer.budget,
        reload: @Sendable () -> Void
    ) async -> Outcome {
        guard unlocked else { return .locked }
        guard let owed = feed.answer(roomId: roomId, eventId: eventId, optionId: optionId) else {
            // Redraw anyway: the widget was showing a button the snapshot no
            // longer has.
            reload()
            return .notOwed
        }
        if feed.markAnswered(roomId: roomId, eventId: eventId, optionId: optionId) { reload() }
        let landed = await NotificationAnswerer.send(
            notificationAnswerForWidget(answer: owed), via: client, within: budget)
        guard landed else {
            if feed.clearAnswer(roomId: roomId, eventId: eventId) { reload() }
            return .failed
        }
        return .sent
    }
}
