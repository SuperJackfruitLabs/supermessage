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
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use matrix_sdk::config::RequestConfig;
use matrix_sdk::ruma::api::client::state::get_state_event_for_key;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::member::{MembershipState, RoomMemberEventContent};
use matrix_sdk::ruma::events::StateEventType;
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

/// How long an answer to "may this sender write this room's live turn" is
/// kept. A member who leaves can still draw a live card for this long, and a
/// sender we refused is not asked about again sooner than [`REFUSED_FOR`].
const ALLOWED_FOR: Duration = Duration::from_secs(5 * 60);
const REFUSED_FOR: Duration = Duration::from_secs(60);
/// Past this many remembered answers the whole cache is dropped rather than
/// pruned: it only bounds memory, and a fresh start costs one request each.
const WRITERS_KEPT: usize = 512;
/// The longest the membership lookup may hold up the sync loop.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Remembered answers to "may this sender write this room's live turn".
///
/// The check runs inside the SDK's sync loop: to-device handlers are awaited
/// there, so every request it makes holds up the next room keys and deltas.
/// Remembering answers keeps the cost at one request per room and sender, for
/// an agent streaming several deltas a second and for a stranger repeating a
/// forged one alike.
#[derive(Default)]
struct Writers {
    answers: Mutex<HashMap<(String, String), (bool, Instant)>>,
    /// When each homeserver lookup in the last minute was made.
    lookups: Mutex<VecDeque<Instant>>,
}

/// Homeserver lookups allowed per minute, across all rooms and senders. A
/// sender on another server can make up user ids without end, and each new
/// one would otherwise be a lookup holding up the sync loop. Past the cap the
/// store's word is taken for that delta, unremembered: a sender it holds as
/// joined is shown, anyone else refused, and the next delta asks again once
/// the minute has moved on.
const LOOKUPS_PER_MINUTE: usize = 30;

impl Writers {
    /// Whether one more homeserver lookup fits in the last minute, counting
    /// it when it does.
    fn may_ask(&self, now: Instant) -> bool {
        let mut lookups = self.lookups.lock().unwrap_or_else(|e| e.into_inner());
        while lookups
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= Duration::from_secs(60))
        {
            lookups.pop_front();
        }
        if lookups.len() >= LOOKUPS_PER_MINUTE {
            return false;
        }
        lookups.push_back(now);
        true
    }

    fn cached(&self, room_id: &str, sender: &str, now: Instant) -> Option<bool> {
        let map = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        let (allowed, at) = *map.get(&(room_id.to_string(), sender.to_string()))?;
        let keep = if allowed { ALLOWED_FOR } else { REFUSED_FOR };
        (now.saturating_duration_since(at) < keep).then_some(allowed)
    }

    fn remember(&self, room_id: &str, sender: &str, allowed: bool, now: Instant) {
        let mut map = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= WRITERS_KEPT {
            map.clear();
        }
        map.insert((room_id.to_string(), sender.to_string()), (allowed, now));
    }
}

/// Whether `sender` may write `room_id`'s live turn.
///
/// A to-device event names its room in its own content, and any Matrix user
/// can send one to any device, so the room it names proves nothing. A delta is
/// believed only when the room is one we are joined to and its sender is a
/// joined member of it. Checked before anything else reads the delta, so a
/// refused one cannot move the room's sequence either.
///
/// The local store is believed only when it holds the room's whole member
/// list. Sliding sync loads members lazily and drops that mark whenever a
/// room's timeline has a gap, and a leave inside a gap never reaches the
/// store; so otherwise the homeserver is asked for this one sender's member
/// event (not the whole list), once, with a short timeout and no retries, and
/// the answer is remembered (see [`Writers`]).
async fn may_write(client: &Client, writers: &Writers, room_id: &str, sender: &UserId) -> bool {
    let Ok(room_id) = RoomId::parse(room_id) else {
        return false;
    };
    let Some(room) = client.get_room(&room_id) else {
        return false;
    };
    if room.state() != RoomState::Joined {
        return false;
    }
    let now = Instant::now();
    if let Some(allowed) = writers.cached(room_id.as_str(), sender.as_str(), now) {
        return allowed;
    }
    let allowed = if room.are_members_synced() {
        // The whole list is here: a sender missing from it is not a member.
        room.get_member_no_sync(sender)
            .await
            .ok()
            .flatten()
            .is_some_and(|member| *member.membership() == MembershipState::Join)
    } else {
        if !writers.may_ask(now) {
            // Past the cap, the store's word for this one delta, unremembered:
            // strangers using up the lookups must not silence the agent, and
            // a stale `join` here lasts only until the minute moves on.
            return room
                .get_member_no_sync(sender)
                .await
                .ok()
                .flatten()
                .is_some_and(|member| *member.membership() == MembershipState::Join);
        }
        match joined_on_the_homeserver(client, &room_id, sender).await {
            Some(allowed) => allowed,
            // No answer is not a refusal: remembering it would keep a real
            // agent's card dark until it ran out.
            None => return false,
        }
    };
    writers.remember(room_id.as_str(), sender.as_str(), allowed, now);
    allowed
}

