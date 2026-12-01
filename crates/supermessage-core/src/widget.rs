//! What the home- and Lock Screen widgets show, decided once for every
//! process that writes it.
//!
//! Three processes write the widgets' snapshot on iOS, and they must agree
//! about what it says:
//!
//! - **the app**, while it runs, from the roster ([`apply_roster`]) and the
//!   open room ([`apply_timeline`]) — the authoritative picture of who the
//!   agents are and what each last said;
//! - **the Notification Service Extension**, once per push
//!   ([`apply_notification`]) — the only writer while the app is suspended,
//!   which since the app pauses sync in the background is most of the time;
//! - **a widget's button**, through the app ([`mark_answered`],
//!   [`answer_for`]).
//!
//! Each hands in the stored snapshot (JSON, from a file in the App Group the
//! host reads and writes under a lock) and gets back the next one plus whether
//! anything changed and whether the widgets are worth reloading. The host
//! decides nothing: which push is a decision, what a line says, when an agent
//! goes idle, which answers a button may send, and when a stored write is
//! older than the one it would replace are all here.
//!
//! ## Answered is not resolved
//!
//! A tap on a widget's Approve delivers a decision; only the board's receipt
//! (`dev.superpipeline.gate.outcome.v1`, see [`crate::gate_outcome`]) says the
//! gate is over. So a tapped gate stays in the snapshot, marked answered and
//! out of the count, until that receipt is pushed or read — and says
//! "waiting for the board", never "Approved". A permission request has no
//! receipt; the answer is the message itself, so once sent it is shown as
//! sent and ages out.
//!
//! ## Time
//!
//! A widget is drawn at times nobody is writing: WidgetKit asks for a
//! timeline and shows each entry when its date comes. An agent that was
//! "active" at the last write is "idle" fifteen minutes later with nothing
//! having happened. So the snapshot carries [`WidgetFrame`]s — the counts,
//! the fleet line and every agent's state from each moment one of them
//! changes — and the widget shows the frame whose time has come, rather than
//! working out a roster rule of its own.
//!
//! ## Since you last opened
//!
//! The Home Screen cannot be live: WidgetKit defers a reload asked for from
//! the background and budgets them (TestFlight 34, 2026-09-29). What is live
//! is the Lock Screen's Live Activity, which the hub pushes. So the Agents
//! widget is a *recap*: one row per agent that did something since the app
//! was last opened ([`apply_opened`]) — failed first, then finished, then
//! said — and nothing for an agent that was quiet ([`WidgetSnapshot::recap`]).
//!
//! ## Reloading
//!
//! A decision arriving or leaving reloads the widgets at once: a button that
//! answers something already answered is worse than a late one. Anything else
//! reloads only once [`RELOAD_EVERY_MS`] has passed since the last reload,
//! which keeps a busy fleet inside WidgetKit's daily budget; the timeline
//! asks again on the same period, so a skipped reload is picked up then.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::dto::{Membership, RoomRow, TimelineRow};
use crate::notification::{ActivityKind, NotificationCategory, NotificationDto, TurnCounts};
use crate::roster::{AgentState, ACTIVE_WITHIN_MS, QUIET_AFTER_MS};

/// The snapshot's shape. A stored snapshot of another schema is not read:
/// the next write starts afresh rather than guessing at old fields.
pub const WIDGET_SCHEMA: u32 = 3;

/// How many decisions the snapshot holds. The large widget shows three; the
/// rest are what the count is made of.
pub const MAX_DECISIONS: usize = 5;

/// How many agents the snapshot holds — the large family's rows.
pub const MAX_AGENTS: usize = 6;

/// How long an agent's latest line may be. One line on a medium widget.
pub const LINE_MAX_CHARS: usize = 90;

/// How long a decision's question may be. Two lines on a medium widget.
pub const QUESTION_MAX_CHARS: usize = 120;

/// How long an answered permission stays on the widget, saying it was sent.
/// It has no receipt to wait for; this is only so the tap visibly landed.
pub const ANSWERED_PERMISSION_KEEP_MS: u64 = 10 * 60 * 1000;

/// How long an answered gate waits for the board's receipt before it leaves
/// the widget. A day: past it, the room is the place to find out.
pub const ANSWERED_GATE_KEEP_MS: u64 = 24 * 60 * 60 * 1000;

/// How many frames a snapshot carries. Two per agent plus now covers every
/// change the roster rule can make; the bound is only a backstop.
pub const MAX_FRAMES: usize = 1 + 2 * MAX_AGENTS;

/// How long a change that is not a decision waits for a reload after the
/// last one — and how often the widgets' timeline asks again on its own.
/// About a hundred a day at most, within WidgetKit's budget of forty to
/// seventy asked-for reloads plus its own.
pub const RELOAD_EVERY_MS: u64 = 15 * 60 * 1000;

// ---------------------------------------------------------------------------
// The snapshot
// ---------------------------------------------------------------------------

/// Everything the widgets draw. Serialized as camelCase JSON into the App
/// Group; the widget extension decodes it with its own `Codable` mirror,
/// which a Kit test pins against this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetSnapshot {
    pub schema: u32,
    /// Bumped by every write that changed something.
    pub revision: u64,
    pub updated_at_ms: u64,
    /// When the roster behind [`Self::agents`] was read by the app — `0`
    /// until the app has written one. A roster write older than this loses.
    pub roster_at_ms: u64,
    /// When a write last asked the widgets to reload.
    pub reloaded_at_ms: u64,
    /// When the app was last opened — `0` until it has been, when everything
    /// an agent did counts as new. What each agent did since is on it
    /// ([`WidgetAgent::outcome`]), and [`Self::recap`] lists them.
    pub opened_at_ms: u64,
    pub signed_in: bool,
    /// Newest first, at most [`MAX_DECISIONS`].
    pub decisions: Vec<WidgetDecision>,
    /// Whether a decision was pushed out of [`Self::decisions`] by newer
    /// ones and has not been seen resolved — the count is then a floor.
    pub overflow: bool,
    /// Agent rooms, most recently active first, at most [`MAX_AGENTS`].
    pub agents: Vec<WidgetAgent>,
    /// Rooms the roster says owe the reader an answer that no decision above
    /// describes.
    pub roster_waiting: u32,
    /// What to draw from each moment on; the first is from the write.
    pub frames: Vec<WidgetFrame>,
    /// One row per agent that did something since [`Self::opened_at_ms`]:
    /// failed first, then finished, then said, and the most recent first
    /// within each. An agent that did nothing is not listed.
    pub recap: Vec<WidgetRecap>,
}

