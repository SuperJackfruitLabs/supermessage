//! The live view of an agent's turn, while it is still being written.
//!
//! AgentPod's bridge pushes a turn's text to the reader's own devices as it
//! arrives, and sends the finished answer to the room once — see that project's
//! `matrix-as/live.ts` for why the stream and the durable record are separate
//! channels rather than a message edited repeatedly in place.
//!
//! What arrives here is therefore **not history**. It is never stored, never
//! paginated, never searched, and a device that was asleep simply misses it and
//! sees the real message instead. Everything in this module is a hint about a
//! message that has not landed yet; the timeline remains the only source of
//! truth about what was said.
//!
//! ## Why the deltas are cumulative
//!
//! To-device delivery is at-least-once and carries no ordering guarantee. Each
//! delta therefore carries the whole answer so far, and a sequence number: apply
//! the highest `seq` seen and the result is correct however the deltas arrived,
//! including not at all. An increment would let one dropped or reordered
//! message corrupt the text with nothing able to notice.

use std::sync::Arc;

use crate::event::{CoreEvent, EventSink};
use crate::turns::{now_ms, TurnBook, TurnInput, TurnStep};

use std::collections::HashMap;
use std::sync::Mutex;

use matrix_sdk::event_handler::{Ctx, EventHandlerHandle};
use matrix_sdk::ruma::events::macros::EventContent;
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::{RoomId, UserId};
use matrix_sdk::{Client, RoomState};
use serde::{Deserialize, Serialize};

/// One delta of a turn in progress, as AgentPod sends it.
///
/// The type is `dev.agentpod.stream.delta`: an AgentPod-specific event, not a
/// Matrix one, and deliberately namespaced so no future spec event can collide
/// with it. A homeserver without AgentPod on it simply never sends this.
#[derive(Clone, Debug, Deserialize, Serialize, EventContent)]
#[ruma_event(type = "dev.agentpod.stream.delta", kind = ToDevice)]
pub struct StreamDeltaToDeviceEventContent {
    /// The room whose agent is writing. A reader watching another room ignores
    /// it — the delta is addressed to a *device*, not to a room.
    pub room_id: String,
    /// The ACP session this turn belongs to. A new turn restarts at `seq: 1`,
    /// so this is what distinguishes "a fresh answer" from "more of the last".
    pub session_id: String,
    /// Monotonic within a turn; see the module comment for why it is what makes
    /// unordered delivery safe.
    pub seq: u64,
    /// Everything the agent has said this turn, not the increment.
    pub text: String,
    /// The last delta of a turn: the room now holds the real message, so the
    /// live view has served its purpose and should give way to it.
    pub done: bool,
}

/// What the webview is told when a turn moves.
///
/// Mirrors the wire event rather than wrapping it, minus the session id, which
/// the UI has no use for: it renders per room, and a room has one agent
/// writing at a time.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LivePayload {
    pub room_id: String,
    pub seq: u64,
    pub text: String,
    pub done: bool,
}

/// Tauri event channel carrying live turn text to the webview.
pub const LIVE_EVENT: &str = "sm://live";

/// One delta of a turn's *reasoning*, as AgentPod sends it.
///
/// Byte-for-byte the same body as a stream delta, and a different type. The
/// shape is reused so everything below — `supersedes`, `starts_new_turn`,
/// `LiveState`, and the webview's reveal pacing — works on it unchanged. The
/// type differs because a reader must be able to tell an agent's thinking from
/// its answer, and because the two arrive interleaved.
///
/// Reasoning never reaches a room at all, on either side of the bridge. It is
/// watchable while it happens and then gone; the console's transcript is where
/// it is kept.
#[derive(Clone, Debug, Deserialize, Serialize, EventContent)]
#[ruma_event(type = "dev.agentpod.thought.delta", kind = ToDevice)]
pub struct ThoughtDeltaToDeviceEventContent {
    pub room_id: String,
    pub session_id: String,
    pub seq: u64,
    /// Everything the agent has thought this turn, not the increment.
    pub text: String,
    pub done: bool,
}