/// Asks the homeserver for `sender`'s member event in `room_id`: `Some(true)`
/// for a `join`, `Some(false)` for any other membership or none at all (a
/// 404), and `None` when there was no answer — an error, a timeout.
async fn joined_on_the_homeserver(
    client: &Client,
    room_id: &RoomId,
    sender: &UserId,
) -> Option<bool> {
    let request = get_state_event_for_key::v3::Request::new(
        room_id.to_owned(),
        StateEventType::RoomMember,
        sender.to_string(),
    );
    let config = RequestConfig::new().timeout(LOOKUP_TIMEOUT).disable_retry();
    match client.send(request).with_request_config(config).await {
        Ok(response) => Some(
            response
                .into_content()
                .deserialize_as_unchecked::<RoomMemberEventContent>()
                .is_ok_and(|content| content.membership == MembershipState::Join),
        ),
        Err(e) if e.client_api_error_kind() == Some(&ErrorKind::NotFound) => Some(false),
        Err(_) => None,
    }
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
    client.add_event_handler_context(std::sync::Arc::new(Writers::default()));

    client.add_event_handler(
        |ev: StreamDeltaToDeviceEvent,
         client: Client,
         writers: Ctx<std::sync::Arc<Writers>>,
         sink: Ctx<Arc<dyn EventSink>>,
         feed: Ctx<TurnFeed>,
         state: Ctx<std::sync::Arc<LiveState>>| async move {
            if !may_write(&client, &writers, &ev.content.room_id, &ev.sender).await {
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
         writers: Ctx<std::sync::Arc<Writers>>,
         sink: Ctx<Arc<dyn EventSink>>,
         feed: Ctx<TurnFeed>,
         state: Ctx<std::sync::Arc<ThoughtState>>| async move {
            if !may_write(&client, &writers, &ev.content.room_id, &ev.sender).await {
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
         writers: Ctx<std::sync::Arc<Writers>>,
         sink: Ctx<Arc<dyn EventSink>>,
         feed: Ctx<TurnFeed>| async move {
            if !may_write(&client, &writers, &ev.content.room_id, &ev.sender).await {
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
/// A to-device event names its room in its own content, and any Matrix user
/// can send one to any device. So a delta is only believed when its sender is a
/// joined member of the room it names, and that room is one we are in.
#[cfg(test)]
mod sender_tests {
    use std::sync::Mutex as StdMutex;

    use matrix_sdk::ruma::{room_id, RoomId, UserId};
    use matrix_sdk::test_utils::mocks::MatrixMockServer;
    use matrix_sdk_test::{event_factory::EventFactory, JoinedRoomBuilder, LeftRoomBuilder};
    use serde_json::json;
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, ResponseTemplate};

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

    impl Shown {
        fn rooms(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    const ROOM: &str = "!agent:example.org";
    const AGENT: &str = "@agent_quill:example.org";
    const STRANGER: &str = "@mallory:example.org";

    fn room() -> &'static RoomId {
        room_id!("!agent:example.org")
    }

    fn user(id: &str) -> matrix_sdk::ruma::OwnedUserId {
        UserId::parse(id).unwrap()
    }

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

    /// The homeserver's answer to "what is `who`'s membership in the room":
    /// `Some(state)`, or a 404 for someone it has no member event for.
    /// `expect` pins how many times it may be asked.
    async fn serve_membership(
        server: &MatrixMockServer,
        who: &str,
        state: Option<&str>,
        expect: impl Into<wiremock::Times>,
    ) {
        // Matched on the local part: how the SDK percent-encodes `@` and `:`
        // in the path is its business.
        let localpart = who.trim_start_matches('@').split(':').next().unwrap();
        let path = format!(
            "^/_matrix/client/v3/rooms/[^/]+/state/m\\.room\\.member/[^/]*{}[^/]*$",
            regex::escape(localpart)
        );
        let response = match state {
            Some(state) => ResponseTemplate::new(200).set_body_json(json!({ "membership": state })),
            None => ResponseTemplate::new(404)
                .set_body_json(json!({ "errcode": "M_NOT_FOUND", "error": "not found" })),
        };
        Mock::given(method("GET"))
            .and(path_regex(path))
            .respond_with(response)
            .expect(expect)
            .mount(server.server())
            .await;
    }

    /// A client joined to `ROOM`, whose local store holds `stored` as joined
    /// members, listening for live events.
    async fn client_in_room(server: &MatrixMockServer, stored: &[&str]) -> (Client, Arc<Shown>) {
        let client = server.client_builder().build().await;
        let f = EventFactory::new().room(room());
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                let mut joined = JoinedRoomBuilder::new(room());
                for member in stored {
                    joined = joined.add_state_event(f.member(&user(member)));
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
            serve_membership(&server, AGENT, Some("join"), ..).await;
            let (client, shown) = client_in_room(&server, &[AGENT]).await;
            send(&server, &client, delta(kind, AGENT, ROOM)).await;
            assert_eq!(shown.rooms(), vec![ROOM.to_string()], "{kind}");
        }
    }

    /// Mutation seen failing: dropping the check from any one handler fails
    /// that handler's kind here.
    #[tokio::test]
    async fn a_sender_outside_the_room_is_not_shown() {
        for kind in KINDS {
            let server = MatrixMockServer::new().await;
            serve_membership(&server, STRANGER, None, ..).await;
            let (client, shown) = client_in_room(&server, &[AGENT]).await;
            send(&server, &client, delta(kind, STRANGER, ROOM)).await;
            assert!(shown.rooms().is_empty(), "{kind}");
        }
    }

    #[tokio::test]
    async fn a_room_we_do_not_know_is_not_shown() {
        for kind in KINDS {
            let server = MatrixMockServer::new().await;
            serve_membership(&server, AGENT, Some("join"), ..).await;
            let (client, shown) = client_in_room(&server, &[AGENT]).await;
            send(
                &server,
                &client,
                delta(kind, AGENT, "!elsewhere:example.org"),
            )
            .await;
            assert!(shown.rooms().is_empty(), "{kind}");
        }
    }

    /// A room we have left is not ours to draw in, whoever writes.
    ///
    /// Mutation seen failing: dropping the `RoomState::Joined` check.
    #[tokio::test]
    async fn a_room_we_have_left_is_not_shown() {
        let server = MatrixMockServer::new().await;
        serve_membership(&server, AGENT, Some("join"), ..).await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_left_room(LeftRoomBuilder::new(room()));
            })
            .await;
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert!(shown.rooms().is_empty());
    }

    /// The store's `join` is only as good as its member list. Sliding sync
    /// loads members lazily and misses a leave inside a timeline gap, so while
    /// the list is not complete the homeserver is asked instead.
    ///
    /// Mutation seen failing: believing the store's `join` whatever
    /// `are_members_synced` says.
    #[tokio::test]
    async fn a_stale_join_in_an_incomplete_store_is_checked() {
        let server = MatrixMockServer::new().await;
        serve_membership(&server, AGENT, Some("leave"), 1).await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert!(shown.rooms().is_empty());
    }

    /// With the room's whole member list in the store, the store is believed
    /// and the homeserver is not asked.
    #[tokio::test]
    async fn a_complete_store_answers_without_asking() {
        let server = MatrixMockServer::new().await;
        serve_membership(&server, AGENT, Some("join"), 0).await;
        let f = EventFactory::new().room(room());
        server
            .mock_get_members()
            .ok(vec![f.member(&user(AGENT)).into_raw()])
            .mount()
            .await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        client
            .get_room(room())
            .unwrap()
            .sync_members()
            .await
            .unwrap();
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert_eq!(shown.rooms(), vec![ROOM.to_string()]);
    }

    /// A stranger repeating deltas costs one request, not one per delta: the
    /// check runs inside the sync loop, so each request holds it up.
    ///
    /// Mutation seen failing: not remembering a refusal.
    #[tokio::test]
    async fn a_repeated_stranger_costs_one_request() {
        let server = MatrixMockServer::new().await;
        serve_membership(&server, STRANGER, None, 1).await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        for _ in 0..5 {
            send(&server, &client, delta(KINDS[0], STRANGER, ROOM)).await;
        }
        assert!(shown.rooms().is_empty());
    }

    /// The agent's own deltas, a few a second, cost one request too.
    ///
    /// Mutation seen failing: not remembering an answer.
    #[tokio::test]
    async fn the_agents_own_stream_costs_one_request() {
        let server = MatrixMockServer::new().await;
        serve_membership(&server, AGENT, Some("join"), 1).await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        for seq in 1..=3u64 {
            let mut d = delta(KINDS[0], AGENT, ROOM);
            d["content"]["seq"] = json!(seq);
            send(&server, &client, d).await;
        }
        assert_eq!(shown.rooms().len(), 3);
    }

    /// A refused delta must not move the room's sequence either: a stranger
    /// sending `seq: 99` would otherwise make the agent's real deltas look
    /// stale.
    ///
    /// Mutation seen failing: checking the sender after `LiveState::accept`.
    #[tokio::test]
    async fn a_refused_delta_does_not_make_the_real_one_stale() {
        let server = MatrixMockServer::new().await;
        serve_membership(&server, STRANGER, None, ..).await;
        serve_membership(&server, AGENT, Some("join"), ..).await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        let mut forged = delta(KINDS[0], STRANGER, ROOM);
        forged["content"]["seq"] = json!(99);
        send(&server, &client, forged).await;
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert_eq!(shown.rooms(), vec![ROOM.to_string()]);
    }

    /// A failed lookup is not an answer: the agent's next delta asks again
    /// rather than staying dark for a minute.
    ///
    /// Mutation seen failing: remembering a failed lookup as a refusal.
    #[tokio::test]
    async fn a_failed_lookup_is_not_remembered() {
        let server = MatrixMockServer::new().await;
        Mock::given(method("GET"))
            .and(path_regex("/state/m\\.room\\.member/"))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(1)
            .expect(1)
            .mount(server.server())
            .await;
        serve_membership(&server, AGENT, Some("join"), 1).await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert!(shown.rooms().is_empty(), "no answer, no card");
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert_eq!(shown.rooms(), vec![ROOM.to_string()]);
    }

    /// A complete member list without the sender is already the answer.
    ///
    /// Mutation seen failing: asking the homeserver whenever the store has no
    /// member event for the sender.
    #[tokio::test]
    async fn a_complete_store_refuses_a_stranger_without_asking() {
        let server = MatrixMockServer::new().await;
        serve_membership(&server, STRANGER, Some("join"), 0).await;
        let f = EventFactory::new().room(room());
        server
            .mock_get_members()
            .ok(vec![f.member(&user(AGENT)).into_raw()])
            .mount()
            .await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        client
            .get_room(room())
            .unwrap()
            .sync_members()
            .await
            .unwrap();
        send(&server, &client, delta(KINDS[0], STRANGER, ROOM)).await;
        assert!(shown.rooms().is_empty());
    }

    /// Strangers using up the lookup cap must not silence the agent: past
    /// the cap, a sender the store holds as joined is believed for that delta.
    ///
    /// Mutation seen failing: refusing every sender once the cap is hit.
    #[tokio::test]
    async fn strangers_using_up_the_cap_do_not_silence_the_agent() {
        let server = MatrixMockServer::new().await;
        serve_membership(&server, AGENT, Some("join"), 0).await;
        Mock::given(method("GET"))
            .and(path_regex("/state/m\\.room\\.member/"))
            .respond_with(
                ResponseTemplate::new(404)
                    .set_body_json(json!({ "errcode": "M_NOT_FOUND", "error": "not found" })),
            )
            .expect(LOOKUPS_PER_MINUTE as u64)
            .mount(server.server())
            .await;
        let (client, shown) = client_in_room(&server, &[AGENT]).await;
        for n in 0..LOOKUPS_PER_MINUTE {
            let stranger = format!("@stranger{n}:elsewhere.org");
            send(&server, &client, delta(KINDS[0], &stranger, ROOM)).await;
        }
        assert!(shown.rooms().is_empty());
        send(&server, &client, delta(KINDS[0], AGENT, ROOM)).await;
        assert_eq!(shown.rooms(), vec![ROOM.to_string()]);
    }

    /// A sender on another server can make up user ids without end, and each
    /// would be one lookup holding up the sync loop. So lookups are capped
    /// per minute across all rooms and senders.
    #[test]
    fn lookups_are_capped_per_minute() {
        let writers = Writers::default();
        let now = std::time::Instant::now();
        for _ in 0..LOOKUPS_PER_MINUTE {
            assert!(writers.may_ask(now));
        }
        assert!(!writers.may_ask(now), "the cap holds");
        assert!(writers.may_ask(now + Duration::from_secs(60)), "and lifts");
    }

    /// Who was refused or allowed is remembered for a while, not for good: a
    /// member who leaves stops writing once the answer runs out.
    #[test]
    fn an_answer_runs_out() {
        let writers = Writers::default();
        let now = std::time::Instant::now();
        writers.remember(ROOM, AGENT, true, now);
        assert_eq!(writers.cached(ROOM, AGENT, now), Some(true));
        assert_eq!(writers.cached(ROOM, AGENT, now + ALLOWED_FOR), None);
        writers.remember(ROOM, STRANGER, false, now);
        assert_eq!(writers.cached(ROOM, STRANGER, now + REFUSED_FOR), None);
    }
}
