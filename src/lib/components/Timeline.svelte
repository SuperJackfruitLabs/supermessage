<script lang="ts">
  // The message pane for the focused room. Virtualized with virtua's
  // `VList`, whose `shift` prop keeps back-pagination — which prepends older
  // history at the top of an already-inverted (newest-at-bottom) list — from
  // jerking the scroll position. virtua's docs: "scroll position will be
  // maintained from the end ... when items are added to/removed from start".
  //
  // `shift` is **per update**, never a constant, and the second half of that
  // same doc sentence is why: "recommended to set to false if modifications
  // occur in the middle or end of the list to prevent unexpected behavior".
  // This list is modified at the end constantly — every message sent or
  // received, and every reaction, since the row key carries the reaction
  // count. It shipped hard-coded `true` and the unexpected behaviour was
  // severe: a sent message moved every cached offset down by its own height
  // and virtua unmounted the rows actually on screen, leaving up to 602px of
  // a 911px viewport with no row painted in it until a manual scroll. So the
  // value comes from `shouldShift` (see `timelineGrouping.ts` for the rule
  // and the measurements), derived in the same pass as the rows it describes
  // — `view` below.
  //
  // `getKey` is `row.key`, never the array index — virtua's README calls out
  // index keys as broken specifically when `shift` is on, since prepending
  // renumbers every existing index.
  //
  // `VList` is driven by `displayRows`, a `$derived` of
  // `timelineStore.items` through `timelineGrouping.ts`'s
  // `groupTimelineItems`, not by `timelineStore.items` directly. That
  // recomputes automatically on every diff (append/prepend/edit) the store
  // folds in, since `$derived` re-runs whenever the reactive values it reads
  // change and the store publishes a genuinely new array on every update
  // (see `diff.ts`'s `applyOps` — it never mutates in place). Grouping is
  // presentation-only: it never mutates, reorders or filters
  // `timelineStore.items` itself, so nothing downstream that still reads
  // that array directly (the scroll-to-bottom effect below, the empty-state
  // check) is affected by it. See `timelineGrouping.ts`'s doc comment for
  // the run-boundary rules and why grouped rows key off the first item in a
  // run rather than something that reshapes on every append.
  //
  // Two independent local guards live here, not in the store:
  //  - `paginating` + `reachedStart` stop back-pagination from firing a
  //    burst of overlapping requests as scroll events fire continuously,
  //    and stop asking once `timelineStore.paginateBack` reports the start
  //    of history has been reached.
  //  - `followBottom` decides whether a newly *appended* item (a live
  //    message, not a paginated-in older one) should pull the view down to
  //    it. Only true when the reader was already at/near the bottom, so
  //    scrolling up to read history is never yanked back down by an
  //    incoming message.
  //
  // Every item renders something or is deliberately silent — there is no
  // "falls through the template" case. `core::item_view` classifies each
  // item into a render decision (bubble / emote / system line / placeholder
  // / nothing); this component only switches on that decision, it never
  // inspects the wire `kind` itself, except for `membershipGroup` rows,
  // which `groupTimelineItems` already reduced to display text. See
  // that module's doc comment for why suppression happens here and not in
  // the core.
  //
  // The reading surface (spec §6.3). Peer and own messages are deliberately
  // *asymmetric*, and the asymmetry is the design, not an oversight: these
  // rooms are agents, and what they send is long-form prose — plans,
  // findings, reports — while what the operator sends is a command. So a
  // peer message is an editorial block (no bubble, no border, no fill,
  // left-aligned, sans `--text-body` at a `68ch` measure, a sender line
  // above it) and an own message keeps a tight right-aligned bubble
  // (`--color-accent-soft` ground, `--color-content` text, 6px radius, sans
  // `--text-body-own`, `52ch`). *You type, they write.*
  //   - The asymmetry is one of **register, not geometry** (spec §6.3.0),
  //     and that distinction is the whole of it: tight against airy, a
  //     ground against no ground — never a typeface. Every row — peer block,
  //     own bubble, divider, log line, emote, dispatch card — lays out
  //     inside *one* centred `72ch` reading column, and "right-aligned"
  //     means against that column's right edge, never the viewport's. See
  //     the column wrapper in the markup below for what the viewport-
  //     relative version actually looked like when it was rendered.
  //   - All three message-shaped render kinds (`bubble`/`image`/
  //     `mediaFile`) go through the single `messageBlock` snippet below,
  //     which owns that whole wrapper — the sender/meta line, the reply
  //     quote, reactions, actions, the seen marker and the trailing own
  //     meta line — and takes the branch's distinct middle as a child
  //     snippet. The asymmetry above is therefore expressed exactly once.
  //     (`view.render === "customEvent"` deliberately does *not* go
  //     through it: a dispatch card is left-aligned regardless of sender —
  //     see the dispatch-card note below.)
  //   - The `68ch`/`52ch` measures are set on the block, not on the prose
  //     inside it, for two reasons: the reactions and actions rows live in
  //     the same block and would otherwise be unbounded, and the block is
  //     the flex item that the layout-blowout guard has to sit on anyway
  //     (see the comment on the style block at the foot of this file:
  //     `min-w-0` plus an explicit `max-width`, both, or a wide `<table>`
  //     regrows the document). Note for anyone editing these comments: a
  //     literal `style` *tag* written anywhere inside this script block —
  //     even in a comment, even in backticks — makes `svelte2tsx` treat
  //     the rest of the file as CSS and fail the whole component with
  //     "`<script>` was left open". Name it in prose, as here.
  //     `ch` resolves against the *element's own* font, so each block also
  //     carries the face its body is set in (`font-sans` for both since the
  //     one-voice rewrite, docs/design-language.md §1) and the chrome inside
  //     it names its own face explicitly rather than inheriting.
  //   - `continuesRun` (from `timelineGrouping.ts`, see its doc comment)
  //     collapses a sender run: the sender line and the timestamp are
  //     suppressed and the gap above tightens from 32px to 20px, so five
  //     consecutive paragraphs from one agent read as one piece of writing.
  //     Everything else — reply quote, reactions, actions, seen marker —
  //     still renders. Two things deliberately survive a collapse because
  //     they are not "the timestamp" and losing them would lose real
  //     information: the `edited` marker, and an own message's
  //     `sendingFailed`/`notSentYet` state. Those two numbers are picked
  //     against the 13.5px gap between two paragraphs of a *single*
  //     message and must stay looser than it — see `messageBlock`, which
  //     explains what went wrong when the padding was 2px and the rhythm
  //     was really being carried by the hover-only actions row.
  //   - One voice (docs/design-language.md §1): message bodies, system
  //     lines, placeholders, labels and timestamps are all sans (timestamps
  //     `tabular-nums`); mono is only for code, paths, ids and keys. Nothing
  //     is ever set in capitals. No mono rank is ever italic — `app.css` sets
  //     `font-synthesis: none` and no mono italic is bundled, so an italic
  //     mono string would simply render upright. Italic survives only where
  //     a real italic file exists for the face: sans emotes and `<em>`
  //     inside a message body.
  //
  // The dispatch card (spec §7) is this design's signature element and the
  // one bordered object in the timeline — everything else here is unbordered
  // prose. Every `kind: "customMessage"` item renders as one: Superpipeline
  // cards, runs, station status, and above all permission requests
  // (`docs/matrix-events.md` §G), which are the app's third named
  // differentiator. Four things about it are decisions, not defaults:
  //   - **Left-aligned regardless of `item.isOwn`**, and so deliberately not
  //     built on `messageBlock`. A dispatch is not a remark; it does not
  //     take a side. It occupies the full `68ch` reading measure rather
  //     than shrinking to fit.
  //   - **The event type truncates from the left**, with a leading ellipsis
  //     (`…supermessage.demo.note.v1`), in `displayEventType`
  //     (`core::item_view`) — a pure, unit-tested code-point slice
  //     rather than the `direction: rtl` CSS trick, because the type is a
  //     sender-controlled string and an RTL base direction lets the bidi
  //     algorithm visually reorder a crafted one. See that function's doc
  //     comment.
  //   - **Amber (`--color-signal`) appears here and nowhere else in the
  //     application** (spec §3, §7.1), and only when
  //     `view.view.decision !== null`: the left edge, the ground and the
  //     "Awaiting your decision" label all switch together. Amber means the
  //     operator owes someone an answer — never a warning, an error, or the
  //     newer-schema note, which stays a faint line.
  //   - **The `placeholder` status is not a card**, just the same quiet
  //     centred system line every other unrenderable item gets. A type we
  //     cannot render is not worth a bordered object.
  // Every label, value, prompt and option label is plain-text `{...}`
  // interpolation. `content` is arbitrary JSON from anyone who can send to
  // the room, and `core::custom_events` has already bounded and validated all
  // of it (`bound_fields`, `bound_decision`) before it ever reaches a host.
  // Nothing read out of a custom payload may be rendered as anything but
  // text — not as markup, not as an `href`, not as an `src`, not as a style.
  //
  // Never optimistically appends: `timelineStore.items` is driven entirely
  // by the diff stream (see `timeline.svelte.ts`), including the local echo
  // of a just-sent message. This component only ever reads that store.
  //
  // Per-room reset: `+page.svelte` wraps this component in `{#key
  // roomsStore.selectedId}`, so switching rooms remounts it fresh rather
  // than requiring an internal "did the room change" effect — `paginating`,
  // `reachedStart` and `followBottom` all start clean for every room,
  // and virtua's own internal size cache doesn't get reused across two
  // unrelated item sets either. That remount also drops and recreates
  // `mediaCache` below, so a room switch never carries stale in-flight
  // fetches into the new room's item ids.
  //
  // Inline images (`view.render === "image"`): `TimelineItem.media` never
  // carries bytes, only metadata (see its doc comment) — `mediaCache`,
  // mirroring `avatarCache`'s lazy/deduplicated/failure-remembered shape,
  // fetches the actual `data:` URI through `ipc.mediaFetch` the first time
  // a given item is rendered, keyed on the item's event id. `imageBoxStyle`
  // computes the exact same reserved box — from `view.width`/`view.height`,
  // capped to `IMAGE_MAX_WIDTH`/`IMAGE_MAX_HEIGHT` so one huge image can
  // never widen the message block (the same class of bug the security
  // review found with an unconstrained `<table>`, noted below on
  // `.message-html table`)
  // — for both the loading skeleton and the loaded `<img>`, so the swap
  // between them changes nothing about the row's size. That matters more
  // here than an ordinary reflow would: the list is virtualized by `virtua`
  // with `shift` (see the top of this comment), and a row resizing out from
  // under it fights that same scroll-anchoring. Any failure — the core
  // reporting nothing renderable, a rejected fetch, or the `<img>` itself
  // failing to decode — converges on `mediaCache.hasFailed`, which falls
  // back to the plain-text placeholder row, never a broken-image icon.
  //
  // **There is no `{@html}` in this file any more, and there is nothing left
  // here for one to be needed for.** A bubble renders `view.blocks` through
  // `RichText.svelte` — data, not markup — and `core::rich` produced those
  // blocks from whichever of the two paths the message had: a sanitised
  // `formatted_body` from a human's client, or the raw markdown an agent
  // wrote. Every string in a block reaches the DOM through Svelte's default
  // `{...}` escaping.
  //
  // The sanitising itself did not go away, it just stopped being this file's
  // problem to justify. `core::timeline::formatted_html_body` still only
  // populates a formatted body for `format: "org.matrix.custom.html"`, still
  // after ruma's Compat allowlist pass, and `harden_formatted_body` still
  // runs the second, narrower pass that exists because ruma-html 0.8.0 has a
  // real bug in its `<a href>`/`<img src>` scheme check — without it,
  // `<a href="javascript:alert(1)">` survives. That pass removes `<img>` and
  // `<mx-reply>` outright and restricts `<a href>` to
  // `http`/`https`/`mailto`/`matrix`.
  //
  // What changed is where the guarantee has to be argued. It lives in the
  // Rust that produced the blocks, and iOS inherits it rather than
  // re-arguing it. If a future change needs to render something new, give it
  // a block — do not reintroduce an escape hatch here.
  //
  // Replies/reactions (M2, `docs/matrix-events.md` Table A) are interactive
  // as of this pass — editing is still a follow-up. `replyQuote`/
  // `reactionsRow`/`messageActions` below are shared snippets, rendered
  // once by `messageBlock` (see the reading-surface note above) rather than
  // duplicated per branch. Several things worth calling out:
  //   - A reply's parent (`item.replyTo`) may not have loaded —
  //     `replyQuoteView` (`core::item_view`) reduces the SDK's four
  //     `TimelineDetails` states to two outcomes: `available` (something to
  //     quote) or not (render "Original message unavailable", never an
  //     empty quote or a spinner — this build never calls
  //     `Timeline::fetch_details_for_event`, so an unavailable parent will
  //     not resolve itself). A `Ready` parent can *also* have nothing to
  //     quote (redacted, a sticker, a poll, undecryptable, ...) — that
  //     renders `quote.label`, the same short classification text
  //     `core::timeline::reply_parent_label` computes on the Rust side,
  //     rather than a bare sender name with no explanation.
  //   - A reply excerpt and a reaction key are both sender-controlled
  //     strings. The excerpt is already truncated in the core
  //     (`core::timeline::REPLY_EXCERPT_MAX_CHARS`) before it ever crosses
  //     IPC; a reaction key is not (its exact bytes matter for aggregation),
  //     so `displayReactionKey` caps it for *display* only. Both still carry
  //     `break-words` here regardless — truncation bounds the length, not
  //     whether a long space-free run within that bound can still widen the
  //     message block (the exact class of bug `.message-html`'s own
  //     `overflow-wrap: anywhere` exists to prevent; see that block's doc
  //     comment for the 4700px regression this guards against).
  //   - Clicking an existing reaction chip, one of the quick-reaction
  //     buttons in `messageActions`, or "Reply" never mutates
  //     `timelineStore.items` itself — see this file's "Never optimistically
  //     appends" note above, which applies identically here: `Timeline::
  //     toggle_reaction`/`send_reply` add their own local echo, which
  //     arrives back through the same diff stream this component only ever
  //     reads. Adding a second, local update here would double-render,
  //     exactly the bug that note already guards `Composer` against.
  //   - Both controls are gated by `core::item_view::can_reply_or_react` (`core::item_view`):
  //     an item only has a real Matrix event id — which `Timeline::
  //     toggle_reaction`/`send_reply` both require — once the server has
  //     echoed it back, never while it's still a local echo
  //     (`sendState: "notSentYet"`) or failed to send.
  //   - The pending reply target lives in `replyTargetStore`
  //     (`$lib/stores/replyTarget.svelte.ts`), keyed by `roomId` (a prop,
  //     not read off `timelineStore` — see that store's doc comment for why
  //     it must be scoped per room exactly like `Composer`'s drafts, and
  //     what leaking it across a room switch would cost).
  //   - `messageActions`' buttons are revealed on hover *or* focus-within
  //     (`focus-within:opacity-100`, not `hover:opacity-100` alone) — CSS
  //     opacity, not `display: none`, so they stay in the tab order and
  //     reachable by keyboard even while visually faded out; focusing one
  //     (e.g. by tabbing through the timeline) reveals the whole row the
  //     same way hovering the message block does. The `group` class that
  //     drives that hover lives on the block itself (in `messageBlock`),
  //     which is why it still works now that a peer block has no bubble
  //     around it.
  //
  // Links inside that HTML are still plain `<a>` tags in a webview with no
  // browser chrome, so a click on one would otherwise replace this whole
  // app with the target page and leave no way back. Two independent layers
  // guard against that:
  //   1. `messageLinks.ts`'s `handleMessageBodyClick`/`handleMessageBodyAuxClick`,
  //      wired below on every bubble's content for both `onclick` (primary
  //      button, and any keyboard-activated link — both dispatch a real
  //      `click`) and `onauxclick` (middle-click specifically — per UI
  //      Events, a non-primary-button press dispatches `auxclick`, *not*
  //      `click`, so a plain `onclick` handler alone never sees it), route
  //      the click to the system browser via `tauri-plugin-opener` instead.
  //   2. `src-tauri/src/lib.rs`'s `on_navigation` handler on the main
  //      window is the backstop: it refuses any navigation whose origin
  //      isn't the app's own, regardless of what triggered it. That is the
  //      layer that actually makes "the SPA navigates away and the app is
  //      gone" unreachable — layer 1 only covers the click paths this file
  //      knows about today.

  import { onDestroy, tick, untrack, type Snippet } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import { VList, type VListHandle } from "virtua/svelte";
  import Shimmer from "./ai/Shimmer.svelte";
  import { errorMessage } from "$lib/errorMessage";
  import { deleteMessage, mediaDownload, type CustomEventDecision } from "$lib/ipc";
  import { answerDecision } from "./decisionReply";
  import { createAnsweredDecisions } from "$lib/stores/answeredDecisions.svelte";
  import { peerColorVar } from "$lib/peerColor";
  import { timelineStore as appTimelineStore, type TimelineStore } from "$lib/stores/timeline.svelte";
  import EmojiPicker from "./EmojiPicker.svelte";
  import { QUICK_REACTIONS } from "./emojiPicker";
  import { editTargetStore } from "$lib/stores/editTarget.svelte";
  import { replyTargetStore } from "$lib/stores/replyTarget.svelte";
  import { roomsStore } from "$lib/stores/rooms.svelte";
  import { safetyStore } from "$lib/stores/safety.svelte";
  import { report, reportSubjectFor, type ReportSubject } from "$lib/safety";
  import ReportSheet from "./safety/ReportSheet.svelte";

  import { groupTimelineItems, shouldShift, type TimelineDisplayRow } from "./timelineGrouping";
  import { liveStore as appLiveStore, type LiveStore } from "$lib/stores/live.svelte";
  import LiveCard from "./live/LiveCard.svelte";
  import WhatIDid from "./live/WhatIDid.svelte";
  import type { LiveCardServices } from "./live/liveCardServices";
  import { writerName } from "./live/liveCardView";
  import { recordAnchorKey } from "./timeline/recordAnchor";
  import { glide, glideDistance, shouldGlide } from "./timeline/glide";
  import {
    isReaderScroll,
    nextFollowBottom,
    shouldRepin,
    shouldRepinAfterScroll,
    shouldRequestOlder,
    shouldSettleAtBottom,
    shouldShiftNow,
    TAIL_THRESHOLD,
  } from "./timelineFollow";
  import { LOADING_AFTER_MS, paneState } from "./timelinePane";
  import RichText from "./RichText.svelte";
  import MembershipStretch from "./timeline/MembershipStretch.svelte";
  import DispatchCard from "./timeline/DispatchCard.svelte";
  import TurnErrorCard from "./timeline/TurnErrorCard.svelte";
  import VoiceTranscript from "./timeline/VoiceTranscript.svelte";
  import AudioPlayer from "./timeline/AudioPlayer.svelte";
  import { audioPlayback } from "$lib/stores/audioPlayback.svelte";
  import LogLine from "./timeline/LogLine.svelte";
  import UndecryptableGroup from "./timeline/UndecryptableGroup.svelte";
  import JumpToNewest from "./timeline/JumpToNewest.svelte";
  import MessageActions from "./timeline/MessageActions.svelte";
  import { arrivedKeys, isArrivingRender } from "./timeline/arrivals";
  import { HIGHLIGHT_MS, parentIndex, rowEdgeClass } from "./timeline/rowMeta";
  import DeleteConfirm from "./timeline/DeleteConfirm.svelte";
  import UnreadMarker from "./timeline/UnreadMarker.svelte";
  import ReactionsRow from "./timeline/ReactionsRow.svelte";
  import ReplyQuote from "./timeline/ReplyQuote.svelte";
  import ReaderFaces from "./timeline/ReaderFaces.svelte";
  import SenderHeader from "./timeline/SenderHeader.svelte";
  import LongReadDialog from "./timeline/LongReadDialog.svelte";
  import { attributionFor, isLongRead, quoteFor, showsAgentLabel } from "./timeline/messageView";
  import { createReaderLabels } from "./timeline/readerLabel";
  import { createMemberAvatarCache } from "$lib/stores/memberAvatarCache.svelte";
  import { ownMeta, readerFaces, readersFor, revealsTime, type ItemRow } from "./timeline/rowMeta";
  import { handleMessageBodyAuxClick, handleMessageBodyClick } from "./messageLinks";
  import { openUrl } from "@tauri-apps/plugin-opener";
  import { createMediaCache } from "$lib/stores/mediaCache.svelte";
  import { shouldMarkRead } from "./readTracking";
  import { peopleLabel, type RichBlock, type ReplyQuoteView, type TimelineItem } from "$lib/ipc";

  /**
   * The room this pane shows — needed only to scope `replyTargetStore`'s
   * writes (see this file's top-of-script doc comment). `+page.svelte`
   * already remounts this whole component on a room switch (`{#key
   * roomsStore.selectedId}`), so this is always the room whose messages are
   * actually on screen — never stale the way a value read off a
   * non-remounted component (`Composer`) would have to guard against.
   */
  let {
    roomId,
    onOpenRecovery,
    store,
    live,
    liveServices,
    overlay,
  }: {
    roomId: string;
    onOpenRecovery?: () => void;
    /** The store to read. Only stories pass one; the app uses its own. */
    store?: TimelineStore;
    /** The turn mirror to read. Only stories pass one; the app uses its own. */
    live?: LiveStore;
    /** The live card's core calls. Only stories pass them. */
    liveServices?: LiveCardServices;
    /**
     * Floating capsules over the bottom of the list (the dock and the typing pill; iOS
     * `safeAreaInset`, `TimelineView.swift:118-138`). They are drawn over the list, never in
     * its flow, and the list keeps a constant reserve below its last row while this is set, so
     * a capsule coming or going moves nothing.
     */
    overlay?: Snippet;
  } = $props();
  const timelineStore = $derived(store ?? appTimelineStore);
  const liveTurn = $derived(live ?? appLiveStore);

  /**
   * Whether the live card is a row. A boolean on purpose: the mirror's state
   * object is replaced on every streamed delta, and a derivation that read it
   * directly would hand `VList` a new `data` array each time.
   */
  const liveShown = $derived(liveTurn.isLive && !liveTurn.finished);
  /** A finished turn's record is drawn in its answer's row. */
  const recordShown = $derived(liveTurn.finished && liveTurn.summary?.recordLabel != null);

  /** Page size for `timelineStore.paginateBack`, per the task brief. */
  const PAGE_SIZE = 20;

  /**
   * The cap (px) an inline image thumbnail is allowed to occupy, regardless
   * of the message block's own `max-w-[68ch]`/`max-w-[52ch]` — a large
   * image must not blow the block, and with it the whole layout, out past
   * this box. See this file's top-of-script doc comment.
   */
  const IMAGE_MAX_WIDTH = 320;
  const IMAGE_MAX_HEIGHT = 320;
  /** Fallback box shape when the sender's client never reported dimensions. */
  const IMAGE_DEFAULT_ASPECT = 4 / 3;

  const mediaCache = createMediaCache();

  /**
   * How much off-screen content `VList` keeps rendered, in pixels.
   *
   * virtua's default is 200px, tuned for lists whose rows are cheap and
   * uniform. Ours are neither: a row can be a one-line log entry or a
   * multi-paragraph markdown answer with a dispatch card above it, and each
   * one has to be measured before the list knows its height. Flung with a
   * trackpad, the viewport outruns that measurement and the reader sees the
   * gap it leaves — the "messages disappear while scrolling" report.
   *
   * virtua names this exact trade in the prop's own docs: "Lower value will
   * give better performance but you can increase to avoid showing blank items
   * in fast scrolling."
   *
   * This is a tuning number, not an invariant, which is why no test pins it.
   * Roughly three viewport-heights of runway at this app's typical row size —
   * enough to cover a fast fling, while still virtualizing a long room.
   */
  const BUFFER_SIZE = 600;

  let vlist: VListHandle | undefined = $state();

  // The row washed after a jump to a quoted message, for `HIGHLIGHT_MS`.
  let highlightedKey: string | null = $state(null);
  let highlightTimer: ReturnType<typeof setTimeout> | undefined;
  /**
   * Rows that may animate their ground: the washed row and a row still fading
   * back. `transition-colors` lives only on these, so a theme or accent change
   * snaps every row with the rest of the window instead of fading over 800ms.
   */
  let washKeys: ReadonlySet<string> = $state(new Set());
  const washTimers = new Set<ReturnType<typeof setTimeout>>();
  onDestroy(() => {
    clearTimeout(highlightTimer);
    for (const t of washTimers) clearTimeout(t);
  });
  /** Wash fade-out length; matches `duration-[800ms]` on the row. */
  const WASH_FADE_OUT_MS = 800;

  /**
   * Scrolls the quoted message to the centre and washes it (iOS
   * `TimelineCollectionView.swift:921-950`). Animated unless the reader asked
   * for reduced motion. A second jump cancels the first one's fade timer.
   */
  function jumpToParent(eventId: string | null) {
    const i = parentIndex(displayRows, eventId);
    if (i < 0) return;
    // The reader chose to leave the tail; without this the next resize
    // re-pins them straight back to it (as `jumpToUnread` does).
    noteReaderInput();
    followBottom = false;
    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    // virtua's first correction scroll lands inside the tail band of a short
    // list and would switch following back on, after which the resize observer
    // re-pins the jump. Until the glide ends, none of its scroll events may
    // resume following or re-pin (see `endJump`).
    if (!reducedMotion) beginJump();
    vlist?.scrollToIndex(i, { align: "center", smooth: !reducedMotion });
    highlightedKey = displayRows[i]!.key;
    clearTimeout(highlightTimer);
    highlightTimer = setTimeout(() => (highlightedKey = null), HIGHLIGHT_MS);
    const key = highlightedKey;
    washKeys = new Set(washKeys).add(key);
    const done = setTimeout(() => {
      washTimers.delete(done);
      if (highlightedKey === key) return;
      const next = new Set(washKeys);
      next.delete(key);
      washKeys = next;
    }, HIGHLIGHT_MS + WASH_FADE_OUT_MS + 100);
    washTimers.add(done);
  }

  let paginating = $state(false);
  let reachedStart = $state(false);
  // `$state`, not a plain variable: the read-tracking effect further down
  // needs to re-run when this flips (e.g. the reader scrolls back down to
  // the bottom with no new message having arrived) — see that effect's doc
  // comment. `handleScroll` writes it on every scroll event; Svelte's
  // primitive `$state` dirty-checks by value, so re-scrolling within the
  // same "at the bottom" state doesn't itself cause extra work.
  let followBottom = $state(true);

  /**
   * The row keys `VList` was last given. Deliberately a plain variable and
   * not `$state`: nothing renders it, and making it reactive would mean
   * writing a tracked value from inside a `$derived`, which re-invalidates
   * the derivation that just wrote it.
   */
  let previousRowKeys: string[] = [];
  /** The item ids behind the last rows; arrivals are decided on identity, not row keys. */
  let previousItemIds: string[] = [];

  /**
   * Message rows that are rising in (`arrivals.ts`). A plain set, grown by
   * the derivation below and shrunk when a row's animation ends, so a later
   * derivation does not cut a still-running animation short.
   */
  const risingKeys = new Set<string>();
  /** Rows whose rise has finished; keeps a virtua remount from replaying it. */
  const arrivedDone = new SvelteSet<string>();

  /**
   * The membership stretches the reader has opened, by stretch id. The core
   * folds three or more runs into one summary line; which of those lines are
   * open is the reader's, so it lives here and not in the core. Reset when the
   * room changes: another room's stretch ids are not this room's.
   */
  let expanded: ReadonlySet<string> = $state(new Set());
  $effect(() => {
    void roomId;
    return () => {
      expanded = new Set();
    };
  });

  /**
   * The rows `VList` renders, **and** the `shift` value that describes how
   * they changed — derived together, in one pass, on purpose.
   *
   * They have to arrive at virtua in the same update. `shift` is a claim
   * about the `data` handed over alongside it; computing it in a second
   * `$derived` would let virtua see the new rows while still holding the
   * previous frame's answer for how they got there, which is the same class
   * of mistake as the hard-coded `true` this replaces (see `shouldShift`).
   * Returning one object makes that ordering unrepresentable rather than
   * merely unlikely.
   *
   * `groupTimelineItems` recomputes whenever the store publishes a new
   * `items` array; see this file's top-of-script doc comment for why that's
   * automatic and why it never disturbs the raw array itself.
   *
   * Rows reported on this device are the core's to hide: the safety store
   * pushes its set (`safetyStore.pushHidden`), the core groups as if those
   * rows were absent and sends them back marked `hidden`, and the walk skips
   * them. Reporting a message therefore arrives as `Set` ops on `items`, which
   * re-runs this derivation; nothing here filters after grouping.
   */
  let view = $derived.by(() => {
    const rows = groupTimelineItems(timelineStore.items, expanded, { liveTurn: liveShown });
    const keys = rows.map((row) => row.key);
    const dividers = new Set(
      rows.filter((row) => row.type === "item" && row.item.kind === "dateDivider").map((row) => row.key),
    );
    const shift = shouldShiftNow(shouldShift(previousRowKeys, keys, dividers), isScrollable());
    const itemRows = rows.filter((row) => row.type === "item");
    const itemIds = itemRows.map((row) => row.item.id);
    const messageIds = new Set(
      itemRows.filter((row) => isArrivingRender(row.view.render)).map((row) => row.item.id),
    );
    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    // `untrack`: the reader scrolling to or from the newest end must not
    // re-run this derivation, only a change of rows should.
    const following = untrack(() => followBottom);
    for (const id of arrivedKeys(previousItemIds, itemIds, following, (i) => messageIds.has(i), reducedMotion)) {
      risingKeys.add(id);
    }
    previousItemIds = itemIds;
    previousRowKeys = keys;
    return { rows, shift, rising: new Set(risingKeys) };
  });

  let displayRows = $derived(view.rows);

  /** The row that carries the finished turn's record (`recordAnchor.ts`). */
  const anchorKey = $derived(recordShown ? recordAnchorKey(displayRows) : null);

  function riseEnded(id: string) {
    risingKeys.delete(id);
    arrivedDone.add(id);
  }

  /**
   * Whether the wait for this room has outlasted a flinch.
   *
   * A boolean rather than a live millisecond count on purpose: `paneState`
   * only ever compares against one threshold, and a timer that re-renders the
   * pane sixty times a second to answer a yes/no question is the wrong shape.
   * The timeout is cleared whenever the room answers, so a switch that lands
   * promptly never schedules a second render at all.
   */
  let waitedLongEnough = $state(false);

  /**
   * The app's one audio player (`$lib/stores/audioPlayback`). It outlives
   * rows on purpose — virtua unmounts a row scrolled out of view, and a note
   * must not stop because the reader scrolled — but not this pane: leaving
   * the room (this pane is remounted per room) silences whatever was
   * playing in it.
   */
  const player = audioPlayback();
  $effect(() => () => player.stop());

  $effect(() => {
    // Keyed on the room, not on `loaded`: the threshold now gates the *empty*
    // verdict as well as the loading one, so the clock has to keep running
    // after the room answers. This pane is remounted per room
    // (`{#key roomsStore.selectedId}` in `+page.svelte`), so in practice the
    // timer is armed once and cleared on the way out.
    void roomId;
    waitedLongEnough = false;
    const timer = setTimeout(() => {
      waitedLongEnough = true;
    }, LOADING_AFTER_MS);
    return () => clearTimeout(timer);
  });

  /**
   * What this pane is showing: the room, an honest "nothing here", a quiet
   * wait, or an admission that the wait is long. See `timelinePane.ts` — the
   * distinction it draws is between a room with nothing in it and a room that
   * has not answered yet, which this pane could not previously make.
   */
  let pane = $derived(
    paneState({
      loaded: timelineStore.loaded,
      rowCount: displayRows.length,
      waitingMs: waitedLongEnough ? LOADING_AFTER_MS : 0,
    }),
  );

  /** Keys of the rows that end a run: their time (and their readers) show. */
  let runEnds = $derived(
    new Set(
      displayRows.flatMap((row) => (row.type === "item" && row.endsRun ? [row.key] : [])),
    ),
  );

  /** One face per sender, for the readers under an own message. */
  let faces = $derived(readerFaces(displayRows));
  const memberAvatars = createMemberAvatarCache();

  /** "Read by …" per set of readers; the tick re-renders when one is named. */
  let readerTick = $state(0);
  const readerLabels = createReaderLabels(peopleLabel, () => readerTick++);
  function readerLabelFor(readers: { userId: string }[]): string | null {
    void readerTick;
    return readerLabels.label(readers.map((r) => r.userId));
  }

  // `aria-description` (ARIA 1.3) is not in Svelte's attribute types yet.
  const READ_HINT = { "aria-description": "Opens the whole message in a reading view" };

  /** The long read open in the reading view, if any. */
  let reading = $state<{ title: string; blocks: RichBlock[] } | null>(null);
  let readingOpener: HTMLElement | null = null;
  function openReading(opener: HTMLElement, title: string, blocks: RichBlock[]): void {
    readingOpener = opener;
    reading = { title, blocks };
  }
  async function closeReading(): Promise<void> {
    reading = null;
    await tick();
    // After the modal is gone: while it is open the page behind is inert.
    if (readingOpener?.isConnected) readingOpener.focus();
    readingOpener = null;
  }

  // Tracked outside `$state` on purpose: bookkeeping for the effect below,
  // not a value the template reads.
  let previousLastId: string | null = null;

  const dateFormatter = new Intl.DateTimeFormat(undefined, { dateStyle: "medium" });
  const timeFormatter = new Intl.DateTimeFormat(undefined, { timeStyle: "short" });

  function formatDate(ms: number | null): string {
    return ms == null ? "" : dateFormatter.format(new Date(ms));
  }

  function formatTime(ms: number | null): string {
    return ms == null ? "" : timeFormatter.format(new Date(ms));
  }

  /**
   * The exact CSS `width`/`height` (plus a `max-width: 100%` safety net for
   * a narrow window) to reserve for an image thumbnail. Called identically
   * for the loading skeleton and the loaded `<img>` — see this file's
   * top-of-script doc comment for why that identity is load-bearing, not
   * cosmetic.
   *
   * Missing dimensions (`width`/`height` both `null`, or non-positive —
   * defensive against a malformed `ImageInfo`) fall back to a generic
   * `IMAGE_DEFAULT_ASPECT` box rather than collapsing to zero size, which
   * would reserve no space at all and reintroduce the exact reflow this
   * function exists to prevent.
   */
  function imageBoxStyle(width: number | null, height: number | null): string {
    const hasDimensions = width != null && height != null && width > 0 && height > 0;
    const ratio = hasDimensions ? width / height : IMAGE_DEFAULT_ASPECT;
    let boxWidth = hasDimensions ? Math.min(width, IMAGE_MAX_WIDTH) : IMAGE_MAX_WIDTH;
    let boxHeight = boxWidth / ratio;
    if (boxHeight > IMAGE_MAX_HEIGHT) {
      boxHeight = IMAGE_MAX_HEIGHT;
      boxWidth = boxHeight * ratio;
    }
    return `width: ${Math.round(boxWidth)}px; height: ${Math.round(boxHeight)}px; max-width: 100%;`;
  }

  /** A human-readable file size, e.g. `"1.2 MB"`. */
  function formatFileSize(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    const units = ["KB", "MB", "GB", "TB"];
    let value = bytes / 1024;
    let unitIndex = 0;
    while (value >= 1024 && unitIndex < units.length - 1) {
      value /= 1024;
      unitIndex += 1;
    }
    return `${value.toFixed(value < 10 ? 1 : 0)} ${units[unitIndex]}`;
  }

  /**
   * Scrolls to the newest item whenever the tail actually grew (a new
   * message arrived) and the reader was following it — never on a prepend,
   * since a prepend leaves the last item's id unchanged.
   *
   * The trigger check is against `timelineStore.items` (the raw, ungrouped
   * array) — grouping never adds or removes an underlying item, only
   * changes how many *rows* represent them, so the raw last-item id is
   * still the correct "did the tail actually grow" signal. The scroll
   * target index, though, must be `displayRows.length - 1`: `VList` is
   * bound to `displayRows`, and when the newest item just extended an
   * existing membership group, that group is one row, not one row per
   * member — indexing by `items.length` would overshoot past the end of
   * what `VList` actually has.
   */
  $effect(() => {
    const items = timelineStore.items;
    const lastId = items.length > 0 ? items[items.length - 1]!.item.id : null;
    if (lastId === previousLastId) return;

    const isFirstLoadForRoom = previousLastId === null;
    previousLastId = lastId;
    if (items.length === 0 || !(isFirstLoadForRoom || followBottom)) return;

    // `scrollTop`, never virtua's `scrollToIndex`: virtua holds its rendered
    // range until the scroll that call produces, and a room too short to
    // scroll never produces one — Gate identity probe painted no rows at all
    // that way (2026-10-03). The resize observer finishes the landing as rows
    // measure.
    if (isFirstLoadForRoom) followBottom = true;
    void tick().then(repinToTail);
  });

  /**
   * Whether the app window currently has focus — one of `shouldMarkRead`'s
   * (`readTracking.ts`) required conditions, per this task's brief: a
   * background window must never mark a room read just because it's
   * scrolled to the bottom. `document.hasFocus()` (not merely a `blur`
   * having fired) seeds the initial value so a pane that mounts already
   * unfocused — opening the app in the background, say — doesn't start out
   * wrongly `true`.
   */
  let windowFocused = $state(document.hasFocus());

  $effect(() => {
    function updateFocus(): void {
      windowFocused = document.hasFocus();
    }
    window.addEventListener("focus", updateFocus);
    window.addEventListener("blur", updateFocus);
    // Belt and suspenders alongside focus/blur: `visibilitychange` also
    // catches the window being minimized/occluded on platforms where that
    // doesn't reliably fire a DOM `blur` on its own.
    document.addEventListener("visibilitychange", updateFocus);
    return () => {
      window.removeEventListener("focus", updateFocus);
      window.removeEventListener("blur", updateFocus);
      document.removeEventListener("visibilitychange", updateFocus);
    };
  });

  // The id of the newest item this pane has already marked the room read
  // up to — bookkeeping for the effect below, not a value the template
  // reads (same shape as `previousLastId` above). Resets to `null` on every
  // remount (a fresh room, via `+page.svelte`'s `{#key roomsStore.selectedId}`),
  // which is exactly right: a freshly opened room has nothing marked yet.
  let lastMarkedReadId: string | null = null;

  /**
   * Marks the room read exactly when `shouldMarkRead` (`readTracking.ts`)
   * says the reader is genuinely at the live end of the timeline — never
   * merely because this room is the one open. Re-evaluated whenever any of
   * its inputs change: a new item arriving, the reader scrolling to (or
   * away from) the bottom, or the window gaining (or losing) focus.
   *
   * `lastMarkedReadId` is updated *before* the (fire-and-forget) IPC call
   * resolves, not after — otherwise every one of those triggers firing
   * again before the in-flight call returns (e.g. a burst of incoming
   * messages while already at the bottom) would each independently decide
   * "not yet marked" and fire its own redundant `markRead` call. Rolled
   * back on failure so a genuine error (not merely the expected `roomChanged`
   * from a room switch this pane's own remount already makes moot) gets a
   * chance to retry on the next qualifying change instead of being silently
   * treated as done.
   */
  $effect(() => {
    const items = timelineStore.items;
    const lastItemId = items.length > 0 ? items[items.length - 1]!.item.id : null;
    if (
      !shouldMarkRead({
        followBottom,
        windowFocused,
        lastItemId,
        lastMarkedId: lastMarkedReadId,
      })
    ) {
      return;
    }

    lastMarkedReadId = lastItemId;
    void timelineStore.markRead(roomId).catch((err) => {
      console.error("failed to mark room read", err);
      if (lastMarkedReadId === lastItemId) lastMarkedReadId = null;
    });
  });

  async function requestOlderMessages(): Promise<void> {
    paginating = true;
    try {
      // `roomId` is a stable prop for this component's whole lifetime — this
      // pane is remounted (`{#key roomsStore.selectedId}` in `+page.svelte`)
      // on every room switch, unlike `Composer.svelte`, so there is no
      // "reader switched rooms mid-call" case to snapshot against here. It's
      // still passed explicitly, not left for the core to infer from
      // whatever's focused, so a stale call from a just-unmounted instance
      // (its promise still resolving after the reader switched rooms) names
      // the room it was actually issued for and gets rejected as
      // `roomChanged` rather than paginating whatever room is focused now.
      reachedStart = await timelineStore.paginateBack(roomId, PAGE_SIZE);
    } catch (err) {
      console.error("timeline paginateBack failed", err);
    } finally {
      paginating = false;
    }
  }

  /**
   * When the reader last touched the pane — wheel, touch, key or pointer.
   * Only a scroll close behind one of those is theirs (`isReaderScroll`); the
   * rest are virtua measuring, `shift` holding position, or the re-pin below.
   */
  let lastReaderInputAt: number | null = null;

  function noteReaderInput(): void {
    lastReaderInputAt = performance.now();
  }

  /** A smooth jump is gliding: its scroll events are not the reader's, nor layout's. */
  let jumping = false;
  let jumpTimer: ReturnType<typeof setTimeout> | undefined;
  /** Longest a smooth jump is trusted to run before the guard lets go. */
  const JUMP_GUARD_MS = 1500;
  function beginJump(): void {
    jumping = true;
    clearTimeout(jumpTimer);
    jumpTimer = setTimeout(endJump, JUMP_GUARD_MS);
  }
  /**
   * The glide is over: the timeout, a timer rather than `scrollend` because
   * virtua's first, instant correction scroll fires `scrollend` before the
   * smooth one has started.
   */
  function endJump(): void {
    if (!jumping) return;
    jumping = false;
    clearTimeout(jumpTimer);
    const scroller = scrollBox?.firstElementChild as HTMLElement | null | undefined;
    // Landing back inside the tail band resumes following, as any scroll there does.
    if (scroller && scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop < TAIL_THRESHOLD)
      followBottom = true;
  }
  onDestroy(() => clearTimeout(jumpTimer));
  /** The reader's own input: also ends a jump they interrupt. */
  function onReaderInput(): void {
    jumping = false;
    clearTimeout(jumpTimer);
    noteReaderInput();
  }

  /** Puts a following reader back on the newest row; the browser clamps it. */
  function repinToTail(): void {
    const scroller = scrollBox?.firstElementChild as HTMLElement | null | undefined;
    if (scroller) scroller.scrollTop = scroller.scrollHeight;
  }

  /**
   * Sends virtua the scroll event a list shorter than the pane never produces.
   * Two frames late on purpose: virtua attaches its scroll listener a tick
   * after mount, and an event sent from the first resize callback (140ms in)
   * arrived before it and changed nothing.
   */
  function resyncShortList(scroller: HTMLElement): void {
    requestAnimationFrame(() =>
      requestAnimationFrame(() => {
        if (!isScrollable()) scroller.dispatchEvent(new Event("scroll"));
      }),
    );
  }

  /** Whether the content is taller than the pane. Not reactive on purpose. */
  function isScrollable(): boolean {
    return vlist !== undefined && vlist.getScrollSize() > vlist.getViewportSize();
  }

  function maybeRequestOlder(offset: number, readerDriven: boolean): void {
    if (
      shouldRequestOlder({ offset, readerDriven, scrollable: isScrollable(), paginating, reachedStart })
    ) {
      void requestOlderMessages();
    }
  }

  function handleScroll(offset: number): void {
    // Kept current so `unreadAbove` can tell whether the marker is still
    // above the viewport — the only thing the jump button keys off.
    // `findItemIndex` answers "which row is at this offset", and the offset is
    // exactly what this handler is given.
    if (vlist) firstVisibleIndex = vlist.findItemIndex(offset);
    if (!vlist) return;
    const distanceFromBottom = vlist.getScrollSize() - vlist.getViewportSize() - offset;
    const readerDriven = isReaderScroll(lastReaderInputAt, performance.now());
    followBottom = nextFollowBottom(followBottom, distanceFromBottom, readerDriven, jumping);
    if (shouldRepinAfterScroll(followBottom, distanceFromBottom, readerDriven, jumping)) repinToTail();
    maybeRequestOlder(offset, readerDriven);
  }

  /**
   * The box wrapping `VList`, bound so the tail-following observer below can
   * reach virtua's scroller. Null until the list mounts — which is exactly
   * when that observer should start, and why this is what it depends on.
   */
  let scrollBox = $state<HTMLElement | null>(null);

  /**
   * Keep a reader who is at the tail *at* the tail, whatever moves.
   *
   * Two things push the tail under the fold and neither of them is a scroll,
   * so nothing else in this file notices:
   *
   *  - a sibling panel opens and takes height out of this pane (`LiveTurn`
   *    alone takes up to 33vh);
   *  - the content grows — a message arrives, or virtua measures a row it had
   *    been estimating and finds it taller.
   *
   * The second is why this exists rather than leaving it to the arriving-item
   * effect above. That effect fires one `scrollToIndex` a `tick()` after the
   * item lands, which is *before* virtua has measured it: it aims at an
   * estimate, lands short, and nothing re-aims once the real height is known.
   * A 1721px reply arriving that way left the reader looking at their own sent
   * message with the entire answer below the fold. Re-pinning on the size
   * change is immune to that ordering, because it fires again on every
   * correction. See `shouldRepin` for both measurements.
   *
   * It hangs off `scrollBox` rather than the pane, and the first attempt got
   * that wrong in a way worth recording: the pane also holds the jump-to-unread
   * button and the empty state, so its first child is whichever of those
   * happens to be mounted, and an effect keyed on the pane never re-runs when
   * the list finally appears in place of "Nothing here yet." It measured the
   * wrong box and then never measured again — the live panel opened, the tail
   * slid 393px under the fold exactly as before, and the tests still passed
   * because none of this is what a unit test can see.
   */
  $effect(() => {
    const box = scrollBox;
    if (!box) return;
    // virtua's scroller: the only child of a box that wraps only the list.
    const scroller = box.firstElementChild as HTMLElement | null;
    if (!scroller) return;

    const measure = () => ({ viewport: scroller.clientHeight, content: scroller.scrollHeight });

    // Land at the tail rather than travelling to it. The list opens at the
    // newest message, so the first-load scroll has nowhere to go — where
    // before it started at offset 0 and jumped ~9300px once the rows measured.
    // Seeding `previous` from the same measurement keeps that pin from also
    // reading as the first growth.
    scroller.scrollTop = scroller.scrollHeight;
    let previous = measure();

    // Whether the list has yet been landed on its newest row. False until the
    // first content arrives — see `shouldSettleAtBottom`, which explains why
    // arrival cannot be folded into `shouldRepin`.
    let settled = previous.content > 0;
    if (settled) scroller.scrollTop = scroller.scrollHeight;

    const react = () => {
      const next = measure();
      // The card appearing is not the card growing: iOS glides only a cell that
      // was already there (`before` is nil on the first layout), so the card
      // simply arrives and the history makes room at once.
      const cardHeight = liveEl?.offsetHeight ?? 0;
      const existed = lastCardHeight > 0;
      lastCardHeight = cardHeight;
      if (shouldSettleAtBottom(previous, next, settled)) {
        // The rows a room opens with have just landed. Same assignment as the
        // repin below, for the same reason: the bottom is exact.
        scroller.scrollTop = scroller.scrollHeight;
        settled = true;
        previous = measure();
        return;
      }
      if (shouldRepin(previous, next, followBottom)) {
        const before = scroller.scrollTop;
        // Assigning `scrollTop` rather than `scrollToIndex`: the bottom of the
        // scroller is exact and needs no index, no measurement and no guess
        // about which row is last, and the browser clamps it for us. It fires
        // an ordinary scroll event, so `handleScroll` recomputes
        // `followBottom` from the corrected position and agrees.
        scroller.scrollTop = scroller.scrollHeight;
        // The re-pin moved the history up at once; while an answer streams it is
        // drawn back and eased up (iOS's 0.32 s glide, `glide.ts`).
        const distance = existed ? glideDistance(before, scroller.scrollTop) : 0;
        const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
        if (shouldGlide({ streaming: liveShown, following: followBottom, reducedMotion }, distance)) {
          glide(scroller.querySelectorAll<HTMLElement>("[data-testid='timeline-row']"), distance);
        }
      }
      previous = next;
      // A pane the history does not fill cannot be scrolled, so no scroll
      // event will ever ask for more; a resize is the one signal it gets.
      maybeRequestOlder(scroller.scrollTop, false);
      // The same missing event strands virtua: after a measurement or a jump
      // correction it holds its rendered range until the next scroll event,
      // and a list shorter than the pane never sends one. Gate identity probe,
      // Data Diana and Architect Alex all painted no rows at all that way
      // (2026-10-03) with every item loaded, and one scroll event brought the
      // rows back each time. Only when nothing can scroll, so a real scroll
      // is never imitated.
      resyncShortList(scroller);
    };

    const inputs = ["wheel", "touchstart", "touchmove", "keydown", "pointerdown"] as const;
    for (const type of inputs) scroller.addEventListener(type, onReaderInput, { passive: true });

    reactToResize = react;

    // The pane's own height, and the scrolled content's — the two things
    // `shouldRepin` compares. One observer watches both boxes; which one moved
    // is exactly what the predicate works out.
    const observer = new ResizeObserver(react);
    observer.observe(scroller);
    const content = scroller.firstElementChild;
    if (content) observer.observe(content);

    return () => {
      reactToResize = null;
      observer.disconnect();
      for (const type of inputs) scroller.removeEventListener(type, onReaderInput);
    };
  });

  /**
   * The live card's own size, watched directly.
   *
   * The observer above sees the *content* grow only once virtua has measured the
   * card and re-rendered its total height, two frames after the card grew. For
   * those frames the tail is off the bottom by the growth, and the newest line of
   * the answer is cut off. The card overflows its row meanwhile, and the
   * scroller already counts that overflow, so re-pinning from the card's own
   * resize lands the tail in the same frame the text grew. Same predicate, same
   * assignment, same glide — only the trigger is earlier.
   */
  let reactToResize: (() => void) | null = null;
  /** The card's height at the last resize observation; 0 while there is no card. */
  let lastCardHeight = 0;
  let liveEl = $state<HTMLElement | null>(null);
  $effect(() => {
    const el = liveEl;
    if (!el) return;
    const observer = new ResizeObserver(() => reactToResize?.());
    observer.observe(el);
    return () => {
      observer.disconnect();
      lastCardHeight = 0;
    };
  });

  /**
   * The event id whose reaction picker is open, or null.
   *
   * One at a time, and held here rather than per row: the picker floats over
   * the timeline instead of expanding a row, because `VList` measures row
   * heights and a row that grows mid-scroll is the thing that surface handles
   * worst.
   */
  let pickingReactionFor = $state<string | null>(null);

  /** The event whose media is being saved, so its own button can say so. */
  let savingMedia = $state<string | null>(null);

  /**
   * What to say under the row once a save finished — where it went, or why it
   * did not.
   *
   * In place rather than as a banner: the reader asked about *this* file, and
   * a path only means anything next to the thing it is a path to. This app has
   * no toast surface, and inventing one for a line of text would be a bigger
   * change than the feature it serves.
   */
  let saveNote = $state<{ eventId: string; text: string; failed: boolean } | null>(null);

  /**
   * Saves a message's media to a path the reader chooses.
   *
   * The dialog is opened on the Rust side (`Session::media_download`), so this
   * hands over an event id and nothing else — a path named here would be a
   * path the webview controls.
   *
   * A cancelled dialog resolves to null and says nothing: the reader knows
   * they cancelled, and announcing it would be noise.
   */
  async function saveMedia(eventId: string | null, filename: string): Promise<void> {
    // Same reasoning as `handleToggleReaction`: media is fetched by event id,
    // and a local echo has none.
    if (eventId === null || savingMedia !== null) return;
    savingMedia = eventId;
    saveNote = null;
    try {
      const path = await mediaDownload(eventId);
      if (path !== null) saveNote = { eventId, text: `Saved to ${path}`, failed: false };
    } catch (err) {
      const reason = errorMessage(err);
      saveNote = { eventId, text: `Could not save ${filename}: ${reason}`, failed: true };
    } finally {
      savingMedia = null;
    }
  }

  /**
   * Where the unread marker sits in `displayRows`, or -1 when there is none.
   *
   * The SDK inserts the marker at most once, at the boundary between read and
   * unread, so this is a lookup rather than a computation. -1 rather than null
   * because it feeds `scrollToIndex` directly.
   */
  /** The topmost row the viewport currently shows, written by `handleScroll`. */
  let firstVisibleIndex = $state(0);

  const unreadIndex = $derived(
    displayRows.findIndex((row) => row.type === "item" && row.item.kind === "readMarker")
  );

  /**
   * Whether the marker has scrolled off the top.
   *
   * `firstVisibleIndex` is written by `handleScroll`, so this recomputes as
   * the reader moves. The button exists for one situation — you opened a room
   * with unread messages and were dropped at the bottom — and must not sit
   * there once the line it points at is on screen.
   */
  const unreadAbove = $derived(unreadIndex >= 0 && firstVisibleIndex > unreadIndex);

  function jumpToUnread(): void {
    if (unreadIndex < 0) return;
    // The reader chose to leave the tail; without this the next resize would
    // re-pin them straight back to it.
    noteReaderInput();
    followBottom = false;
    vlist?.scrollToIndex(unreadIndex, { align: "start" });
  }

  /**
   * The route back to the newest message.
   *
   * `followBottom` is already maintained by `handleScroll` — it is what
   * decides whether a newly appended item scrolls the pane — so "away from
   * the bottom" needed no new state, only a reader.
   *
   * `displayRows.length - 1` rather than `items.length - 1`, for the reason
   * the tail-following effect above spells out: `VList` is bound to
   * `displayRows`, and a membership group is one row however many members it
   * holds, so indexing by items overshoots the end of what `VList` has.
   */
  function jumpToNewest(): void {
    if (displayRows.length === 0) return;
    followBottom = true;
    vlist?.scrollToIndex(displayRows.length - 1, { align: "end" });
  }

  /**
   * Toggles `key` as a reaction on `eventId`. Never mutates
   * `timelineStore.items` itself — see this file's top-of-script doc
   * comment for why the local echo arriving back through the diff stream is
   * what actually updates the chip, not this function.
   */
  async function handleToggleReaction(eventId: string | null, key: string): Promise<void> {
    // `null` while the message is still a local echo. A reaction addresses an
    // event, and there is no event yet — the affordance is already hidden in
    // that state (`canReplyOrReact`), so reaching here means something raced,
    // and doing nothing is the correct answer rather than sending a reaction
    // against an id the homeserver has never heard of.
    if (eventId === null) return;
    try {
      // Same reasoning as `requestOlderMessages`'s `roomId` argument: stable
      // for this component's lifetime, passed explicitly so a stale toggle
      // from a just-unmounted instance is rejected rather than landing
      // against whatever room is focused when it finally resolves.
      await timelineStore.toggleReaction(roomId, eventId, key);
    } catch (err) {
      console.error("failed to toggle reaction", err);
    }
  }

  /**
   * Starts (or replaces) the pending reply target for `roomId`. Scoped per
   * room in `replyTargetStore` — see that store's doc comment and this
   * file's top-of-script comment for why a reply target must never be
   * allowed to follow the reader across a room switch the way a stale
   * composer draft once did.
   */
  function startReply(row: ItemRow): void {
    replyTargetStore.set(roomId, replyTargetStore.fromItem(row));
  }

  /**
   * Starts an edit of one of your own messages. The composer picks it up from
   * `editTargetStore`; a row that is not editable starts nothing.
   */
  function startEdit(row: ItemRow): void {
    const edit = editTargetStore.fromRow(row);
    if (edit) editTargetStore.set(roomId, edit);
  }

  /** What the open report sheet is about, if it is open. */
  let reporting = $state<ReportSubject | null>(null);
  /** The More button the report was started from; the sheet returns focus to it. */
  let reportOpener = $state<HTMLElement | null>(null);

  /** Opens the report sheet for someone else's message; a row with no event or sender opens nothing. */
  async function startReport(row: ItemRow, opener: HTMLElement | null): Promise<void> {
    const subject = await reportSubjectFor(row, roomId);
    if (subject === null) return;
    reportOpener = opener;
    reporting = subject;
  }

  /** The own message awaiting delete confirmation, if the dialog is open. */
  let deleting = $state<ItemRow | null>(null);

  /**
   * Copies the message's text. A clipboard the webview refuses is not worth
   * a failure notice: the text is on screen and selectable either way.
   */
  async function copyMessage(row: ItemRow): Promise<void> {
    if (row.item.body === null || row.item.body === "") return;
    try {
      await navigator.clipboard.writeText(row.item.body);
    } catch (err) {
      console.error("failed to copy message", err);
    }
  }

  /** Redacts the confirmed message; throws on failure so the dialog can say so. */
  async function confirmDelete(): Promise<void> {
    const eventId = deleting?.item.eventId ?? null;
    if (eventId === null) {
      deleting = null;
      return;
    }
    await deleteMessage(roomId, eventId);
    deleting = null;
  }

  /** Answers given on this device, held here because a virtualised row remounts. */
  const answeredDecisions = createAnsweredDecisions();

  /** Gate answers carry the core's subject and the Matrix event address. */
  function onDecide(
    eventId: string | null,
    decision: CustomEventDecision,
    optionId: string,
    comment: string | null,
  ): Promise<boolean> {
    return answerDecision(roomId, eventId, decision, optionId, comment);
  }

  /**
   * Selects `targetRoomId` in-app, for a matrix.to/`matrix:` link inside a
   * rendered message body that addresses a room the account is already in —
   * see `messageLinks.ts`'s top-of-module doc comment for the full routing
   * decision. Bound explicitly at the `onclick`/`onauxclick` call sites
   * below, rather than relied on as a default: `handleMessageBodyClick`/
   * `handleMessageBodyAuxClick` default `selectRoom` to an inert no-op
   * precisely so importing `messageLinks.ts` never has to construct the real
   * `roomsStore` singleton (see that file's doc comment) — this component is
   * the one place that's safe, since it's a real Svelte component, not a
   * unit-tested plain module.
   */
  function selectKnownRoom(targetRoomId: string): void {
    roomsStore.select(targetRoomId);
  }

  /** Every room id the account is currently in, for `resolveInAppRoomId`'s
   * membership check. See {@link selectKnownRoom}'s doc comment.
   *
   * Known limitation since the spaces rail landed, recorded rather than
   * hidden: while a space is selected the roster is *filtered*, so a link to
   * a joined room outside that space no longer resolves in-app and falls
   * through to opening matrix.to instead. It degrades rather than breaks,
   * and there is no unfiltered room-id source in the core's command surface
   * to consult — `rooms_resync` serves the filtered list too. If in-app
   * routing across spaces matters later, that is a core change, not a
   * webview one. */
  function knownRoomIds(): readonly string[] {
    return roomsStore.rooms.map((row) => row.room.id);
  }