/// Which kind of question a decision is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase")]
pub enum WidgetDecisionKind {
    /// An AgentPod permission request: Allow once / Reject.
    Permission,
    /// A superpipeline gate: Approve / Request changes / Reject.
    Gate,
    /// A decision the widget cannot answer — it must be read in the app.
    Open,
}

/// One answer a decision offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetOption {
    /// What is sent: a permission option's name, or a gate's decision id.
    pub id: String,
    pub label: String,
    /// Whether a widget button may send it. "Request changes" needs typed
    /// feedback, which a widget cannot take, so it opens the card instead.
    pub inline: bool,
    /// Whether it refuses rather than grants — drawn as the quieter button.
    pub declines: bool,
}

/// An answer this device sent and nothing has yet said is over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetAnswered {
    pub option_id: String,
    pub at_ms: u64,
    /// What the widget says in place of the buttons: "Sent: Allow once",
    /// "Sent: Approve · waiting for the board". Never the outcome.
    pub line: String,
}

/// One decision the reader owes, or has just answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetDecision {
    pub kind: WidgetDecisionKind,
    pub room_id: String,
    /// The event the card is — and, for a gate, the one its decision
    /// references.
    pub event_id: String,
    /// The agent's or the board's name: the room's `RoomIdentity.name`.
    pub agent: String,
    /// Who asked, so only their receipt closes it (the rule
    /// [`crate::gate_outcome`] applies to cards).
    pub asker: Option<String>,
    /// The question, bounded to [`QUESTION_MAX_CHARS`].
    pub question: String,
    pub options: Vec<WidgetOption>,
    /// A gate's `gate_id`.
    pub gate_id: Option<String>,
    /// A gate's question as the card had it, unbounded — the sentence left in
    /// the room is derived from it when the widget answers.
    pub prompt: String,
    pub asked_at_ms: u64,
    pub answered: Option<WidgetAnswered>,
}

impl WidgetDecision {
    fn pending(&self) -> bool {
        self.answered.is_none()
    }
}

/// One agent room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetAgent {
    pub room_id: String,
    pub name: String,
    pub last_activity_ms: Option<u64>,
    /// What it last said, as the roster previews it, bounded to
    /// [`LINE_MAX_CHARS`]. `None` when there is nothing to say.
    pub line: Option<String>,
    /// The step of a turn the app watched in progress.
    pub step: Option<String>,
    /// Whether the roster itself said this room owes an answer.
    pub roster_needs_you: bool,
    /// The most telling thing it did since the app was last opened: a turn
    /// that failed outranks one that finished, which outranks a line.
    pub outcome: Option<WidgetOutcome>,
    /// "2 of 7 steps failed", "Finished · 7 steps", or what it said.
    pub outcome_line: Option<String>,
    pub outcome_at_ms: Option<u64>,
    /// Pushes from it since the app was last opened.
    pub unread: u32,
    /// The last event counted in `unread`, so a push delivered twice in a
    /// row counts once.
    pub counted_event_id: Option<String>,
}

/// What an agent did since the app was last opened, most telling first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase")]
pub enum WidgetOutcome {
    /// A turn ended with a tool call that failed.
    Failed,
    /// A turn ended with every tool call done.
    Finished,
    /// It said something, or asked something.
    Said,
}

impl WidgetOutcome {
    fn rank(self) -> u8 {
        match self {
            Self::Failed => 3,
            Self::Finished => 2,
            Self::Said => 1,
        }
    }
}

/// One row of the recap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetRecap {
    pub room_id: String,
    pub name: String,
    pub outcome: WidgetOutcome,
    pub line: String,
    pub unread: u32,
    pub at_ms: u64,
}

/// How an agent's state is drawn. Carried beside the word so a host colours
/// by meaning rather than by matching text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase")]
pub enum WidgetTone {
    NeedsYou,
    Working,
    Active,
    Idle,
    Quiet,
}

/// An agent's state within one frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetAgentState {
    /// "needs you", "working", "active", "idle", "quiet".
    pub word: String,
    pub tone: WidgetTone,
}

/// What to draw from `from_ms` until the next frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetFrame {
    pub from_ms: u64,
    /// Decisions still owed — answered ones do not count.
    pub needs_you: u32,
    /// "3" or, when some were pushed out, "5+".
    pub needs_you_count: String,
    /// "1 needs you", "3 need you", "Nothing needs you".
    pub needs_you_line: String,
    /// Agents working or recently active.
    pub working: u32,
    /// The fleet in one line, for the inline Lock Screen widget:
    /// "2 working · 1 needs you", "All quiet".
    pub pulse: String,
    /// One per [`WidgetSnapshot::agents`], in order.
    pub states: Vec<WidgetAgentState>,
    /// Who the pulse counts as working, by name — "Atlas is working",
    /// "Atlas, Lyra and 3 others are working" — or `None` when nobody is.
    ///
    /// For a recap with nothing in it: under a header that says "2 working",
    /// "Nothing new since 10:42" reads as a contradiction (spec 2026-09-30,
    /// B5), so the widget says who is working instead. Named from the same
    /// states the count is, so the two cannot disagree. Absent from a
    /// snapshot written before it, which serde reads as `None` — nobody.
    pub busy: Option<String>,
}