/// One tool call's state, as AgentPod sends it.
#[derive(Clone, Debug, Deserialize, Serialize, EventContent)]
#[ruma_event(type = "dev.agentpod.tool.update", kind = ToDevice)]
pub struct ToolUpdateToDeviceEventContent {
    pub room_id: String,
    pub session_id: String,
    /// Monotonic within a turn. Carried for the webview to order by; see
    /// `listen` for why this channel is not de-duplicated here.
    pub seq: u64,
    /// The identity later updates merge onto.
    pub tool_call_id: String,
    pub title: String,
    /// ACP's tool kind. Absent when the harness did not say, and opaque display
    /// text when it did — never switched on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// `pending` | `in_progress` | `completed` | `failed`, passed through as a
    /// string so a harness inventing a fifth lands as unknown rather than as a
    /// deserialization failure that would drop the whole event.
    pub status: String,
    #[serde(default)]
    pub locations: Vec<String>,
    // No `input` or `output`: treaty's dev.agentpod.tool.update has neither,
    // and no producer sends them. A sender that adds one is ignored.
}

/// Where one tool call is, in the reader's terms.
///
/// ACP's `status` is wire vocabulary (`in_progress`), and every host used to
/// print it as it arrived or rewrite it by hand: iOS showed `in_progress`,
/// Android the same, and the desktop `IN PROGRESS`. The phase is decided
/// here, once, and a host picks a glyph and a colour from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, uniffi::Enum)]
#[serde(rename_all = "camelCase")]
pub enum ToolPhase {
    /// `pending`: announced, not started.
    Queued,
    /// `in_progress`.
    Running,
    /// `completed`.
    Done,
    /// `failed`. The one phase a host colours.
    Failed,
    /// A status this build was not taught. Shown as neutral, never guessed at.
    Unknown,
}

impl ToolPhase {
    pub fn from_status(status: &str) -> Self {
        match status {
            "pending" => Self::Queued,
            "in_progress" => Self::Running,
            "completed" => Self::Done,
            "failed" => Self::Failed,
            _ => Self::Unknown,
        }
    }

    /// The word a host shows beside the call. User-visible copy.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Unknown => "Working",
        }
    }
}

/// What the webview is told when a tool call moves.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolPayload {
    pub room_id: String,
    pub seq: u64,
    pub tool_call_id: String,
    pub title: String,
    pub kind: Option<String>,
    /// ACP's raw status, kept for ordering logic that predates [`ToolPhase`].
    /// Not for display — see [`Self::phase`] and [`Self::status_label`].
    pub status: String,
    pub phase: ToolPhase,
    /// [`ToolPhase::label`], carried so a host renders it rather than
    /// spelling its own.
    pub status_label: String,
    pub locations: Vec<String>,
}

impl ToolPayload {
    /// What a host is told for a tool update as it arrived: the phase and its
    /// word decided here.
    pub fn from_wire(content: ToolUpdateToDeviceEventContent) -> Self {
        let phase = ToolPhase::from_status(&content.status);
        Self {
            room_id: content.room_id,
            seq: content.seq,
            tool_call_id: content.tool_call_id,
            title: content.title,
            kind: content.kind,
            phase,
            status_label: phase.label().to_string(),
            status: content.status,
            locations: content.locations,
        }
    }
}

/// Tauri event channel carrying an agent's reasoning to the webview.
pub const THOUGHT_EVENT: &str = "sm://thought";

/// Tauri event channel carrying tool-call state to the webview.
pub const TOOL_EVENT: &str = "sm://tool";

/// Whether a delta is newer than what the receiver already has for this turn.
///
/// Pure, and the only rule worth testing here: `seq` decides, never arrival
/// order. Equal sequences are rejected too — a duplicate carries no new text by
/// construction, and re-rendering on it would be work for nothing.
pub fn supersedes(incoming_seq: u64, current_seq: Option<u64>) -> bool {
    match current_seq {
        None => true,
        Some(current) => incoming_seq > current,
    }
}

/// Whether a delta belongs to a different turn than the one being shown.
///
/// A turn restarts at `seq: 1`, so a lower sequence is not a stale delta but
/// the beginning of a new answer — the one case where "older" must be accepted
/// rather than dropped. Keyed on the session, because that is what actually
/// changes between turns.
pub fn starts_new_turn(incoming_session: &str, current_session: Option<&str>) -> bool {
    match current_session {
        None => true,
        Some(current) => incoming_session != current,
    }
}

/// What has been shown per room, so a stale or repeated delta can be dropped
/// before it crosses IPC.
///
/// Held in the core rather than the webview deliberately: the rules are two
/// pure functions with tests, and keeping them here means the webview receives
/// only deltas that are actually news. A room is forgotten when its turn ends,
/// so this cannot grow with the number of rooms a session has ever seen.
#[derive(Debug, Default)]
pub struct LiveState {
    seen: Mutex<HashMap<String, (String, u64)>>,
}

