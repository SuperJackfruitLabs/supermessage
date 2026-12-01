//! What a press on a notification does (parity M6): a button answers a decision in its own
//! room, and the body opens that room. The core decides which (`notification_policy::response`,
//! the port of `NotificationRouter.swift:113-160`); this file only carries it out.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use supermessage_core::error::CoreResult;
use supermessage_core::gate_v2::GateV2Decision;
use supermessage_core::notification::PermissionAnswersV2;
use supermessage_core::notification_policy::{self, NotificationAnswer, NotificationResponse};
use supermessage_core::session::Session;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use crate::commands_notify::post_planned;
use crate::notify::{ActionTaken, Poster};

/// The page listens for this and selects the room.
pub const OPEN_EVENT: &str = "sm://notification/open";

/// What a click on the notification body reports.
const XDG_DEFAULT_ACTION: &str = "default";

/// Marks an app-level note's info (the tray's first-hide notice): a note about the app, not a
/// room or an account, whose click only brings the window back. The desktop's own key, beside
/// the core's `sm.*` keys; the core never writes it.
pub const KEY_REVEAL: &str = "sm.desktop.reveal";

/// The info an app-level note carries ([`KEY_REVEAL`]).
pub fn reveal_user_info() -> std::collections::HashMap<String, String> {
    std::collections::HashMap::from([(KEY_REVEAL.to_owned(), "1".to_owned())])
}

/// How long an answer may take before the reader is told to look
/// (`NotificationAnswerer.swift:22`). A desktop has no system limit; this is iOS's number.
pub const ANSWER_BUDGET: Duration = Duration::from_secs(15);

/// The signed-in session: who it is, and how it sends an answer into a room, open or not.
pub trait Answerer: Send + Sync {
    /// The Matrix user id signed in now, if any.
    fn account(&self) -> impl Future<Output = Option<String>> + Send;

    fn permission(
        &self,
        room_id: &str,
        option_id: &str,
    ) -> impl Future<Output = CoreResult<()>> + Send;

    fn gate(
        &self,
        room_id: &str,
        gate_id: &str,
        option_id: &str,
        comment: Option<&str>,
        in_reply_to: &str,
        prompt: &str,
    ) -> impl Future<Output = CoreResult<()>> + Send;

    /// A gate.v2's decision.v2 (`Session::send_gate_decision_v2_to`).
    fn gate_v2(
        &self,
        room_id: &str,
        gate: &GateV2Decision,
        option_id: &str,
        comment: Option<&str>,
        in_reply_to: &str,
    ) -> impl Future<Output = CoreResult<()>> + Send;

    /// A harness permission.v2's bound reject (`Session::send_permission_reject_v2_to`).
    fn permission_reject_v2(
        &self,
        room_id: &str,
        answers: &PermissionAnswersV2,
        in_reply_to: &str,
    ) -> impl Future<Output = CoreResult<()>> + Send;
}

impl Answerer for Session {
    async fn account(&self) -> Option<String> {
        crate::commands_notify::signed_in_account(self).await
    }

    async fn permission(&self, room_id: &str, option_id: &str) -> CoreResult<()> {
        self.send_permission_answer(room_id, option_id).await
    }

    async fn gate(
        &self,
        room_id: &str,
        gate_id: &str,
        option_id: &str,
        comment: Option<&str>,
        in_reply_to: &str,
        prompt: &str,
    ) -> CoreResult<()> {
        self.send_gate_decision_to(room_id, gate_id, option_id, comment, in_reply_to, prompt)
            .await
    }

    async fn gate_v2(
        &self,
        room_id: &str,
        gate: &GateV2Decision,
        option_id: &str,
        comment: Option<&str>,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        self.send_gate_decision_v2_to(room_id, gate, option_id, comment, in_reply_to)
            .await
    }

    async fn permission_reject_v2(
        &self,
        room_id: &str,
        answers: &PermissionAnswersV2,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        self.send_permission_reject_v2_to(room_id, answers, in_reply_to)
            .await
    }
}

/// Brings the window forward, on a room or as it was.
pub trait Opener: Send + Sync {
    fn open_room(&self, room_id: &str);
    /// Only brings the window back (a click on an app-level note).
    fn reveal(&self);
}

/// The main window: unminimized, shown and focused, then told which room.
pub struct WindowOpener<R: Runtime>(pub AppHandle<R>);

