// The room list, kept in sync with the core's `sm://rooms/diff` channel via
// `gapSync`'s gap/resync ordering. Also owns which room is selected —
// selecting a room is what drives the timeline store's subscription, since
// in this UI the two are never meaningfully independent.
//
// Also owns starting/ending a session (`login`/`restoreSession`/`logout`).
// That's not primarily an organizational choice — it's the fix for a real
// hazard: the core restarts its room-list sequence counter from scratch
// every time `start_streams` runs (`SeqCounter::default()` inside
// `spawn_room_list`, `src-tauri/src/core/rooms.rs`), which happens on every
// `login` and every `restore_session`. If this store's `DiffTracker` isn't
// re-armed at exactly that moment, the next session's `seq: 1` envelope
// looks like an already-applied duplicate of the *previous* session's
// history (`DiffTracker.apply` only detects gaps forward, never backward)
// and is silently dropped — no resync is ever triggered, and once the new
// session's `seq` climbs back past the stale expected value, its ops get
// folded onto the old session's leftover items. Silent corruption, not
// staleness.
//
// So `login`/`restoreSession` are exposed here, backed by
// `ipc.ts::makeSessionCommands`, which structurally cannot hand back a
// working `login`/`restoreSession` function without also being given the
// re-arm callback — see that function's doc comment for why a bare export
// with a warning comment wasn't enough.
//
// The mirror-image hazard is arming the tracker for a stream that isn't
// going to restart, which is just as corrupting and was the actual bug
// shipped on this branch: see `restoreSession` below.

import {
  joinRoom as defaultJoinRoom,
  leaveRoom as defaultLeaveRoom,
  logout as defaultLogout,
  makeSessionCommands as defaultMakeSessionCommands,
  onRoomsDiff as defaultOnRoomsDiff,
  roomsResync as defaultRoomsResync,
  type Membership,
  type ReauthOutcome,
  type RoomAffordance,
  type RoomIdentity,
  type RoomRow,
} from "$lib/ipc";
import { startGapSync } from "./gapSync";
import { timelineStore } from "./timeline.svelte";
import { spacesStore } from "./spaces.svelte";
import { editTargetStore } from "./editTarget.svelte";
import { replyTargetStore } from "./replyTarget.svelte";

export interface RoomsStoreDeps {
  roomsResync: typeof defaultRoomsResync;
  onRoomsDiff: typeof defaultOnRoomsDiff;
  makeSessionCommands: typeof defaultMakeSessionCommands;
  logout: typeof defaultLogout;
  joinRoom: typeof defaultJoinRoom;
  leaveRoom: typeof defaultLeaveRoom;
  /**
   * Re-reads the joined spaces. Called after a join, because the invitation
   * that was just accepted may have been a space — and a space leaves the
   * roster the moment it is joined (see `core::rooms::roster_admits`), so
   * without this it would disappear from one surface without appearing in the
   * other until the next launch.
   */
  reloadSpaces: () => Promise<void>;
  /** Drops the room's edit and reply targets, so a rejoin starts clean. */
  clearRoomCompose?: (roomId: string) => void;
}

const defaultDeps: RoomsStoreDeps = {
  roomsResync: defaultRoomsResync,
  onRoomsDiff: defaultOnRoomsDiff,
  makeSessionCommands: defaultMakeSessionCommands,
  logout: defaultLogout,
  joinRoom: defaultJoinRoom,
  leaveRoom: defaultLeaveRoom,
  reloadSpaces: () => spacesStore.load(),
  clearRoomCompose: (roomId) => {
    editTargetStore.clear(roomId);
    replyTargetStore.clear(roomId);
  },
};

