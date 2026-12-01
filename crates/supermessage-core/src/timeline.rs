//! Streams the focused room's timeline to the webview as versioned diffs,
//! and drives backward pagination and sending from the same subscription.
//!
//! Mirrors `core::rooms`'s shape (read that module's doc comment first): the
//! streaming task owns a materialized `Vec<TimelineItemDto>` alongside the
//! last emitted sequence number, updated inside the same critical section
//! that emits, so [`FocusedTimeline::snapshot`] can serve a resync out of
//! the live task's own state instead of opening a second, independently
//! numbered subscription.
//!
//! Unlike the room list, only **one** timeline is ever subscribed at a
//! time — the focused room. [`FocusedTimeline::subscribe`] always drops the
//! previous subscription first (see its doc comment), so switching rooms
//! can never leave a background timeline's task running.
//!
//! ## Recovering from an emptied timeline
//!
//! The room list's sliding-sync subscription uses `timeline_limit: 1`
//! (`docs/tech-stack.md`), so an incoming event for the focused room often
//! arrives as a *limited* ("gappy") sync even while it's focused. Traced
//! against matrix-sdk 0.18's own source, a limited sync that also carries a
//! new gap (`prev_batch` token) makes `RoomEventCacheState::handle_sync`
//! call `shrink_to_last_chunk` (`matrix-sdk-0.18.0/src/event_cache/caches/
//! room/state.rs`, the `timeline.limited && has_new_gap` branch), which
//! unloads every in-memory chunk but the newly-persisted last one, reloaded
//! straight from the store. That unload is implemented by
//! `linked_chunk::lazy_loader::replace_with`
//! (`matrix-sdk-common-0.18.0/src/linked_chunk/lazy_loader.rs`), which
//! unconditionally discards whatever updates hadn't yet been drained
//! (`updates.clear_pending()`) and replaces them with a single
//! `Update::Clear` before re-describing the reloaded chunk's own content.
//! `matrix_sdk_ui`'s `TimelineStateTransaction::handle_remote_events_with_diffs`
//! (`matrix-sdk-ui-0.18.0/src/timeline/controller/state_transaction.rs`)
//! translates that `VectorDiff::Clear` on the event cache's list 1:1 into a
//! `self.clear()` on the timeline's own *item* list — and, once no local
//! echo is still pending reconciliation (`ObservableItemsTransaction::
//! has_local()` is false), that clear takes its bulk path and is itself a
//! single `VectorDiff::Clear`, which is exactly what reaches
//! [`FocusedTimeline::subscribe`]'s stream. Empirically (per the debug log
//! this fix was written against), the diffs that are supposed to
//! re-describe the reloaded chunk's content do not reliably show up as a
//! further op on this stream — the observed sequence goes fully quiet right
//! after the lone `Clear`, and the timeline never repopulates on its own.
//! Notably, `shrink_to_last_chunk` also resets pagination status to `Idle {
//! hit_timeline_start: false }` (same file), i.e. the SDK itself does not
//! consider this "the start of the timeline" — it expects a consumer to
//! resume paginating backward from here, which is exactly what backward
//! pagination through the just-recorded gap is for.
//!
//! So this module treats "the materialized item list is about to go from
//! non-empty to empty" as a signal to re-seed the timeline the same way
//! [`FocusedTimeline::subscribe`] seeds it the first time: a
//! `paginate_backwards(INITIAL_PAGE_SIZE)` call. The trigger is decided by
//! [`should_reseed`], a pure function over the materialized length
//! before/after a batch would be folded and a re-seed counter — see its doc
//! comment for why it keys on the length transition rather than which
//! `DiffOp` produced it, and [`MAX_RESEED_ATTEMPTS`] for the loop bound.
//!
//! ### The second trigger: a limited sync
//!
//! The same machinery recovers a second, quite different event, added
//! 2026-08-17. On a **limited (gappy) sync** the event cache unloads its
//! linked chunk and reloads only the last one
//! (matrix-org/matrix-rust-sdk#4694). The list does not empty — it *shrinks* —
//! and then refills over the following seconds as pagination catches up. On
//! the live fleet that was measured at 16 items -> 13 -> back up, with a
//! five-second hole in the middle of a conversation, which reads as messages
//! vanishing and returning.
//!
//! That unload is deliberate on the SDK's part and worth keeping: with a hot
//! cache holding `E1` and a sync returning `[Gap, E3]`, keeping both renders a
//! timeline that looks continuous while silently omitting `E2`. The SDK's
//! maintainers chose correctness over smoothness knowingly. **No client on
//! this SDK smooths it** — Element X applies each diff as it arrives, Fractal
//! minimizes batches but exempts `Reset`, and iamb sidesteps the whole thing
//! by not using `matrix-sdk-ui` at all.
//!
//! So the recovery is the same one described below — withhold, paginate,
//! re-subscribe, emit one `Reset` — reached by [`reset_shrank`] instead of
//! [`should_reseed`], and bounded by its own counter because a limited sync is
//! routine rather than a fault. See [`should_backfill`].
//!
//! ### Coalescing the recovery into one visible transition
//!
//! An earlier version of this fix emitted the emptying batch as its own
//! envelope and let the re-seed's diffs trickle in afterwards, exactly as
//! `matrix_sdk_ui` produced them. That recovers correctly but is exactly
//! what makes it *visible*: the webview renders the room empty for the
//! envelope carrying the `Clear`, then watches it refill over the next
//! couple of diffs a moment later — correct, but it looks broken.
//!
//! [`decide_batch`] is what stops the emptying batch from ever reaching
//! [`emit_ops`] on its own. Given the materialized length before a batch and
//! the batch itself, it decides purely (via [`should_reseed`], fed by
//! `core::dto::ops_len_after`'s peek at what the batch's *length* effect
//! would be — never mutating the real materialized list to find out, which
//! is what keeps that peek from disturbing the "last-emitted `seq` and the
//! materialized list stay mutually consistent" invariant [`TimelineState`]
//! documents) whether to hand the batch back for the streaming task to fold
//! and emit as usual, or to signal "hold this one — re-seed instead". On
//! that second outcome the streaming task:
//!
//! 1. Never folds or emits the emptying batch at all — the materialized
//!    state and last-emitted `seq` are untouched, so a `snapshot()` racing
//!    this window still sees the old (stale, but self-consistent) content,
//!    never a state that claims to be empty at a `seq` that never described
//!    that.
//! 2. Awaits the same inline `paginate_backwards(INITIAL_PAGE_SIZE)` call
//!    the un-coalesced recovery used — same cancellation story: a room
//!    switch's `task.abort()` (`FocusedTimeline::clear_and_join`) cancels it
//!    exactly like every other await point in this task, no separate task to
//!    leak or race against a teardown.
//! 3. **Re-subscribes** — `Timeline::subscribe()` again, not a continuation
//!    of the stream already in hand — for an authoritative snapshot of
//!    whatever the timeline actually contains at that point, regardless of
//!    whether the re-seed found history to show, found none (a real gap
//!    that resolves to nothing further, or the timeline's genuine start), or
//!    the `paginate_backwards` call itself returned an error: this step
//!    doesn't branch on that result, it just re-subscribes either way, so a
//!    failure converges on "whatever is really there right now" instead of
//!    holding the stale pre-clear content forever.
//! 4. Emits that snapshot as a single [`DiffOp::Reset`] — [`coalesced_reset`]
//!    — through the exact same [`emit_ops`]/`seq` every other envelope on
//!    this stream uses, so exactly one `seq` is consumed for the whole
//!    transition and the webview's gap detector sees a continuous sequence,
//!    not a restart. The webview goes directly from the old content to the
//!    new; it never observes the empty state in between.
//! 5. Swaps the task's stream onto the freshly-subscribed one and drops the
//!    old one. This is what makes step 3 safe rather than merely
//!    convenient: the old stream may still have diffs queued describing the
//!    very transition just resolved (the `Clear` that triggered this, and
//!    whatever the re-seed's own pagination produced) — those are never
//!    read, folded, or emitted, they are discarded along with the stream
//!    that held them, so nothing can double-apply on top of the `Reset`
//!    that already accounts for all of it. The fresh stream's first future
//!    diff picks up from exactly where the fresh snapshot left off, per
//!    `Timeline::subscribe`'s own contract — the same guarantee the very
//!    first subscription in [`FocusedTimeline::subscribe`] already relies
//!    on.
//!
//! ## A timeline built while a sync lands
//!
//! Issue #2: a message this account sent from another client vanished from
//! an open room, and this client's own next message showed twice. Neither was
//! this module's doing. It was the SDK timeline underneath, corrupt from the
//! moment it was built.
//!
//! `matrix_sdk_ui`'s `TimelineBuilder::build` (0.18, `timeline/builder.rs`;
//! 0.19 has the same shape) subscribes to the room's event cache and throws
//! the snapshot away, awaits `latest_encryption_state()` — a network request
//! when the room's encryption state is not yet known — and only then reads
//! the cache's events for the initial items (`init_focus`). An event that
//! lands in between is in both: in the initial items, and in the update the
//! discarded subscription then delivers. The SDK's list of remote events
//! holds it twice, and so does its item list.
//!
//! The duplicates are the visible part. The damage is that every later
//! **positional** op the event cache sends — `Remove { index }` when it
//! deduplicates this client's own sent message against the server's copy —
//! lands on the wrong entry. Reproduced live against tuwunel 1.9.1: the
//! removal meant for this client's own message deleted the other device's
//! message instead, and the own message was left on screen twice. A bare
//! `room.timeline_builder()` with no code of ours in the path did the same.
//! Reopening the room fixed it, because that builds a new timeline.
//!
//! So that is the fix: [`build_verified_timeline`] builds, subscribes, lets
//! the SDK's own background task apply whatever was queued
//! ([`BUILD_SETTLE_IDLE`]), then compares the rows' remote event ids with the
//! event cache's ([`timeline_drift`]). A duplicate, or a row the cache does
//! not hold, means the build raced; the timeline is dropped and built again,
//! and the first frame hosts see is the clean one. The streaming loop keeps a
//! cheaper backstop — duplicates only, no cache read — and rebuilds the same
//! way, coalesced into one `Reset`, if a corruption slipped past the settle.
//!
//! Hiding the duplicate rows in the projection instead was considered and
//! rejected. The materialized list here has to stay index-for-index with the
//! SDK's, because every op after it is positional; dropping a row would
//! misaim the next op exactly the way the SDK's own list does, and the
//! misaimed `Remove` inside the SDK would still delete a real message.

use crate::event::{CoreEvent, EventSink};
use matrix_sdk::room::reply::{EnforceThread, Reply};
use matrix_sdk::ruma::events::room::message::{AddMentions, ReplyWithinThread};

use std::collections::HashSet;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eyeball_im::VectorDiff;
use futures_util::{Stream, StreamExt};
use imbl::Vector;
use matrix_sdk::room::edit::EditedContent;
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::events::room::message::{
    FormattedBody, MessageFormat, MessageType, RoomMessageEventContent,
    RoomMessageEventContentWithoutRelation,
};
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::events::Mentions;
use matrix_sdk::ruma::html::{
    ElementAttributesSchemes, Html, HtmlSanitizerMode, ListBehavior, PropertiesNames,
    SanitizerConfig,
};
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedUserId, RoomId, UInt, UserId};
use matrix_sdk::{Client, Room};
use matrix_sdk_ui::timeline::{
    default_event_filter, EventSendState, EventTimelineItem, MembershipChange, MsgLikeKind,
    ReactionsByKeyBySender, RoomExt, Timeline, TimelineDetails, TimelineEventItemId, TimelineItem,
    TimelineItemContent, TimelineItemKind, TimelineReadReceiptTracking, VirtualTimelineItem,
};
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use super::dto::{
    apply_ops, collapse_reinsertions, op_name, op_values, ops_len_after, project_diff,
    DiffEnvelope, DiffOp, MediaMetaDto, ReactionDto, ReplyToDto, SeqCounter, TimelineItemDto,
    TimelineRow, TypingUserDto,
};
use super::error::{CoreError, CoreResult};

/// Tauri event channel carrying timeline diffs for the webview's timeline
/// store.
pub const TIMELINE_DIFF_EVENT: &str = "sm://timeline/diff";

/// The `DiffEnvelope::channel` value used for every timeline envelope.
const TIMELINE_CHANNEL: &str = "timeline";

/// Tauri event channel carrying the focused room's current typing state.
///
/// Unlike [`TIMELINE_DIFF_EVENT`], this carries no sequence number and no
/// diff ops — just the *current* list of who's typing, replacing whatever
/// the webview showed before. That's a deliberate simplification, not an
/// oversight: an `m.typing` ephemeral event is itself always a full replace
/// ("here is who is typing right now"), never an increment, and losing one
/// mid-stream (a broadcast receiver lagging, see [`FocusedTimeline::subscribe`])
/// only means a stale indicator persists a little longer — it self-heals on
/// the next typing change, and the timeout the sender's own client attaches
/// to each `m.typing` event (`matrix-sdk-0.18.0/src/room/mod.rs`'s
/// `TYPING_NOTICE_TIMEOUT`) means the *server* itself pushes a fresh,
/// corrected event once a typer's notice expires, even if that typer's
/// client never sends an explicit "stopped". None of the gap-detection
/// machinery [`TIMELINE_DIFF_EVENT`] needs is worth paying for here.
pub const TYPING_EVENT: &str = "sm://typing";

/// How much history to load when a room is first opened.
///
/// Sliding sync caches only one event per room, so this is what makes an
/// opened room show a conversation rather than a single line. Sized to fill
/// a desktop viewport and leave something to scroll, which is also what lets
/// the UI's scroll-triggered pagination take over from here.
const INITIAL_PAGE_SIZE: u16 = 30;

/// Cap on how many times one streaming task will re-seed itself (see
/// [`should_reseed`]) over its whole lifetime.
///
/// This is what makes re-seeding safe against two very different failure
/// shapes without telling them apart:
///
/// - A genuinely empty room can't cause a loop in the first place —
///   [`should_reseed`] only fires on a non-empty-to-empty *transition*, and
///   an empty room never produces one after its first (also-empty) seed — so
///   this bound is not what protects that case.
/// - What it *does* bound is a room that keeps re-triggering the condition
///   (repeated gappy syncs, or a re-seed pagination that itself lands the
///   list back at zero some other way): each occurrence consumes one of a
///   small, fixed budget, so the streaming task can re-seed at most this many
///   times total, ever, no matter how many times the condition recurs.
///
/// Three is generous enough to ride out a burst of limited syncs in one
/// sitting while still being obviously finite. Hitting the cap doesn't wedge
/// anything further: the existing manual recovery (switch rooms and back,
/// which tears down and rebuilds this task from scratch — see
/// [`FocusedTimeline::subscribe`]'s doc comment) still works exactly as it
/// does today. The only user-visible change at the cap is that
/// [`decide_batch`] stops withholding the emptying batch and lets it through
/// as an ordinary emit instead (see this module's "Coalescing the recovery
/// into one visible transition" doc comment) — the room shows the old,
/// pre-coalescing flicker rather than staying empty forever, which is still
/// strictly better than an unbounded retry loop.
const MAX_RESEED_ATTEMPTS: u32 = 3;

/// How long the re-seed waits for the timeline to refill before it accepts
/// that the room really is empty.
///
/// The rebuild follows the clear by milliseconds in practice (10ms in the live
/// log that found this), so this is a ceiling rather than a delay anybody
/// waits out — the loop stops the moment there is something to show.
const RESEED_SETTLE: Duration = Duration::from_millis(500);

/// The sequence number of the last diff folded into the materialized item
/// list, and the resulting list itself — always mutually consistent (see
/// `core::rooms::RoomListHandle`'s identical `RoomListSnapshot` for why).
type TimelineState = (u64, Vec<TimelineRow>);

/// The streaming task's diff stream, boxed to erase `Timeline::subscribe`'s
/// concrete (unnameable) return type.
///
/// Needed because of the "Coalescing the recovery into one visible
/// transition" mechanism above (this module's doc comment): the streaming
/// task must be able to swap in a *fresh* stream, from a *later, separate*
/// `subscribe()` call, after re-seeding. A plain `impl Stream` local can be
/// pinned in place (`futures_util::pin_mut!`) and read from, but a pinned
/// local can't be reassigned to point at a different value — boxing turns
/// each stream into an owned, movable value instead, so the task can just do
/// `current_stream = Box::pin(fresh_stream);` and carry on reading from the
/// same variable.
type TimelineDiffStream = Pin<Box<dyn Stream<Item = Vec<VectorDiff<Arc<TimelineItem>>>> + Send>>;

/// The focused room's SDK timeline, shared between the handle (sends,
/// reactions, pagination) and the streaming task, which may swap in a
/// rebuilt one. See this module's "A timeline built while a sync lands".
type TimelineSlot = Arc<Mutex<Arc<Timeline>>>;

/// How many times [`build_verified_timeline`] builds a timeline before it
/// hands back what it has, corrupt or not.
///
/// The race it guards against needs a sync to land inside one `build()` call,
/// and the second build no longer waits on the network for the room's
/// encryption state (the first one cached it), so the window it rode is
/// mostly gone. Three is room for bad luck, and still finite.
const MAX_TIMELINE_BUILDS: u32 = 3;

/// How many times the streaming task may rebuild the SDK timeline after the
/// build-time check passed — the backstop for a corruption the settle window
/// missed. Per subscription, never refilled: a rebuild that does not clear the
/// duplicates would otherwise run again on every batch. Reopening the room
/// starts a fresh budget.
const MAX_LIVE_REBUILDS: u32 = 3;

/// How long the SDK timeline must stay quiet after it is built before its
/// items are checked.
///
/// The update that corrupts a timeline is already queued when `build()`
/// returns; the SDK's own background task applies it a moment later. This is
/// the wait for that moment, and a healthy room pays it once, on open.
const BUILD_SETTLE_IDLE: Duration = Duration::from_millis(50);

/// The most the settle may take in total, however busy the room is.
const BUILD_SETTLE_MAX: Duration = Duration::from_millis(400);

/// A built, subscribed and checked SDK timeline — what
/// [`build_verified_timeline`] returns.
struct VerifiedTimeline {
    timeline: Arc<Timeline>,
    /// The settled items, projected: the first frame hosts see.
    rows: Vec<TimelineRow>,
    /// Picks up exactly where `rows` leaves off.
    stream: TimelineDiffStream,
}

/// What [`timeline_drift`] found wrong with a list of rows. Event ids only.
#[derive(Debug, Default, PartialEq, Eq)]
struct TimelineDrift {
    /// Remote event ids that appear on more than one row, each listed once.
    duplicated: Vec<String>,
    /// Remote event ids the room's event cache does not hold.
    unknown: Vec<String>,
}

impl TimelineDrift {
    fn is_clean(&self) -> bool {
        self.duplicated.is_empty() && self.unknown.is_empty()
    }
}

/// What [`FocusedTimeline::snapshot`] hands the webview: `(subject, seq,
/// items)` — the room id the snapshot belongs to, followed by the same
/// `(seq, items)` pair the room list returns.
///
/// The subject is not decoration. Spec §4 defines the sequence as
/// "monotonic, per channel+**subject**", and the timeline channel's subject
/// changes every time the user switches rooms. A snapshot without it cannot
/// be checked against the room the webview currently has focused, so a
/// resync issued during a room switch — where the fast mutex read behind
/// this call easily beats the slow `room.timeline()` build behind
/// `timeline_subscribe` — would be served out of the *previous* room's
/// still-installed handle and silently install that room's messages, at that
/// room's high seq, under the new room's header. The new room's stream then
/// starts back at seq 1 and is discarded as duplicates, so the wrong
/// messages stay until the next room switch. Returning the subject lets the
/// webview reject exactly that.
pub type TimelineSnapshot = (String, u64, Vec<TimelineRow>);

/// Build a [`TimelineItemDto`] from already-extracted parts.
///
/// Pure and SDK-free on purpose: it is the part `project_item` delegates
/// to, so the projection logic is testable without a live homeserver or SDK
/// timeline item.
#[allow(clippy::too_many_arguments)]
pub fn project_item_parts(
    id: &str,
    event_id: Option<&str>,
    kind: &str,
    msgtype: Option<&str>,
    detail: Option<&str>,
    sender: Option<&str>,
    sender_display_name: Option<&str>,
    sender_avatar: Option<&str>,
    editable: bool,
    body: Option<&str>,
    formatted_body: Option<&str>,
    media: Option<MediaMetaDto>,
    custom_payload: Option<serde_json::Value>,
    timestamp_ms: Option<u64>,
    is_own: bool,
    send_state: Option<crate::dto::DeliveryState>,
    reply_to: Option<ReplyToDto>,
    edited: bool,
    reactions: Vec<ReactionDto>,
    read_by: Vec<String>,
) -> TimelineItemDto {
    TimelineItemDto {
        id: id.to_string(),
        event_id: event_id.map(str::to_string),
        kind: kind.to_string(),
        msgtype: msgtype.map(str::to_string),
        detail: detail.map(str::to_string),
        sender: sender.map(str::to_string),
        sender_display_name: sender_display_name.map(str::to_string),
        sender_avatar: sender_avatar.map(str::to_string),
        editable,
        membership_subject: None,
        thread_root: None,
        thread_replies: None,
        body: body.map(str::to_string),
        formatted_body: formatted_body.map(str::to_string),
        media,
        custom_payload: custom_payload.map(crate::dto::CustomPayload),
        timestamp_ms,
        is_own,
        send_state,
        reply_to,
        edited,
        reactions,
        read_by,
    }
}

/// The URI schemes this app allows a rendered message's `<a href>` to carry
/// once it reaches the webview: `http`, `https`, `mailto`, `matrix`.
///
/// This is not merely a narrower allowance than ruma's `HtmlSanitizerMode::Compat`
/// (`http`, `https`, `ftp`, `mailto`, `magnet`, plus `matrix` — see
/// `ruma-html-0.8.0/src/sanitizer_config/clean.rs`,
/// `spec::allowed_schemes`/`compat::allowed_schemes`) — it is **the** scheme
/// check that actually runs. Ruma's own has a real bug (see
/// [`harden_formatted_body`]'s doc comment for the exact mechanism, verified
/// against ruma-html 0.8.0's source): its scheme-checking loop can exit
/// early and skip `href` entirely when another, scheme-rule-less attribute
/// (`class`, say) is examined first, so `<a class="x"
/// href="javascript:alert(1)">` survives `HtmlSanitizerMode::Compat` with
/// its `javascript:` `href` intact. `harden_formatted_body`'s second pass
/// only reaches a correct answer here because `<a>`'s sole two permitted
/// attributes are `href` and `target`, and `"href" < "target"` in the
/// `BTreeSet<Attribute>` iteration order this loop walks — so `href`,
/// checked against *this* list, is always examined before the loop could
/// reach an attribute with no rule attached. `ftp`/`magnet` (which ruma's
/// own list would still allow, bug notwithstanding) are excluded from this
/// list too, since nothing in this app opens either — every link this app
/// does open goes through the system opener (`tauri-plugin-opener`), not an
/// in-app fetch.
const ALLOWED_LINK_SCHEMES: &[&str] = &["http", "https", "mailto", "matrix"];

/// Elements structurally allowed by ruma's `HtmlSanitizerMode::Compat` that
/// this app removes outright before a formatted body reaches the webview:
///
/// - `img`: this webview has no `mxc://` protocol handler, so even a
///   spec-compliant `<img src="mxc://...">` only ever paints a
///   broken-image icon — and, per [`harden_formatted_body`]'s doc comment,
///   ruma's own restriction of `img src` to `mxc://` is not reliably
///   enforced, so a non-`mxc` (e.g. remote-tracking-beacon) `src` cannot be
///   assumed to have been stopped upstream.
/// - `mx-reply`: `matrix_sdk_ui`'s `Message::from_event` only passes
///   `RemoveReplyFallback::Yes` (which is what makes ruma strip `mx-reply`)
///   when the event actually has an `in_reply_to` relation, and
///   `apply_edit` always passes `RemoveReplyFallback::No` — so a `mx-reply`
///   element is not reliably stripped upstream either. Left in, a crafted
///   `<mx-reply><blockquote><a href="https://matrix.to/#/@victim:example.org">
///   @victim</a><br>fabricated quote</blockquote></mx-reply>` renders with
///   this app's own blockquote styling as what looks like a genuine quoted
///   reply from another user — a spoofing bug the moment replies render
///   (harmless today, since nothing reads `mx-reply` specially yet, but
///   removing the element costs nothing and forecloses the bug before it
///   can exist).
const REMOVED_ELEMENTS: &[&str] = &["img", "mx-reply"];

/// Cap on nested-element depth this app allows in a rendered message body,
/// overriding ruma's own default of 100 (`spec::MAX_DEPTH` in
/// `ruma-html-0.8.0/src/sanitizer_config/clean.rs`) — generous enough for
/// any real message (ordinary markdown rarely nests more than 2-3 levels of
/// `blockquote`/list), tight enough that 100 nested `<ul>` or `<blockquote>`
/// — a valid 64KiB event body can easily carry either — cannot compound
/// their indentation into a message that dwarfs the room it's posted in
/// (measured in review: 100 nested `<ul>` produced a 2009px-wide bubble
/// against a ~512px viewport under ruma's default depth of 100).
const MAX_ELEMENT_DEPTH: u32 = 8;

/// Hardens an already-sanitised message HTML body before it crosses IPC to
/// the webview, which renders it with `{@html}` (`Timeline.svelte`).
///
/// `matrix_sdk_ui::timeline::Message::from_event` already runs ruma's
/// `HtmlSanitizerMode::Compat` allowlist sanitiser over `formatted_body`
/// before this is ever reached (`matrix-sdk-ui-0.18.0/src/lib.rs`,
/// `DEFAULT_SANITIZER_MODE`, applied via `FormattedBody::sanitize_html`).
/// That pass is genuinely reliable for *element*/*attribute* allowlisting —
/// no `<script>`, no inline event handler (`onerror`, ...), no `style`
/// attribute survives it, on any element, full stop; those are enforced by
/// a separate, correctly-implemented code path
/// (`SanitizerConfig::clean_element_attributes`) that this function does
/// not need to (and does not) redo.
///
/// It is **not** reliable for the *scheme* checks on `<a href>`/`<img
/// src>`, and this function is not belt-and-braces layered on top of a
/// working upstream check for those two — without it, both of the
/// following reach this app's `{@html}` unchanged:
///
/// - **`<img>` can survive with a remote `src`.** Ruma restricts `img src`
///   to a valid `mxc://` URI in principle (`spec::allowed_schemes` —
///   `("img", "src") => &["mxc"]`), but the loop that enforces it
///   (`ruma-html-0.8.0/src/sanitizer_config/clean.rs`, the `for attr in
///   attrs.iter()` loop inside `node_action`) has a bug: for each
///   attribute on the element, in `BTreeSet<Attribute>` order, it looks up
///   a scheme rule for that specific attribute name, and the moment it
///   finds an attribute with *no* rule of its own (e.g. `alt`, on `img`),
///   it does `return NodeAction::None` — returning out of the whole
///   function, not just skipping that one attribute — before the loop ever
///   reaches `src`. Concretely: `<img alt="a"
///   src="https://evil.example/beacon.png">` passes
///   `HtmlSanitizerMode::Compat` with its remote `src` completely intact,
///   because `alt` sorts before `src` and the scheme loop never got past
///   it — a tracking beacon leaking the reader's IP to whoever sent the
///   message, the instant it renders. This function does not depend on
///   that loop for `<img>` at all: [`REMOVED_ELEMENTS`] takes effect in
///   `node_action` *before* the scheme-checking loop runs, for either
///   pass, so the element is gone regardless. (Separately: even a
///   `src="mxc://..."` that legitimately passed ruma's check would only
///   ever paint a broken-image icon here, since this webview has no
///   `mxc://` protocol handler — so removing the element outright, rather
///   than rewriting it to its `alt` text, costs nothing real and avoids a
///   second code path that would have to build and escape a replacement
///   text node from attacker-supplied content.)
/// - **`<a href>` can survive with a `javascript:`/`data:` scheme.** Same
///   bug, same loop: `<a class="x" href="javascript:alert(1)">click</a>`
///   passes ruma's pass with `class` correctly stripped (attribute
///   *removal* is that separate, correctly-implemented code path — this is
///   specifically about the scheme *check*, a different code path in the
///   same file) but `href="javascript:alert(1)"` intact, because `class`
///   sorts before `href` and the scheme loop never got past it. This
///   function's own [`ALLOWED_LINK_SCHEMES`] allowlist is what actually
///   decides a link's fate here — see that constant's doc comment for why
///   it survives the same bug (in short: `<a>` only has two permitted
///   attributes, `href` and `target`, and `href` always sorts first, so
///   this pass's own `href` check is never skipped the way an
///   attacker-chosen decoy attribute could skip it upstream).
///
/// In short: **this function, not ruma's `HtmlSanitizerMode::Compat`, is
/// the actual enforcement for the `<img>`/`<a href>` rules above.** Do not
/// delete or weaken it on the assumption ruma's own allowlist already
/// covers this reliably — it doesn't, for exactly the two things that
/// matter most here (a remote-tracking `<img>`, a script-executing `<a
/// href>`). This module's tests cover the composed pipeline (both passes,
/// in the order the app actually runs them), not just this function in
/// isolation, specifically because testing it alone cannot catch a bug
/// that depends on what the *first* pass already stripped out.
///
/// Pure string-in, string-out and independent of any live SDK/timeline
/// object, so it's unit-testable on its own too (see this module's tests).
fn harden_formatted_body(html: &str) -> String {
    let config = SanitizerConfig::with_mode(HtmlSanitizerMode::Compat)
        .remove_elements(REMOVED_ELEMENTS.iter().copied())
        .max_depth(MAX_ELEMENT_DEPTH)
        .allow_schemes(
            [ElementAttributesSchemes {
                element: "a",
                attr_schemes: &[PropertiesNames {
                    parent: "href",
                    properties: ALLOWED_LINK_SCHEMES,
                }],
            }],
            ListBehavior::Override,
        );
    let parsed = Html::parse(html);
    parsed.sanitize_with(&config);
    parsed.to_string()
}

/// Extracts and hardens a message's HTML formatted body, if it has one whose
/// `format` is `org.matrix.custom.html` (`MessageFormat::Html` — the only
/// format the spec defines; anything else, including an absent `formatted`
/// field, projects to `None` here exactly as if the message had no
/// formatted body at all).
///
/// Only `m.text` and `m.notice` are handled — both render a bubble with
/// `{@html formattedBody}` in `Timeline.svelte` when this is `Some`.
/// `m.emote` also carries a `formatted: Option<FormattedBody>` field in
/// ruma's model (`ruma_events::room::message::EmoteMessageEventContent`),
/// but `Timeline.svelte`'s emote view renders only the plain `{item.body}`
/// centred italic line, never `formattedBody` — so computing (and hardening)
/// an HTML string for it here would be dead weight with no consumer.
/// Extend this match, and `Timeline.svelte`'s emote branch to actually
/// render it, together if that ever changes; every other msgtype has no
/// `formatted` field at all in ruma's model and returns `None`.
fn formatted_html_body(msgtype: &MessageType) -> Option<String> {
    let formatted: &FormattedBody = match msgtype {
        MessageType::Text(m) => m.formatted.as_ref(),
        MessageType::Notice(m) => m.formatted.as_ref(),
        _ => None,
    }?;
    if formatted.format != MessageFormat::Html {
        return None;
    }
    Some(harden_formatted_body(&formatted.body))
}

/// `MilliSecondsSinceUnixEpoch` wraps `js_int::UInt`, which only converts to
/// `i64`/`i128` directly; it is always non-negative and within `i64::MAX`,
/// so the round trip through `i64` is exact (same reasoning as
/// `core::rooms::project_room`'s identical conversion).
fn timestamp_to_millis(ts: MilliSecondsSinceUnixEpoch) -> u64 {
    i64::from(ts.get()) as u64
}

/// A `UInt`'s value as `u64`. `UInt` only converts to `i64`/`i128` directly
/// (no direct `u64` conversion exists in `js_int` 0.2), so this goes through
/// `i64` — exactly [`timestamp_to_millis`]'s reasoning above: `UInt` is
/// always non-negative and within `i64::MAX`, so the round trip is exact.
fn uint_to_u64(value: UInt) -> u64 {
    i64::from(value) as u64
}

/// Extracts the real `MediaSource` — `Plain(OwnedMxcUri)` or
/// `Encrypted(Box<EncryptedFile>)` — from a media message's `MessageType`.
/// `None` for a msgtype that isn't one of the four media kinds this pass
/// renders.
///
/// This is deliberately the *only* place the SDK's `MediaSource` is reached
/// for a message: [`FocusedTimeline::media_source`] is what calls it, from a
/// live timeline item looked up by event id, and hands the result straight
/// to `core::media::message_media_thumbnail` — never through
/// [`TimelineItemDto`], which carries only [`MediaMetaDto`]'s plain metadata
/// (see that struct's doc comment for why bytes/sources never cross IPC).
/// The name a media message should be saved under.
///
/// `filename()` on each content type, which falls back to `body` when the
/// event carried no separate filename — the same resolution `media_meta` uses
/// for the row's label, so what the timeline calls a file is what lands on
/// disk. Anything without one is `download`, because a save dialog with an
/// empty name is a dialog nobody can complete.
pub fn media_filename(msgtype: &MessageType) -> String {
    let name = match msgtype {
        MessageType::Image(m) => m.filename().to_string(),
        MessageType::File(m) => m.filename().to_string(),
        MessageType::Audio(m) => m.filename().to_string(),
        MessageType::Video(m) => m.filename().to_string(),
        _ => String::new(),
    };

    // A name is not a path. A sender controls this string, and `../` in it
    // would aim the save dialog somewhere the reader did not choose.
    crate::media::safe_filename(&name)
}

/// The mimetype a media message's sender declared. A claim, not a fact: a host
/// that picks a viewer by it should still let the viewer judge the bytes.
fn message_media_mimetype(msgtype: &MessageType) -> Option<String> {
    match msgtype {
        MessageType::Image(m) => m.info.as_ref().and_then(|i| i.mimetype.clone()),
        MessageType::File(m) => m.info.as_ref().and_then(|i| i.mimetype.clone()),
        MessageType::Audio(m) => m.info.as_ref().and_then(|i| i.mimetype.clone()),
        MessageType::Video(m) => m.info.as_ref().and_then(|i| i.mimetype.clone()),
        _ => None,
    }
}

fn message_media_source(msgtype: &MessageType) -> Option<MediaSource> {
    match msgtype {
        MessageType::Image(m) => Some(m.source.clone()),
        MessageType::File(m) => Some(m.source.clone()),
        MessageType::Audio(m) => Some(m.source.clone()),
        MessageType::Video(m) => Some(m.source.clone()),
        _ => None,
    }
}

/// Projects a media message's size/dimension metadata into the wire
/// [`MediaMetaDto`] — never its bytes (see that struct's doc comment).
/// `None` for anything that isn't one of the four media msgtypes this pass
/// renders.
///
/// Width/height are only ever populated for `m.image`, straight from
/// `ImageInfo` — see [`MediaMetaDto::width`]'s doc comment for why `m.video`
/// (whose `VideoInfo` carries the same two fields) doesn't get them too.
/// `filename` uses each content type's own `filename()` method, which falls
/// back to `body` when the event carries no separate `filename` field.
pub(crate) fn media_meta(msgtype: &MessageType) -> Option<MediaMetaDto> {
    match msgtype {
        MessageType::Image(m) => Some(MediaMetaDto {
            filename: m.filename().to_string(),
            mimetype: m.info.as_ref().and_then(|i| i.mimetype.clone()),
            size: m.info.as_ref().and_then(|i| i.size).map(uint_to_u64),
            width: m.info.as_ref().and_then(|i| i.width).map(uint_to_u64),
            height: m.info.as_ref().and_then(|i| i.height).map(uint_to_u64),
            audio: None,
        }),
        MessageType::File(m) => Some(MediaMetaDto {
            filename: m.filename().to_string(),
            mimetype: m.info.as_ref().and_then(|i| i.mimetype.clone()),
            size: m.info.as_ref().and_then(|i| i.size).map(uint_to_u64),
            width: None,
            height: None,
            audio: None,
        }),
        MessageType::Audio(m) => Some(MediaMetaDto {
            filename: m.filename().to_string(),
            mimetype: m.info.as_ref().and_then(|i| i.mimetype.clone()),
            size: m.info.as_ref().and_then(|i| i.size).map(uint_to_u64),
            width: None,
            height: None,
            audio: Some(crate::audio::audio_meta(m)),
        }),
        MessageType::Video(m) => Some(MediaMetaDto {
            filename: m.filename().to_string(),
            mimetype: m.info.as_ref().and_then(|i| i.mimetype.clone()),
            size: m.info.as_ref().and_then(|i| i.size).map(uint_to_u64),
            width: None,
            height: None,
            audio: None,
        }),
        _ => None,
    }
}

/// Cap, in bytes of its own UTF-8 JSON serialization, on a custom event's
/// `content` payload as it crosses IPC ([`TimelineItemDto::custom_payload`]).
///
/// This is the enforcement point `docs/matrix-events.md` §G calls for:
/// Matrix's own event-size limit is 64KiB, and the timeline streams as
/// `VectorDiff`s where a `Set` op re-sends the *whole* item (same reasoning
/// as [`MediaMetaDto`]'s doc comment on why media bytes never cross IPC at
/// all) — so an unbounded custom payload would let one 64KiB event turn every
/// edit/reaction/redaction touching it into a 64KiB re-send, repeatedly, for
/// as long as it stays in the materialized list. 8KiB is chosen to leave
/// generous room for a real card/run/permission-request schema (structured
/// JSON with a handful of string/number fields and short nested objects is a
/// few hundred bytes to a couple of KiB in practice) while still capping the
/// worst case at an eighth of the spec's own event-size ceiling, well clear
/// of the rest of the event's envelope (`type`, `sender`, `event_id`,
/// `origin_server_ts`, `unsigned`, …) that shares the same 64KiB budget. A
/// schema that genuinely needs more than this should carry a reference (a
/// Superpipeline card/run id the client resolves via its own API) rather than
/// embedding the full payload inline — the same shape this app already uses
/// for media (metadata inline, bytes fetched on demand).
///
/// Oversized payloads are **dropped whole**, never truncated — see
/// [`bound_custom_payload`] — because a byte-truncated JSON object is not
/// valid JSON, and the whole reason this crosses IPC as a `serde_json::Value`
/// rather than a raw string is so the webview never has to parse (or fail to
/// parse) attacker-influenced text at all.
pub const CUSTOM_PAYLOAD_MAX_BYTES: usize = 8 * 1024;

/// Extracts the plain-text fallback body Matrix convention puts on a custom
/// event — `docs/matrix-events.md` §G requires "every one must carry a
/// plain-text fallback body, so Element and Cinny remain usable clients
/// against the same rooms" — from an already-parsed `content` object.
///
/// Pure: operates on a `serde_json::Value` already extracted from the SDK's
/// raw JSON, so it's unit-testable with a plain JSON literal (see this
/// module's tests) without a live timeline item. `None` when `content` isn't
/// a JSON object, has no `body` field, or `body` isn't a string — a hostile
/// or malformed payload degrades to "no fallback body" rather than this
/// function guessing at a type coercion.
fn extract_custom_body(content: &serde_json::Value) -> Option<String> {
    content.get("body")?.as_str().map(str::to_string)
}

/// Bounds a custom event's `content` payload to `max_bytes` of its own
/// serialized size, dropping it whole (never truncating) when it doesn't
/// fit. See [`CUSTOM_PAYLOAD_MAX_BYTES`]'s doc comment for the limit and why
/// dropping, not truncating, is the only sound option here.
///
/// Pure: takes and returns a plain `serde_json::Value`, no SDK type in
/// sight, so it's unit-testable with hand-built JSON (see this module's
/// tests) — [`custom_message_payload`] is the thin adapter that extracts
/// `content` from the SDK's raw JSON and calls this.
fn bound_custom_payload(content: serde_json::Value, max_bytes: usize) -> Option<serde_json::Value> {
    let size = serde_json::to_string(&content)
        .map(|s| s.len())
        .unwrap_or(usize::MAX);
    if size > max_bytes {
        None
    } else {
        Some(content)
    }
}

/// Extracts `(bounded payload, fallback body)` for a `kind: "customMessage"`
/// item from its raw original-event JSON, if any.
///
/// `raw` is `EventTimelineItem::original_json()` — `None` for a local echo
/// (`EventTimelineItemKind::Local`, verified against
/// `matrix-sdk-ui-0.18.0/src/timeline/event_item/mod.rs`) as well as for a
/// remote event the SDK genuinely has no raw JSON for. This app has no
/// compose path for a custom event today (schemas don't exist yet to send),
/// so the local-echo case is only theoretical for now — but it is exactly
/// why this function, not a `.expect`, returns `(None, None)` for it: a
/// just-sent custom event has nothing to project a payload or fallback body
/// from until it round-trips from the server, and both fields already have a
/// documented `None` meaning the webview's fallback chain
/// (`$lib/components/customEvents.ts`) handles the same way it handles any
/// other custom event with nothing to show — the generic placeholder, never
/// a broken or blank render.
///
/// `MsgLikeKind::Other(OtherMessageLike)` carries only the event type (see
/// this module's and `TimelineItemDto::custom_payload`'s doc comments) — this
/// is the one place the content is read back from the raw event instead, via
/// `Raw::get_field`, which parses just the requested top-level key rather
/// than the whole event body into a typed struct ruma has no definition for.
///
/// Extracts the fallback `body` regardless of whether the payload itself
/// passes [`bound_custom_payload`]'s size check — an oversized payload still
/// degrades to a readable line instead of the generic placeholder, per
/// `docs/matrix-events.md` §G's "no custom event should ever render as
/// nothing".
pub(crate) fn custom_message_payload(
    raw: Option<&Raw<AnySyncTimelineEvent>>,
) -> (Option<serde_json::Value>, Option<String>) {
    let Some(raw) = raw else {
        return (None, None);
    };
    let content: serde_json::Value = match raw.get_field("content") {
        Ok(Some(value)) => value,
        Ok(None) | Err(_) => return (None, None),
    };
    let body = extract_custom_body(&content);
    let payload = bound_custom_payload(content, CUSTOM_PAYLOAD_MAX_BYTES);
    (payload, body)
}

/// The turn error card a message's raw event carries under
/// [`crate::turn_error::TURN_ERROR_KEY`], if it carries a valid one.
///
/// `raw` is `EventTimelineItem::original_json()` — the same seam
/// [`custom_message_payload`] reads, for the same reason: the SDK's parsed
/// message content keeps `body` and `msgtype` and discards every other key.
/// For an encrypted room it is the decrypted event, so the card survives
/// encryption. `None` for a local echo, which the hub never is.
///
/// A cheap text search on the raw JSON runs first, because this is called
/// for every message projected — including each re-projection a reaction or
/// a read receipt causes — and almost none of them carry the key. Only a
/// message that mentions it pays for parsing its `content`.
///
/// Any failure — no `content`, no key, a key that is not the card — is
/// `None`, and the message renders as the ordinary message it also is.
fn turn_error_from_raw(
    raw: Option<&Raw<AnySyncTimelineEvent>>,
) -> Option<crate::turn_error::TurnErrorCard> {
    let raw = raw?;
    if !raw.json().get().contains(crate::turn_error::TURN_ERROR_KEY) {
        return None;
    }
    let content: serde_json::Value = raw.get_field("content").ok()??;
    crate::turn_error::parse_turn_error(content.get(crate::turn_error::TURN_ERROR_KEY)?)
}

/// The voice transcript a notice's raw event carries under
/// [`crate::voice_transcript::VOICE_TRANSCRIPT_KEY`], if it carries a valid
/// one.
///
/// [`turn_error_from_raw`]'s twin, with its reasons: `original_json()` is
/// where the key survives the SDK's parsing (and decryption), and a cheap text
/// search keeps every other message from paying for a parse. Any failure is
/// `None`, and the notice renders as the ordinary notice it also is.
fn voice_transcript_from_raw(
    raw: Option<&Raw<AnySyncTimelineEvent>>,
) -> Option<crate::voice_transcript::VoiceNoteTranscript> {
    let raw = raw?;
    if !raw
        .json()
        .get()
        .contains(crate::voice_transcript::VOICE_TRANSCRIPT_KEY)
    {
        return None;
    }
    let content: serde_json::Value = raw.get_field("content").ok()??;
    crate::voice_transcript::parse_voice_transcript(
        content.get(crate::voice_transcript::VOICE_TRANSCRIPT_KEY)?,
    )
}

/// The voice reply a voice message's raw event carries under
/// [`crate::voice_reply::VOICE_REPLY_KEY`], if it carries a valid one.
///
/// [`voice_transcript_from_raw`]'s twin, with its reasons. Any failure is
/// `None`, and the message is the ordinary voice note it also is.
fn voice_reply_from_raw(
    raw: Option<&Raw<AnySyncTimelineEvent>>,
) -> Option<crate::voice_reply::VoiceReplyLink> {
    let raw = raw?;
    if !crate::voice_reply::may_carry_voice_reply(raw.json().get()) {
        return None;
    }
    let content: serde_json::Value = raw.get_field("content").ok()??;
    crate::voice_reply::parse_voice_reply(content.get(crate::voice_reply::VOICE_REPLY_KEY)?)
}

/// The sentence a decision leaves in the room.
///
/// Derived from `option_id` rather than from the option's label, because a
/// label is free text chosen per board ("Ship it", "Looks good", "LGTM") and
/// the room transcript should read the same whoever configured the gate. It is
/// derived in the core rather than on each platform for the same reason the
/// renderer lives here: two hand-written copies of a sentence agree only by
/// convention, and this one is the durable record of who approved what.
///
/// Past tense, because by the time anyone reads it the decision is made.
pub(crate) fn gate_decision_body(option_id: &str, prompt: &str) -> String {
    let verb = match option_id {
        "approve" => "Approved",
        "request_changes" => "Requested changes",
        "reject" => "Rejected",
        // Unreachable through `send_gate_decision`, which refuses an unknown
        // option before this runs. Spelled out anyway so a future option added
        // to GATE_OPTION_IDS without a verb here produces a readable line
        // rather than a panic or an empty one.
        other => other,
    };
    let prompt = prompt.trim();
    if prompt.is_empty() {
        verb.to_string()
    } else {
        format!("{verb} — {prompt}")
    }
}

/// The suite type of a gate decision.
///
/// Carried in `content`, not in the Matrix event type, because the event is an
/// ordinary `m.room.message` — see [`FocusedTimeline::send_gate_decision`].
pub const GATE_DECISION_SUITE_TYPE: &str = "dev.superpipeline.gate.decision.v1";

/// Builds a decision's `content`.
///
/// Split out from the send so the wire shape can be asserted without a
/// homeserver: this is the half that has to agree with two other codebases,
/// and it is pinned by `vendor/treaty/fixtures/ecosystem-identity/matrix_gate_events.json`
/// in AgentPod.
///
/// `comment` is omitted entirely when absent rather than sent as `null` — a
/// key that is present and null and a key that is missing are the same thing
/// to every reader here, and the shorter one is easier to read in a room's
/// raw event view.
pub(crate) fn gate_decision_content(
    gate_id: &str,
    option_id: &str,
    comment: Option<&str>,
    in_reply_to: &str,
    body: &str,
) -> serde_json::Value {
    let mut content = serde_json::json!({
        "msgtype": "m.text",
        "body": body,
        "schema_version": 1,
        "suite_event_type": GATE_DECISION_SUITE_TYPE,
        "gate_id": gate_id,
        "option_id": option_id,
        "m.relates_to": {
            "rel_type": "m.reference",
            "event_id": in_reply_to,
        },
    });
    if let Some(comment) = comment.filter(|c| !c.trim().is_empty()) {
        content["comment"] = serde_json::Value::String(comment.to_string());
    }
    content
}

/// A gate decision's `content`, validated — the whole of what either send
/// path puts on the wire.
///
/// Shared by [`FocusedTimeline::send_gate_decision`] (a gate answered from its
/// card, in the open room) and `Session::send_gate_decision_to` (a gate
/// answered from a notification, with no room open). One builder is what
/// keeps the two from drifting: the Application Service resolves on these
/// exact fields, and a decision that differs by where it was tapped is a gate
/// that resolves from one surface and silently not from the other.
///
/// `option_id` is validated here rather than only at the far end. The bridge
/// would refuse an unknown id anyway, but silently: the reader would see their
/// tap land as a message and the gate stay open, with nothing to explain why.
pub(crate) fn gate_decision_request(
    gate_id: &str,
    option_id: &str,
    comment: Option<&str>,
    in_reply_to: &str,
    prompt: &str,
) -> CoreResult<serde_json::Value> {
    if !crate::custom_events::GATE_OPTION_IDS.contains(&option_id) {
        return Err(CoreError::Protocol(format!(
            "not a gate decision: {option_id}"
        )));
    }
    if gate_id.is_empty() {
        return Err(CoreError::Protocol("a decision needs a gate".into()));
    }
    let event_id = EventId::parse(in_reply_to).map_err(|e| CoreError::Protocol(e.to_string()))?;
    Ok(gate_decision_content(
        gate_id,
        option_id,
        comment,
        event_id.as_str(),
        &gate_decision_body(option_id, prompt),
    ))
}

/// An AgentPod permission answer's `content`: the chosen option's name as a
/// plain message, exactly what the composer would send for the same text
/// ([`mentioning_message`] with nobody mentioned).
///
/// A permission request has no gate to resolve — the hub's matcher reads the
/// room — so the answer is the text itself, as the desktop (`decisionReply.ts`)
/// and Element send it. Named separately from the composer's path so the
/// notification send (`Session::send_permission_answer`) and the in-room one
/// share a single definition of what an answer is.
pub(crate) fn permission_answer_content(option_id: &str) -> RoomMessageEventContent {
    mentioning_message(option_id, &[])
}

/// The event filter every room's `Timeline` is built with
/// ([`FocusedTimeline::subscribe`]) — `matrix_sdk_ui`'s own
/// [`default_event_filter`] plus one addition: an event whose content ruma
/// couldn't match to any type it knows (ruma's own catch-all
/// `AnyMessageLikeEventContent::_Custom` variant — verified against
/// `ruma-macros-0.19.0/src/events/event_enum/event_kind_enum/content.rs`) is
/// let through too.
///
/// This is the fix for a gap traced directly against `matrix-sdk-ui-0.18.0`'s
/// source (`src/timeline/controller/mod.rs`, `default_event_filter`): its own
/// match on a message-like event's content ends in an unqualified `_ =>
/// false`, with **no exception for an unrecognized type**. Concretely, that
/// means the plain `room.timeline()` this module used before this filter
/// existed would silently drop a custom Superpipeline card/run/permission-request
/// event *before it was ever added to the timeline's item list at all* — it
/// would never become a `MsgLikeKind::Other` item, `original_json()` would
/// never be called on it, and `docs/matrix-events.md` §G's whole "arrives as
/// `MsgLikeKind::Other`" premise would be false in practice. Verified
/// empirically too: an integration test against a real, SDK-built custom
/// message-like event synced through a mocked homeserver timed out waiting
/// for a diff batch under the plain default filter, and passed once this
/// override was applied (see `tests/timeline_projection.rs`'s
/// `custom_message_like_event_*` tests).
///
/// Every other event this app's default filter would already show or
/// suppress is untouched — this only *adds back* the one case a custom event
/// needs, via `default_event_filter(event, rules) ||` short-circuiting
/// before this function's own check ever runs, so nothing here can make this
/// app show anything the SDK's own filter wouldn't (edits, a redaction of an
/// existing message, an aggregated beacon update, an `m.call.decline`, ...
/// all stay exactly as suppressed as they were).
pub fn timeline_event_filter(event: &AnySyncTimelineEvent, rules: &RoomVersionRules) -> bool {
    if default_event_filter(event, rules) {
        return true;
    }
    let AnySyncTimelineEvent::MessageLike(msg) = event else {
        return false;
    };
    matches!(
        msg.original_content(),
        Some(AnyMessageLikeEventContent::_Custom(_))
    )
}

/// Maps an SDK send state onto the wire vocabulary.
///
/// Exhaustive and wildcard-free on purpose: if the SDK ever adds an
/// `EventSendState` variant, this must fail to compile rather than silently
/// misreport a message's delivery state.
fn send_state_name(state: &EventSendState) -> crate::dto::DeliveryState {
    use crate::dto::DeliveryState;
    match state {
        EventSendState::NotSentYet { .. } => DeliveryState::NotSentYet,
        EventSendState::SendingFailed { .. } => DeliveryState::SendingFailed,
        EventSendState::Sent { .. } => DeliveryState::Sent,
    }
}

/// The event this item addresses, or `None` while it is still a local echo.
///
/// **Not** the item's identity — that is `TimelineItem::unique_id()`, which
/// holds still across this transition. See [`crate::dto::TimelineItemDto`]'s
/// field docs for why the two were separated.
fn event_item_event_id(event: &EventTimelineItem) -> Option<String> {
    match event.identifier() {
        TimelineEventItemId::TransactionId(_) => None,
        TimelineEventItemId::EventId(id) => Some(id.to_string()),
    }
}

/// Maps an SDK `MembershipChange` onto the wire vocabulary, handling the
/// outer `Option` (an event whose membership change the SDK couldn't
/// compute) explicitly rather than folding it into a wildcard.
///
/// Exhaustive over both the `Option` and every `MembershipChange` variant —
/// like `send_state_name`, this must fail to compile if the SDK adds a
/// variant, rather than silently mislabel a membership line.
fn membership_change_name(change: Option<MembershipChange>) -> &'static str {
    let Some(change) = change else {
        return "unknown";
    };
    match change {
        MembershipChange::None => "none",
        MembershipChange::Error => "error",
        MembershipChange::Joined => "joined",
        MembershipChange::Left => "left",
        MembershipChange::Banned => "banned",
        MembershipChange::Unbanned => "unbanned",
        MembershipChange::Kicked => "kicked",
        MembershipChange::Invited => "invited",
        MembershipChange::KickedAndBanned => "kickedAndBanned",
        MembershipChange::InvitationAccepted => "invitationAccepted",
        MembershipChange::InvitationRejected => "invitationRejected",
        MembershipChange::InvitationRevoked => "invitationRevoked",
        MembershipChange::Knocked => "knocked",
        MembershipChange::KnockAccepted => "knockAccepted",
        MembershipChange::KnockRetracted => "knockRetracted",
        MembershipChange::KnockDenied => "knockDenied",
        MembershipChange::NotImplemented => "notImplemented",
    }
}

/// Projects the SDK's `TimelineItemContent` taxonomy into the wire `(kind,
/// msgtype, detail)` triple documented on [`TimelineItemDto`] and in
/// `docs/matrix-events.md`.
///
/// Exhaustive with **no wildcard arm**, like `send_state_name` and
/// `project_diff`: a future `TimelineItemContent` (or `MsgLikeKind`) variant
/// must fail this to compile rather than silently fall through to the old
/// "Unsupported event" behaviour this refactor exists to remove.
fn classify_content(
    content: &TimelineItemContent,
) -> (&'static str, Option<String>, Option<String>) {
    match content {
        TimelineItemContent::MsgLike(msg_like) => match &msg_like.kind {
            MsgLikeKind::Message(message) => (
                "message",
                Some(message.msgtype().msgtype().to_string()),
                None,
            ),
            MsgLikeKind::Sticker(_) => ("sticker", None, None),
            MsgLikeKind::Poll(_) => ("poll", None, None),
            MsgLikeKind::Redacted => ("redacted", None, None),
            MsgLikeKind::UnableToDecrypt(_) => ("unableToDecrypt", None, None),
            MsgLikeKind::Other(other) => {
                ("customMessage", None, Some(other.event_type().to_string()))
            }
            MsgLikeKind::LiveLocation(_) => ("liveLocation", None, None),
        },
        TimelineItemContent::MembershipChange(change) => (
            "membership",
            None,
            Some(membership_change_name(change.change()).to_string()),
        ),
        TimelineItemContent::ProfileChange(_) => ("profileChange", None, None),
        TimelineItemContent::OtherState(state) => (
            "state",
            None,
            Some(state.content().event_type().to_string()),
        ),
        TimelineItemContent::FailedToParseMessageLike { event_type, .. } => {
            ("failedToParse", None, Some(event_type.to_string()))
        }
        TimelineItemContent::FailedToParseState { event_type, .. } => {
            ("failedToParse", None, Some(event_type.to_string()))
        }
        TimelineItemContent::CallInvite => ("callInvite", None, None),
        TimelineItemContent::RtcNotification { .. } => ("rtcNotification", None, None),
    }
}

/// Cap on a quoted reply's body excerpt, in `char`s (not bytes, so a
/// truncation always lands on a valid boundary). Long enough to give the
/// reader a line or two of real context — the point of a reply quote — short
/// enough that a message right up against the spec's 64KiB event size limit
/// still crosses IPC as a few hundred bytes, not the whole thing. This is the
/// actual enforcement point for "truncate in the core": the webview never
/// receives more than this, regardless of what CSS does with it, so a
/// display-only line-clamp can never be the only thing standing between a
/// quoted 64KiB message and the wire.
const REPLY_EXCERPT_MAX_CHARS: usize = 160;

/// Truncates a message body down to [`REPLY_EXCERPT_MAX_CHARS`] `char`s,
/// appending an ellipsis when anything was actually cut. Pure and SDK-free —
/// [`reply_to_dto`] is the thin adapter that pulls a parent's raw body out of
/// the SDK's types and hands it here, so this is what's unit-tested (see this
/// module's tests).
fn truncate_reply_excerpt(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.chars().count() <= REPLY_EXCERPT_MAX_CHARS {
        return trimmed.to_string();
    }
    let mut excerpt: String = trimmed.chars().take(REPLY_EXCERPT_MAX_CHARS).collect();
    excerpt.push('…');
    excerpt
}

/// A short label describing *why* a reply's parent has nothing to quote —
/// only ever needed when the parent's content has no body (`reply_to_dto`'s
/// `Ready` arm calls this exactly when `embedded.content.as_message()` is
/// `None`). Classifies the parent's content the same way [`classify_content`]
/// already classifies a top-level item, and maps the resulting `kind` (plus
/// `detail`, for the two kinds that need it) to the same short wording
/// `Timeline.svelte`'s `timelineItemView.ts` (`viewFor`'s placeholder
/// branches) already uses for that event kind — so a reply quoting a
/// redacted, sticker, poll, undecryptable, live-location, call-invite,
/// rtc-notification, custom-message, or failed-to-parse parent reads with
/// the exact vocabulary the reader already knows from encountering that
/// event kind as a top-level item, rather than a second, differently-worded
/// label for the same thing.
///
/// That wording match is **not** exact for `"membership"`, `"profileChange"`
/// or `"state"` — this function returns a fixed generic string for each
/// ("Membership change", "Profile change", "State change"), where `viewFor`
/// itself renders, respectively, a dynamic attributed sentence
/// (`membershipView`, e.g. "Alice joined the room"), nothing at all
/// (`render: "none"`, deliberately suppressed as noise), and a per-event-type
/// decision (`stateView`: specific system text for `m.room.create`/
/// `m.room.encryption`/`m.room.tombstone`, `render: "none"` for every other
/// state event). None of the three is reachable here in practice, which is
/// what makes the generic strings an acceptable placeholder rather than a
/// bug to fix: `Timeline::send_reply` (via the homeserver's
/// `m.relates_to`/`m.in_reply_to` validation) rejects state events as reply
/// targets outright, and `MembershipChange`/`ProfileChange` content is
/// itself carried on a state event — so no parent this function is ever
/// actually called against can classify to any of these three kinds. Fix
/// this comment's claim, not the strings themselves, if that ever changes.
///
/// `None` for `kind == "message"`: every `MsgLikeKind::Message` has a body
/// (`content.as_message()` is always `Some`), so `reply_to_dto` never
/// actually calls this function for that case in practice — included in the
/// match anyway (rather than asserted unreachable) so this function stays
/// total and safe to call with any `classify_content` output, including a
/// hypothetical future caller.
fn reply_parent_label(kind: &str, detail: Option<&str>) -> Option<String> {
    match kind {
        "message" => None,
        "sticker" => Some("Sticker".to_string()),
        "poll" => Some("Poll".to_string()),
        "redacted" => Some("Message deleted".to_string()),
        "unableToDecrypt" => Some("Encrypted message — this device has no key for it".to_string()),
        "liveLocation" => Some("Live location".to_string()),
        "callInvite" => Some("Call".to_string()),
        "rtcNotification" => Some("Call notification".to_string()),
        "customMessage" => Some(format!("Custom event ({})", detail.unwrap_or("unknown"))),
        "membership" => Some("Membership change".to_string()),
        "profileChange" => Some("Profile change".to_string()),
        "state" => Some("State change".to_string()),
        "failedToParse" => Some(format!(
            "Unsupported event ({})",
            detail.unwrap_or("unknown")
        )),
        // Defensive only, mirroring `viewFor`'s own defensive default: no
        // `classify_content` kind reaches this arm today.
        other => Some(format!("Unsupported event ({other})")),
    }
}

/// Cap on a room-list preview, in `char`s (not bytes, so a truncation always
/// lands on a valid boundary — same reasoning as
/// [`REPLY_EXCERPT_MAX_CHARS`]).
///
/// Deliberately *smaller* than a reply excerpt's 160, because the two lines
/// have opposite shapes. A reply quote sits inside the reading column and is
/// allowed to wrap to a couple of lines; a roster preview is one
/// CSS-truncated line in a fixed-width column. That column is `w-72` (288px,
/// `src/routes/+page.svelte`) in the two-pane layout, which at
/// `--text-meta`'s mono face leaves room for roughly 30 characters after the
/// avatar and padding, and at most a full-width row below the 640px collapse
/// point, worth about 85. 100 clears the widest line the roster can ever
/// actually show, so widening the window never reveals the core's truncation
/// where CSS's used to be, and no more.
///
/// The bound matters more here than in the timeline: this crosses IPC on
/// *every* room-list diff, and a `Reset` re-sends every room at once. At 100
/// `char`s a 200-room resync carries at most ~20k characters of preview;
/// unbounded, each of those rooms could carry a body right up against
/// Matrix's 64KiB event limit — 12.8MB in one envelope — for a line that
/// shows thirty characters.
pub const PREVIEW_MAX_CHARS: usize = 100;

/// The three room-list preview facts `RoomSummary` carries, resolved
/// together so they cannot disagree: there is never an `is_own` or an
/// `event_type` without preview text to attach them to (see
/// [`crate::rooms::project_room_parts`], which destructures this into
/// the wire fields).
#[derive(Debug, Clone, PartialEq)]
pub struct MessagePreview {
    /// Already whitespace-collapsed and bounded to [`PREVIEW_MAX_CHARS`].
    /// Never carries a sender prefix — composing `You: ` is the webview's
    /// job, per the spec's §6.1.1 core contract.
    pub text: String,
    /// Whether this account sent the previewed event.
    pub is_own: bool,
    /// Whether [`Self::text`] already names its own sender, so a caller
    /// adding a `You: `-style prefix would double-name them.
    ///
    /// True for an emote, which renders as `"<Name> waves"` to match the
    /// timeline; false for everything else. This states a property of the
    /// string this module produced rather than second-guessing what the
    /// caller will do with it — the alternatives were all worse: `"You
    /// waves"` needs verb conjugation the core cannot do, lying about
    /// [`Self::is_own`] poisons a field other things may come to depend on,
    /// and dropping the prefix everywhere loses a real signal on every
    /// non-emote message.
    pub names_sender: bool,
    /// The Matrix event type for a custom (`MsgLikeKind::Other`) event.
    /// `None` here for an ordinary message; `core::rooms::room_preview` sets
    /// it afterwards for someone else's message carrying a decision card —
    /// the roster's pending-decision line keys off it
    /// (`core::room_preview`).
    pub event_type: Option<String>,
}

/// Collapses every run of whitespace — including the newlines a multi-line
/// message body is full of — to a single space, and trims the ends.
///
/// Load-bearing, not cosmetic: the preview is rendered as one line, and a
/// raw `"deploy failed\n\n  stack trace..."` body would otherwise cross IPC
/// with its newlines intact and either render as a single run of spaces or,
/// worse, spend the whole 100-character budget on indentation before the
/// first word of the second line. `split_whitespace` is Unicode-aware, so a
/// non-breaking space or an ideographic space collapses too.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collapses, then bounds `text` to [`PREVIEW_MAX_CHARS`], appending an
/// ellipsis when anything was cut. `None` for a body that is empty or
/// nothing but whitespace — §6.1.1 says the preview line is *omitted*
/// when there is nothing to show, never rendered as an empty row.
fn bound_preview_text(text: &str) -> Option<String> {
    let collapsed = collapse_whitespace(text);
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= PREVIEW_MAX_CHARS {
        return Some(collapsed);
    }
    let mut bounded: String = collapsed.chars().take(PREVIEW_MAX_CHARS).collect();
    bounded.push('…');
    Some(bounded)
}

/// A media message's preview label: its filename when the event carries a
/// usable one, else the kind word the timeline already uses for that
/// msgtype.
///
/// `filename()` falls back to the message `body` (see [`media_meta`]), so
/// this is almost always a real name; the kind words are exactly
/// `timelineItemView.ts`'s own `MEDIA_FILE_LABELS` plus the `"Image"` its
/// `m.image` alt falls back to, so the roster and the timeline never call
/// the same event two different things. Deliberately no emoji: nothing in
/// `Timeline.svelte` renders one for media, and inventing a 📎 vocabulary
/// here would exist only on this surface.
///
/// `None` for any msgtype that is not one of the four media kinds.
fn media_preview_text(msgtype: &MessageType) -> Option<String> {
    let (filename, kind_word) = match msgtype {
        MessageType::Image(m) => (m.filename(), "Image"),
        MessageType::File(m) => (m.filename(), "File"),
        MessageType::Audio(m) => (m.filename(), "Audio"),
        MessageType::Video(m) => (m.filename(), "Video"),
        _ => return None,
    };
    // `bound_preview_text` is what decides a filename is unusable: an empty
    // or whitespace-only one collapses to `None`, and the kind word takes
    // over. Doing it in that order means a hostile filename of nothing but
    // spaces can't produce a blank preview row.
    Some(bound_preview_text(filename).unwrap_or_else(|| kind_word.to_string()))
}

/// The preview text for a message's `MessageType`, or `None` for a msgtype
/// this client does not render as something *said*.
///
/// The eligible set is exactly the set `timelineItemView.ts`'s `messageView`
/// renders as content — `m.text`, `m.notice`, `m.emote`, `m.image`,
/// `m.file`, `m.audio`, `m.video`. Every other msgtype (`m.location`,
/// `m.server_notice`, a msgtype ruma doesn't know) renders in the timeline
/// as an `Unsupported message (…)` placeholder, so previewing its body here
/// would make the roster claim something was said that the timeline itself
/// refuses to show.
///
/// `sender_name` is used only by the emote arm, which renders the way
/// `Timeline.svelte`'s emote branch does — the sender's name followed by the
/// body, because an emote is a sentence *about* its sender and reads as
/// nonsense without one.
fn message_preview_text(
    msgtype: &MessageType,
    sender_name: &str,
    is_own: bool,
) -> Option<(String, bool)> {
    match msgtype {
        MessageType::Text(m) => {
            bound_preview_text(&said_text(&m.body, is_own)).map(|text| (text, false))
        }
        MessageType::Notice(m) => {
            bound_preview_text(&said_text(&m.body, is_own)).map(|text| (text, false))
        }
        // Bound the *composed* line, not the body alone: a display name is
        // as sender-controlled as the message it prefixes here, and ruma
        // imposes no length limit on either.
        //
        // The `true` is `MessagePreview::names_sender`, returned from the
        // same arm that composes the name rather than recomputed from the
        // msgtype elsewhere — so a future arm that also names its sender
        // cannot forget to declare it, and this one cannot stop naming the
        // sender while still claiming to.
        MessageType::Emote(m) => {
            bound_preview_text(&format!("{sender_name} {}", m.body)).map(|text| (text, true))
        }
        MessageType::Image(_)
        | MessageType::File(_)
        | MessageType::Audio(_)
        | MessageType::Video(_) => media_preview_text(msgtype).map(|text| (text, false)),
        // Everything else — `m.location`, `m.server_notice`, an
        // `m.key.verification.request`, a msgtype ruma has no variant for.
        // Not a wildcard over *SDK variants* the way `classify_content`
        // refuses to be: `MessageType` is `#[non_exhaustive]` in ruma, so
        // exhaustiveness here is impossible to enforce at compile time
        // anyway, and the safe default for an unknown msgtype is the one the
        // timeline already picks — an `Unsupported message (…)` placeholder,
        // which is nothing said, which is no preview.
        _ => None,
    }
}

/// What a text body says, as one line of words: a peer's markdown flattened
/// to the text it renders as (`rich::plain_text`), an own body exactly as
/// typed — the same split `item_view` makes for the timeline.
fn said_text(body: &str, is_own: bool) -> String {
    if is_own {
        body.to_string()
    } else {
        crate::rich::plain_text(&crate::rich::blocks_from_markdown(body))
    }
}

/// Builds `(preview text, last_event_type)` from an already-classified
/// latest event, or `None` when the event is not previewable at all.
///
/// Pure over the `(kind, detail)` pair [`classify_content`] produces plus a
/// `MessageType` — the same split as [`reply_parent_label`], and for the
/// same reason: `TimelineItemContent` has no public constructor outside a
/// live synced timeline, while `MessageType` does, so this is the layer that
/// can actually be unit-tested. [`latest_event_preview`] is the thin adapter
/// that classifies real SDK content and calls this.
///
/// Only `"message"` and `"customMessage"` are previewable. Membership
/// changes, renames and other state, reactions, redactions, stickers, polls,
/// live locations, call invites and undecryptable events all return `None`
/// — §6.1.1: the row keeps showing the last thing actually *said*, and shows
/// nothing rather than filling a fleet's roster with restart noise.
///
/// `custom_body` is the plain-text fallback `docs/matrix-events.md` §G
/// requires every custom event to carry. See [`latest_event_preview`] for
/// why the room-list adapter has none to pass today.
fn preview_from_classification(
    kind: &str,
    detail: Option<&str>,
    msgtype: Option<&MessageType>,
    custom_body: Option<&str>,
    sender_name: &str,
    is_own: bool,
) -> Option<MessagePreview> {
    match kind {
        "message" => {
            let (text, names_sender) = message_preview_text(msgtype?, sender_name, is_own)?;
            Some(MessagePreview {
                text,
                is_own,
                names_sender,
                event_type: None,
            })
        }
        "customMessage" => {
            // Never `None`, even with no fallback body and an oversized or
            // absent payload: `docs/matrix-events.md` §G's rule is that no
            // custom event renders as nothing, and `customEvents.ts` applies
            // the same last-resort generic in the webview.
            let text = custom_body
                .and_then(bound_preview_text)
                .unwrap_or_else(|| "Custom event".to_string());
            Some(MessagePreview {
                text,
                is_own,
                // A custom event's fallback `body` is prose the sender wrote
                // for clients that can't render the schema; nothing makes it
                // name its own sender, so `You: ` in front of it is correct.
                names_sender: false,
                event_type: detail.map(str::to_string),
            })
        }
        // Every other `classify_content` kind — membership, profile and
        // state changes, redactions, undecryptable events, stickers, polls,
        // live locations, call invites, RTC notifications, failed parses.
        // Not something said, so no preview. Deliberately a wildcard rather
        // than an exhaustive list: `kind` is a `&'static str` from
        // `classify_content`, so nothing here can be compiler-checked, and
        // "anything I don't recognise shows no preview" is the failure mode
        // §6.1.1 asks for — a *new* kind quietly appearing in the roster
        // would be the bug.
        _ => None,
    }
}

/// Builds the room-list [`MessagePreview`] for a room's latest event,
/// classifying it with the *same* [`classify_content`] the timeline uses so
/// the two surfaces can never disagree about what an event is.
///
/// `sender_name` should be the sender's display name where one is known and
/// their raw user id otherwise, matching `Timeline.svelte`'s own
/// `senderDisplayName ?? sender` fallback for an emote.
///
/// `custom_body` is `None` from the room-list caller
/// (`core::rooms::room_preview`), and that is not an oversight:
/// `MsgLikeKind::Other` discards the event's content (it keeps only the
/// event type — verified against `matrix-sdk-ui-0.18.0`'s
/// `timeline/event_item/content/other.rs`), and the `LatestEventValue` the
/// room list reads carries no raw event to read it back out of, the way
/// `custom_message_payload` does from `EventTimelineItem::original_json`.
/// The parameter exists anyway because the *rule* is real (§6.1.1) and
/// testable, and because the arm is unreachable in production for an
/// independent second reason documented on `core::rooms::room_preview`.
pub fn latest_event_preview(
    content: &TimelineItemContent,
    is_own: bool,
    sender_name: &str,
    custom_body: Option<&str>,
) -> Option<MessagePreview> {
    let (kind, _msgtype_name, detail) = classify_content(content);
    let msgtype = content.as_message().map(|message| message.msgtype());
    preview_from_classification(
        kind,
        detail.as_deref(),
        msgtype,
        custom_body,
        sender_name,
        is_own,
    )
}

/// Builds the reply-quote DTO from already-extracted parent details. Pure —
/// mirrors [`project_item_parts`]'s split between SDK extraction (in
/// [`reply_to_dto`]) and logic (here, so it's unit-testable without a live
/// timeline item).
fn project_reply_to(
    event_id: &str,
    available: bool,
    sender: Option<&str>,
    sender_display_name: Option<&str>,
    body: Option<&str>,
    label: Option<&str>,
) -> ReplyToDto {
    ReplyToDto {
        event_id: event_id.to_string(),
        available,
        sender: sender.map(str::to_string),
        sender_display_name: sender_display_name.map(str::to_string),
        excerpt: body.map(truncate_reply_excerpt),
        label: label.map(str::to_string),
    }
}

/// Extracts a reply-quote DTO from an event's content, when it has one at
/// all (`content.in_reply_to()` is `None` for an ordinary, non-reply
/// message).
///
/// Handles every [`TimelineDetails`] state the parent can be in — not just
/// `Ready`. The parent is populated eagerly only when it's already present
/// in the locally materialized timeline (`InReplyToDetails::new` scans the
/// in-memory item vector); otherwise it starts `Unavailable` and only
/// resolves via an explicit `Timeline::fetch_details_for_event` call, which
/// this read-only rendering pass never makes. So `Unavailable`, `Pending`,
/// and `Error` are all real, common outcomes here — not edge cases — and are
/// deliberately folded together into `available: false` rather than
/// distinguished on the wire: this pass has nothing more useful to tell the
/// reader for any of the three than "Original message unavailable" (see
/// [`ReplyToDto`]'s doc comment), and adding a fetch call to resolve
/// `Unavailable`/`Pending` is out of scope for a read-only pass.
///
/// A `Ready` parent can *itself* have nothing to quote — a redacted,
/// sticker, poll, or undecryptable parent still has a sender, just no body
/// (`embedded.content.as_message()` is `None`). Before, that case rendered
/// as a bare sender name with no explanation; `label` (via
/// [`reply_parent_label`], only ever computed when `body` is `None`) is
/// what fixes that — see this module's and `ReplyToDto`'s doc comments.
fn reply_to_dto(content: &TimelineItemContent) -> Option<ReplyToDto> {
    let reply = content.in_reply_to()?;
    let event_id = reply.event_id.to_string();
    match reply.event {
        TimelineDetails::Ready(embedded) => {
            let sender = embedded.sender.to_string();
            let sender_display_name = match &embedded.sender_profile {
                TimelineDetails::Ready(profile) => profile.display_name.clone(),
                _ => None,
            };
            let body = embedded.content.as_message().map(|m| m.body().to_string());
            let label = if body.is_none() {
                let (kind, _msgtype, detail) = classify_content(&embedded.content);
                reply_parent_label(kind, detail.as_deref())
            } else {
                None
            };
            Some(project_reply_to(
                &event_id,
                true,
                Some(&sender),
                sender_display_name.as_deref(),
                body.as_deref(),
                label.as_deref(),
            ))
        }
        TimelineDetails::Unavailable | TimelineDetails::Pending | TimelineDetails::Error(_) => {
            Some(project_reply_to(&event_id, false, None, None, None, None))
        }
    }
}

/// Pure computation over already-extracted reaction data: for each key, how
/// many senders used it and whether `own_user_id` is one of them.
///
/// Takes plain `(key, sender ids)` pairs rather than the SDK's
/// `ReactionsByKeyBySender` directly — that type's inner map is
/// crate-private in `matrix-sdk-ui` (same reasoning as `classify_content`'s
/// test-module comment: there is no public way to build one with real
/// entries outside a live, synced timeline) — so this is what's
/// unit-testable (see this module's tests); [`reaction_entries`] is the thin
/// adapter that extracts this shape from the real SDK type.
fn project_reactions(entries: &[(String, Vec<String>)], own_user_id: &str) -> Vec<ReactionDto> {
    entries
        .iter()
        .map(|(key, senders)| ReactionDto {
            display_key: crate::item_view::display_reaction_key(key),
            key: key.clone(),
            count: senders.len() as u32,
            by_me: senders.iter().any(|sender| sender == own_user_id),
            senders: senders.clone(),
        })
        .collect()
}

/// Extracts `(key, sender ids)` pairs from the SDK's aggregated reactions, in
/// the shape [`project_reactions`] takes. `None` (an item with no reactions
/// at all, the common case) projects to an empty `Vec`, same as an empty
/// `ReactionsByKeyBySender` would.
fn reaction_entries(reactions: Option<&ReactionsByKeyBySender>) -> Vec<(String, Vec<String>)> {
    let Some(reactions) = reactions else {
        return Vec::new();
    };
    reactions
        .iter()
        .map(|(key, by_sender)| {
            (
                key.clone(),
                by_sender.keys().map(|id| id.to_string()).collect(),
            )
        })
        .collect()
}

/// The raw user ids of every *other* member whose latest read receipt
/// currently points at `event` — see [`TimelineItemDto::read_by`]'s doc
/// comment for what this is for and why it stops at raw ids.
///
/// `EventTimelineItem::read_receipts()` only has entries at all when the
/// timeline was built with read-receipt tracking enabled
/// (`TimelineReadReceiptTracking`, set on the builder in
/// [`FocusedTimeline::subscribe`]) — otherwise this is unconditionally
/// empty, same as the SDK's own map would be.
fn read_by(event: &EventTimelineItem, own_user: &UserId) -> Vec<String> {
    event
        .read_receipts()
        .keys()
        .filter(|user_id| *user_id != own_user)
        .map(|user_id| user_id.to_string())
        .collect()
}

/// Builds the wire [`TypingUserDto`] list from already-extracted `(user id,
/// display name)` pairs, in the order given.
///
/// Pure and SDK-free, like [`project_reactions`]: [`resolve_typing_users`] is
/// the thin async adapter that extracts this shape from a live `Room`'s
/// member store, so this is what's actually unit-tested (see this module's
/// tests).
fn project_typing_users(entries: &[(String, Option<String>)]) -> Vec<TypingUserDto> {
    entries
        .iter()
        .map(|(user_id, display_name)| {
            // The raw name when there is one, the user id when there is not
            // — then through the same naming rules as everything else.
            let raw = display_name.clone().unwrap_or_else(|| {
                crate::item_view::agent_name_from_id(user_id)
                    .unwrap_or_else(|| crate::display_name::user_label(user_id))
            });
            TypingUserDto {
                user_id: user_id.clone(),
                display_name: display_name.clone(),
                label: crate::display_name::sender_parts(&raw).0,
            }
        })
        .collect()
}

/// Resolves each of `user_ids` to a [`TypingUserDto`], looking up a cached
/// display name from `room`'s local member store.
///
/// `get_member_no_sync`, not `get_member`: same reasoning as
/// `core::rooms::resolve_room_avatar_mxc`'s identical choice for avatars — a
/// typing notification arrives on every keystroke-driven refresh from the
/// sender's own client, so this runs often enough that triggering a
/// `/members` network round trip per call (what `get_member` does when the
/// lazy-loaded member list is incomplete) would be a real, repeated cost for
/// a "who's typing" indicator that's allowed to just fall back to a raw user
/// id when the local store has nothing cached yet.
async fn resolve_typing_users(room: &Room, user_ids: &[OwnedUserId]) -> Vec<TypingUserDto> {
    let mut entries = Vec::with_capacity(user_ids.len());
    for user_id in user_ids {
        let display_name = match room.get_member_no_sync(user_id).await {
            Ok(member) => member.and_then(|m| m.display_name().map(str::to_string)),
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    user_id = %user_id,
                    "failed to look up a typing member's cached profile; falling back to their user id"
                );
                None
            }
        };
        entries.push((user_id.to_string(), display_name));
    }
    project_typing_users(&entries)
}

/// Project an SDK event item into the wire [`TimelineItemDto`].
fn project_event_item(
    item: &TimelineItem,
    event: &EventTimelineItem,
    own_user: &UserId,
) -> TimelineItemDto {
    let id = item.unique_id().0.clone();
    let event_id = event_item_event_id(event);
    let (kind, msgtype, detail) = classify_content(event.content());
    let sender = event.sender().to_string();
    let sender_display_name = match event.sender_profile() {
        TimelineDetails::Ready(profile) => profile.display_name.clone(),
        _ => None,
    };
    let sender_avatar = match event.sender_profile() {
        TimelineDetails::Ready(profile) => profile.avatar_url.as_ref().map(|u| u.to_string()),
        _ => None,
    };
    let message = event.content().as_message();
    // Only ever both `Some` for `kind == "customMessage"`, and mutually
    // exclusive with `message` above (a `MsgLikeKind::Other` event has no
    // `as_message()`) — see `custom_message_payload`'s doc comment for why
    // this reads the raw event JSON instead of the SDK's parsed content.
    let (custom_payload, custom_body) = if kind == "customMessage" {
        custom_message_payload(event.original_json())
    } else {
        (None, None)
    };
    let body = message.map(|m| m.body().to_string()).or(custom_body);
    let formatted_body = message.and_then(|m| formatted_html_body(m.msgtype()));
    let media = message.and_then(|m| media_meta(m.msgtype()));
    let timestamp_ms = timestamp_to_millis(event.timestamp());
    let is_own = event.sender() == own_user;
    let send_state = event.send_state().map(send_state_name);
    let thread_root = event.content().thread_root().map(|id| id.to_string());
    let thread_replies = event
        .content()
        .thread_summary()
        .map(|summary| summary.num_replies)
        .filter(|n| *n > 0);
    let reply_to = reply_to_dto(event.content());
    let edited = message.is_some_and(|m| m.is_edited());
    let reaction_entries = reaction_entries(event.content().reactions());
    let reactions = project_reactions(&reaction_entries, own_user.as_str());
    let read_by = read_by(event, own_user);

    // Who a membership change is about: the `state_key`, not the sender
    // (issue #67). Display name first, the user id when there is none.
    //
    // Only when the subject is someone *other* than the sender. For "joined",
    // "left" and "accepted the invite" they are the same person, and the
    // sender's resolved profile is the better name: the event's own content
    // often carries no `displayname`, and preferring it put
    // `@agent_strategy-sam:id.agentpod.dev accepted the invite` beside
    // `Strategy Sam left the room` in one real room.
    let membership_subject = match event.content() {
        TimelineItemContent::MembershipChange(change) if change.user_id() != event.sender() => {
            Some(
                change
                    .display_name()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| change.user_id().to_string()),
            )
        }
        _ => None,
    };

    let mut dto = project_item_parts(
        &id,
        event_id.as_deref(),
        kind,
        msgtype.as_deref(),
        detail.as_deref(),
        Some(&sender),
        sender_display_name.as_deref(),
        sender_avatar.as_deref(),
        event.is_editable(),
        body.as_deref(),
        formatted_body.as_deref(),
        media,
        custom_payload,
        Some(timestamp_ms),
        is_own,
        send_state,
        reply_to,
        edited,
        reactions,
        read_by,
    );
    dto.membership_subject = membership_subject;
    dto.thread_root = thread_root;
    dto.thread_replies = thread_replies;
    dto
}

/// Whether an event's `m.in_reply_to` is only its thread's fallback: a
/// thread relation marked `is_falling_back: true`. The spec's default for a
/// missing flag is `false`, a quote the sender meant.
fn is_thread_fallback(event: &serde_json::Value) -> bool {
    let relates_to = &event["content"]["m.relates_to"];
    relates_to["rel_type"] == "m.thread" && relates_to["is_falling_back"] == true
}

/// Project an SDK virtual item (date divider, read marker, timeline start)
/// into the wire [`TimelineItemDto`]. These carry no sender/body/ownership,
/// only an id and, for date dividers, a timestamp.
fn project_virtual_item(
    item: &TimelineItem,
    virtual_item: &VirtualTimelineItem,
) -> TimelineItemDto {
    let id = item.unique_id().0.as_str();
    let (kind, timestamp_ms) = match virtual_item {
        VirtualTimelineItem::DateDivider(ts) => ("dateDivider", Some(timestamp_to_millis(*ts))),
        VirtualTimelineItem::ReadMarker => ("readMarker", None),
        VirtualTimelineItem::TimelineStart => ("timelineStart", None),
    };
    project_item_parts(
        id,
        // A divider or a marker is not an event and addresses none.
        None,
        kind,
        None,
        None,
        None,
        None,
        None,
        false,
        None,
        None,
        None,
        None,
        timestamp_ms,
        false,
        None,
        None,
        false,
        Vec::new(),
        Vec::new(),
    )
}

/// Project an SDK [`TimelineItem`] into the wire [`TimelineItemDto`].
///
/// A thin adapter: it only extracts values and delegates to
/// [`project_item_parts`] (via [`project_event_item`]/[`project_virtual_item`]),
/// which carry the actual logic and are what get unit-tested.
///
/// Always returns `Some` today — `TimelineItemKind` is exhaustively
/// `Event`/`Virtual` and both are handled — but stays `Option` in the
/// signature so a future item kind this format can't usefully represent can
/// be dropped without changing callers.
pub fn project_item(item: &TimelineItem, own_user: &UserId) -> Option<TimelineRow> {
    // The single point where an item acquires its render decision. Everything
    // downstream carries the pair, so no host ever asks for one per row.
    Some(match item.kind() {
        TimelineItemKind::Event(event) => {
            let dto = project_event_item(item, event, own_user);
            let mut row = row_from_parts(dto, event.original_json(), own_user);
            // A thread-aware client also quotes the thread's previous message,
            // marked as a fallback for clients that do not know threads. Drawn
            // as a quote it named a message the sender never replied to, so
            // the quote is not drawn; `reply_to` stays, for what reads it
            // (a transcript finding its voice note).
            if row.item.thread_root.is_some()
                && event
                    .original_json()
                    .and_then(|raw| raw.deserialize_as::<serde_json::Value>().ok())
                    .is_some_and(|json| is_thread_fallback(&json))
            {
                row.reply_quote = None;
            }
            row
        }
        TimelineItemKind::Virtual(virtual_item) => {
            TimelineRow::new(project_virtual_item(item, virtual_item))
        }
    })
}

/// Finish a projected item into the row a host draws, reading what the SDK's
/// parsed content dropped back out of the raw event: a turn error card, a
/// voice transcript, a suite decision embedded in the prose, or the text a
/// voice reply speaks (`crate::voice_reply`).
///
/// Shared by the timeline ([`project_item`]) and by a push notification
/// (`crate::notification`), which projects one raw event with no timeline
/// behind it — so a notification says exactly what the row would.
pub(crate) fn row_from_parts(
    mut dto: TimelineItemDto,
    raw: Option<&Raw<AnySyncTimelineEvent>>,
    own_user: &UserId,
) -> TimelineRow {
    if dto.kind != "message" {
        return TimelineRow::new(dto);
    }
    // Onto the item, where `item_view` finds it and `crate::embedded`
    // settles which of two carriers is drawn.
    if let Some((event_type, payload)) = embedded_from_raw(raw) {
        dto.detail = Some(event_type.to_string());
        dto.custom_payload = Some(crate::dto::CustomPayload(payload));
    } else if let Some(payload) = gate_outcome_from_raw(raw) {
        // The prose form of a gate's receipt: the same pair the custom event
        // would have produced, so `crate::gate_outcome` reads one shape. The
        // message itself still draws as the sentence it is — no renderer is
        // registered for the type, so the view falls through to the bubble.
        dto.detail = Some(crate::gate_outcome::GATE_OUTCOME_EVENT_TYPE.to_string());
        dto.custom_payload = Some(crate::dto::CustomPayload(payload));
    } else if let Some((notice_type, payload)) = decision_notice_from_raw(raw) {
        // A reminder or an escalation (`crate::decision_timeout`): drawn as
        // a quiet system line, and read by `crate::notification` to tell
        // the two apart.
        dto.detail = Some(notice_type.to_string());
        dto.custom_payload = Some(crate::dto::CustomPayload(payload));
    } else if let Some(payload) = own_gate_decision_from_raw(raw, &dto, own_user) {
        // The reader's own answer to a gate: `crate::gate_quorum` reads it
        // to stop offering approval of a quorum gate the reader approved.
        // No renderer is registered for the type, so it still draws as the
        // sentence it is.
        dto.detail = Some(crate::gate_v2::GATE_DECISION_V2_SUITE_TYPE.to_string());
        dto.custom_payload = Some(crate::dto::CustomPayload(payload));
    }
    // An agent's answer, spoken: the voice message names the text it speaks,
    // and `crate::voice_reply::reconcile` folds the two into one row once
    // both are in the timeline. Here it only rides along on the row.
    if dto.msgtype.as_deref() == Some("m.audio") {
        let link = voice_reply_from_raw(raw);
        // The hub says the length in whole seconds too; a note whose own
        // metadata lost it still shows one.
        if let (Some(seconds), Some(audio)) = (
            link.as_ref().and_then(|l| l.seconds).filter(|s| *s > 0),
            dto.media.as_mut().and_then(|m| m.audio.as_mut()),
        ) {
            audio.duration_ms.get_or_insert(u64::from(seconds) * 1_000);
        }
        let mut row = TimelineRow::new(dto);
        row.voice_reply = link;
        return row;
    }
    // Read only for a message: the card rides on the hub's
    // `m.room.message`, and `view_for_with_turn_error` ignores it on
    // anything else anyway.
    let turn_error = turn_error_from_raw(raw);
    // The same, for the hub's transcript notice. A message carrying
    // both keys is a failure first: the card is the louder news.
    let transcript = if turn_error.is_none() {
        voice_transcript_from_raw(raw)
    } else {
        None
    };
    match transcript {
        Some(transcript) => {
            TimelineRow::with_voice_transcript(dto, Some(transcript), own_user.as_str())
        }
        None => TimelineRow::with_turn_error(dto, turn_error),
    }
}

/// The suite decision a message's raw event carries under an embedded key
/// (`crate::embedded`), bounded like a separate event's payload.
///
/// [`turn_error_from_raw`]'s twin, with its reasons: the SDK's parsed
/// content keeps only `body` and `msgtype`, `original_json()` is the
/// decrypted event, and a text search spares every other message a parse.
fn embedded_from_raw(
    raw: Option<&Raw<AnySyncTimelineEvent>>,
) -> Option<(&'static str, serde_json::Value)> {
    let raw = raw?;
    if !crate::embedded::may_carry_embedded(raw.json().get()) {
        return None;
    }
    let content: serde_json::Value = raw.get_field("content").ok()??;
    let (event_type, payload) = crate::embedded::embedded_suite_event(&content)?;
    // A gate.v2 carries the exact post it asks about, so its own, larger
    // bound — already applied when it was chosen over the v1 card
    // (`crate::gate_v2::embedded_payload`).
    // A question and a follow-up were measured against the same bound when
    // they were chosen (`crate::question_v2`, `crate::delivery_v2`).
    // A permission.v2 carries the request's preview, measured the same way
    // (`crate::permission_v2`), and an attention.v2 the agent's detail
    // (`crate::attention_v2`).
    let max_bytes = if matches!(
        event_type,
        crate::gate_v2::GATE_V2_EVENT_TYPE
            | crate::question_v2::QUESTION_V2_EVENT_TYPE
            | crate::delivery_v2::DELIVERY_V2_EVENT_TYPE
            | crate::permission_v2::PERMISSION_V2_EVENT_TYPE
            | crate::attention_v2::ATTENTION_V2_EVENT_TYPE
            | crate::gate_checks::CHECKS_WAITING_TYPE
    ) {
        crate::gate_v2::GATE_V2_PAYLOAD_MAX_BYTES
    } else {
        CUSTOM_PAYLOAD_MAX_BYTES
    };
    let payload = bound_custom_payload(payload, max_bytes)?;
    Some((event_type, payload))
}

/// A message's `content`, when the message is the prose form of a gate's
/// receipt (`crate::gate_outcome`), bounded like a custom event's payload.
///
/// [`embedded_from_raw`]'s twin, for the same reasons.
fn gate_outcome_from_raw(raw: Option<&Raw<AnySyncTimelineEvent>>) -> Option<serde_json::Value> {
    let raw = raw?;
    if !crate::gate_outcome::may_carry_outcome(raw.json().get()) {
        return None;
    }
    let content: serde_json::Value = raw.get_field("content").ok()??;
    if !crate::gate_outcome::is_outcome_message(&content) {
        return None;
    }
    bound_custom_payload(content, CUSTOM_PAYLOAD_MAX_BYTES)
}

/// A message's `content`, when it is a gate decision.v2 the reader sent,
/// bounded like a custom event's payload. Only the reader's own: anyone else's
/// answer says nothing about what this reader may do.
fn own_gate_decision_from_raw(
    raw: Option<&Raw<AnySyncTimelineEvent>>,
    dto: &crate::dto::TimelineItemDto,
    own_user: &UserId,
) -> Option<serde_json::Value> {
    let raw = raw?;
    if dto.sender.as_deref() != Some(own_user.as_str())
        || !raw
            .json()
            .get()
            .contains(crate::gate_v2::GATE_DECISION_V2_SUITE_TYPE)
    {
        return None;
    }
    let content: serde_json::Value = raw.get_field("content").ok()??;
    if content
        .get("suite_event_type")
        .and_then(serde_json::Value::as_str)
        != Some(crate::gate_v2::GATE_DECISION_V2_SUITE_TYPE)
    {
        return None;
    }
    bound_custom_payload(content, CUSTOM_PAYLOAD_MAX_BYTES)
}

/// A message's `content` and its notice type, when the message is a
/// decision's reminder or escalation (`crate::decision_timeout`) that the
/// corpus accepts, bounded like a custom event's payload.
///
/// [`embedded_from_raw`]'s twin, for the same reasons.
fn decision_notice_from_raw(
    raw: Option<&Raw<AnySyncTimelineEvent>>,
) -> Option<(&'static str, serde_json::Value)> {
    let raw = raw?;
    if !crate::decision_timeout::may_carry_notice(raw.json().get()) {
        return None;
    }
    let content: serde_json::Value = raw.get_field("content").ok()??;
    let notice_type = crate::decision_timeout::notice_type(&content)?;
    let payload = bound_custom_payload(content, CUSTOM_PAYLOAD_MAX_BYTES)?;
    Some((notice_type, payload))
}

/// Project a raw batch of SDK diffs into the wire ops for one envelope.
///
/// `project_item` is total over `TimelineItemKind` (see its doc comment),
/// so the `expect` below never fires in practice; it exists only because
/// `project_diff`'s closure must return `T`, not `Option<T>`.
fn project_batch(
    batch: Vec<VectorDiff<Arc<TimelineItem>>>,
    own_user: &UserId,
) -> Vec<DiffOp<TimelineRow>> {
    batch
        .into_iter()
        .map(|diff| {
            project_diff(diff, |item| {
                project_item(&item, own_user).expect("project_item is total over TimelineItemKind")
            })
        })
        .collect()
}

/// Project the initial `Vector` `Timeline::subscribe` returns into the
/// values for a single seeding `Reset` op.
fn project_initial(items: &Vector<Arc<TimelineItem>>, own_user: &UserId) -> Vec<TimelineRow> {
    items
        .iter()
        .filter_map(|item| project_item(item, own_user))
        .collect()
}

/// Whether a timeline's rows disagree with the events they were built from.
///
/// Only **remote** events count. A local echo has no event id until it is
/// sent, and a sent one keeps its send state until the server's copy replaces
/// it, so both are skipped rather than mistaken for an event the cache has not
/// seen yet.
///
/// `cache_ids`, when given, is the room event cache's own event ids: a row
/// naming an event the cache does not hold was not built from the cache. The
/// reverse is deliberately not checked. The timeline's filter, its folding of
/// edits and reactions into their targets and its hiding of redactions all
/// leave cached events without a row, and telling those apart from a lost one
/// would mean reimplementing the SDK's timeline here.
fn timeline_drift<'a>(
    rows: impl IntoIterator<Item = &'a TimelineRow>,
    cache_ids: Option<&HashSet<String>>,
) -> TimelineDrift {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut drift = TimelineDrift::default();
    for row in rows {
        if row.item.send_state.is_some() {
            continue;
        }
        let Some(event_id) = row.item.event_id.as_deref() else {
            continue;
        };
        if !seen.insert(event_id) {
            if !drift.duplicated.iter().any(|seen| seen == event_id) {
                drift.duplicated.push(event_id.to_owned());
            }
        } else if cache_ids.is_some_and(|ids| !ids.contains(event_id)) {
            drift.unknown.push(event_id.to_owned());
        }
    }
    drift
}

/// Builds the SDK timeline for `room` with this app's settings.
pub(crate) async fn build_sdk_timeline(room: &Room) -> CoreResult<Timeline> {
    room.timeline_builder()
        .event_filter(timeline_event_filter)
        // `TimelineItemDto::read_by` (see its doc comment) has nothing
        // to project without this: `EventTimelineItem::read_receipts()`
        // is unconditionally empty unless the timeline was built with
        // tracking enabled (`TimelineReadReceiptTracking`, default
        // `Disabled` — verified against `matrix-sdk-ui-0.18.0/src/
        // timeline/controller/mod.rs`'s `TimelineSettings::default`).
        // `MessageLikeEvents`, not `AllEvents`: every item this app's
        // `read_by` is meant to annotate (a message-shaped bubble) is a
        // message-like event; state/membership items never render a
        // "seen by" marker (`Timeline.svelte`'s `seenMarker` gates on
        // `isOwn` items rendered as a bubble), so tracking receipts
        // against state events too would only cost bookkeeping with no
        // consumer.
        .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
        .build()
        .await
        .map_err(|e| CoreError::Protocol(e.to_string()))
}

/// The event ids the room's event cache holds right now, or `None` when the
/// cache cannot be read — the check then falls back to duplicates alone.
async fn event_cache_ids(room: &Room) -> Option<HashSet<String>> {
    let (cache, _drop_handles) = room.event_cache().await.ok()?;
    let events = cache.events().await.ok()?;
    Some(
        events
            .iter()
            .filter_map(|event| event.event_id().map(|id| id.to_string()))
            .collect(),
    )
}

/// Folds whatever the freshly built timeline emits into `rows` until it has
/// been quiet for [`BUILD_SETTLE_IDLE`], or [`BUILD_SETTLE_MAX`] has passed.
async fn settle(stream: &mut TimelineDiffStream, rows: &mut Vec<TimelineRow>, own_user: &UserId) {
    let deadline = tokio::time::Instant::now() + BUILD_SETTLE_MAX;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(BUILD_SETTLE_IDLE.min(remaining), stream.next()).await {
            Ok(Some(batch)) => apply_ops(rows, &project_batch(batch, own_user)),
            // Quiet, or the stream ended: either way there is nothing more to
            // wait for.
            Ok(None) | Err(_) => break,
        }
    }
}

/// Builds and subscribes the SDK timeline for `room`, and rebuilds it when it
/// comes out corrupt — see this module's "A timeline built while a sync
/// lands". Bounded by [`MAX_TIMELINE_BUILDS`]; the last build is returned
/// whatever it holds, because a timeline with a duplicate row is still better
/// than no room at all.
async fn build_verified_timeline(
    room: &Room,
    own_user: &UserId,
    subject: &str,
) -> CoreResult<VerifiedTimeline> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let timeline = Arc::new(build_sdk_timeline(room).await?);
        let (initial, stream) = timeline.subscribe().await;
        let mut stream: TimelineDiffStream = Box::pin(stream);
        let mut rows = project_initial(&initial, own_user);
        settle(&mut stream, &mut rows, own_user).await;

        let cache_ids = event_cache_ids(room).await;
        let drift = timeline_drift(&rows, cache_ids.as_ref());
        if drift.is_clean() {
            return Ok(VerifiedTimeline {
                timeline,
                rows,
                stream,
            });
        }
        if attempt >= MAX_TIMELINE_BUILDS {
            tracing::warn!(
                subject = %subject,
                attempt,
                duplicated = ?drift.duplicated,
                unknown = ?drift.unknown,
                "the SDK timeline still disagrees with its event cache after every rebuild; showing it anyway"
            );
            return Ok(VerifiedTimeline {
                timeline,
                rows,
                stream,
            });
        }
        tracing::debug!(
            subject = %subject,
            attempt,
            duplicated = ?drift.duplicated,
            unknown = ?drift.unknown,
            "the SDK built this timeline while a sync was landing and it disagrees with its event cache; rebuilding it"
        );
    }
}

/// The SDK timeline currently installed in `slot`.
fn current_timeline(slot: &TimelineSlot) -> CoreResult<Arc<Timeline>> {
    slot.lock()
        .map(|timeline| Arc::clone(&timeline))
        .map_err(|_| CoreError::Protocol("focused timeline slot lock poisoned".into()))
}

/// Owns the background task streaming one room's timeline to the webview,
/// plus the `Timeline` itself so [`FocusedTimeline::paginate_back`] and
/// [`FocusedTimeline::send_text`] can drive it.
///
/// Mirrors `core::rooms::RoomListHandle`'s shape: dropping a
/// `TimelineHandle`, or calling `stop_and_join` on it, aborts the streaming
/// task. [`FocusedTimeline`] is the sole owner, replacing and stopping any
/// previous handle before storing a new one.
pub struct TimelineHandle {
    /// The room this subscription is for — the `subject` every envelope it
    /// emits is stamped with, and the one [`TimelineHandle::snapshot`]
    /// returns so the webview can tell whose messages it is being handed.
    room_id: String,
    /// The SDK timeline sends, reactions and pagination go through. A slot
    /// rather than a plain `Arc<Timeline>` because the streaming task may
    /// replace it: see this module's "A timeline built while a sync lands".
    timeline: TimelineSlot,
    state: Arc<Mutex<TimelineState>>,
    task: JoinHandle<()>,
    /// Streams the room's typing state to the webview for as long as this
    /// handle lives — see [`FocusedTimeline::subscribe`]'s typing-setup step.
    /// Owns the `EventHandlerDropGuard` `Room::subscribe_to_typing_notifications`
    /// returns (moved into the task's own future, not stored as a separate
    /// field): aborting this task drops that future, and with it the guard,
    /// which deregisters the client-side event handler the same instant the
    /// task itself stops — so there is exactly one thing to tear down here,
    /// not two that could fall out of sync.
    typing_task: JoinHandle<()>,
}

impl TimelineHandle {
    /// Stops the background streaming task and waits for it to actually
    /// finish, for the same reason as `core::rooms::RoomListHandle`'s
    /// identical method: the task transitively holds the `Client` and so
    /// keeps the store's SQLite files open, and `Session::logout` deletes
    /// those files.
    async fn stop_and_join(&mut self) {
        self.task.abort();
        let _ = std::pin::Pin::new(&mut self.task).await;
        // Same reasoning, same wait-not-merely-abort discipline, for the
        // typing task — it transitively holds the same `Room` -> `Client`
        // through the `EventHandlerDropGuard`/`Room` it captured.
        self.typing_task.abort();
        let _ = std::pin::Pin::new(&mut self.typing_task).await;
    }

    /// A snapshot of the timeline as of the last diff this handle's task has
    /// applied, plus the sequence number of that diff and the room it
    /// belongs to — read directly out of the same state the streaming task
    /// maintains, not from a second subscription. See
    /// `core::rooms::RoomListHandle::snapshot`'s doc comment for why that
    /// distinction matters, and [`TimelineSnapshot`] for why the room id
    /// travels with it.
    fn snapshot(&self) -> CoreResult<TimelineSnapshot> {
        self.state
            .lock()
            .map(|guard| (self.room_id.clone(), guard.0, guard.1.clone()))
            .map_err(|_| CoreError::Protocol("timeline state lock poisoned".into()))
    }
}

impl Drop for TimelineHandle {
    fn drop(&mut self) {
        // Belt and suspenders, same reasoning as `RoomListHandle`'s `Drop`:
        // a `TimelineHandle` no one stopped explicitly must not leave its
        // task running forever.
        self.task.abort();
        self.typing_task.abort();
    }
}

/// Builds the content for a sent message, parsing markdown into an HTML
/// `formatted_body`.
///
/// Received HTML has always rendered here — code blocks, links, lists, the
/// substance of talking to an agent about work — while everything sent went
/// out as flat text. The asymmetry was the whole bug: the SDK's `markdown`
/// feature has been compiled in since the first commit and unused on this
/// path.
///
/// `text_markdown` leaves the plain `body` as exactly what was typed and adds
/// `formatted_body` **only when the parse produces something different**, so a
/// message with no markdown in it is byte-for-byte what it was before, and a
/// client that renders no HTML still shows the source text. That is the same
/// contract Element sends under, including its consequence: `2 * 3 * 4` picks
/// up emphasis, because there is no way to tell that apart from intent.
pub fn markdown_message(body: &str) -> RoomMessageEventContent {
    RoomMessageEventContent::text_markdown(body)
}

/// The same, with `m.mentions` attached when the message addresses somebody.
///
/// A mention is not decoration: `m.mentions` is what a client keys a highlight
/// off, and it is how an agent running its own Matrix client decides a message
/// in a room full of agents was meant for it. Without it, "@analyst-echo can
/// you retry" is a sentence that happens to contain a name.
///
/// An id that will not parse is dropped rather than failing the send. The
/// webview built this list from the room's own member list, so a bad one means
/// a bug here — and losing a highlight is a smaller harm than losing the
/// message.
pub fn mentioning_message(body: &str, mentions: &[String]) -> RoomMessageEventContent {
    let content = markdown_message(body);
    if mentions.is_empty() {
        return content;
    }

    let user_ids: Vec<OwnedUserId> = mentions
        .iter()
        .filter_map(|id| UserId::parse(id).ok())
        .collect();

    if user_ids.is_empty() {
        return content;
    }

    content.add_mentions(Mentions::with_user_ids(user_ids))
}

/// Tauri managed state holding the currently focused room's timeline
/// subscription, if any. Exactly one at a time — see this module's doc
/// comment.
#[derive(Default)]
pub struct FocusedTimeline(
    Mutex<Option<TimelineHandle>>,
    crate::sent_rooms::SentRooms,
    Arc<crate::hidden_events::HiddenEvents>,
);

impl FocusedTimeline {
    /// Subscribes to `room_id`'s timeline, replacing (and stopping) any
    /// timeline already focused.
    ///
    /// The previous subscription is dropped *before* the new one is built —
    /// not swapped afterwards like `Session::start_room_list` does for the
    /// room list — because only one timeline is ever meant to exist:
    /// dropping first means a slow `room.timeline()`/`subscribe()` call
    /// against the new room can never overlap with the old room's task still
    /// emitting onto the same event.
    pub async fn subscribe(
        &self,
        client: &Client,
        room_id: &str,
        sink: Arc<dyn EventSink>,
    ) -> CoreResult<()> {
        // Waits for the previous room's task to be gone, not merely
        // cancelled, before the (slow) build below starts — so it cannot
        // still be emitting onto `TIMELINE_DIFF_EVENT` while the webview is
        // already tracking the new room.
        self.clear_and_join().await;

        let parsed_room_id =
            RoomId::parse(room_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let room = client
            .get_room(&parsed_room_id)
            .ok_or_else(|| CoreError::Protocol("unknown room".into()))?;

        // Required to compute `TimelineItemDto::is_own` — a client with no
        // user id can't meaningfully own a subscription in the first place.
        // Resolved *before* the typing task is spawned below: an early
        // return past this point via `?` must not leave a just-spawned task
        // behind with nothing left to stop it — the exact "leaked task
        // holding a `Client`" hazard this module's teardown discipline
        // exists to close everywhere else.
        let own_user = client.user_id().ok_or(CoreError::NotReady)?.to_owned();

        // Built, subscribed, settled and checked for the SDK's build race in
        // one step — see [`build_verified_timeline`] and this module's "A
        // timeline built while a sync lands" doc comment. What comes back is
        // the first frame hosts see, and it is the one the check passed.
        let VerifiedTimeline {
            timeline,
            rows: initial_rows,
            stream,
        } = build_verified_timeline(&room, &own_user, room_id).await?;
        let timeline_slot: TimelineSlot = Arc::new(Mutex::new(Arc::clone(&timeline)));

        // Typing state streams independently of the timeline diff channel —
        // see [`TYPING_EVENT`]'s doc comment for why it needs none of the
        // seq/gap machinery the diff channel does. `subscribe_to_typing_notifications`
        // is synchronous (unlike everything else built here) and hands back
        // both a receiver and the `EventHandlerDropGuard` that keeps the
        // underlying client event handler registered — moved into the task
        // below, not stored on `TimelineHandle` separately, so aborting the
        // task is the one thing that tears both down (see
        // [`TimelineHandle::typing_task`]'s doc comment).
        let (typing_guard, mut typing_rx) = room.subscribe_to_typing_notifications();
        let typing_room = room.clone();
        let typing_subject = room_id.to_string();
        let typing_sink = Arc::clone(&sink);
        let typing_task = tokio::spawn(async move {
            // Keeps the client event handler registered for exactly as long
            // as this task runs; dropped (deregistering it) the instant the
            // task ends, whether by `abort()` or by the loop below breaking
            // on its own.
            let _guard = typing_guard;
            loop {
                match typing_rx.recv().await {
                    Ok(user_ids) => {
                        let users = resolve_typing_users(&typing_room, &user_ids).await;
                        emit_typing(&typing_sink, &typing_subject, users);
                    }
                    // A slow consumer missed some updates — the next `Ok`
                    // still carries the *current*, complete typing list (see
                    // `TYPING_EVENT`'s doc comment: this channel is a
                    // replace, not an increment), so there is nothing to
                    // recover here beyond reading on.
                    Err(RecvError::Lagged(_)) => continue,
                    // The sender side is gone. Nothing left to stream.
                    Err(RecvError::Closed) => break,
                }
            }
        });

        // Starts at `(0, [])`: "before any diff has been folded in, the
        // timeline is empty" — consistent with `SeqCounter` starting at 1,
        // since the first envelope (seq 1, the seeding `Reset` below) is
        // exactly what turns this into the true state.
        let state: Arc<Mutex<TimelineState>> = Arc::new(Mutex::new((0, Vec::new())));
        let task_state = Arc::clone(&state);
        let hidden = Arc::clone(&self.2);

        let subject = room_id.to_string();
        let mut paginator = Arc::clone(&timeline);
        let task_slot = Arc::clone(&timeline_slot);
        let task_room = room.clone();
        let task = tokio::spawn(async move {
            let mut seq = SeqCounter::default();
            // How much recovery this subscription has left, for each of the
            // two things it can recover from (see this module's "Recovering
            // from an emptied timeline" doc comment, `should_reseed`, and
            // `should_backfill`). Both budgets count *consecutive* failures
            // and refill on any ordinary emit — see `RecoveryBudget`, and the
            // live sequence in its doc comment for what a lifetime budget cost
            // a reader. Lives here, not in `TimelineState`, for the same
            // reason `seq` does: only this task ever needs it.
            let mut budget = RecoveryBudget::default();
            // Rebuilds of the SDK timeline this subscription may still make
            // after the one at build time — see [`MAX_LIVE_REBUILDS`]. Never
            // refilled: unlike the two recoveries above, a rebuild that did
            // not help would otherwise be retried on every batch.
            let mut rebuilds_left = MAX_LIVE_REBUILDS;

            // The initial `Vector` `subscribe()` returns becomes the
            // stream's first envelope as a single `Reset`, so the webview
            // always starts from a known state instead of an empty list it
            // has to guess is complete.
            let ops = vec![DiffOp::Reset {
                values: initial_rows,
            }];
            emit_ops(&sink, &task_state, &hidden, &mut seq, &subject, ops);

            // Seed the room with real history.
            //
            // Sliding sync keeps only `DEFAULT_LIST_TIMELINE_LIMIT` events
            // per room — which is **1** in matrix-sdk-ui 0.18 — so without
            // this a freshly opened room renders a single message. It also
            // cannot recover on its own: one item leaves nothing to scroll,
            // so the UI's scroll-triggered back-pagination never fires.
            //
            // Awaited inside this task rather than spawned separately, so
            // switching rooms aborts it along with everything else and no
            // detached task is left holding an `Arc<Timeline>` (and through
            // it a `Client`) past teardown. The events it loads arrive as
            // ordinary diffs on the stream below.
            //
            // Joined with `fetch_members`, which is what gives a sender a
            // name. Sliding sync loads members lazily, so an agent with no
            // member event in the store had every message headed by its raw
            // id — `@agent_strategy-sam:id.agentpod.dev` — while the typing
            // line under the same messages, which resolves members itself,
            // said "Agent Strategy Sam". The SDK's own doc for
            // `fetch_members`: without the full member list, "sender profiles
            // are currently likely not going to be available". Resolved
            // profiles arrive as ordinary `Set` diffs; a failure leaves them
            // as the id they already were.
            let (page, ()) = tokio::join!(
                paginator.paginate_backwards(INITIAL_PAGE_SIZE),
                paginator.fetch_members(),
            );
            if let Err(err) = page {
                tracing::warn!(
                    error = %err,
                    subject = %subject,
                    "initial back-pagination failed; the room will show only cached events"
                );
            }

            let mut current_stream: TimelineDiffStream = stream;
            loop {
                // A change to the hidden set wakes this task between batches,
                // so the one writer of `seq` and the state also re-settles.
                let batch = tokio::select! {
                    next = current_stream.next() => match next {
                        Some(batch) => batch,
                        None => break,
                    },
                    () = hidden.changed() => {
                        emit_ops(&sink, &task_state, &hidden, &mut seq, &subject, Vec::new());
                        continue;
                    }
                };
                let ops = project_batch(batch, &own_user);

                // Read-only: just the current length, never a clone of the
                // list itself — `decide_batch` only needs to know whether
                // this batch is *about to* empty the list, and
                // `core::dto::ops_len_after` answers that from a length
                // alone. Nothing here mutates `task_state` yet — see this
                // module's "Coalescing the recovery into one visible
                // transition" doc comment for why that has to wait until
                // the decision below is made.
                let before = {
                    let guard = task_state
                        .lock()
                        .expect("timeline state lock poisoned by an earlier panic");
                    guard.1.len()
                };

                match decide_batch(
                    before,
                    ops,
                    budget.reseed_attempts,
                    budget.backfill_attempts,
                ) {
                    BatchDecision::Emit(ops) => {
                        // A batch got through, so neither recovery is stuck.
                        // Both bounds are "three in a row that achieved
                        // nothing", never "three per subscription" — see
                        // `RecoveryBudget`.
                        budget.on_progress();
                        emit_ops(&sink, &task_state, &hidden, &mut seq, &subject, ops);
                    }
                    BatchDecision::ReseedInstead(reason) => {
                        let attempt = budget.on_recovery(reason);
                        match reason {
                            ReseedReason::Emptied => {
                                tracing::warn!(
                                    subject = %subject,
                                    attempt,
                                    max_attempts = MAX_RESEED_ATTEMPTS,
                                    "timeline emptied out from under its subscription; re-seeding and coalescing into a single reset"
                                );
                            }
                            ReseedReason::Shrank => {
                                tracing::info!(
                                    subject = %subject,
                                    attempt,
                                    max_attempts = MAX_RESEED_ATTEMPTS,
                                    "a limited sync unloaded part of this timeline; paginating it back before the gap can be seen"
                                );
                            }
                        }

                        // Same call, same reasoning as the initial seed
                        // above: awaited inline in this task (not spawned),
                        // so a room switch's `task.abort()` cancels it
                        // exactly like every other await point here.
                        if let Err(err) = paginator.paginate_backwards(INITIAL_PAGE_SIZE).await {
                            tracing::warn!(
                                error = %err,
                                subject = %subject,
                                "re-seeding back-pagination failed; converging on the timeline's live state anyway"
                            );
                        }

                        // Re-subscribing — not continuing to read
                        // `current_stream` — is what makes this resilient to
                        // the failure above and gives an authoritative
                        // snapshot to coalesce into one `Reset`, whatever
                        // that snapshot turns out to hold. See this module's
                        // doc comment for why the old stream's own queued
                        // diffs are safe to discard once this has run.
                        let (fresh_items, fresh_stream) = paginator.subscribe().await;
                        let mut fresh_stream: TimelineDiffStream = Box::pin(fresh_stream);
                        let mut fresh = project_initial(&fresh_items, &own_user);

                        // An empty snapshot here is almost never an empty
                        // room. The clear that brought us here arrives in its
                        // own batch, *before* the events that replace it, so
                        // re-subscribing a moment later finds a timeline that
                        // has not refilled yet — and resetting the webview to
                        // that is precisely the blank-then-refill this path
                        // exists to prevent. Live logs caught it doing exactly
                        // that: `reset items=0` followed by a 31-op rebuild,
                        // ending five messages shorter than before.
                        //
                        // So wait, briefly, for the rebuild. A genuinely empty
                        // room costs one `RESEED_SETTLE` and still ends empty,
                        // which is the right answer for it.
                        if fresh.is_empty() {
                            while let Ok(Some(batch)) =
                                tokio::time::timeout(RESEED_SETTLE, fresh_stream.next()).await
                            {
                                apply_ops(&mut fresh, &project_batch(batch, &own_user));
                                if !fresh.is_empty() {
                                    break;
                                }
                            }
                        }

                        // Give the reader back the depth they had.
                        //
                        // The single `paginate_backwards` above restores one
                        // page, and for a long time that was all this did —
                        // so a reader who had scrolled back through hundreds
                        // of events watched the room collapse to its newest
                        // thirty and had to scroll it all back, every time a
                        // limited sync unloaded the chunks. Nothing they did
                        // caused it and nothing they could do prevented it.
                        //
                        // `before` is how deep the list was when it emptied,
                        // so that is what we aim at. See
                        // [`restore_more_history`] for the three ways this
                        // stops; all of them are bounded, because the reset
                        // below is coalesced and nothing reaches the webview
                        // until this loop is done.
                        let mut pages_spent = 0_u32;
                        let mut reached_start = false;
                        while restore_more_history(before, fresh.len(), pages_spent, reached_start)
                        {
                            match paginator.paginate_backwards(INITIAL_PAGE_SIZE).await {
                                Ok(hit_start) => reached_start = hit_start,
                                Err(err) => {
                                    // Same posture as the re-seed's own
                                    // pagination failure above: converge on
                                    // whatever we do have rather than leave
                                    // the reader with nothing.
                                    tracing::warn!(
                                        error = %err,
                                        subject = %subject,
                                        pages_spent,
                                        "restoring scrollback failed; showing the depth reached so far"
                                    );
                                    break;
                                }
                            }
                            pages_spent += 1;

                            // The pagination's events arrive as diffs on the
                            // stream we just subscribed, not as a return
                            // value, so they have to be folded in here to be
                            // part of the coalesced reset.
                            while let Ok(Some(batch)) =
                                tokio::time::timeout(RESEED_SETTLE, fresh_stream.next()).await
                            {
                                apply_ops(&mut fresh, &project_batch(batch, &own_user));
                                if fresh.len() >= before {
                                    break;
                                }
                            }
                        }

                        if pages_spent > 0 {
                            tracing::debug!(
                                subject = %subject,
                                before,
                                restored = fresh.len(),
                                pages_spent,
                                reached_start,
                                "restored scrollback before showing the re-seed"
                            );
                        }

                        emit_ops(
                            &sink,
                            &task_state,
                            &hidden,
                            &mut seq,
                            &subject,
                            coalesced_reset(fresh),
                        );

                        current_stream = fresh_stream;
                    }
                }

                // The backstop for the build-time check: a corrupt SDK
                // timeline the settle window missed still shows itself as a
                // remote event id held twice, and every positional op after
                // that is aimed at the wrong row. Only rebuilding stops it —
                // see this module's "A timeline built while a sync lands".
                let duplicated = {
                    let guard = task_state
                        .lock()
                        .expect("timeline state lock poisoned by an earlier panic");
                    timeline_drift(&guard.1, None).duplicated
                };
                if duplicated.is_empty() || rebuilds_left == 0 {
                    continue;
                }
                rebuilds_left -= 1;
                tracing::debug!(
                    subject = %subject,
                    duplicated = ?duplicated,
                    rebuilds_left,
                    "the SDK timeline holds a remote event twice; rebuilding it and coalescing into a single reset"
                );
                match build_verified_timeline(&task_room, &own_user, &subject).await {
                    Ok(fresh) => {
                        if let Ok(mut slot) = task_slot.lock() {
                            *slot = Arc::clone(&fresh.timeline);
                        }
                        paginator = fresh.timeline;
                        emit_ops(
                            &sink,
                            &task_state,
                            &hidden,
                            &mut seq,
                            &subject,
                            coalesced_reset(fresh.rows),
                        );
                        current_stream = fresh.stream;
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            subject = %subject,
                            "rebuilding a corrupt timeline failed; keeping the one we have"
                        );
                    }
                }
            }
        });

        *self
            .0
            .lock()
            .map_err(|_| CoreError::Protocol("focused timeline lock poisoned".into()))? =
            Some(TimelineHandle {
                room_id: room_id.to_string(),
                timeline: timeline_slot,
                state,
                task,
                typing_task,
            });
        Ok(())
    }

    /// Paginates `room_id`'s timeline backwards by up to `count` events.
    /// Returns `true` when the start of the timeline was reached.
    ///
    /// Checked against the focused room the same way, and for the same
    /// race, as [`Self::send_text`] — see [`Self::active_timeline_for`]'s
    /// doc comment. A stale pagination landing on the *new* room (the only
    /// place it could land; there is no way to reach the old room's `Timeline`
    /// at all once it's unfocused) would be silently wasted work at best —
    /// an unwanted extra page loaded into a room the reader didn't ask to
    /// paginate — and at worst counts against the new room's own
    /// [`MAX_RESEED_ATTEMPTS`] budget or perturbs its `reachedStart`
    /// bookkeeping for a scroll position the reader isn't even looking at.
    /// Neither is dangerous the way a misdirected send is, but both are
    /// pointless once the caller can name the room it means, so this takes
    /// the same guard as the other three commands rather than being the one
    /// exception.
    ///
    /// Fails with [`CoreError::NotReady`] when no room is focused, or
    /// [`CoreError::RoomChanged`] when `room_id` isn't the one that is.
    pub async fn paginate_back(&self, room_id: &str, count: u16) -> CoreResult<bool> {
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .paginate_backwards(count)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Sends a plain-text message to `room_id`.
    ///
    /// Checks `room_id` against whichever room is actually focused, under
    /// the same lock acquisition that reads out the `Timeline` to send
    /// through — see [`Self::active_timeline_for`]'s doc comment for why
    /// that atomicity is what closes the race this exists to close, rather
    /// than merely narrowing it. This is the one command among the four
    /// that guard this way where skipping the check would be a real
    /// wrong-recipient hazard, not a safety net firing by accident: unlike
    /// [`Self::send_reply`]/[`Self::toggle_reaction`], nothing about sending
    /// a plain message can fail just because it executed against a
    /// different room than the caller intended — the send would simply
    /// succeed, into the wrong room.
    ///
    /// Does not emit anything itself: `Timeline::send` adds the local echo
    /// to the timeline, which arrives at the webview through the same diff
    /// stream `subscribe` set up — emitting it again here would show the
    /// message twice.
    ///
    /// Fails with [`CoreError::NotReady`] when no room is focused, or
    /// [`CoreError::RoomChanged`] when `room_id` isn't the one that is — in
    /// either case, nothing is sent.
    pub async fn send_text(
        &self,
        room_id: &str,
        body: &str,
        mentions: &[String],
    ) -> CoreResult<()> {
        let timeline = self.active_timeline_for(room_id)?;
        let content = AnyMessageLikeEventContent::RoomMessage(mentioning_message(body, mentions));
        timeline
            .send(content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        self.note_sent(room_id);
        Ok(())
    }

    /// Sends a plain-text reply to `in_reply_to` in `room_id`.
    ///
    /// Checked against the focused room the same way, and for the same
    /// race, as [`Self::send_text`] — see [`Self::active_timeline_for`]'s
    /// doc comment. Before this check existed, a reply issued during a room
    /// switch that resolved on the Rust side still (almost always) failed
    /// safely by accident: `in_reply_to` is a Matrix event id scoped to the
    /// room it was composed against, and `Timeline::send_reply` resolves it
    /// by fetching the parent event *from whichever room this `Timeline`
    /// now belongs to* — a different room's event id essentially never
    /// resolves there, so the send failed with [`CoreError::Protocol`]
    /// instead of landing. This check does not change that outcome; it
    /// changes *why* it fails, from an opaque fetch error to a typed,
    /// intentional [`CoreError::RoomChanged`] the webview can actually
    /// explain to the reader — and it closes the accidental net's one gap:
    /// a parent event id that happens to collide (vanishingly unlikely, but
    /// not the kind of thing to leave to chance) could otherwise still
    /// resolve in the wrong room and send there.
    ///
    /// Does not emit anything itself, same reasoning as [`Self::send_text`]:
    /// `Timeline::send_reply` adds the local echo to the timeline, which
    /// arrives at the webview through the same diff stream `subscribe` set
    /// up — emitting it again here would show the message twice.
    ///
    /// `in_reply_to` must parse as a real Matrix event id, not a local
    /// echo's transaction id — `Timeline::send_reply` resolves it by
    /// fetching the parent event by id (`Room::make_reply_event`, via
    /// `EventSource::get_event`), falling back to a
    /// `GET /rooms/{roomId}/event/{eventId}` request when it isn't cached
    /// locally. That means a parent that has scrolled out of, or been
    /// redacted out of, the locally materialized timeline (see this
    /// module's "Recovering from an emptied timeline" doc comment for one
    /// way that can happen) can still be replied to as long as the event id
    /// itself still resolves somewhere — sending does not depend on the
    /// parent still being present in this timeline's own item list. If it
    /// doesn't resolve at all (a garbage id, or the fetch itself fails),
    /// this returns [`CoreError::Protocol`] the same way any other send
    /// failure does; the webview only ever offers the Reply affordance for
    /// an item whose `sendState` shows it has already been echoed back by
    /// the server (see `Timeline.svelte`'s `canReplyOrReact`), which is what
    /// guarantees `in_reply_to` parses as a valid [`EventId`] in the first
    /// place.
    ///
    /// Fails with [`CoreError::NotReady`] when no room is focused, or
    /// [`CoreError::RoomChanged`] when `room_id` isn't the one that is — in
    /// either case, nothing is sent.
    pub async fn send_reply(&self, room_id: &str, body: &str, in_reply_to: &str) -> CoreResult<()> {
        let event_id =
            EventId::parse(in_reply_to).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let timeline = self.active_timeline_for(room_id)?;
        let content = RoomMessageEventContentWithoutRelation::text_markdown(body);
        // A reply to a message inside a thread is a reply within that
        // thread. `Timeline::send_reply` forwards the thread but marks the
        // quote a fallback (`is_falling_back: true`), the form a client that
        // does not know threads sends, and thread-aware clients — this one
        // included — then draw no quote. So that case is built here.
        // Decided from the event itself: one that has scrolled out of the
        // loaded timeline, or a timeline rebuilt since, is looked up in the
        // event cache or on the homeserver (`make_reply_event` would fetch it
        // the same way).
        let in_thread = match timeline.item_by_event_id(&event_id).await {
            Some(item) => item.content().thread_root().is_some(),
            None => timeline
                .room()
                .load_or_fetch_event(&event_id, None)
                .await
                .ok()
                .and_then(|event| event.raw().deserialize_as::<serde_json::Value>().ok())
                .is_some_and(|json| json["content"]["m.relates_to"]["rel_type"] == "m.thread"),
        };
        if in_thread {
            let reply = Reply {
                event_id,
                enforce_thread: EnforceThread::Threaded(ReplyWithinThread::Yes),
                add_mentions: AddMentions::Yes,
            };
            let content = timeline
                .room()
                .make_reply_event(content, reply)
                .await
                .map_err(|e| CoreError::Protocol(e.to_string()))?;
            timeline
                .send(content.into())
                .await
                .map_err(|e| CoreError::Protocol(e.to_string()))?;
        } else {
            timeline
                .send_reply(content, event_id)
                .await
                .map_err(|e| CoreError::Protocol(e.to_string()))?;
        }
        self.note_sent(room_id);
        Ok(())
    }

    /// Answers a superpipeline approval gate.
    ///
    /// Sent as an ordinary `m.room.message` carrying its structured fields
    /// alongside, rather than as a custom event type — the reverse of the
    /// gate itself, and deliberately so. A gate needs a renderer, because it
    /// is a question with buttons; a decision needs none, because it is a
    /// sentence. Sending it as a message means it reads correctly in every
    /// client including this one, with no renderer, no registry entry, and
    /// no risk of a reader seeing their own answer twice — once as prose and
    /// once as a card.
    ///
    /// `m.relates_to` is an `m.reference`, never `m.in_reply_to`: a reply
    /// relation is a rendering hint any client sets when quoting, so treating
    /// it as a decision binding would let an ordinary quoted reply resolve a
    /// gate. The Application Service refuses a decision whose `gate_id` and
    /// reference disagree — both are carried precisely so they can be
    /// cross-checked.
    ///
    /// The sentence left in the room is derived from `option_id` and the
    /// gate's `prompt` — see [`gate_decision_body`]. The caller passes the
    /// prompt, never the finished line, so no platform can word the durable
    /// record differently from another.
    ///
    /// `option_id` is validated here rather than only at the far end. The
    /// bridge would refuse an unknown id anyway, but silently: the reader
    /// would see their tap land as a message and the gate stay open, with
    /// nothing to explain why.
    pub async fn send_gate_decision(
        &self,
        room_id: &str,
        gate_id: &str,
        option_id: &str,
        comment: Option<&str>,
        in_reply_to: &str,
        prompt: &str,
    ) -> CoreResult<()> {
        // Built — and so validated — before the focus check: a bad option id
        // is the caller's bug and should say so, not surface as "no room is
        // focused". The same builder serves `Session::send_gate_decision_to`,
        // which is what keeps the two paths' bytes identical.
        let content = gate_decision_request(gate_id, option_id, comment, in_reply_to, prompt)?;
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .room()
            .send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Answers a gate.v2 (`crate::gate_v2`) from its card, in the open room.
    ///
    /// `gate` is the [`crate::gate_v2::GateV2Decision`] the card was drawn
    /// from, handed back by the host: the answer is checked against what the
    /// reader was shown — the option was offered, an approval was not
    /// withheld, a comment is present where one is needed — and carries the
    /// subject binding copied from it. On a variant gate `chosen_variant` is
    /// the version the reader picked: an approval must name one it may
    /// approve and carries that version's binding; on any other gate it must
    /// be `None`. Everything else is as for
    /// [`Self::send_gate_decision`]: an ordinary `m.room.message` that
    /// references the gate's event, validated before the focus check.
    pub async fn send_gate_decision_v2(
        &self,
        room_id: &str,
        gate: &crate::gate_v2::GateV2Decision,
        option_id: &str,
        chosen_variant: Option<&str>,
        comment: Option<&str>,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        let content = crate::gate_v2::decision_request(
            gate,
            option_id,
            chosen_variant,
            comment,
            in_reply_to,
        )?;
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .room()
            .send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Pulls a held approval back (`crate::gate_release`), in the open room:
    /// a `dev.superpipeline.gate.pull_back.v2` referencing the gate's event.
    /// superpipeline judges whether the reader may, and the hub says so.
    pub async fn send_gate_pull_back(
        &self,
        room_id: &str,
        gate_id: &str,
        comment: &str,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        let content = crate::gate_release::pull_back_request(gate_id, comment, in_reply_to)?;
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .room()
            .send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Overrides a machine check (`crate::gate_checks`) from a card of
    /// overdue checks, in the open room: a
    /// `dev.superpipeline.check.override.v2` referencing the card's event,
    /// with the reader's comment. superpipeline judges whether the reader
    /// may, and the hub says so.
    pub async fn send_check_override(
        &self,
        room_id: &str,
        checks: &crate::gate_checks::ChecksWaitingDecision,
        check_name: &str,
        comment: &str,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        let content =
            crate::gate_checks::override_request(checks, check_name, comment, in_reply_to)?;
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .room()
            .send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Answers a question.v2 (`crate::question_v2`) from its card, in the
    /// open room.
    ///
    /// `question` is the [`crate::question_v2::QuestionV2Decision`] the card
    /// was drawn from, handed back by the host. `option_id` picks one of its
    /// options — with `text` when that option asks for input — or, `None`,
    /// answers a free-text question with `text` alone. Checked against what
    /// the reader was shown before the focus check, like
    /// [`Self::send_gate_decision_v2`].
    pub async fn send_question_answer_v2(
        &self,
        room_id: &str,
        question: &crate::question_v2::QuestionV2Decision,
        option_id: Option<&str>,
        text: Option<&str>,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        let content = crate::question_v2::answer_request(question, option_id, text, in_reply_to)?;
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .room()
            .send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Answers a delivery.v2 follow-up (`crate::delivery_v2`) from its card,
    /// in the open room: the live link (`text`) for `record_live_url`, or
    /// `switch_to_automatic`. `delivery` is the card's
    /// `CustomEventDecision::delivery_v2`, handed back unchanged.
    pub async fn send_delivery_answer_v2(
        &self,
        room_id: &str,
        delivery: &crate::gate_v2::GateV2Decision,
        option_id: &str,
        text: Option<&str>,
        in_reply_to: &str,
    ) -> CoreResult<()> {
        let content = crate::delivery_v2::answer_request(delivery, option_id, text, in_reply_to)?;
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .room()
            .send_raw("m.room.message", content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        Ok(())
    }

    /// Replaces the body of a message this account sent.
    ///
    /// Only what the reader typed changes: the edit is sent as markdown the
    /// same way [`Self::send_text`] sends a new message, so a message reads
    /// identically whether it was edited or not.
    ///
    /// Checked against the focused room for the same reason as
    /// [`Self::send_reply`] — an edit that lands in whichever room happens to
    /// be focused when a slow command finally runs rewrites the wrong
    /// message, which is worse than a misdirected send because it is silent.
    ///
    /// The SDK refuses events that are not editable (someone else's message,
    /// a state event, an already-redacted one), which surfaces here as
    /// [`CoreError::Protocol`] rather than being guessed at in advance.
    ///
    /// Emits nothing itself: the edit arrives back through the same diff
    /// stream `subscribe` set up, as a local echo and then as the remote
    /// event.
    pub async fn edit_text(&self, room_id: &str, event_id: &str, body: &str) -> CoreResult<()> {
        let event_id = EventId::parse(event_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let timeline = self.active_timeline_for(room_id)?;
        let content =
            EditedContent::RoomMessage(RoomMessageEventContentWithoutRelation::text_markdown(body));
        timeline
            .edit(&TimelineEventItemId::EventId(event_id), content)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Redacts a message — Matrix's word for deleting one.
    ///
    /// No reason is sent. A reason is public, permanent and shown to everyone
    /// in the room, and nothing in this app's UI asks the reader for one, so
    /// inventing one here would put words in their mouth.
    ///
    /// Checked against the focused room for the same reason as
    /// [`Self::edit_text`]. A redaction of a *local echo* is handled by the
    /// SDK as an abort of the pending send rather than a request, which is
    /// what should happen to a message that never left the device.
    pub async fn redact(&self, room_id: &str, event_id: &str) -> CoreResult<()> {
        let event_id = EventId::parse(event_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .redact(&TimelineEventItemId::EventId(event_id), None)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Toggles `reaction_key` as a reaction on `event_id` in `room_id`.
    /// Returns whether the reaction was added (`true`) or removed (`false`)
    /// — `Timeline::toggle_reaction` decides which by checking whether the
    /// current user has already reacted with this exact key, and (per its
    /// own doc comment) serialises concurrent toggles against the same item
    /// so a rapid double-click can't race itself into sending two requests.
    ///
    /// Checked against the focused room for the same reason, and with the
    /// same "already failed safely by accident, this makes it fail
    /// intentionally" caveat, as [`Self::send_reply`] — `event_id` is
    /// looked up scoped to whichever room this `Timeline` now belongs to
    /// (`Timeline::toggle_reaction` -> `EventCache`), so a mismatched room
    /// already surfaced as [`CoreError::Protocol`]
    /// (`FailedToToggleReaction`) before this check existed; now it
    /// surfaces as [`CoreError::RoomChanged`] instead, and no longer
    /// depends on the two rooms' event ids never colliding.
    ///
    /// Does not emit anything itself, same reasoning as [`Self::send_text`]:
    /// the SDK adds (or redacts) the reaction as a local echo that arrives
    /// back through the same diff stream `subscribe` set up.
    ///
    /// `event_id` has the same real-event-id requirement [`Self::send_reply`]'s
    /// `in_reply_to` does — see that method's doc comment.
    ///
    /// Fails with [`CoreError::NotReady`] when no room is focused, or
    /// [`CoreError::RoomChanged`] when `room_id` isn't the one that is.
    pub async fn toggle_reaction(
        &self,
        room_id: &str,
        event_id: &str,
        reaction_key: &str,
    ) -> CoreResult<bool> {
        let event_id = EventId::parse(event_id).map_err(|e| CoreError::Protocol(e.to_string()))?;
        let timeline = self.active_timeline_for(room_id)?;
        let item_id = TimelineEventItemId::EventId(event_id);
        timeline
            .toggle_reaction(&item_id, reaction_key)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Sets (or clears) this device's typing notice in `room_id`.
    ///
    /// Checked against the focused room the same way, and for the same
    /// reason, as [`Self::send_text`] — see [`Self::active_timeline_for`]'s
    /// doc comment. A typing notice sent into whichever room happens to be
    /// focused when a slow command finally runs, rather than the room the
    /// caller actually composed against, is the exact same wrong-recipient
    /// hazard a misdirected send is: it tells everyone in the *wrong* room
    /// that the reader is typing there.
    ///
    /// Delegates straight to `Room::typing_notice`, which is already
    /// throttled for exactly this "call on every keystroke" use — its own
    /// doc comment: "This method can be called on every key stroke, since it
    /// will do nothing while typing is active." (`matrix-sdk-0.18.0/src/
    /// room/mod.rs`'s `TYPING_NOTICE_TIMEOUT`/`TYPING_NOTICE_RESEND_TIMEOUT`,
    /// 4s/3s — a fresh `typing: true` is only actually sent to the
    /// homeserver once every 3s while the reader keeps typing, and `typing:
    /// false` only when the state is actually active.) The webview's own
    /// `TypingTracker` (`$lib/components/typingTracker.ts`) throttles the
    /// *IPC calls* themselves on top of that — see its doc comment for why
    /// this being cheap network-wise still isn't a reason to invoke a Tauri
    /// command on every keystroke.
    ///
    /// Fails with [`CoreError::NotReady`] when no room is focused, or
    /// [`CoreError::RoomChanged`] when `room_id` isn't the one that is — in
    /// either case, nothing is sent.
    pub async fn set_typing(&self, room_id: &str, typing: bool) -> CoreResult<()> {
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .room()
            .typing_notice(typing)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Marks `room_id` read by sending a public (`m.read`) receipt on the
    /// latest event the *focused timeline* — not the homeserver's own notion
    /// of "latest in the room" — currently knows about. Returns whether a
    /// receipt was actually sent (`Timeline::mark_as_read`'s own return
    /// value): `false` when the current read receipt already covers this
    /// event, so nothing needed sending.
    ///
    /// Checked against the focused room the same way, and for the same
    /// reason, as [`Self::send_text`]. A room-scoped check is not merely
    /// consistency for its own sake here: without it, a slow `mark_read`
    /// call that resolves *after* the reader has switched away would mark
    /// the room they switched away from read using whatever `Timeline` this
    /// method's caller (`FocusedTimeline`) happens to hold by then — which,
    /// per this module's single-subscription invariant, is already the *new*
    /// room's `Timeline`, not the old one at all. That would mark the new,
    /// possibly-unread room "read" for an event the reader was never shown —
    /// exactly the silent unread-state corruption this task's brief warns
    /// against, just approached from the sending side rather than the
    /// display side of the "seen by" feature.
    ///
    /// **This method does not decide *whether* the room is read** — see
    /// `$lib/components/readTracking.ts`'s `shouldMarkRead`, the pure
    /// predicate `Timeline.svelte` evaluates before ever calling this. This
    /// is only the room-scoped send once that predicate has already said
    /// yes.
    ///
    /// Fails with [`CoreError::NotReady`] when no room is focused, or
    /// [`CoreError::RoomChanged`] when `room_id` isn't the one that is — in
    /// either case, nothing is sent.
    pub async fn mark_read(&self, room_id: &str) -> CoreResult<bool> {
        let timeline = self.active_timeline_for(room_id)?;
        timeline
            .mark_as_read(ReceiptType::Read)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    /// Resolves `event_id`'s `MediaSource` from the focused timeline's own
    /// live state — the SDK type `core::media::message_media_thumbnail`
    /// needs to fetch a message's media bytes, deliberately kept off
    /// [`TimelineItemDto`] entirely (see [`MediaMetaDto`]'s doc comment).
    ///
    /// Looked up by event id rather than trusting an mxc URI the webview
    /// might have cached from `TimelineItemDto` itself — it can't have one,
    /// since none is ever sent — because `MediaSource` has two variants,
    /// `Plain(OwnedMxcUri)` and `Encrypted(Box<EncryptedFile>)`, and only the
    /// real timeline item (not a bare string) can say which applies. That is
    /// also what lets an encrypted room's media resolve through this exact
    /// same path later, unencrypted-only as this deployment is today, with
    /// no redesign here: `Client::media().get_media_content` (called from
    /// `core::media::fetch_thumbnail`) transparently decrypts whichever
    /// variant it's handed.
    ///
    /// `Ok(None)` covers both "no such event in this timeline" (paginated
    /// away, wrong room, a still-pending local echo id) and "found it, but
    /// it isn't a media-bearing message" — `Session::media_fetch` treats
    /// both exactly like "there is nothing to fetch", not an error.
    ///
    /// Fails with [`CoreError::NotReady`] when no room is focused at all.
    /// The media source **and the name it should be saved under**.
    ///
    /// One lookup rather than two: the filename lives on the same message
    /// content as the source, and fetching the item twice would let the two
    /// disagree if the timeline moved in between.
    pub async fn media_descriptor(
        &self,
        event_id: &EventId,
    ) -> CoreResult<Option<(MediaSource, String, Option<String>)>> {
        let timeline = self.active_timeline()?;
        let Some(item) = timeline.item_by_event_id(event_id).await else {
            return Ok(None);
        };
        let Some(message) = item.content().as_message() else {
            return Ok(None);
        };
        let msgtype = message.msgtype();
        let Some(source) = message_media_source(msgtype) else {
            return Ok(None);
        };
        Ok(Some((
            source,
            media_filename(msgtype),
            message_media_mimetype(msgtype),
        )))
    }

    /// An `m.audio`'s source and the mimetype its sender declared — `None`
    /// for any other event, so a player can never be pointed at an image or a
    /// file by id. Looked up on the live timeline item, like
    /// [`Self::media_source`], so an encrypted room's source carries its keys.
    pub async fn audio_source(
        &self,
        event_id: &EventId,
    ) -> CoreResult<Option<(MediaSource, Option<String>)>> {
        let timeline = self.active_timeline()?;
        let Some(item) = timeline.item_by_event_id(event_id).await else {
            return Ok(None);
        };
        let Some(message) = item.content().as_message() else {
            return Ok(None);
        };
        let MessageType::Audio(audio) = message.msgtype() else {
            return Ok(None);
        };
        Ok(Some((
            audio.source.clone(),
            audio.info.as_ref().and_then(|i| i.mimetype.clone()),
        )))
    }

    pub async fn media_source(&self, event_id: &EventId) -> CoreResult<Option<MediaSource>> {
        let timeline = self.active_timeline()?;
        let Some(item) = timeline.item_by_event_id(event_id).await else {
            return Ok(None);
        };
        let Some(message) = item.content().as_message() else {
            return Ok(None);
        };
        Ok(message_media_source(message.msgtype()))
    }

    /// A snapshot of the focused timeline as of the last diff its streaming
    /// task has applied, plus the sequence number of that diff — read
    /// directly out of the live task's own state (see
    /// `TimelineHandle::snapshot`), not from a second subscription.
    ///
    /// Fails with [`CoreError::NotReady`] when no room is focused.
    pub async fn snapshot(&self) -> CoreResult<TimelineSnapshot> {
        let handle = self
            .0
            .lock()
            .map_err(|_| CoreError::Protocol("focused timeline lock poisoned".into()))?;
        handle.as_ref().ok_or(CoreError::NotReady)?.snapshot()
    }

    /// Clones the currently focused `Timeline`, if any. `Timeline` is
    /// wrapped in `Arc` on the handle, so this is cheap.
    ///
    /// Unchecked against any particular room id — only [`Self::media_source`]
    /// still calls this directly, for a read that's already scoped by event
    /// id rather than a room id the caller names (see that method's doc
    /// comment). Every command that names a room it means to act on goes
    /// through [`Self::active_timeline_for`] instead.
    fn active_timeline(&self) -> CoreResult<Arc<Timeline>> {
        let handle = self
            .0
            .lock()
            .map_err(|_| CoreError::Protocol("focused timeline lock poisoned".into()))?;
        current_timeline(&handle.as_ref().ok_or(CoreError::NotReady)?.timeline)
    }

    /// Clones the focused `Timeline`, but only when `room_id` is actually
    /// the room installed right now — this is what closes the wrong-room
    /// race described in this module's doc comment for `send_text`,
    /// `send_reply`, `toggle_reaction` and `paginate_back`.
    ///
    /// The read (which room is focused) and the act (cloning that room's
    /// `Timeline` to hand back to the caller, which then sends into it) are
    /// not two operations — they are one lock acquisition. `subscribe`'s
    /// own install step (`*self.0.lock()... = Some(...)`, at the end of that
    /// method) needs the same `std::sync::Mutex`, so it cannot swap in a
    /// different room's handle while this function is still inside its own
    /// `lock()` call deciding whether `room_id` matches. That is what makes
    /// this race-free rather than merely narrower than checking `room_id`
    /// against a value read earlier: there is no window, however small,
    /// between "confirm this is the right room" and "hand back a `Timeline`
    /// to act through" for a `subscribe` call to land in.
    ///
    /// The comparison itself is delegated to [`verify_room_focus`], a pure
    /// function over two already-extracted strings, so the actual matching
    /// logic is unit-testable without a live `Mutex`/`Timeline` at all — see
    /// this module's tests. This function is the thin, SDK-touching adapter
    /// around it, the same split `should_reseed`/`emit_ops` and
    /// `truncate_reply_excerpt`/`reply_to_dto` already use elsewhere in this
    /// module.
    /// Confirms `room_id` is the currently focused room, without handing back
    /// the timeline.
    ///
    /// The check-only sibling of [`Self::active_timeline_for`], for callers
    /// that need the room-scoping guarantee but not the `Timeline` — the
    /// room-info panel, for one. Reading it via [`Self::snapshot`] instead
    /// would clone the entire materialised item list just to compare one
    /// string.
    pub(crate) fn verify_focus(&self, room_id: &str) -> CoreResult<()> {
        let handle = self
            .0
            .lock()
            .map_err(|_| CoreError::Protocol("focused timeline lock poisoned".into()))?;
        let handle = handle.as_ref().ok_or(CoreError::NotReady)?;
        verify_room_focus(room_id, &handle.room_id)
    }

    /// This account has sent in `room_id` (ruling 12e). Called only after the
    /// send queue accepted the event.
    pub fn note_sent(&self, room_id: &str) {
        self.1.note(room_id);
    }

    /// Whether this account has sent in `room_id` since signing in.
    pub fn has_sent(&self, room_id: &str) -> bool {
        self.1.has(room_id)
    }

    pub(crate) fn forget_sent(&self, room_id: &str) {
        self.1.forget(room_id);
    }

    pub(crate) fn clear_sent(&self) {
        self.1.clear();
    }

    /// The events the reader hid on this device. The focused timeline groups
    /// as if they were absent; see [`crate::hidden_events`].
    pub fn set_hidden_events(&self, event_ids: Vec<String>) {
        self.2.replace(event_ids);
    }

    #[cfg(test)]
    pub(crate) fn is_hidden(&self, event_id: &str) -> bool {
        self.2.contains(event_id)
    }

    pub(crate) fn clear_hidden_events(&self) {
        self.2.clear();
    }

    /// The room the timeline is currently focused on, or `None` when nothing
    /// is focused.
    ///
    /// For the one caller that has no room id to check *against*: the Rust
    /// drag-drop handler (`core::attachments::on_files_dropped`). A file
    /// dropped on the window names no room — it lands on whatever the reader
    /// is looking at — so unlike every other room-scoped path here, this one
    /// has to *read* the focused room rather than verify one. Everything
    /// that does have a room id in hand goes through
    /// [`Self::verify_focus`]/[`Self::active_timeline_for`] instead, which
    /// are race-free in a way this cannot be: the answer is stale the moment
    /// it is returned. That is acceptable here only because the staged token
    /// it produces is *bound* to whatever room this returned, and the send
    /// that eventually redeems it takes the full guard.
    pub fn focused_room_id(&self) -> Option<String> {
        self.0
            .lock()
            .ok()?
            .as_ref()
            .map(|handle| handle.room_id.clone())
    }

    pub(crate) fn active_timeline_for(&self, room_id: &str) -> CoreResult<Arc<Timeline>> {
        let handle = self
            .0
            .lock()
            .map_err(|_| CoreError::Protocol("focused timeline lock poisoned".into()))?;
        let handle = handle.as_ref().ok_or(CoreError::NotReady)?;
        verify_room_focus(room_id, &handle.room_id)?;
        current_timeline(&handle.timeline)
    }

    /// Stops and drops the currently focused subscription, if any, and waits
    /// for its streaming task to actually finish before returning. A safe
    /// no-op when nothing is focused.
    ///
    /// `Session::logout` calls this before it wipes the encrypted store off
    /// disk. Merely aborting is not enough there: the task holds
    /// `Arc<Timeline>` -> `Room` -> `Client`, so until it has actually been
    /// dropped the store's SQLite files are still open — which on Windows
    /// makes `remove_dir_all` fail, and fail *after* the store passphrase
    /// has already been deleted. See `Session::logout` for what that costs.
    pub async fn clear_and_join(&self) {
        let previous = self.take();
        if let Some(mut previous) = previous {
            previous.stop_and_join().await;
        }
    }

    /// Takes the currently focused handle out, leaving nothing focused.
    ///
    /// The `Mutex` is `std::sync::Mutex`, so the guard cannot be held across
    /// an await — taking the handle out under the lock and stopping it after
    /// the guard is dropped is what keeps [`Self::clear_and_join`] legal.
    fn take(&self) -> Option<TimelineHandle> {
        self.0
            .lock()
            .expect("focused timeline lock poisoned by an earlier panic")
            .take()
    }
}

/// Decides whether the streaming task should re-seed the timeline with a
/// fresh `paginate_backwards(INITIAL_PAGE_SIZE)` call, given the
/// materialized item count immediately before and after folding the latest
/// diff batch, and how many times this subscription has already re-seeded.
/// See this module's doc comment ("Recovering from an emptied timeline") for
/// the full mechanism this exists to recover from.
///
/// Pure and SDK-free on purpose, like `core::rooms::resolve_two_person_avatar_url`
/// and the webview's `timelineGrouping`: `matrix_sdk_ui::Timeline`/
/// `eyeball_im::VectorDiff` have no public constructor outside a live,
/// synced timeline, so the actual trigger condition needs to live in
/// something that only takes plain `usize`/`u32` inputs to be testable at
/// all (see this module's tests).
///
/// Keys on **"the materialized list just went from non-empty to empty"**
/// (`before > 0 && after == 0`) rather than on which `DiffOp` emptied it.
/// The mechanism traced in this module's doc comment produces a lone
/// `VectorDiff::Clear` today, but a `Reset` with an empty `values` list or a
/// `Truncate { length: 0 }` would leave the materialized list in exactly the
/// same state — `core::dto::apply_ops` folds either into an empty `Vec` just
/// as surely as `Clear` does — so pattern-matching on `Clear` specifically
/// would silently miss those, while comparing lengths catches all three (and
/// any future op with the same effect) uniformly.
///
/// `before == 0` is deliberately excluded even when `after == 0` too: that's
/// either the very first fold (nothing has ever been seeded yet, so there is
/// nothing to have "lost") or a room that is, and remains, genuinely empty.
/// A genuinely empty room's own next batch (if any) still folds `0 -> 0`,
/// never `>0 -> 0`, so it can never itself trigger a second attempt — this
/// exclusion is what keeps `should_reseed` from re-firing forever against an
/// empty room even without consulting `reseed_attempts` at all.
/// `reseed_attempts >= MAX_RESEED_ATTEMPTS` is the second, independent bound,
/// covering the other failure shape: a room that keeps re-triggering a real
/// non-empty-to-empty transition (repeated gappy syncs, or a re-seed itself
/// landing back at zero). See [`MAX_RESEED_ATTEMPTS`]'s doc comment.
fn should_reseed(before: usize, after: usize, reseed_attempts: u32) -> bool {
    before > 0 && after == 0 && reseed_attempts < MAX_RESEED_ATTEMPTS
}

/// Whether a batch is a **wholesale replacement that came back shorter** —
/// the limited-sync unload.
///
/// On a limited (gappy) sync the event cache unloads its linked chunk and
/// reloads just the last one (matrix-rust-sdk#4694). That is deliberate and
/// correct: with a hot cache holding `E1` and a sync returning `[Gap, E3]`,
/// keeping both would render `E1, E3` — a timeline that looks continuous while
/// silently omitting `E2`. Shrinking to the fresh window and letting pagination
/// refill is what prevents a *false* timeline, and the SDK's maintainers chose
/// it knowing it blinks: correctness over smoothness.
///
/// Observed against the live homeserver on 2026-08-17: a room's materialized
/// list went 16 -> 13 on a lone `Reset`, then climbed back over the following
/// five seconds as pagination refilled it. Five seconds of genuinely missing
/// history, in the middle of a conversation.
///
/// **This keys on the op, not on the effect — deliberately, and unlike its
/// sibling [`should_reseed`].** That function's doc explains why length alone
/// is the right signal for emptying: several different ops leave the list
/// empty and all of them mean the same thing. Here the reverse holds. "Fewer
/// items than before" is ambiguous — a redaction shrinks the list by one and
/// means nothing of the sort — while `Reset` is unambiguous by construction:
/// it is the SDK saying "here is the list now, wholesale", which is exactly
/// and only what the unload produces. Keying on length would re-seed the room
/// every time somebody deleted a message.
fn reset_shrank(before: usize, after: usize, ops: &[DiffOp<TimelineRow>]) -> bool {
    after < before && ops.iter().any(|op| matches!(op, DiffOp::Reset { .. }))
}

/// Whether a shrinking `Reset` should be recovered from rather than shown.
///
/// Bounded separately from [`should_reseed`] — the two recoveries must never
/// spend each other's budget, which is why [`ReseedReason`] survives the
/// decision at all. Both are bounded on *consecutive* failures rather than per
/// subscription; see [`RecoveryBudget`] for why, and for the live sequence that
/// proved a per-subscription cap wrong.
fn should_backfill(
    before: usize,
    after: usize,
    ops: &[DiffOp<TimelineRow>],
    backfill_attempts: u32,
) -> bool {
    reset_shrank(before, after, ops) && backfill_attempts < MAX_RESEED_ATTEMPTS
}

/// How much recovery a subscription has left, for each of the two things it
/// can recover from — and, more to the point, **when that refills**.
///
/// Both budgets bound *consecutive* failures, not a subscription's lifetime.
/// [`Self::on_progress`] is called for every ordinary batch that reaches the
/// webview, so the bound reads "three recoveries in a row that achieved
/// nothing" — loop protection that normal use cannot exhaust.
///
/// The limited-sync budget was always this. The emptied budget was not, on the
/// reasoning that an emptied timeline is "a fault, rare, and three attempts per
/// subscription is a generous ceiling". Watched failing on 2026-08-17 — one
/// room, one subscription, five minutes:
///
/// ```text
/// 10:36:56  timeline emptied out from under its subscription  attempt=1 max_attempts=3
/// 10:37:32  timeline emptied out from under its subscription  attempt=2 max_attempts=3
/// 10:41:51  timeline emptied out from under its subscription  attempt=3 max_attempts=3
/// ```
///
/// Every one recovered, with ordinary batches flowing in between. Nothing was
/// wrong; the counter only ever went up. The *next* emptying found the budget
/// spent and was emitted raw, and the reader's room collapsed from 19834px of
/// history to 1001px with the scroll position at 0 — the ground going out from
/// under someone mid-conversation. "Rare" was the premise, and it was wrong.
///
/// Refilling cannot reintroduce an infinite loop, for the same reason it
/// doesn't for a limited sync: refills require a batch to have *got through*,
/// and a run that achieves nothing produces no such batch. The independent
/// `before == 0` exclusion in [`should_reseed`] still bounds a genuinely empty
/// room on its own, without consulting a counter at all.
#[derive(Debug, Default, PartialEq, Eq)]
struct RecoveryBudget {
    /// Consecutive recoveries from an emptied timeline ([`ReseedReason::Emptied`]).
    reseed_attempts: u32,
    /// Consecutive recoveries from a limited sync ([`ReseedReason::Shrank`]).
    backfill_attempts: u32,
}

impl RecoveryBudget {
    /// An ordinary batch reached the webview: the stream is alive and
    /// delivering, so whatever went wrong before is behind us. Both budgets
    /// refill.
    ///
    /// Deliberately *not* called for a recovery's own emit — that one is the
    /// attempt, not evidence it worked. Only a subsequent ordinary batch is.
    fn on_progress(&mut self) {
        self.reseed_attempts = 0;
        self.backfill_attempts = 0;
    }

    /// Spends one attempt from the budget `reason` draws on, and returns the
    /// attempt number just spent — the `attempt=N` the caller logs.
    fn on_recovery(&mut self, reason: ReseedReason) -> u32 {
        let counter = match reason {
            ReseedReason::Emptied => &mut self.reseed_attempts,
            ReseedReason::Shrank => &mut self.backfill_attempts,
        };
        *counter += 1;
        *counter
    }
}

/// How many extra pages a re-seed may fetch trying to restore the reader's
/// scrollback before it gives up and shows what it has.
///
/// The reader is waiting behind this: a re-seed is coalesced into a single
/// reset, so nothing appears until the restore finishes. Every page is a
/// round trip, so this is a ceiling on how long "recovering" can look like
/// "frozen". At [`INITIAL_PAGE_SIZE`] per page it covers a little under 400
/// events, which is far more scrollback than a reader accumulates in the
/// minute or so between limited syncs.
const MAX_RESTORE_PAGES: u32 = 12;

/// Whether a re-seed should fetch another page before showing what it has.
///
/// A re-seed rebuilds the timeline from scratch, and used to rebuild it from
/// exactly one page — so a reader who had paginated a long way back watched
/// the room collapse to its newest events and had to scroll it all back. The
/// list emptied "from under its subscription" through no action of theirs, so
/// the restore aims at `before`: the depth the list held when it emptied.
///
/// Three ways to stop, and the order matters:
///
///  - `reached_start` — `paginate_backwards` says there is no more history.
///    Authoritative, and it outranks the target: a room whose events are gone
///    can never reach `before`, and would otherwise burn every page.
///  - `restored >= before` — the reader has their depth back. More would be
///    work they never asked for.
///  - `pages_spent >= MAX_RESTORE_PAGES` — see that constant. A room being
///    appended to faster than we paginate must not loop forever.
fn restore_more_history(
    before: usize,
    restored: usize,
    pages_spent: u32,
    reached_start: bool,
) -> bool {
    !reached_start && restored < before && pages_spent < MAX_RESTORE_PAGES
}

/// What the streaming task should do with one incoming diff batch —
/// [`decide_batch`]'s result. See this module's "Coalescing the recovery
/// into one visible transition" doc comment for the mechanism this exists
/// to drive.
/// Why a batch is being recovered from rather than shown.
#[derive(Debug, PartialEq, Clone, Copy)]
enum ReseedReason {
    /// The batch would empty an already-populated list ([`should_reseed`]) —
    /// a fault, and rare.
    Emptied,
    /// The batch is a wholesale `Reset` that came back shorter
    /// ([`reset_shrank`]) — a limited sync, and routine.
    Shrank,
}

#[derive(Debug, PartialEq)]
enum BatchDecision {
    /// Fold and emit `ops` exactly as received; no re-seed needed.
    Emit(Vec<DiffOp<TimelineRow>>),
    /// `ops` must not be folded or emitted at all: re-seed instead, and emit
    /// a single [`coalesced_reset`] once that finishes. The reason rides along
    /// because the two triggers are bounded by different counters — see
    /// [`ReseedReason`].
    ReseedInstead(ReseedReason),
}

/// Pure decision for one incoming batch, given the materialized list's
/// length *before* this batch and how many times this subscription has
/// already re-seeded. Never touches the shared materialized state or the
/// SDK — see [`should_reseed`] and `core::dto::ops_len_after`, the two pure
/// functions this composes, for why that's possible without either folding
/// `ops` into a real list or cloning one just to measure a length.
///
/// This is the seam that keeps the emptying batch from ever reaching
/// [`emit_ops`] on its own: when [`should_reseed`] would fire, this returns
/// [`BatchDecision::ReseedInstead(ReseedReason::Emptied)`] and hands `ops` back to no one — the
/// streaming task's `match` on the result has no arm that folds or emits it,
/// so there is no path through this decision that lets the empty state
/// reach the webview by itself. Every other case returns
/// [`BatchDecision::Emit`] carrying `ops` straight back, unchanged, so an
/// ordinary batch is folded and emitted exactly as it was before this
/// module coalesced re-seeding — this function only ever *withholds* a
/// batch, never rewrites one.
fn decide_batch(
    before: usize,
    ops: Vec<DiffOp<TimelineRow>>,
    reseed_attempts: u32,
    backfill_attempts: u32,
) -> BatchDecision {
    let after = ops_len_after(before, &ops);
    if should_reseed(before, after, reseed_attempts) {
        BatchDecision::ReseedInstead(ReseedReason::Emptied)
    } else if should_backfill(before, after, &ops, backfill_attempts) {
        BatchDecision::ReseedInstead(ReseedReason::Shrank)
    } else {
        BatchDecision::Emit(ops)
    }
}

/// Builds the single envelope's worth of ops for a coalesced re-seed
/// transition, given the authoritative post-re-seed item list (from
/// re-subscribing — see this module's doc comment for why that, not
/// whatever the old stream still has queued, is the source of truth here).
///
/// Always exactly one [`DiffOp::Reset`], whether `fresh_items` is populated
/// (the re-seed found history to show) or empty (a real gap that resolved
/// to nothing further, the timeline's genuine start, or a failed
/// `paginate_backwards` call the caller chose to proceed past anyway — see
/// this module's tests for both: the streaming task never branches on *why*
/// `fresh_items` came back the way it did, it just re-subscribes and hands
/// whatever it got straight here). That uniformity is what makes both "the
/// coalesced path is one transition, not empty-then-refill" and "a
/// genuinely empty room still ends empty" hold at once: this function
/// cannot produce more than one op, and an empty `fresh_items` produces a
/// perfectly ordinary (if empty) `Reset`, not a special case.
fn coalesced_reset(fresh_items: Vec<TimelineRow>) -> Vec<DiffOp<TimelineRow>> {
    vec![DiffOp::Reset {
        values: fresh_items,
    }]
}

/// The actual comparison behind [`FocusedTimeline::active_timeline_for`]:
/// does `requested` (the room id a room-scoped command was issued for) name
/// the same room as `focused` (the room id of the handle currently
/// installed)?
///
/// Pure and SDK-free on purpose, like [`should_reseed`] and
/// `core::rooms::resolve_two_person_avatar_url`: both inputs are plain
/// already-extracted strings, so the actual trigger condition for
/// [`CoreError::RoomChanged`] needs no `Mutex`, no live `Timeline`, no
/// Tauri state — see this module's tests.
///
/// String equality, not `RoomId` parsing — deliberately. `focused` always
/// comes from a `TimelineHandle::room_id` that was itself built from a
/// `RoomId` `subscribe` already validated, and `requested` gets its own
/// independent parse-or-fail treatment downstream wherever it's next used
/// as a `RoomId` (`FocusedTimeline::subscribe`'s `RoomId::parse`, for the
/// `timeline_subscribe` command) — this function only ever needs to answer
/// "are these the same room", which plain string comparison already does
/// correctly for two syntactically valid Matrix room ids, without this
/// function taking on a second, redundant validation job.
fn verify_room_focus(requested: &str, focused: &str) -> CoreResult<()> {
    if requested == focused {
        Ok(())
    } else {
        Err(CoreError::RoomChanged {
            requested: requested.to_string(),
            focused: focused.to_string(),
        })
    }
}

/// Folds `ops` into the materialized snapshot under one critical section,
/// then emits the resulting envelope — mirroring
/// `core::rooms::spawn_room_list`'s identical fold-then-emit sequencing (see
/// that function's doc comment for why the fold must happen before the lock
/// is released, and the lock must be released before emitting).
///
/// Returns `(before, after)` — the materialized item count immediately
/// before and after this batch was folded in — so the caller can feed
/// [`should_reseed`] without a second, separately-locked read of the same
/// state.
/// The unread divider, drawn only while it marks something: hidden
/// (`ItemView::None`) when every row after it is folded away — the new
/// message was a transcript now drawn under its note further up, or a voice
/// reply now on its text — and drawn again once something visible lands
/// after it. Returns the divider's index when its view changed.
///
/// Without this, the live case of 2026-09-30 left a "New" line at the bottom
/// with nothing under it: the only unread event was the transcript, and it
/// had moved up under its note.
fn settle_unread_marker(rows: &mut [TimelineRow]) -> Vec<usize> {
    use crate::item_view::ItemView;

    // The SDK inserts at most one.
    let Some(at) = rows.iter().rposition(|row| row.item.kind == "readMarker") else {
        return Vec::new();
    };
    let marks_something = rows[at + 1..]
        .iter()
        .any(|row| !matches!(row.view, ItemView::None | ItemView::DateDivider));
    let wanted = if marks_something {
        ItemView::UnreadMarker
    } else {
        ItemView::None
    };
    if rows[at].view == wanted {
        return Vec::new();
    }
    rows[at].view = wanted;
    vec![at]
}

fn emit_ops(
    sink: &Arc<dyn EventSink>,
    state: &Arc<Mutex<TimelineState>>,
    hidden: &crate::hidden_events::HiddenEvents,
    seq: &mut SeqCounter,
    subject: &str,
    ops: Vec<DiffOp<TimelineRow>>,
) -> (usize, usize) {
    // No ops: the hidden set changed. Nothing is sent when no row moved, and
    // then no sequence number is used (a gap would read as a dropped event).
    let resettle_only = ops.is_empty();
    let seq_no = seq.next_seq();

    // Captured before `ops` is consumed below: this is the evidence of what the
    // SDK actually did, and it stays in the log even when what goes on the wire
    // is collapsed. A line reading `sdk=["remove","pushBack"] sent=["set"]` is
    // what makes the collapse auditable rather than mysterious.
    let sdk_kinds: Vec<&'static str> = ops.iter().map(op_name).collect();
    let sdk_ids: Vec<String> = ops
        .iter()
        .flat_map(op_values)
        .map(|row| row.item.id.clone())
        .collect();

    let (before, after, wire_ops) = {
        let mut guard = state
            .lock()
            .expect("timeline state lock poisoned by an earlier panic");
        let before = guard.1.len();
        let previous_seq = guard.0;
        // The ids as they stand *before* folding — half of what decides whether
        // this batch moved anything. Ids only, not a clone of the list: the
        // comparison needs identity, and cloning every item on every batch to
        // learn nothing more would be a real cost on a busy room.
        let before_ids: Vec<String> = guard.1.iter().map(|row| row.item.id.clone()).collect();

        apply_ops(&mut guard.1, &ops);
        guard.0 = seq_no;

        // A batch that put the list back exactly as it found it did not move a
        // row, and must not be replayed as though it did — see
        // `core::dto::collapse_reinsertions`.
        let mut wire_ops =
            collapse_reinsertions(&before_ids, &guard.1, ops, |row| row.item.id.as_str());
        // One card per decision, however the hub sent it — see
        // `crate::embedded::reconcile`. Settled on the folded state and sent
        // as `Set`s in the same envelope, so a host applying the batch never
        // draws both, and the snapshot a resync serves agrees with the wire.
        //
        // And one message per spoken answer: an agent's voice reply is drawn
        // on the text it speaks, and its own row hidden — see
        // `crate::voice_reply`. And a voice note's transcript is drawn under
        // the note, however late it landed, and its notice's row hidden —
        // `crate::voice_transcript`; after the voice replies, which decide
        // whether a note is drawn as one. A row several passes touch is sent
        // once, as it ends up.
        let mut settled = crate::embedded::reconcile(&mut guard.1);
        settled.extend(crate::voice_reply::reconcile(&mut guard.1));
        settled.extend(crate::voice_transcript::reconcile(&mut guard.1));
        settled.extend(settle_unread_marker(&mut guard.1));
        // Grouping last: it reads what every pass above decided is drawn (a
        // voice reply's row is `None`, the unread marker flips to and from
        // it). Its fields travel in the ops this batch already carries,
        // stamped on below, so a row that arrives in the batch is not sent a
        // second time to say how it groups; only a row the batch did not carry
        // and whose grouping moved (the one a new message now follows) gets a
        // `Set`. A page of back-paginated history is therefore one `Append`
        // and nothing more.
        let mut regrouped = hidden.apply(&mut guard.1);
        regrouped.extend(crate::timeline_grouping::settle(&mut guard.1));
        let carried: std::collections::HashSet<&str> = wire_ops
            .iter()
            .flat_map(op_values)
            .map(|row| row.item.id.as_str())
            .collect();
        let uncarried: Vec<usize> = regrouped
            .into_iter()
            .filter(|&index| !carried.contains(guard.1[index].item.id.as_str()))
            .collect();
        drop(carried);
        crate::timeline_grouping::stamp(&mut wire_ops, &guard.1);
        settled.extend(uncarried);
        settled.sort_unstable();
        settled.dedup();
        for index in settled {
            wire_ops.push(DiffOp::Set {
                index,
                value: guard.1[index].clone(),
            });
        }
        if resettle_only && wire_ops.is_empty() {
            guard.0 = previous_seq;
            seq.give_back();
            return (before, before);
        }
        (before, guard.1.len(), wire_ops)
    };
    let folded_len = after;

    tracing::debug!(
        seq = seq_no,
        subject = subject,
        ops = wire_ops.len(),
        kinds = ?sdk_kinds,
        sent = ?wire_ops.iter().map(op_name).collect::<Vec<_>>(),
        // The ids each op carries, not just how many. Issue #2 is a report
        // that one specific event never reached the screen, and a line saying
        // "pushBack, 1 item" cannot tell anyone *which* event that was — or,
        // more to the point, that the missing one was never in any op at all.
        // This is what makes the next reproduction decisive rather than
        // another round of reading code that turns out to be innocent.
        ids = ?sdk_ids,
        items = folded_len,
        "emitting timeline diff"
    );

    let envelope = DiffEnvelope {
        channel: TIMELINE_CHANNEL.into(),
        subject: subject.to_string(),
        seq: seq_no,
        ops: wire_ops,
    };
    sink.emit(CoreEvent::TimelineDiff(envelope));

    (before, after)
}

/// The payload emitted on [`TYPING_EVENT`] — the focused room's id (so a
/// listener registered before a room switch fully lands can reject a
/// still-arriving envelope for the room it just left, the same "check the
/// subject" discipline [`DiffEnvelope`] uses on the timeline/room-list
/// channels) plus who's typing there right now.
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TypingPayload {
    pub room_id: String,
    pub users: Vec<TypingUserDto>,
}

/// Emits one [`TYPING_EVENT`] envelope for `room_id`.
fn emit_typing(sink: &Arc<dyn EventSink>, room_id: &str, users: Vec<TypingUserDto>) {
    let payload = TypingPayload {
        room_id: room_id.to_string(),
        users,
    };
    sink.emit(CoreEvent::Typing(payload));
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only used by the composed-pipeline tests below, which call
    // `MessageType::sanitize` themselves to reproduce ruma's own
    // `HtmlSanitizerMode::Compat` pass exactly as `matrix_sdk_ui`'s
    // `Message::from_event` runs it, before handing the result to
    // `formatted_html_body`/`harden_formatted_body` the way the app
    // actually does. Not imported at module scope: production code never
    // needs it directly (that call happens inside `matrix-sdk-ui`, not
    // here), so importing it there would be an unused import outside tests.
    use matrix_sdk::ruma::html::RemoveReplyFallback;
    // Media/location message contents, built by hand for the room-list
    // preview tests below. Production code never names these types — it only
    // ever *matches* on the `MessageType` variants the SDK hands it — so, like
    // `RemoveReplyFallback` above, importing them at module scope would be an
    // unused import outside tests.
    use matrix_sdk::ruma::events::room::message::{
        AudioMessageEventContent, FileMessageEventContent, ImageMessageEventContent,
        LocationMessageEventContent, VideoMessageEventContent,
    };
    use matrix_sdk::ruma::owned_mxc_uri;

    #[test]
    fn projects_a_text_message_with_ownership() {
        let dto = project_item_parts(
            "$e1",
            Some("$e1"),
            "message",
            Some("m.text"),
            None,
            Some("@me:x.org"),
            Some("Me"),
            None,
            false,
            Some("hello"),
            None,
            None,
            None,
            Some(1_700_000_000_000),
            true,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dto.kind, "message");
        assert_eq!(dto.msgtype.as_deref(), Some("m.text"));
        assert_eq!(dto.body.as_deref(), Some("hello"));
        assert!(dto.formatted_body.is_none());
        assert!(dto.media.is_none());
        assert!(dto.is_own);
        // A plain message (not a reply, not edited, no reactions) projects
        // none of the M2 additions — see this module's tests further down
        // for the cases where each one actually fires.
        assert!(dto.reply_to.is_none());
        assert!(!dto.edited);
        assert!(dto.reactions.is_empty());
    }

    #[test]
    fn a_sender_carries_the_address_of_their_face() {
        let dto = project_item_parts(
            "$e1",
            Some("$e1"),
            "message",
            Some("m.text"),
            None,
            Some("@cody:x.org"),
            Some("Cleaner Cody"),
            Some("mxc://x.org/abc123"),
            false,
            Some("hello"),
            None,
            None,
            None,
            Some(1_700_000_000_000),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(
            dto.sender_avatar.as_deref(),
            Some("mxc://x.org/abc123"),
            "a room with several agents in it needs faces, and a host cannot \
             fetch one it was never given the address of"
        );
    }

    #[test]
    fn virtual_items_are_projected_with_their_own_kind() {
        let dto = project_item_parts(
            "vd1",
            None,
            "dateDivider",
            None,
            None,
            None,
            None,
            None,
            false,
            None,
            None,
            None,
            None,
            None,
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dto.kind, "dateDivider");
        assert!(dto.sender.is_none());
    }

    /// `classify_content`/`membership_change_name` can't be exercised
    /// directly here: `TimelineItemContent`, `MsgLikeKind`, `OtherState`, and
    /// `RoomMembershipChange` all have crate-private constructors in
    /// `matrix-sdk-ui` — there is no public way to build one outside a real
    /// synced timeline. The classifier's cases are covered indirectly below
    /// through `project_item_parts`, which is what it ultimately feeds; the
    /// exhaustive-match discipline itself is enforced by the compiler, not
    /// by a test (a new SDK variant fails to compile, per its doc comment).
    #[test]
    fn state_events_project_to_the_state_kind_with_the_event_type_as_detail() {
        let dto = project_item_parts(
            "$e2",
            Some("$e2"),
            "state",
            None,
            Some("m.room.name"),
            Some("@alice:x.org"),
            Some("Alice"),
            None,
            false,
            None,
            None,
            None,
            None,
            Some(1_700_000_000_000),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dto.kind, "state");
        assert_eq!(dto.detail.as_deref(), Some("m.room.name"));
        assert!(dto.msgtype.is_none());
    }

    #[test]
    fn notice_messages_carry_their_msgtype() {
        let dto = project_item_parts(
            "$e3",
            Some("$e3"),
            "message",
            Some("m.notice"),
            None,
            Some("@bot:x.org"),
            None,
            None,
            false,
            Some("build finished"),
            None,
            None,
            None,
            Some(1_700_000_000_000),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dto.kind, "message");
        assert_eq!(dto.msgtype.as_deref(), Some("m.notice"));
    }

    #[test]
    fn project_item_parts_carries_a_formatted_body_through_untouched() {
        // `project_item_parts` just stores whatever it's handed — the
        // extraction and hardening live in `formatted_html_body` /
        // `harden_formatted_body`, tested below.
        let dto = project_item_parts(
            "$e4",
            Some("$e4"),
            "message",
            Some("m.text"),
            None,
            Some("@me:x.org"),
            Some("Me"),
            None,
            false,
            Some("plain"),
            Some("<p>rich</p>"),
            None,
            None,
            Some(1_700_000_000_000),
            true,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dto.body.as_deref(), Some("plain"));
        assert_eq!(dto.formatted_body.as_deref(), Some("<p>rich</p>"));
    }

    // `extract_custom_body`/`bound_custom_payload`/`custom_message_payload`:
    // the plumbing `docs/matrix-events.md` §G describes — pure, SDK-free
    // extraction and bounding of a custom event's `content`, tested directly
    // with hand-built JSON the way `harden_formatted_body` is tested with
    // hand-built HTML. `custom_message_payload` itself is the one SDK-facing
    // adapter here, but `Raw<T>::deserialize` has no bound on `T` (see that
    // impl in `ruma-common-0.19.0/src/serde/raw.rs`), so it can be
    // constructed from a plain JSON string without a live timeline item —
    // see `tests/timeline_projection.rs` for the same behaviour exercised
    // end to end through a real, SDK-built event instead.

    #[test]
    fn extract_custom_body_finds_a_string_body_field() {
        let content = serde_json::json!({ "body": "fallback text", "title": "Card" });
        assert_eq!(
            extract_custom_body(&content).as_deref(),
            Some("fallback text")
        );
    }

    #[test]
    fn extract_custom_body_is_none_when_there_is_no_body_field() {
        let content = serde_json::json!({ "title": "Card" });
        assert!(extract_custom_body(&content).is_none());
    }

    #[test]
    fn extract_custom_body_is_none_when_body_is_not_a_string() {
        // A hostile or malformed payload — `body` typed as something other
        // than a string must degrade to "no fallback body", never a panic or
        // a stringified `[object Object]`-style coercion.
        let content = serde_json::json!({ "body": { "nested": "object" } });
        assert!(extract_custom_body(&content).is_none());

        let content = serde_json::json!({ "body": 42 });
        assert!(extract_custom_body(&content).is_none());
    }

    #[test]
    fn extract_custom_body_is_none_for_a_non_object_content() {
        let content = serde_json::json!("just a string, not an object");
        assert!(extract_custom_body(&content).is_none());
    }

    #[test]
    fn bound_custom_payload_keeps_a_payload_within_the_cap() {
        let content = serde_json::json!({ "title": "Deployed to staging", "schema_version": 1 });
        let bounded = bound_custom_payload(content.clone(), CUSTOM_PAYLOAD_MAX_BYTES);
        assert_eq!(bounded, Some(content));
    }

    #[test]
    fn bound_custom_payload_drops_a_payload_over_the_cap_whole_rather_than_truncating() {
        let content = serde_json::json!({ "title": "x".repeat(CUSTOM_PAYLOAD_MAX_BYTES + 1) });
        assert_eq!(
            bound_custom_payload(content, CUSTOM_PAYLOAD_MAX_BYTES),
            None
        );
    }

    #[test]
    fn bound_custom_payload_keeps_a_payload_landing_exactly_on_the_cap() {
        // The cap is inclusive: `size > max_bytes` is the drop condition, so
        // a payload serializing to exactly `max_bytes` must survive.
        let content = serde_json::Value::String("x".repeat(10));
        let size = serde_json::to_string(&content).unwrap().len();
        assert_eq!(bound_custom_payload(content.clone(), size), Some(content));
    }

    // `turn_error_from_raw`: the raw-event half of the turn error card. The
    // parsing itself is tested in `crate::turn_error`; these pin that the
    // key is found where the hub puts it and that every miss is `None`.

    fn hub_message(turn_error: serde_json::Value) -> Raw<AnySyncTimelineEvent> {
        // Through text, as the SDK itself builds one: `Raw` wraps a
        // `RawValue`, which is made from JSON text.
        let event = serde_json::json!({
            "type": "m.room.message",
            "event_id": "$err",
            "sender": "@agent_krishna:id.agentpod.dev",
            "origin_server_ts": 1_700_000_000_000_u64,
            "content": {
                "msgtype": "m.text",
                "body": "This agent reported an error: You've reached your weekly (7-day) usage limit.",
                "dev.agentpod.turn_error": turn_error,
            }
        });
        serde_json::from_str(&event.to_string())
            .expect("hand-built raw sync timeline event JSON must deserialize")
    }

    #[test]
    fn turn_error_from_raw_reads_the_card_off_the_hubs_message() {
        let raw = hub_message(serde_json::json!({
            "schema_version": 1,
            "kind": "quota",
            "message": "You've reached your weekly (7-day) usage limit.",
            "harness": "openclaw",
            "provider": "kimi-coding",
            "model": "k2p6",
            "retryable": false,
        }));
        let card = turn_error_from_raw(Some(&raw)).expect("the hub's card must be found");
        assert_eq!(card.headline, "Usage limit reached · kimi-coding / k2p6");
    }

    #[test]
    fn turn_error_from_raw_is_none_for_a_malformed_key_and_the_row_stays_a_message() {
        let raw = hub_message(serde_json::json!({ "kind": "quota" }));
        let card = turn_error_from_raw(Some(&raw));
        assert_eq!(card, None);

        let dto = project_item_parts(
            "id",
            Some("$err"),
            "message",
            Some("m.text"),
            None,
            Some("@agent_krishna:id.agentpod.dev"),
            None,
            None,
            false,
            Some("This agent reported an error: something"),
            None,
            None,
            None,
            Some(1_700_000_000_000),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        let row = TimelineRow::with_turn_error(dto, card);
        assert!(
            matches!(row.view, crate::item_view::ItemView::Bubble { .. }),
            "a malformed card must fall back to the message, got {:?}",
            row.view
        );
    }

    #[test]
    fn turn_error_from_raw_is_none_without_the_key_or_without_an_event() {
        assert_eq!(turn_error_from_raw(None), None);
        let plain: Raw<AnySyncTimelineEvent> = serde_json::from_str(
            r#"{
                "type": "m.room.message",
                "event_id": "$plain",
                "sender": "@alice:example.org",
                "origin_server_ts": 1700000000000,
                "content": { "msgtype": "m.text", "body": "hello" }
            }"#,
        )
        .unwrap();
        assert_eq!(turn_error_from_raw(Some(&plain)), None);
    }

    #[test]
    fn turn_error_from_raw_ignores_the_key_anywhere_but_content() {
        // The pre-filter is a text search; the card is still only read from
        // `content`, so mentioning the key in a body is not a card.
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_str(
            r#"{
                "type": "m.room.message",
                "event_id": "$mention",
                "sender": "@alice:example.org",
                "origin_server_ts": 1700000000000,
                "content": { "msgtype": "m.text", "body": "what is dev.agentpod.turn_error?" }
            }"#,
        )
        .unwrap();
        assert_eq!(turn_error_from_raw(Some(&raw)), None);
    }

    // `row_from_parts` for a voice reply: the raw-event half of
    // `crate::voice_reply`. The parse and the pairing are tested there; these
    // pin that the key is read off the hub's `m.audio` and rides on the row.

    fn hub_voice_reply(key: serde_json::Value, info_duration: bool) -> Raw<AnySyncTimelineEvent> {
        // Without a length anywhere: no `info.duration`, and no MSC1767
        // block, whose `duration` is required.
        let mut info = serde_json::json!({ "mimetype": "audio/ogg", "size": 48_213 });
        let mut block = serde_json::Value::Null;
        if info_duration {
            info["duration"] = 4_210.into();
            block = serde_json::json!({ "duration": 4_210, "waveform": [0, 512, 1024] });
        }
        let event = serde_json::json!({
            "type": "m.room.message",
            "event_id": "$voice",
            "sender": "@agent_scribe:id.agentpod.dev",
            "origin_server_ts": 1_700_000_000_000_u64,
            "content": {
                "msgtype": "m.audio",
                "body": "Voice message.ogg",
                "filename": "Voice message.ogg",
                "url": "mxc://hs/abc",
                "info": info,
                "org.matrix.msc3245.voice": {},
                "dev.agentpod.voice_reply": key,
            }
        });
        let mut event = event;
        if !block.is_null() {
            event["content"]["org.matrix.msc1767.audio"] = block;
        }
        serde_json::from_str(&event.to_string())
            .expect("hand-built raw sync timeline event JSON must deserialize")
    }

    fn voice_row(raw: &Raw<AnySyncTimelineEvent>) -> TimelineRow {
        let event = raw.deserialize().unwrap();
        let AnySyncTimelineEvent::MessageLike(
            matrix_sdk::ruma::events::AnySyncMessageLikeEvent::RoomMessage(
                matrix_sdk::ruma::events::room::message::SyncRoomMessageEvent::Original(original),
            ),
        ) = event
        else {
            panic!("a room message");
        };
        let msgtype = &original.content.msgtype;
        let mut dto = project_item_parts(
            "id",
            Some("$voice"),
            "message",
            Some(msgtype.msgtype()),
            None,
            Some("@agent_scribe:id.agentpod.dev"),
            None,
            None,
            false,
            Some(msgtype.body()),
            None,
            None,
            None,
            Some(1),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        dto.media = media_meta(msgtype);
        row_from_parts(
            dto,
            Some(raw),
            matrix_sdk::ruma::user_id!("@me:id.agentpod.dev"),
        )
    }

    /// A gate decision.v2 from `sender`, projected as the timeline does.
    fn gate_decision_row(sender: &str) -> crate::dto::TimelineRow {
        let content = serde_json::json!({
            "msgtype": "m.text",
            "body": "Approved",
            "schema_version": 1,
            "suite_event_type": crate::gate_v2::GATE_DECISION_V2_SUITE_TYPE,
            "gate_id": "gate_6e19",
            "option_id": "approve",
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$gate" }
        });
        let raw: Raw<AnySyncTimelineEvent> = Raw::new(&serde_json::json!({
            "type": "m.room.message",
            "event_id": "$answer",
            "sender": sender,
            "origin_server_ts": 1_700_000_000_000_u64,
            "content": content,
        }))
        .unwrap()
        .cast_unchecked();
        let dto = project_item_parts(
            "id",
            Some("$answer"),
            "message",
            Some("m.text"),
            None,
            Some(sender),
            None,
            None,
            false,
            Some("Approved"),
            None,
            None,
            None,
            Some(1),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        );
        row_from_parts(
            dto,
            Some(&raw),
            matrix_sdk::ruma::user_id!("@me:id.agentpod.dev"),
        )
    }

    #[test]
    fn the_readers_own_gate_decision_rides_on_its_row_and_nobody_elses_does() {
        let mine = gate_decision_row("@me:id.agentpod.dev");
        assert_eq!(
            mine.item.detail.as_deref(),
            Some(crate::gate_v2::GATE_DECISION_V2_SUITE_TYPE)
        );
        let payload = &mine.item.custom_payload.as_ref().expect("carried").0;
        assert_eq!(payload["gate_id"], "gate_6e19");
        assert_eq!(payload["option_id"], "approve");
        // Still drawn as the sentence it is.
        assert!(matches!(
            mine.view,
            crate::item_view::ItemView::Bubble { .. }
        ));

        let theirs = gate_decision_row("@other:id.agentpod.dev");
        assert_eq!(theirs.item.detail, None);
        assert!(theirs.item.custom_payload.is_none());
    }

    #[test]
    fn a_voice_reply_carries_the_text_it_speaks_and_draws_as_a_voice_note() {
        let raw = hub_voice_reply(
            serde_json::json!({
                "schema_version": 1, "text_event_id": "$text", "voice": "bf_emma", "seconds": 4
            }),
            true,
        );
        let row = voice_row(&raw);
        let link = row
            .voice_reply
            .as_ref()
            .expect("the hub's key must be read");
        assert_eq!(link.text_event_id, "$text");
        assert_eq!(link.voice, "bf_emma");
        // Alone, it is the voice note it is; pairing is the timeline's call.
        let crate::item_view::ItemView::Audio { audio, .. } = &row.view else {
            panic!("expected a voice note, got {:?}", row.view);
        };
        assert!(audio.is_voice);
        assert_eq!(
            audio.duration_ms,
            Some(4_210),
            "the event's own length wins"
        );
    }

    #[test]
    fn a_voice_reply_whose_note_lost_its_length_takes_the_hubs_seconds() {
        let raw = hub_voice_reply(
            serde_json::json!({
                "schema_version": 1, "text_event_id": "$text", "voice": "bf_emma", "seconds": 4
            }),
            false,
        );
        let crate::item_view::ItemView::Audio { audio, .. } = voice_row(&raw).view else {
            panic!("expected a voice note");
        };
        assert_eq!(audio.duration_ms, Some(4_000));
        assert_eq!(audio.length_label.as_deref(), Some("0:04"));
    }

    #[test]
    fn a_malformed_voice_reply_is_an_ordinary_voice_note() {
        let raw = hub_voice_reply(
            serde_json::json!({ "schema_version": 0, "text_event_id": "$text", "voice": "bf_emma" }),
            false,
        );
        let row = voice_row(&raw);
        assert_eq!(row.voice_reply, None);
        let crate::item_view::ItemView::Audio { audio, .. } = &row.view else {
            panic!("expected a voice note");
        };
        assert_eq!(audio.duration_ms, None, "no key, no borrowed length");
    }

    #[test]
    fn a_voice_reply_is_left_off_the_desktops_json_when_absent() {
        let row = minimal_dto("$plain");
        let json = serde_json::to_value(&row).unwrap();
        assert!(json.get("voiceReply").is_none());
        assert!(json["view"].get("voice").is_none());
    }

    // `voice_transcript_from_raw`: the raw-event half of the transcript. The
    // parsing is tested in `crate::voice_transcript`; these pin that the key
    // is found where the hub puts it — on a notice that replies to the note —
    // and that every miss is `None`.

    fn hub_transcript(transcript: serde_json::Value) -> Raw<AnySyncTimelineEvent> {
        let event = serde_json::json!({
            "type": "m.room.message",
            "event_id": "$transcript",
            "sender": "@agentpod:id.agentpod.dev",
            "origin_server_ts": 1_700_000_000_000_u64,
            "content": {
                "msgtype": "m.notice",
                "body": "Transcript: कल सुबह दस बजे टीम की बैठक है",
                "m.relates_to": { "m.in_reply_to": { "event_id": "$note" } },
                "dev.agentpod.voice_transcript": transcript,
            }
        });
        serde_json::from_str(&event.to_string())
            .expect("hand-built raw sync timeline event JSON must deserialize")
    }

    fn transcript_notice(reply_to: Option<ReplyToDto>, is_own: bool) -> TimelineItemDto {
        project_item_parts(
            "id",
            Some("$transcript"),
            "message",
            Some("m.notice"),
            None,
            Some("@agentpod:id.agentpod.dev"),
            None,
            None,
            false,
            Some("Transcript: कल सुबह दस बजे टीम की बैठक है"),
            None,
            None,
            None,
            Some(1_700_000_000_000),
            is_own,
            None,
            reply_to,
            false,
            Vec::new(),
            Vec::new(),
        )
    }

    fn note_by(sender: &str) -> ReplyToDto {
        ReplyToDto {
            event_id: "$note".into(),
            available: true,
            sender: Some(sender.into()),
            sender_display_name: None,
            excerpt: None,
            label: Some("Audio".into()),
        }
    }

    #[test]
    fn voice_transcript_from_raw_reads_the_transcript_off_the_hubs_notice() {
        let raw = hub_transcript(serde_json::json!({
            "schema_version": 1,
            "text": "कल सुबह दस बजे टीम की बैठक है",
            "language": "hi",
            "seconds": 4,
        }));
        let transcript =
            voice_transcript_from_raw(Some(&raw)).expect("the hub's transcript must be found");
        assert_eq!(transcript.text, "कल सुबह दस बजे टीम की बैठक है");
        assert_eq!(transcript.caption, "Transcript · hi · 0:04");
    }

    #[test]
    fn voice_transcript_from_raw_is_none_for_a_malformed_key_and_the_row_stays_a_notice() {
        let raw = hub_transcript(serde_json::json!({ "schema_version": 0, "text": "hi" }));
        let transcript = voice_transcript_from_raw(Some(&raw));
        assert_eq!(transcript, None);
        let row = TimelineRow::with_voice_transcript(
            transcript_notice(Some(note_by("@me:x.org")), false),
            transcript,
            "@me:x.org",
        );
        assert!(
            matches!(row.view, crate::item_view::ItemView::System { .. }),
            "a malformed transcript must fall back to the one-line notice, got {:?}",
            row.view
        );
    }

    #[test]
    fn voice_transcript_from_raw_is_none_without_the_key_or_without_an_event() {
        assert_eq!(voice_transcript_from_raw(None), None);
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_str(
            r#"{
                "type": "m.room.message",
                "event_id": "$mention",
                "sender": "@alice:example.org",
                "origin_server_ts": 1700000000000,
                "content": { "msgtype": "m.notice", "body": "see dev.agentpod.voice_transcript" }
            }"#,
        )
        .unwrap();
        assert_eq!(voice_transcript_from_raw(Some(&raw)), None);
    }

    #[test]
    fn a_transcript_is_drawn_on_the_side_of_the_note_it_replies_to() {
        let raw = hub_transcript(serde_json::json!({ "schema_version": 1, "text": "hello" }));
        let transcript = voice_transcript_from_raw(Some(&raw));
        let side = |reply_to: Option<ReplyToDto>, is_own: bool| {
            let row = TimelineRow::with_voice_transcript(
                transcript_notice(reply_to, is_own),
                transcript.clone(),
                "@me:x.org",
            );
            match row.view {
                crate::item_view::ItemView::VoiceTranscript { on_own_note, .. } => on_own_note,
                other => panic!("expected a transcript, got {other:?}"),
            }
        };
        // Under my note, though an agent posted it.
        assert!(side(Some(note_by("@me:x.org")), false));
        // Under someone else's note.
        assert!(!side(Some(note_by("@alice:x.org")), false));
        // The note never loaded, or it is no reply at all: the notice's own
        // side stands in.
        let mut unloaded = note_by("@me:x.org");
        unloaded.available = false;
        unloaded.sender = None;
        assert!(!side(Some(unloaded.clone()), false));
        assert!(side(Some(unloaded), true));
        assert!(!side(None, false));
    }

    #[test]
    fn custom_message_payload_is_none_and_none_for_a_local_echo() {
        // `EventTimelineItem::original_json()` is `None` for a local echo
        // (`EventTimelineItemKind::Local`) — see this function's doc comment.
        assert_eq!(custom_message_payload(None), (None, None));
    }

    #[test]
    fn custom_message_payload_extracts_content_and_body_from_raw_event_json() {
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_str(
            r#"{
                "type": "dev.supermessage.demo.note.v1",
                "event_id": "$e1",
                "sender": "@alice:example.org",
                "origin_server_ts": 1700000000000,
                "content": {
                    "schema_version": 1,
                    "title": "Deployed to staging",
                    "body": "Card: Deployed to staging"
                }
            }"#,
        )
        .expect("hand-built raw sync timeline event JSON must deserialize");

        let (payload, body) = custom_message_payload(Some(&raw));
        assert_eq!(body.as_deref(), Some("Card: Deployed to staging"));
        let payload = payload.expect("a small payload must be carried");
        assert_eq!(payload["title"], "Deployed to staging");
        assert_eq!(payload["schema_version"], 1);
    }

    #[test]
    fn custom_message_payload_drops_an_oversized_payload_but_keeps_the_body() {
        let huge = "x".repeat(CUSTOM_PAYLOAD_MAX_BYTES + 1000);
        let json = serde_json::json!({
            "type": "dev.supermessage.demo.note.v1",
            "event_id": "$e2",
            "sender": "@alice:example.org",
            "origin_server_ts": 1_700_000_000_000_u64,
            "content": {
                "schema_version": 1,
                "title": huge,
                "body": "fallback text"
            }
        })
        .to_string();
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_str(&json)
            .expect("hand-built raw sync timeline event JSON must deserialize");

        let (payload, body) = custom_message_payload(Some(&raw));
        assert!(payload.is_none(), "an oversized payload must be dropped");
        assert_eq!(body.as_deref(), Some("fallback text"));
    }

    #[test]
    fn custom_message_payload_is_none_and_none_when_content_is_missing() {
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_str(
            r#"{
                "type": "dev.supermessage.demo.note.v1",
                "event_id": "$e3",
                "sender": "@alice:example.org",
                "origin_server_ts": 1700000000000
            }"#,
        )
        .expect("hand-built raw sync timeline event JSON must deserialize");

        assert_eq!(custom_message_payload(Some(&raw)), (None, None));
    }

    #[test]
    fn formatted_html_body_is_none_for_a_plain_text_message() {
        assert!(formatted_html_body(&MessageType::text_plain("hello")).is_none());
    }

    #[test]
    fn formatted_html_body_is_none_for_a_msgtype_that_never_carries_one() {
        // `m.image` (and every other non-text/notice/emote msgtype) has no
        // `formatted` field at all in ruma's model.
        let msgtype = MessageType::new(
            "m.image",
            "cat.png".into(),
            serde_json::json!({ "url": "mxc://example.org/abc" })
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap();
        assert!(formatted_html_body(&msgtype).is_none());
    }

    #[test]
    fn formatted_html_body_projects_an_html_formatted_text_message() {
        let msgtype = MessageType::text_html("plain fallback", "<p>rich <strong>text</strong></p>");
        let html = formatted_html_body(&msgtype).expect("m.text with an HTML formatted body");
        assert!(html.contains("<strong>text</strong>"));
    }

    #[test]
    fn formatted_html_body_projects_html_formatted_notice_messages_too() {
        assert!(formatted_html_body(&MessageType::notice_html("n", "<p>n</p>")).is_some());
    }

    #[test]
    fn formatted_html_body_is_none_for_an_emote_even_with_an_html_formatted_body() {
        // `Timeline.svelte`'s emote view never renders `formattedBody` (see
        // this function's doc comment) — computing one here would be dead
        // weight, so `m.emote` is deliberately excluded from the match even
        // though ruma's model lets it carry a `formatted` field.
        assert!(formatted_html_body(&MessageType::emote_html("e", "<p>e</p>")).is_none());
    }

    #[test]
    fn formatted_html_body_is_none_when_format_is_not_the_html_one() {
        use matrix_sdk::ruma::events::room::message::TextMessageEventContent;

        let mut content = TextMessageEventContent::plain("plain fallback");
        content.formatted = Some(FormattedBody {
            // The spec defines exactly one format, `org.matrix.custom.html`;
            // this is deliberately something else, simulating a value this
            // build doesn't understand.
            format: MessageFormat::from("some.other.format"),
            body: "<p>should not be projected</p>".into(),
        });
        assert!(formatted_html_body(&MessageType::Text(content)).is_none());
    }

    // `media_meta`/`message_media_source`: pure extraction from an SDK
    // `MessageType`, constructible in a test without a live homeserver or
    // synced timeline (unlike `classify_content`, whose inputs are
    // crate-private in `matrix-sdk-ui` — see that test module comment
    // above).

    #[test]
    fn media_meta_is_none_for_a_plain_text_message() {
        assert!(media_meta(&MessageType::text_plain("hello")).is_none());
    }

    #[test]
    fn media_meta_projects_an_image_messages_dimensions_mimetype_and_size() {
        use matrix_sdk::ruma::events::room::message::ImageMessageEventContent;
        use matrix_sdk::ruma::events::room::ImageInfo;
        use matrix_sdk::ruma::OwnedMxcUri;

        let mut info = ImageInfo::new();
        info.width = Some(UInt::from(800u32));
        info.height = Some(UInt::from(600u32));
        info.mimetype = Some("image/png".to_string());
        info.size = Some(UInt::from(123_456u32));

        let content = ImageMessageEventContent::plain(
            "cat.png".to_string(),
            OwnedMxcUri::from("mxc://example.org/abc"),
        )
        .info(Box::new(info));

        let meta =
            media_meta(&MessageType::Image(content)).expect("m.image must project media metadata");
        assert_eq!(meta.filename, "cat.png");
        assert_eq!(meta.mimetype.as_deref(), Some("image/png"));
        assert_eq!(meta.size, Some(123_456));
        assert_eq!(meta.width, Some(800));
        assert_eq!(meta.height, Some(600));
    }

    #[test]
    fn media_meta_projects_a_file_messages_filename_without_dimensions() {
        use matrix_sdk::ruma::events::room::message::{FileInfo, FileMessageEventContent};
        use matrix_sdk::ruma::OwnedMxcUri;

        let mut info = FileInfo::new();
        info.mimetype = Some("application/pdf".to_string());
        info.size = Some(UInt::from(9_000u32));

        let content = FileMessageEventContent::plain(
            "report.pdf".to_string(),
            OwnedMxcUri::from("mxc://example.org/def"),
        )
        .info(Box::new(info));

        let meta =
            media_meta(&MessageType::File(content)).expect("m.file must project media metadata");
        assert_eq!(meta.filename, "report.pdf");
        assert_eq!(meta.mimetype.as_deref(), Some("application/pdf"));
        assert_eq!(meta.size, Some(9_000));
        assert!(
            meta.width.is_none(),
            "a file message has no ImageInfo to derive dimensions from"
        );
        assert!(meta.height.is_none());
    }

    #[test]
    fn media_meta_falls_back_to_body_when_no_filename_field_is_set() {
        // `filename()` (see each content type's doc comment) falls back to
        // `body` when the event carries no separate `filename` field — the
        // common case, since `filename` only diverges from `body` when the
        // message also has a caption.
        use matrix_sdk::ruma::events::room::message::AudioMessageEventContent;
        use matrix_sdk::ruma::OwnedMxcUri;

        let content = AudioMessageEventContent::plain(
            "voice-note.ogg".to_string(),
            OwnedMxcUri::from("mxc://example.org/ghi"),
        );
        let meta =
            media_meta(&MessageType::Audio(content)).expect("m.audio must project media metadata");
        assert_eq!(meta.filename, "voice-note.ogg");
    }

    #[test]
    fn media_filename_takes_the_last_path_component_a_sender_supplied() {
        use matrix_sdk::ruma::events::room::message::FileMessageEventContent;
        use matrix_sdk::ruma::events::room::MediaSource;
        use matrix_sdk::ruma::OwnedMxcUri;

        let named = |name: &str| {
            let mut content = FileMessageEventContent::new(
                name.to_string(),
                MediaSource::Plain(OwnedMxcUri::from("mxc://x.org/a")),
            );
            content.filename = Some(name.to_string());
            media_filename(&MessageType::File(content))
        };

        // A name is not a path, and the sender chose this string. Suggesting
        // it verbatim would aim the save dialog somewhere the reader did not.
        assert_eq!(named("../../etc/passwd"), "passwd");
        assert_eq!(named("/tmp/evil.sh"), "evil.sh");
        assert_eq!(named("notes.md"), "notes.md");
    }

    #[test]
    fn media_filename_falls_back_rather_than_offering_an_empty_name() {
        use matrix_sdk::ruma::events::room::message::FileMessageEventContent;
        use matrix_sdk::ruma::events::room::MediaSource;
        use matrix_sdk::ruma::OwnedMxcUri;

        // A save dialog with an empty name is one nobody can complete.
        let mut content = FileMessageEventContent::new(
            String::new(),
            MediaSource::Plain(OwnedMxcUri::from("mxc://x.org/a")),
        );
        content.filename = Some("   ".to_string());
        assert_eq!(media_filename(&MessageType::File(content)), "download");
    }

    #[test]
    fn message_media_source_extracts_the_source_for_media_msgtypes_and_none_otherwise() {
        use matrix_sdk::ruma::events::room::message::ImageMessageEventContent;
        use matrix_sdk::ruma::OwnedMxcUri;

        let content = ImageMessageEventContent::plain(
            "cat.png".to_string(),
            OwnedMxcUri::from("mxc://example.org/abc"),
        );
        let source = message_media_source(&MessageType::Image(content))
            .expect("m.image must carry a MediaSource");
        match source {
            MediaSource::Plain(uri) => assert_eq!(uri.to_string(), "mxc://example.org/abc"),
            MediaSource::Encrypted(_) => panic!("expected a plain source, not an encrypted one"),
        }

        assert!(message_media_source(&MessageType::text_plain("hi")).is_none());
    }

    #[test]
    fn harden_formatted_body_drops_img_elements_entirely() {
        // Even a spec-compliant `mxc://` src (which ruma's own scheme check
        // is *supposed* to require, though see this function's doc comment
        // for why that check isn't reliable) is dropped: the webview can't
        // load `mxc://` either way, so this app drops `<img>` outright
        // rather than rendering a permanently-broken image.
        let out = harden_formatted_body(
            r#"<p>before<img src="mxc://example.org/abc" alt="cat">after</p>"#,
        );
        assert!(!out.contains("<img"), "expected no <img> in {out:?}");
    }

    #[test]
    fn harden_formatted_body_drops_mx_reply_elements() {
        let out = harden_formatted_body(
            r#"<mx-reply><blockquote><a href="https://matrix.to/#/@victim:example.org">@victim</a><br>fabricated quote</blockquote></mx-reply>real reply text"#,
        );
        assert!(
            !out.contains("mx-reply"),
            "expected mx-reply removed from {out:?}"
        );
        assert!(
            !out.contains("fabricated quote"),
            "expected mx-reply's *content* removed too (it's `remove_elements`, not \
             `ignore_elements`) from {out:?}"
        );
        assert!(
            out.contains("real reply text"),
            "expected content outside mx-reply preserved in {out:?}"
        );
    }

    #[test]
    fn harden_formatted_body_caps_nesting_depth() {
        // Each repeated `<blockquote>` adds exactly one level of nesting
        // (unlike, say, a `<ul><li>` pair, which would add two per
        // repeat), so the innermost content sits at depth `repeats - 1` —
        // the outermost `<blockquote>` is a top-level child, at depth 0.
        // `MAX_ELEMENT_DEPTH` repeats therefore lands the innermost `x`
        // exactly one level *under* the cap (depth `MAX_ELEMENT_DEPTH -
        // 1`, since a node is removed once its own depth `>=
        // MAX_ELEMENT_DEPTH`) — the tightest boundary this can assert
        // without being one off in either direction. Doubling the repeat
        // count pushes it well past the cap. Mirrors the review's
        // 100-nested-`<blockquote>` finding against ruma's own default
        // depth of 100, just at this app's much lower cap.
        let shallow = format!(
            "{}x{}",
            "<blockquote>".repeat(MAX_ELEMENT_DEPTH as usize),
            "</blockquote>".repeat(MAX_ELEMENT_DEPTH as usize)
        );
        let shallow_out = harden_formatted_body(&shallow);
        assert!(
            shallow_out.contains('x'),
            "expected content within the depth cap preserved in {shallow_out:?}"
        );

        let deep = format!(
            "{}x{}",
            "<blockquote>".repeat((MAX_ELEMENT_DEPTH * 2) as usize),
            "</blockquote>".repeat((MAX_ELEMENT_DEPTH * 2) as usize)
        );
        let deep_out = harden_formatted_body(&deep);
        assert!(
            !deep_out.contains('x'),
            "expected content past the depth cap removed from {deep_out:?}"
        );
    }

    #[test]
    fn harden_formatted_body_keeps_links_on_the_allowed_scheme_list() {
        for scheme_href in [
            "https://example.org/x",
            "http://example.org/x",
            "mailto:a@example.org",
        ] {
            let out = harden_formatted_body(&format!(r#"<a href="{scheme_href}">link</a>"#));
            assert!(
                out.contains(&format!(r#"href="{scheme_href}""#)),
                "expected {scheme_href} preserved in {out:?}"
            );
        }
    }

    #[test]
    fn harden_formatted_body_unwraps_links_outside_the_allowed_scheme_list() {
        // `ftp:`/`magnet:` are schemes ruma's own Compat sanitiser would
        // still allow (see this function's doc comment) but this app
        // narrows away, since nothing here opens either. `javascript:`
        // shouldn't reach this function at all (ruma's earlier pass already
        // strips it), but is included as a second layer of proof that a
        // disallowed scheme never survives with its anchor intact.
        for href in [
            "ftp://example.org/file",
            "magnet:?xt=urn:btih:abc",
            "javascript:alert(1)",
        ] {
            let out = harden_formatted_body(&format!(r#"<a href="{href}">click me</a>"#));
            assert!(
                !out.contains("<a "),
                "expected the anchor removed from {out:?}"
            );
            assert!(
                out.contains("click me"),
                "expected the link text preserved in {out:?}"
            );
        }
    }

    #[test]
    fn harden_formatted_body_preserves_ordinary_rich_text_formatting() {
        let out = harden_formatted_body(
            "<p>Fresh login URL:</p><p><strong>https://login.example.org/a/1</strong></p><pre><code>fn main() {}</code></pre>",
        );
        assert!(out.contains("<strong>https://login.example.org/a/1</strong>"));
        assert!(out.contains("<pre>"));
        assert!(out.contains("<code>"));
    }

    // The tests below run the *composed* pipeline — ruma's own
    // `HtmlSanitizerMode::Compat` pass (via `MessageType::sanitize`, called
    // exactly as `matrix_sdk_ui::timeline::Message::from_event` calls it),
    // then `formatted_html_body`/`harden_formatted_body` — rather than
    // handing already-hardened or hand-written "clean" input to
    // `harden_formatted_body` alone. That distinction is load-bearing: a
    // test of `harden_formatted_body` in isolation, fed input that was
    // never actually run through ruma's own (buggy) scheme check first,
    // cannot exercise — and so cannot catch a regression in — the exact
    // interaction `harden_formatted_body`'s doc comment depends on (that
    // ruma's own pass has already stripped `class` etc. from `<a>`/`<img>`
    // by the time this app's own pass runs, and that this app's pass does
    // not itself depend on ruma's scheme check having worked).

    #[test]
    fn composed_pipeline_removes_a_javascript_href_ruma_alone_lets_through() {
        // `<a class="x" href="javascript:...">`: `class` sorts before
        // `href` in ruma's `BTreeSet<Attribute>` iteration order, which
        // trips the early-return bug in `clean_node`'s scheme-checking loop
        // (`ruma-html-0.8.0/src/sanitizer_config/clean.rs`) and skips the
        // scheme check for `href` entirely — ruma's `HtmlSanitizerMode::Compat`
        // pass alone leaves `href="javascript:alert(1)"` completely intact
        // (only `class`, which *is* on a working code path, gets stripped).
        let mut msgtype = MessageType::text_html(
            "plain",
            r#"<a class="x" href="javascript:alert(1)">click</a>"#,
        );
        msgtype.sanitize(HtmlSanitizerMode::Compat, RemoveReplyFallback::Yes);

        let html = formatted_html_body(&msgtype).expect("m.text with an HTML formatted body");
        assert!(
            !html.contains("javascript:"),
            "expected the javascript: scheme removed from {html:?}"
        );
        assert!(
            !html.contains("<a "),
            "expected the anchor unwrapped (not just its href stripped) in {html:?}"
        );
        assert!(
            html.contains("click"),
            "expected the link text preserved in {html:?}"
        );
    }

    #[test]
    fn composed_pipeline_removes_a_remote_img_src_ruma_alone_lets_through() {
        // Same bug, same shape: `alt` sorts before `src` on `<img>`, so
        // ruma's `HtmlSanitizerMode::Compat` pass alone leaves a remote
        // (non-`mxc://`) `src` completely intact — a tracking beacon.
        let mut msgtype = MessageType::text_html(
            "plain",
            r#"<img alt="a" src="https://evil.example/beacon.png">"#,
        );
        msgtype.sanitize(HtmlSanitizerMode::Compat, RemoveReplyFallback::Yes);

        let html = formatted_html_body(&msgtype).expect("m.text with an HTML formatted body");
        assert!(
            !html.contains("<img"),
            "expected <img> removed from {html:?}"
        );
        assert!(
            !html.contains("evil.example"),
            "expected the remote src gone entirely from {html:?}"
        );
    }

    #[test]
    fn composed_pipeline_strips_script_handlers_style_and_srcdoc_end_to_end() {
        let mut msgtype = MessageType::text_html(
            "plain",
            r#"<p onclick="alert(1)" style="color:red">hi<script>alert(2)</script></p><iframe srcdoc="<script>alert(3)</script>"></iframe>"#,
        );
        msgtype.sanitize(HtmlSanitizerMode::Compat, RemoveReplyFallback::Yes);

        let html = formatted_html_body(&msgtype).expect("m.text with an HTML formatted body");
        assert!(
            !html.contains("<script"),
            "expected <script> removed from {html:?}"
        );
        assert!(
            !html.contains("onclick"),
            "expected the onclick handler removed from {html:?}"
        );
        assert!(
            !html.contains("style="),
            "expected the style attribute removed from {html:?}"
        );
        assert!(
            !html.contains("<iframe"),
            "expected <iframe> removed from {html:?}"
        );
        assert!(
            !html.contains("srcdoc"),
            "expected srcdoc removed from {html:?}"
        );
        assert!(
            html.contains("hi"),
            "expected the safe text content preserved in {html:?}"
        );
    }

    #[test]
    fn membership_change_names_are_mapped_to_the_wire_vocabulary() {
        assert_eq!(membership_change_name(None), "unknown");
        assert_eq!(membership_change_name(Some(MembershipChange::None)), "none");
        assert_eq!(
            membership_change_name(Some(MembershipChange::Error)),
            "error"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::Joined)),
            "joined"
        );
        assert_eq!(membership_change_name(Some(MembershipChange::Left)), "left");
        assert_eq!(
            membership_change_name(Some(MembershipChange::Banned)),
            "banned"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::Unbanned)),
            "unbanned"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::Kicked)),
            "kicked"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::Invited)),
            "invited"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::KickedAndBanned)),
            "kickedAndBanned"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::InvitationAccepted)),
            "invitationAccepted"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::InvitationRejected)),
            "invitationRejected"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::InvitationRevoked)),
            "invitationRevoked"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::Knocked)),
            "knocked"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::KnockAccepted)),
            "knockAccepted"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::KnockRetracted)),
            "knockRetracted"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::KnockDenied)),
            "knockDenied"
        );
        assert_eq!(
            membership_change_name(Some(MembershipChange::NotImplemented)),
            "notImplemented"
        );
    }

    #[test]
    fn send_state_names_are_mapped_to_the_wire_vocabulary() {
        assert_eq!(
            send_state_name(&EventSendState::NotSentYet { progress: None }),
            crate::dto::DeliveryState::NotSentYet
        );
        assert_eq!(
            send_state_name(&EventSendState::Sent {
                event_id: <&matrix_sdk::ruma::EventId>::try_from("$abc:example.org")
                    .unwrap()
                    .to_owned(),
            }),
            crate::dto::DeliveryState::Sent
        );
        // `SendingFailed`'s wire mapping only depends on the variant, not
        // the error payload, so any `matrix_sdk::Error` value nothing else
        // in this crate can construct more directly will do — an IO error
        // is the simplest one with a public constructor.
        let error = Arc::new(matrix_sdk::Error::Io(std::io::Error::other("boom")));
        assert_eq!(
            send_state_name(&EventSendState::SendingFailed {
                error,
                is_recoverable: false
            }),
            crate::dto::DeliveryState::SendingFailed
        );
    }

    // `should_reseed`: pure over `(before, after, reseed_attempts)`, so it's
    // exercised directly here rather than through a live subscription — see
    // its own doc comment for why that's the only way to test this decision
    // at all (`matrix_sdk_ui::Timeline`/`eyeball_im::VectorDiff` have no
    // test-friendly constructor).

    #[test]
    fn should_reseed_fires_when_a_nonempty_list_becomes_empty() {
        assert!(should_reseed(20, 0, 0));
    }

    #[test]
    fn should_reseed_does_not_fire_when_the_list_stays_nonempty() {
        // Covers the "the SDK repopulated within the same batch" case: the
        // final post-batch length is what matters, not whether some op
        // partway through the batch happened to zero it out.
        assert!(!should_reseed(20, 1, 0));
    }

    #[test]
    fn should_reseed_does_not_fire_on_the_very_first_fold() {
        // `before == 0` covers both "nothing has been seeded yet" and "this
        // room is genuinely empty" — neither is a loss of anything to
        // recover.
        assert!(!should_reseed(0, 0, 0));
    }

    #[test]
    fn should_reseed_does_not_loop_forever_against_a_genuinely_empty_room() {
        // A room that starts (and stays) empty only ever folds `0 -> 0`
        // batches after its first seed — never `>0 -> 0` — so it can never
        // trigger a second time regardless of `reseed_attempts`, without
        // needing the attempts bound to intervene at all.
        for attempts in 0..10 {
            assert!(!should_reseed(0, 0, attempts));
        }
    }

    #[test]
    fn should_reseed_is_bounded_by_max_reseed_attempts() {
        // A room that keeps re-triggering a genuine non-empty-to-empty
        // transition (e.g. repeated gappy syncs) is allowed to recover up to
        // the bound, then stops — this is what actually prevents an
        // infinite loop for *that* failure shape (the empty-room case above
        // never reaches this bound in the first place).
        for attempts in 0..MAX_RESEED_ATTEMPTS {
            assert!(
                should_reseed(5, 0, attempts),
                "expected attempt {attempts} (below the cap of {MAX_RESEED_ATTEMPTS}) to still trigger"
            );
        }
        assert!(
            !should_reseed(5, 0, MAX_RESEED_ATTEMPTS),
            "expected the cap itself to stop triggering"
        );
        assert!(
            !should_reseed(5, 0, MAX_RESEED_ATTEMPTS + 5),
            "expected well past the cap to stay stopped"
        );
    }

    // `decide_batch`/`coalesced_reset`: the coalescing mechanism itself —
    // pure, like `should_reseed` above, and exercised directly for the same
    // reason. These cover exactly the properties this fix exists to
    // guarantee (see this module's "Coalescing the recovery into one
    // visible transition" doc comment): the batch that would empty the
    // timeline is withheld rather than emitted, an ordinary batch passes
    // through unchanged, a genuinely empty (or failed) re-seed still
    // converges on an empty `Reset` rather than holding stale content, a
    // repopulated re-seed becomes exactly one `Reset` rather than a
    // `Clear` plus separate inserts, and the whole transition consumes
    // exactly one sequence number.

    /// A minimal `TimelineItemDto` for tests that only care about identity
    /// (via `id`), not any of the other ~15 fields `project_item_parts`
    /// takes.
    /// A row, not a bare DTO: the timeline's ops carry rows now, and a helper
    /// that returned the DTO alone would force every call site to wrap it.
    fn minimal_dto(id: &str) -> TimelineRow {
        TimelineRow::new(minimal_item(id))
    }

    fn minimal_item(id: &str) -> TimelineItemDto {
        project_item_parts(
            id,
            Some(id),
            "message",
            Some("m.text"),
            None,
            None,
            None,
            None,
            false,
            None,
            None,
            None,
            None,
            None,
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        )
    }

    // `timeline_drift`: what makes a timeline count as built through the SDK's
    // build race (this module's "A timeline built while a sync lands").

    fn cache(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn a_timeline_holding_every_event_once_is_clean() {
        let rows = vec![minimal_dto("$a"), minimal_dto("$b")];
        assert!(timeline_drift(&rows, Some(&cache(&["$a", "$b", "$edit"]))).is_clean());
    }

    #[test]
    fn a_remote_event_held_twice_is_a_duplicate_named_once() {
        // The live shape: the whole racing batch appears twice.
        let rows = vec![
            minimal_dto("$a"),
            minimal_dto("$b"),
            minimal_dto("$a"),
            minimal_dto("$b"),
            minimal_dto("$a"),
        ];
        let drift = timeline_drift(&rows, None);
        assert_eq!(drift.duplicated, vec!["$a".to_string(), "$b".to_string()]);
        assert!(drift.unknown.is_empty());
    }

    #[test]
    fn a_row_the_event_cache_does_not_hold_is_unknown() {
        let rows = vec![minimal_dto("$a"), minimal_dto("$ghost")];
        let drift = timeline_drift(&rows, Some(&cache(&["$a"])));
        assert_eq!(drift.unknown, vec!["$ghost".to_string()]);
        assert!(drift.duplicated.is_empty());
    }

    #[test]
    fn without_the_cache_only_duplicates_count() {
        let rows = vec![minimal_dto("$a"), minimal_dto("$ghost")];
        assert!(timeline_drift(&rows, None).is_clean());
    }

    #[test]
    fn a_sent_local_echo_beside_its_remote_copy_is_not_a_duplicate() {
        // A sent echo carries its event id before the server's copy replaces
        // it, and it is not in the cache yet. Neither is corruption.
        let remote = minimal_dto("$own");
        let mut echo = minimal_dto("$own");
        echo.item.send_state = Some(crate::dto::DeliveryState::Sent);
        let mut unsent = minimal_dto("$unsent");
        unsent.item.send_state = Some(crate::dto::DeliveryState::Sent);
        let rows = vec![remote, echo, unsent];
        assert!(timeline_drift(&rows, Some(&cache(&["$own"]))).is_clean());
    }

    #[test]
    fn rows_without_an_event_id_are_skipped() {
        let mut divider = minimal_dto("divider-1");
        divider.item.event_id = None;
        let mut other = minimal_dto("divider-2");
        other.item.event_id = None;
        assert!(timeline_drift(&[divider, other], Some(&cache(&[]))).is_clean());
    }

    #[test]
    fn a_reset_that_comes_back_shorter_is_recovered_from_not_shown() {
        // The limited-sync unload, measured live on 2026-08-17: a room went
        // 16 -> 13 on a lone `Reset` and took five seconds to climb back.
        // Held and recovered, so the reader never sees the hole.
        let ops = vec![DiffOp::Reset {
            values: (0..13).map(|i| minimal_dto(&format!("$e{i}"))).collect(),
        }];

        assert_eq!(
            decide_batch(16, ops, 0, 0),
            BatchDecision::ReseedInstead(ReseedReason::Shrank)
        );
    }

    #[test]
    fn a_reset_that_grows_or_holds_the_list_is_an_ordinary_batch() {
        // A `Reset` is how the SDK says "here is the list now" — most of them
        // are not losing anything, and re-seeding on those would paginate the
        // room on every ordinary resync.
        let grew = vec![DiffOp::Reset {
            values: (0..20).map(|i| minimal_dto(&format!("$e{i}"))).collect(),
        }];
        assert!(matches!(
            decide_batch(16, grew, 0, 0),
            BatchDecision::Emit(_)
        ));

        let same = vec![DiffOp::Reset {
            values: (0..16).map(|i| minimal_dto(&format!("$e{i}"))).collect(),
        }];
        assert!(matches!(
            decide_batch(16, same, 0, 0),
            BatchDecision::Emit(_)
        ));
    }

    #[test]
    fn a_redaction_shrinks_the_list_without_triggering_a_re_seed() {
        // The reason `reset_shrank` keys on the op rather than the length,
        // unlike `should_reseed`: "fewer items" is ambiguous. Somebody deleting
        // a message must not paginate the room.
        let ops = vec![DiffOp::Remove { index: 2 }];

        assert!(matches!(
            decide_batch(16, ops, 0, 0),
            BatchDecision::Emit(_)
        ));
    }

    #[test]
    fn consecutive_limited_syncs_stop_being_recovered_at_the_cap() {
        // Loop protection: if pagination keeps achieving nothing, stop
        // withholding and let the shrink through rather than retry forever.
        let ops = vec![DiffOp::Reset {
            values: vec![minimal_dto("$only")],
        }];

        assert!(matches!(
            decide_batch(16, ops.clone(), 0, MAX_RESEED_ATTEMPTS),
            BatchDecision::Emit(_)
        ));
        assert_eq!(
            decide_batch(16, ops, 0, MAX_RESEED_ATTEMPTS - 1),
            BatchDecision::ReseedInstead(ReseedReason::Shrank)
        );
    }

    #[test]
    fn an_emptying_batch_still_reports_itself_as_emptied() {
        // The two triggers are bounded by different counters, so the reason
        // has to survive the decision — a limited sync must never spend the
        // emptied budget, or a genuinely emptied timeline would find it gone.
        assert_eq!(
            decide_batch(20, vec![DiffOp::Clear], 0, MAX_RESEED_ATTEMPTS),
            BatchDecision::ReseedInstead(ReseedReason::Emptied)
        );
    }

    #[test]
    fn decide_batch_holds_a_batch_that_would_empty_an_already_populated_list() {
        // The trigger from this module's doc comment: a non-empty
        // materialized list receiving a lone `Clear`.
        assert_eq!(
            decide_batch(20, vec![DiffOp::Clear], 0, 0),
            BatchDecision::ReseedInstead(ReseedReason::Emptied)
        );
    }

    // `RecoveryBudget` — the two counters that bound recovery, and *when they
    // refill*.
    //
    // The regression these guard was watched happening on 2026-08-17. One room,
    // one subscription, five minutes:
    //
    //   10:36:56  timeline emptied out ... attempt=1 max_attempts=3
    //   10:37:32  timeline emptied out ... attempt=2 max_attempts=3
    //   10:41:51  timeline emptied out ... attempt=3 max_attempts=3
    //
    // Every one of those recovered — the room was whole again seconds later,
    // and ordinary batches flowed in between. But `reseed_attempts` only ever
    // counted up, so the budget was spent by a sequence in which nothing had
    // gone wrong, and the *next* emptying was emitted raw: the reader's room
    // collapsed from 19834px of history to 1001px and the scroll position went
    // to 0. Reported as the view "scrolling from somewhere way up".

    #[test]
    fn an_ordinary_batch_refills_both_budgets() {
        let mut budget = RecoveryBudget::default();
        budget.on_recovery(ReseedReason::Emptied);
        budget.on_recovery(ReseedReason::Shrank);
        budget.on_progress();
        assert_eq!(budget, RecoveryBudget::default());
    }

    #[test]
    fn emptyings_that_each_recovered_never_exhaust_the_budget() {
        // The live sequence above, with the ordinary batches that flowed
        // between them. However many times this happens, the room is never
        // left to collapse.
        let mut budget = RecoveryBudget::default();
        for _ in 0..(MAX_RESEED_ATTEMPTS * 5) {
            assert!(
                should_reseed(20, 0, budget.reseed_attempts),
                "an emptying that follows a healthy batch must still be recoverable"
            );
            budget.on_recovery(ReseedReason::Emptied);
            budget.on_progress();
        }
        assert!(should_reseed(20, 0, budget.reseed_attempts));
    }

    #[test]
    fn consecutive_emptyings_that_achieve_nothing_still_stop() {
        // The other half: loop protection is what the budget is *for*, and
        // refilling on progress must not cost it. With no progress between
        // them, the bound holds exactly where it did before.
        let mut budget = RecoveryBudget::default();
        for _ in 0..MAX_RESEED_ATTEMPTS {
            assert!(should_reseed(20, 0, budget.reseed_attempts));
            budget.on_recovery(ReseedReason::Emptied);
        }
        assert!(!should_reseed(20, 0, budget.reseed_attempts));
    }

    #[test]
    fn a_limited_sync_never_spends_the_emptied_budget() {
        // The two counters stay independent, which is why `ReseedReason`
        // survives the decision at all.
        let mut budget = RecoveryBudget::default();
        for _ in 0..MAX_RESEED_ATTEMPTS {
            budget.on_recovery(ReseedReason::Shrank);
        }
        assert_eq!(budget.reseed_attempts, 0);
        assert!(should_reseed(20, 0, budget.reseed_attempts));
    }

    #[test]
    fn a_reseed_refetches_the_depth_the_reader_had() {
        // The bug this exists to kill: recovery re-seeded from one page, so a
        // reader who had paginated back through hundreds of events watched the
        // room collapse to the newest 30 and had to scroll it all back.
        // `before` is how deep the list was when it emptied; the re-seed keeps
        // paginating until it has at least that much again.
        assert!(super::restore_more_history(400, 30, 1, false));
        assert!(super::restore_more_history(400, 390, 11, false));

        // Once it has, showing it is the right move — more would be work the
        // reader did not ask for.
        assert!(!super::restore_more_history(400, 400, 3, false));
        assert!(!super::restore_more_history(400, 431, 3, false));
    }

    #[test]
    fn a_reseed_stops_at_the_start_of_the_room() {
        // A short room can never reach `before` if the events that made up
        // that length are gone (redacted, or a shrink that also dropped them).
        // `paginate_backwards` reporting the start is the authoritative "there
        // is nothing more", and it outranks the length target — without this
        // the loop would spend every page it has on a room with no history.
        assert!(!super::restore_more_history(400, 12, 1, true));
    }

    #[test]
    fn a_reseed_is_bounded_even_when_it_cannot_catch_up() {
        // The reader is waiting on this: the whole re-seed is coalesced into
        // one reset, so every page spent here is a page they spend looking at
        // a stale list. A room being appended to faster than we paginate would
        // otherwise never satisfy the target.
        assert!(!super::restore_more_history(
            10_000,
            30,
            super::MAX_RESTORE_PAGES,
            false
        ));
    }

    #[test]
    fn on_recovery_reports_the_attempt_number_it_just_spent() {
        // The number the log line prints, so "attempt=3 max_attempts=3" means
        // what a reader of the log thinks it means.
        let mut budget = RecoveryBudget::default();
        assert_eq!(budget.on_recovery(ReseedReason::Emptied), 1);
        assert_eq!(budget.on_recovery(ReseedReason::Emptied), 2);
        assert_eq!(budget.on_recovery(ReseedReason::Shrank), 1);
    }

    #[test]
    fn decide_batch_emits_an_ordinary_batch_unchanged() {
        let ops = vec![DiffOp::PushBack {
            value: minimal_dto("$new"),
        }];
        assert_eq!(decide_batch(3, ops.clone(), 0, 0), BatchDecision::Emit(ops));
    }

    #[test]
    fn decide_batch_emits_the_very_first_fold_even_though_it_stays_empty() {
        // Mirrors `should_reseed_does_not_fire_on_the_very_first_fold`: a
        // freshly-subscribed room's first (empty) batch is an ordinary
        // emit, not a hold.
        assert_eq!(
            decide_batch(0, Vec::new(), 0, 0),
            BatchDecision::Emit(Vec::new())
        );
    }

    #[test]
    fn decide_batch_falls_back_to_emitting_once_the_reseed_budget_is_spent() {
        // Mirrors `should_reseed_is_bounded_by_max_reseed_attempts`: past
        // the cap, `decide_batch` must not keep withholding batches forever
        // — it falls back to showing the bare `Clear` (the pre-coalescing
        // behaviour) rather than looping. This is what keeps
        // `MAX_RESEED_ATTEMPTS` meaningful in the coalesced shape: it still
        // bounds how many times the streaming task will ever call
        // `paginate_backwards`+`subscribe` for one subscription's lifetime.
        let ops = vec![DiffOp::Clear];
        assert_eq!(
            decide_batch(5, ops.clone(), MAX_RESEED_ATTEMPTS, 0),
            BatchDecision::Emit(ops)
        );
    }

    #[test]
    fn coalesced_reset_produces_a_single_reset_op_when_history_is_found() {
        // Never a `Clear` followed by separate inserts — the whole point of
        // coalescing.
        let a = minimal_dto("$a");
        let b = minimal_dto("$b");
        let ops = coalesced_reset(vec![a.clone(), b.clone()]);
        assert_eq!(ops, vec![DiffOp::Reset { values: vec![a, b] }]);
    }

    #[test]
    fn coalesced_reset_still_ends_empty_for_a_genuinely_empty_room() {
        // A room that really has nothing to show after re-seeding (the
        // timeline's actual start, or a real gap resolving to nothing
        // further) must not be left showing stale pre-clear content.
        assert_eq!(
            coalesced_reset(Vec::new()),
            vec![DiffOp::Reset { values: Vec::new() }]
        );
    }

    #[test]
    fn coalesced_reset_converges_regardless_of_why_fresh_items_is_what_it_is() {
        // The streaming task calls this with whatever `Timeline::subscribe`
        // returns *after* a re-seed attempt, whether that attempt's own
        // `paginate_backwards` call succeeded or failed — see this module's
        // doc comment for why re-subscribing unconditionally (rather than
        // branching on that `Result`) is what makes a failure converge on
        // the timeline's real state instead of holding stale content
        // forever. From this function's point of view, "a failed re-seed
        // that still found the last-persisted chunk" and "a successful
        // re-seed" are the same input shape: whatever real items came back.
        let dto = minimal_dto("$still-there");
        assert_eq!(
            coalesced_reset(vec![dto.clone()]),
            vec![DiffOp::Reset { values: vec![dto] }]
        );
    }

    #[test]
    fn coalesced_recovery_consumes_exactly_one_sequence_number_for_the_whole_transition() {
        let mut seq = SeqCounter::default();

        // An ordinary batch (e.g. the initial seeding `Reset`) gets its own
        // sequence number.
        let seq_for_seed = seq.next_seq();

        // A second ordinary batch — some real event before the gappy sync.
        let ordinary = decide_batch(
            20,
            vec![DiffOp::PushBack {
                value: minimal_dto("$x"),
            }],
            0,
            0,
        );
        assert!(matches!(ordinary, BatchDecision::Emit(_)));
        let seq_for_ordinary = seq.next_seq();

        // The gappy sync's `Clear` arrives: held, not emitted — so it must
        // not consume a sequence number of its own.
        let held = decide_batch(21, vec![DiffOp::Clear], 0, 0);
        assert_eq!(held, BatchDecision::ReseedInstead(ReseedReason::Emptied));

        // The re-seed resolves; its coalesced `Reset` is the very next
        // envelope, immediately after the last ordinary one — no gap, no
        // number spent on the held `Clear`.
        let reset_ops = coalesced_reset(vec![minimal_dto("$x")]);
        let seq_for_reset = seq.next_seq();

        assert_eq!(seq_for_seed, 1);
        assert_eq!(seq_for_ordinary, 2);
        assert_eq!(
            seq_for_reset, 3,
            "the whole clear-and-reseed transition must consume exactly one \
             sequence number, immediately after the last ordinary one"
        );
        assert_eq!(
            reset_ops.len(),
            1,
            "the coalesced transition must be exactly one op, not a Clear \
             followed by separate inserts"
        );
    }

    // `verify_room_focus`: pure over two already-extracted room id strings,
    // so — like `should_reseed` above — this is exercised directly rather
    // than through a live `FocusedTimeline`/`Mutex`/`Timeline`. This is the
    // mismatch path the room-scope fix exists to close: a command issued for
    // room A while room B is focused must fail with `CoreError::RoomChanged`
    // and, structurally (see `FocusedTimeline::active_timeline_for` and
    // every one of `send_text`/`send_reply`/`toggle_reaction`/
    // `paginate_back`'s `let timeline = self.active_timeline_for(room_id)?;`
    // guard), never reach the SDK call that would actually send/toggle/
    // paginate — an `Err` here returns before any `Timeline` is even handed
    // back to the caller.

    #[test]
    fn verify_room_focus_succeeds_when_the_requested_room_is_focused() {
        assert!(verify_room_focus("!a:x.org", "!a:x.org").is_ok());
    }

    #[test]
    fn verify_room_focus_fails_with_room_changed_when_a_different_room_is_focused() {
        // The scenario from the task brief: a command meant for room A
        // (`requested`) issued while room B (`focused`) is what's actually
        // installed — e.g. because a room switch resolved on the Rust side
        // while the command was in flight.
        let err = verify_room_focus("!a:x.org", "!b:x.org").unwrap_err();
        assert_eq!(err.kind(), "roomChanged");
        match err {
            CoreError::RoomChanged { requested, focused } => {
                assert_eq!(requested, "!a:x.org");
                assert_eq!(focused, "!b:x.org");
            }
            other => panic!("expected CoreError::RoomChanged, got {other:?}"),
        }
    }

    // `truncate_reply_excerpt`/`project_reply_to`/`project_reactions`: pure
    // over plain strings, so — like `should_reseed` above — these are
    // exercised directly rather than through a live timeline item.
    // `reply_to_dto`/`reaction_entries` (the SDK-facing adapters either one
    // feeds) aren't exercised directly, same reasoning as
    // `classify_content`'s test-module comment: `TimelineItemContent`,
    // `InReplyToDetails`'s embedded event, and `ReactionsByKeyBySender`'s
    // inner map are all crate-private to construct with real data outside a
    // live, synced timeline.

    #[test]
    fn truncate_reply_excerpt_leaves_a_short_body_untouched() {
        assert_eq!(truncate_reply_excerpt("hello there"), "hello there");
    }

    #[test]
    fn truncate_reply_excerpt_trims_surrounding_whitespace() {
        assert_eq!(truncate_reply_excerpt("  hello  "), "hello");
    }

    #[test]
    fn truncate_reply_excerpt_caps_a_long_body_with_an_ellipsis() {
        // A message right up against the spec's 64KiB event body limit must
        // not cross IPC anywhere near full size — this is the truncation
        // this app actually relies on, not a display-only line-clamp.
        let long_body = "x".repeat(64 * 1024);
        let excerpt = truncate_reply_excerpt(&long_body);
        assert_eq!(excerpt.chars().count(), REPLY_EXCERPT_MAX_CHARS + 1); // +1 for the ellipsis
        assert!(excerpt.ends_with('…'));
        assert!(
            excerpt.len() < 1024,
            "expected the excerpt to be a small fraction of 64KiB"
        );
    }

    #[test]
    fn truncate_reply_excerpt_does_not_split_a_multibyte_character() {
        // `REPLY_EXCERPT_MAX_CHARS` counts `char`s, not bytes, so a body made
        // entirely of multi-byte characters must still truncate cleanly
        // rather than panicking or producing invalid UTF-8 mid-character.
        let long_body = "é".repeat(500);
        let excerpt = truncate_reply_excerpt(&long_body);
        assert_eq!(excerpt.chars().count(), REPLY_EXCERPT_MAX_CHARS + 1);
        assert!(excerpt.ends_with('…'));
    }

    #[test]
    fn project_reply_to_projects_a_ready_parent_with_a_truncated_excerpt() {
        let long_body = "y".repeat(1000);
        let reply = project_reply_to(
            "$parent:example.org",
            true,
            Some("@alice:example.org"),
            Some("Alice"),
            Some(&long_body),
            None,
        );
        assert_eq!(reply.event_id, "$parent:example.org");
        assert!(reply.available);
        assert_eq!(reply.sender.as_deref(), Some("@alice:example.org"));
        assert_eq!(reply.sender_display_name.as_deref(), Some("Alice"));
        let excerpt = reply.excerpt.expect("a message parent has an excerpt");
        assert_eq!(excerpt.chars().count(), REPLY_EXCERPT_MAX_CHARS + 1);
        assert!(
            excerpt.len() < long_body.len(),
            "expected the excerpt truncated, not carried through whole"
        );
        assert!(
            reply.label.is_none(),
            "a message parent has an excerpt, so it needs no label"
        );
    }

    #[test]
    fn project_reply_to_projects_an_unavailable_parent_gracefully() {
        // Covers `Unavailable`/`Pending`/`Error` alike (see `reply_to_dto`'s
        // doc comment for why they're folded together) — this is the shape
        // the webview must render as "Original message unavailable", not an
        // empty quote or a spinner that never resolves.
        let reply = project_reply_to("$parent:example.org", false, None, None, None, None);
        assert_eq!(reply.event_id, "$parent:example.org");
        assert!(!reply.available);
        assert!(reply.sender.is_none());
        assert!(reply.sender_display_name.is_none());
        assert!(reply.excerpt.is_none());
        assert!(reply.label.is_none());
    }

    #[test]
    fn project_reply_to_has_no_excerpt_when_the_parent_has_no_body() {
        // A `Ready` parent that isn't a message (a redacted event, a
        // sticker, ...) still has a sender to show, just nothing to quote.
        let reply = project_reply_to(
            "$parent:example.org",
            true,
            Some("@bob:example.org"),
            None,
            None,
            None,
        );
        assert!(reply.available);
        assert!(reply.excerpt.is_none());
    }

    #[test]
    fn project_reply_to_carries_a_label_through_when_the_parent_has_no_body() {
        // The review fix: a `Ready` parent with nothing to quote now carries
        // *why* through as `label`, rather than rendering as a bare sender
        // name. `project_reply_to` itself just carries whatever label its
        // caller (`reply_to_dto`) computed — see `reply_parent_label`'s own
        // tests for the actual classification logic.
        let reply = project_reply_to(
            "$parent:example.org",
            true,
            Some("@bob:example.org"),
            None,
            None,
            Some("Message deleted"),
        );
        assert!(reply.available);
        assert!(reply.excerpt.is_none());
        assert_eq!(reply.label.as_deref(), Some("Message deleted"));
    }

    // Room-list previews. `collapse_whitespace`/`bound_preview_text`/
    // `media_preview_text`/`message_preview_text`/
    // `preview_from_classification` are pure over `&str` and ruma's
    // `MessageType`, both constructible here — the same split
    // `reply_parent_label` uses, and for the same reason: the SDK-facing
    // `latest_event_preview` takes a `TimelineItemContent`, which has no
    // public constructor outside a live synced timeline.

    /// [`message_preview_text`]'s text alone, dropping the `names_sender`
    /// flag — the two tests that are actually about that flag call the real
    /// function and assert on both halves.
    fn preview_text_of(msgtype: &MessageType, sender_name: &str) -> Option<String> {
        message_preview_text(msgtype, sender_name, false).map(|(text, _)| text)
    }

    fn image(body: &str, filename: Option<&str>) -> MessageType {
        let mut content =
            ImageMessageEventContent::plain(body.to_owned(), owned_mxc_uri!("mxc://x.org/img"));
        content.filename = filename.map(str::to_string);
        MessageType::Image(content)
    }

    #[test]
    fn collapse_whitespace_flattens_newlines_tabs_and_runs_of_spaces() {
        // The case this exists for: a multi-line body (an agent pasting a
        // stack trace) must not spend the preview's budget on indentation,
        // and must not reach the webview with newlines in a one-line row.
        assert_eq!(
            collapse_whitespace("deploy failed\n\n\tstack   trace"),
            "deploy failed stack trace"
        );
    }

    #[test]
    fn collapse_whitespace_trims_the_ends() {
        assert_eq!(collapse_whitespace("  hello  "), "hello");
    }

    #[test]
    fn collapse_whitespace_handles_unicode_whitespace_too() {
        // A non-breaking space and an ideographic space are whitespace to
        // `split_whitespace`; a byte-wise `\n`/`\t`/`' '` replacement would
        // leave both intact and let a sender smuggle a wide blank run into
        // the roster.
        assert_eq!(collapse_whitespace("a\u{00a0}\u{3000}b"), "a b");
    }

    #[test]
    fn bound_preview_text_leaves_a_short_body_untouched() {
        assert_eq!(bound_preview_text("ship it").as_deref(), Some("ship it"));
    }

    #[test]
    fn bound_preview_text_collapses_before_bounding() {
        assert_eq!(
            bound_preview_text(" one\ntwo\tthree ").as_deref(),
            Some("one two three")
        );
    }

    #[test]
    fn bound_preview_text_caps_a_long_body_with_an_ellipsis() {
        // A message right up against the spec's 64KiB event limit must not
        // cross IPC anywhere near full size — and unlike a reply excerpt,
        // this one is re-sent for *every* room on a room-list `Reset`.
        let long_body = "x".repeat(64 * 1024);
        let preview = bound_preview_text(&long_body).expect("a long body still previews");
        assert_eq!(preview.chars().count(), PREVIEW_MAX_CHARS + 1); // +1 for the ellipsis
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn bound_preview_text_counts_chars_not_bytes() {
        // `PREVIEW_MAX_CHARS` is a `char` bound so truncation always lands on
        // a valid boundary; a byte bound would panic (or mangle) here.
        let long_body = "é".repeat(PREVIEW_MAX_CHARS * 2);
        let preview = bound_preview_text(&long_body).expect("a long body still previews");
        assert_eq!(preview.chars().count(), PREVIEW_MAX_CHARS + 1);
    }

    #[test]
    fn bound_preview_text_is_none_for_an_empty_or_whitespace_only_body() {
        // §6.1.1: the preview line is omitted when there is nothing to show,
        // never rendered as a blank row.
        assert!(bound_preview_text("").is_none());
        assert!(bound_preview_text("   \n\t ").is_none());
    }

    #[test]
    fn a_peer_markdown_body_previews_as_the_words_it_renders() {
        // 2026-10-03: Super Chotu's roster row read
        // "### 1. Workspace contents: `/root/clawd` ```text .clawdhub/ …" —
        // the markdown source, where the timeline shows a heading and a list.
        let body = "### 1. Workspace contents: `/root/clawd`\n\n```text\n.clawdhub/\n```\n\n**Done**, nothing changed.";
        assert_eq!(
            message_preview_text(&MessageType::text_plain(body), "Super Chotu", false)
                .map(|(text, _)| text)
                .as_deref(),
            Some("1. Workspace contents: /root/clawd .clawdhub/ Done, nothing changed.")
        );
    }

    #[test]
    fn an_own_body_previews_exactly_as_typed() {
        // You type, they write: an own message is never parsed as markdown
        // in the timeline, so the roster does not either.
        assert_eq!(
            message_preview_text(&MessageType::text_plain("ship *it*"), "Me", true)
                .map(|(text, _)| text)
                .as_deref(),
            Some("ship *it*")
        );
    }

    #[test]
    fn message_preview_text_previews_a_plain_text_body() {
        assert_eq!(
            preview_text_of(&MessageType::text_plain("ship it"), "Alice").as_deref(),
            Some("ship it")
        );
    }

    #[test]
    fn message_preview_text_previews_a_notice_body_like_any_other_text() {
        // `m.notice` is what most of this org's agent traffic uses (spec §A);
        // the timeline only de-emphasises it, it does not suppress it.
        assert_eq!(
            preview_text_of(&MessageType::notice_plain("build green"), "Theo").as_deref(),
            Some("build green")
        );
    }

    #[test]
    fn message_preview_text_renders_an_emote_the_way_the_timeline_does() {
        // `Timeline.svelte`'s emote branch renders `senderDisplayName ??
        // sender` followed by the body; an emote read without its subject is
        // nonsense ("waves"), so the roster reads it the same way.
        assert_eq!(
            preview_text_of(&MessageType::emote_plain("waves"), "Alice").as_deref(),
            Some("Alice waves")
        );
    }

    #[test]
    fn message_preview_text_flags_an_emote_as_already_naming_its_sender() {
        // The defect this flag exists for: an emote's text *is* "<Name>
        // waves", so a webview that also prefixes `You: ` on an own emote
        // would render "You: Alice waves". The core states the property; the
        // webview decides what to do about it.
        let (text, names_sender) =
            message_preview_text(&MessageType::emote_plain("waves"), "Alice", false)
                .expect("an emote is previewable");
        assert_eq!(text, "Alice waves");
        assert!(names_sender);
    }

    #[test]
    fn message_preview_text_does_not_flag_anything_but_an_emote_as_naming_its_sender() {
        // The other arm. A `You: ` prefix on any of these is correct and
        // useful, so the flag must not spread beyond the one case that
        // composes a name into its own text.
        for msgtype in [
            MessageType::text_plain("ship it"),
            MessageType::notice_plain("build green"),
            image("photo.png", None),
        ] {
            let (_, names_sender) =
                message_preview_text(&msgtype, "Alice", false).expect("previewable");
            assert!(
                !names_sender,
                "expected {msgtype:?} not to name its own sender"
            );
        }
    }

    #[test]
    fn message_preview_text_prefers_a_media_filename() {
        assert_eq!(
            preview_text_of(&image("caption", Some("diagram.png")), "Alice").as_deref(),
            Some("diagram.png")
        );
    }

    #[test]
    fn message_preview_text_falls_back_to_the_body_as_a_media_filename() {
        // ruma's `filename()` falls back to `body`, which is where a client
        // that sets no separate `filename` field puts the name.
        assert_eq!(
            preview_text_of(&image("photo.png", None), "Alice").as_deref(),
            Some("photo.png")
        );
    }

    #[test]
    fn message_preview_text_falls_back_to_a_kind_word_for_a_nameless_media_file() {
        // Same vocabulary as `timelineItemView.ts`'s `MEDIA_FILE_LABELS` and
        // its `m.image` alt fallback — never an invented emoji.
        assert_eq!(
            preview_text_of(&image("   ", None), "Alice").as_deref(),
            Some("Image")
        );
        assert_eq!(
            preview_text_of(
                &MessageType::File(FileMessageEventContent::plain(
                    String::new(),
                    owned_mxc_uri!("mxc://x.org/f")
                )),
                "Alice"
            )
            .as_deref(),
            Some("File")
        );
        assert_eq!(
            preview_text_of(
                &MessageType::Audio(AudioMessageEventContent::plain(
                    String::new(),
                    owned_mxc_uri!("mxc://x.org/a")
                )),
                "Alice"
            )
            .as_deref(),
            Some("Audio")
        );
        assert_eq!(
            preview_text_of(
                &MessageType::Video(VideoMessageEventContent::plain(
                    String::new(),
                    owned_mxc_uri!("mxc://x.org/v")
                )),
                "Alice"
            )
            .as_deref(),
            Some("Video")
        );
    }

    #[test]
    fn message_preview_text_is_none_for_a_msgtype_the_timeline_will_not_render() {
        // `timelineItemView.ts`'s `messageView` renders anything outside the
        // seven eligible msgtypes as an `Unsupported message (…)`
        // placeholder. Previewing its body would make the roster claim
        // something was said that the timeline itself refuses to show.
        assert!(preview_text_of(
            &MessageType::Location(LocationMessageEventContent::new(
                "here".into(),
                "geo:0,0".into()
            )),
            "Alice"
        )
        .is_none());
    }

    /// The formatted (HTML) body a sent message carries, if any.
    fn formatted_of(body: &str) -> Option<String> {
        match markdown_message(body).msgtype {
            MessageType::Text(text) => text.formatted.map(|f| f.body),
            _ => None,
        }
    }

    #[test]
    fn a_message_with_no_markup_gains_no_formatted_body() {
        // The common case must be untouched: same bytes on the wire as before
        // markdown existed here, and no HTML for a client to render instead.
        assert_eq!(formatted_of("just a sentence"), None);
    }

    #[test]
    fn a_code_block_survives_as_html() {
        // The reason this exists: talking to an agent about work means code,
        // and a fenced block used to arrive as flat text while the same block
        // *received* rendered properly.
        let html = formatted_of("```\nls -la\n```").expect("a fenced block is markdown");
        assert!(
            html.contains("<code>"),
            "expected a code element, got {html}"
        );
    }

    #[test]
    fn a_list_and_a_link_survive_as_html() {
        let html = formatted_of("- one\n- two").expect("a list is markdown");
        assert!(html.contains("<li>"), "expected list items, got {html}");

        let link = formatted_of("[docs](https://example.org)").expect("a link is markdown");
        assert!(link.contains("href=\"https://example.org\""), "got {link}");
    }

    #[test]
    fn the_plain_body_stays_exactly_what_was_typed() {
        // A client that renders no HTML shows `body`, so it has to remain the
        // source text rather than a stripped rendering of it.
        match markdown_message("- one\n- two").msgtype {
            MessageType::Text(text) => assert_eq!(text.body, "- one\n- two"),
            _ => panic!("a text message"),
        }
    }

    #[test]
    fn message_preview_text_bounds_a_long_body() {
        // The bound must be enforced on the way *out* of this function, not
        // left to the caller — every arm is sender-controlled text.
        let preview = preview_text_of(&MessageType::text_plain("x".repeat(64 * 1024)), "Alice")
            .expect("a long text body still previews");
        assert_eq!(preview.chars().count(), PREVIEW_MAX_CHARS + 1);
    }

    #[test]
    fn message_preview_text_bounds_a_long_emote_including_its_sender_name() {
        // A hostile *display name* is as sender-controlled as the body, so
        // the bound has to apply to the composed line, not just the body.
        let preview = preview_text_of(&MessageType::emote_plain("waves"), &"n".repeat(4096))
            .expect("a long emote still previews");
        assert_eq!(preview.chars().count(), PREVIEW_MAX_CHARS + 1);
    }

    #[test]
    fn message_preview_text_bounds_a_long_media_filename() {
        // A filename is likewise attacker-influenced, and ruma imposes no
        // length limit on it.
        let preview = preview_text_of(&image("x", Some(&"f".repeat(4096))), "Alice")
            .expect("a long filename still previews");
        assert_eq!(preview.chars().count(), PREVIEW_MAX_CHARS + 1);
    }

    #[test]
    fn preview_from_classification_previews_a_message_and_leaves_the_event_type_unset() {
        // `lastEventType` is the webview's "this is a custom event" hook, so
        // an ordinary message must never populate it.
        let preview = preview_from_classification(
            "message",
            None,
            Some(&MessageType::text_plain("ship it")),
            None,
            "Alice",
            false,
        )
        .expect("a message is previewable");
        assert_eq!(preview.text, "ship it");
        assert_eq!(preview.event_type, None);
        assert!(!preview.is_own);
    }

    #[test]
    fn preview_from_classification_uses_a_custom_events_fallback_body_and_sets_its_type() {
        let preview = preview_from_classification(
            "customMessage",
            Some("dev.supermessage.demo.note.v1"),
            None,
            Some("Approval needed"),
            "Alice",
            false,
        )
        .expect("a custom event is previewable");
        assert_eq!(preview.text, "Approval needed");
        assert_eq!(
            preview.event_type.as_deref(),
            Some("dev.supermessage.demo.note.v1")
        );
        // A schema author's fallback prose does not name its own sender, so
        // `You: ` in front of it is right.
        assert!(!preview.names_sender);
    }

    #[test]
    fn preview_from_classification_falls_back_to_a_generic_for_a_bodyless_custom_event() {
        // `docs/matrix-events.md` §G: no custom event should ever render as
        // nothing — the same rule `customEvents.ts` follows in the webview.
        let preview = preview_from_classification(
            "customMessage",
            Some("dev.supermessage.demo.note.v1"),
            None,
            None,
            "Alice",
            false,
        )
        .expect("a bodyless custom event still previews");
        assert_eq!(preview.text, "Custom event");
        assert_eq!(
            preview.event_type.as_deref(),
            Some("dev.supermessage.demo.note.v1")
        );
    }

    #[test]
    fn preview_from_classification_bounds_a_custom_events_fallback_body() {
        // Straight off the wire from a homeserver, and `extract_custom_body`
        // imposes no length limit of its own.
        let preview = preview_from_classification(
            "customMessage",
            Some("x.y.z"),
            None,
            Some(&"c".repeat(64 * 1024)),
            "Alice",
            false,
        )
        .expect("a long custom body still previews");
        assert_eq!(preview.text.chars().count(), PREVIEW_MAX_CHARS + 1);
    }

    #[test]
    fn preview_from_classification_is_none_for_every_kind_that_is_not_something_said() {
        // §6.1.1's central rule: a fleet whose agents restart and rename must
        // not fill its roster with membership and state noise that displaces
        // real work. These are exactly `classify_content`'s other outputs.
        for kind in [
            "membership",
            "profileChange",
            "state",
            "redacted",
            "unableToDecrypt",
            "sticker",
            "poll",
            "liveLocation",
            "callInvite",
            "rtcNotification",
            "failedToParse",
        ] {
            assert!(
                preview_from_classification(kind, Some("m.room.name"), None, None, "Alice", false)
                    .is_none(),
                "expected no preview for {kind}"
            );
        }
    }

    #[test]
    fn preview_from_classification_is_none_for_a_message_with_no_msgtype_to_read() {
        // Defensive: `latest_event_preview` only ever passes `Some` alongside
        // `"message"` (both come from the same content), but a `None` here
        // must degrade to "no preview" rather than to an empty string.
        assert!(preview_from_classification("message", None, None, None, "Alice", false).is_none());
    }

    // `reply_parent_label`: pure over the `(kind, detail)` pair
    // `classify_content` already produces, so — like `should_reseed` and
    // `classify_content`'s own indirect coverage above — this is exercised
    // directly rather than through a live `TimelineItemContent` (which has
    // no test-friendly constructor outside a real synced timeline).

    #[test]
    fn reply_parent_label_is_none_for_a_message_kind() {
        // `reply_to_dto` never actually calls this for `kind == "message"`
        // in practice (that case always has a body, so it never needs a
        // label) — this documents that `None` is still the right answer if
        // it ever were called with it.
        assert!(reply_parent_label("message", None).is_none());
    }

    #[test]
    fn reply_parent_label_names_common_non_message_parents() {
        // Mirrors the exact wording `timelineItemView.ts`'s `viewFor` uses
        // for the same event kinds as a top-level item — see this
        // function's doc comment for why that consistency matters.
        assert_eq!(
            reply_parent_label("redacted", None).as_deref(),
            Some("Message deleted")
        );
        assert_eq!(
            reply_parent_label("sticker", None).as_deref(),
            Some("Sticker")
        );
        assert_eq!(reply_parent_label("poll", None).as_deref(), Some("Poll"));
        assert_eq!(
            reply_parent_label("unableToDecrypt", None).as_deref(),
            Some("Encrypted message — this device has no key for it")
        );
        assert_eq!(
            reply_parent_label("liveLocation", None).as_deref(),
            Some("Live location")
        );
    }

    #[test]
    fn reply_parent_label_includes_the_event_type_for_kinds_that_carry_a_detail() {
        assert_eq!(
            reply_parent_label("customMessage", Some("org.supermessage.card")).as_deref(),
            Some("Custom event (org.supermessage.card)")
        );
        assert_eq!(
            reply_parent_label("failedToParse", Some("m.some.custom")).as_deref(),
            Some("Unsupported event (m.some.custom)")
        );
        // No detail supplied still produces a real label, never a panic or
        // an empty string.
        assert_eq!(
            reply_parent_label("customMessage", None).as_deref(),
            Some("Custom event (unknown)")
        );
    }

    #[test]
    fn reply_parent_label_never_returns_an_empty_string_for_any_known_kind() {
        for kind in [
            "sticker",
            "poll",
            "redacted",
            "unableToDecrypt",
            "liveLocation",
            "callInvite",
            "rtcNotification",
            "customMessage",
            "membership",
            "profileChange",
            "state",
            "failedToParse",
            "somethingFutureAndUnknown",
        ] {
            let label = reply_parent_label(kind, Some("detail"));
            assert!(
                label.is_some_and(|l| !l.is_empty()),
                "expected a non-empty label for kind {kind:?}"
            );
        }
    }

    #[test]
    fn project_reactions_projects_counts_and_by_me() {
        let entries = vec![
            (
                "👍".to_string(),
                vec!["@alice:x.org".to_string(), "@bob:x.org".to_string()],
            ),
            ("🎉".to_string(), vec!["@me:x.org".to_string()]),
        ];
        let mut reactions = project_reactions(&entries, "@me:x.org");
        reactions.sort_by(|a, b| a.key.cmp(&b.key));

        assert_eq!(reactions.len(), 2);
        assert_eq!(reactions[0].key, "🎉");
        assert_eq!(reactions[0].count, 1);
        assert!(reactions[0].by_me);
        assert_eq!(reactions[1].key, "👍");
        assert_eq!(reactions[1].count, 2);
        assert!(!reactions[1].by_me);
    }

    #[test]
    fn a_reaction_carries_who_reacted_not_only_how_many() {
        let entries = vec![(
            "\u{1f44d}".to_string(),
            vec!["@alice:x.org".to_string(), "@me:x.org".to_string()],
        )];
        let reactions = project_reactions(&entries, "@me:x.org");
        assert_eq!(
            reactions[0].senders,
            vec!["@alice:x.org".to_string(), "@me:x.org".to_string()],
            "a chip that can only say \"2\" cannot answer who"
        );
    }

    #[test]
    fn project_reactions_is_empty_for_no_reaction_data() {
        assert!(project_reactions(&[], "@me:x.org").is_empty());
    }

    #[test]
    fn project_reactions_by_me_is_false_when_the_current_user_never_reacted() {
        let entries = vec![("👍".to_string(), vec!["@alice:x.org".to_string()])];
        let reactions = project_reactions(&entries, "@me:x.org");
        assert_eq!(reactions.len(), 1);
        assert!(!reactions[0].by_me);
    }

    // `project_item_parts` end-to-end for the `edited`/`reactions` fields
    // (the reply case is already covered above via `project_reply_to`
    // directly, and through `project_item_parts`'s own carries-through-
    // untouched behaviour, identical to how `formatted_body` is covered).

    #[test]
    fn project_item_parts_carries_an_edited_flag_through_untouched() {
        let dto = project_item_parts(
            "$e5",
            Some("$e5"),
            "message",
            Some("m.text"),
            None,
            Some("@me:x.org"),
            Some("Me"),
            None,
            false,
            Some("edited text"),
            None,
            None,
            None,
            Some(1_700_000_000_000),
            true,
            None,
            None,
            true,
            Vec::new(),
            Vec::new(),
        );
        assert!(dto.edited);
    }

    #[test]
    fn project_item_parts_carries_reactions_through_untouched() {
        let reactions = vec![ReactionDto {
            key: "👍".to_string(),
            display_key: "👍".to_string(),
            count: 2,
            by_me: true,
            senders: vec!["@me:x.org".into(), "@alice:x.org".into()],
        }];
        let dto = project_item_parts(
            "$e6",
            Some("$e6"),
            "message",
            Some("m.text"),
            None,
            Some("@me:x.org"),
            Some("Me"),
            None,
            false,
            Some("hi"),
            None,
            None,
            None,
            Some(1_700_000_000_000),
            true,
            None,
            None,
            false,
            reactions.clone(),
            Vec::new(),
        );
        assert_eq!(dto.reactions, reactions);
    }

    #[test]
    fn project_item_parts_carries_a_reply_to_through_untouched() {
        let reply_to = project_reply_to(
            "$parent:example.org",
            true,
            Some("@alice:example.org"),
            Some("Alice"),
            Some("original message"),
            None,
        );
        let dto = project_item_parts(
            "$e7",
            Some("$e7"),
            "message",
            Some("m.text"),
            None,
            Some("@me:x.org"),
            Some("Me"),
            None,
            false,
            Some("a reply"),
            None,
            None,
            None,
            Some(1_700_000_000_000),
            true,
            None,
            Some(reply_to.clone()),
            false,
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(dto.reply_to, Some(reply_to));
    }

    // `TimelineHandle` holds a live `Arc<Timeline>`, which (unlike
    // `RoomListHandle`'s state-only fields) has no test-friendly
    // constructor outside a real `room.timeline()` call against a synced
    // room — so, following this crate's existing precedent (`spawn_room_list`
    // and `sync::start`, which take an `AppHandle` and are likewise not
    // unit-tested directly), `subscribe` itself isn't exercised here. What's
    // tested below is everything that doesn't require a live subscription:
    // the pure projections above, and the `NotReady` paths through
    // `FocusedTimeline`'s public API when nothing is focused yet.

    #[tokio::test]
    async fn focused_timeline_snapshot_reports_not_ready_when_nothing_is_focused() {
        let focused = FocusedTimeline::default();
        let err = focused.snapshot().await.unwrap_err();
        assert_eq!(err.kind(), "notReady");
    }

    #[tokio::test]
    async fn focused_timeline_paginate_back_reports_not_ready_when_nothing_is_focused() {
        // Nothing focused at all outranks a room mismatch: `active_timeline_for`
        // checks `handle.as_ref().ok_or(CoreError::NotReady)` before it ever
        // reaches `verify_room_focus`, so this reports `notReady` regardless
        // of which room id is passed — see the `_reports_room_changed_`
        // tests below for the case where a room *is* focused, just not this
        // one.
        let focused = FocusedTimeline::default();
        let err = focused.paginate_back("!a:x.org", 10).await.unwrap_err();
        assert_eq!(err.kind(), "notReady");
    }

    #[tokio::test]
    async fn focused_timeline_send_text_reports_not_ready_when_nothing_is_focused() {
        let focused = FocusedTimeline::default();
        let err = focused.send_text("!a:x.org", "hi", &[]).await.unwrap_err();
        assert_eq!(err.kind(), "notReady");
    }

    #[tokio::test]
    async fn focused_timeline_send_reply_reports_not_ready_when_nothing_is_focused() {
        let focused = FocusedTimeline::default();
        let err = focused
            .send_reply("!a:x.org", "hi", "$parent:example.org")
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "notReady");
    }

    #[tokio::test]
    async fn focused_timeline_send_reply_reports_a_protocol_error_for_a_malformed_event_id() {
        // The event-id parse happens before the room check (which itself
        // happens before the "is anything focused at all" check — see
        // `send_reply`'s body), so this specifically exercises that
        // `EventId::parse` failure surfaces as `CoreError::Protocol`, not
        // `NotReady` or `RoomChanged` — even with nothing focused, a
        // malformed id is still the more specific, more useful error to
        // report.
        let focused = FocusedTimeline::default();
        let err = focused
            .send_reply("!a:x.org", "hi", "not-a-valid-event-id")
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "protocol");
    }

    #[tokio::test]
    async fn focused_timeline_toggle_reaction_reports_not_ready_when_nothing_is_focused() {
        let focused = FocusedTimeline::default();
        let err = focused
            .toggle_reaction("!a:x.org", "$parent:example.org", "👍")
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "notReady");
    }

    #[tokio::test]
    async fn focused_timeline_toggle_reaction_reports_a_protocol_error_for_a_malformed_event_id() {
        let focused = FocusedTimeline::default();
        let err = focused
            .toggle_reaction("!a:x.org", "not-a-valid-event-id", "👍")
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "protocol");
    }

    #[tokio::test]
    async fn focused_timeline_set_typing_reports_not_ready_when_nothing_is_focused() {
        let focused = FocusedTimeline::default();
        let err = focused.set_typing("!a:x.org", true).await.unwrap_err();
        assert_eq!(err.kind(), "notReady");
    }

    #[tokio::test]
    async fn focused_timeline_mark_read_reports_not_ready_when_nothing_is_focused() {
        let focused = FocusedTimeline::default();
        let err = focused.mark_read("!a:x.org").await.unwrap_err();
        assert_eq!(err.kind(), "notReady");
    }

    // `project_typing_users`: pure, like `project_reactions` — the async
    // member-resolution adapter (`resolve_typing_users`) isn't exercised
    // here for the same reason `resolve_room_avatar_mxc` isn't in
    // `core::rooms`'s unit tests: it needs a live `Room` backed by a real
    // local member store, which `tests/timeline_projection.rs`'s mocked-
    // homeserver harness is what actually covers end to end.

    #[test]
    fn project_typing_users_carries_ids_and_display_names_through() {
        let entries = vec![
            ("@alice:x.org".to_string(), Some("Alice".to_string())),
            ("@bob:x.org".to_string(), None),
        ];
        let users = project_typing_users(&entries);
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].user_id, "@alice:x.org");
        assert_eq!(users[0].display_name.as_deref(), Some("Alice"));
        assert_eq!(users[1].user_id, "@bob:x.org");
        assert!(users[1].display_name.is_none());
    }

    #[test]
    fn a_typing_agent_is_named_the_way_the_timeline_names_them() {
        // Reported: the line read `super-chotu (hermes @ guild) is typing…`
        // while the header three centimetres above it said `Super Chotu`.
        let users = project_typing_users(&[(
            "@super-chotu:x.org".to_string(),
            Some("super-chotu (hermes @ guild)".to_string()),
        )]);
        assert_eq!(users[0].label, "Super Chotu");
    }

    #[test]
    fn a_typing_user_with_no_cached_profile_is_still_named() {
        let users = project_typing_users(&[("@cleaner-cody:x.org".to_string(), None)]);
        assert_eq!(users[0].label, "Cleaner Cody");
    }

    #[test]
    fn a_typing_bridge_agent_with_no_profile_matches_its_timeline_name() {
        // Seen on 2026-10-03 in the desktop app: Super Chotu's messages and
        // its typing line both carried the raw `@agent_super-chotu:…` id. The
        // timeline names such a sender from the bridge's id convention
        // (`item_view::agent_name_from_id`); the typing line must agree.
        let users =
            project_typing_users(&[("@agent_super-chotu:id.agentpod.dev".to_string(), None)]);
        assert_eq!(users[0].label, "Super Chotu");
    }

    #[test]
    fn project_typing_users_is_empty_for_no_typers() {
        assert!(project_typing_users(&[]).is_empty());
    }
}

/// The wire shape of a gate decision.
///
/// This is the half of `send_gate_decision` that three codebases have to agree
/// on — the board that opens the gate, the Application Service that resolves
/// it, and this client that sends the answer. A rename here is a gate that
/// silently never resolves, which reads to the person who tapped as a button
/// that did nothing. Pinned by
/// `vendor/treaty/fixtures/ecosystem-identity/matrix_gate_events.json` in treaty.
#[cfg(test)]
mod gate_decision_tests {
    use super::*;

    const GATE_EVENT: &str = "$gateEventId";

    #[test]
    fn carries_every_field_the_bridge_resolves_on() {
        let content = gate_decision_content(
            "gate_4e8b",
            "approve",
            None,
            GATE_EVENT,
            "Approved — Ship the OAuth change to staging?",
        );
        assert_eq!(content["msgtype"], "m.text");
        assert_eq!(
            content["body"],
            "Approved — Ship the OAuth change to staging?"
        );
        assert_eq!(content["schema_version"], 1);
        assert_eq!(content["suite_event_type"], GATE_DECISION_SUITE_TYPE);
        assert_eq!(content["gate_id"], "gate_4e8b");
        assert_eq!(content["option_id"], "approve");
    }

    #[test]
    fn relates_by_reference_and_never_by_reply() {
        let content = gate_decision_content("gate_4e8b", "approve", None, GATE_EVENT, "Approved");
        assert_eq!(content["m.relates_to"]["rel_type"], "m.reference");
        assert_eq!(content["m.relates_to"]["event_id"], GATE_EVENT);
        assert!(
            content["m.relates_to"]["m.in_reply_to"].is_null(),
            "a reply relation is a rendering hint every client sets when quoting — \
             binding a decision to it would let an ordinary quoted reply resolve a gate"
        );
    }

    #[test]
    fn omits_a_comment_that_was_never_written() {
        let content = gate_decision_content("gate_4e8b", "approve", None, GATE_EVENT, "Approved");
        assert!(content.get("comment").is_none());
    }

    #[test]
    fn omits_a_comment_that_is_only_whitespace() {
        let content = gate_decision_content(
            "gate_4e8b",
            "request_changes",
            Some("   \n "),
            GATE_EVENT,
            "…",
        );
        assert!(
            content.get("comment").is_none(),
            "superpipeline merges a comment into the card's handoff as feedback; \
             blank feedback is worse than none"
        );
    }

    #[test]
    fn carries_the_feedback_that_becomes_the_reworks_context() {
        let content = gate_decision_content(
            "gate_4e8b",
            "request_changes",
            Some("Add a test for the refresh-token path first."),
            GATE_EVENT,
            "Requested changes",
        );
        assert_eq!(
            content["comment"],
            "Add a test for the refresh-token path first."
        );
    }

    #[test]
    fn reads_as_a_sentence_in_the_past_tense() {
        assert_eq!(
            gate_decision_body("approve", "Ship the OAuth change to staging?"),
            "Approved — Ship the OAuth change to staging?"
        );
        assert_eq!(
            gate_decision_body("request_changes", "Ship it?"),
            "Requested changes — Ship it?"
        );
        assert_eq!(
            gate_decision_body("reject", "Ship it?"),
            "Rejected — Ship it?"
        );
    }

    #[test]
    fn stands_alone_when_the_gate_carried_no_prompt() {
        assert_eq!(gate_decision_body("approve", "   "), "Approved");
    }

    #[test]
    fn does_not_take_its_wording_from_a_board_configurable_label() {
        // Two boards labelling approve as "Ship it" and "LGTM" must still leave
        // the same sentence behind, because this is the durable record.
        assert_eq!(
            gate_decision_body("approve", "Deploy?"),
            gate_decision_body("approve", "Deploy?")
        );
        assert!(gate_decision_body("approve", "Deploy?").starts_with("Approved"));
    }

    /// Mutation seen failing: calling `note_sent` before the focus check in
    /// `send_text` makes `has_sent` true after the refused send.
    #[tokio::test]
    async fn a_refused_send_is_not_remembered() {
        let focused = FocusedTimeline::default();
        let err = focused.send_text("!r:x", "hi", &[]).await;
        assert!(matches!(err, Err(CoreError::NotReady)));
        assert!(!focused.has_sent("!r:x"));
    }

    #[tokio::test]
    async fn refuses_an_option_superpipeline_could_not_resolve() {
        let err = FocusedTimeline::default()
            .send_gate_decision("!r:x", "gate_4e8b", "ship_it", None, GATE_EVENT, "Shipped")
            .await
            .expect_err("an unknown option must not reach the room");
        assert!(
            matches!(&err, CoreError::Protocol(m) if m.contains("ship_it")),
            "the reader has to be told why their tap did nothing; got {err:?}"
        );
    }

    #[tokio::test]
    async fn refuses_a_decision_that_names_no_gate() {
        let err = FocusedTimeline::default()
            .send_gate_decision("!r:x", "", "approve", None, GATE_EVENT, "Approved")
            .await
            .expect_err("a decision with no gate resolves nothing");
        assert!(matches!(err, CoreError::Protocol(_)));
    }

    #[tokio::test]
    async fn checks_the_option_before_it_needs_a_focused_room() {
        // The guards run first on purpose: a bad option id is the caller's bug
        // and should say so, not surface as "no room is focused".
        let err = FocusedTimeline::default()
            .send_gate_decision("!r:x", "gate_4e8b", "nope", None, GATE_EVENT, "…")
            .await
            .expect_err("must refuse");
        assert!(!matches!(err, CoreError::NotReady));
    }

    #[test]
    fn the_shared_builder_is_the_content_builder_plus_the_sentence() {
        // `gate_decision_request` is what both send paths put on the wire; it
        // must be exactly the pinned content, with the derived sentence.
        assert_eq!(
            gate_decision_request("gate_4e8b", "reject", None, GATE_EVENT, "Ship it?").unwrap(),
            gate_decision_content(
                "gate_4e8b",
                "reject",
                None,
                GATE_EVENT,
                &gate_decision_body("reject", "Ship it?"),
            )
        );
    }

    #[test]
    fn the_shared_builder_refuses_a_reference_that_is_not_an_event_id() {
        let err = gate_decision_request("gate_4e8b", "approve", None, "not-an-event", "…")
            .expect_err("a decision must reference the gate's event");
        assert!(matches!(err, CoreError::Protocol(_)));
    }

    #[test]
    fn a_permission_answer_is_the_options_name_as_a_plain_message() {
        assert_eq!(
            serde_json::to_value(permission_answer_content("Allow once")).unwrap(),
            serde_json::json!({ "msgtype": "m.text", "body": "Allow once" })
        );
    }

    #[tokio::test]
    async fn accepts_all_three_of_superpipelines_decisions() {
        for option in ["approve", "request_changes", "reject"] {
            let err = FocusedTimeline::default()
                .send_gate_decision("!r:x", "gate_4e8b", option, None, GATE_EVENT, "…")
                .await
                .expect_err("no room is focused in a unit test");
            assert!(
                matches!(err, CoreError::NotReady | CoreError::RoomChanged { .. }),
                "{option} must pass the guards and fail only for want of a room; got {err:?}"
            );
        }
    }

    /// Blocking someone empties every timeline, and the focused one has to
    /// come back (issue #60).
    ///
    /// A change to `m.ignored_user_list` makes the SDK's event cache call
    /// `clear_all_rooms()` — the cached events may include the person just
    /// ignored — and for the focused room that arrives as a lone `Clear`,
    /// the very shape this module's re-seed exists for. Without it the room
    /// the reader blocked someone *from* goes blank at the moment they did
    /// it, which reads as the block having deleted the conversation.
    ///
    /// Driven end to end through a real `Timeline` against a mock homeserver:
    /// a room with history, focused; then a sync carrying the new ignore list.
    /// The assertion is on what the reader would be left looking at, after
    /// the timeline has demonstrably moved (a new envelope), so a clear that
    /// never happened cannot pass it.
    #[tokio::test]
    async fn the_focused_timeline_refills_after_an_ignore() {
        use std::sync::Mutex as StdMutex;

        use matrix_sdk::ruma::{event_id, room_id, user_id};
        use matrix_sdk::test_utils::mocks::{MatrixMockServer, RoomMessagesResponseTemplate};
        use matrix_sdk_test::{event_factory::EventFactory, JoinedRoomBuilder};

        struct Envelopes(StdMutex<Vec<u64>>);
        impl EventSink for Envelopes {
            fn emit(&self, event: crate::event::CoreEvent) {
                if let crate::event::CoreEvent::TimelineDiff(envelope) = event {
                    self.0.lock().unwrap().push(envelope.seq);
                }
            }
        }

        async fn settled_len(focused: &FocusedTimeline) -> usize {
            // Long enough for the initial seed and a re-seed's settle
            // window (`RESEED_SETTLE`) to have run their course.
            tokio::time::sleep(RESEED_SETTLE * 3).await;
            focused.snapshot().await.unwrap().2.len()
        }

        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        client.event_cache().subscribe().unwrap();

        let room_id = room_id!("!blocked-from:example.org");
        let alice = user_id!("@alice:example.org");
        let troll = user_id!("@troll:example.org");
        let f = EventFactory::new().room(room_id);

        // What back-pagination finds. A homeserver leaves an ignored user's
        // events out of `/messages`, so the history holds only Alice's.
        server
            .mock_room_messages()
            .ok(RoomMessagesResponseTemplate::default().events(vec![f
                .text_msg("an older message")
                .sender(alice)
                .event_id(event_id!("$older"))
                .into_raw_timeline()]))
            .mount()
            .await;

        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(
                    JoinedRoomBuilder::new(room_id)
                        .add_timeline_event(
                            f.text_msg("hello")
                                .sender(alice)
                                .event_id(event_id!("$hello")),
                        )
                        .add_timeline_event(
                            f.text_msg("something nasty")
                                .sender(troll)
                                .event_id(event_id!("$nasty")),
                        ),
                );
            })
            .await;

        let sink = Arc::new(Envelopes(StdMutex::new(Vec::new())));
        let focused = FocusedTimeline::default();
        focused
            .subscribe(&client, room_id.as_str(), sink.clone())
            .await
            .unwrap();

        let before = settled_len(&focused).await;
        assert!(before > 0, "the room should have shown its history first");
        let seq_before = *sink.0.lock().unwrap().last().unwrap();

        // The ignore list arrives the way it does after `ignore_user`: as
        // account data on the next sync.
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_custom_global_account_data(serde_json::json!({
                    "type": "m.ignored_user_list",
                    "content": { "ignored_users": { troll.as_str(): {} } },
                }));
            })
            .await;

        // The event cache clears on its own task; wait for the timeline to
        // actually move before judging what it moved to.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while *sink.0.lock().unwrap().last().unwrap() == seq_before {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the ignore never reached the timeline, so this test proved nothing"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        let after = settled_len(&focused).await;
        assert!(
            after > 0,
            "the focused room went blank after an ignore and stayed blank"
        );

        focused.clear_and_join().await;
    }

    /// A send the room accepted marks the room as sent in, for `send_text`
    /// and `send_reply`, through a real `Timeline` and a mock homeserver.
    ///
    /// Mutation seen failing: deleting the `note_sent` call in `send_text`
    /// fails "send_text was accepted but the room is not remembered";
    /// deleting it in `send_reply` fails "send_reply was accepted but the
    /// room is not remembered".
    #[tokio::test]
    async fn an_accepted_send_marks_the_room_as_sent_in() {
        use matrix_sdk::ruma::{event_id, room_id, user_id};
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use matrix_sdk_test::{event_factory::EventFactory, JoinedRoomBuilder};

        struct Quiet;
        impl EventSink for Quiet {
            fn emit(&self, _: crate::event::CoreEvent) {}
        }

        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        client.event_cache().subscribe().unwrap();
        server
            .mock_room_messages()
            .ok(Default::default())
            .mount()
            .await;
        server.mock_room_state_encryption().plain().mount().await;
        server.mock_room_send().ok(event_id!("$sent")).mount().await;

        let text_room = room_id!("!text:example.org");
        let reply_room = room_id!("!reply:example.org");
        let f = EventFactory::new().room(reply_room);
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(JoinedRoomBuilder::new(text_room));
                builder.add_joined_room(
                    JoinedRoomBuilder::new(reply_room).add_timeline_event(
                        f.text_msg("Question")
                            .sender(user_id!("@agent:example.org"))
                            .event_id(event_id!("$parent")),
                    ),
                );
            })
            .await;

        let focused = FocusedTimeline::default();
        focused
            .subscribe(&client, text_room.as_str(), Arc::new(Quiet))
            .await
            .unwrap();
        assert!(!focused.has_sent(text_room.as_str()));
        focused
            .send_text(text_room.as_str(), "hello", &[])
            .await
            .unwrap();
        assert!(
            focused.has_sent(text_room.as_str()),
            "send_text was accepted but the room is not remembered"
        );

        focused
            .subscribe(&client, reply_room.as_str(), Arc::new(Quiet))
            .await
            .unwrap();
        assert!(!focused.has_sent(reply_room.as_str()));
        focused
            .send_reply(reply_room.as_str(), "answer", "$parent")
            .await
            .unwrap();
        assert!(
            focused.has_sent(reply_room.as_str()),
            "send_reply was accepted but the room is not remembered"
        );
        focused.clear_and_join().await;
    }

    /// An agent's answer, then its voice, through a real `Timeline` against a
    /// mock homeserver: the reader ends with one row — the text, carrying the
    /// player — and the voice's own row hidden, and the envelope that brought
    /// the voice changed the text row **in place** (a `Set` at its index)
    /// rather than moving or re-inserting it. Redacting the voice then leaves
    /// the plain text.
    #[tokio::test]
    async fn a_voice_reply_arriving_after_its_text_folds_into_it_in_place() {
        use std::sync::Mutex as StdMutex;

        use matrix_sdk::ruma::{event_id, room_id, user_id};
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use matrix_sdk_test::{event_factory::EventFactory, JoinedRoomBuilder};

        struct Envelopes(StdMutex<Vec<DiffEnvelope<TimelineRow>>>);
        impl EventSink for Envelopes {
            fn emit(&self, event: crate::event::CoreEvent) {
                if let crate::event::CoreEvent::TimelineDiff(envelope) = event {
                    self.0.lock().unwrap().push(envelope);
                }
            }
        }

        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        client.event_cache().subscribe().unwrap();
        server
            .mock_room_messages()
            .ok(Default::default())
            .mount()
            .await;

        let room_id = room_id!("!spoken:example.org");
        let agent = user_id!("@agent_scribe:example.org");
        let f = EventFactory::new().room(room_id);

        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(
                    JoinedRoomBuilder::new(room_id).add_timeline_event(
                        f.text_msg("It is four o'clock.")
                            .sender(agent)
                            .event_id(event_id!("$text")),
                    ),
                );
            })
            .await;

        let sink = Arc::new(Envelopes(StdMutex::new(Vec::new())));
        let focused = FocusedTimeline::default();
        focused
            .subscribe(&client, room_id.as_str(), sink.clone())
            .await
            .unwrap();

        async fn wait_for(
            focused: &FocusedTimeline,
            what: &str,
            done: impl Fn(&[TimelineRow]) -> bool,
        ) -> Vec<TimelineRow> {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let rows = focused.snapshot().await.unwrap().2;
                if done(&rows) {
                    return rows;
                }
                assert!(tokio::time::Instant::now() < deadline, "never saw {what}");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
        let by_event = |rows: &[TimelineRow], id: &str| {
            rows.iter()
                .position(|r| r.item.event_id.as_deref() == Some(id))
        };

        let rows = wait_for(&focused, "the text", |rows| {
            by_event(rows, "$text").is_some()
        })
        .await;
        let text_index = by_event(&rows, "$text").unwrap();
        assert!(matches!(
            rows[text_index].view,
            crate::item_view::ItemView::Bubble { voice: None, .. }
        ));
        let envelopes_before = sink.0.lock().unwrap().len();

        let voice: Raw<AnySyncTimelineEvent> = serde_json::from_value(serde_json::json!({
            "type": "m.room.message",
            "event_id": "$voice",
            "sender": agent,
            "origin_server_ts": 1_700_000_000_000_u64,
            "content": {
                "msgtype": "m.audio",
                "body": "Voice message.ogg",
                "url": "mxc://example.org/abc",
                "info": { "mimetype": "audio/ogg", "duration": 4_210 },
                "org.matrix.msc1767.audio": { "duration": 4_210, "waveform": [0, 512, 1024] },
                "org.matrix.msc3245.voice": {},
                "dev.agentpod.voice_reply": {
                    "schema_version": 1, "text_event_id": "$text", "voice": "bf_emma", "seconds": 4
                }
            }
        }))
        .unwrap();
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(JoinedRoomBuilder::new(room_id).add_timeline_event(voice));
            })
            .await;

        let paired = |rows: &[TimelineRow]| {
            by_event(rows, "$text").is_some_and(|i| {
                matches!(
                    &rows[i].view,
                    crate::item_view::ItemView::Bubble { voice: Some(p), .. } if p.event_id == "$voice"
                )
            })
        };
        let rows = wait_for(&focused, "the pair", paired).await;
        let voice_index = by_event(&rows, "$voice").expect("the voice row is still a row");
        assert_eq!(
            rows[voice_index].view,
            crate::item_view::ItemView::None,
            "the voice row is hidden, not removed"
        );
        let text_index_now = by_event(&rows, "$text").unwrap();
        assert_eq!(text_index_now, text_index, "the text row did not move");

        // How the host heard about it: a `Set` of the text row where it was,
        // never a remove or an insert of it.
        let envelopes = sink.0.lock().unwrap()[envelopes_before..].to_vec();
        let text_id = rows[text_index].item.id.clone();
        assert!(
            envelopes.iter().flat_map(|e| &e.ops).any(|op| matches!(
                op,
                DiffOp::Set { index, value } if *index == text_index && value.item.id == text_id
                    && matches!(value.view, crate::item_view::ItemView::Bubble { voice: Some(_), .. })
            )),
            "the text row must be updated in place: {:?}",
            envelopes.iter().map(|e| e.ops.iter().map(op_name).collect::<Vec<_>>()).collect::<Vec<_>>()
        );
        assert!(
            !envelopes.iter().flat_map(|e| &e.ops).any(|op| matches!(
                op,
                DiffOp::Remove { index } if *index == text_index
            )),
            "the text row must never be removed"
        );

        // The voice is redacted: the text is its plain self again.
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(
                    JoinedRoomBuilder::new(room_id).add_timeline_event(
                        f.redaction(event_id!("$voice"))
                            .sender(agent)
                            .event_id(event_id!("$redaction")),
                    ),
                );
            })
            .await;
        wait_for(&focused, "the plain text again", |rows| {
            by_event(rows, "$text").is_some_and(|i| {
                matches!(
                    rows[i].view,
                    crate::item_view::ItemView::Bubble { voice: None, .. }
                )
            })
        })
        .await;

        focused.clear_and_join().await;
    }

    /// The live case of 2026-09-30, through the real SDK timeline: a voice
    /// note, "Hi?" a second later, then the hub's transcript. The transcript
    /// is drawn **under the note** — the note's row updated in place with a
    /// `Set` carrying it, the notice's own row hidden — and "Hi?" does not
    /// move. Redacting the transcript takes it off the note again.
    #[tokio::test]
    async fn a_transcript_landing_after_another_message_folds_under_its_note_in_place() {
        use std::sync::Mutex as StdMutex;

        use matrix_sdk::ruma::{event_id, room_id, user_id};
        use matrix_sdk::test_utils::mocks::MatrixMockServer;
        use matrix_sdk_test::{event_factory::EventFactory, JoinedRoomBuilder};

        use crate::item_view::ItemView;

        struct Envelopes(StdMutex<Vec<DiffEnvelope<TimelineRow>>>);
        impl EventSink for Envelopes {
            fn emit(&self, event: crate::event::CoreEvent) {
                if let crate::event::CoreEvent::TimelineDiff(envelope) = event {
                    self.0.lock().unwrap().push(envelope);
                }
            }
        }

        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        client.event_cache().subscribe().unwrap();
        server
            .mock_room_messages()
            .ok(Default::default())
            .mount()
            .await;

        let room_id = room_id!("!notes:example.org");
        let me = client.user_id().unwrap().to_owned();
        let hub = user_id!("@agent_scribe:example.org");
        let f = EventFactory::new().room(room_id);

        let note: Raw<AnySyncTimelineEvent> = serde_json::from_value(serde_json::json!({
            "type": "m.room.message",
            "event_id": "$note",
            "sender": me,
            "origin_server_ts": 1_700_000_000_000_u64,
            "content": {
                "msgtype": "m.audio",
                "body": "Voice message.ogg",
                "url": "mxc://example.org/note",
                "info": { "mimetype": "audio/ogg", "duration": 3_000 },
                "org.matrix.msc1767.audio": { "duration": 3_000, "waveform": [0, 512, 1024] },
                "org.matrix.msc3245.voice": {}
            }
        }))
        .unwrap();
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(
                    JoinedRoomBuilder::new(room_id)
                        .add_timeline_event(note)
                        .add_timeline_event(
                            f.text_msg("Hi?").sender(&me).event_id(event_id!("$hi")),
                        ),
                );
            })
            .await;

        let sink = Arc::new(Envelopes(StdMutex::new(Vec::new())));
        let focused = FocusedTimeline::default();
        focused
            .subscribe(&client, room_id.as_str(), sink.clone())
            .await
            .unwrap();

        async fn wait_for(
            focused: &FocusedTimeline,
            what: &str,
            done: impl Fn(&[TimelineRow]) -> bool,
        ) -> Vec<TimelineRow> {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let rows = focused.snapshot().await.unwrap().2;
                if done(&rows) {
                    return rows;
                }
                assert!(tokio::time::Instant::now() < deadline, "never saw {what}");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
        let by_event = |rows: &[TimelineRow], id: &str| {
            rows.iter()
                .position(|r| r.item.event_id.as_deref() == Some(id))
        };

        let rows = wait_for(&focused, "the note and Hi?", |rows| {
            by_event(rows, "$note").is_some() && by_event(rows, "$hi").is_some()
        })
        .await;
        let note_index = by_event(&rows, "$note").unwrap();
        let hi_index = by_event(&rows, "$hi").unwrap();
        assert!(matches!(
            rows[note_index].view,
            ItemView::Audio {
                transcript: None,
                ..
            }
        ));
        let envelopes_before = sink.0.lock().unwrap().len();

        let transcript: Raw<AnySyncTimelineEvent> = serde_json::from_value(serde_json::json!({
            "type": "m.room.message",
            "event_id": "$transcript",
            "sender": hub,
            "origin_server_ts": 1_700_000_004_000_u64,
            "content": {
                "msgtype": "m.notice",
                "body": "Transcript: Can you move the review to Thursday?",
                "m.relates_to": { "m.in_reply_to": { "event_id": "$note" } },
                "dev.agentpod.voice_transcript": {
                    "schema_version": 1,
                    "text": "Can you move the review to Thursday?",
                    "language": "en",
                    "seconds": 3
                }
            }
        }))
        .unwrap();
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(
                    JoinedRoomBuilder::new(room_id).add_timeline_event(transcript),
                );
            })
            .await;

        let folded = |rows: &[TimelineRow]| {
            by_event(rows, "$note").is_some_and(|i| {
                matches!(
                    &rows[i].view,
                    ItemView::Audio { transcript: Some(t), .. }
                        if t.text == "Can you move the review to Thursday?"
                )
            })
        };
        let rows = wait_for(&focused, "the transcript under its note", folded).await;
        let transcript_index = by_event(&rows, "$transcript").expect("the notice is still a row");
        assert_eq!(
            rows[transcript_index].view,
            ItemView::None,
            "the notice's row is hidden, not removed"
        );
        assert_eq!(
            by_event(&rows, "$note"),
            Some(note_index),
            "the note did not move"
        );
        assert_eq!(by_event(&rows, "$hi"), Some(hi_index), "Hi? did not move");
        assert!(note_index < hi_index && hi_index < transcript_index);

        // How the host heard about it: a `Set` of the note where it was.
        let envelopes = sink.0.lock().unwrap()[envelopes_before..].to_vec();
        let note_id = rows[note_index].item.id.clone();
        assert!(
            envelopes.iter().flat_map(|e| &e.ops).any(|op| matches!(
                op,
                DiffOp::Set { index, value } if *index == note_index && value.item.id == note_id
                    && matches!(value.view, ItemView::Audio { transcript: Some(_), .. })
            )),
            "the note row must be updated in place: {:?}",
            envelopes
                .iter()
                .map(|e| e.ops.iter().map(op_name).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        );
        assert!(
            !envelopes.iter().flat_map(|e| &e.ops).any(|op| matches!(
                op,
                DiffOp::Remove { index } if *index == note_index || *index == hi_index
            )),
            "neither the note nor Hi? may be removed"
        );

        // The transcript is redacted: the note is its plain self again.
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(
                    JoinedRoomBuilder::new(room_id).add_timeline_event(
                        f.redaction(event_id!("$transcript"))
                            .sender(hub)
                            .event_id(event_id!("$redaction")),
                    ),
                );
            })
            .await;
        wait_for(&focused, "the note without its transcript", |rows| {
            by_event(rows, "$note").is_some_and(|i| {
                matches!(
                    rows[i].view,
                    ItemView::Audio {
                        transcript: None,
                        ..
                    }
                )
            })
        })
        .await;

        focused.clear_and_join().await;
    }

    #[test]
    fn an_unread_divider_with_nothing_visible_after_it_is_hidden_until_there_is() {
        use crate::item_view::ItemView;

        let row = |kind: &str| {
            TimelineRow::new(project_item_parts(
                kind,
                Some(&format!("${kind}")),
                kind,
                (kind == "message").then_some("m.text"),
                None,
                Some("@a:hs"),
                None,
                None,
                false,
                Some("hi"),
                None,
                None,
                None,
                Some(1),
                false,
                None,
                None,
                false,
                Vec::new(),
                Vec::new(),
            ))
        };
        let mut hidden = row("message");
        hidden.view = ItemView::None;
        let mut rows = vec![row("message"), row("readMarker"), hidden];
        assert_eq!(rows[1].view, ItemView::UnreadMarker);

        // Only a folded-away row after it: the divider marks nothing.
        assert_eq!(settle_unread_marker(&mut rows), vec![1]);
        assert_eq!(rows[1].view, ItemView::None);
        assert!(settle_unread_marker(&mut rows).is_empty(), "settled");

        // Something visible lands after it: drawn again.
        rows.push(row("message"));
        assert_eq!(settle_unread_marker(&mut rows), vec![1]);
        assert_eq!(rows[1].view, ItemView::UnreadMarker);

        // No divider at all: nothing to do.
        let mut plain = vec![row("message")];
        assert!(settle_unread_marker(&mut plain).is_empty());
    }
}

/// The grouping pass as `emit_ops` puts it on the wire.
#[cfg(test)]
mod grouping_on_the_wire {
    use super::*;
    use crate::event::CoreEvent;
    use std::sync::Mutex as StdMutex;

    struct Recorded(StdMutex<Vec<DiffEnvelope<TimelineRow>>>);
    impl EventSink for Recorded {
        fn emit(&self, event: CoreEvent) {
            if let CoreEvent::TimelineDiff(envelope) = event {
                self.0.lock().unwrap().push(envelope);
            }
        }
    }

    fn message(id: &str, sender: &str, at_ms: u64) -> TimelineRow {
        let mut row = TimelineRow::new(project_item_parts(
            id,
            Some(id),
            "message",
            Some("m.text"),
            None,
            Some(sender),
            None,
            None,
            false,
            Some("hi"),
            None,
            None,
            None,
            Some(at_ms),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        ));
        row.sender_name = sender.into();
        row.sender_short = sender.into();
        row
    }

    /// Runs `ops` through `emit_ops` against a timeline already holding
    /// `before` (settled, as the live state always is). Returns the one
    /// envelope's ops and the state afterwards.
    fn emit(
        before: Vec<TimelineRow>,
        ops: Vec<DiffOp<TimelineRow>>,
    ) -> (Vec<DiffOp<TimelineRow>>, Vec<TimelineRow>) {
        let sink = Arc::new(Recorded(StdMutex::new(Vec::new())));
        let as_sink: Arc<dyn EventSink> = sink.clone();
        let state = Arc::new(Mutex::new((
            0u64,
            crate::timeline_grouping::group_rows(before),
        )));
        let mut seq = SeqCounter::default();
        emit_ops(
            &as_sink,
            &state,
            &crate::hidden_events::HiddenEvents::default(),
            &mut seq,
            "!room:x",
            ops,
        );
        let mut sent = sink.0.lock().unwrap();
        assert_eq!(sent.len(), 1, "one batch, one envelope");
        let envelope = sent.remove(0);
        let rows = state.lock().unwrap().1.clone();
        (envelope.ops, rows)
    }

    /// Mutation seen failing: removing the `settle` call from `emit_ops`
    /// fails the `continues_run` assertion (the second value is sent
    /// ungrouped).
    #[test]
    fn the_wire_carries_grouping_fields() {
        let (ops, _) = emit(
            Vec::new(),
            vec![
                DiffOp::PushBack {
                    value: message("$1", "@a:x", 1_000),
                },
                DiffOp::PushBack {
                    value: message("$2", "@a:x", 2_000),
                },
            ],
        );
        let values: Vec<&TimelineRow> = ops.iter().flat_map(op_values).collect();
        assert_eq!(values.len(), 2, "ops: {ops:?}");
        assert!(!values[0].continues_run && !values[0].ends_run);
        assert!(values[1].continues_run, "the second continues the first");
        assert!(values[1].ends_run);
    }

    /// A page of back-paginated history is one `Append`: its rows carry
    /// their own grouping, so no `Set` repeats them (Review Focus 5).
    ///
    /// Mutation seen failing: removing the `stamp` call fails the equality
    /// with the snapshot; additionally sending a `Set` for every changed
    /// index (no `carried` filter) fails the "no Set for an appended id"
    /// assertion.
    #[test]
    fn a_back_paginated_batch_carries_its_grouping_in_its_own_ops() {
        let before: Vec<TimelineRow> = (0..3)
            .map(|n| message(&format!("$old{n}"), "@a:x", 1_000 * (n + 1)))
            .collect();
        let page: Vec<TimelineRow> = (0..200)
            .map(|n| {
                let sender = if n % 2 == 0 { "@b:x" } else { "@a:x" };
                message(&format!("$new{n}"), sender, 10_000 + n)
            })
            .collect();
        let appended: std::collections::HashSet<String> =
            page.iter().map(|row| row.item.id.clone()).collect();

        let (ops, snapshot) = emit(before, vec![DiffOp::Append { values: page }]);

        for op in &ops {
            if let DiffOp::Set { value, .. } = op {
                assert!(
                    !appended.contains(&value.item.id),
                    "{} was sent twice: in the Append and in a Set",
                    value.item.id
                );
            }
        }
        let DiffOp::Append { values } = &ops[0] else {
            panic!("the page travels as its own Append: {ops:?}");
        };
        assert_eq!(values.len(), 200);
        for value in values {
            let settled = snapshot
                .iter()
                .find(|row| row.item.id == value.item.id)
                .unwrap();
            assert_eq!(
                value.continues_run, settled.continues_run,
                "{}",
                value.item.id
            );
            assert_eq!(value.ends_run, settled.ends_run, "{}", value.item.id);
        }
        // Alternating senders, the first not the old tail's: nothing in
        // the page continues anything, and the old tail is unchanged, so
        // the page is all that is sent.
        assert!(values.iter().all(|row| !row.continues_run));
        assert_eq!(ops.len(), 1, "{ops:?}");
    }

    /// Mutation seen failing: a `Set` for every row (`settled.extend(0..len)`)
    /// fails the op-count assertion; no `settle` call fails the `Set`
    /// (none is sent), and no `stamp` fails the `PushBack` value.
    #[test]
    fn appending_a_message_sets_only_the_row_whose_run_it_ends() {
        let before: Vec<TimelineRow> = (0..3)
            .map(|n| message(&format!("$old{n}"), "@a:x", 1_000 * (n + 1)))
            .collect();
        let (ops, _) = emit(
            before,
            vec![DiffOp::PushBack {
                value: message("$new", "@a:x", 5_000),
            }],
        );
        assert_eq!(ops.len(), 2, "{ops:?}");
        let DiffOp::PushBack { value } = &ops[0] else {
            panic!("{ops:?}");
        };
        assert!(value.continues_run && value.ends_run);
        let DiffOp::Set { index, value } = &ops[1] else {
            panic!("{ops:?}");
        };
        assert_eq!(*index, 2, "the row the new one follows");
        assert!(!value.ends_run, "it no longer ends its run");
    }

    /// A live timeline for the hidden-set tests: one state, one counter, the
    /// sink that records every envelope.
    struct Live {
        sink: Arc<Recorded>,
        state: Arc<Mutex<TimelineState>>,
        hidden: crate::hidden_events::HiddenEvents,
        seq: SeqCounter,
    }

    impl Live {
        fn new(rows: Vec<TimelineRow>) -> Self {
            Self {
                sink: Arc::new(Recorded(StdMutex::new(Vec::new()))),
                state: Arc::new(Mutex::new((0, crate::timeline_grouping::group_rows(rows)))),
                hidden: crate::hidden_events::HiddenEvents::default(),
                seq: SeqCounter::default(),
            }
        }

        /// One `emit_ops`; the envelopes it sent.
        fn emit(&mut self, ops: Vec<DiffOp<TimelineRow>>) -> Vec<DiffEnvelope<TimelineRow>> {
            let sink: Arc<dyn EventSink> = self.sink.clone();
            emit_ops(
                &sink,
                &self.state,
                &self.hidden,
                &mut self.seq,
                "!room:x",
                ops,
            );
            std::mem::take(&mut *self.sink.0.lock().unwrap())
        }

        fn row(&self, index: usize) -> TimelineRow {
            self.state.lock().unwrap().1[index].clone()
        }
    }

    fn set_indices(envelope: &DiffEnvelope<TimelineRow>) -> Vec<usize> {
        envelope
            .ops
            .iter()
            .map(|op| match op {
                DiffOp::Set { index, .. } => *index,
                other => panic!("only Sets expected: {other:?}"),
            })
            .collect()
    }

    fn five_in_a_run() -> Live {
        Live::new(
            (0..5)
                .map(|n| message(&format!("${n}"), "@a:x", 1_000 * (n + 1)))
                .collect(),
        )
    }

    /// Hiding sends a `Set` for the hidden row and the one neighbour whose
    /// flags moved, and unhiding sends the same two back. The three rows
    /// further along are not sent.
    ///
    /// Mutation seen failing: a `Set` for every row (`regrouped.extend(0..len)`)
    /// fails the index assertions; dropping the `hidden.apply` call fails them
    /// too (nothing is sent).
    #[test]
    fn hiding_sends_ops_only_for_the_affected_neighbours() {
        let mut live = five_in_a_run();
        live.hidden.replace(vec!["$0".into()]);
        let sent = live.emit(Vec::new());
        assert_eq!(sent.len(), 1);
        assert_eq!(set_indices(&sent[0]), vec![0, 1], "{:?}", sent[0].ops);
        assert!(live.row(0).hidden);
        assert!(!live.row(1).continues_run, "the next row has a header");

        live.hidden.replace(Vec::new());
        let sent = live.emit(Vec::new());
        assert_eq!(set_indices(&sent[0]), vec![0, 1]);
        assert!(!live.row(0).hidden);
        assert!(live.row(1).continues_run, "restored in place");
        assert_eq!(sent[0].seq, 2);
    }

    /// Re-pushing the same set changes nothing: no envelope, and no sequence
    /// number is used (a gap would read as a dropped event).
    ///
    /// Mutation seen failing: removing the `resettle_only` early return in
    /// `emit_ops` sends an empty envelope and the next seq jumps to 3.
    #[test]
    fn an_unchanged_set_sends_nothing_and_keeps_the_sequence() {
        let mut live = five_in_a_run();
        live.hidden.replace(vec!["$0".into()]);
        assert_eq!(live.emit(Vec::new()).len(), 1);
        live.hidden.replace(vec!["$0".into()]);
        assert!(live.emit(Vec::new()).is_empty());
        let next = live.emit(vec![DiffOp::PushBack {
            value: message("$new", "@b:x", 9_000),
        }]);
        assert_eq!(next[0].seq, 2, "no number was used by the quiet pass");
    }

    /// A row that arrives already hidden carries `hidden` in its own op, and
    /// the row after it is grouped as if it were absent.
    ///
    /// Mutation seen failing: removing `value.hidden = settled.hidden` in
    /// `stamp` sends the arrival undrawn-flag-less.
    #[test]
    fn a_row_arriving_hidden_is_sent_hidden() {
        let mut live = Live::new(vec![message("$0", "@a:x", 1_000)]);
        live.hidden.replace(vec!["$1".into()]);
        let _ = live.emit(Vec::new());
        let sent = live.emit(vec![
            DiffOp::PushBack {
                value: message("$1", "@a:x", 2_000),
            },
            DiffOp::PushBack {
                value: message("$2", "@a:x", 3_000),
            },
        ]);
        let values: Vec<&TimelineRow> = sent[0].ops.iter().flat_map(op_values).collect();
        assert!(values[0].hidden && !values[0].continues_run);
        assert!(
            !values[1].hidden && values[1].continues_run,
            "the run goes on past it"
        );
    }
}

/// Threads, shown in the main timeline (stage 1 of the 2026-12-01 feature-gap
/// update): a reply in a thread says so and drops the quote its sender's
/// client put in only for clients that do not know threads, and a thread's
/// root says how many replies it has.
#[cfg(test)]
mod thread_tests {
    use matrix_sdk::ruma::{room_id, user_id};
    use matrix_sdk::test_utils::mocks::MatrixMockServer;
    use matrix_sdk_test::JoinedRoomBuilder;
    use serde_json::json;

    use super::*;

    fn event(
        id: &str,
        ts: u64,
        content: serde_json::Value,
        unsigned: serde_json::Value,
    ) -> serde_json::Value {
        json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": "@agent_quill:example.org",
            "origin_server_ts": ts,
            "content": content,
            "unsigned": unsigned,
        })
    }

    /// The rows the core projects for a room whose history is `events`.
    async fn rows(events: Vec<serde_json::Value>) -> Vec<TimelineRow> {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        client.event_cache().subscribe().unwrap();
        server
            .mock_room_messages()
            .ok(Default::default())
            .mount()
            .await;
        let room_id = room_id!("!r:example.org");
        let room = server
            .sync_room(&client, {
                let mut joined = JoinedRoomBuilder::new(room_id);
                for e in events {
                    joined = joined.add_timeline_event(
                        serde_json::from_value::<matrix_sdk::ruma::serde::Raw<_>>(e).unwrap(),
                    );
                }
                joined
            })
            .await;
        let timeline = build_sdk_timeline(&room).await.unwrap();
        let own = user_id!("@me:example.org");
        timeline
            .items()
            .await
            .iter()
            .filter_map(|item| project_item(item, own))
            .filter(|row| row.item.event_id.is_some())
            .collect()
    }

    fn by_event<'a>(rows: &'a [TimelineRow], id: &str) -> &'a TimelineRow {
        rows.iter()
            .find(|row| row.item.event_id.as_deref() == Some(id))
            .unwrap_or_else(|| panic!("no row for {id}"))
    }

    fn history() -> Vec<serde_json::Value> {
        vec![
            event(
                "$root",
                1,
                json!({ "msgtype": "m.text", "body": "Shall I ship it?" }),
                json!({ "m.relations": { "m.thread": {
                    "latest_event": event("$r2", 3, json!({ "msgtype": "m.text", "body": "done" }), json!({})),
                    "count": 2,
                    "current_user_participated": false,
                } } }),
            ),
            // What a thread-aware client sends: the thread, plus a quote of
            // the previous message marked as only a fallback.
            event(
                "$r1",
                2,
                json!({ "msgtype": "m.text", "body": "Yes", "m.relates_to": {
                    "rel_type": "m.thread", "event_id": "$root",
                    "is_falling_back": true, "m.in_reply_to": { "event_id": "$root" },
                } }),
                json!({}),
            ),
            // A real reply inside the thread: its quote is meant.
            event(
                "$r2",
                3,
                json!({ "msgtype": "m.text", "body": "done", "m.relates_to": {
                    "rel_type": "m.thread", "event_id": "$root",
                    "is_falling_back": false, "m.in_reply_to": { "event_id": "$r1" },
                } }),
                json!({}),
            ),
            event(
                "$plain",
                4,
                json!({ "msgtype": "m.text", "body": "hello" }),
                json!({}),
            ),
        ]
    }

    #[tokio::test]
    async fn a_thread_root_says_how_many_replies_it_has() {
        let rows = rows(history()).await;
        let root = by_event(&rows, "$root");
        assert_eq!(root.item.thread_replies, Some(2));
        assert_eq!(root.item.thread_root, None);
        assert_eq!(root.thread_note.as_deref(), Some("2 replies in a thread"));
    }

    /// Mutation seen failing: keeping the fallback quote.
    #[tokio::test]
    async fn a_reply_in_a_thread_says_so_and_draws_no_fallback_quote() {
        let rows = rows(history()).await;
        let reply = by_event(&rows, "$r1");
        assert_eq!(reply.item.thread_root.as_deref(), Some("$root"));
        assert!(reply.reply_quote.is_none(), "the fallback is not a quote");
        assert_eq!(
            reply.item.reply_to.as_ref().map(|r| r.event_id.as_str()),
            Some("$root"),
            "the relation itself is kept for what reads it"
        );
        assert_eq!(reply.thread_note.as_deref(), Some("In a thread"));
    }

    #[tokio::test]
    async fn a_real_reply_in_a_thread_keeps_its_quote() {
        let rows = rows(history()).await;
        let reply = by_event(&rows, "$r2");
        assert_eq!(reply.item.thread_root.as_deref(), Some("$root"));
        assert_eq!(
            reply.item.reply_to.as_ref().map(|r| r.event_id.as_str()),
            Some("$r1")
        );
        assert!(reply.reply_quote.is_some(), "a meant quote is drawn");
    }

    #[tokio::test]
    async fn a_message_outside_any_thread_says_nothing() {
        let rows = rows(history()).await;
        let plain = by_event(&rows, "$plain");
        assert_eq!(plain.item.thread_root, None);
        assert_eq!(plain.item.thread_replies, None);
        assert_eq!(plain.thread_note, None);
    }

    /// The JSON body of every message this client sent to the mock server,
    /// waiting a little for the send queue.
    async fn sent_bodies(server: &MatrixMockServer, at_least: usize) -> Vec<serde_json::Value> {
        for _ in 0..100 {
            let bodies: Vec<serde_json::Value> = server
                .server()
                .received_requests()
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|r| {
                    r.method.as_str() == "PUT" && r.url.path().contains("/send/m.room.message/")
                })
                .filter_map(|r| serde_json::from_slice(&r.body).ok())
                .collect();
            if bodies.len() >= at_least {
                return bodies;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("nothing was sent");
    }

    /// Replying to a message inside a thread is a reply within that thread:
    /// a real quote (`is_falling_back: false`), which every thread-aware
    /// client draws. The SDK's default marks it a fallback, which this client
    /// (and Element) would then not draw as a quote at all.
    ///
    /// Mutation seen failing: sending through `Timeline::send_reply`.
    #[tokio::test]
    async fn a_reply_to_a_message_in_a_thread_is_a_reply_within_it() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        client.event_cache().subscribe().unwrap();
        server
            .mock_room_messages()
            .ok(Default::default())
            .mount()
            .await;
        server.mock_room_state_encryption().plain().mount().await;
        server
            .mock_room_send()
            .ok(matrix_sdk::ruma::event_id!("$sent:example.org"))
            .mount()
            .await;
        let room_id = room_id!("!r:example.org");
        server
            .sync_room(&client, {
                let mut joined = JoinedRoomBuilder::new(room_id);
                for e in history() {
                    joined = joined.add_timeline_event(
                        serde_json::from_value::<matrix_sdk::ruma::serde::Raw<_>>(e).unwrap(),
                    );
                }
                joined
            })
            .await;
        struct Quiet;
        impl crate::event::EventSink for Quiet {
            fn emit(&self, _: crate::event::CoreEvent) {}
        }
        let focused = FocusedTimeline::default();
        focused
            .subscribe(&client, room_id.as_str(), std::sync::Arc::new(Quiet))
            .await
            .unwrap();

        focused
            .send_reply(room_id.as_str(), "Agreed", "$r1")
            .await
            .unwrap();
        let sent = sent_bodies(&server, 1).await;
        let relates = &sent[0]["m.relates_to"];
        assert_eq!(relates["rel_type"], "m.thread", "{sent:?}");
        assert_eq!(relates["event_id"], "$root");
        // Absent is the spec's `false`; ruma leaves it out.
        assert_ne!(relates["is_falling_back"], true, "{relates}");
        assert_eq!(relates["m.in_reply_to"]["event_id"], "$r1");

        // A reply to a message in the main timeline starts no thread.
        focused
            .send_reply(room_id.as_str(), "Hi", "$plain")
            .await
            .unwrap();
        let sent = sent_bodies(&server, 2).await;
        let relates = &sent[1]["m.relates_to"];
        assert!(relates.get("rel_type").is_none(), "{relates}");
        assert_eq!(relates["m.in_reply_to"]["event_id"], "$plain");
        focused.clear_and_join().await;
    }

    /// A message that has scrolled out of the loaded timeline is still
    /// known to be in a thread: it is looked up, not assumed outside one.
    ///
    /// Mutation seen failing: deciding from the loaded items alone.
    #[tokio::test]
    async fn a_reply_to_an_unloaded_message_in_a_thread_is_a_reply_within_it() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        client.event_cache().subscribe().unwrap();
        server
            .mock_room_messages()
            .ok(Default::default())
            .mount()
            .await;
        server.mock_room_state_encryption().plain().mount().await;
        server
            .mock_room_send()
            .ok(matrix_sdk::ruma::event_id!("$sent:example.org"))
            .mount()
            .await;
        let old = event(
            "$old",
            1,
            json!({ "msgtype": "m.text", "body": "earlier", "m.relates_to": {
                "rel_type": "m.thread", "event_id": "$oldroot",
                "is_falling_back": true, "m.in_reply_to": { "event_id": "$oldroot" },
            } }),
            json!({}),
        );
        let old = matrix_sdk::deserialized_responses::TimelineEvent::from_plaintext(
            serde_json::from_value(old).unwrap(),
        );
        server
            .mock_room_event()
            .match_event_id()
            .ok(old)
            .mount()
            .await;
        let room_id = room_id!("!r:example.org");
        server
            .sync_room(&client, {
                JoinedRoomBuilder::new(room_id).add_timeline_event(
                    serde_json::from_value::<matrix_sdk::ruma::serde::Raw<_>>(event(
                        "$plain",
                        5,
                        json!({ "msgtype": "m.text", "body": "hello" }),
                        json!({}),
                    ))
                    .unwrap(),
                )
            })
            .await;
        struct Quiet;
        impl crate::event::EventSink for Quiet {
            fn emit(&self, _: crate::event::CoreEvent) {}
        }
        let focused = FocusedTimeline::default();
        focused
            .subscribe(&client, room_id.as_str(), std::sync::Arc::new(Quiet))
            .await
            .unwrap();

        focused
            .send_reply(room_id.as_str(), "Agreed", "$old")
            .await
            .unwrap();
        let sent = sent_bodies(&server, 1).await;
        let relates = &sent[0]["m.relates_to"];
        assert_eq!(relates["rel_type"], "m.thread", "{relates}");
        assert_eq!(relates["event_id"], "$oldroot");
        assert_ne!(relates["is_falling_back"], true, "{relates}");
        focused.clear_and_join().await;
    }

    #[test]
    fn the_note_counts_one_reply_in_the_singular() {
        assert_eq!(
            crate::item_view::thread_note(None, Some(1)).as_deref(),
            Some("1 reply in a thread")
        );
        assert_eq!(crate::item_view::thread_note(None, Some(0)), None);
        assert_eq!(
            crate::item_view::thread_note(Some("$root"), None).as_deref(),
            Some("In a thread")
        );
    }

    #[test]
    fn only_a_marked_thread_quote_is_a_fallback() {
        let fallback = json!({ "content": { "m.relates_to": {
            "rel_type": "m.thread", "event_id": "$root", "is_falling_back": true,
            "m.in_reply_to": { "event_id": "$root" } } } });
        let meant = json!({ "content": { "m.relates_to": {
            "rel_type": "m.thread", "event_id": "$root", "is_falling_back": false,
            "m.in_reply_to": { "event_id": "$r1" } } } });
        let unmarked = json!({ "content": { "m.relates_to": {
            "rel_type": "m.thread", "event_id": "$root",
            "m.in_reply_to": { "event_id": "$r1" } } } });
        let reply =
            json!({ "content": { "m.relates_to": { "m.in_reply_to": { "event_id": "$x" } } } });
        assert!(is_thread_fallback(&fallback));
        assert!(!is_thread_fallback(&meant));
        assert!(
            !is_thread_fallback(&unmarked),
            "the spec's default is not a fallback"
        );
        assert!(!is_thread_fallback(&reply));
    }
}

#[cfg(test)]
mod media_descriptor_tests {
    use matrix_sdk::ruma::events::room::message::{
        FileInfo, FileMessageEventContent, MessageType, RoomMessageEventContent,
    };
    use matrix_sdk::ruma::{event_id, mxc_uri, room_id};
    use matrix_sdk::test_utils::mocks::MatrixMockServer;
    use matrix_sdk_test::{event_factory::EventFactory, JoinedRoomBuilder};

    use super::*;

    struct Quiet;
    impl crate::event::EventSink for Quiet {
        fn emit(&self, _: crate::event::CoreEvent) {}
    }

    /// The type the sender declared travels with the file, so a host can
    /// pick a viewer for it; the name is made safe on the way.
    #[tokio::test]
    async fn a_file_message_is_described_with_its_declared_type() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        client.event_cache().subscribe().unwrap();
        server
            .mock_room_messages()
            .ok(Default::default())
            .mount()
            .await;
        let room = room_id!("!r:example.org");
        let f = EventFactory::new()
            .room(room)
            .sender(matrix_sdk::ruma::user_id!("@agent_quill:example.org"));
        let mut info = FileInfo::new();
        info.mimetype = Some("application/pdf".into());
        let mut file = FileMessageEventContent::plain(
            "report".into(),
            mxc_uri!("mxc://example.org/report").to_owned(),
        );
        file.filename = Some("../../report.pdf".into());
        file.info = Some(Box::new(info));
        let event = f
            .event(RoomMessageEventContent::new(MessageType::File(file)))
            .event_id(event_id!("$file:example.org"));
        let text = f.text_msg("hi").event_id(event_id!("$text:example.org"));
        server
            .mock_sync()
            .ok_and_run(&client, |builder| {
                builder.add_joined_room(
                    JoinedRoomBuilder::new(room)
                        .add_timeline_event(event)
                        .add_timeline_event(text),
                );
            })
            .await;

        let focused = FocusedTimeline::default();
        focused
            .subscribe(&client, room.as_str(), std::sync::Arc::new(Quiet))
            .await
            .unwrap();

        let (_, filename, mimetype) = focused
            .media_descriptor(event_id!("$file:example.org"))
            .await
            .unwrap()
            .expect("a file message has media");
        assert_eq!(filename, "report.pdf");
        assert_eq!(mimetype.as_deref(), Some("application/pdf"));
        assert!(
            focused
                .media_descriptor(event_id!("$text:example.org"))
                .await
                .unwrap()
                .is_none(),
            "a text message has none"
        );
        focused.clear_and_join().await;
    }
}