impl WidgetSnapshot {
    /// Nothing known yet, for an account that is (`signed_in`) or is not.
    pub fn empty(signed_in: bool) -> Self {
        Self {
            schema: WIDGET_SCHEMA,
            revision: 0,
            updated_at_ms: 0,
            roster_at_ms: 0,
            reloaded_at_ms: 0,
            opened_at_ms: 0,
            signed_in,
            decisions: Vec::new(),
            overflow: false,
            agents: Vec::new(),
            roster_waiting: 0,
            frames: Vec::new(),
            recap: Vec::new(),
        }
    }

    /// The stored snapshot, or `None` when there is none, it does not parse,
    /// or it is another schema's.
    pub fn decode(json: Option<&str>) -> Option<Self> {
        let snapshot: Self = serde_json::from_str(json?).ok()?;
        (snapshot.schema == WIDGET_SCHEMA).then_some(snapshot)
    }

    fn encode(&self) -> String {
        serde_json::to_string(self).expect("plain data always serialises")
    }

    /// The part of the snapshot a widget draws — everything but when it was
    /// written — so an unchanged picture is not rewritten.
    fn picture(&self) -> impl PartialEq + '_ {
        (
            self.signed_in,
            &self.decisions,
            self.overflow,
            &self.agents,
            self.roster_waiting,
            self.opened_at_ms,
        )
    }

    /// Which decisions are shown, and whether each is still owed — what a
    /// change must reload at once for.
    fn decisions_shown(&self) -> Vec<(&str, &str, bool)> {
        self.decisions
            .iter()
            .map(|d| (d.room_id.as_str(), d.event_id.as_str(), d.pending()))
            .collect()
    }
}

/// What a host does with a write.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WidgetWrite {
    /// The snapshot to store. Identical to what was stored when `changed` is
    /// false, so writing it anyway is harmless.
    pub json: String,
    pub changed: bool,
    /// Whether to ask WidgetKit to reload. Only ever with `changed`.
    pub reload: bool,
}

/// A turn the app is watching, for [`apply_roster`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WidgetLiveTurn {
    pub room_id: String,
    pub step: String,
}

/// What a widget button sends, for an answer the snapshot still owes: the
/// same facts a notification action carries.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WidgetAnswer {
    pub room_id: String,
    pub event_id: String,
    pub option_id: String,
    /// `Some` for a gate: its `gate_id` and question.
    pub gate_id: Option<String>,
    pub prompt: String,
}

// ---------------------------------------------------------------------------
// Words
// ---------------------------------------------------------------------------

fn bound(text: &str, max_chars: usize) -> Option<String> {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= max_chars {
        return Some(collapsed);
    }
    let mut cut: String = collapsed.chars().take(max_chars).collect();
    cut.push('…');
    Some(cut)
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn gate_label(id: &str) -> &'static str {
    match id {
        "approve" => "Approve",
        "request_changes" => "Request changes",
        _ => "Reject",
    }
}

fn answered_line(decision: &WidgetDecision, option_id: &str) -> String {
    let label = decision
        .options
        .iter()
        .find(|o| o.id == option_id)
        .map(|o| o.label.clone())
        .unwrap_or_else(|| option_id.to_string());
    match decision.kind {
        WidgetDecisionKind::Gate => format!("Sent: {label} · waiting for the board"),
        _ => format!("Sent: {label}"),
    }
}

/// The line the widgets and the desktop tray both word "who needs you" with.
pub fn needs_you_line(count: u32, overflow: bool) -> String {
    match (count, overflow) {
        (0, _) => "Nothing needs you".to_string(),
        (n, true) => format!("{n}+ need you"),
        (1, false) => "1 needs you".to_string(),
        (n, false) => format!("{n} need you"),
    }
}

fn steps(n: u32) -> String {
    if n == 1 {
        "1 step".to_string()
    } else {
        format!("{n} steps")
    }
}

/// What a finished turn's counts say: whether it failed, and in a line.
fn turn_outcome(turn: TurnCounts) -> (WidgetOutcome, String) {
    match (turn.failed, turn.total) {
        (0, 0) => (WidgetOutcome::Finished, "Finished".to_string()),
        (0, total) => (
            WidgetOutcome::Finished,
            format!("Finished · {}", steps(total)),
        ),
        (failed, total) => (
            WidgetOutcome::Failed,
            format!("{failed} of {} failed", steps(total.max(failed))),
        ),
    }
}