</script>

{#snippet messageBlock(row: ItemRow, content: Snippet)}
  {@const item = row.item}
  {@const continuesRun = row.continuesRun}
  {@const ends = runEnds.has(row.key)}
  {@const mv = row}
  <!--
    The single wrapper every message-shaped render kind
    (`bubble`/`image`/`mediaFile`) shares — see this file's top-of-script
    doc comment for the reading-surface design this expresses, and why it
    is one snippet rather than the three verbatim copies it replaces.
    `content` is the branch's distinct middle, nothing else.

    Layout-blowout guard, both halves, on the block itself: an explicit
    `max-width` (`68ch` peer / `52ch` own) *and* `min-w-0`. The block is a
    flex item of the row below, so its automatic minimum size is its
    content's min-content size, which silently overrides `max-width`
    unless it opts out with `min-width: 0` — without both, one wide
    `<table>` regrows the document past the viewport. See the `<style>`
    block's comment for the measured regression.

    The block also carries its own face (`font-sans`, peer and own alike)
    rather than leaving it to a descendant, because `ch` resolves
    against the element's own font: `68ch` has to be 68 characters of the
    face the prose is actually set in, or it is not a reading measure.
    Every piece of chrome nested inside names its face explicitly.
  -->
  <!--
    Vertical rhythm (iOS `TimelineRowView.swift:373-375`): 2px inside a run,
    12px between turns. The action pill no longer sits in this gap: it
    straddles the block's own top edge, so on hover its upper half overlaps
    the previous row's bottom 12–14px (including that row's reaction chips
    and meta line). The first and last rows reserve room for it
    (`rowEdgeClass`), so the padding can be the real rhythm.
  -->
  <!--
    Three nested elements, each earning its place — this is not one wrapper
    too many:

    1. The **row** carries the vertical rhythm and, since the reaction and
       action rows were detached, the `group` class. `group` has to live
       out here now: `messageActions` is revealed by `group-hover`, and if
       `group` stayed on the container the pointer would leave it the
       moment it reached the very row it was revealing. One consequence,
       accepted deliberately: the hover target is now the full column
       width rather than the message's own box. For a peer block, which
       has no bubble to aim at, that is the better target anyway.
    2. The **alignment row** is a row-direction flex container whose single
       item is the message container. It exists to keep the container a
       flex item of a *row*-direction parent, which is precisely the
       relationship the layout-blowout guard is written against: in a
       column-direction parent `min-width: auto` would not apply to the
       cross axis and `min-w-0` would quietly stop being load-bearing.
       Do not collapse this into the row with `items-end`/`items-start`.
    3. The **container** is the message itself.

    Reactions and actions render *after* the alignment row, on the column
    (sheet) ground rather than inside the container — chrome does not sit
    inside content, the same rule that keeps mono off prose and
    `.selectable` off chrome. The timestamp and the seen marker stay
    inside: those annotate the message rather than acting on it. Both
    detached snippets render nothing at all when there is nothing to show,
    so a message with no reactions and no available actions still
    contributes exactly its own height and the rhythm above is untouched.
  -->
  <!--
    `relative` anchors the action pill and the hover time. They share the
    top edge, so the time is offset below the pill's half (see `revealsTime`'s
    element) rather than competing with it.
  -->
  <div class="group relative flex flex-col {continuesRun ? 'pt-0.5' : 'pt-3'}">
    {#if revealsTime(row, ends)}
      <!-- The row's own label carries the time; this is the quiet reveal
           (iOS `TimelineCollectionView.swift:664-669`). Peer rows hang it in
           the right gutter, below the pill's lower half. -->
      <time
        datetime={item.timestampMs === null ? undefined : new Date(item.timestampMs).toISOString()}
        title={formatTime(item.timestampMs)}
        aria-hidden="true"
        class="pointer-events-none absolute font-sans text-meta tabular-nums text-content-faint opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 {item.isOwn
          ? 'top-0 left-0'
          : 'top-4 right-0'}"
      >
        {formatTime(item.timestampMs)}
      </time>
    {/if}
    <div class="flex {item.isOwn ? 'justify-end' : 'justify-start'}">
      <div
        class="flex min-w-0 flex-col text-content {item.isOwn
          ? 'max-w-[52ch] rounded-control bg-accent-soft px-3 py-2 font-sans text-body-own'
          : 'max-w-[min(68ch,600px)] rounded-control bg-surface-raised px-3 py-2 font-sans text-body'}"
        data-testid={item.isOwn ? undefined : "message-card"}
      >
        {#if !item.isOwn && !continuesRun}
          <!--
            The peer sender line: name and timestamp on one baseline, both
            sans (timestamp `tabular-nums`), design-language §1. The timestamp sits immediately after the
            name rather than pushed to the block's right edge — the block is
            shrink-to-fit, so a right edge would wander with the message's
            own width and strand the time far from the name it belongs to.
            The name `truncate`s (and so, as on the reply quote above, needs
            no `break-words`: `truncate` never wraps in the first place),
            which is what keeps a long display name from pushing the
            timestamp out of view.

            A collapsed continuation drops this line entirely; its "edited"
            marker goes under the text instead.
          -->
          <!-- The same header heads a message, an audio row and a failed turn:
               all three render through this snippet. The core's name for the
               sender, as iOS shows it; the runtime joins it only where the core
               says it must (`showsRuntime`), and stays in the tooltip. -->
          <SenderHeader
            name={attributionFor(mv)}
            title={row.senderName}
            initial={row.senderInitial}
            face={item.senderAvatar ? memberAvatars.get(item.senderAvatar) : null}
            color={item.sender ? peerColorVar(item.sender) : undefined}
            isAgent={showsAgentLabel(mv)}
            time={formatTime(item.timestampMs)}
            edited={item.edited}
          />
        {/if}
        {#if row.key === anchorKey && liveTurn.summary?.recordLabel}
          <!-- Between the sender's line and the text (iOS `TimelineCollectionView.swift:612-614`). -->
          <WhatIDid label={liveTurn.summary.recordLabel} thought={liveTurn.thought} steps={liveTurn.steps} />
        {/if}
        <ReplyQuote
          quote={quoteFor(mv)}
          isOwn={item.isOwn}
          onJump={parentIndex(displayRows, item.replyTo?.eventId ?? null) >= 0
            ? () => jumpToParent(item.replyTo?.eventId ?? null)
            : null}
        />
        {@render content()}
        {#if !item.isOwn && continuesRun && item.edited}
          <p class="mt-1 font-sans text-meta text-content-faint">edited</p>
        {/if}
      </div>
    </div>
    <ReactionsRow item={item} interactive={row.canReplyOrReact} alignEnd={item.isOwn} overlap={item.isOwn} onToggle={handleToggleReaction} />
    {#if item.isOwn}
      {@const meta = ownMeta(row, ends)}
      {@const readers = readersFor(item, faces)}
      {#if meta.state !== null || meta.edited || meta.showTime || readers.length > 0}
        <!--
          The own message's quiet line, under the bubble: send state, "edited",
          the time, then who has read it (iOS `TimelineRowView.swift:334-371`).
          A failed or in-flight send always speaks, mid-run included — hiding
          it would hide a failed send. `--color-danger` is the palette's token
          for that (spec §3). Faint, because it sits on the sheet ground now,
          not on the bubble's tinted one.
        -->
        <p
          class="mt-1 flex items-center justify-end gap-2 font-sans text-meta tabular-nums {meta.state === 'Not sent'
            ? 'text-danger'
            : 'text-content-faint'}"
        >
          {#if meta.state === "Not sent"}<span aria-hidden="true">!</span>{/if}
          {#if meta.state}<span>{meta.state}</span>{/if}
          {#if meta.edited}<span>edited</span>{/if}
          {#if meta.showTime}<span>{formatTime(item.timestampMs)}</span>{/if}
          <ReaderFaces {readers} label={readerLabelFor(readers)} faceFor={(mxc) => memberAvatars.get(mxc)} />
        </p>
      {/if}
    {/if}
    <MessageActions row={row} {pickingReactionFor} onStartReply={startReply} onToggleReaction={handleToggleReaction} onPickReaction={(id) => (pickingReactionFor = id)} onCopy={copyMessage} onEdit={startEdit} onDelete={(r) => (deleting = r)} onReport={startReport} />
  </div>
{/snippet}

<div class="relative min-h-0 flex-1">
  {#if overlay}
    <!-- Over the list, on the 72ch reading column; only the capsules take the pointer. -->
    <div class="pointer-events-none absolute inset-x-0 bottom-0 z-10 flex justify-center px-3 pb-1" data-testid="timeline-overlay">
      <div class="flex w-full max-w-[72ch] flex-col items-start gap-1">
        {@render overlay()}
      </div>
    </div>
  {/if}
  {#if reading !== null}
    <LongReadDialog title={reading.title} blocks={reading.blocks} onClose={() => void closeReading()} />
  {/if}
  {#if deleting !== null}
    <DeleteConfirm onConfirm={confirmDelete} onCancel={() => (deleting = null)} />
  {/if}
  {#if reporting !== null}
    {@const subject = reporting}
    <ReportSheet
      {subject}
      opener={reportOpener}
      isBlocked={(userId) => safetyStore.isBlocked(userId)}
      onSend={(reason, alsoBlock) => report(subject, reason, alsoBlock)}
      onClose={() => (reporting = null)}
    />
  {/if}
  {#if unreadAbove}
    <!--
      Only while the line is off the top. It exists for one situation — you
      opened a room with unread messages and were dropped at the bottom — and a
      button that stayed put once the thing it points at is on screen would be
      chrome, not navigation.
    -->
    <div class="pointer-events-none absolute inset-x-0 top-2 z-20 flex justify-center">
      <button
        type="button"
        onclick={jumpToUnread}
        class="pointer-events-auto rounded-pill border border-accent/40 bg-surface px-3 py-1 text-ui text-accent shadow-overlay transition-colors hover:bg-surface-raised"
      >
        Jump to unread
      </button>
    </div>
  {/if}

  {#if !followBottom}
    <!--
      The web had no way back to the newest message. Both mobile platforms
      have one; here, scrolling up was a one-way trip, and the iOS source says
      why in a comment that reads the same in a browser: "scrolling through
      history with no route home is the thing that makes a long room feel like
      a trap."

      Bottom-right and only while scrolled away, matching Android's placement
      and the unread pill's own rule above it — a button that stayed put once
      you are already at the bottom would be chrome, not navigation.
    -->
    <div class="pointer-events-none absolute bottom-4 right-4 z-20">
      <JumpToNewest onJump={jumpToNewest} />
    </div>
  {/if}

  {#if pane !== "rows"}
    <!--
      `bg-surface-sunken` here too, so the pane's ground is the field whether
      or not there is anything on the sheet — see the scroller below.

      Three states share this box on purpose, and it is the same box each
      time: switching between them changes only the words, never the ground,
      so a room arriving is one fade rather than a sequence of layouts. See
      `timelinePane.ts` for why `settling` says nothing at all.
    -->
    <div class="flex h-full items-center justify-center bg-surface-sunken">
      {#if pane === "empty"}
        <p class="fade-in text-ui text-content-muted">Nothing here yet.</p>
      {:else if pane === "loading"}
        <!--
          A sweep rather than a static line: this appears only when the pane
          has been waiting past `LOADING_AFTER_MS`, so by the time a reader
          sees it they are already wondering whether anything is happening.
          Motion answers that; a still label does not. See `ai/Shimmer.svelte`.
        -->
        <Shimmer
          class="fade-in text-ui"
          contentLength={21}>Loading conversation…</Shimmer
        >
      {/if}
    </div>
  {:else}
    <!--
      A plain box around the list, bound so the tail-following observer can
      reach virtua's scroller deterministically. `VList` is a component and
      `bind:this` on it yields a `VListHandle`, which exposes no element; and
      the pane above holds the jump button and the empty state as well, so
      "the pane's first child" is whichever of those happens to be mounted.
      This wrapper contains exactly one thing, and `h-full` keeps the list's
      `height: 100%` resolving against the same box it did before.
    -->
    <div bind:this={scrollBox} class="fade-in h-full {overlay ? 'bg-surface-sunken pb-[4.5rem]' : ''}" data-testid="timeline-scrollbox">
    <VList
      bind:this={vlist}
      data={displayRows}
      getKey={(row: TimelineDisplayRow) => row.key}
      shift={view.shift}
      bufferSize={BUFFER_SIZE}
      onscroll={handleScroll}
      class="timeline-scroller bg-surface-sunken"
    >
      {#snippet children(row: TimelineDisplayRow, index: number)}
        <!--
          The reading column (spec §6.3.0). *Every* row lays out inside one
          centred `72ch` column: peer blocks align to its left edge, own
          bubbles to its right edge, and dividers, log lines, emotes and
          dispatch cards centre within it. Wrapping here — around the whole
          row body rather than per branch — is what lets the `customEvent`
          card inherit the same anchoring without that branch being touched.

          This replaced viewport-relative alignment after the first
          implementation was rendered and reviewed: at 1905px a reply sat
          599px from the message it answered, in the very case where it
          quotes its parent by name, and the pane read as two unrelated
          columns with a void between them that grew with the window. The
          own/peer asymmetry this design wants is one of *register* — tight
          against airy, a ground against no ground (one face for both, docs/design-language.md §1) —
          and every bit of that survives inside a shared column. The
          horizontal distance was never carrying meaning.

          `font-sans text-body` on the column is load-bearing, not
          inherited decoration: `ch` resolves against the element's own
          font and size, so this is what makes the column's `72ch` and the
          peer block's `68ch` the same unit and the two numbers actually
          comparable. Measured in the inherited 16px instead, `72ch` would
          be a coincidence rather than a relationship. Nothing depends on inheriting the face: every
          descendant already names its own (`messageBlock`, `logLine`, the
          date divider, the emote and the dispatch card all set theirs).

          **The sheet.** The column carries `--color-surface` and the
          scroller behind it carries `--color-surface-sunken`, so the
          reading column is the one lit surface in the window and the space
          either side of it is a considered field rather than 1050px of
          inert nothing (which is what a flat ground looked like at 1905px
          once the column landed). The roster and the composer are already
          `--color-surface-sunken`, so the field is continuous with them
          and the app reads as a three-level stack: sunken field, surface
          sheet, raised card. No hairline on the sheet's edges — checked
          both ways at 1905px and 700px in both themes, and the tone step
          alone is cleaner; a border turned the sheet into a boxed panel
          and started competing with the dispatch card, which is supposed
          to be the timeline's only bordered object.

          The sheet owns its own gutter, which is why the scroller above no
          longer carries `px-4`. Each `max-w` is its padding plus 72ch
          rather than a bare `72ch`, because Tailwind's `box-sizing:
          border-box` would otherwise take the margins *out of* the 72ch
          and clamp the peer block's own 68ch measure to whatever was left;
          widening by exactly the padding keeps the content box at 72ch at
          every width. The margins narrow below `lg`, where the pane is too
          narrow for a field to exist at all: at 700px the sheet fills the
          pane and 32px of margin would be 79px of reading width bought for
          8px of field either side. Measured: content box 566px at 1905px,
          and 380px at 700px — exactly what it was before the sheet, so a
          narrow window pays nothing for this.

          Vertical padding is deliberately *not* set here. Rows already
          carry their own top padding (32px new block / 20px continuation)
          and the sheet is continuous down the whole scroll height, so
          per-row vertical padding would not add margins to a page — it
          would add a gap between every pair of rows and double-count
          against a rhythm that was measured. See the report for the
          rendered check that this reads as a sheet and not a stripe.
        -->
        <!--
          The first and last rows reserve 16px (`rowEdgeClass`): the action pill
          straddles its block's top edge, so half of it (about 14px) overhangs
          upward. On the first loaded row that overhang would be clipped by the
          scroller; on the last, the block can be shorter than the pill. This
          replaces the old `pb-8` on the newest row, which reserved the gap the
          bar used to sit in and was overrun when the bar wrapped to two lines
          (47px against 32px, measured 2026-10-22 at 150% text size).
        -->
        <!--
          `data-testid` is the handle the driven UI test selects rows by
          (`e2e/timeline-rows.spec.ts`). It is here rather than on any inner
          branch because the invariants worth testing are about ROWS — a
          message row with no text in it, a row with no height — and those are
          properties of this box whatever it ends up containing.
        -->
        <div
          data-testid="timeline-row"
          onanimationend={(e) => {
            if (e.target === e.currentTarget && row.type === "item") riseEnded(row.item.id);
          }}
          class="mx-auto w-full max-w-[calc(72ch+2rem)] min-w-0 px-4 font-sans {washKeys.has(row.key) ? 'transition-colors motion-reduce:transition-none ' + (row.key === highlightedKey ? 'duration-150' : 'duration-[800ms]') : ''} {row.key === highlightedKey ? 'bg-accent-soft' : 'bg-surface'} {row.type === "item" && view.rising.has(row.item.id) && !arrivedDone.has(row.item.id) ? 'row-arrive' : ''} text-body lg:max-w-[calc(72ch+4rem)] lg:px-8 {rowEdgeClass(
            index,
            // The live card is not a message row: the last message keeps its
            // reserve (and its height) while the card comes and goes under it.
            row.type === "liveTurn" ? displayRows.length : displayRows.length - (liveShown ? 1 : 0),
          )}"
        >
          {#if row.type === "membershipGroup"}
            <!--
              A collapsed run of consecutive membership changes — see
              `timelineGrouping.ts`. Literally the same row as an ungrouped
              `system` line, because it renders through the same `logLine`
              snippet rather than a copy of its markup.
            -->
            <LogLine text={row.text} />
          {:else if row.type === "membershipStretch"}
            <!--
              Three or more membership runs the core folded into one summary
              line. Opening adds its id to `expanded`, and the walk then draws
              each run's own sentence in its place.
            -->
            <MembershipStretch text={row.text} onOpen={() => (expanded = new Set(expanded).add(row.key))} />
          {:else if row.type === "undecryptableGroup"}
            <UndecryptableGroup count={row.count} {onOpenRecovery} />
          {:else if row.type === "liveTurn"}
            <!--
              The turn in progress: one card at the newest end, inside the
              same column as the messages. Outer vertical padding 6 (iOS
              `LiveTurnView.swift:121`).
            -->
            <div class="py-1.5" bind:this={liveEl}>
              <LiveCard
                summary={liveTurn.summary}
                steps={liveTurn.steps}
                thought={liveTurn.thought}
                answer={liveTurn.answer}
                name={writerName(liveTurn.agentName(roomId), displayRows)}
                services={liveServices}
              />
            </div>
          {:else}
            {@const item = row.item}
            {@const continuesRun = row.continuesRun}
            {@const view = row.view}
            {#if view.render === "dateDivider"}
              <!--
                A hairline with the date sitting *on* it, not a pill (spec
                §6.3): the rule runs the full width behind an absolutely
                positioned label that paints `--color-surface` over the
                segment it occupies. `role="separator"` stays on the outer
                element; only the rule itself is `aria-hidden`, so the date
                is still announced.
              -->
              <div class="relative flex items-center justify-center py-5" role="separator">
                <span class="absolute inset-x-0 top-1/2 h-px bg-border" aria-hidden="true"></span>
                <span
                  class="relative bg-surface px-3 font-sans text-label tabular-nums text-content-muted"
                >
                  {formatDate(item.timestampMs)}
                </span>
              </div>
            {:else if view.render === "bubble"}
                {#snippet bubbleContent()}
                  {#if view.voice}
                    <!--
                      An agent's answer, spoken (`core::voice_reply`): the voice
                      note's player first, then the text it speaks, as one
                      message. The player plays the *voice* event; everything
                      else on this row — react, reply, copy — is the text's.
                      The voice message's own row is `none`.
                    -->
                    {@const spoken = view.voice}
                    <div class="mb-2">
                      <AudioPlayer
                        audio={spoken.audio}
                        isOwn={item.isOwn}
                        playback={player.stateOf(spoken.eventId)}
                        onToggle={() => void player.toggle(spoken.eventId, spoken.audio.durationMs)}
                        onSeek={(fraction) => void player.seek(spoken.eventId, fraction, spoken.audio.durationMs)}
                        onDownload={() => void saveMedia(spoken.eventId, spoken.audio.filename)}
                      />
                    </div>
                  {/if}
                  <!--
                    One renderer for both bodies now. `core::rich` parses the
                    sanitised `formatted_body` a human's client sent *and* the
                    raw markdown an agent wrote into the same block tree, so
                    this branch no longer chooses between an `{@html}` and a
                    markdown tokeniser — the choice, and the guarantees that
                    made each one safe, moved to Rust where iOS and Android
                    inherit them.

                    What is gone with it: the `{@html}` that was safe only
                    because of a chain of core-side guarantees, and the
                    three-paragraph comment that had to explain why. There is
                    no escape hatch left on this path to guard.

                    `onclick`/`onauxclick` are delegated link handling, not
                    controls of their own — they act only when the click
                    bubbled up from a nested `<a href>`. An `<a>`'s native
                    keyboard activation already dispatches a bubbling `click`,
                    so this element needs no keyboard handler of its own.
                    `onauxclick` covers the middle-click case `onclick` cannot
                    see; see `messageLinks.ts`.
                  -->
                  {#if item.isOwn}
                    <!--
                      What the operator typed, exactly as typed. *You type,
                      they write* (spec §6.3): an own message is a command, and
                      rendering markdown in it would mean a stray asterisk
                      silently changing what you appear to have said. The
                      client also sends it as plain `m.text`, so this is what
                      every other client in the room sees too.

                      The core enforces that — `blocks_for` returns an own
                      message verbatim as a single paragraph rather than
                      parsing it — so this branch differs only in styling, and
                      a host cannot forget the rule by rendering the same
                      blocks the peer branch does.
                    -->
                    <div class="selectable whitespace-pre-wrap break-words">
                      <RichText blocks={view.blocks} />
                    </div>
                  {:else}
                    <!-- svelte-ignore a11y_click_events_have_key_events -->
                    <!-- svelte-ignore a11y_no_static_element_interactions -->
                    <div
                      class="message-html selectable {view.muted ? 'text-content-muted' : ''} {isLongRead(row) ? 'long-read-cut' : ''}"
                      onclick={(e: MouseEvent) =>
                        handleMessageBodyClick(e, undefined, selectKnownRoom, knownRoomIds)}
                      onauxclick={(e: MouseEvent) =>
                        handleMessageBodyAuxClick(e, undefined, selectKnownRoom, knownRoomIds)}
                    >
                      <RichText blocks={view.blocks} />
                    </div>
                    {#if isLongRead(row)}
                      <!-- The rest opens in the reading view (iOS `TimelineRowView.swift:423-457`). -->
                      <button
                        type="button"
                        class="mt-1 inline-flex items-center gap-1 self-start rounded-control py-1 font-sans text-ui font-semibold text-accent focus-visible:outline-2 focus-visible:outline-accent"
                        {...READ_HINT}
                        onclick={(e) => openReading(e.currentTarget, attributionFor(row), view.blocks)}
                      >
                        <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" focusable="false">
                          <path d="M18 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V4a2 2 0 0 0-2-2ZM6 4h5v8l-2.5-1.5L6 12V4Z" />
                        </svg>
                        Read
                      </button>
                    {/if}
                  {/if}
                {/snippet}
                {@render messageBlock(row, bubbleContent)}
              {:else if view.render === "emote"}
                <!--
                  Centred, sans *italic* — the one italic that survives in
                  this file alongside `<em>` inside a message body, because
                  the sans italic is genuinely bundled (`app.css`) and an
                  emote is prose about the sender rather than a label.
                -->
                <div class="flex justify-center px-4 py-2">
                  <!-- `break-words` + `min-w-0`, same discipline as every
                       other sender-controlled string in this file: both the
                       display name and the body are arbitrary text, and a
                       long space-free run in either would otherwise override
                       this flex item's own `max-width`. -->
                  <p
                    class="selectable min-w-0 max-w-[68ch] text-center font-sans text-body break-words text-content-muted italic"
                  >
                    {row.senderShort}
                    {item.body}
                  </p>
                </div>
              {:else if view.render === "image"}
                <!--
                  Keyed by the *event* id, not the row's identity: the media
                  repository is addressed by event, and a local echo has no
                  event to address. `""` never resolves, which is the honest
                  answer for an image whose event does not exist yet.
                -->
                {@const src = mediaCache.get(item.eventId ?? "")}
                {@const failed = mediaCache.hasFailed(item.eventId ?? "")}
                {#snippet imageContent()}
                  {#if failed}
                    <!-- Never a broken-image icon: any failure — nothing
                         renderable, a rejected fetch, or the <img> itself
                         failing to decode — lands here. Sans and unitalicised
                         like every other placeholder (design-language §1), since
                         what this line is really saying is "there is an image
                         here that could not be shown".

                         `faint` on a peer block, `muted` inside an own
                         bubble, for the ground reason `replyQuote` sets
                         out. -->
                    <p
                      class="selectable font-sans text-meta break-words {item.isOwn
                        ? 'text-content-muted'
                        : 'text-content-faint'}"
                    >
                      {view.alt}
                    </p>
                  {:else if src}
                    <!--
                      Content, not decoration — real `alt` text from the
                      message (unlike the room list's decorative avatars,
                      this is never `aria-hidden`).
                    -->
                    <img
                      {src}
                      alt={view.alt}
                      class="block rounded-control object-cover"
                      style={imageBoxStyle(view.width, view.height)}
                      onerror={() => mediaCache.markFailed(item.eventId ?? "")}
                    />
                  {:else}
                    <!-- Still fetching: reserves the identical box the
                         loaded <img> above will occupy — see this file's
                         top-of-script doc comment. -->
                    <div
                      class="animate-pulse rounded-control bg-surface-sunken"
                      style={imageBoxStyle(view.width, view.height)}
                    ></div>
                  {/if}
                  {#if view.caption}
                    <!-- What the sender wrote with it (MSC2530): one
                         message, the way it was sent. -->
                    <p class="selectable mt-1 break-words whitespace-pre-wrap">{view.caption}</p>
                  {/if}
                {/snippet}
                {@render messageBlock(row, imageContent)}
              {:else if view.render === "mediaFile"}
                <!--
                  `m.file`/`m.video`: an informative row (filename, size,
                  kind) with a Save action. (`m.audio` is a player now — the
                  `audio` branch below.) No in-app video playback — that is
                  still a follow-up (see
                  `.superpowers/sdd/2026-08-13-m0-spine/media-report.md`) — but
                  a file you can save is a file you can open, which is the part
                  that was actually missing.

                  Filename and the kind/size line both in sans (design-language
                  §1: mono is never a label) — named explicitly rather than
                  inherited, since a block sets its face for its `ch` measure. The icon
                  and the sub-label both used to be `accent-content`-derived,
                  which only worked against the accent-filled own bubble that
                  no longer exists.
                -->
                {#snippet mediaFileContent()}
                  <div class="selectable flex items-center gap-2">
                    <span
                      class="flex h-8 w-8 shrink-0 items-center justify-center rounded-control font-sans text-ui font-medium text-content-muted {item.isOwn
                        ? 'bg-surface'
                        : 'bg-surface-sunken'}"
                      aria-hidden="true"
                    >
                      {view.label[0]}
                    </span>
                    <span class="min-w-0">
                      <!-- `truncate`, so no `break-words` — same reasoning as
                           the reply quote's sender line above. -->
                      <span class="block truncate font-sans text-ui font-medium">
                        {view.filename}
                      </span>
                      <span class="mt-0.5 block font-sans text-meta tabular-nums text-content-muted">
                        {view.label}{view.size != null ? ` · ${formatFileSize(view.size)}` : ""}
                      </span>
                    </span>
                    <button
                      type="button"
                      onclick={() => void saveMedia(item.eventId, view.filename)}
                      disabled={savingMedia === item.eventId}
                      class="ml-auto shrink-0 rounded px-2 py-1 text-ui text-content-muted transition-colors hover:bg-surface-sunken hover:text-content disabled:opacity-50"
                    >
                      {savingMedia === item.eventId ? "Saving…" : "Save"}
                    </button>
                  </div>
                  {#if saveNote?.eventId === item.eventId}
                    <p
                      class="mt-1 font-sans text-meta {saveNote.failed
                        ? 'text-danger'
                        : 'text-content-muted'}"
                    >
                      {saveNote.text}
                    </p>
                  {/if}
                {/snippet}
                {@render messageBlock(row, mediaFileContent)}
              {:else if view.render === "audio"}
                <!--
                  `m.audio`: a voice note or an audio file, as a player. Every
                  fact on it is `core::audio`'s (`view.audio`); where it is in
                  playback is the app's one player's. Keyed by event id, like
                  every media fetch — a local echo has no bytes to fetch yet,
                  so its player is drawn but cannot be pressed.
                -->
                {@const eventId = item.eventId}
                {#snippet audioContent()}
                  <AudioPlayer
                    audio={view.audio}
                    isOwn={item.isOwn}
                    playback={player.stateOf(eventId ?? "")}
                    detail={view.audio.size != null ? formatFileSize(view.audio.size) : null}
                    disabled={eventId === null}
                    downloading={savingMedia === eventId}
                    onToggle={() => eventId && void player.toggle(eventId, view.audio.durationMs)}
                    onSeek={(fraction) => eventId && void player.seek(eventId, fraction, view.audio.durationMs)}
                    onDownload={() => void saveMedia(eventId, view.audio.filename)}
                  />
                  {#if saveNote?.eventId === eventId}
                    <p class="mt-1 font-sans text-meta {saveNote.failed ? 'text-danger' : 'text-content-muted'}">
                      {saveNote.text}
                    </p>
                  {/if}
                {/snippet}
                {@render messageBlock(row, audioContent)}
                {#if view.transcript}
                  <!--
                    What the note said, directly under it on its side and
                    outside its bubble, as a quote of it — folded into this
                    row by the core however late the notice landed, and the
                    notice's own row hidden (`core::voice_transcript::reconcile`).
                  -->
                  <VoiceTranscript transcript={view.transcript} onOwnNote={item.isOwn} />
                {/if}
              {:else if view.render === "customEvent"}
                <!--
                  The dispatch card (spec §7) — a `kind: "customMessage"`
                  item: Superpipeline cards/runs/permission requests/station status
                  once those schemas land (`docs/matrix-events.md` §G), the
                  demo renderer until then. `view.view` is the whole
                  `core::custom_events::resolve_custom_event` outcome
                  (`core::custom_events`) — this block only
                  switches on its `status`, never decides anything itself.
                  See this file's top-of-script doc comment for the four
                  decisions this markup expresses.

                  Every value below is plain-text interpolation (`{...}`),
                  never `{@html}`, never an `href`/`src`/inline style —
                  `content` is arbitrary JSON from anyone who can send to the
                  room, and `core::custom_events::resolve_custom_event` has already bounded its
                  fields and validated its decision before either reaches
                  here. `break-words` + the card's own `max-w-[68ch]`/
                  `min-w-0` guard against a long unbroken value, label or
                  option widening the card, the same discipline every other
                  sender-controlled surface in this file follows.
                -->
                {#if view.view.status === "placeholder"}
                  <!--
                    Not a card, on purpose (spec §7): a type this build
                    cannot render at all is not worth a bordered object. It
                    is a log line like any other, and it renders through the
                    same `logLine` snippet — see there for the wrap guard and
                    why every row in that log is deliberately identical.
                  -->
                  <LogLine text={view.view.text} />
                {:else}
                  {@const decision =
                    view.view.status === "rendered" ? view.view.decision : null}
                  <!--
                    `justify-start` unconditionally, and no `messageBlock`: a
                    dispatch does not take a side (spec §7). `flex-1` +
                    `max-w-[68ch]` makes it occupy the full reading measure
                    rather than shrinking to its content, and `min-w-0` is the
                    other half of the layout-blowout guard the block comment
                    on the style rules at the foot of this file describes.
                    `font-sans` on the wrapper both sets the face card values
                    are read in and makes `68ch` resolve against that face, so
                    a card is exactly as wide as a peer message.
                  -->
                  <div class="flex justify-start pt-8">
                    <div class="group relative min-w-0 max-w-[68ch] flex-1 font-sans text-body text-content">
                      <DispatchCard
                        {view}
                        {decision}
                        {item}
                        {onDecide}
                        {formatTime}
                        answeredHere={answeredDecisions.get(item.eventId)}
                        onAnswered={(answer) => answeredDecisions.record(item.eventId, answer)}
                        onOpenLink={(url) =>
                          void openUrl(url).catch((err) => console.error("failed to open a link from a card", url, err))}
                      />
                      <!--
                        Outside the bordered object, not inside it: the card
                        is the dispatch, and these are this reader's
                        affordances against it — the same relationship, and
                        the same shared snippets, a message block has.

                        `alignEnd: false` explicitly, on all three, because
                        the card is left-aligned regardless of sender and its
                        affordances must be too. This is not defensive
                        decoration: `isOwn` is `event.sender() == own_user` in
                        the core, i.e. *account*-scoped, not client-scoped, so
                        another session signed in as this account can produce
                        an own custom event. Left the default and these rows would
                        hang off the right edge of a left-anchored card.
                      -->
                      <ReactionsRow item={item} interactive={row.canReplyOrReact} alignEnd={false} onToggle={handleToggleReaction} />
                      <MessageActions row={row} {pickingReactionFor} onStartReply={startReply} onToggleReaction={handleToggleReaction} onPickReaction={(id) => (pickingReactionFor = id)} onCopy={copyMessage} onEdit={startEdit} onDelete={(r) => (deleting = r)} onReport={startReport} />
                    </div>
                  </div>
                {/if}
              {:else if view.render === "turnError"}
                <!--
                  An agent's failed turn, drawn from the card the core parsed
                  off the hub's message (`core::turn_error`). Inside the
                  sender's message block, because it *is* their message — the
                  one other clients show as its plain body — with the same
                  reactions and actions any message has.
                -->
                {#snippet turnErrorContent()}
                  <TurnErrorCard card={view.card} />
                {/snippet}
                {@render messageBlock(row, turnErrorContent)}
              {:else if view.render === "voiceTranscript"}
                <!--
                  What a voice note said, from the hub's transcript notice
                  (`core::voice_transcript`), drawn on its own only while the
                  note is not loaded — once it is, the core draws it under
                  the note (the `audio` view's `transcript`) and hides this
                  row. Deliberately *not* a `messageBlock`: it belongs to the
                  note it replies to, not to the agent that posted it, so it
                  carries no sender line and sits on the note's side.
                -->
                <VoiceTranscript transcript={view.transcript} onOwnNote={view.onOwnNote} />
              {:else if view.render === "unreadMarker"}
                <!--
                  Where you left off. A rule with a word on it, in the accent
                  rather than the signal colour: this is navigation, not a
                  decision waiting on you (spec §3 reserves amber for that).
                -->
                <UnreadMarker />
              {:else if view.render === "system"}
                <!-- Membership lines, room creation, encryption enabled, room
                     replaced — see `logLine` for why this row looks the way
                     it does and what its wrap guard is protecting. -->
                <LogLine text={view.text} />
              {:else if view.render === "placeholder"}
                <!--
                  Anything the reader must be told about but this build can't
                  render fully yet: undecryptable events on a fresh device
                  (the common case in a real encrypted room), redactions,
                  media, stickers, polls, custom suite events. Never the bare
                  empty bubble that rendering nothing used to produce — see
                  `core::item_view`. Rendered as the same log row as a
                  system line, deliberately: see `logLine`.
                -->
                <LogLine text={view.text} />
              <!-- view.render === "none": deliberately silent, see `core::item_view`. -->
            {/if}
            {#if row.threadNote && view.render !== "none"}
              <!--
                Threads are drawn in the main timeline for now: a reply in one
                says so, and a thread's root says how many replies it has
                (core::item_view::thread_note). Under any row, as on iOS and
                Android: a card or a placeholder can be in a thread too.
              -->
              <p
                class="pb-1.5 font-sans text-meta text-content-muted {item.isOwn ? 'text-right' : ''}"
                data-testid="thread-note"
              >
                {row.threadNote}
              </p>
            {/if}
          {/if}
        </div>
      {/snippet}
    </VList>
    </div>
  {/if}
</div>

<style>
  /*
   * A new message rises in (iOS `TimelineCollectionView` `:1180-1201`):
   * opacity and transform only, never height — a height change inside
   * `VList` would break virtua's measurements. Gated on the media query as
   * well as the global reduced-motion rule in `app.css`.
   */
  @media (prefers-reduced-motion: no-preference) {
    .row-arrive {
      animation: row-arrive 380ms cubic-bezier(0.2, 0.9, 0.3, 1.1);
    }
  }

  @keyframes row-arrive {
    from {
      opacity: 0;
      transform: translateY(16px);
    }
  }

  /*
   * A short room sits at the bottom, against the composer, the way a
   * conversation does — not at the top of the pane with the field between
   * it and where the reader types (Data Diana and Gate identity probe on
   * 2026-10-03 both ended halfway down an empty pane).
   *
   * An auto margin rather than `justify-content: flex-end`, because an auto
   * margin is safe: once the content outgrows the pane it resolves to zero
   * and nothing overflows past the top where it could not be scrolled to.
   * While it is non-zero the list cannot scroll at all, so virtua's offsets
   * (measured from the scroller's top) never see it.
   */
  :global(.timeline-scroller) {
    display: flex !important;
    flex-direction: column;
  }

  :global(.timeline-scroller > div) {
    margin-top: auto;
  }

  /*
   * Arriving, rather than appearing.
   *
   * A room switch was measured at four visual states in 145ms: the empty-state
   * message, then bare scroller, then thirteen rows mounted but every one
   * `visibility: hidden` because virtua had not measured them, then the
   * settled room. The middle two are unavoidable — virtua has to mount a row
   * before it can measure it — but they do not have to be *watched*. Fading
   * the list in over that window covers the mount, the measurement, and the
   * scroll landing at the tail, so what a reader sees is one room resolving
   * instead of four states arguing.
   *
   * On the list as a whole, deliberately, and never on individual rows: virtua
   * mounts and unmounts rows continuously as you scroll, so a per-row fade
   * would shimmer down the page for the entire length of a conversation. The
   * one moment worth covering is the one where a whole room appears at once.
   *
   * `prefers-reduced-motion` drops it to nothing rather than shortening it.
   * The fade is decoration over a state that is already correct.
   */
  .fade-in {
    animation: fade-in var(--duration-quick) var(--ease-standard) both;
  }

  @keyframes fade-in {
    from {
      opacity: 0;
    }
    to {
      opacity: 1;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .fade-in {
      animation: none;
    }
  }

      /*
   * Typography for `{@html item.formattedBody}` content (see this file's
   * top-of-script doc comment for the sanitisation guarantees that make
   * rendering it safe at all). `:global(...)` throughout, deliberately: the
   * elements below come from raw injected HTML, not markup Svelte compiles
   * and scopes itself, so a plain (non-global) selector would never match
   * them.
   *
   * Neither the face nor the size is set here, on purpose: the enclosing
   * message block (`messageBlock` in the markup above) already sets sans
   * `--text-body` for a peer and sans `--text-body-own` for an own
   * message, and everything below is expressed in `em` so it scales with
   * whichever it inherited. `code`/`pre` are the deliberate exception —
   * they force `--font-mono` regardless, because a code span in a prose
   * paragraph is still machine text (spec §5.3).
   *
   * Colors are `--color-*` tokens from `src/app.css`, per the same
   * no-hardcoded-colors rule the rest of the app follows — except that they
   * are read through `currentColor` (the block's own already-token-driven
   * text color, `text-content`/`text-content-muted` set in the markup
   * above) rather than referenced directly, since this block must look
   * right against *both* an own-message bubble (`--color-accent-soft`
   * ground) and a bare peer block (the reading surface itself) without
   * knowing which one it's in. Since this pass, both grounds carry
   * `--color-content` text, so the `currentColor` mixes below
   * (`blockquote`'s rule and tint, `code`/`pre`'s ground, `a`'s underline)
   * land on the same foreground in either — a wider margin than the old
   * accent-filled own bubble gave them.
   *
   * Long content must never widen the message block (`max-w-[68ch]` for a
   * peer, `max-w-[52ch]` for an own bubble, on its container in the markup
   * above — plus `min-w-0` there too: a flex item's default automatic
   * minimum size is its content's min-content size, which silently
   * overrides an explicit `max-width` unless the item opts out with
   * `min-width: 0`, so without it a wide-enough descendant — a `<table>`
   * with many columns, say — reopens exactly the blowout this block exists
   * to prevent regardless of what's set here). Losing the peer bubble did
   * not lose that guard: the peer block carries both halves of it in its
   * own right, and it must keep carrying them.
   * `overflow-wrap: anywhere` handles long unbroken words/URLs by
   * wrapping; `overflow-x: auto` + `max-width: 100%` on this container is
   * what turns "wide content" into "scrolls within the block" instead of
   * "widens the block, and with it the whole window"
   * (`document.documentElement.scrollWidth`, measured in review, grew to
   * 4700px against a 1905px viewport from a single 300-`<td>` message
   * before this fix). **This container is the scroll container for the two
   * elements whose natural rendering refuses to wrap** — a wide `<table>`'s
   * columns and `pre`'s preformatted text. `pre` also caps and scrolls
   * itself below; a `<table>` deliberately does not, and the table block
   * below says why at length.
   *
   * **Measure the reading column, not the document and not the VList
   * scroller, when you re-verify this.** Two obvious assertions are both
   * *insensitive* — they pass with the guard removed entirely:
   * `document.documentElement.scrollWidth === window.innerWidth` (because
   * `+page.svelte`'s own `min-w-0` and the scroller's forced `overflow-x`
   * absorb the overflow long before it reaches the document) and the VList
   * scroller's own `scrollWidth` (virtua sets `contain: strict` on it, so
   * it reports its `clientWidth` no matter what is inside). Measured on the
   * table fixture, guard off: document 1905, scroller 1617/1617 — both
   * unchanged and both green. The discriminating number is the **reading
   * column's** own `scrollWidth` against its `clientWidth`
   * (`.mx-auto.max-w-[calc(72ch+…)]` in the markup above): 630 = 630 with
   * the guard on, **41691** with it off, at a 1905px viewport; 412 = 412
   * versus 41675 at 700px. Both halves of the guard earn their place under
   * that measure, at different widths: `max-width` is what holds at 1905px,
   * `min-w-0` at 700px.
   *
   * `core::timeline::harden_formatted_body`'s lowered
   * `max_depth` bounds nested `<ul>`/`<ol>`/`<blockquote>` for the same
   * reason from the other side — capping how deep the indentation in
   * `ul`/`ol`/`blockquote` below can compound in the first place, rather
   * than trying to cap already-rendered CSS padding after the fact.
   */
  /* A long read is cut at 320px with a fade (iOS `TimelineRowView.swift:423-457`).
     Static: a height change inside the virtual list must not animate. */
  .long-read-cut {
    max-height: 320px;
    overflow: hidden;
    -webkit-mask-image: linear-gradient(to bottom, black 72%, transparent);
    mask-image: linear-gradient(to bottom, black 72%, transparent);
  }
  .message-html {
    overflow-wrap: anywhere;
    overflow-x: auto;
    max-width: 100%;
  }

  /*
   * Tables. A markdown table from an agent is the densest thing this
   * component renders, and it is *data* — the one kind of message content
   * that is read by scanning rather than by reading.
   *
   * **What was here before, and why it had to change.** The rule was
   * `display: block; overflow-x: auto; max-width: 100%`, and it did prevent
   * the blowout — by destroying the table. A `display: block` table is a
   * block box wrapping an *anonymous* table box, and that anonymous box
   * shrink-to-fits its container, so the auto table-layout algorithm
   * compresses every column to the narrowest width that fits instead of
   * overflowing and scrolling. Measured on the 4-column review table
   * (`# | Issue | Impact | Fix`) at a 1905px viewport: the `#` column came
   * out **13px** wide and `10` rendered as `1` above `0`; every row was two
   * lines tall; `Path.mkdir(parents=True)` broke across two lines and, at
   * 700px, `~/.aether/logs/run_{id}.log` across three. `overflow-wrap:
   * anywhere` above is what let it get that small: unlike `break-word`, it
   * lowers a box's *min-content* size to one character, so the table had no
   * floor to compress against.
   *
   * **What replaces it.** The table is a real `display: table` again with
   * `width: 100%`, and the collapse is fixed where the collapse came from —
   * the `overflow-wrap` inherited into the cells — rather than by taking
   * the table out of the layout algorithm:
   *   - `th`/`td` take `overflow-wrap: break-word`, which undoes the
   *     container's `anywhere`. The distinction is the whole fix:
   *     `break-word` permits a last-resort break but, unlike `anywhere`,
   *     **does not lower min-content size**. So `10`'s min-content is the
   *     whole two-character token and the `#` column cannot be squeezed
   *     below it, while `Regression risk on every manual commit` still has
   *     a min-content of just `Regression` and wraps at spaces the way a
   *     prose column should.
   *   - `code` inside a cell needs its own override, and this is not
   *     belt-and-braces: `.message-html code` below sets `overflow-wrap:
   *     anywhere` **on the code element itself**, which beats anything
   *     inherited from the cell. With the cell rule alone,
   *     `Path.mkdir(parents=True)` still broke across two lines (measured).
   *     `normal` gives the span an unbreakable min-content, so its column
   *     is never narrower than the span.
   *   - Auto table layout then does the rest: every column gets at least
   *     its min-content width, the table fits the block whenever the sum
   *     fits, and it overflows only when the content genuinely cannot fit —
   *     into `.message-html`'s `overflow-x: auto` above. That is why there
   *     is deliberately no `overflow-x` or `max-width` on the table itself
   *     any more: **the scroll container is the message body, not the
   *     table.**
   *   - `width: 100%` makes a table that fits stretch to the width of its
   *     message block rather than huddling at its content width. Note what
   *     that is 100% *of*: the block is itself content-sized, so a message
   *     holding nothing but a two-column key/value table stays 150px wide
   *     (measured) — the table fills whatever the rest of the message has
   *     already claimed.
   * The review table, re-measured: `#` column 41px with `10` and `11` on
   * one line, both code spans on one line, the prose column wrapping to
   * three lines, table width = block width, **no scroll** — and the reading
   * column still 630 = 630.
   *
   * **`min-width: max-content` is not the floor to use**, though this rule
   * carried it for one commit. max-content is "the width at which nothing
   * needs to break", so it does not raise the floor, it bans wrapping: the
   * same review table went to 1039px and scrolled inside a 566px block with
   * the prose column forced onto a single line. Horizontal scrolling is the
   * worst reading mode in a timeline and nearly every real table has a
   * prose column, so that fires constantly. min-content is the floor; the
   * `overflow-wrap` rules above are what make min-content mean something.
   *
   * **What still scrolls, and why it has to.** A cell holding one very long
   * unbroken token — a 5001-character digest, measured — makes the table
   * 37,602px wide and the message body scrolls, rather than breaking the
   * token. That follows from the same property that fixes the `#` column:
   * `break-word` does not lower min-content, and a column can never be
   * narrower than its min-content, so the column is as wide as the token.
   * The only way to break it is `anywhere` in cells, which is exactly what
   * collapsed `10` into `1` over `0`. Capping cells with `max-width: 48ch`
   * was measured as an escape and is worse: Chrome honours it on the box
   * (table back to 566px) but the text simply spills out of the cell and
   * past the grid — 34,628px of scrollable overflow with no border
   * containing it. An honest scroll beats content escaping its own table.
   *
   * **Three shapes that look right and are not** (all measured in Chrome
   * before this was written, not reasoned about):
   *   - `display: block; width: max-content; max-width: 100%; overflow-x:
   *     auto` — the widely-copied recipe, and it changes nothing: the block
   *     is clamped to 100% by `max-width`, the anonymous table inside
   *     resolves against that clamped box, and the columns compress exactly
   *     as before (`#` column 34px, rows still two lines).
   *   - `display: block` plus `table > * { display: table; width:
   *     max-content }` — this *does* scroll, but it turns `thead` and
   *     `tbody` into two independent tables whose columns are sized
   *     separately: header cells landed at x = 0/30/85/153 over body cells
   *     at x = 0/38/250/525. A table whose header does not sit over its own
   *     column is worse than one that is merely narrow.
   *   - A wrapper `<div class="table-scroll">` around each table, which is
   *     the conventional fix, is not available: this HTML arrives through
   *     `{@html}` from a core-sanitised string, and adding elements to it
   *     means changing `harden_formatted_body` on the Rust side.
   *
   * **The trade this makes, stated plainly.** A table only scrolls when the
   * sum of its columns' min-content widths exceeds the block — a genuinely
   * unfittable table (30 columns, or an unbreakable token). Everything else
   * wraps in place, which is the behaviour Element has and the one a
   * timeline wants. When it does scroll, the affordance is whatever the
   * platform gives `.message-html`'s scrollbar, which on an
   * overlay-scrollbar webview is nothing until you touch it — the same deal
   * `pre` has had all along.
   *
   * **Type ranks.** Cells stay in `--font-sans`, the
   * one voice (docs/design-language.md §1). Not mono — mono is reserved here for machine
   * text, and a whole table set in it reads as a code block and costs about
   * a sixth more width per column; `code` inside a cell still switches to
   * mono under its own rule below, which is exactly the distinction worth
   * keeping visible. Header cells are labels, so they are sans,
   * sentence case as written, 600 — never capitals, never mono. `tabular-nums` because the first column
   * of an agent's table is nearly always a row number.
   *
   * **Grid, and why its colour is a `currentColor` mix rather than
   * `--color-border`.** Every cell carries a full 1px border, not just a
   * header rule and row hairlines: a data table is scanned across as well
   * as down, and the vertical rules are what keep a wide scrolled table's
   * columns readable. The weight is `--color-border`'s — every figure below
   * is a painted pixel read out of a screenshot composited into a canvas,
   * never `getComputedStyle`, since a `color-mix(…, transparent)` has no
   * `backgroundColor` to parse. On the peer reading surface the mix reads
   * **1.36:1** in light and 1.48:1 in dark against the token's 1.31:1 /
   * 1.30:1 — the same hairline, a shade hotter in dark. But it cannot *be*
   * `--color-border`, for exactly the reason this whole block reads colour
   * through `currentColor`: an own message sits on `--color-accent-soft`,
   * where the token measures **1.13:1 in light and 1.01:1 in dark** — a
   * grid that is, in dark, simply not painted. The mix lands at 1.36:1 and
   * 1.52:1 on that same ground, because it follows the ground it is on.
   */
  :global(.message-html table) {
    width: 100%;
    border-collapse: collapse;
    font-family: var(--font-sans);
    font-size: 0.9em;
    line-height: 1.45;
    font-variant-numeric: tabular-nums;
  }

  :global(.message-html th),
  :global(.message-html td) {
    overflow-wrap: break-word;
    border: 1px solid color-mix(in srgb, currentColor 15%, transparent);
    padding: 0.7em 0.9em;
    text-align: left;
    vertical-align: top;
  }

  /* Overrides `.message-html code`'s own `overflow-wrap: anywhere` below,
   * which is set on the code element and so outranks the cell's rule above
   * by inheritance. Without this line a code span in a cell still splits
   * mid-token — the exact `Path.mkdir(parents=` / `True)` break this pass
   * set out to fix. `normal` rather than `nowrap`: it leaves a genuine
   * break opportunity usable as a last resort, and measured on every
   * fixture the two are identical. */
  :global(.message-html th code),
  :global(.message-html td code) {
    overflow-wrap: normal;
  }

  /* Left-aligned like the body cells, not centred (the UA default): a
   * centred header sitting over left-aligned data breaks the column's
   * reading edge, which is the one thing a scanned table cannot afford.
   *
   * Same size and padding as the body cells: weight and the tint carry
   * the header, not a smaller capitalised rank. */
  :global(.message-html thead th) {
    font-weight: 600;
    background: color-mix(in srgb, currentColor 6%, transparent);
  }

  :global(.message-html p) {
    margin: 0;
  }

  /* Paragraph rhythm, widened from 0.4em when the bodies moved to a
   * 1.62 line-height: a multi-paragraph agent report rendered as one
   * undifferentiated slab, which is the opposite of what a reading measure
   * is for. Checked at 15px/1.62 against a real three-paragraph report.
   * This is the *inside* of a message; the gap *between* messages is set
   * on the block in the markup above (16px new block / 2px continuation).
   *
   * `> :not(:first-child)`, not the `> * + *` this used to be, and the
   * change is load-bearing rather than stylistic: `> * + *` has the same
   * specificity as a lone class (one class, two universals — 0,1,0), so
   * `.message-html p { margin: 0 }` above (0,1,1) outranked it and this
   * rule had *never once applied to a paragraph*. Consecutive `<p>`s ran
   * together with no gap at all, at 0.4em and at any other value.
   * `:not(:first-child)` takes its argument's specificity, making this
   * (0,2,0), which wins — while matching exactly the same elements. */
  :global(.message-html > :not(:first-child)) {
    margin-top: 0.9em;
  }

  /* `margin: 0`, not the old `0.4em 0`: a non-zero margin here would give
   * a top-level list a different gap from a paragraph for no reason.
   * Leaving it at zero lets the one paragraph-rhythm rule above own the
   * spacing of every top-level block, and `li`'s own margin below still
   * separates a *nested* list from the text above it.
   *
   * 1.4em, not the old 1.25em: Source Serif 4 has a notably large x-height
   * and correspondingly wide marker glyphs, and at 1.25em the marker sat
   * almost flush against the reading measure's left edge.
   *
   * The explicit `list-style` is a restoration, not decoration: Tailwind's
   * preflight resets `ul`/`ol` to `list-style: none`, so before this an
   * agent's markdown bullet list arrived as unmarked indented lines and
   * lost the one thing that made it a list. `outside`, so the markers hang
   * in the indent and the text edge stays flush with the paragraphs above
   * it. */
  :global(.message-html ul),
  :global(.message-html ol) {
    margin: 0;
    padding-left: 1.4em;
  }

  :global(.message-html ul) {
    list-style: disc outside;
  }

  :global(.message-html ol) {
    list-style: decimal outside;
  }

  :global(.message-html li) {
    margin: 0.15em 0;
  }

  :global(.message-html blockquote) {
    margin: 0.4em 0;
    padding-left: 0.6em;
    border-left: 2px solid color-mix(in srgb, currentColor 35%, transparent);
    color: color-mix(in srgb, currentColor 75%, transparent);
  }

  :global(.message-html a) {
    color: inherit;
    text-decoration: underline;
    text-decoration-color: color-mix(in srgb, currentColor 50%, transparent);
    overflow-wrap: anywhere;
  }

  :global(.message-html strong) {
    font-weight: 600;
  }

  :global(.message-html em) {
    font-style: italic;
  }

  /*
   * Emphasis inside inline code, which italics cannot express here.
   *
   * `code` below switches the run to `--font-mono`, and this app bundles
   * IBM Plex Mono at 400 and 500 only — no italic file, deliberately (spec
   * §4, §6.3: mono means machine, and mono ranks carry no italic).
   * `font-synthesis: none` in `app.css` means the missing face is *not*
   * faked, so `<em><code>x</code></em>` in a sender's formatted body
   * previously composed to "mono italic" and rendered plainly upright: the
   * emphasis vanished with no fallback at all.
   *
   * The fix uses the one emphasis channel the face actually has. 500 is a
   * real bundled weight, so it renders; `font-style: normal` is explicit
   * rather than incidental, so the declaration says out loud that the
   * italic is being dropped on purpose rather than inherited by accident.
   *
   * The residual, stated plainly: `<strong><code>` asks for 600, which CSS
   * font matching resolves to the same bundled 500, so emphasis and strong
   * emphasis are indistinguishable *inside inline code*. Two ranks
   * collapsing into one is a real loss and it is not fixable without
   * either bundling a mono italic (which the design refuses) or inventing
   * a non-typographic marker for `em` (a background, a rule) that would
   * collide with the `code` chip's own ground and the link underline. One
   * visible rank beats one silently discarded one.
   */
  :global(.message-html em code),
  :global(.message-html code em) {
    font-style: normal;
    font-weight: 500;
  }

  /* The two `em` radii below are deliberately NOT `--radius-control`.
     A code span's corner should scale with the text it wraps — this is
     rendered message content at whatever size the reader has chosen, not
     chrome at a fixed rank. The radius scale is for chrome. */
  :global(.message-html code) {
    font-family: var(--font-mono);
    font-size: 0.85em;
    background: color-mix(in srgb, currentColor 12%, transparent);
    border-radius: 0.25em;
    padding: 0.1em 0.3em;
    overflow-wrap: anywhere;
  }

  :global(.message-html pre) {
    margin: 0.4em 0;
    padding: 0.5em 0.6em;
    border-radius: 0.5em;
    background: color-mix(in srgb, currentColor 10%, transparent);
    overflow-x: auto;
    max-width: 100%;
  }

  :global(.message-html pre code) {
    background: none;
    padding: 0;
    overflow-wrap: normal;
    white-space: pre;
  }
</style>

{#if pickingReactionFor !== null}
  <!--
    Mounted once for the whole timeline rather than per row: only one picker
    can be open, and a row that mounts a dialog is a row whose height depends
    on state the virtualizer cannot see.
  -->
  <EmojiPicker
    onPick={(emoji) => {
      const target = pickingReactionFor;
      pickingReactionFor = null;
      if (target !== null) handleToggleReaction(target, emoji);
    }}
    onClose={() => (pickingReactionFor = null)}
  />
{/if}