impl LiveState {
    /// Whether this delta is worth showing, recording it if so.
    pub fn accept(&self, room_id: &str, session_id: &str, seq: u64, done: bool) -> bool {
        let mut seen = self
            .seen
            .lock()
            .expect("live-stream state lock poisoned by an earlier panic");

        let current = seen.get(room_id);
        let fresh = match current {
            Some((session, _)) if starts_new_turn(session_id, Some(session.as_str())) => true,
            Some((_, last_seq)) => supersedes(seq, Some(*last_seq)),
            None => true,
        };
        if !fresh {
            return false;
        }

        if done {
            // The turn is over and the room holds the real message. Forgetting
            // the room now is what keeps this map the size of "turns in
            // flight" rather than "rooms ever streamed into".
            seen.remove(room_id);
        } else {
            seen.insert(room_id.to_string(), (session_id.to_string(), seq));
        }
        true
    }
}

/// The reasoning channel's own [`LiveState`].
///
/// A newtype rather than a second `Arc<LiveState>`, because
/// `add_event_handler_context` keys contexts **by type**: registering the same
/// type twice would hand both handlers the same map, and an answer delta and a
/// thought delta for one room would evict each other's sequence number — each
/// stream dropping roughly half of the other's deltas as stale.
#[derive(Debug, Default)]
pub struct ThoughtState(LiveState);

impl ThoughtState {
    /// Whether this reasoning delta is worth showing. Same rules as the answer's.
    pub fn accept(&self, room_id: &str, session_id: &str, seq: u64, done: bool) -> bool {
        self.0.accept(room_id, session_id, seq, done)
    }
}

/// The turn book as one `listen` call sees it: the book, and the sign-in it
/// was created for.
///
/// The book is session-owned and outlives the client, so a handler of an old
/// client can still be running when the account signs out and in again. It
/// carries the generation it was registered under, and the book refuses it
/// once `clear` has moved on (see [`TurnBook::apply_in`]).
#[derive(Clone)]
struct TurnFeed {
    book: Arc<TurnBook>,
    generation: u64,
}

/// Records `input` in the turn book and, when the book accepts it, tells the
/// host: the turn update first, then `raw`.
///
/// The update goes **first** so a host that starts afresh on a new `turn_id`
/// does so before the text that began the turn arrives, rather than wiping it.
/// An input the book refuses (a tool report the network delivered late, or
/// anything from a sign-in that has ended) reaches no host at all.
fn deliver(
    sink: &Arc<dyn EventSink>,
    turns: &TurnBook,
    generation: u64,
    room_id: &str,
    sender: &str,
    input: TurnInput,
    raw: CoreEvent,
) {
    let outcome = turns.apply_in_from(generation, room_id, Some(sender), input);
    if !outcome.accepted {
        return;
    }
    if let Some(update) = outcome.update {
        sink.emit(CoreEvent::Turn(update));
    }
    sink.emit(raw);
}

/// Whether `sender` may write `room_id`'s live turn.
///
/// A to-device event names its room in its own content, and any Matrix user
/// can send one to any device, so the room it names proves nothing. A delta is
/// believed only when the room is one we are joined to and its sender is a
/// joined member of it. Checked before anything else reads the delta, so a
/// refused one cannot move the room's sequence either.
///
/// Sliding sync loads members lazily, so a sender the local store has not seen
/// is looked up on the homeserver. The SDK fetches a room's members once and
/// reads its store after that, so a stranger repeating deltas costs at most one
/// request per room.
async fn may_write(client: &Client, room_id: &str, sender: &UserId) -> bool {
    let Ok(room_id) = RoomId::parse(room_id) else {
        return false;
    };
    let Some(room) = client.get_room(&room_id) else {
        return false;
    };
    if room.state() != RoomState::Joined {
        return false;
    }
    let member = match room.get_member_no_sync(sender).await {
        Ok(Some(member)) => Some(member),
        Ok(None) => room.get_member(sender).await.ok().flatten(),
        Err(_) => None,
    };
    member.is_some_and(|member| *member.membership() == MembershipState::Join)
}