/// The fleet in one line, for the inline Lock Screen widget and the desktop
/// tray.
pub fn pulse(working: u32, needs_you: u32, overflow: bool) -> String {
    let asks = (needs_you > 0).then(|| needs_you_line(needs_you, overflow));
    match (working, asks) {
        (0, None) => "All quiet".to_string(),
        (0, Some(asks)) => asks,
        (n, None) => format!("{n} working"),
        (n, Some(asks)) => format!("{n} working · {asks}"),
    }
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

fn agent_state(agent: &WidgetAgent, decisions: &[WidgetDecision], at_ms: u64) -> WidgetAgentState {
    let owes = agent.roster_needs_you
        || decisions
            .iter()
            .any(|d| d.pending() && d.room_id == agent.room_id);
    let state = |word: &str, tone| WidgetAgentState {
        word: word.to_string(),
        tone,
    };
    if owes {
        return state(AgentState::NeedsYou.word(), WidgetTone::NeedsYou);
    }
    let elapsed = agent
        .last_activity_ms
        .map(|last| at_ms.saturating_sub(last));
    // A step is only "working" while the turn is recent: a step the app saw
    // an hour ago and never saw finish says nothing about now.
    if agent.step.is_some() && elapsed.is_some_and(|e| e <= ACTIVE_WITHIN_MS) {
        return state("working", WidgetTone::Working);
    }
    match elapsed {
        Some(e) if e <= ACTIVE_WITHIN_MS => state(AgentState::Active.word(), WidgetTone::Active),
        Some(e) if e <= QUIET_AFTER_MS => state(AgentState::Idle.word(), WidgetTone::Idle),
        _ => state(AgentState::Quiet.word(), WidgetTone::Quiet),
    }
}

fn frame_at(snapshot: &WidgetSnapshot, at_ms: u64) -> WidgetFrame {
    let states: Vec<WidgetAgentState> = snapshot
        .agents
        .iter()
        .map(|a| agent_state(a, &snapshot.decisions, at_ms))
        .collect();
    let needs_you =
        snapshot.decisions.iter().filter(|d| d.pending()).count() as u32 + snapshot.roster_waiting;
    let working = states
        .iter()
        .filter(|s| matches!(s.tone, WidgetTone::Working | WidgetTone::Active))
        .count() as u32;
    WidgetFrame {
        from_ms: at_ms,
        needs_you,
        needs_you_count: if snapshot.overflow && needs_you > 0 {
            format!("{needs_you}+")
        } else {
            needs_you.to_string()
        },
        needs_you_line: needs_you_line(needs_you, snapshot.overflow),
        working,
        pulse: pulse(working, needs_you, snapshot.overflow),
        busy: busy(&snapshot.agents, &states),
        states,
    }
}

/// Who is working, by name, in the roster's order (most recent first): the
/// agents whose state the pulse counts as working.
fn busy(agents: &[WidgetAgent], states: &[WidgetAgentState]) -> Option<String> {
    let names: Vec<&str> = agents
        .iter()
        .zip(states)
        .filter(|(_, s)| matches!(s.tone, WidgetTone::Working | WidgetTone::Active))
        .map(|(a, _)| a.name.as_str())
        .collect();
    match names.as_slice() {
        [] => None,
        [one] => Some(format!("{one} is working")),
        [a, b] => Some(format!("{a} and {b} are working")),
        [a, b, c] => Some(format!("{a}, {b} and {c} are working")),
        [a, b, rest @ ..] => Some(format!("{a}, {b} and {} others are working", rest.len())),
    }
}

/// An agent's avatar, for the App Group's cache (spec 2026-09-30, B4).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentAvatar {
    /// The agent's Matrix user id — what the hub's Live Activity names it by.
    pub user_id: String,
    /// [`avatar_file_name`] of `user_id`.
    pub file_name: String,
    /// The picture's bytes as the server scaled them (PNG, JPEG, GIF or
    /// WebP), or `None` when the agent has no avatar — and a file cached
    /// before should go.
    pub image: Option<Vec<u8>>,
}

/// The file an agent's avatar is cached in, in the App Group's `avatars`
/// directory: the SHA-256 of its Matrix user id, in lowercase hex, as a PNG.
///
/// The app writes it and the widget extension reads it (spec 2026-09-30,
/// B4); one rule, here, so the two cannot name the file differently. Hashed
/// rather than the id itself, so nothing a server chose becomes a path.
pub fn avatar_file_name(user_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(user_id.as_bytes());
    let mut name = String::with_capacity(64 + 4);
    for byte in digest {
        name.push_str(&format!("{byte:02x}"));
    }
    name.push_str(".png");
    name
}

/// Every moment after `now_ms` at which some agent's state changes: fifteen
/// minutes after it last spoke, and a day after.
fn frames(snapshot: &WidgetSnapshot, now_ms: u64) -> Vec<WidgetFrame> {
    let mut moments: Vec<u64> = snapshot
        .agents
        .iter()
        .filter_map(|a| a.last_activity_ms)
        .flat_map(|last| [last + ACTIVE_WITHIN_MS + 1, last + QUIET_AFTER_MS + 1])
        .filter(|at| *at > now_ms)
        .collect();
    moments.sort_unstable();
    moments.dedup();
    std::iter::once(now_ms)
        .chain(moments)
        .take(MAX_FRAMES)
        .map(|at| frame_at(snapshot, at))
        .collect()
}

/// The agents that did something since the app was last opened, most
/// telling first.
fn recap(agents: &[WidgetAgent]) -> Vec<WidgetRecap> {
    let mut rows: Vec<WidgetRecap> = agents
        .iter()
        .filter_map(|a| {
            Some(WidgetRecap {
                room_id: a.room_id.clone(),
                name: a.name.clone(),
                outcome: a.outcome?,
                line: a.outcome_line.clone().unwrap_or_default(),
                unread: a.unread,
                at_ms: a.outcome_at_ms.unwrap_or(0),
            })
        })
        .collect();
    rows.sort_by_key(|r| {
        (
            std::cmp::Reverse(r.outcome.rank()),
            std::cmp::Reverse(r.at_ms),
        )
    });
    rows
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Finish a write: prune, bound, frame, and say whether it changed anything
/// and is worth a reload.
fn finish(stored: Option<WidgetSnapshot>, mut next: WidgetSnapshot, now_ms: u64) -> WidgetWrite {
    next.decisions.retain(|d| match (&d.answered, d.kind) {
        (None, _) => true,
        (Some(a), WidgetDecisionKind::Gate) => {
            now_ms.saturating_sub(a.at_ms) < ANSWERED_GATE_KEEP_MS
        }
        (Some(a), _) => now_ms.saturating_sub(a.at_ms) < ANSWERED_PERMISSION_KEEP_MS,
    });
    next.decisions
        .sort_by_key(|d| std::cmp::Reverse(d.asked_at_ms));
    if next.decisions.len() > MAX_DECISIONS {
        if next.decisions[MAX_DECISIONS..]
            .iter()
            .any(WidgetDecision::pending)
        {
            next.overflow = true;
        }
        next.decisions.truncate(MAX_DECISIONS);
    }
    if !next.decisions.iter().any(WidgetDecision::pending) {
        // Nothing owed that we know of, so nothing unseen can be counted.
        next.overflow = false;
    }
    next.agents
        .sort_by_key(|a| std::cmp::Reverse(a.last_activity_ms.unwrap_or(0)));
    next.agents.truncate(MAX_AGENTS);
    next.recap = recap(&next.agents);

    // Nothing stored yet is always a change: the first write is news.
    let before = stored.unwrap_or_else(|| WidgetSnapshot::empty(next.signed_in));
    let changed = before.picture() != next.picture() || before.revision == 0;
    if !changed {
        return WidgetWrite {
            json: before.encode(),
            changed: false,
            reload: false,
        };
    }
    next.frames = frames(&next, now_ms);
    // A decision arriving, leaving or answered — or the account signing in
    // or out — reloads at once: a widget offering a button for something
    // already answered, or showing the last account, is wrong rather than
    // late. Anything else waits out the period; the timeline asks again on
    // the same period, so what is skipped here is drawn then.
    let urgent =
        before.decisions_shown() != next.decisions_shown() || before.signed_in != next.signed_in;
    let due = now_ms.saturating_sub(before.reloaded_at_ms) >= RELOAD_EVERY_MS;
    let reload = urgent || due;
    next.schema = WIDGET_SCHEMA;
    next.revision = before.revision + 1;
    next.updated_at_ms = now_ms;
    next.reloaded_at_ms = if reload {
        now_ms
    } else {
        before.reloaded_at_ms
    };
    WidgetWrite {
        json: next.encode(),
        changed: true,
        reload,
    }
}

/// The agent entry for `room_id`, added when the room reads as an agent's
/// and there is room for it.
fn agent_mut<'a>(
    snapshot: &'a mut WidgetSnapshot,
    room_id: &str,
    name: &str,
    is_agent: bool,
) -> Option<&'a mut WidgetAgent> {
    if let Some(index) = snapshot.agents.iter().position(|a| a.room_id == room_id) {
        return snapshot.agents.get_mut(index);
    }
    if !is_agent {
        return None;
    }
    snapshot.agents.push(WidgetAgent {
        room_id: room_id.to_string(),
        name: name.to_string(),
        last_activity_ms: None,
        line: None,
        step: None,
        roster_needs_you: false,
        outcome: None,
        outcome_line: None,
        outcome_at_ms: None,
        unread: 0,
        counted_event_id: None,
    });
    snapshot.agents.last_mut()
}