export function createRoomsStore(deps: RoomsStoreDeps = defaultDeps) {
  let rooms = $state<RoomRow[]>([]);
  let selectedId = $state<string | null>(null);
  /**
   * The selected room's name as of the moment it was chosen — the fallback
   * for when the roster stops listing it.
   *
   * The roster is not the set of rooms this account is in; it is a *view* of
   * that set, and since the spaces rail landed it is a view the reader can
   * narrow. Selecting a space filters the room list, and the spaces-rail
   * design (§7) requires the room pane to keep showing whatever is open even
   * when it drops out of the roster — filtering a navigation surface must
   * not close what someone is reading.
   *
   * Without this, it half-did. The timeline stayed (nothing re-subscribes),
   * but the room header derived its name by looking the selected id up in
   * `rooms` — so the moment the filter excluded that room the header fell
   * back to the raw `!id:server`, and the avatar's initial with it. Caught by
   * rendering it, not by reading the code.
   *
   * Deliberately captured at select time and not maintained afterwards: the
   * live roster wins whenever it still lists the room (see
   * `selectedRoomName`), so this is only ever read for a room the roster has
   * stopped describing — at which point a rename we would have missed is not
   * something any other source could tell us either.
   */
  let selectedName = $state<string | null>(null);
  // Whether a session is already established in the core. Not `$state`:
  // nothing renders it, and `restoreSession` must read it synchronously
  // before its first await.
  let sessionActive = false;

  const gapSync = startGapSync<RoomRow>({
    subscribe: (onEnvelope) => deps.onRoomsDiff(onEnvelope),
    // The room-list channel has a single subject (the core stamps every
    // envelope with `""`), so there is nothing to filter on and no
    // `accepts` predicate — unlike the timeline channel, whose subject is
    // the focused room. See `timeline.svelte.ts`.
    resync: async () => {
      const [seq, items] = await deps.roomsResync();
      return { subject: "", seq, items };
    },
    onUpdate: (next) => {
      rooms = next;
    },
  });

  // The only way to obtain `login`/`restoreSession` — supplying the arm
  // callback isn't optional, it's how you get the functions in the first
  // place.
  const commands = deps.makeSessionCommands(() => gapSync.resetForNewSubscription());

  /** Logs in, and records that a session is now established. */
  async function login(homeserver: string, username: string, password: string): Promise<void> {
    await commands.login(homeserver, username, password);
    sessionActive = true;
  }

  /** Signs in with OAuth 2.0, and records that a session is now established. */
  async function oauthLogin(homeserver: string): Promise<void> {
    await commands.oauthLogin(homeserver);
    sessionActive = true;
  }

  /**
   * Signs a refused OAuth session in again. The core restarts the room list
   * on a new sequence, so the tracker is armed for it as at a sign-in; when
   * nothing restarted (`deviceRemoved`), or the attempt failed, the roster
   * is seeded back from what the core still holds.
   */
  async function signInAgain(): Promise<ReauthOutcome> {
    let outcome: ReauthOutcome | null = null;
    try {
      outcome = await commands.oauthReauth();
      return outcome;
    } finally {
      if (outcome !== "keptDevice" && outcome !== "newDevice") {
        await gapSync.seed().catch((err: unknown) => {
          console.error("roomsStore: could not seed the roster after signing in again", err);
        });
      }
    }
  }

  /**
   * Restores a persisted session, or reports that there was none.
   *
   * Skips the round trip entirely when a session is already established,
   * because arming the tracker is not free: it is a hard reset that tells
   * the store to expect the *next* stream to start at seq 1. `/login`
   * navigates to `/` on success and `/`'s mount restores, so without this
   * guard every password login re-armed the tracker against a room-list
   * stream that was already mid-flight at some much higher seq — the very
   * next envelope read as a gap, the resync that followed pushed the
   * expected sequence back up, and the room list then froze for the rest of
   * the session. `Session::restore_and_start` guards the same thing core-side
   * (the webview is not the only possible caller); this guard is what stops
   * the tracker being re-armed for a stream that never restarts.
   */
  async function restoreSession(): Promise<boolean> {
    if (sessionActive) return true;
    const restored = await commands.restoreSession();
    sessionActive = restored;

    // Ask for the roster rather than waiting to be told about it.
    //
    // `restore_session` is a no-op in the core when a session is already
    // running (see its doc comment), so nothing re-emits — and the diff
    // channel only speaks when something *changes*. A store built after the
    // core's opening batch therefore starts empty and stays empty until the
    // next change happens along, which in a quiet account can be minutes.
    // That is every webview reload, and every HMR module swap in development:
    // a healthy core, a synced account, and "No rooms yet" on screen.
    //
    // Seeding is cheap (one snapshot, no round trip to the homeserver) and
    // idempotent — `seed` resets the tracker to whatever the core currently
    // holds, which after a genuine fresh login is the same list the opening
    // batch is about to deliver.
    // Best-effort, and deliberately so: a snapshot that fails must not fail
    // the restore behind it. The session is up either way, the diff channel
    // will still deliver the next change, and a roster that fills a moment
    // late beats a login that reports failure because a convenience call
    // rejected.
    if (restored) {
      await gapSync.seed().catch((err: unknown) => {
        console.error("roomsStore: failed to seed the roster after restore", err);
      });
    }

    return restored;
  }

  /**
   * Logs out and clears local room/selection state. Re-arms the tracker
   * too — logout stops the stream so nothing strictly requires it before
   * the next login (which re-arms unconditionally anyway), but leaving a
   * stale room list on screen after logging out would be its own bug.
   *
   * Local state clears in a `finally`, so a `logout` command that rejects
   * (the core wipes session, secrets and stores before it can fail on the
   * store directory) still leaves the UI logged out rather than showing a
   * room list backed by an account that is already gone. The error is
   * rethrown for the caller to report.
   */
  async function logout(): Promise<void> {
    try {
      await deps.logout();
    } finally {
      sessionActive = false;
      gapSync.resetForNewSubscription();
      selectedId = null;
      selectedName = null;
    }
  }

  /**
   * Selects a room and subscribes its timeline. Fire-and-forget: a failed
   * subscribe (e.g. the room vanished) is logged rather than thrown, since
   * there's no caller left holding a promise from a UI click handler to
   * catch it.
   */
  function select(id: string): void {
    selectedId = id;
    selectedName = rooms.find((row) => row.room.id === id)?.room.name ?? null;
    timelineStore.subscribeTo(id).catch((err: unknown) => {
      console.error("failed to subscribe to timeline for room", id, err);
    });
  }

  /**
   * Accepts the invitation to `id`.
   *
   * Nothing is updated here on success: joining changes the room's state on
   * the homeserver, the core's room-list stream emits the resulting diff, and
   * the roster folds it in like any other change. Writing an optimistic
   * `membership` here as well would put the composer on screen before the
   * join landed — and leave it there if it never did.
   *
   * Rejects rather than swallowing a failure, so the caller can keep the
   * invitation on screen and say what happened.
   */
  async function acceptInvitation(id: string): Promise<void> {
    await deps.joinRoom(id);
    // Only after the join resolved: a refresh on a refused join would be a
    // wasted round trip, and the failure is the caller's to show.
    await deps.reloadSpaces().catch((err: unknown) => {
      // A stale rail is a cosmetic problem and the join already happened;
      // failing the whole action here would say the opposite.
      console.error("failed to refresh spaces after accepting an invitation", err);
    });
  }

  /**
   * Declines the invitation to `id` (or leaves the room, which is the same
   * call).
   *
   * Refreshes the rail afterwards for the same reason accepting does, and it
   * matters more here: an invited *space* is a rail entry and never a roster
   * row. The roster is diffed, so a declined room leaves it unaided; the rail
   * is a one-shot fetch, so a declined space would go on being offered until
   * the next launch. Cosmetic if it fails, exactly as on the accept path —
   * the leave already happened.
   */
  async function declineInvitation(id: string): Promise<void> {
    await deps.leaveRoom(id);
    await deps.reloadSpaces().catch((err: unknown) => {
      console.error("failed to refresh spaces after declining an invitation", err);
    });
  }

  /**
   * Leaves the room `id` for good. When it is the open room the selection is
   * cleared, so the pane falls back to its empty state; a failure rethrows
   * with the selection untouched, so the caller can say so and offer a retry.
   * The roster drops the row on its own, through the diff. The rail is a
   * one-shot fetch, so — as after declining — a left *space* would go on being
   * listed until the next launch; refreshing it is cosmetic if it fails.
   */
  async function leave(id: string): Promise<void> {
    await deps.leaveRoom(id);
    (deps.clearRoomCompose ?? defaultDeps.clearRoomCompose!)(id);
    if (selectedId === id) {
      selectedId = null;
      selectedName = null;
    }
    await deps.reloadSpaces().catch((err: unknown) => {
      console.error("failed to refresh spaces after leaving a room", err);
    });
  }

  return {
    get rooms(): RoomRow[] {
      return rooms;
    },
    get selectedId(): string | null {
      return selectedId;
    },
    /**
     * The selected room's name, `null` when nothing is selected.
     *
     * The live roster entry whenever there is one, so a rename lands
     * immediately; the name remembered at select time when the roster no
     * longer lists the room — which today means a space filter excludes it.
     * See `selectedName` for why the room pane must not degrade to a raw
     * room id in that case.
     */
    get selectedRoomName(): string | null {
      if (selectedId === null) return null;
      return rooms.find((row) => row.room.id === selectedId)?.room.name ?? selectedName;
    },
    /**
     * The selected room's membership, `null` when nothing is selected or the
     * roster no longer lists it.
     *
     * Unlike `selectedRoomName` there is no remembered fallback: a room the
     * roster has stopped listing is one whose state nothing can vouch for,
     * and guessing `joined` would put a composer in front of it.
     */
    /**
     * What the open room's pane may offer — the core's decision, carried on
     * the row, so the pane and the roster cannot disagree about whether a
     * room is joinable.
     */
    /** The open room's parsed name, resolved by the core with the row. */
    get selectedIdentity(): RoomIdentity | null {
      if (selectedId === null) return null;
      return rooms.find((row) => row.room.id === selectedId)?.identity ?? null;
    },
    get selectedAffordance(): RoomAffordance | null {
      if (selectedId === null) return null;
      return rooms.find((row) => row.room.id === selectedId)?.affordance ?? null;
    },
    /**
     * Whether the selected room is encrypted: `false` only when it is known to be in the
     * clear, `null` when nothing is selected, the roster no longer lists it, or its state
     * has not arrived.
     */
    get selectedEncrypted(): boolean | null {
      if (selectedId === null) return null;
      return rooms.find((row) => row.room.id === selectedId)?.room.encrypted ?? null;
    },
    get selectedMembership(): Membership | null {
      if (selectedId === null) return null;
      return rooms.find((row) => row.room.id === selectedId)?.room.membership ?? null;
    },
    select,
    acceptInvitation,
    declineInvitation,
    leave,
    login,
    oauthLogin,
    signInAgain,
    restoreSession,
    logout,
    /** Stops the room-list subscription for good (e.g. app teardown). Unused today; kept reachable rather than discarded. */
    unlisten: gapSync.unlisten,
  };
}

export const roomsStore = createRoomsStore();