/// Listen for live turn text and forward it to the webview.
///
/// Registered against the client, so it dies with the session — a logout
/// rebuilds the client and takes this with it. Every delta also goes into
/// `turns`, which does not die with the client: its handlers are bound to the
/// book's generation at this call and stop writing when it is cleared.
pub fn listen(
    client: &Client,
    sink: Arc<dyn EventSink>,
    turns: Arc<TurnBook>,
) -> EventHandlerHandle {
    let generation = turns.generation();
    client.add_event_handler_context(sink);
    client.add_event_handler_context(TurnFeed {
        book: turns,
        generation,
    });
    client.add_event_handler_context(std::sync::Arc::new(LiveState::default()));
    client.add_event_handler_context(std::sync::Arc::new(ThoughtState::default()));

    client.add_event_handler(
        |ev: StreamDeltaToDeviceEvent,
         client: Client,
         sink: Ctx<Arc<dyn EventSink>>,
         feed: Ctx<TurnFeed>,
         state: Ctx<std::sync::Arc<LiveState>>| async move {
            if !may_write(&client, &ev.content.room_id, &ev.sender).await {
                return;
            }
            let content = ev.content;
            if !state.accept(
                &content.room_id,
                &content.session_id,
                content.seq,
                content.done,
            ) {
                return;
            }

            let input = TurnInput::Answer {
                seq: content.seq,
                done: content.done,
                at_ms: now_ms(),
            };
            let payload = LivePayload {
                room_id: content.room_id,
                seq: content.seq,
                text: content.text,
                done: content.done,
            };
            let room_id = payload.room_id.clone();
            deliver(
                &sink,
                &feed.book,
                feed.generation,
                &room_id,
                ev.sender.as_str(),
                input,
                CoreEvent::Live(payload),
            );
        },
    );

    client.add_event_handler(
        |ev: ThoughtDeltaToDeviceEvent,
         client: Client,
         sink: Ctx<Arc<dyn EventSink>>,
         feed: Ctx<TurnFeed>,
         state: Ctx<std::sync::Arc<ThoughtState>>| async move {
            if !may_write(&client, &ev.content.room_id, &ev.sender).await {
                return;
            }
            let content = ev.content;
            if !state.accept(
                &content.room_id,
                &content.session_id,
                content.seq,
                content.done,
            ) {
                return;
            }

            let input = TurnInput::Thought {
                seq: content.seq,
                text: content.text.clone(),
                done: content.done,
                at_ms: now_ms(),
            };
            let payload = LivePayload {
                room_id: content.room_id,
                seq: content.seq,
                text: content.text,
                done: content.done,
            };
            let room_id = payload.room_id.clone();
            deliver(
                &sink,
                &feed.book,
                feed.generation,
                &room_id,
                ev.sender.as_str(),
                input,
                CoreEvent::Thought(payload),
            );
        },
    );

    // Not de-duplicated by `LiveState`, unlike the two text channels.
    //
    // `LiveState` forgets a room when a turn ends, and it learns that from a
    // delta's `done`. A tool update has no `done`: the turn ends elsewhere. So a
    // room's last tool sequence would outlive its turn, and the next turn —
    // whose counter restarts at 1 — would have every update dropped as stale.
    //
    // The turn book decides instead (`core::turns`): it knows where a turn ends
    // (a `done`, the agent's reply landing, or the time limit), so a report is
    // judged per tool call id against the turn it belongs to, and one it
    // refuses as stale is not forwarded at all.
    client.add_event_handler(
        |ev: ToolUpdateToDeviceEvent,
         client: Client,
         sink: Ctx<Arc<dyn EventSink>>,
         feed: Ctx<TurnFeed>| async move {
            if !may_write(&client, &ev.content.room_id, &ev.sender).await {
                return;
            }
            let payload = ToolPayload::from_wire(ev.content);
            let input = TurnInput::Tool {
                step: TurnStep::from_payload(&payload),
                at_ms: now_ms(),
            };
            let room_id = payload.room_id.clone();
            deliver(
                &sink,
                &feed.book,
                feed.generation,
                &room_id,
                ev.sender.as_str(),
                input,
                CoreEvent::Tool(payload),
            );
        },
    )
}

#[cfg(test)]
mod tool_phase_tests {
    use super::*;

    #[test]
    fn acp_statuses_become_reader_words() {
        assert_eq!(ToolPhase::from_status("pending"), ToolPhase::Queued);
        assert_eq!(ToolPhase::from_status("in_progress"), ToolPhase::Running);
        assert_eq!(ToolPhase::from_status("completed"), ToolPhase::Done);
        assert_eq!(ToolPhase::from_status("failed"), ToolPhase::Failed);
        assert_eq!(ToolPhase::from_status("in_progress").label(), "Running");
        assert_eq!(ToolPhase::from_status("completed").label(), "Done");
    }