/// Note for the recap that an agent did something at `at_ms` — unless that
/// was before the app was last opened, when the reader has seen it. A more
/// telling outcome is never replaced by a less telling one: a failed turn
/// the reader has not seen is still the news after the agent's next line.
fn note_since(
    agent: &mut WidgetAgent,
    opened_at_ms: u64,
    event_id: &str,
    at_ms: u64,
    outcome: WidgetOutcome,
    line: String,
) {
    if at_ms < opened_at_ms {
        return;
    }
    if agent.counted_event_id.as_deref() != Some(event_id) {
        agent.unread += 1;
        agent.counted_event_id = Some(event_id.to_string());
    }
    let replaces = match agent.outcome {
        None => true,
        Some(held) => {
            outcome.rank() > held.rank()
                || (outcome.rank() == held.rank() && at_ms >= agent.outcome_at_ms.unwrap_or(0))
        }
    };
    if replaces {
        agent.outcome = Some(outcome);
        agent.outcome_line = Some(line);
        agent.outcome_at_ms = Some(at_ms);
    }
}

fn clear_since(agent: &mut WidgetAgent) {
    agent.outcome = None;
    agent.outcome_line = None;
    agent.outcome_at_ms = None;
    agent.unread = 0;
    agent.counted_event_id = None;
}

/// Say `line` at `at_ms` for an agent — unless it already said something
/// later, which a push delivered out of order must not overwrite.
fn speak(agent: &mut WidgetAgent, line: Option<String>, at_ms: u64) -> bool {
    if agent.last_activity_ms.is_some_and(|last| last > at_ms) {
        return false;
    }
    agent.last_activity_ms = Some(at_ms);
    if line.is_some() {
        agent.line = line;
    }
    true
}

/// The decision a decided notification describes, or `None` when it is not
/// one.
fn decision_from(
    note: &NotificationDto,
    asker: Option<&str>,
    at_ms: u64,
    agent: &str,
) -> Option<WidgetDecision> {
    let question = bound(&note.body, QUESTION_MAX_CHARS).unwrap_or_default();
    let base = WidgetDecision {
        kind: WidgetDecisionKind::Open,
        room_id: note.room_id.clone(),
        event_id: note.event_id.clone(),
        agent: agent.to_string(),
        asker: asker.map(str::to_string),
        question,
        options: Vec::new(),
        gate_id: None,
        prompt: note.body.clone(),
        asked_at_ms: at_ms,
        answered: None,
    };
    match note.category {
        NotificationCategory::Message => None,
        // A harness permission.v2's widget only opens, as before its
        // notification could reject: a widget's answer is a v1 one
        // (`notification_policy::answer_for_widget`), and a permission.v2 is
        // answered bound or not at all.
        NotificationCategory::Decision | NotificationCategory::PermissionReject => Some(base),
        NotificationCategory::Permission => {
            let answers = note.permission.as_ref()?;
            Some(WidgetDecision {
                kind: WidgetDecisionKind::Permission,
                options: vec![
                    WidgetOption {
                        id: answers.allow_option_id.clone(),
                        label: capitalised(answers.allow_option_id.trim()),
                        inline: true,
                        declines: false,
                    },
                    WidgetOption {
                        id: answers.reject_option_id.clone(),
                        label: capitalised(answers.reject_option_id.trim()),
                        inline: true,
                        declines: true,
                    },
                ],
                ..base
            })
        }
        // A gate the notification may not approve has no Approve among its
        // `option_ids`, so its widget draws none either. A widget answers
        // with a decision.v1 (`notification_policy::answer_for_widget`),
        // which for a gate.v2 is what its v1 card offers too.
        NotificationCategory::Gate | NotificationCategory::GateReview => {
            let gate = note.gate.as_ref()?;
            Some(WidgetDecision {
                kind: WidgetDecisionKind::Gate,
                options: gate
                    .option_ids
                    .iter()
                    // A gate.v2's slot is answerable by a decision.v1 only when
                    // the option filling it has the v1 id itself.
                    .filter(|id| match &gate.v2 {
                        None => true,
                        Some(v2) => {
                            let filled = match id.as_str() {
                                "approve" => v2.approve_option_id.as_deref(),
                                "request_changes" => v2.revise_option_id.as_deref(),
                                "reject" => v2.reject_option_id.as_deref(),
                                _ => None,
                            };
                            filled == Some(id.as_str())
                        }
                    })
                    .map(|id| WidgetOption {
                        id: id.clone(),
                        label: gate_label(id).to_string(),
                        inline: id != "request_changes",
                        declines: id != "approve",
                    })
                    .collect(),
                gate_id: Some(gate.gate_id.clone()),
                prompt: gate.prompt.clone(),
                ..base
            })
        }
    }
}