impl<R: Runtime> Opener for WindowOpener<R> {
    fn open_room(&self, room_id: &str) {
        self.reveal();
        if let Some(window) = self.0.get_webview_window("main") {
            let _ = window.emit(OPEN_EVENT, serde_json::json!({ "roomId": room_id }));
        }
    }

    fn reveal(&self) {
        let Some(window) = self.0.get_webview_window("main") else {
            return;
        };
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// An app-level note: marked by [`KEY_REVEAL`], posted for no account and about no room.
/// Anything that names a room or an account is a room note, and the account check holds for it.
fn is_app_note(taken: &ActionTaken) -> bool {
    taken.account.is_none()
        && taken.user_info.contains_key(KEY_REVEAL)
        && !taken
            .user_info
            .contains_key(notification_policy::KEY_ROOM_ID)
}

/// Carries out what the core says a press means, if the note's account is still the one
/// signed in.
pub async fn handle(
    taken: ActionTaken,
    answerer: &impl Answerer,
    opener: &impl Opener,
    poster: Arc<dyn Poster>,
) {
    handle_within(ANSWER_BUDGET, taken, answerer, opener, poster).await;
}

async fn handle_within(
    budget: Duration,
    taken: ActionTaken,
    answerer: &impl Answerer,
    opener: &impl Opener,
    poster: Arc<dyn Poster>,
) {
    // A press on an app-level note acts on no account's data: the click brings the window back,
    // and nothing else does anything.
    if is_app_note(&taken) {
        if matches!(
            taken.action_id.as_str(),
            XDG_DEFAULT_ACTION | notification_policy::ACTION_OPEN
        ) {
            opener.reveal();
        }
        return;
    }
    let ActionTaken {
        action_id,
        user_info,
        account,
    } = taken;
    // A note left from another account (or from before a sign-out) acts on nothing: not
    // an answer, not even opening a room, in the session signed in now.
    if account.is_none() || answerer.account().await != account {
        return;
    }
    // The XDG protocol calls a click on the notification itself "default"; it is the core's Open.
    let action_id = if action_id == XDG_DEFAULT_ACTION {
        notification_policy::ACTION_OPEN.to_owned()
    } else {
        action_id
    };
    match notification_policy::response(&action_id, &user_info, None) {
        NotificationResponse::Open { room_id } => opener.open_room(&room_id),
        NotificationResponse::Ignore => {}
        NotificationResponse::Answer { answer } => {
            let room_id = answer.room_id().to_owned();
            let sent = tokio::time::timeout(budget, send(&answer, answerer)).await;
            // A refusal and a send that outlives the budget are the same to the reader.
            if !matches!(sent, Ok(Ok(()))) {
                // The server round trip blocks; keep it off the async workers.
                let failure = notification_policy::answer_failed(&room_id);
                let _ = tokio::task::spawn_blocking(move || {
                    post_planned(poster.as_ref(), &failure, account)
                })
                .await;
            }
        }
    }
}

async fn send(answer: &NotificationAnswer, answerer: &impl Answerer) -> CoreResult<()> {
    match answer {
        NotificationAnswer::Permission { room_id, option_id } => {
            answerer.permission(room_id, option_id).await
        }
        NotificationAnswer::Gate {
            room_id,
            gate_event_id,
            gate_id,
            option_id,
            comment,
            prompt,
        } => {
            answerer
                .gate(
                    room_id,
                    gate_id,
                    option_id,
                    comment.as_deref(),
                    gate_event_id,
                    prompt,
                )
                .await
        }
        NotificationAnswer::GateV2 {
            room_id,
            gate_event_id,
            gate,
            option_id,
            comment,
        } => {
            answerer
                .gate_v2(room_id, gate, option_id, comment.as_deref(), gate_event_id)
                .await
        }
        NotificationAnswer::PermissionRejectV2 {
            room_id,
            permission_event_id,
            answers,
        } => {
            answerer
                .permission_reject_v2(room_id, answers, permission_event_id)
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::PostedNote;
    use std::sync::Mutex;
    use supermessage_core::error::CoreError;
    use supermessage_core::notification::NotificationCategory;
    use supermessage_core::notification_policy::{
        PlannedNotification, ACTION_ALLOW_ONCE, ACTION_APPROVE_GATE, ACTION_REJECT,
        ACTION_REJECT_GATE, ACTION_REJECT_PERMISSION_V2,
    };

    /// The account the tests' notes are posted for and the session is signed in as.
    const ME: &str = "@me:x";

    struct Recording {
        /// Who the session is signed in as.
        account: Option<String>,
        sent: Mutex<Vec<String>>,
        opened: Mutex<Vec<String>>,
        revealed: Mutex<u32>,
        posted: Mutex<Vec<PostedNote>>,
        posted_on: Mutex<Vec<std::thread::ThreadId>>,
        refuse: bool,
        hang: bool,
    }

    impl Default for Recording {
        fn default() -> Self {
            Self {
                account: Some(ME.into()),
                sent: Default::default(),
                opened: Default::default(),
                revealed: Default::default(),
                posted: Default::default(),
                posted_on: Default::default(),
                refuse: false,
                hang: false,
            }
        }
    }

    impl Recording {
        async fn outcome(&self, what: String) -> CoreResult<()> {
            self.sent.lock().unwrap().push(what);
            if self.hang {
                std::future::pending::<()>().await;
            }
            if self.refuse {
                return Err(CoreError::Protocol("refused".into()));
            }
            Ok(())
        }
    }

    impl Answerer for Recording {
        async fn account(&self) -> Option<String> {
            self.account.clone()
        }
        async fn permission(&self, room_id: &str, option_id: &str) -> CoreResult<()> {
            self.outcome(format!("permission {room_id} {option_id}"))
                .await
        }
        async fn gate(
            &self,
            room_id: &str,
            gate_id: &str,
            option_id: &str,
            comment: Option<&str>,
            in_reply_to: &str,
            prompt: &str,
        ) -> CoreResult<()> {
            self.outcome(format!(
                "gate {room_id} {gate_id} {option_id} {comment:?} {in_reply_to} {prompt}"
            ))
            .await
        }
        async fn gate_v2(
            &self,
            room_id: &str,
            gate: &GateV2Decision,
            option_id: &str,
            comment: Option<&str>,
            in_reply_to: &str,
        ) -> CoreResult<()> {
            self.outcome(format!(
                "gate.v2 {room_id} {} {option_id} {comment:?} {in_reply_to}",
                gate.gate_id
            ))
            .await
        }
        async fn permission_reject_v2(
            &self,
            room_id: &str,
            answers: &PermissionAnswersV2,
            in_reply_to: &str,
        ) -> CoreResult<()> {
            self.outcome(format!(
                "permission.v2 {room_id} {} {} {} {}#{} {in_reply_to}",
                answers.request_id,
                answers.reject_option_id,
                answers.reject_label,
                answers.subject.id,
                answers.subject.digest
            ))
            .await
        }
    }

    impl Opener for Recording {
        fn open_room(&self, room_id: &str) {
            self.opened.lock().unwrap().push(room_id.to_owned());
        }
        fn reveal(&self) {
            *self.revealed.lock().unwrap() += 1;
        }
    }

    impl Poster for Recording {
        fn post(&self, note: &PostedNote) -> Result<(), String> {
            self.posted.lock().unwrap().push(note.clone());
            self.posted_on
                .lock()
                .unwrap()
                .push(std::thread::current().id());
            Ok(())
        }
        fn withdraw_all(&self) {}
    }

    fn permission_note() -> PlannedNotification {
        PlannedNotification {
            id: "$ask".into(),
            room_id: "!r:x".into(),
            event_id: Some("$ask".into()),
            title: "Hermes".into(),
            subtitle: None,
            body: "Run it?".into(),
            category: NotificationCategory::Permission,
            permission: Some(supermessage_core::notification::PermissionAnswers {
                allow_option_id: "allow_once".into(),
                reject_option_id: "reject".into(),
            }),
            gate: None,
            permission_v2: None,
        }
    }

    /// A harness permission.v2's note: Reject only, bound to its request.
    fn permission_v2_note() -> PlannedNotification {
        PlannedNotification {
            category: NotificationCategory::PermissionReject,
            permission: None,
            permission_v2: Some(PermissionAnswersV2 {
                request_id: "acps_1:3".into(),
                reject_option_id: "reject_once".into(),
                reject_label: "Reject".into(),
                subject: supermessage_core::gate_v2::GateSubjectBinding {
                    id: "acps_1:3".into(),
                    digest: "sha256:3".into(),
                },
            }),
            ..permission_note()
        }
    }

    fn gate_note(options: &[&str]) -> PlannedNotification {
        PlannedNotification {
            id: "$gate".into(),
            room_id: "!g:x".into(),
            event_id: Some("$gate".into()),
            title: "Pipeline".into(),
            subtitle: None,
            body: "Ship it?".into(),
            category: NotificationCategory::Gate,
            permission: None,
            gate: Some(supermessage_core::notification::GateAnswers {
                gate_id: "gate-7".into(),
                prompt: "Ship it?".into(),
                option_ids: options.iter().map(|o| o.to_string()).collect(),
                v2: None,
            }),
            permission_v2: None,
        }
    }

    fn taken(action: &str, note: &PlannedNotification, account: Option<&str>) -> ActionTaken {
        ActionTaken {
            action_id: action.to_owned(),
            user_info: notification_policy::user_info(note),
            account: account.map(Into::into),
        }
    }

    async fn press(rec: &Arc<Recording>, action: &str, note: &PlannedNotification) {
        handle(taken(action, note, Some(ME)), &**rec, &**rec, rec.clone()).await;
    }

    #[tokio::test]
    async fn allow_once_sends_the_permission_option_to_its_room() {
        let rec = Arc::new(Recording::default());
        press(&rec, ACTION_ALLOW_ONCE, &permission_note()).await;
        assert_eq!(*rec.sent.lock().unwrap(), ["permission !r:x allow_once"]);
        assert!(rec.opened.lock().unwrap().is_empty());
        assert!(rec.posted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reject_sends_the_permission_reject_option() {
        let rec = Arc::new(Recording::default());
        press(&rec, ACTION_REJECT, &permission_note()).await;
        assert_eq!(*rec.sent.lock().unwrap(), ["permission !r:x reject"]);
    }

    #[tokio::test]
    async fn a_permission_v2_reject_sends_the_bound_answer_referencing_the_request() {
        let rec = Arc::new(Recording::default());
        press(&rec, ACTION_REJECT_PERMISSION_V2, &permission_v2_note()).await;
        assert_eq!(
            *rec.sent.lock().unwrap(),
            ["permission.v2 !r:x acps_1:3 reject_once Reject acps_1:3#sha256:3 $ask"]
        );
        assert!(rec.opened.lock().unwrap().is_empty());
        assert!(rec.posted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_permission_v2_note_never_answers_with_a_v1_option() {
        // Its note carries no v1 options, so the v1 buttons (were they pressed) only open.
        for action in [ACTION_ALLOW_ONCE, ACTION_REJECT] {
            let rec = Arc::new(Recording::default());
            press(&rec, action, &permission_v2_note()).await;
            assert!(rec.sent.lock().unwrap().is_empty(), "{action}");
            assert_eq!(*rec.opened.lock().unwrap(), ["!r:x"], "{action}");
        }
    }

    #[tokio::test]
    async fn a_refused_permission_v2_reject_says_it_was_not_sent() {
        let rec = Arc::new(Recording {
            refuse: true,
            ..Default::default()
        });
        press(&rec, ACTION_REJECT_PERMISSION_V2, &permission_v2_note()).await;
        let posted = rec.posted.lock().unwrap();
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].id, "!r:x#answer-failed");
    }

    #[tokio::test]
    async fn approve_sends_the_gate_decision_referencing_the_gate_event() {
        let rec = Arc::new(Recording::default());
        press(
            &rec,
            ACTION_APPROVE_GATE,
            &gate_note(&["approve", "reject", "request_changes"]),
        )
        .await;
        assert_eq!(
            *rec.sent.lock().unwrap(),
            ["gate !g:x gate-7 approve None $gate Ship it?"]
        );
    }

    #[tokio::test]
    async fn reject_sends_the_gate_reject_option() {
        let rec = Arc::new(Recording::default());
        press(
            &rec,
            ACTION_REJECT_GATE,
            &gate_note(&["approve", "reject", "request_changes"]),
        )
        .await;
        assert_eq!(
            *rec.sent.lock().unwrap(),
            ["gate !g:x gate-7 reject None $gate Ship it?"]
        );
    }

    #[tokio::test]
    async fn an_option_the_gate_does_not_offer_sends_nothing_and_opens() {
        let rec = Arc::new(Recording::default());
        press(&rec, ACTION_APPROVE_GATE, &gate_note(&["reject"])).await;
        assert!(rec.sent.lock().unwrap().is_empty());
        assert_eq!(*rec.opened.lock().unwrap(), ["!g:x"]);
    }

    #[tokio::test]
    async fn the_body_click_opens_the_room() {
        let rec = Arc::new(Recording::default());
        press(&rec, "default", &permission_note()).await;
        assert_eq!(*rec.opened.lock().unwrap(), ["!r:x"]);
        assert!(rec.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_refused_answer_posts_your_answer_wasnt_sent() {
        let rec = Arc::new(Recording {
            refuse: true,
            ..Default::default()
        });
        press(&rec, ACTION_ALLOW_ONCE, &permission_note()).await;
        let posted = rec.posted.lock().unwrap();
        assert_eq!(posted.len(), 1, "nothing else is posted: {posted:?}");
        assert_eq!(posted[0].id, "!r:x#answer-failed");
        assert_eq!(posted[0].title, "Your answer wasn't sent");
        assert_eq!(posted[0].body, "Open the conversation to answer it there.");
        assert!(posted[0].actions.is_empty());
        assert!(rec.opened.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_blocking_post_runs_off_the_async_worker() {
        let rec = Arc::new(Recording {
            refuse: true,
            ..Default::default()
        });
        press(&rec, ACTION_ALLOW_ONCE, &permission_note()).await;
        let on = rec.posted_on.lock().unwrap();
        assert_eq!(on.len(), 1);
        assert_ne!(on[0], std::thread::current().id());
    }

    #[tokio::test]
    async fn a_send_that_hangs_is_given_up_on_within_the_budget() {
        let rec = Arc::new(Recording {
            hang: true,
            ..Default::default()
        });
        let note = permission_note();
        handle_within(
            Duration::from_millis(100),
            taken(ACTION_ALLOW_ONCE, &note, Some(ME)),
            &*rec,
            &*rec,
            rec.clone(),
        )
        .await;
        let posted = rec.posted.lock().unwrap();
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].id, "!r:x#answer-failed");
    }

    #[tokio::test]
    async fn a_dismissal_does_nothing() {
        let rec = Arc::new(Recording::default());
        press(&rec, "sm.dismiss", &permission_note()).await;
        assert!(rec.sent.lock().unwrap().is_empty());
        assert!(rec.opened.lock().unwrap().is_empty());
        assert!(rec.posted.lock().unwrap().is_empty());
    }

    /// End to end through the real poster's bookkeeping: the core's note is posted through
    /// `XdgPoster` to a fake server, the reader presses it there, and what the poster
    /// reports is what `handle` gets, as `spawn_action_consumer` passes it on.
    #[cfg(target_os = "linux")]
    async fn press_through_the_poster(
        rec: &Arc<Recording>,
        note: &PlannedNotification,
        action: &str,
    ) {
        let (poster, server, mut rx) = crate::notify::fake::poster(true);
        post_planned(&poster, note, Some(ME.into())).unwrap();
        server.press(server.last_id(), action);
        let taken = rx.try_recv().expect("the press is reported");
        handle(taken, &**rec, &**rec, rec.clone()).await;
    }

    fn message_note() -> PlannedNotification {
        PlannedNotification {
            id: "!m:x#1700".into(),
            room_id: "!m:x".into(),
            event_id: None,
            title: "Priya".into(),
            subtitle: None,
            body: "Lunch?".into(),
            category: NotificationCategory::Message,
            permission: None,
            gate: None,
            permission_v2: None,
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn clicking_a_message_note_opens_its_room() {
        let rec = Arc::new(Recording::default());
        press_through_the_poster(&rec, &message_note(), "default").await;
        assert_eq!(*rec.opened.lock().unwrap(), ["!m:x"]);
        assert!(rec.sent.lock().unwrap().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn clicking_a_decision_note_opens_its_room() {
        let rec = Arc::new(Recording::default());
        let note = PlannedNotification {
            id: "!d:x#pending#3".into(),
            room_id: "!d:x".into(),
            category: NotificationCategory::Decision,
            ..message_note()
        };
        press_through_the_poster(&rec, &note, "default").await;
        assert_eq!(*rec.opened.lock().unwrap(), ["!d:x"]);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn clicking_the_answer_failed_note_opens_its_room() {
        let rec = Arc::new(Recording::default());
        press_through_the_poster(&rec, &notification_policy::answer_failed("!f:x"), "default")
            .await;
        assert_eq!(*rec.opened.lock().unwrap(), ["!f:x"]);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_button_pressed_on_the_poster_answers_in_its_room() {
        let rec = Arc::new(Recording::default());
        press_through_the_poster(&rec, &permission_note(), ACTION_ALLOW_ONCE).await;
        assert_eq!(*rec.sent.lock().unwrap(), ["permission !r:x allow_once"]);
        assert!(rec.opened.lock().unwrap().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_permission_v2_reject_pressed_on_the_poster_sends_it_bound() {
        let rec = Arc::new(Recording::default());
        press_through_the_poster(&rec, &permission_v2_note(), ACTION_REJECT_PERMISSION_V2).await;
        assert_eq!(
            *rec.sent.lock().unwrap(),
            ["permission.v2 !r:x acps_1:3 reject_once Reject acps_1:3#sha256:3 $ask"]
        );
    }

    /// The tray's first-hide notice, posted through `XdgPoster` to a fake server and clicked
    /// there: the window comes back, and nothing else happens.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn clicking_the_first_hide_notice_reveals_the_window() {
        for signed_in in [Some(ME), None] {
            let rec = Arc::new(Recording {
                account: signed_in.map(Into::into),
                ..Default::default()
            });
            let (poster, server, mut rx) = crate::notify::fake::poster(true);
            poster.post(&crate::tray::still_running_note()).unwrap();
            server.press(server.last_id(), "default");
            let taken = rx.try_recv().expect("the press is reported");
            handle(taken, &*rec, &*rec, rec.clone()).await;
            assert_eq!(
                *rec.revealed.lock().unwrap(),
                1,
                "signed in as {signed_in:?}"
            );
            assert!(rec.opened.lock().unwrap().is_empty());
            assert!(rec.sent.lock().unwrap().is_empty());
            assert!(rec.posted.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn an_app_notes_other_actions_do_nothing() {
        let rec = Arc::new(Recording::default());
        let app_note = |action: &str| ActionTaken {
            action_id: action.to_owned(),
            user_info: reveal_user_info(),
            account: None,
        };
        for action in [ACTION_ALLOW_ONCE, ACTION_APPROVE_GATE, "dismissed"] {
            handle(app_note(action), &*rec, &*rec, rec.clone()).await;
        }
        assert_eq!(*rec.revealed.lock().unwrap(), 0);
        assert!(rec.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_room_note_from_another_account_is_still_dropped_with_the_reveal_key() {
        // Signed in as B. A room note for A, a room note for A that also carries the reveal
        // key, and a room note for no account that carries it: none is an app-level note.
        let rec = Arc::new(Recording {
            account: Some("@b:x".into()),
            ..Default::default()
        });
        let with_reveal = |account: Option<&str>| {
            let mut t = taken("default", &message_note(), account);
            t.user_info.extend(reveal_user_info());
            t
        };
        for t in [
            taken("default", &message_note(), Some("@a:x")),
            with_reveal(Some("@a:x")),
            with_reveal(None),
        ] {
            handle(t, &*rec, &*rec, rec.clone()).await;
        }
        assert!(rec.opened.lock().unwrap().is_empty(), "no room opened");
        assert_eq!(*rec.revealed.lock().unwrap(), 0, "the window is not raised");
        assert!(rec.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_press_on_another_accounts_note_does_nothing() {
        // Signed in as B; the note was posted for A and outlived A's sign-out (the
        // withdraw failed, or the OS cannot withdraw).
        let rec = Arc::new(Recording {
            account: Some("@b:x".into()),
            ..Default::default()
        });
        for action in [ACTION_ALLOW_ONCE, "default"] {
            handle(
                taken(action, &permission_note(), Some("@a:x")),
                &*rec,
                &*rec,
                rec.clone(),
            )
            .await;
        }
        assert!(rec.sent.lock().unwrap().is_empty(), "no answer as B");
        assert!(rec.opened.lock().unwrap().is_empty(), "no room opened");
        assert!(rec.posted.lock().unwrap().is_empty(), "nothing posted");
    }

    #[tokio::test]
    async fn a_press_while_signed_out_does_nothing() {
        let rec = Arc::new(Recording {
            account: None,
            ..Default::default()
        });
        handle(
            taken("default", &permission_note(), Some(ME)),
            &*rec,
            &*rec,
            rec.clone(),
        )
        .await;
        // A note posted with no account known never acts either.
        let rec2 = Arc::new(Recording::default());
        handle(
            taken("default", &permission_note(), None),
            &*rec2,
            &*rec2,
            rec2.clone(),
        )
        .await;
        assert!(rec.opened.lock().unwrap().is_empty());
        assert!(rec2.opened.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_failure_note_is_posted_for_the_same_account() {
        let rec = Arc::new(Recording {
            refuse: true,
            ..Default::default()
        });
        press(&rec, ACTION_ALLOW_ONCE, &permission_note()).await;
        assert_eq!(rec.posted.lock().unwrap()[0].account.as_deref(), Some(ME));
    }
}