    #[test]
    fn an_unknown_status_is_neutral_and_never_shown_raw() {
        let phase = ToolPhase::from_status("paused_for_budget");
        assert_eq!(phase, ToolPhase::Unknown);
        assert!(!phase.label().contains('_'));
    }
}

#[cfg(test)]
mod activity_tests {
    use super::*;

    /// The reasoning channel keeps its own record of what a room has shown.
    ///
    /// `add_event_handler_context` keys contexts by type, so a second
    /// `Arc<LiveState>` would have been *the same* map: an agent answering and
    /// thinking at once writes both channels for one room, and each delta would
    /// have evicted the other's sequence number. Roughly half of both streams
    /// would vanish, and the half that survived would look like a network
    /// problem rather than a bug.
    #[test]
    fn the_two_text_channels_do_not_evict_each_other() {
        let answer = LiveState::default();
        let thought = ThoughtState::default();

        assert!(answer.accept("!r", "s1", 1, false));
        assert!(answer.accept("!r", "s1", 2, false));

        // The reasoning channel has seen nothing for this room, so its own
        // first delta is news even though the answer is already at seq 2.
        assert!(thought.accept("!r", "s1", 1, false));
        assert!(thought.accept("!r", "s1", 2, false));

        // And neither has been set back by the other.
        assert!(!answer.accept("!r", "s1", 2, false));
        assert!(!thought.accept("!r", "s1", 2, false));
    }

    #[test]
    fn reasoning_follows_the_same_staleness_rules_as_an_answer() {
        let thought = ThoughtState::default();
        assert!(thought.accept("!r", "s1", 5, false));
        // Older: a duplicate the network delivered twice.
        assert!(!thought.accept("!r", "s1", 4, false));
        // A new turn restarts at 1, and is not stale.
        assert!(thought.accept("!r", "s2", 1, false));
    }