fn start(stored: Option<&str>, signed_in: bool) -> (Option<WidgetSnapshot>, WidgetSnapshot) {
    let stored = WidgetSnapshot::decode(stored);
    let next = stored
        .clone()
        .unwrap_or_else(|| WidgetSnapshot::empty(signed_in));
    (stored, next)
}

// ---------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------

/// What the widget shows in place of a snapshot, or that it has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
#[serde(rename_all = "camelCase")]
pub enum WidgetContent {
    /// Nothing stored yet, or another schema's.
    Waiting,
    SignedOut,
    Snapshot,
}

/// A decision and the buttons a widget may draw for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetDecisionView {
    pub decision: WidgetDecision,
    pub buttons: Vec<WidgetOption>,
}

/// An agent and its state in the frame being shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetAgentView {
    pub agent: WidgetAgent,
    pub state: Option<WidgetAgentState>,
}

/// The snapshot as a widget draws it at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct WidgetView {
    pub content: WidgetContent,
    pub frame: Option<WidgetFrame>,
    pub decisions: Vec<WidgetDecisionView>,
    pub agents: Vec<WidgetAgentView>,
    pub recap: Vec<WidgetRecap>,
    pub overflow: bool,
    pub opened_at_ms: Option<u64>,
    /// When the next frame begins: when to draw again without a write.
    pub next_change_ms: Option<u64>,
}

impl WidgetView {
    fn without_snapshot(content: WidgetContent) -> Self {
        Self {
            content,
            frame: None,
            decisions: Vec::new(),
            agents: Vec::new(),
            recap: Vec::new(),
            overflow: false,
            opened_at_ms: None,
            next_change_ms: None,
        }
    }
}

/// The stored snapshot as a widget draws it at `now_ms`.
///
/// Android's widgets run in the app's process, which has the core, so they
/// read this typed view rather than a Kotlin mirror of the JSON. iOS's widget
/// extension cannot link the core, keeps its own `Codable` mirror
/// (`K/Notifications/WidgetSnapshot.swift`) and applies the same rules in
/// Swift; there is no switch-over. The rules are ported from there:
///
/// - nothing usable stored is `Waiting`, a signed-out account `SignedOut`
///   (`SnapshotProvider.swift:39-40`);
/// - the frame is the last that has begun, else the first
///   (`WidgetSnapshot.swift:251-254`);
/// - owed decisions list before answered ones, each in stored order
///   (`listedDecisions`, `:258-260`); only an owed one has buttons, its
///   inline options (`:65`);
/// - an `opened_at_ms` of `0` is "never opened" (`:226`);
/// - `next_change_ms` is what an alarm needs; iOS hands WidgetKit every frame
///   instead (`WidgetEntry.swift:38-48`).
pub fn view(stored: Option<&str>, now_ms: u64) -> WidgetView {
    let Some(snapshot) = WidgetSnapshot::decode(stored) else {
        return WidgetView::without_snapshot(WidgetContent::Waiting);
    };
    if !snapshot.signed_in {
        return WidgetView::without_snapshot(WidgetContent::SignedOut);
    }
    let frame = snapshot
        .frames
        .iter()
        .rev()
        .find(|f| f.from_ms <= now_ms)
        .or(snapshot.frames.first())
        .cloned();
    let next_change_ms = snapshot
        .frames
        .iter()
        .map(|f| f.from_ms)
        .find(|&from| from > now_ms);
    let owed = snapshot.decisions.iter().filter(|d| d.answered.is_none());
    let sent = snapshot.decisions.iter().filter(|d| d.answered.is_some());
    let decisions = owed
        .chain(sent)
        .map(|d| WidgetDecisionView {
            buttons: if d.answered.is_none() {
                d.options.iter().filter(|o| o.inline).cloned().collect()
            } else {
                Vec::new()
            },
            decision: d.clone(),
        })
        .collect();
    let agents = snapshot
        .agents
        .iter()
        .enumerate()
        .map(|(i, agent)| WidgetAgentView {
            agent: agent.clone(),
            state: frame.as_ref().and_then(|f| f.states.get(i)).cloned(),
        })
        .collect();
    WidgetView {
        content: WidgetContent::Snapshot,
        frame,
        decisions,
        agents,
        recap: snapshot.recap,
        overflow: snapshot.overflow,
        opened_at_ms: (snapshot.opened_at_ms != 0).then_some(snapshot.opened_at_ms),
        next_change_ms,
    }
}

