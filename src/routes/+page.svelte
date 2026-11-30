<script lang="ts">
  // The two-pane chat UI: room list on the left, timeline + composer on the
  // right, the connection line under the roster title when the core isn't "live".
  //
  // Still session-gated the same way the provisional placeholder was: try
  // to restore a prior session, and if there isn't one, fall through to
  // /login. Goes through `roomsStore.restoreSession`, never `ipc.ts`
  // directly, so the room-list tracker gets re-armed alongside the core's
  // sequence counter restart — see `rooms.svelte.ts`'s module doc comment.
  //
  // This mount also happens right after a successful login, because /login
  // navigates here. That restore is a no-op by design, guarded in two
  // places: `roomsStore.restoreSession` skips it while a session is
  // established, and `Session::restore_and_start` short-circuits core-side
  // if the webview ever asks anyway. Calling it unconditionally from here
  // used to build a second `Client` and a second set of streams, which
  // froze the room list for the whole session.

  import { onDestroy, onMount, tick, untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { roomsStore } from "$lib/stores/rooms.svelte";
  import { spacesStore } from "$lib/stores/spaces.svelte";
  import { setUpAfterSignIn } from "$lib/stores/signInSetup";
  import { attention } from "$lib/stores/attention.svelte";
  import { notifier } from "$lib/notifier/notifier.svelte";
  import { openRoomFromNotification } from "$lib/notifier/openRoom";
  import { navigateTo } from "$lib/navigate";
  import { createWindowFocus } from "$lib/stores/windowFocus.svelte";
  import {
    appVersion,
    type RoomMember,
    blockedUsers,
    createRoom,
    knownPeople,
    onIgnoredUsers,
    onNotificationOpen,
    onNavigate,
    ensureRecovery,
    notificationPermission,
    joinRoomByAlias,
    recoverWithKey,
    resetRecovery,
    recoveryState as ipcRecoveryState,
    roomInviter,
    searchMessages,
    typingView,
  } from "$lib/ipc";
  import { connectionStore } from "$lib/stores/connection.svelte";
  // Owned here rather than inside the indicators, so those stay components a
  // story can hand a fixture to. See the P2a design's §5.
  import { liveStore } from "$lib/stores/live.svelte";
  import { typingStore } from "$lib/stores/typing.svelte";
  import { createAvatarCache } from "$lib/stores/avatarCache.svelte";
  import { typingArgs } from "$lib/components/typingView";
  import { castStore } from "$lib/stores/cast.svelte";
  import { acknowledgementStore } from "$lib/stores/acknowledgement.svelte";
  import { timelineStore } from "$lib/stores/timeline.svelte";
  import AcknowledgementDock from "$lib/components/composer/AcknowledgementDock.svelte";
  import { turnAgentName } from "$lib/stores/liveTurn";
  import RoomHeaderLine from "$lib/components/RoomHeaderLine.svelte";
  import { createHeaderStatus, headerRows, headerTurnFlag, notEncryptedLabel } from "$lib/components/roomHeaderView";
  import type { RoomStatus } from "$lib/ipc";
  import { railEntries } from "$lib/components/spacesRailView";
  import KeptPane from "$lib/components/KeptPane.svelte";
  import RoomList from "$lib/components/RoomList.svelte";
  import SpacesRail from "$lib/components/SpacesRail.svelte";
  import Timeline from "$lib/components/Timeline.svelte";
  import TypingIndicator from "$lib/components/TypingIndicator.svelte";
  import Composer from "$lib/components/Composer.svelte";
  import EmptyRoomState from "$lib/components/layout/EmptyRoomState.svelte";
  import SearchPanel from "$lib/components/SearchPanel.svelte";
  import SidebarDestinations from "$lib/components/SidebarDestinations.svelte";
  import NeedsYouList from "$lib/components/NeedsYouList.svelte";
  import AgentsList from "$lib/components/AgentsList.svelte";
  import { DESTINATIONS, destinations, type Destination } from "$lib/stores/destinations.svelte";
  import NewRoomPanel from "$lib/components/NewRoomPanel.svelte";
  import { openConversation } from "$lib/components/roomCreation";
  import SpaceInvitePanel from "$lib/components/SpaceInvitePanel.svelte";
  import InvitationPanel from "$lib/components/InvitationPanel.svelte";
  import ConnectionLine from "$lib/components/ConnectionLine.svelte";
  import ReauthBanner from "$lib/components/ReauthBanner.svelte";
  import { reauthAfter, reauthFrom, type ReauthPrompt } from "$lib/reauth";
  import { errorMessage } from "$lib/errorMessage";
  import RoomInfoPanel from "$lib/components/RoomInfoPanel.svelte";
  import RecoveryPanel from "$lib/components/RecoveryPanel.svelte";
  import FirstRunDemo from "$lib/components/FirstRunDemo.svelte";
  import { browserOnboarding, demoDue } from "$lib/onboarding";
  import AccountPanel from "$lib/components/AccountPanel.svelte";
  import { openUrl } from "@tauri-apps/plugin-opener";
  import { appearanceStore } from "$lib/stores/appearance.svelte";
  import { closeBehaviour } from "$lib/stores/closeBehaviour.svelte";
  import { resetSessionState } from "$lib/stores/sessionReset";
  import { safetyStore } from "$lib/stores/safety.svelte";
  import { unblock } from "$lib/safety";
  import { accountStore } from "$lib/stores/account.svelte";
  import { callsStore } from "$lib/stores/calls.svelte";
  import CallBar from "$lib/components/CallBar.svelte";
  import { CALL_BUTTON_LABEL, callButtonShown, noticeFor } from "$lib/components/callView";
  import { onCall } from "$lib/ipc";
  import { escapeClosesPanel } from "$lib/components/roomInfoView";

  let checking = $state(true);
  let restored = $state(false);

  /** The sidebar's title follows its destination; the connection line stays under it (O4). */
  const destinationTitle = $derived(DESTINATIONS.find((d) => d.id === destinations.selected)!.title);
  /**
   * The instant the Needs you and Agents ages measure against. Derived from the roster, so it
   * moves exactly when a row's age could be stale and never on a timer (as `RoomList`'s is).
   */
  const nowMs = $derived.by(() => {
    void roomsStore.rooms;
    return Date.now();
  });
  /**
   * Follows the selected space's roster (Q1): `roomsStore.rooms` is already that. The core is asked
   * once per roster; a turn starting or ending re-reads only the Agents statuses.
   */
  $effect(() => {
    if (!restored) return;
    void destinations.refresh(
      roomsStore.rooms,
      nowMs,
      roomsStore.selectedId,
      liveStore.roomId === roomsStore.selectedId && liveStore.inProgress,
    );
  });
  // The window title and the tray carry the Needs you count (the inbox's own badge count) and how
  // many agents are working, sent only when they change. Statuses age, so a tick re-reads them.
  $effect(() => {
    if (!restored) return;
    void attention.follow({
      inbox: destinations.inbox,
      rows: untrack(() => roomsStore.rooms),
      agents: destinations.agents,
      openRoomId: roomsStore.selectedId,
      turnInProgress: liveStore.roomId === roomsStore.selectedId && liveStore.inProgress,
    });
  });
  $effect(() => {
    if (!restored) return;
    return attention.startTicking();
  });
  let signingOut = $state(false);

  // Local notifications. The core decides what is news and what it says; this feeds it the
  // roster, the selected room, the timeline's changes and the window's focus. Declared in this
  // order on purpose: the selection reaches the notifier before the timeline change it explains.
  const windowFocus = createWindowFocus();
  $effect(() => {
    if (!restored) return;
    const apply = (focused: boolean) => {
      notifier.focusChanged(focused);
    };
    apply(untrack(() => windowFocus.focused));
    return windowFocus.onChange(apply);
  });
  $effect(() => {
    if (!restored) return;
    notifier.selectedChanged(roomsStore.selectedId);
  });
  // No turn-ended note, on purpose: iOS alerts only for needs_you and a turn's outcome rides on
  // the answer's own push. To bring it back once the core can say "news no message carries", see
  // core-backlog/cp6-followup-turn-finished.md.
  $effect(() => {
    if (!restored) return;
    notifier.roomsChanged(roomsStore.rooms);
  });
  $effect(() => {
    if (!restored) return;
    void timelineStore.items;
    const id = untrack(() => roomsStore.selectedId);
    if (id !== null) notifier.timelineChanged(id, untrack(() => roomsStore.selectedRoomName) ?? "");
  });

  // The typing line's wording is the core's (`typing_view`); the desktop only
  // bounds each name's length first. `null` until the core answers, and
  // whenever nobody is typing.
  let typingLine = $state<string | null>(null);
  // The agents typing now, for the dock above the composer (the dock's effect reads it).
  let typingAgents = $state<string[]>([]);

  // The focused room's turn and cast follow the selection. They load in parallel;
  // the live card names its agent once the cast arrives.
  $effect(() => {
    const id = roomsStore.selectedId;
    void liveStore.focus(id);
    if (id !== null) void castStore.load(id);
    else castStore.clear();
  });
  // The live card names the agent writing the turn, else the room's agent.
  $effect(() => {
    const id = roomsStore.selectedId;
    if (id === null) return;
    liveStore.setAgentName(turnAgentName(liveStore.summary, castStore.castFor(id)), id);
  });

  // The header's second line: the status pill of an agent's room, else the member count. The
  // core answers from the roster rows already held (one `rosterRow` call per refresh, no
  // per-row IPC); the clock moves every 60 s while the reader stays and resets on a room change.
  let headerStatus = $state<RoomStatus | null>(null);
  let headerWord = $state<string | null>(null);
  let headerMembers = $state<number | null>(null);
  const header = createHeaderStatus(undefined, () => {
    headerStatus = header.status;
    headerWord = header.word;
    headerMembers = header.members;
  });
  let headerNow = $state(Date.now());
  // Only the selected room's row crosses IPC, and the turn flag is a boolean `$derived`, so a
  // turn step that changes nothing here does not re-run the effect.
  const headerRowsNow = $derived(
    roomsStore.selectedId === null ? [] : headerRows(roomsStore.rooms, roomsStore.selectedId),
  );
  const headerTurn = $derived(
    headerTurnFlag(roomsStore.selectedId, {
      roomId: liveStore.roomId,
      isLive: liveStore.isLive,
      finished: liveStore.finished,
    }),
  );
  $effect(() => {
    const id = roomsStore.selectedId;
    headerNow = Date.now();
    if (id === null) return;
    const timer = setInterval(() => (headerNow = Date.now()), 60_000);
    return () => clearInterval(timer);
  });
  $effect(() => {
    const id = roomsStore.selectedId;
    if (id === null) {
      header.clear();
      return;
    }
    void header.refresh(id, headerRowsNow, headerNow, headerTurn);
  });
  $effect(() => {
    const id = roomsStore.selectedId;
    // A room of people that is not an invitation (iOS `RoomScreen.swift:116-123`).
    if (id !== null && (roomsStore.selectedAffordance ?? "compose") === "compose") {
      void header.refreshMembers(id);
    } else {
      // An invitation, a left room or no room: no count, and not the previous room's.
      header.forgetMembers();
    }
  });

  $effect(() => {
    const args = typingArgs(typingStore.users, castStore.castFor(roomsStore.selectedId), roomsStore.selectedId);
    let current = true;
    if (args.typers.length === 0) {
      typingLine = null;
      // Not a fresh array each run: the dock's effect depends on this one.
      if (untrack(() => typingAgents.length) > 0) typingAgents = [];
      return;
    }
    typingView(args.typers, args.agentIds, args.counterpart)
      .then((view) => {
        if (!current) return;
        typingLine = view.line;
        typingAgents = view.agents;
      })
      .catch(() => {
        if (!current) return;
        typingLine = null;
        typingAgents = [];
      });
    return () => {
      current = false;
    };
  });

  // The dock above the composer. The core decides what it says from the timeline's own rows,
  // so it is asked again on any change of the room, the timeline, who is typing, the turn or
  // the cast: a progress message the agent edits ends "Sent to" only if it is asked again.
  const ackTurn = $derived(liveStore.roomId === roomsStore.selectedId && liveStore.inProgress);
  $effect(() => {
    const id = roomsStore.selectedId;
    if (id === null) {
      acknowledgementStore.clear();
      return;
    }
    void timelineStore.items;
    void acknowledgementStore.ask({
      roomId: id,
      cast: castStore.castFor(id),
      typingAgents,
      inProgress: ackTurn,
    });
  });

  /**
   * The two responsive breakpoints (spec §9), as media queries rather than
   * CSS classes.
   *
   * `1237.98`/`639.98` rather than `1237`/`639`: "below 1238px" has to mean
   * *below*, and a viewport is not necessarily an integer number of CSS
   * pixels (a fractional device-pixel-ratio, a zoom level, or a
   * desktop-webview window dragged to 1237.5px all produce one).
   * `max-width: 1237px` would leave 1237.5px matching neither query;
   * `1237.98px` closes that gap at the same place `min-width: 1238px`
   * opens.
   *
   * **Why 1238 and not the 840 this shipped with.** The question the panel
   * breakpoint has to answer is not "how wide is the window" but "how much
   * is left for the room pane once the roster and the panel have taken
   * theirs" — and the old query asked the first. The roster is `w-72`
   * (288px, border included) and the panel is `w-80` (320px), both fixed,
   * so the pane gets `viewport − 608` whenever the panel is a column. At
   * 839px the panel overlaid and the pane was 551px; at 840px the panel
   * took a column and the pane was **232px** — one pixel of extra window
   * bought a 58% narrower reading surface, the room name collapsed to
   * `B…`, and dispatch-card values broke mid-word into one-word-per-line
   * ladders. The whole 840–1160px band rendered that way.
   *
   * 1238 = 288 (roster) + 320 (panel) + 630 (the sheet). 630px is not a
   * round number picked to feel safe: it is the reading column's own full
   * designed width at these viewports — `max-w-[calc(72ch+4rem)]` in
   * `Timeline.svelte`, i.e. the 72ch measure (566px, measured) plus the
   * `lg:px-8` gutter it owns. So the rule this encodes is: **the panel may
   * take a column only when doing so costs the reading surface nothing.**
   * Below that the panel overlays, which narrows nothing — it is painted
   * over the pane rather than subtracting from it.
   *
   * A viewport query is the right instrument for a remaining-width test
   * here precisely *because* both other columns are fixed: `viewport ≥
   * 1238` and `viewport − 288 − 320 ≥ 630` are the same predicate, and
   * `matchMedia` can only see the first.
   *
   * **And 1294 when the spaces rail is up.** The rail is a fourth fixed
   * column, 56px wide, so on an account with spaces the same subtraction
   * reads `viewport − 344 − 320`, and the threshold that keeps the sheet at
   * its full 630 moves with it: 1294 = 56 + 288 + 320 + 630. Keeping the
   * single 1238 would have quietly re-broken the rule this constant exists
   * to encode — across 1238–1293 the panel would take a column and leave the
   * pane 574px, short of the sheet's own designed width. Not the 232px
   * catastrophe that motivated the revision, which is exactly why it would
   * have gone unnoticed.
   *
   * Two queries rather than one computed string because `matchMedia` is
   * cheap to hold open and a rail can appear (or not) after mount, when
   * `spaces_list` lands — see `panelOverlay` below, which picks between
   * them.
   */
  /**
   * Read from the generated tokens rather than written down.
   *
   * The arithmetic above is now `design/tokens.toml`'s, not this comment's:
   * `--breakpoint-panel-column` is emitted as roster + panel + sheet, and
   * the with-rail variant adds the rail. Widen the roster there and both
   * thresholds follow. That matters more than it sounds — the rail was
   * recorded as 55px in the token source's first draft, and only writing
   * this line caught it against `SpacesRail.svelte`'s `w-14`.
   *
   * The `- 0.02` is applied here rather than baked into the token because
   * it is a media-query artefact, not a layout constant: "below 1238px" has
   * to mean "not 1237.5px too", and `1237.98px` closes that gap at exactly
   * the place `min-width: 1238px` starts.
   */
  const belowToken = (name: string) => {
    const raw = getComputedStyle(document.documentElement)
      .getPropertyValue(`--breakpoint-${name}`)
      .trim();
    return `(max-width: ${parseFloat(raw) - 0.02}px)`;
  };

  /** Whether the spaces rail is rendering — the same question
   * `SpacesRail.svelte` asks, through the same function, so the two can
   * never disagree about whether there is a fourth column. */
  const railVisible = $derived(railEntries(spacesStore.spaces).length > 0);

  /** The raw state of the two panel-breakpoint queries. Read through
   * `panelOverlay`, never directly. */
  let panelOverlayWithoutRail = $state(false);
  let panelOverlayWithRail = $state(false);

  /**
   * Below 1238px — or below 1294px with the spaces rail up — the room-info
   * panel stops taking a third column and overlays the room pane instead
   * (spec §9).
   */
  const panelOverlay = $derived(railVisible ? panelOverlayWithRail : panelOverlayWithoutRail);
  /**
   * Below 640px: the roster and the room pane no longer fit side by side,
   * so exactly one of them is on screen at a time and `roomPaneOpen`
   * decides which.
   *
   * This is a `$state` flag driven by `matchMedia`, not a CSS breakpoint,
   * for one specific reason: the back affordance in the room header must
   * not *exist* in the wide layout. A CSS-only collapse would leave a
   * focusable control in the tab order at every width, doing nothing at
   * most of them.
   */
  let narrow = $state(false);
  /**
   * In the collapsed layout, whether the room pane (rather than the roster)
   * is the pane on screen. Meaningless while `narrow` is false — both panes
   * are visible then.
   *
   * Deliberately separate from `roomsStore.selectedId`: the back affordance
   * clears *this*, never the selection. Keeping the room selected is what
   * makes returning to it instant and leaves the timeline subscription
   * alone — re-selecting a room re-arms it from seq 1, which is the hazard
   * `rooms.svelte.ts`'s module comment describes at length, and doing that
   * on every back-and-forth would be a real regression rather than a
   * cosmetic one. `RoomList` skips the re-select for the already-selected
   * room for the same reason.
   */
  let roomPaneOpen = $state(false);
  /**
   * Whether the room-info panel is open. Deliberately **not** reset on a
   * room switch: `RoomInfoPanel` below is itself remounted per room (`{#key
   * roomsStore.selectedId}`, same as `Timeline`), so leaving this `true`
   * across a switch means the panel stays open and simply shows the newly
   * selected room's info next — the more useful behavior, and one less
   * thing for a room-switch effect to have to remember to do.
   */
  let showRoomInfo = $state(false);
  /** Whether the create/join panel is up. */
  let newRoomOpen = $state(false);
  /**
   * The space whose invitation is being answered, or `null`.
   *
   * Held as an id rather than the summary itself so the panel keeps naming
   * the right space if the rail is re-read underneath it; the name is looked
   * up from the store at render time, and a space that disappears from the
   * list closes the panel rather than leaving it offering a vanished
   * invitation.
   */
  let spaceInviteId = $state<string | null>(null);
  const spaceInvite = $derived(
    spaceInviteId === null
      ? null
      : (spacesStore.pending.find((space) => space.id === spaceInviteId) ?? null),
  );

  // Same avatar-cache pattern `RoomList` uses, instantiated separately and
  // keyed by room id — the header and the roster each fetch and cache their
  // own copy rather than sharing one, per spec: no cross-component avatar
  // cache exists in this codebase to share.
  const headerAvatarCache = createAvatarCache();

  /**
   * The parsed identity (glyph/name/role) of the selected room, per spec
   * §5.1/§6.2. Falls back to `roomsStore.selectedId` as the raw name, same
   * as the header did before this parse existed, for the edge case where
   * `selectedId` names a room the store has never had a summary for.
   *
   * Reads `selectedRoomName` rather than searching `roomsStore.rooms`
   * itself, and the difference is the spaces rail: a space filter can
   * legitimately remove the *open* room from the roster (design §7 requires
   * the pane to keep showing it), and searching the roster made the header
   * fall back to `!id:server` the instant it did.
   */
  const selectedIdentity = $derived(
    roomsStore.selectedIdentity ?? {
      glyph: null,
      name: roomsStore.selectedRoomName ?? roomsStore.selectedId ?? "",
      role: null,
      initial: "?",
    },
  );

  /**
   * Which pane is on screen. Both, unless the layout has collapsed — and
   * `roomVisible` additionally insists on a selected room, so a collapsed
   * layout can never show the room pane's "Choose a room from the roster."
   * empty state, which is the one state whose header (and with it the back
   * affordance) doesn't render.
   *
   * The two panes stay *mounted* either way and the hidden one is
   * `display: none` — not `{#if}`-ed out. Unmounting the room pane would
   * discard `Composer`'s per-room drafts and `Timeline`'s scroll position
   * on every trip back to the roster, and unmounting the roster would drop
   * `RoomList`'s avatar cache and re-fetch every avatar over IPC. Neither
   * is a cost the back button should carry. `hidden` also takes the pane
   * out of the tab order and the accessibility tree, which is what makes
   * "one pane at a time" true for a keyboard or screen-reader user too.
   */
  const rosterVisible = $derived(!narrow || !roomPaneOpen);
  const roomVisible = $derived(
    !narrow || (roomPaneOpen && roomsStore.selectedId !== null),
  );

  /**
   * Whether `RoomInfoPanel` is actually going to render. It belongs to the
   * room pane, so it renders only when that pane is on screen — otherwise
   * the overlay would float over the roster in the collapsed layout.
   */
  const panelOpen = $derived(Boolean(roomsStore.selectedId && showRoomInfo && roomVisible));

  /**
   * Whether the panel is occupying a column of its own rather than
   * overlaying the room pane — the re-derived form of the old `panelOpen`
   * test, which decided which element carries the `--inset-right`
   * safe-area padding on the assumption that an open panel always took the
   * third column.
   *
   * The rule it encodes is unchanged: the rightmost element in the layout
   * carries `--inset-right`. What changed is that an *overlaying* panel
   * doesn't relieve `<section>` of the job — the section is still the
   * rightmost column, the panel is just painted on top of part of it, and
   * the section's own composer and timeline still have to clear the safe
   * area for the whole time the panel is shut. So the section keeps the
   * padding whenever the panel is not a column, and `RoomInfoPanel` — which
   * is the rightmost content in *both* layouts whenever it renders at all —
   * carries its own.
   */
  const panelTakesColumn = $derived(panelOpen && !panelOverlay);

  /**
   * Whether the panel is a modal overlay rather than a third column — the
   * only geometry in which it gets dialog semantics. In the wide layout it
   * is a column beside the room pane, covers nothing, and must keep
   * behaving like an ordinary region: no `role="dialog"`, no `aria-modal`,
   * no scrim, no `inert` on its neighbours, and Escape left to whatever
   * else might want it.
   */
  const panelIsModal = $derived(panelOpen && panelOverlay);

  /**
   * The safe-area padding each pane carries.
   *
   * The rule is "whichever element is on an outer edge of the layout pays
   * that edge's inset", and the collapsed layout broke it by assuming the
   * two panes are always both on screen. Below 640px exactly one of them
   * is (`rosterVisible`/`roomVisible`, `display: none` for the other), so
   * the *visible* pane is on both outer edges at once and has to pay both:
   * with `--inset-left` living only on `<aside>`, the room pane's back
   * button sat at x=12 under a simulated 44px cutout, and with
   * `--inset-right` living only on `<section>`, the roster ran to x=479 of
   * a 480px viewport. Landscape on a notched phone is exactly the case the
   * collapse exists for.
   *
   * Above 640px nothing changes: the roster keeps the left inset, and the
   * right one stays with whichever element is genuinely rightmost — the
   * section, or `RoomInfoPanel` when it takes a column (see
   * `panelTakesColumn`). `narrow` implies `panelOverlay` (640 < 1238), so
   * the section never has to weigh both conditions at once.
   *
   * This now sits on the **roster group** — the wrapper holding the spaces
   * rail and the roster — rather than on `<aside>` itself, which is why the
   * rail's arrival did not need a second inset rule. Whichever of the two is
   * actually leftmost, the group is, and the padding lands outside both. The
   * wrapper carries `bg-surface-sunken` so the padded strip is still the
   * roster's own ground under a cutout rather than a bar of the shell's
   * `--color-surface` showing through.
   */
  const rosterGroupInsets = $derived(
    narrow
      ? "padding-left: var(--inset-left); padding-right: var(--inset-right);"
      : "padding-left: var(--inset-left);",
  );
  const sectionInsets = $derived(
    (narrow ? "padding-left: var(--inset-left); " : "") +
      (panelTakesColumn ? "" : "padding-right: var(--inset-right);"),
  );

  /**
   * The `Info` button, so focus can be put back on it when the modal
   * overlay closes. A modal that returns focus to `document.body` strands
   * a keyboard user at the top of the page with no memory of where they
   * were; returning it to the control that opened the panel is the whole
   * contract.
   */
  let infoButton = $state<HTMLButtonElement | null>(null);

  /**
   * Closes the panel and restores focus to `Info`.
   *
   * `await tick()` is load-bearing, not politeness: while the overlay is
   * open the room pane is `inert`, and `Info` lives inside it. Focusing an
   * inert element is a no-op, so the focus call has to happen after Svelte
   * has flushed the DOM update that takes `inert` back off.
   */
  /**
   * Responding to the selected room's invitation.
   *
   * Named functions rather than inline closures, and the `null` guard is
   * real rather than a `!`. The template's narrowing of
   * `roomsStore.selectedId` does not reach inside a closure — the closure
   * runs later, by which time the selection may be anything at all.
   * svelte-check caught exactly that when these were arrow functions at the
   * call site, which is the kind of thing 23 new prop interfaces are going
   * to keep producing.
   */
  async function acceptSelectedInvitation(): Promise<void> {
    const id = roomsStore.selectedId;
    if (id === null) return;
    await roomsStore.acceptInvitation(id);
  }

  async function declineSelectedInvitation(): Promise<void> {
    const id = roomsStore.selectedId;
    if (id === null) return;
    await roomsStore.declineInvitation(id);
  }

  /**
   * The spaces rail's avatars, resolved here rather than inside the rail.
   *
   * The rail used to hold its own `createAvatarCache()`. It takes resolved
   * values now, so the cache lives with the component that owns the data —
   * and the cache's own rule comes with it: `get` is called for **every**
   * entry rather than only those whose `avatarUrl` is set, because that
   * field is only populated in some cases and gating on it would silently
   * skip exactly the spaces that need resolving.
   */
  const spaceAvatars = createAvatarCache();

  const railAvatars = $derived.by(() => {
    const out: Record<string, string | null> = {};
    for (const space of spacesStore.spaces) {
      out[space.id] = spaceAvatars.get(space.id);
    }
    return out;
  });

  /**
   * Opens a room that has just been created or joined.
   *
   * Both halves matter. The rail is re-read because joining by alias is one
   * of the ways a space arrives, and a space that appeared while the panel
   * was open would otherwise stay invisible until the next launch. Then the
   * room is selected. This was `NewRoomPanel`'s own `finish`, minus the
   * close — which the panel still owns, because it owns its own dismissal.
   */
  async function openNewlyReachableRoom(roomId: string): Promise<void> {
    await spacesStore.load().catch(() => {});
    roomsStore.select(roomId);
  }

  async function closeRoomInfo(): Promise<void> {
    const restoreFocus = panelIsModal;
    showRoomInfo = false;
    if (!restoreFocus) return;
    await tick();
    infoButton?.focus();
  }

  /**
   * Escape dismisses the modal overlay. Bound on the window rather than on
   * the panel because the panel is not guaranteed to hold focus — the
   * operator may have clicked the scrim, or focus may have been reset by
   * something outside this component — and a modal that only closes while
   * it happens to be focused is not really dismissible.
   *
   * Guarded on `panelIsModal`: in the column layout Escape must do
   * nothing, because there the panel is not a dialog and nothing is
   * covered.
   */
  function onWindowKeydown(event: KeyboardEvent): void {
    // Before the `:modal` query below: this runs on every keystroke in the app.
    if (event.key !== "Escape") return;
    if (
      !escapeClosesPanel({
        key: event.key,
        panelIsModal,
        defaultPrevented: event.defaultPrevented,
        modalDialogOpen: accountOpen || newRoomOpen || document.querySelector("dialog:modal") !== null,
      })
    )
      return;
    event.preventDefault();
    void closeRoomInfo();
  }

  /** Chooses what the sidebar shows; in the collapsed layout that is the roster group. */
  function chooseDestination(d: Destination): void {
    destinations.select(d);
    if (narrow) roomPaneOpen = false;
  }

  /**
   * A room chosen from Needs you, Agents or Search: select it unless it already is (a re-select
   * re-arms the timeline subscription) and, in the collapsed layout, show the room pane. The
   * sidebar stays on its destination.
   */
  function chooseFromDestination(roomId: string): void {
    if (roomId !== roomsStore.selectedId) roomsStore.select(roomId);
    roomPaneOpen = true;
  }

  /**
   * Returns the collapsed layout to the roster. Clears the pane, never the
   * selection — see `roomPaneOpen`.
   */
  function backToRoster(): void {
    roomPaneOpen = false;
  }

  /**
   * Whether a file is currently being dragged over the window.
   *
   * The attachments design (§8) asks for a visible drop state, "or the
   * reader cannot tell the app accepts drops at all", in `--color-accent` —
   * this is not a decision, so it does not get the signal colour.
   *
   * **What actually drives it, stated honestly, because the answer is
   * platform-dependent.** The drop itself is handled entirely in Rust
   * (`core::attachments::on_files_dropped`, which stages the file and emits
   * `sm://attachment/staged`); nothing here touches the dropped file, reads
   * `dataTransfer`, or listens for Tauri's `tauri://drag-drop` — see
   * `Composer.svelte`'s listener comment for why that last one is a rule
   * rather than a preference. What this needs is only the *hover* fact, and
   * the DOM's own drag events are the one source of it that carries no
   * paths at all. They are best-effort: Tauri's OS-level drag-drop handler
   * intercepts drags before the webview sees them on Windows (which is why
   * `dragDropEnabled: false` exists), so on that platform this state may
   * never light up and the standing hint on the composer's attach control
   * ("or drop one on the window") is what tells the reader drops work. The
   * alternative — `tauri://drag-enter`/`drag-over` — reports the hover
   * reliably on every platform *and* hands the webview the raw paths of the
   * files being dragged, which is precisely the thing §3's discipline
   * exists to refuse.
   *
   * `preventDefault` on both events is defensive, not participatory: if a
   * drag *does* reach the webview, the default action for dropping a file
   * on a page is to navigate to it, which would replace the running app
   * with a `file://` view of whatever was dropped. Cancelling the default
   * suppresses that; the Rust handler is upstream and unaffected.
   */
  let dropActive = $state(false);
  /**
   * `dragleave` fires on every element boundary crossed, including ones
   * inside the window, so it cannot be trusted on its own to mean "the drag
   * has left". A short grace period that any subsequent `dragover` cancels
   * is the standard fix. The longer idle timer below covers the case that
   * has no DOM event at all: a drop consumed by Tauri's own handler, after
   * which no further `dragover` ever arrives.
   */
  const DROP_LEAVE_GRACE_MS = 120;
  const DROP_IDLE_MS = 1200;
  let dropClearTimer: ReturnType<typeof setTimeout> | undefined;

  function scheduleDropClear(delayMs: number): void {
    clearTimeout(dropClearTimer);
    dropClearTimer = setTimeout(() => {
      dropActive = false;
    }, delayMs);
  }

  function onWindowDragOver(event: DragEvent): void {
    event.preventDefault();
    dropActive = true;
    scheduleDropClear(DROP_IDLE_MS);
  }

  function onWindowDragLeave(): void {
    scheduleDropClear(DROP_LEAVE_GRACE_MS);
  }

  function onWindowDrop(event: DragEvent): void {
    // Deliberately reads nothing off `event.dataTransfer`: the file is the
    // Rust handler's business, and this handler's only job is to stop the
    // webview navigating to it.
    event.preventDefault();
    clearTimeout(dropClearTimer);
    dropActive = false;
  }

  onDestroy(() => clearTimeout(dropClearTimer));

  /**
   * Whether to *show* the drop state. A drop with no room focused is
   * ignored by the core (`on_files_dropped` logs "no room is focused" and
   * returns), so promising otherwise would be a lie — and the strip it
   * would produce has nowhere to appear, since the composer only exists
   * inside a selected room.
   */
  const showDropState = $derived(dropActive && roomVisible && roomsStore.selectedId !== null);

  // The `matchMedia` listeners behind `panelOverlay`/`narrow`. A separate,
  // *synchronous* `onMount` from the session-restore one below, because
  // only a synchronous callback's return value is used as the unmount
  // teardown — an `async` one returns a promise Svelte will not call.
  onMount(() => {
    const overlayQuery = window.matchMedia(belowToken("panel-column"));
    const railOverlayQuery = window.matchMedia(
      belowToken("panel-column-with-rail"),
    );
    // 640 is a plain Tailwind breakpoint, not a derived one: it is where
    // the roster and the room pane stop fitting side by side at all,
    // which is a different question from where the panel fits.
    const collapseQuery = window.matchMedia("(max-width: 639.98px)");

    function applyCollapse(matches: boolean): void {
      // On the transition *into* the collapsed layout, land on whatever the
      // operator was already reading: the room pane if a room is selected,
      // the roster if not. Only on the edge — recomputing this on every
      // resize event would yank a reader who has deliberately gone back to
      // the roster into the room again.
      if (matches && !narrow) roomPaneOpen = roomsStore.selectedId !== null;
      narrow = matches;
    }
    function onCollapseChange(event: MediaQueryListEvent): void {
      applyCollapse(event.matches);
    }
    function onOverlayChange(event: MediaQueryListEvent): void {
      panelOverlayWithoutRail = event.matches;
    }
    function onRailOverlayChange(event: MediaQueryListEvent): void {
      panelOverlayWithRail = event.matches;
    }

    panelOverlayWithoutRail = overlayQuery.matches;
    panelOverlayWithRail = railOverlayQuery.matches;
    applyCollapse(collapseQuery.matches);
    overlayQuery.addEventListener("change", onOverlayChange);
    railOverlayQuery.addEventListener("change", onRailOverlayChange);
    collapseQuery.addEventListener("change", onCollapseChange);
    return () => {
      overlayQuery.removeEventListener("change", onOverlayChange);
      railOverlayQuery.removeEventListener("change", onRailOverlayChange);
      collapseQuery.removeEventListener("change", onCollapseChange);
    };
  });

  // The core's blocked list. Installed before the session restores, because the
  // core emits it as sync starts. `unlistenIgnored` is a plain variable and not
  // an `onMount` return value: that callback is `async`, and Svelte only calls a
  // synchronous one.
  let unlistenIgnored: (() => void) | null = null;
  let unlistenOpen: (() => void) | null = null;
  let unlistenNavigate: (() => void) | null = null;
  let unlistenCall: (() => void) | null = null;
  let destroyed = false;
  onDestroy(() => {
    destroyed = true;
    unlistenIgnored?.();
    unlistenOpen?.();
    unlistenNavigate?.();
    unlistenCall?.();
  });

  /** A notification was clicked: the window is forward; show its room (the collapsed layout too). */
  async function openFromNotification(roomId: string): Promise<void> {
    await openRoomFromNotification(roomId, {
      selectedRoomId: roomsStore.selectedId,
      selectRoom: (id) => roomsStore.select(id),
    });
    roomPaneOpen = true;
  }

  onMount(() => windowFocus.start());
  // The device's "keep running in the tray" choice reaches Rust before anyone can close the window.
  onMount(() => void closeBehaviour.install());
  // Calls (off by default): Rust hears the device's choice, and every change comes back whole.
  onMount(() => {
    onCall((snapshot) => callsStore.apply(snapshot))
      .then((unlisten) => {
        if (destroyed) unlisten();
        else unlistenCall = unlisten;
      })
      .catch((err: unknown) => console.error("could not listen for calls", err));
    void callsStore.install();
  });

  onMount(async () => {
    onIgnoredUsers((ids) => safetyStore.apply(ids))
      .then((unlisten) => {
        if (destroyed) unlisten();
        else unlistenIgnored = unlisten;
      })
      .catch((err: unknown) => console.error("could not listen for the blocked list", err));
    onNotificationOpen((roomId) => void openFromNotification(roomId))
      .then((unlisten) => {
        if (destroyed) unlisten();
        else unlistenOpen = unlisten;
      })
      .catch((err: unknown) => console.error("could not listen for notification clicks", err));
    onNavigate((to) => navigateTo(to, chooseDestination))
      .then((unlisten) => {
        if (destroyed) unlisten();
        else unlistenNavigate = unlisten;
      })
      .catch((err: unknown) => console.error("could not listen for tray navigation", err));
    try {
      restored = await roomsStore.restoreSession();
    } catch (err) {
      // No session to restore, or a store/network hiccup while checking —
      // either way there's nothing to show here. Login screen handles
      // reporting typed errors to the user; this gate just falls through.
      console.error("restoreSession failed", err);
      restored = false;
    } finally {
      checking = false;
    }
    if (!restored) {
      // Also a way back to /login (no session, or a revoked one): whatever the last
      // account left in these stores must not be there for the next sign-in.
      resetSessionState();
      await goto("/login");
      return;
    }
    // Session start is the spaces rail's one-shot fetch (spaces-rail design
    // §5). Spaces change far less than the room list, so they are not a
    // third streamed channel — and this is the moment there is a session to
    // ask. Not awaited: the rail appearing (or not) must not hold up the
    // roster and timeline, which are already streaming by now, and `load`
    // reports its own failures rather than throwing.
    void spacesStore.load();
    // The core emits the blocked list once when the session starts, which can be
    // before the listener above exists; ask for it, and let a later event win.
    void safetyStore.seed(async () => (await blockedUsers()).map((m) => m.userId));
    // The core forgets the reader's hidden events whenever an account starts
    // (login and restore both land here); hand it this device's set, so the
    // rows reported here come back marked `hidden`. Later reports push from
    // `safetyStore.hide`.
    void safetyStore.pushHidden();
    void accountStore.load();
    // Recovery is set up after a fresh sign-in only, never after a restore —
    // `consumeFreshSignIn` is set by /login alone. Not awaited, and a failure
    // is silent: the user is not interrupted, and a device that cannot read its
    // history is still offered the recovery-key screen from "Encryption recovery".
    // One read of the one-shot mark serves both: notification permission is asked
    // after a fresh sign-in only (`setUpAfterSignIn`), and so is recovery.
    if (setUpAfterSignIn({ notificationPermission })) {
      void ensureRecovery()
        .then((key) => {
          if (key) void openRecovery(key);
        })
        .catch(() => {})
        .finally(() => {
          // The first-run demo waited for this: a new key is shown before anything else.
          recoverySettled = true;
        });
    } else {
      recoverySettled = true;
    }
  });

  /**
   * Signs out and returns to the login screen.
   *
   * Navigates to /login whichever way the command goes. The core clears the
   * session, secrets and stores before it can fail (the only failure left
   * after that point is deleting the store directory), and
   * `roomsStore.logout` clears local state in a `finally` — so on an error
   * the user is logged out regardless, and leaving them staring at a room
   * list for an account that no longer exists would be the worse outcome.
   */
  /**
   * The recovery screen, and the state it opens onto.
   *
   * Read when the panel opens rather than held live: the state only changes as
   * a result of what happens *in* the panel, and a subscription would be three
   * moving parts to save one call.
   */
  let recoveryOpen = $state(false);
  let recoveryState = $state<"enabled" | "disabled" | "incomplete" | "unknown">("unknown");
  /** The key just created at sign-in, shown once by the panel. */
  let recoveryNewKey = $state<string | null>(null);

  /**
   * The first-run demo (iOS `RootView`): over the signed-in app when it is queued and unseen, and
   * never while a new recovery key is being set up or shown. It opens when that panel closes.
   * `recoverySettled` is false from a fresh sign-in until `ensureRecovery` has answered, so the
   * demo cannot slip in before the key panel has had its chance to open.
   */
  const firstRun = browserOnboarding();
  let recoverySettled = $state(false);
  let demoOpen = $state(false);
  /** Closed in this run, whether or not storage took the "seen" mark, so a refusing store cannot reopen it. */
  let demoDone = $state(false);
  $effect(() => {
    const holdForRecovery = !recoverySettled || (recoveryOpen && recoveryNewKey !== null);
    if (!demoOpen && !demoDone && demoDue({ demoPending: firstRun.demoPending, demoSeen: firstRun.demoSeen }, holdForRecovery)) {
      demoOpen = true;
    }
  });
  function finishDemo(): void {
    firstRun.finishDemo();
    demoDone = true;
    demoOpen = false;
  }

  async function openRecovery(newKey: string | null = null): Promise<void> {
    recoveryNewKey = newKey;
    recoveryOpen = true;
    try {
      recoveryState = await ipcRecoveryState();
    } catch (err) {
      // "unknown" already reads as "checking", which is the honest thing to
      // show when the question could not be asked.
      console.error("could not read recovery state", err);
    }
  }

  let accountOpen = $state(false);
  let version = $state<string | null>(null);

  /** Who this account has blocked, read each time the panel opens; `null` when it could not be. */
  let blockedList = $state<RoomMember[] | null>(null);
  let accountOpening = 0;

  async function unblockFromAccount(userId: string): Promise<string | null> {
    const refused = await unblock(userId);
    if (refused === null && blockedList !== null) {
      blockedList = blockedList.filter((m) => m.userId !== userId);
    }
    return refused;
  }

  async function openAccount(): Promise<void> {
    accountOpen = true;
    blockedList = null;
    // Whether the tray can be seen may have changed since start (a panel extension turned on).
    void closeBehaviour.refresh();
    // Only the newest opening's answer may land; a failed first load is tried again here.
    const mine = ++accountOpening;
    blockedUsers().then(
      (list) => {
        if (mine === accountOpening) blockedList = list;
      },
      () => {
        if (mine === accountOpening) blockedList = null;
      },
    );
    if (accountStore.account === null) void accountStore.load();
    try {
      version = await appVersion();
    } catch (err) {
      // No version line is better than a wrong one (outside Tauri, say).
      console.error("could not read the app version", err);
    }
  }

  // The homeserver ended an OAuth session and refreshing could not bring it
  // back (`core::auth::oauth::spawn_expiry_watch`). Nothing is signed out:
  // the person is asked to sign in again (`reauth.ts`), over what is already
  // on screen. Held here rather than derived, so a later connection state
  // cannot take the question away before it is answered.
  let reauth = $state<ReauthPrompt | null>(null);
  let signingInAgain = $state(false);
  $effect(() => {
    const asked = reauthFrom({ state: connectionStore.state, message: connectionStore.message });
    if (asked !== null) reauth = asked;
  });

  async function signInAgain(): Promise<void> {
    if (reauth === null || signingInAgain) return;
    const waiting = { ...reauth, problem: null };
    reauth = waiting;
    signingInAgain = true;
    try {
      const outcome = await roomsStore.signInAgain();
      if (outcome === "newDevice") {
        // A new device's client: the open room, the spaces and the account
        // belonged to the old one.
        spacesStore.clear();
        void spacesStore.load();
        void accountStore.load();
      }
      reauth = reauthAfter(outcome);
    } catch (err) {
      reauth = { ...waiting, problem: errorMessage(err) };
    } finally {
      signingInAgain = false;
    }
  }

  // Swallows every error and always navigates to /login, so SignOutConfirm's
  // inline failure branch is unreachable in the app (by design).
  async function signOut(): Promise<void> {
    if (signingOut) return;
    signingOut = true;
    try {
      await roomsStore.logout();
    } catch (err) {
      console.error("logout failed", err);
    } finally {
      // Whichever way logout went, the account's spaces are no longer this
      // app's to show — `roomsStore.logout` clears the room list in its own
      // `finally` for exactly the same reason. Without this the next
      // account's mount would render the previous one's rail for the frames
      // between restoring and its own `spaces_list` landing.
      spacesStore.clear();
      // The next account must not inherit this one's pending edits and replies,
      // blocked list, hidden messages or name.
      resetSessionState();
      reauth = null;
      signingOut = false;
    }
    await goto("/login");
  }
</script>

<!--
  Top level, not inside the `restored` branch: `<svelte:window>` may only
  appear at the top level of a component. The handler is a no-op unless
  `panelIsModal`, which cannot be true before the app has rendered, so an
  always-mounted listener costs one comparison per keystroke and nothing
  else.
-->
<svelte:window
  onkeydown={onWindowKeydown}
  ondragover={onWindowDragOver}
  ondragleave={onWindowDragLeave}
  ondrop={onWindowDrop}
/>

{#if checking}
  <main
    class="flex min-h-dvh flex-col items-center justify-center bg-surface p-8"
    style="padding-top: calc(2rem + var(--inset-top)); padding-bottom: calc(2rem + var(--inset-bottom));"
  >
    <p class="text-ui text-content-muted">Restoring session…</p>
  </main>
{:else if restored}
  <div class="flex h-dvh flex-col bg-surface" style="padding-top: var(--inset-top); padding-bottom: var(--inset-bottom);">
    {#if reauth}
      <ReauthBanner
        prompt={reauth}
        busy={signingInAgain}
        onSignInAgain={() => void signInAgain()}
        onSignOut={() => void signOut()}
      />
    {/if}
    <!--
      `relative`: the containing block an overlaying `RoomInfoPanel`
      positions against below 840px. It is the pane row, not the whole app
      shell, so the overlay spans the height between the top and the bottom safe area.
    -->
    <div class="relative flex min-h-0 flex-1">
      <!--
        The roster group: the spaces rail and the roster, which travel
        together.

        **The rail collapses with the roster, and that is the whole narrow
        -layout decision** (spaces-rail design §7). Below 640px exactly one
        pane is on screen, and the rail is part of the navigation pane, not
        of the room pane — so when the roster is showing, the rail is beside
        it, and when the room pane is showing, both are gone. The reader
        reaches the rail exactly the way they already reach the roster: the
        header's "‹ Chats" button.

        The alternative — hiding the rail below 640px while keeping the
        filter — is the one thing §7 rules out by name: a space selected at
        1905px would survive a resize to 700px with no affordance left to
        clear it, and the roster would look like an account that had lost
        most of its rooms. Keeping the rail costs 56px of a 640px-or-narrower
        viewport, which the roster (already `flex-1` there) absorbs; losing
        the way back costs the reader their rooms.

        Everything that used to live on `<aside>` and describes *the
        navigation column as a whole* moved here: which pane is visible, the
        safe-area insets (see `rosterGroupInsets`), and `inert` while the
        info panel is a modal overlay — the rail is behind that overlay at
        700px exactly as the roster is, and `aria-modal`'s claim has to be
        true of both. `<aside>`'s own classes are otherwise unchanged.
      -->
      <div
        class="{rosterVisible ? 'flex' : 'hidden'} {narrow
          ? 'min-w-0 flex-1'
          : 'shrink-0'} bg-surface-sunken"
        style={rosterGroupInsets}
        inert={panelIsModal}
      >
        <SpacesRail
          spaces={spacesStore.spaces}
          selectedId={spacesStore.selectedId}
          avatars={railAvatars}
          onSelect={(spaceId) => void spacesStore.select(spaceId)}
          onInvitation={(spaceId) => (spaceInviteId = spaceId)}
          onAvatarFailed={(spaceId) => spaceAvatars.markFailed(spaceId)}
        />
        <aside
          class="flex {narrow
            ? 'min-w-0 flex-1'
            : 'w-72 shrink-0'} flex-col border-r border-border bg-surface-sunken"
        >
          <!--
            The roster's title, and under it the app's one connection line
            (O4; iOS's subtitle under "Chats"). The line renders nothing when
            live, so the title sits alone then.
          -->
          <div class="shrink-0 px-3 pt-3">
            <h2 class="text-ui-lg font-medium text-content" data-testid="sidebar-title">{destinationTitle}</h2>
            <ConnectionLine state={connectionStore.state} message={connectionStore.message} />
          </div>
          <!--
            The four places the sidebar can show, above the roster (iOS `SidebarDestinations`).
            The room pane keeps the open room whichever is chosen.
          -->
          <SidebarDestinations
            selected={destinations.selected}
            badgeCount={destinations.badgeCount}
            onSelect={chooseDestination}
          />
          <!--
            Starting a conversation sits above the roster, where the list of
            conversations is — not in the room header, which is about the room
            you are already in.
          -->
          <div class="shrink-0 px-3 py-2">
            <button
              type="button"
              onclick={() => (newRoomOpen = true)}
              class="w-full rounded-control border border-border px-3 py-1.5 text-ui font-medium text-content-muted transition-colors hover:bg-surface hover:text-content"
            >
              New conversation
            </button>
          </div>
          <div class="min-h-0 flex-1">
            <!--
              `onSelect` is how the collapsed layout learns a room was
              chosen. It is a notification, not the selection itself:
              `RoomList` still owns the `roomsStore.select` call (see its doc
              comment), and this page only decides which pane to show as a
              result. A `$effect` watching `selectedId` could not do this job
              — choosing the room that is *already* selected doesn't change
              that value, so returning to it from the roster would silently
              do nothing.
            -->
            <!--
              The roster stays mounted whichever destination shows, and is hidden (out of the layout,
              the tab order and the accessibility tree) rather than unmounted: a return to Chats
              would otherwise rebuild its avatar cache (every avatar over IPC again), lose the scroll
              position and flash "No rooms yet" until the first read landed.
            -->
            <KeptPane active={destinations.selected === "chats"}>
              <RoomList onSelect={() => (roomPaneOpen = true)} />
            </KeptPane>
            {#if destinations.selected === "needsYou"}
              <NeedsYouList
                inbox={destinations.inbox}
                {nowMs}
                showsState={true}
                avatars={headerAvatarCache}
                selectedId={roomsStore.selectedId}
                onSelect={chooseFromDestination}
              />
            {:else if destinations.selected === "agents"}
              <AgentsList
                agents={destinations.agents}
                {nowMs}
                statuses={destinations}
                avatars={headerAvatarCache}
                selectedId={roomsStore.selectedId}
                onSelect={chooseFromDestination}
              />
            {:else if destinations.selected === "search"}
              <SearchPanel
                embedded
                rooms={roomsStore.rooms}
                scope={roomsStore.selectedId
                  ? { roomId: roomsStore.selectedId, name: selectedIdentity.name }
                  : null}
                onSearch={searchMessages}
                onOpenRoom={chooseFromDestination}
              />
            {/if}
          </div>
          <!--
            One "Account" button: appearance, links, encryption recovery and
            sign out live in the panel it opens (`AccountPanel`).
          -->
          <div class="shrink-0 border-t border-border p-2">
            <button
              type="button"
              onclick={() => void openAccount()}
              disabled={signingOut}
              class="w-full rounded-control px-3 py-2 text-left text-ui text-content-muted transition-colors hover:bg-surface-sunken hover:text-content disabled:opacity-60"
            >
              {signingOut ? "Signing out…" : "Account"}
            </button>
          </div>
        </aside>
      </div>
      <!--
        `inert` while the panel is a modal overlay, and this is the finding
        it closes: the overlay is opaque and pinned over this pane's right
        320px, but every control underneath it stayed in the tab order —
        57 of them at 480px in the harness, including a pending decision's
        Approve and Decline buttons, which a keyboard user could reach and
        activate without ever seeing them. `inert` removes the whole
        subtree from the tab order, from hit-testing and from the
        accessibility tree in one attribute, which is exactly the scope
        wanted; a hand-rolled focus trap would have covered the Tab case
        and left `Decline` half-visible and still clickable with a mouse.

        The roster carries it too (see its own attribute): `aria-modal`
        claims everything outside the dialog is unavailable, and it has to
        be true at 700px where the roster is beside the overlay rather
        than under it. The scrim below is what makes that visible instead
        of merely factual.
      -->
      <!--
        `relative` unconditionally, so the drop notice below can be pinned
        inside this pane without the class list changing between states —
        the same reasoning as Send's `border-transparent`: a box that
        measures the same in both states cannot shift by a pixel when it
        changes.

        The drop state itself is an inset 2px `--color-accent` outline on
        this pane, matching the focus ring's own weight and offset (spec §9)
        because it means the same kind of thing: *this* is what your input
        is about to land in. `outline` rather than a border, so nothing
        reflows while a file is in the air.
      -->
      <section
        class="{roomVisible ? 'flex' : 'hidden'} relative min-w-0 flex-1 flex-col {showDropState
          ? 'outline outline-2 -outline-offset-2 outline-accent'
          : ''}"
        style={sectionInsets}
        inert={panelIsModal}
      >
        <!-- The call bar, whichever room is open: one call at a time, and Hang up always in reach. -->
        {#if callsStore.snapshot.call !== null}
          <CallBar
            call={callsStore.snapshot.call}
            onMute={(muted) => void callsStore.setMuted(muted)}
            onHangUp={() => void callsStore.hangUp()}
          />
        {/if}
        {#if roomsStore.selectedId}
          {@const headerAvatar = headerAvatarCache.get(roomsStore.selectedId)}
          {@const callAgent = castStore.castFor(roomsStore.selectedId)?.counterpart ?? null}
          {@const callNotice = noticeFor(callsStore.snapshot, roomsStore.selectedId)}
          <!--
            The only header this room pane has: the selected room's parsed
            identity (avatar, name, role chip — spec §5.1/§6.2, already
            known from `roomsStore.rooms`, no extra fetch) plus the
            one way to reach the room-info panel —
            there was previously no surface at all for a room's
            topic/alias/member list; see `RoomInfoPanel.svelte`'s doc
            comment.

            Under the name, a second line (M4 A1, owner Q3): the status pill of an agent's room,
            else the member count of a room of people (`roomInfo`, fetched on selection). Either
            is absent until the core answers, and the line then takes no height.

            `bg-surface-sunken`, so the header joins the field rather than
            capping the sheet. It was the last element outside the depth
            stack: the roster, the timeline field and the composer are all
            sunken, and the header — inheriting the shell's
            `--color-surface` — was a full-width lit bar sitting over them.
            Rendered side by side at 1905px and 700px in both themes, that
            reads as two lit regions in an L rather than one column, and
            the sheet stops being *the* lit surface. Sunken makes the
            header and the composer a matching pair of trays bracketing the
            reading column, which is what the 700px case makes obvious:
            there the sheet fills the pane, so the trays are the only thing
            giving it edges.

            It does not vanish into the roster it now shares a tone with —
            the roster's own `border-r` runs the full height of the pane
            row, including past this header, and the `border-b` below
            separates it from the field. The hairline matters *more* than
            it did (the tone step it used to have is gone) and happens to
            get stronger in dark at the same time: `--color-border` reads
            1.30:1 on `surface` and 1.41:1 on the darkened `sunken`.
          -->
          <div
            class="flex shrink-0 items-center justify-between gap-3 border-b border-border bg-surface-sunken px-4 py-2"
          >
            <div class="flex min-w-0 items-center gap-2">
              {#if narrow}
                <!--
                  The way back to the roster, and the reason `narrow` is a
                  `$state` flag rather than a CSS breakpoint: above 640px
                  the roster is already on screen, so this button would be
                  a control that does nothing — reachable by Tab, named to
                  a screen reader, and inert. It must not exist there, so
                  it isn't rendered there.

                  A word, not just the `‹`: the glyph is `aria-hidden`
                  decoration in the same mono register as the composer's
                  `›` prompt, and "Chats" is what actually names the
                  destination. `-ml-1` pulls its padding back so the label
                  optically aligns with the header's own left edge.

                  `hover:bg-surface`, not `hover:bg-surface-sunken`: the
                  header is sunken now, so a sunken hover would be no
                  hover at all. A control on the sunken ground lifts to
                  `surface` — the convention the roster on the same ground
                  already uses for `Sign out`.
                -->
                <button
                  type="button"
                  onclick={backToRoster}
                  class="-ml-1 flex shrink-0 items-center gap-1 rounded-control px-2 py-1 text-ui font-medium text-content-muted transition-colors hover:bg-surface hover:text-content"
                >
                  <span aria-hidden="true">‹</span>
                  {destinationTitle}
                </button>
              {/if}
              {#if headerAvatar}
                <img
                  src={headerAvatar}
                  alt=""
                  aria-hidden="true"
                  class="h-6 w-6 shrink-0 rounded-pill object-cover"
                  onerror={() => headerAvatarCache.markFailed(roomsStore.selectedId ?? "")}
                />
              {:else}
                <span
                  class="flex h-6 w-6 shrink-0 items-center justify-center rounded-pill bg-surface-raised text-ui font-medium text-content"
                  aria-hidden="true"
                >
                  {selectedIdentity.initial}
                </span>
              {/if}
              <div class="flex min-w-0 flex-col items-start">
                <div class="flex min-w-0 max-w-full items-center gap-2">
                  <span class="min-w-0 truncate text-ui-lg text-content">{selectedIdentity.name}</span>
                  {#if selectedIdentity.role !== null}
                    <!--
                      `min-w-0` and a `max-w`, not `shrink-0`: a `shrink-0` flex
                      item never shrinks below its own nowrap content width, so
                      pairing it with `truncate` makes the truncation dead code
                      and lets a long role push `Info`
                      button out of the header. The role is bounded to 40
                      characters by `core::room_identity`, which caps the damage
                      but does not prevent it. The name is the more important
                      half of the identity, so the chip is the one given a hard
                      ceiling and told to give way first.

                      The ceiling is written out in full because the two
                      obvious short forms are both wrong, and the first one
                      shipped. `max-w-[14ch]` was a *border-box* cap — Tailwind
                      sets `box-sizing: border-box` globally — so `px-2` and
                      the 1px border ate into it: 84px of box, 66px of room,
                      and `SQUAD LEAD` needs 68. The spec's own canonical role
                      (§1, §5.1, §6.2) rendered `SQUAD LE…` at 1905px while the
                      roster row two inches away showed it whole; `CODE &
                      BUILD` (98px) lost four characters. Widening to
                      `max-w-[16ch]` would not have fixed it either: `ch` is
                      the *advance* of `0`, and `--text-label` adds `0.08em` of
                      tracking to every character, so 16ch of box is only
                      ~11 characters of chip.

                      So the cap names what it actually means — sixteen
                      characters of this element's own text (`16ch` of advance
                      plus `16 × 0.08em` of tracking), plus the box it sits in
                      (`px-2` = 1rem, and 2px of border). 127px total, 109px of
                      text. `CODE & BUILD` fits with 29px to spare, and the
                      40-character worst case still truncates rather than
                      reaching `Info`.

                      Those figures are from when the chip was mono capitals
                      with tracking. It is sentence-case sans now
                      (docs/design-language.md §1), which is narrower per
                      character, so the same cap only leaves more room; the
                      `1.28em` term is kept as slack rather than re-measured.
                    -->
                    <span
                      class="min-w-0 max-w-[calc(16ch+1.28em+1rem+2px)] truncate rounded-pill border border-border px-2 py-0.5 text-label text-content-muted"
                    >
                      {selectedIdentity.role}
                    </span>
                  {/if}
                </div>
                <RoomHeaderLine
                  status={headerStatus}
                  word={headerWord}
                  members={headerMembers}
                  notEncrypted={notEncryptedLabel(roomsStore.selectedEncrypted)}
                />
              </div>
            </div>
            <div class="flex shrink-0 items-center gap-3">
              {#if callAgent !== null && callButtonShown(callsStore.snapshot.enabled, callAgent, (roomsStore.selectedAffordance ?? "compose") === "compose", callsStore.snapshot.call, callsStore.snapshot.leaving)}
                <button
                  type="button"
                  data-testid="call-button"
                  onclick={() => void callsStore.start(roomsStore.selectedId!, callAgent)}
                  class="shrink-0 rounded-control px-2 py-1 text-ui font-medium text-content-muted transition-colors hover:bg-surface/60 hover:text-content"
                >
                  {CALL_BUTTON_LABEL}
                </button>
              {/if}
              <!--
                Both grounds inverted with the header (see its comment):
                on a sunken bar, `bg-surface-sunken` for hover and pressed
                is 1.0:1 against the ground — the states would exist in the
                markup and nowhere on screen. This mirrors the roster row,
                which is the app's other control on a sunken ground and
                already solves the same problem the same way: `bg-surface`
                for the sustained state, `bg-surface/60` for hover, so the
                two are told apart rather than collapsing into each other.
                Measured after the swap: hover 1.054:1 light / 1.042:1
                dark, pressed 1.090:1 / 1.088:1 against the header. The
                pressed state is now *stronger* in dark than it was
                (1.035:1). `aria-pressed` carries it regardless — the
                ground was never the only channel — but a state a sighted
                operator cannot see is still a state that is not working.
              -->
              <button
                type="button"
                bind:this={infoButton}
                onclick={() => (showRoomInfo ? void closeRoomInfo() : (showRoomInfo = true))}
                aria-pressed={showRoomInfo}
                class="shrink-0 rounded-control px-2 py-1 text-ui font-medium text-content-muted transition-colors hover:bg-surface/60 hover:text-content {showRoomInfo
                  ? 'bg-surface text-content'
                  : ''}"
              >
                Info
              </button>
            </div>
          </div>
          {#if callNotice !== null}
            <!-- Why a call did not start, or that it ended: this room's, until dismissed. -->
            <div
              role="alert"
              data-testid="call-notice"
              class="flex shrink-0 items-center gap-3 border-b border-border bg-surface-raised px-4 py-2"
            >
              <span class="min-w-0 flex-1 text-ui text-content">{callNotice}</span>
              <button
                type="button"
                aria-label="Dismiss"
                onclick={() => void callsStore.dismiss()}
                class="shrink-0 rounded-control px-2 py-1 text-ui text-content-muted transition-colors hover:bg-surface-sunken hover:text-content"
              >
                ✕
              </button>
            </div>
          {/if}
          {#key roomsStore.selectedId}
            <Timeline roomId={roomsStore.selectedId} onOpenRecovery={() => void openRecovery()}>
              {#snippet overlay()}
                <!-- The dock, then the typing pill: floating capsules over the newest end
                     (iOS `TimelineView.swift:118-146`). They take no room in the layout. -->
                <AcknowledgementDock ack={acknowledgementStore.current} />
                <TypingIndicator text={typingLine} />
              {/snippet}
            </Timeline>
          {/key}
          <!--
            The composer is for rooms this account is *in*. An invitation gets
            Accept / Decline in the same place instead (issue #1), and a room
            that is neither — left, knocked, banned — gets neither: there is
            nothing honest to offer, and a composer that fails at the
            homeserver takes a message and loses it.
          -->
          {#if (roomsStore.selectedAffordance ?? "compose") === "respondToInvitation"}
            <!-- Keyed: the inviter is loaded once per invitation shown. -->
            {#key roomsStore.selectedId}
            <InvitationPanel
              roomId={roomsStore.selectedId}
              loadInviter={() => roomInviter(roomsStore.selectedId!)}
              roomName={roomsStore.selectedRoomName ?? roomsStore.selectedId}
              onAccept={acceptSelectedInvitation}
              onDecline={declineSelectedInvitation}
            />
            {/key}
          {:else if (roomsStore.selectedAffordance ?? "compose") === "compose"}
            <Composer roomId={roomsStore.selectedId} />
          {/if}
        {:else}
          <EmptyRoomState />
        {/if}
        {#if showDropState}
          <!--
            The word half of the drop state — an outline alone says
            "something is happening here", not "let go and this becomes an
            attachment". Sits just above the composer, where the staged
            strip is about to appear, so the eye is already in the right
            place when it does.

            `aria-hidden` and `pointer-events-none`: this is a pointer-only
            affordance with no keyboard or screen-reader equivalent (there
            is no way to drag a file without a pointer), and announcing a
            transient hover state would be noise. The attach button's own
            accessible name is the reachable path to the same outcome.
          -->
          <div
            class="pointer-events-none absolute inset-x-0 bottom-0 z-10 flex justify-center pb-24"
            aria-hidden="true"
          >
            <p
              class="rounded-pill border border-accent bg-surface-raised px-3 py-1 text-label text-accent"
            >
              Drop to attach
            </p>
          </div>
        {/if}
      </section>
      {#if panelIsModal}
        <!--
          The scrim, and the honest half of `aria-modal`. Everything behind
          the overlay is `inert` while it is open, which at 700px includes
          a roster the overlay does not cover: without a veil that roster
          would look ordinary and silently refuse clicks, which is a worse
          bug than the one `inert` fixes. The scrim says "this is not
          available right now" in the one channel a mouse user reads.

          `bg-scrim`, not a token at an opacity modifier: a wash of
          `--color-surface-sunken` over the roster — which is already
          `--color-surface-sunken` — is a 1.0:1 no-op in light, the same
          way the header's own hover state was before the branch's last
          commit. `--color-scrim` is defined once in `app.css` and darkens
          in both themes.

          Not a `<button>`: it would be a second control named the same
          thing as `Close room info` and a tab stop *outside* the dialog it
          is scrimming. Escape and the panel's own ✕ are the labelled ways
          out; this is the unlabelled convenience, so it is `aria-hidden`
          and reachable only by pointer.
        -->
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="absolute inset-0 z-10 bg-scrim"
          aria-hidden="true"
          onclick={() => void closeRoomInfo()}
        ></div>
      {/if}
      {#if panelOpen && roomsStore.selectedId}
        <!--
          One call site, two geometries (spec §9). Below 1238px the wrapper
          is an absolutely positioned overlay pinned to the right of the
          pane row and running its full height; at or above it, the wrapper
          is `display: contents` — it disappears from layout entirely and
          `RoomInfoPanel`'s own `<aside>` stays a direct flex item of the
          row, exactly the third column it was before this task. That is
          why this is one wrapper and not two branches rendering the same
          component: nothing about the panel itself changes between the two
          layouts, only whether it is in flow.

          `modal` is the one thing that does change, and it is passed down
          rather than applied here: the dialog role belongs on the panel's
          own `<aside>`, where it replaces that element's implicit
          `complementary` role and reuses its existing `aria-label` as the
          dialog's name. Putting it on this wrapper instead would nest a
          "Room info" dialog around a "Room info" region.
        -->
        <div
          class={panelOverlay
            ? "absolute inset-y-0 right-0 z-20 flex max-w-full"
            : "contents"}
        >
          {#key roomsStore.selectedId}
            <RoomInfoPanel
              roomId={roomsStore.selectedId}
              modal={panelIsModal}
              onClose={() => void closeRoomInfo()}
            />
          {/key}
        </div>
      {/if}
    </div>
  </div>
{/if}

{#if accountOpen}
  <AccountPanel
    {version}
    prefs={appearanceStore.prefs}
    onChange={(patch) => appearanceStore.update(patch)}
    keepRunning={closeBehaviour.keepRunning}
    trayAvailable={closeBehaviour.available}
    onKeepRunning={(on) => closeBehaviour.set(on)}
    callsEnabled={callsStore.enabled}
    onCallsEnabled={(on) => void callsStore.set(on)}
    onOpenRecovery={() => {
      accountOpen = false;
      void openRecovery();
    }}
    onSignOut={signOut}
    account={accountStore.account}
    accountName={accountStore.name}
    blocked={blockedList}
    onUnblock={unblockFromAccount}
    onOpenLink={(u) => void openUrl(u)}
    onClose={() => (accountOpen = false)}
  />
{/if}

{#if spaceInvite !== null}
  <SpaceInvitePanel
    label={spaceInvite.identity.name}
    onAccept={() => roomsStore.acceptInvitation(spaceInvite.id)}
    onDecline={() => roomsStore.declineInvitation(spaceInvite.id)}
    onClose={() => (spaceInviteId = null)}
  />
{/if}

  {#if recoveryOpen}
    <RecoveryPanel
      state={recoveryState}
      initialKey={recoveryNewKey}
      onRecover={recoverWithKey}
      onReset={resetRecovery}
      onClose={() => {
        recoveryOpen = false;
        recoveryNewKey = null;
      }}
    />
  {/if}

{#if demoOpen}
  <FirstRunDemo onFinish={finishDemo} />
{/if}

{#if newRoomOpen}
  <NewRoomPanel
    onCreate={createRoom}
    onJoin={joinRoomByAlias}
    onOpened={openNewlyReachableRoom}
    onClose={() => (newRoomOpen = false)}
    loadPeople={(q) => knownPeople(q)}
    onOpenPerson={(p) => openConversation(p)}
  />
{/if}