    #[test]
    fn a_finished_turn_is_forgotten_on_the_reasoning_channel_too() {
        let thought = ThoughtState::default();
        assert!(thought.accept("!r", "s1", 1, false));
        assert!(thought.accept("!r", "s1", 2, true));
        // Forgotten, so the same session's next turn starts clean rather than
        // being judged against a sequence that no longer means anything.
        assert!(thought.accept("!r", "s1", 1, false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sequence_decides_not_the_arrival_order() {
        // The property that makes unordered to-device delivery safe.
        assert!(supersedes(2, Some(1)));
        assert!(!supersedes(1, Some(2)));
        assert!(supersedes(7, None));
    }

    #[test]
    fn a_repeated_delta_is_not_worth_re_rendering() {
        // At-least-once delivery means the same delta can arrive twice; it
        // carries identical text, so applying it again is work for nothing.
        assert!(!supersedes(3, Some(3)));
    }

    #[test]
    fn state_drops_a_stale_delta_and_keeps_a_newer_one() {
        let state = LiveState::default();

        assert!(state.accept("!r", "s1", 1, false));
        assert!(state.accept("!r", "s1", 2, false));
        assert!(!state.accept("!r", "s1", 2, false), "a repeat is not news");
        assert!(
            !state.accept("!r", "s1", 1, false),
            "an out-of-order delta is not news"
        );
    }

    #[test]
    fn state_accepts_the_first_delta_of_the_next_turn_despite_its_lower_sequence() {
        // Every turn restarts at 1, so without the session check the whole of a
        // second answer would be dropped as stale.
        let state = LiveState::default();

        assert!(state.accept("!r", "s1", 4, false));
        assert!(state.accept("!r", "s2", 1, false));
    }

    #[test]
    fn state_forgets_a_room_once_its_turn_is_done() {
        // Otherwise the map grows with every room ever streamed into, and a
        // later turn in the same session would be measured against a sequence
        // from minutes ago.
        let state = LiveState::default();

        assert!(state.accept("!r", "s1", 3, true));
        assert!(
            state.accept("!r", "s1", 1, false),
            "the next turn starts clean"
        );
    }

    #[test]
    fn state_tracks_rooms_independently() {
        let state = LiveState::default();

        assert!(state.accept("!a", "s1", 5, false));
        assert!(
            state.accept("!b", "s2", 1, false),
            "another room is not behind"
        );
    }

    #[test]
    fn a_new_turn_is_recognised_by_its_session_not_its_sequence() {
        // Every turn restarts at 1. Without this, the first delta of a new
        // answer would look like a stale delta of the old one and be dropped —
        // and the reader would watch nothing happen while the agent wrote.
        assert!(starts_new_turn("session-2", Some("session-1")));
        assert!(!starts_new_turn("session-1", Some("session-1")));
        assert!(starts_new_turn("session-1", None));
    }
}

#[cfg(test)]
mod tool_wire_tests {
    use super::{ToolPayload, ToolUpdateToDeviceEventContent};
    use crate::turns::TurnStep;
    use serde_json::json;

    /// treaty's dev.agentpod.tool.update has no `input` or `output`, and no
    /// producer sends either: a sender that adds them is not drawn.
    #[test]
    fn a_tools_input_and_output_are_not_read() {
        let content: ToolUpdateToDeviceEventContent = serde_json::from_value(json!({
            "room_id": "!r:x", "session_id": "s", "seq": 1, "tool_call_id": "t1",
            "title": "Run tests", "status": "completed", "locations": [],
            "input": "cargo test", "output": "ok",
        }))
        .expect("unknown keys are ignored");
        let payload = ToolPayload::from_wire(content);
        let wire = serde_json::to_value(&payload).unwrap();
        assert!(wire.get("input").is_none() && wire.get("output").is_none());
        assert!(!TurnStep::from_payload(&payload).has_detail);
    }
}

#[cfg(test)]
mod deliver_tests {
    use std::sync::Mutex as StdMutex;

    use super::*;
    use crate::live::ToolPhase;

    #[derive(Default)]
    struct Recorder(StdMutex<Vec<&'static str>>);

    impl EventSink for Recorder {
        fn emit(&self, event: CoreEvent) {
            let name = match event {
                CoreEvent::Turn(_) => "turn",
                CoreEvent::Live(_) => "live",
                CoreEvent::Thought(_) => "thought",
                CoreEvent::Tool(_) => "tool",
                _ => "other",
            };
            self.0.lock().unwrap().push(name);
        }
    }

    fn recorder() -> (Arc<Recorder>, Arc<dyn EventSink>) {
        let rec = Arc::new(Recorder::default());
        let sink: Arc<dyn EventSink> = rec.clone();
        (rec, sink)
    }

    fn payload(seq: u64) -> LivePayload {
        LivePayload {
            room_id: "!r:x".into(),
            seq,
            text: "hi".into(),
            done: false,
        }
    }

    fn tool_payload(seq: u64, phase: ToolPhase) -> ToolPayload {
        ToolPayload {
            room_id: "!r:x".into(),
            seq,
            tool_call_id: "t1".into(),
            title: "Read".into(),
            kind: None,
            status: String::new(),
            phase,
            status_label: String::new(),
            locations: Vec::new(),
        }
    }

    fn tool_input(p: &ToolPayload) -> TurnInput {
        TurnInput::Tool {
            step: TurnStep::from_payload(p),
            at_ms: 1,
        }
    }

    /// Mutation seen failing: emitting `raw` before the update fails the
    /// order assertion (`["live", "turn"]`).
    #[test]
    fn the_turn_update_goes_out_before_the_delta_that_caused_it() {
        let (rec, sink) = recorder();
        let book = TurnBook::default();
        deliver(
            &sink,
            &book,
            book.generation(),
            "!r:x",
            "@atlas:x",
            TurnInput::Answer {
                seq: 1,
                done: false,
                at_ms: 1,
            },
            CoreEvent::Live(payload(1)),
        );
        assert_eq!(*rec.0.lock().unwrap(), ["turn", "live"]);
        // A second delta changes nothing in the summary: the text only.
        deliver(
            &sink,
            &book,
            book.generation(),
            "!r:x",
            "@atlas:x",
            TurnInput::Answer {
                seq: 2,
                done: false,
                at_ms: 2,
            },
            CoreEvent::Live(payload(2)),
        );
        assert_eq!(*rec.0.lock().unwrap(), ["turn", "live", "live"]);
    }

    /// Mutation seen failing: emitting `raw` whatever the book said fails the
    /// assertion that nothing more was emitted.
    #[test]
    fn a_late_tool_report_reaches_no_host() {
        let (rec, sink) = recorder();
        let book = TurnBook::default();
        let generation = book.generation();
        let done = tool_payload(5, ToolPhase::Done);
        deliver(
            &sink,
            &book,
            generation,
            "!r:x",
            "@atlas:x",
            tool_input(&done),
            CoreEvent::Tool(done),
        );
        let seen = rec.0.lock().unwrap().len();
        let late = tool_payload(4, ToolPhase::Running);
        deliver(
            &sink,
            &book,
            generation,
            "!r:x",
            "@atlas:x",
            tool_input(&late),
            CoreEvent::Tool(late),
        );
        assert_eq!(rec.0.lock().unwrap().len(), seen, "a stale report went out");
    }

    /// New: the race the sent-this-session state had. A handler of the old
    /// client still running after sign-out and sign-in must reach neither the
    /// new book nor the host.
    ///
    /// Mutation seen failing: `deliver` calling `apply` (ignoring the
    /// generation) fails both assertions.
    #[test]
    fn a_late_event_from_the_old_sign_in_reaches_neither_book_nor_host() {
        let (rec, sink) = recorder();
        let book = TurnBook::default();
        let old = book.generation();
        book.clear();
        deliver(
            &sink,
            &book,
            old,
            "!r:x",
            "@atlas:x",
            TurnInput::Answer {
                seq: 1,
                done: false,
                at_ms: 1,
            },
            CoreEvent::Live(payload(1)),
        );
        assert!(rec.0.lock().unwrap().is_empty(), "the old session spoke");
        assert_eq!(book.snapshot("!r:x"), None, "the old session fed the book");
    }

    /// The sender of the delta reaches the turn's summary through `deliver`.
    ///
    /// Mutation seen failing: `deliver` passing `None` as the sender fails
    /// the assertion (the summary then has no `agent_id`).
    #[test]
    fn deliver_names_the_sender_as_the_turns_writer() {
        let (_rec, sink) = recorder();
        let book = TurnBook::default();
        deliver(
            &sink,
            &book,
            book.generation(),
            "!r:x",
            "@quill:x",
            TurnInput::Answer {
                seq: 1,
                done: false,
                at_ms: 1,
            },
            CoreEvent::Live(payload(1)),
        );
        let summary = book.snapshot("!r:x").unwrap().summary;
        assert_eq!(summary.agent_id.as_deref(), Some("@quill:x"));
    }
}

/// Who may write a room's live turn.
///
/// A to-device event names its room in its content, and any Matrix user can
/// send one to any device. So a delta is only believed when its sender is a
/// joined member of the room it names, and that room is one we are in.
#[cfg(test)]
mod sender_tests {
    use std::sync::Mutex as StdMutex;

    use matrix_sdk::ruma::events::room::member::MembershipState;
    use matrix_sdk::ruma::room_id;
    use matrix_sdk::test_utils::mocks::MatrixMockServer;
    use matrix_sdk_test::{event_factory::EventFactory, JoinedRoomBuilder};
    use serde_json::json;

    use super::*;

    /// The rooms whose live text, reasoning or tool rows reached the host.
    #[derive(Default)]
    struct Shown(StdMutex<Vec<String>>);

    impl EventSink for Shown {
        fn emit(&self, event: CoreEvent) {
            let room = match event {
                CoreEvent::Live(p) | CoreEvent::Thought(p) => p.room_id,
                CoreEvent::Tool(p) => p.room_id,
                _ => return,
            };
            self.0.lock().unwrap().push(room);
        }
    }

    const ROOM: &str = "!agent:example.org";
    const AGENT: &str = "@agent_quill:example.org";
    const STRANGER: &str = "@mallory:example.org";

    fn delta(kind: &str, sender: &str, room: &str) -> serde_json::Value {
        let content = match kind {
            "dev.agentpod.tool.update" => json!({
                "room_id": room, "session_id": "s1", "seq": 1,
                "tool_call_id": "t1", "title": "Read", "kind": null,
                "status": "in_progress", "locations": [],
            }),
            _ => json!({
                "room_id": room, "session_id": "s1", "seq": 1,
                "text": "hello", "done": false,
            }),
        };
        json!({ "type": kind, "sender": sender, "content": content })
    }

    const KINDS: [&str; 3] = [
        "dev.agentpod.stream.delta",
        "dev.agentpod.thought.delta",
        "dev.agentpod.tool.update",
    ];

    /// A client in `ROOM`, whose local store knows `members` as joined, and
    /// whose homeserver answers `/members` with `fetched`.
    async fn client_in_room(
        server: &MatrixMockServer,
        members: &[&str],
        fetched: &[(&str, MembershipState)],
    ) -> (Client, Arc<Shown>) {
        let client = server.client_builder().build().await;
        let room = room_id!("!agent:example.org");
        let f = EventFactory::new().room(room);
        let fetched = fetched
            .iter()
            .map(|(user, state)| {
                f.member(&matrix_sdk::ruma::UserId::parse(*user).unwrap())
                    .membership(state.clone())
                    .into_raw()
            })
            .collect();
        server.mock_get_members().ok(fetched).mount().await;
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                let mut joined = JoinedRoomBuilder::new(room);
                for member in members {
                    joined = joined.add_state_event(
                        f.member(&matrix_sdk::ruma::UserId::parse(*member).unwrap()),
                    );
                }
                builder.add_joined_room(joined);
            })
            .await;
        let shown = Arc::new(Shown::default());
        let sink: Arc<dyn EventSink> = shown.clone();
        listen(&client, sink, Arc::new(TurnBook::default()));
        (client, shown)
    }

    async fn send(server: &MatrixMockServer, client: &Client, event: serde_json::Value) {
        server
            .mock_sync()
            .ok_and_run(client, |builder| {
                builder.add_to_device_event(event);
            })
            .await;
    }

    #[tokio::test]
    async fn a_joined_member_writes_the_live_turn() {
        for kind in KINDS {
            let server = MatrixMockServer::new().await;
            let (client, shown) = client_in_room(&server, &[AGENT], &[]).await;
            send(&server, &client, delta(kind, AGENT, ROOM)).await;
            assert_eq!(*shown.0.lock().unwrap(), vec![ROOM.to_string()], "{kind}");
        }
    }

    /// Mutation seen failing: dropping the check from any one handler fails
    /// that handler's kind here.
    #[tokio::test]
    async fn a_sender_outside_the_room_is_not_shown() {
        for kind in KINDS {
            let server = MatrixMockServer::new().await;
            let (client, shown) =
                client_in_room(&server, &[AGENT], &[(AGENT, MembershipState::Join)]).await;
            send(&server, &client, delta(kind, STRANGER, ROOM)).await;
            assert!(shown.0.lock().unwrap().is_empty(), "{kind}");
        }
    }

    #[tokio::test]
    async fn a_room_we_are_not_in_is_not_shown() {
        for kind in KINDS {
            let server = MatrixMockServer::new().await;
            let (client, shown) = client_in_room(&server, &[AGENT], &[]).await;
            send(
                &server,
                &client,
                delta(kind, AGENT, "!elsewhere:example.org"),
            )
            .await;
            assert!(shown.0.lock().unwrap().is_empty(), "{kind}");
        }
    }

    /// A member who has left can no longer write: the store's `leave` is
    /// believed rather than looked up again.
    #[tokio::test]
    async fn a_member_who_left_is_not_shown() {
        let server = MatrixMockServer::new().await;
        let (client, shown) =
            client_in_room(&server, &[], &[(AGENT, MembershipState::Leave)]).await;
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert!(shown.0.lock().unwrap().is_empty());
    }

    /// Sliding sync loads members lazily, so a writer the local store has
    /// not seen yet is looked up on the homeserver rather than refused.
    ///
    /// Mutation seen failing: reading the local store only refuses it.
    #[tokio::test]
    async fn a_member_the_store_has_not_loaded_is_looked_up() {
        let server = MatrixMockServer::new().await;
        let (client, shown) = client_in_room(&server, &[], &[(AGENT, MembershipState::Join)]).await;
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert_eq!(*shown.0.lock().unwrap(), vec![ROOM.to_string()]);
    }

    /// A refused delta must not move the room's sequence either: a stranger
    /// sending `seq: 99` would otherwise make the agent's real deltas look
    /// stale.
    ///
    /// Mutation seen failing: checking the sender after `LiveState::accept`.
    #[tokio::test]
    async fn a_refused_delta_does_not_make_the_real_one_stale() {
        let server = MatrixMockServer::new().await;
        let (client, shown) =
            client_in_room(&server, &[AGENT], &[(AGENT, MembershipState::Join)]).await;
        let mut forged = delta(KINDS[0], STRANGER, ROOM);
        forged["content"]["seq"] = json!(99);
        send(&server, &client, forged).await;
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert_eq!(*shown.0.lock().unwrap(), vec![ROOM.to_string()]);
    }
}