/// One push, as the Notification Service Extension decided it.
///
/// - a permission request or a gate is added as a decision (once — the same
///   event pushed twice is one question);
/// - a message moves its agent's line and last activity, never backwards —
///   and, when the push says how the turn it ends went ([`NotificationDto::turn`]),
///   notes for the recap that the turn finished or failed;
/// - a decision and a message both count for the recap, when they came after
///   the app was last opened;
/// - a turn card says the turn finished;
/// - the board's receipt removes the gate it closes, from its own asker only;
/// - this account's answer from another device removes a permission request
///   it answers, and marks a gate answered (not resolved).
pub fn apply_notification(
    stored: Option<&str>,
    note: &NotificationDto,
    now_ms: u64,
) -> WidgetWrite {
    let (stored, mut next) = start(stored, true);
    // A push reaches only a signed-in extension.
    next.signed_in = true;
    let Some(activity) = note.activity.as_ref() else {
        return finish(stored, next, now_ms);
    };
    let room_id = note.room_id.as_str();
    let opened_at_ms = next.opened_at_ms;
    match activity.kind {
        ActivityKind::Decision => {
            let known = next.decisions.iter().any(|d| d.event_id == note.event_id);
            if !known {
                if let Some(decision) = decision_from(
                    note,
                    Some(&activity.sender),
                    activity.at_ms,
                    &activity.room_name,
                ) {
                    let question = decision.question.clone();
                    next.decisions.push(decision);
                    if let Some(agent) = agent_mut(
                        &mut next,
                        room_id,
                        &activity.room_name,
                        activity.room_is_agent,
                    ) {
                        speak(agent, Some(question.clone()), activity.at_ms);
                        note_since(
                            agent,
                            opened_at_ms,
                            &note.event_id,
                            activity.at_ms,
                            WidgetOutcome::Said,
                            question,
                        );
                    }
                }
            }
        }
        ActivityKind::Message => {
            let line = activity
                .line
                .as_deref()
                .and_then(|l| bound(l, LINE_MAX_CHARS));
            if let Some(agent) = agent_mut(
                &mut next,
                room_id,
                &activity.room_name,
                activity.room_is_agent,
            ) {
                let (outcome, outcome_line) = match note.turn {
                    Some(turn) => turn_outcome(turn),
                    None => (
                        WidgetOutcome::Said,
                        line.clone()
                            .unwrap_or_else(|| crate::notification::GENERIC_BODY.to_string()),
                    ),
                };
                speak(agent, line, activity.at_ms);
                note_since(
                    agent,
                    opened_at_ms,
                    &note.event_id,
                    activity.at_ms,
                    outcome,
                    outcome_line,
                );
            }
        }
        ActivityKind::TurnFinished => {
            let line = activity
                .line
                .as_deref()
                .map(capitalised)
                .and_then(|l| bound(&l, LINE_MAX_CHARS));
            if let Some(agent) = agent_mut(
                &mut next,
                room_id,
                &activity.room_name,
                activity.room_is_agent,
            ) {
                if speak(agent, line, activity.at_ms) {
                    agent.step = None;
                }
            }
        }
        ActivityKind::GateOutcome => {
            next.decisions.retain(|d| {
                let closes = d.kind == WidgetDecisionKind::Gate
                    && d.room_id == room_id
                    && d.asker
                        .as_deref()
                        .is_none_or(|asker| asker == activity.sender)
                    && match activity.gate_id.as_deref() {
                        Some(gate) => d.gate_id.as_deref() == Some(gate),
                        None => activity.references.as_deref() == Some(d.event_id.as_str()),
                    };
                !closes
            });
        }
        ActivityKind::OwnAnswer => match activity.option_id.as_deref() {
            // A gate decision: answered, and still the board's to resolve.
            Some(option) => {
                for d in next.decisions.iter_mut().filter(|d| {
                    d.kind == WidgetDecisionKind::Gate
                        && d.room_id == room_id
                        && d.answered.is_none()
                        && ((activity.gate_id.is_some() && d.gate_id == activity.gate_id)
                            || activity.references.as_deref() == Some(d.event_id.as_str()))
                }) {
                    let line = answered_line(d, option);
                    d.answered = Some(WidgetAnswered {
                        option_id: option.to_string(),
                        at_ms: activity.at_ms,
                        line,
                    });
                }
            }
            // A permission answer is the option's name, as plain text.
            None => {
                if let Some(text) = activity.line.as_deref().map(str::trim) {
                    next.decisions.retain(|d| {
                        !(d.kind == WidgetDecisionKind::Permission
                            && d.room_id == room_id
                            && d.asked_at_ms <= activity.at_ms
                            && d.options.iter().any(|o| o.id.trim() == text))
                    });
                }
            }
        },
    }
    finish(stored, next, now_ms)
}

/// The app's roster, which replaces what pushes said about the agents.
///
/// `as_of_ms` is when `rows` were read. A roster older than the last one
/// written loses — a slow write never undoes a newer one — and an agent
/// whose pushed line is newer than the roster's keeps it. Decisions are not
/// in the roster (it cannot see a card), so they carry over, less those in
/// rooms the roster no longer has.
pub fn apply_roster(
    stored: Option<&str>,
    rows: &[RoomRow],
    live: &[WidgetLiveTurn],
    as_of_ms: u64,
    now_ms: u64,
) -> WidgetWrite {
    let (stored, mut next) = start(stored, true);
    if let Some(newer) = stored.as_ref().filter(|s| s.roster_at_ms > as_of_ms) {
        let unchanged = newer.clone();
        return finish(stored, unchanged, now_ms);
    }
    next.signed_in = true;
    next.roster_at_ms = as_of_ms;

    let mut seen = HashSet::new();
    let arranged: Vec<_> =
        crate::roster::sections(rows, crate::roster::RosterView::Recent, false, as_of_ms)
            .into_iter()
            .flat_map(|section| section.rows)
            .filter(|row| seen.insert(row.row.room.id.clone()))
            .collect();
    let previous: HashMap<&str, &WidgetAgent> = stored
        .as_ref()
        .map(|s| s.agents.iter().map(|a| (a.room_id.as_str(), a)).collect())
        .unwrap_or_default();
    let steps: HashMap<&str, &str> = live
        .iter()
        .map(|t| (t.room_id.as_str(), t.step.as_str()))
        .collect();

    next.agents = arranged
        .iter()
        .filter(|row| row.describes_agent)
        .take(MAX_AGENTS)
        .map(|row| {
            let id = row.row.room.id.as_str();
            let mut agent = WidgetAgent {
                room_id: id.to_string(),
                name: row.row.identity.name.clone(),
                last_activity_ms: row.row.room.last_activity_ms,
                line: row
                    .row
                    .preview
                    .as_ref()
                    .filter(|p| !p.pending)
                    .and_then(|p| bound(&p.text, LINE_MAX_CHARS)),
                step: steps.get(id).and_then(|s| bound(s, LINE_MAX_CHARS)),
                roster_needs_you: row.state == AgentState::NeedsYou,
                outcome: None,
                outcome_line: None,
                outcome_at_ms: None,
                unread: 0,
                counted_event_id: None,
            };
            if let Some(pushed) = previous.get(id) {
                if pushed.last_activity_ms > agent.last_activity_ms {
                    agent.last_activity_ms = pushed.last_activity_ms;
                    agent.line = pushed.line.clone().or(agent.line);
                }
                // The roster cannot see what the pushes counted for the
                // recap; it carries over.
                agent.outcome = pushed.outcome;
                agent.outcome_line = pushed.outcome_line.clone();
                agent.outcome_at_ms = pushed.outcome_at_ms;
                agent.unread = pushed.unread;
                agent.counted_event_id = pushed.counted_event_id.clone();
            }
            agent
        })
        .collect();

    // Only a room the roster says this account is no longer in. A room the
    // roster does not list may simply be outside the space the reader has
    // chosen (`Session::space_select` scopes the roster), and a decision
    // there is still owed.
    let gone: HashSet<&str> = rows
        .iter()
        .filter(|r| r.room.membership != Membership::Joined)
        .map(|r| r.room.id.as_str())
        .collect();
    next.decisions
        .retain(|d| !gone.contains(d.room_id.as_str()));
    let described: HashSet<&str> = next
        .decisions
        .iter()
        .filter(|d| d.pending())
        .map(|d| d.room_id.as_str())
        .collect();
    next.roster_waiting = arranged
        .iter()
        .filter(|row| row.state == AgentState::NeedsYou)
        .filter(|row| !described.contains(row.row.room.id.as_str()))
        .count() as u32;
    finish(stored, next, now_ms)
}

/// The open room's loaded timeline, which can see what a push could not: a
/// card the board resolved while the app was reading, and a permission this
/// account answered in the room.
pub fn apply_timeline(
    stored: Option<&str>,
    room_id: &str,
    rows: &[TimelineRow],
    now_ms: u64,
) -> WidgetWrite {
    let (stored, mut next) = start(stored, true);
    let still_asked = |event_id: &str| -> Option<bool> {
        let row = rows
            .iter()
            .find(|r| r.item.event_id.as_deref() == Some(event_id))?;
        Some(
            crate::notification::notification_for_row(row, room_id, event_id, "")
                .is_some_and(|n| n.category != NotificationCategory::Message),
        )
    };
    next.decisions.retain(|d| {
        if d.room_id != room_id {
            return true;
        }
        // Not loaded: this timeline cannot say.
        if still_asked(&d.event_id) == Some(false) {
            return false;
        }
        if d.kind == WidgetDecisionKind::Permission {
            let answered = rows.iter().any(|r| {
                r.item.is_own
                    && r.item.timestamp_ms.unwrap_or(0) >= d.asked_at_ms
                    && r.item
                        .body
                        .as_deref()
                        .is_some_and(|b| d.options.iter().any(|o| o.id.trim() == b.trim()))
            });
            return !answered;
        }
        true
    });
    finish(stored, next, now_ms)
}

/// What a widget's button for `option_id` on the decision `event_id` in
/// `room_id` sends — or `None` when it must send nothing: the decision is no
/// longer in the snapshot (resolved, or never pushed), it was already
/// answered, or the option is not one a button may send.
pub fn answer_for(
    stored: Option<&str>,
    room_id: &str,
    event_id: &str,
    option_id: &str,
) -> Option<WidgetAnswer> {
    let snapshot = WidgetSnapshot::decode(stored)?;
    let decision = snapshot
        .decisions
        .iter()
        .find(|d| d.room_id == room_id && d.event_id == event_id)?;
    if !decision.pending() || decision.kind == WidgetDecisionKind::Open {
        return None;
    }
    decision
        .options
        .iter()
        .find(|o| o.id == option_id && o.inline)?;
    Some(WidgetAnswer {
        room_id: room_id.to_string(),
        event_id: event_id.to_string(),
        option_id: option_id.to_string(),
        gate_id: decision.gate_id.clone(),
        prompt: decision.prompt.clone(),
    })
}

/// Mark a decision answered with `option_id`, the moment a widget's button
/// is tapped — before the send lands, so the widget stops offering it. The
/// line says it was sent; for a gate, that the board still has to accept.
pub fn mark_answered(
    stored: Option<&str>,
    room_id: &str,
    event_id: &str,
    option_id: &str,
    now_ms: u64,
) -> WidgetWrite {
    let (stored, mut next) = start(stored, true);
    for d in next
        .decisions
        .iter_mut()
        .filter(|d| d.room_id == room_id && d.event_id == event_id && d.answered.is_none())
    {
        let line = answered_line(d, option_id);
        d.answered = Some(WidgetAnswered {
            option_id: option_id.to_string(),
            at_ms: now_ms,
            line,
        });
    }
    finish(stored, next, now_ms)
}

/// Undo [`mark_answered`]: the send failed, so the decision is owed again.
pub fn clear_answer(
    stored: Option<&str>,
    room_id: &str,
    event_id: &str,
    now_ms: u64,
) -> WidgetWrite {
    let (stored, mut next) = start(stored, true);
    for d in next
        .decisions
        .iter_mut()
        .filter(|d| d.room_id == room_id && d.event_id == event_id)
    {
        d.answered = None;
    }
    finish(stored, next, now_ms)
}

/// The app was opened: what the agents did before now has been seen, so the
/// recap starts again from here. Called on each foreground, while signed in.
pub fn apply_opened(stored: Option<&str>, now_ms: u64) -> WidgetWrite {
    let (stored, mut next) = start(stored, true);
    next.opened_at_ms = now_ms;
    next.agents.iter_mut().for_each(clear_since);
    finish(stored, next, now_ms)
}

/// Signed out: nothing to show, and nothing of the last account kept.
pub fn signed_out(stored: Option<&str>, now_ms: u64) -> WidgetWrite {
    let (stored, _) = start(stored, false);
    let next = WidgetSnapshot::empty(false);
    finish(stored, next, now_ms)
}

#[cfg(test)]
mod tests;
