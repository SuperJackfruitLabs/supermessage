// The single file that talks to Tauri. Every other module — stores,
// components — goes through the typed wrappers here instead of importing
// `@tauri-apps/api` directly, so the wire format (command names, argument
// casing, event channels) has exactly one place it can drift from the Rust
// core.
//
// Command names stay snake_case (that's what `#[tauri::command]` registers);
// their JS-side argument objects are camelCase, per Tauri's default arg
// conversion. Getting an argument name wrong here fails at runtime with
// "invalid args", not at compile time — the names below are copied
// verbatim from `src-tauri/src/core/commands.rs` and `src-tauri/src/lib.rs`.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import type { DiffEnvelope } from "./stores/diff";

/** Mirrors the `CoreStatus` struct returned by the `core_status` command. */
export interface CoreStatus {
  platform: string;
  cryptoProvider: string;
  sdkReady: boolean;
}

/**
 * Mirrors `RoomSummary` from `src-tauri/src/core/dto.rs`.
 *
 * The four `last*` fields below are the roster preview contract (spec
 * §6.1.1). They are resolved together in the core
 * (`core::timeline::MessagePreview`) and are only ever consistent as a
 * group: whenever `lastMessage` is `null`, `lastMessageIsOwn` and
 * `lastMessageNamesSender` are `false` and `lastEventType` is `null`. The
 * core returns facts, never a composed display string — building the line
 * (including the `You: ` prefix) is the webview's job, and
 * `core::room_preview` is the one place it happens.
 *
 * `avatarUrl` is the room's raw `mxc://` URI when the room has one set, but
 * it is **not** the full picture: it's `null` for a room whose "avatar" is
 * really its other member's profile picture (Element shows one; the room
 * itself has no `m.room.avatar`), because that requires reading the room's
 * member list — async, store-backed work the core's synchronous room-list
 * projection can't do (see `core::rooms::resolve_room_avatar_mxc`'s doc
 * comment). Even when it isn't `null`, it's still just an identifier, not
 * loadable image data — browsers can't fetch `mxc://`, and this homeserver's
 * media endpoints are authenticated, so no bare `http(s)://` URL exists
 * either. Never use this field to decide whether to fetch an avatar; call
 * {@link roomAvatar} unconditionally, for every room, and let it resolve
 * (and return `null` when there is genuinely nothing to show).
 */
/**
 * This account's relationship to a room, mirroring `Membership` in
 * `src-tauri/src/core/dto.rs`.
 *
 * The roster lists invited rooms alongside joined ones (the core filters with
 * `new_filter_non_left`), so this is the only thing distinguishing "a room" from
 * "an invitation to a room" — see `$lib/components/invitationView.ts` for what
 * the UI does with each state.
 */
export type Membership = "joined" | "invited" | "left" | "knocked" | "banned";

export interface RoomSummary {
  id: string;
  name: string;
  avatarUrl: string | null;
  unread: number;
  /**
   * The roster preview text for the room's latest event, or `null` when
   * there is nothing to preview.
   *
   * Already bounded (100 code points, with an ellipsis) and
   * whitespace-collapsed by the core, and carries **no sender prefix** —
   * the `You: ` prefix is the webview's to add, and only its own (see
   * {@link RoomSummary.lastMessageIsOwn} and
   * {@link RoomSummary.lastMessageNamesSender}).
   *
   * `null` whenever the room's latest event is not message-like:
   * membership changes, room renames and other state, reactions,
   * redactions and undecryptable events are all ineligible **by design**,
   * not by omission — the row keeps showing the last thing actually *said*
   * rather than filling the roster with the churn a restarting fleet
   * generates (spec §6.1.1). A msgtype the timeline itself refuses to
   * render is ineligible too, so the roster can never claim something was
   * said that the timeline will not show. Render this as "no preview" —
   * omit the line entirely, no placeholder string — never as a bug.
   *
   * One honest caveat, latent while this deployment's rooms are
   * unencrypted: the SDK's latest-event scan skips events it cannot
   * decrypt and keeps walking backwards, so in an encrypted room missing
   * keys this text can be *older* than `lastActivityMs`, with nothing on
   * the row saying so.
   */
  lastMessage: string | null;
  /**
   * Whether the event {@link RoomSummary.lastMessage} previews was sent by
   * this account. Drives the `You: ` prefix — but only in combination with
   * {@link RoomSummary.lastMessageNamesSender}; see that field.
   *
   * `false` whenever there is no preview at all.
   */
  lastMessageIsOwn: boolean;
  /**
   * Whether {@link RoomSummary.lastMessage} **already names its own
   * sender**, so a caller adding a `You: `-style prefix would name them
   * twice.
   *
   * `true` only for an emote, which the core renders as `"<Name> waves"`
   * to match how `Timeline.svelte` renders the same event. Without this
   * flag an own emote composes to `"You: <MyName> waves"` — the defect
   * this field exists to prevent, and the reason the prefix rule is
   * `isOwn && !namesSender` rather than plain `isOwn`.
   *
   * `false` for every other previewable message, including a custom
   * event's plain-text fallback body (schema-author prose, which does not
   * name its sender), and `false` whenever there is no preview at all.
   */
  lastMessageNamesSender: boolean;
  /**
   * The Matrix event type behind the preview, populated **only for a
   * custom (unrecognized-type) event**; `null` for an ordinary message and
   * whenever there is no preview.
   *
   * The hook the roster's pending-decision path keys off
   * (`core::room_preview` against
   * `core::custom_events`'s `core::room_preview`'s decision-bearing types). Unreachable in
   * production **twice over**, and the second reason survives the first
   * being fixed: no gate schema exists yet, *and* the SDK's latest-event
   * builder ends its message-like arm in an unqualified catch-all that
   * rejects ruma's `_Custom` variant, so a custom event never becomes a
   * room's latest event in the first place — the roster shows the last
   * ordinary message underneath it instead. That second one is inside the
   * SDK's own background task, with no builder hook equivalent to the
   * `event_filter` override `core::timeline` uses to patch the identical
   * gap for the timeline. Do not "fix" a preview path that never lights
   * up by loosening either end of this; see `core::rooms::room_preview`.
   */
  lastEventType: string | null;
  lastActivityMs: number | null;
  /**
   * Which harness this room's agent runs and on which machine, both ready to
   * render — read from the room topic by the core.
   *
   * `null` for a room that is not an agent's, which is a normal outcome: a
   * roster grouped by machine files those under nothing rather than guessing.
   */
  runtime: { harness: string; host: string } | null;
  /**
   * Whether this account has joined the room or has merely been invited to
   * it — see {@link Membership}.
   *
   * An invitation carries no readable history and cannot be posted to, so
   * both the roster row and the room pane branch on it (issue #1).
   */
  membership: Membership;
  /**
   * Whether the room is end-to-end encrypted, as its own state says: `true`,
   * `false` when it is known to be in the clear, `null` while the core has
   * not seen enough of the room's state to say. The header marks only
   * `false` (`notEncryptedLabel`). Mirrors `RoomSummary::encrypted`.
   */
  encrypted: boolean | null;
}

/**
 * One joined member of a room, mirroring `RoomMemberDto` from
 * `src-tauri/src/core/room_info.rs`. Part of {@link RoomInfo.members}.
 */
export interface RoomMember {
  userId: string;
  /** The member's own display name, when set. `null` means the reader
   * should fall back to `userId` — the same convention every other
   * sender-name field in this codebase already uses. */
  displayName: string | null;
  /** The member's avatar as a raw `mxc://` URI, resolved to a renderable
   * `data:` URI lazily through {@link memberAvatar} — never fetched bytes
   * on this object itself. */
  avatarUrl: string | null;
  /** The core's decision that this member is an agent (`RoomMemberDto.is_agent`). */
  isAgent: boolean;
  /** Whether the user has ignored this member (`RoomMemberDto.is_ignored`). */
  isIgnored: boolean;
}

/**
 * A room's descriptive metadata plus its joined member list, mirroring
 * `RoomInfoDto` from `src-tauri/src/core/room_info.rs`. Fetched on demand
 * through {@link roomInfo} when the room-info panel opens — never streamed,
 * unlike {@link RoomSummary}/{@link TimelineItem}.
 */
export interface RoomInfo {
  /**
   * The name parsed into the suite's `<glyph> <Name> — <Role>` convention,
   * by the same code a room's is — so a rail label, a panel header and a
   * roster row cannot disagree about what something is called.
   */
  identity: RoomIdentity;
  roomId: string;
  name: string | null;
  /**
   * The topic **as a person wrote it**, or `null`.
   *
   * `null` also when the topic was the bridge's runtime line rather than
   * prose — everything worth saying from that line is in {@link runtime}, in
   * structured form, and showing both would say it twice.
   */
  topic: string | null;
  /** The harness and machine this room's agent runs on, read from the topic. */
  runtime: { harness: string; host: string } | null;
  canonicalAlias: string | null;
  altAliases: string[];
  /** The room's active (joined + invited) member count — may exceed
   * `members.length`, which is joined-only; see `RoomInfoDto::active_member_count`'s
   * doc comment on the Rust side for why that's expected, not a mismatch. */
  activeMemberCount: number;
  members: RoomMember[];
  /** How loudly this room may interrupt. */
  notifications: NotificationMode;
  /** Whether this room carries the `m.favourite` tag. */
  pinned: boolean;
}

/**
 * Mirrors `NotificationMode` from `core::room_info`.
 *
 * `"default"` means no rule is set for this room, so the account default
 * applies — deliberately *not* resolved into a concrete level, see the Rust
 * enum's doc comment.
 */
export type NotificationMode = "default" | "allMessages" | "mentionsOnly" | "muted";

/** Mirrors `core::dto::DeliveryState`. */
export type DeliveryState = "notSentYet" | "sendingFailed" | "sent";

/**
 * Mirrors `TimelineItemDto` from `src-tauri/src/core/dto.rs`.
 *
 * `kind` is a semantic discriminant projected from the SDK's
 * `TimelineItemContent` (see `core::timeline::classify_content`), not a raw
 * Matrix event-type string. `msgtype` is only populated for `kind:
 * "message"`; `detail` carries kind-specific context (a membership change's
 * change kind, a state event's event type, a custom event's event type, …).
 * `core::item_view` is what turns this into a render
 * decision — see its doc comment and `docs/matrix-events.md` for the full
 * mapping.
 */
export interface TimelineItem {
  /**
   * **Identity, not an address.** The SDK's `TimelineItem::unique_id()`.
   *
   * Stable across the local-echo-to-confirmed transition, which is why it is
   * not the event id: keying a list on the event id made every message change
   * identity at the instant it was confirmed, so a row that should have
   * updated was deleted and re-inserted instead. Key rows on this; never send
   * it to the homeserver.
   */
  id: string;
  /**
   * **The address**, once there is one. `null` while the message is a local
   * echo the server has not echoed back.
   *
   * What reply, react, redact and media fetches take. Its absence is exactly
   * why a message that has not landed cannot be replied to — see
   * `canReplyOrReact`.
   */
  eventId: string | null;
  kind: string;
  msgtype: string | null;
  detail: string | null;
  sender: string | null;
  senderDisplayName: string | null;
  /**
   * The sender's avatar as an `mxc:` URI, when their profile carries one.
   * A URI rather than bytes — fetching it is a round trip the host schedules
   * (`memberAvatar`), not something a projection does per item.
   */
  senderAvatar: string | null;
  body: string | null;
  /**
   * The message's HTML formatted body, present only when the core reports
   * `format: "org.matrix.custom.html"` (`core::timeline::formatted_html_body`).
   * Already sanitised and hardened in the core, **before** it ever reaches
   * this process — that is what makes it safe for `Timeline.svelte` to
   * render with `{@html}`; see its doc comment. Never pipe unsanitised text
   * through the same path.
   *
   * Two core-side passes produce this, and they are not
   * redundant-with-each-other belt-and-braces: `matrix_sdk_ui`'s own
   * `HtmlSanitizerMode::Compat` allowlist pass is reliable for removing
   * *elements* / *attributes* outright (no `<script>`, no `on*` handler, no
   * `style` attribute survives it) but is **not** reliably enforcing the
   * `<a href>`/`<img src>` *scheme* rules it advertises — ruma-html 0.8.0
   * has a bug that can skip that specific check. `core::timeline::harden_formatted_body`'s
   * own pass — which removes `<img>`/`<mx-reply>` outright and narrows
   * `<a href>` to `http`/`https`/`mailto`/`matrix` — is what actually
   * enforces those two, and is the one that must never be removed on the
   * assumption the first pass already covers it. See that function's doc
   * comment for the exact mechanism and a worked example.
   */
  formattedBody: string | null;
  /**
   * Size/dimension metadata for an `m.image`/`m.file`/`m.audio`/`m.video`
   * message, mirroring `MediaMetaDto` from `src-tauri/src/core/dto.rs`.
   * `null` for every other message. Deliberately carries no bytes and no
   * mxc URI — see that struct's doc comment for why (a `Set` diff op
   * re-sends the whole item, so embedding image data here would inflate
   * every timeline update). Fetch the actual bytes lazily through
   * {@link mediaFetch}, keyed on the item's `id` (its event id), not
   * anything on this object.
   */
  media: MediaMeta | null;
  /**
   * The event's raw `content` object, present only for `kind:
   * "customMessage"` — mirrors `TimelineItemDto::custom_payload` from
   * `src-tauri/src/core/dto.rs`. `null` for a local echo of a custom event
   * (this app sends none today), for a payload that failed to bound (see
   * that struct's doc comment for the byte cap and why it's dropped whole
   * rather than truncated), or for every other `kind`.
   *
   * **Untrusted, arbitrary JSON from anyone who can send to the room.**
   * Typed `unknown`, not a shaped interface, deliberately: nothing may read
   * a field out of this without checking its type first (see
   * `core::custom_events`'s `core::custom_events::safe_string_field` for the pattern),
   * and nothing read out of it may ever reach `{@html}`, an `href`, an
   * `src`, or a `style` — nothing here narrows that responsibility away.
   */
  customPayload: unknown;
  timestampMs: number | null;
  isOwn: boolean;
  /**
   * Where one of this account's own messages is on its way to the
   * homeserver — mirrors `core::dto::DeliveryState`, serialised camelCase.
   * `null` for anything that is not a local send. A literal union rather
   * than `string`, so a misspelled state (a fixture's `"sending"`) is a
   * type error instead of a message silently drawn as delivered.
   */
  sendState: DeliveryState | null;
  /**
   * Present when this item is a reply (`m.in_reply_to`); `null` for an
   * ordinary message and for every non-message `kind`. Mirrors `ReplyToDto`
   * from `src-tauri/src/core/dto.rs` — see {@link ReplyTo} for how an
   * unloaded parent is represented.
   */
  replyTo: ReplyTo | null;
  /**
   * Whether the SDK has folded an `m.replace` edit into this item
   * (`Message::is_edited`). Always `false` for a non-message `kind`.
   */
  edited: boolean;
  /**
   * Reactions aggregated onto this item, one entry per distinct key. Empty
   * (never `null`) when the item has none. Mirrors `ReactionDto`.
   */
  reactions: Reaction[];
  /**
   * The raw user ids of every *other* member whose latest read receipt
   * currently points at this event, mirroring `TimelineItemDto::read_by`
   * from `src-tauri/src/core/dto.rs`. Empty (never `null`) for a non-message
   * `kind`, an item nobody has read up to yet, or — per that struct's doc
   * comment — the sender's own message before anyone *else* has read it: the
   * SDK credits sending a message with an implicit receipt on it, so a
   * message's `readBy` is never really "empty" from its own sender's point
   * of view, just from every other member's.
   *
   * Deliberately raw ids, never resolved display names — see that struct's
   * doc comment for why. The timeline turns them into faces under the
   * reader's own messages (`rowMeta.readersFor`, drawn by `ReaderFaces`,
   * at most three and then a count); a peer's message never shows readers.
   */
  readBy: string[];
  /**
   * Whether this account may rewrite this message — the SDK's
   * `is_editable()`, asked rather than inferred from `isOwn`.
   */
  editable: boolean;
  /**
   * For `kind: "membership"`: the person the change is about (the event's
   * `state_key`), as a display name or their user id. `null` for every other
   * kind. Distinct from `sender` — an invite or a ban is sent by someone else
   * (issue #67). The core already puts this name into the sender fields a
   * membership row is labelled from, so grouping needs nothing extra.
   */
  membershipSubject: string | null;
  /** The thread this message is a reply in: its root's event id. Absent outside any thread. */
  threadRoot?: string;
  /** How many replies the thread this message roots has. Absent when it roots none. */
  threadReplies?: number;
}

/** Mirrors `MediaMetaDto` from `src-tauri/src/core/dto.rs`. See {@link TimelineItem.media}. */
export interface MediaMeta {
  filename: string;
  mimetype: string | null;
  size: number | null;
  width: number | null;
  height: number | null;
  /** `m.audio` only — see {@link AudioMeta}. `null` for every other msgtype. */
  audio: AudioMeta | null;
}

/**
 * Mirrors `AudioMetaDto` (`core::dto`): what an `m.audio` says about itself
 * beyond being a file, already bounded and normalised by `core::audio`.
 * The timeline draws from {@link AudioView} instead; this is the raw half.
 */
export interface AudioMeta {
  isVoice: boolean;
  durationMs: number | null;
  /** Bars in `0..=1`, at most 120. */
  waveform: number[] | null;
}

/**
 * An `m.audio` message, ready to draw as a player — mirrors
 * `core::audio::AudioView`. Every string here is the core's (or the
 * sender's, for `filename`/`caption`): render as text only.
 */
export interface AudioView {
  /** MSC3245 voice note; anything else is an audio file with its name shown. */
  isVoice: boolean;
  durationMs: number | null;
  /** The length at rest, already formatted — "0:07". Show as-is. */
  lengthLabel: string | null;
  /** Bars in `0..=1`, oldest first, at most 120. `null`: draw an even placeholder. */
  waveform: number[] | null;
  /** "Voice message", or the file's name. */
  title: string;
  filename: string;
  size: number | null;
  mimetype: string | null;
  caption: string | null;
  /** "Voice message, 7 seconds". */
  accessibilityLabel: string;
}

/**
 * A reply's quoted parent, mirroring `ReplyToDto` from
 * `src-tauri/src/core/dto.rs`. The parent is fetched lazily by the SDK and
 * this build never resolves it further (no
 * `Timeline::fetch_details_for_event` call), so `available: false` is a real
 * and common outcome, not just an edge case — render it as a neutral
 * "Original message unavailable" quote, never an empty quote or a spinner
 * that will not resolve on its own.
 */
export interface ReplyTo {
  /** The parent event's id. Present even when the parent itself didn't load. */
  eventId: string;
  /** Whether the parent's details were actually loaded. */
  available: boolean;
  /** The parent's raw sender id. `null` when `available` is `false`. */
  sender: string | null;
  /** The parent's sender display name, when known. */
  senderDisplayName: string | null;
  /**
   * A short quote of the parent's body, **already truncated in the core**
   * (`core::timeline::REPLY_EXCERPT_MAX_CHARS`) — this string is safe to
   * render as-is, without a further display-only clamp standing in for real
   * truncation. `null` when `available` is `false`, or the parent isn't a
   * message (or has no body) to quote. Still sender-controlled text: guard
   * it against overflow the same as any other free-text field (see
   * `Timeline.svelte`).
   */
  excerpt: string | null;
  /**
   * A short label for *why* there's nothing to quote, when `available` is
   * `true` but `excerpt` is `null` — a redacted, sticker, poll, or
   * undecryptable parent has a sender but no body. Classified in the core
   * the same way a top-level item is (`core::timeline::reply_parent_label`,
   * built on `classify_content`), so it reads with the same vocabulary
   * `core::item_view`'s `core::item_view::view_for` placeholders already
   * use (e.g. `"Message deleted"`). `null` whenever `excerpt` is non-null,
   * and always `null` when `available` is `false` (that case already has
   * its own "Original message unavailable" wording — see `ReplyQuoteView`
   * in `core::item_view`).
   */
  label: string | null;
}

/**
 * One reaction key aggregated across senders on a message, mirroring
 * `ReactionDto`.
 */
export interface Reaction {
  /**
   * The reaction's key — an arbitrary sender-controlled string, not
   * necessarily a single emoji. Cap its rendered length and guard it against
   * overflow like any other free-text field from a sender.
   */
  key: string;
  /**
   * The same key, bounded for rendering by the core. Use this on screen and
   * {@link Reaction.key} on the wire — they usually look alike, but `key` is
   * compared byte-for-byte against what other clients sent.
   */
  displayKey: string;
  /** How many distinct senders have reacted with this key. */
  count: number;
  /** Whether the current user is among those senders. */
  byMe: boolean;
  /**
   * The raw user ids of everyone who reacted with this key — ids, not names,
   * so a host that wants a name asks `peopleLabel` for one.
   */
  senders: string[];
}

/**
 * One space the rail draws — joined, or merely invited — mirroring
 * `SpaceSummary` from
 * `src-tauri/src/core/spaces.rs`. Returned by {@link spacesList}; the rail
 * (`$lib/components/SpacesRail.svelte`) is its only consumer.
 *
 * A space **is a room** — same state, same timeline, marked only by
 * `m.room.type: "m.space"` — which is why `name` gets parsed by the same
 * `core::room_identity::parse_room_identity` the roster uses (a space can carry the `glyph — Name
 * — Role` structure too) and why its avatar is fetched with the ordinary
 * {@link roomAvatar}, keyed on this `id`.
 */
export interface SpaceSummary {
  /**
   * The name parsed into the suite's `<glyph> <Name> — <Role>` convention,
   * by the same code a room's is — so a rail label, a panel header and a
   * roster row cannot disagree about what something is called.
   */
  identity: RoomIdentity;
  /**
   * {@link name} as a person should read it — an id-shaped name becomes
   * "Runtime 9247e5", a host loses its `.local`. Show this, never `name`;
   * `name` stays the raw value for keying and sorting.
   */
  displayName: string;
  id: string;
  /**
   * The space's display name, **never empty**: the core falls back to the
   * room id, the same convention `RoomSummary.name` follows. Still
   * server-controlled text — bound and escape it like any other such
   * string, never `{@html}`.
   */
  name: string;
  /**
   * The space's own `m.room.avatar` as a raw `mxc://` URI, or `null`.
   * **Not loadable image data** and not a reason to skip the fetch — the
   * same rules as {@link RoomSummary.avatarUrl}: call {@link roomAvatar}
   * with this space's `id` unconditionally and let it resolve.
   *
   * Unlike a room's, this has no hero/two-person fallback behind it: those
   * rules infer a *conversation's* picture from the person on the other
   * side, and a space is not a conversation. A space with no avatar shows
   * its parsed initial in the rail (spaces-rail design §6).
   */
  avatarUrl: string | null;
  /**
   * How many **joined** rooms the reader will actually see when they select
   * this space: the size of the flattened subtree, which is the very list
   * that becomes the roster's filter. Not the `m.space.child` count —
   * children we have not joined, and nested spaces, are excluded, because a
   * space advertising twelve and then revealing four is worse than showing
   * no number at all.
   *
   * **`0` is a real, expected value**, not a "still loading" state: a space
   * whose joined children are all gone is still a space, and selecting it
   * yields an empty roster. Render it as the honest answer, never as an
   * error or a spinner.
   */
  childCount: number;
  /**
   * Whether this account has joined the space or has only been invited to
   * it — see {@link Membership}. Never `left`, `knocked` or `banned`: the
   * core enumerates joined and invited rooms and nothing else.
   *
   * An invitation is a **rail** entry, not a roster row: a space is not a
   * conversation, so it does not belong in a list of them even for the
   * seconds before it is accepted (`core::rooms::roster_admits` hides every
   * space). It carries `childCount: 0` — the subtree of a space you have not
   * joined is not visible, so any number would be invented — and selecting
   * it is not a thing that can work; offer Accept / Decline instead.
   */
  membership: Membership;
}

/**
 * Mirrors `CoreError::kind()` from `src-tauri/src/core/error.rs`.
 *
 * `"roomChanged"` is distinct from `"protocol"`/`"notReady"` on purpose: it
 * means a room-scoped command ({@link sendMessage}, {@link sendReply},
 * {@link toggleReaction}, {@link timelinePaginateBack},
 * {@link attachmentStage}, {@link attachmentSend}) named a `roomId`
 * that wasn't the room actually focused when the core got around to running
 * it — the caller lost a race against a room switch — and **the command did
 * not act**. Every other kind here describes something that went wrong
 * while the core was doing what it was asked; this one describes the core
 * refusing to do something it was no longer being asked for. Callers should
 * surface it, not swallow it the way a generic failure might be: a send
 * that silently landed nowhere still needs the reader to know it needs
 * retrying, the same way a send that visibly failed does.
 *
 * The two attachment kinds are refusals in the same sense — nothing was
 * sent, nothing was read — and they must not be collapsed into each other,
 * because the reader's next move differs:
 *
 * - `"attachmentTooLarge"` comes from `core::attachments::check_upload_size`
 *   (attachments design §4), at staging time *and* again immediately before
 *   the bytes are read at send time. Its `message` already names both real
 *   sizes in binary units — *"that file is 200.0 MiB, but this homeserver
 *   accepts at most 50.0 MiB"* — because "upload failed" is not something a
 *   reader can act on. Show the core's own message; do not replace it with a
 *   generic one, and do not restate the numbers in decimal units (a
 *   homeserver limit is a power of two, so "52.4 MB" against a "50 MB"
 *   limit reads as a contradiction).
 * - `"unknownAttachment"` means the staging token names nothing: already
 *   sent (tokens are single use), discarded, swept by the core's staging
 *   timeout, or dropped by a room switch or a logout. The file is *gone* and
 *   the reader has to attach it again. This is the kind that is easiest to
 *   confuse with `"roomChanged"` and must not be: `"roomChanged"` means the
 *   file is **still staged, for a different room** and is recoverable by
 *   switching back, while this one means there is nothing left to recover.
 *   See `$lib/components/stagedAttachment.ts`'s `attachmentFailure`, which
 *   is the one place that mapping is written down.
 *
 * `"unknownSpace"` is a refusal in that same sense — nothing was filtered,
 * the roster is exactly as it was — and it is the one kind here with a
 * mandated *recovery*, not just a message: {@link spaceSelect} named a space
 * this account has not joined (it was left, or it never existed), so the
 * rail is highlighting an entry that is gone. The caller must re-fetch
 * {@link spacesList} and move its selection back to "All rooms". The core
 * deliberately refuses rather than quietly widening the roster, which would
 * show every room in the account underneath a highlight still claiming to
 * be scoped to one space. See `$lib/stores/spaces.svelte.ts`, which is the
 * one place that recovery is implemented.
 */
export type CoreErrorKind =
  | "auth"
  | "network"
  | "store"
  | "protocol"
  | "notReady"
  | "roomChanged"
  | "attachmentTooLarge"
  | "unknownAttachment"
  | "unknownSpace"
  | "reasonTooLong"
  | "refused";

/**
 * Mirrors the serialized shape of `CoreError`. Every command in this file
 * rejects with a value of this shape at runtime; TypeScript can't express
 * that in `invoke`'s rejection type, so callers that need to branch on
 * `kind` should catch and cast (`err as CoreError`).
 */
export interface CoreError {
  kind: CoreErrorKind;
  message: string;
}

/**
 * Mirrors the `state` values `core::sync::connection_state_name` can emit.
 * Nothing currently emits `"syncing"` — the UI is expected to treat every
 * non-`"live"` state the same — but it stays in the type because the core
 * doc comments reserve it for future use.
 *
 * `"signed_out"` is `ConnectionPayload::signed_out`: the homeserver ended an
 * OAuth session and refreshing could not bring it back. Nothing is signed
 * out: the app asks the person to sign in again (`oauthReauth`), and the
 * message says whether that keeps this device (`keeps_device`) or makes a
 * new one (`new_device`). See `reauth.ts`.
 */
export type ConnectionState = "offline" | "syncing" | "live" | "error" | "signed_out";

/** Mirrors the `ConnectionPayload` struct emitted on `sm://connection`. */
export interface ConnectionPayload {
  state: ConnectionState;
  message: string | null;
}

/**
 * One member currently typing in a room, mirroring `TypingUserDto` from
 * `src-tauri/src/core/dto.rs`. The current user is never present — the core
 * filters it out before this ever crosses IPC.
 */
export interface TypingUser {
  userId: string;
  /**
   * `null` when the room's local member store has nothing cached for this
   * id yet — fall back to `userId`, the same convention every other
   * sender-name field in this codebase uses. Server-controlled, arbitrary
   * text otherwise: cap its rendered length and guard it against overflow
   * like any other free-text field from a sender (see
   * `$lib/components/typingView.ts`).
   */
  displayName: string | null;
  /**
   * What to call this person on screen — the same naming rules the timeline
   * uses for a sender, so one agent is not `super-chotu (hermes @ guild)` on
   * the typing line and `Super Chotu` three centimetres above it.
   */
  label: string;
}

/**
 * Mirrors the payload emitted on {@link TYPING_EVENT}: the room this typing
 * state belongs to, plus who's typing there right now. Always a full
 * replace of "who's typing", never an incremental diff — see
 * `core::timeline::TYPING_EVENT`'s doc comment for why that's enough.
 */
export interface TypingPayload {
  roomId: string;
  users: TypingUser[];
}

/**
 * A file the core has staged for sending, mirroring `StagedAttachment` from
 * `src-tauri/src/core/attachments.rs`. Returned by {@link attachmentStage}
 * and carried, byte for byte the same shape, on {@link onStagedAttachment} —
 * so a picked file and a dropped file are the same thing to the composer.
 *
 * **There is no path here, and there is never going to be one** (attachments
 * design §3). The webview is told what it needs to render the review strip
 * and nothing that identifies a location on disk; {@link token} is what
 * comes back on send. A Rust-side test asserts this payload is exactly these
 * six fields, so a `path`/`dir`/`source` added to the struct later fails
 * there rather than quietly shipping a filesystem location into the webview.
 *
 * The token's rules, all enforced in the core and all worth knowing here
 * because each one is a way a send can legitimately fail:
 *
 * - **Single use.** Consumed by {@link attachmentSend} *before* a byte is
 *   read, so a replay cannot re-send the file — and so a failed send leaves
 *   the token spent. A second press of Send on the same strip gets
 *   `"unknownAttachment"`, which is why the composer drops the strip on a
 *   failure instead of offering a retry it cannot honour.
 * - **Bound to the room it was staged for.** Sending it into another room is
 *   refused with `"roomChanged"`, without sending and without consuming.
 * - **Bounded lifetime.** The core sweeps a staged file after ten minutes,
 *   on logout, and on a room switch. Nothing tells the webview when that
 *   happens; the token simply stops resolving.
 * - **One per room.** Staging a second file for the same room *replaces* the
 *   first and drops its token (see `StagedAttachments::insert_at`). The
 *   composer must overwrite what it is showing rather than accumulate a
 *   list — there is no multi-attachment state to hold, on either side.
 */
export interface StagedAttachment {
  /** Opaque, unguessable, single use, room-bound. Carries no path information. */
  token: string;
  /**
   * The file's own name on disk. Local rather than sender-controlled at this
   * point — but it is echoed back from the homeserver once sent, at which
   * point it is (spec §9), and a filename can legally contain newlines,
   * control characters and bidi overrides. Bound and neutralize it before
   * rendering (`$lib/components/stagedAttachment.ts`'s `sanitizeFilename`),
   * never `{@html}` it.
   */
  filename: string;
  /** The file's size in bytes, as `stat` reported it before anything was read. */
  sizeBytes: number;
  /**
   * Detected from the file's *content*, not from its extension (design §5:
   * "an extension is a claim, not a fact"), falling back to
   * `"application/octet-stream"` when nothing recognised it — which is the
   * honest encoding of "we could not tell" and maps to `m.file`.
   */
  mime: string;
  /**
   * Image pixel width, read from the file header. **The key is absent, not
   * `null`**, for anything that is not an image and for an image whose
   * header could not be parsed — hence `width?: number` rather than the
   * `number | null` every other optional field in this file uses. This is
   * the one place the attachment DTO departs from the house convention, and
   * it is deliberate on the Rust side
   * (`#[serde(skip_serializing_if = "Option::is_none")]`).
   */
  width?: number;
  /** Image pixel height. Absent, not `null`, exactly like {@link StagedAttachment.width}. */
  height?: number;
}

/**
 * What {@link attachmentSend} came to once the token was taken. A refusal
 * before that point rejects instead and leaves the token live.
 *
 * `restaged` is the same file behind a fresh token (a voice mark
 * re-applied), or `null` when it could not be staged again.
 */
export type AttachmentSendOutcome =
  | { outcome: "sent" }
  | { outcome: "failed"; error: CoreError; restaged: StagedAttachment | null };

/**
 * One inline-level element of a message body, as `core::rich` parsed it.
 *
 * Mirrors `RichInline` tag-for-tag. The webview never parses markdown or HTML
 * itself: the rule that raw HTML is dropped rather than escaped is made once,
 * in Rust, so iOS and Android cannot disagree with this app about it.
 */
export type RichInline =
  | { inline: "text"; text: string }
  | { inline: "emphasis"; inlines: RichInline[] }
  | { inline: "strong"; inlines: RichInline[] }
  | { inline: "code"; text: string }
  | { inline: "link"; href: string; inlines: RichInline[] }
  | { inline: "break" };

/** One cell of a rendered table. */
export interface RichTableCell {
  inlines: RichInline[];
}

/** Mirrors `RichBlock` tag-for-tag. Nesting is capped at 16 by the core. */
export type RichBlock =
  | { block: "paragraph"; inlines: RichInline[] }
  | { block: "heading"; level: number; inlines: RichInline[] }
  | { block: "codeBlock"; language: string | null; text: string }
  | { block: "blockQuote"; blocks: RichBlock[] }
  | {
      block: "list";
      ordered: boolean;
      start: number;
      items: { blocks: RichBlock[] }[];
    }
  | { block: "thematicBreak" }
  | { block: "table"; header: RichTableCell[]; rows: { cells: RichTableCell[] }[] };

/** One labelled row on a custom-event card. Both halves are display text. */
export interface CustomEventField {
  label: string;
  value: string;
  /**
   * A quieter line under the row, decided by the core: a turn's tool kind and
   * the paths it touched ("edit · src/a.rs +2 more"). Absent for every other row.
   */
  detail?: string;
}

/**
 * One answer the reader can give. `id` is an identifier, never rendered — it
 * is sent verbatim, so it is deliberately not truncated by the core.
 */
export interface CustomEventDecisionOption {
  label: string;
  id: string;
}

/** A pending decision. The only thing in this app that may be amber. */
export interface CustomEventDecision {
  prompt: string;
  options: CustomEventDecisionOption[];
  /** The gate this resolves; null for ordinary AgentPod permissions. */
  subject: string | null;
  /**
   * The decision envelope's own shapes (`core::gate_v2`, `core::question_v2`,
   * `core::delivery_v2`, `core::permission_v2`, `core::attention_v2`), absent unless the decision
   * arrived as one. For a harness permission.v2 the desktop draws the preview and answers with the
   * request's own options (permission.answer.v2). For the rest it draws only `options` — what a
   * decision.v1 or a plain reply can answer, never an approval of a subject — and reads these just
   * to say when more is answerable elsewhere.
   */
  gateV2?: EnvelopeDecision;
  questionV2?: {
    options: EnvelopeOption[];
    freeText: { maxLength: number } | null;
    /** Present when the question approves an exact operation (a strict decision). */
    subject?: unknown;
    approvalsWithheld?: string | null;
    /**
     * Present on an approval request on no board card: a SuperToolkit write held for approval
     * (`stk-capability/v1`) or an agent's access request (`access-request/v1`).
     */
    approvalRequestId?: string | null;
  };
  deliveryV2?: EnvelopeDecision;
  /**
   * A harness permission.v2 (`core::permission_v2::PermissionV2Decision`): what the agent would do,
   * drawn verbatim, and its options by meaning. Handed back whole to `sendPermissionAnswerV2`.
   */
  permissionV2?: PermissionV2Decision;
  /**
   * A card waiting on a person (attention.v2). Every resume needs a typed
   * instruction, so the desktop answers none of it.
   */
  attentionV2?: { boardId: string; cardId: string; waitId: string; options: EnvelopeOption[] };
  /**
   * A card of overdue machine checks (`core::gate_checks::ChecksWaitingDecision`). Every override
   * needs a comment, so the desktop draws the checks and sends none.
   */
  checksWaiting?: { boardId: string; cardId: string; stageKey: string; checks: GateCheck[]; overrideNote: string };
  /**
   * When the decision is reminded and escalated (`core::decision_timeout`), ISO times as the board
   * sent them; absent when its stage has no timeout. Not drawn on the desktop yet.
   */
  deadline?: { remindAt: string | null; escalateAt: string | null };
}

/** One machine check (`core::gate_checks::GateCheck`), as far as the desktop reads it. */
export interface GateCheck {
  name: string;
  status: "pending" | "passed" | "failed" | "overridden";
  /** The core's plain line: "build (CI) — passed". */
  line: string;
  /** Whether the card offers Override on it: only a card of overdue checks, on a check pending or failed. */
  overridable: boolean;
  /** Its result, an `https://` address the core's `safe_url` passed; null without one. */
  url?: string | null;
  /** What the board said about a failed check — "lint: failure". Absent when it said nothing. */
  detail?: string;
}

/**
 * One block of what a person must see before approving (`core::gate_v2::GatePreviewBlock`). Every
 * string is drawn verbatim: no markdown, no links found in it. A link's `url` passed the core's
 * check (`https://`, printable ASCII).
 */
export type GatePreviewBlock =
  | { type: "text"; label: string | null; text: string }
  | { type: "field"; label: string; value: string }
  | { type: "link"; label: string; url: string };

/** `core::gate_v2::SubjectV2`: the exact thing approved, and the binding the answer copies back. */
export interface SubjectV2 {
  binding: { id: string; digest: string };
  schema: string;
  preview: GatePreviewBlock[];
  /** When the producer stops accepting an answer, as it said it; display only. */
  expiresAt: string | null;
}

/** `core::permission_v2::PermissionV2Decision`. */
export interface PermissionV2Decision {
  requestId: string;
  title: string;
  toolKind: string | null;
  /** In the harness's order. Allowing options are already gone when the preview could not be drawn. */
  options: EnvelopeOption[];
  subject: SubjectV2;
  approvalsWithheld: string | null;
}

/**
 * An answer a card offers: a plain option, or a decision envelope's, which also says what it means,
 * how far it reaches and who may take it.
 */
export type DecisionChoice = CustomEventDecisionOption &
  Partial<Pick<EnvelopeOption, "meaning" | "needsComment" | "scope" | "requires">>;

/** A decision-envelope option, as far as the desktop reads it. */
export interface EnvelopeOption {
  id: string;
  label: string;
  /** What the option does (`core::gate_v2::GateOptionMeaning`). */
  meaning?: "approve" | "reject" | "revise" | "choose" | "defer";
  needsComment?: boolean;
  /** How far it reaches, when it says. Display only: the producer judges it. */
  scope?: "once" | "run" | "always";
  /** Who may take it, when it says. Display only. */
  requires?: "workspaceAdmin";
  /** Present when the option asks for text or a link before it is sent. */
  input?: { kind: "text" | "url"; label: string; required: boolean; maxLength: number };
}

/** `core::gate_v2::GateV2Decision`, as far as the desktop reads it. */
export interface EnvelopeDecision {
  gateId: string;
  options: EnvelopeOption[];
  approvalsWithheld: string | null;
  /**
   * A choice of versions (`core::gate_v2::GateVariantV2`), absent on any other gate. The desktop
   * draws none of them and only says where to choose.
   */
  variants?: unknown[];
  /**
   * A gate that needs more than one approval (`core::gate_quorum::GateQuorum`), absent on one that
   * passes on one. The desktop draws only its progress line.
   */
  quorum?: { required: number; progress: string; approvedByYou: boolean } | null;
  /** What would hold an approval before it acts (`core::gate_release::GateRelease`); absent when nothing would. */
  release?: { holdForMinutes: number | null; notBefore: string | null } | null;
  /** The machine checks that ran before the gate opened (`core::gate_checks`); absent when its stage has none. */
  checks?: GateCheck[];
}

/**
 * A gate the room says the board has accepted — the hub's
 * `dev.superpipeline.gate.outcome.v1`, matched to its card by
 * `core::gate_outcome`. Display text, already bounded.
 */
export interface CustomEventOutcome {
  /** superpipeline's `GateDecision` id. An identifier, never rendered on its own. */
  decision: string;
  /** Who answered, as the hub named them; null when it did not say. */
  decidedBy: string | null;
  /** The receipt line, ready to render: "Approved by rakesh". */
  summary: string;
  /** The question the gate asked, kept so the receipt says what was decided. */
  prompt: string | null;
  /**
   * An approval held until its release time (`core::gate_release::GateHold`), absent once it went
   * ahead, was pulled back, or never waited. The desktop says until when; pulling back is on the
   * phone or the board.
   */
  held?: { gateId: string; heldUntil: string };
  /**
   * The check whose failure sent a card of overdue checks back (`core::gate_checks`), with what
   * the board said about it and its result's link. Absent on every other receipt.
   */
  failedCheck?: GateCheck;
}

/**
 * The custom-event fallback chain's outcome, decided by
 * `core::custom_events::resolve_custom_event`. This app renders its three
 * states; it never makes the decision itself.
 */
export type CustomEventView =
  | {
      status: "rendered";
      fields: CustomEventField[];
      /**
       * How the agent reached this, when it said.
       *
       * **Where reasoning persists.** The live channel carries it on
       * to-device messages, which are not room history and are gone the
       * moment the turn ends; a turn card is a real room event, so reasoning
       * that arrives here is still there tomorrow, on every client, in its
       * place in the conversation.
       */
      reasoning: string | null;
      newerVersion: boolean;
      decision: CustomEventDecision | null;
      /**
       * Set when the room says the board accepted an answer. `decision` is
       * then null: a resolved gate has nothing left to answer. Not the same
       * fact as a decision this reader sent — only the hub knows this one.
       */
      outcome: CustomEventOutcome | null;
    }
  | { status: "fallbackBody"; text: string }
  | { status: "placeholder"; text: string };

/** The quoted parent of a reply, resolved by the core. */
export type ReplyQuoteView =
  | { state: "unavailable" }
  | {
      state: "available";
      sender: string;
      excerpt: string | null;
      label: string | null;
    };

/**
 * What a system line is *about*, independent of its wording — the Rust
 * `SystemKind`, tagged on `about`.
 *
 * The English in `text` is a convenience, not the contract. Nothing on the
 * web reads this yet; it is mirrored so the type does not quietly describe a
 * narrower shape than the core actually sends.
 */
export type SystemKind =
  | { about: "roomCreated"; who: string }
  | { about: "encryptionEnabled" }
  | { about: "roomReplaced" }
  | { about: "membershipChanged"; who: string; detail: string | null }
  | { about: "timelineStart" }
  // A one-line `m.notice`: a bridge or bot speaking about the room.
  | { about: "notice"; who: string };

/** What a placeholder stands in for. See {@link SystemKind}. */
export type PlaceholderKind =
  | { about: "sticker" }
  | { about: "poll" }
  | { about: "liveLocation" }
  | { about: "call" }
  | { about: "callNotification" }
  | { about: "redacted" }
  | { about: "unableToDecrypt" }
  | { about: "unsupportedMessage"; msgtype: string }
  | { about: "unsupportedEvent"; eventType: string };


/**
 * Why an agent's turn failed — `core::turn_error::TurnErrorKind`. A kind the
 * core does not know arrives as `"unknown"`.
 */
export type TurnErrorKind =
  | "quota"
  | "rateLimit"
  | "auth"
  | "badRequest"
  | "contextExhausted"
  | "timeout"
  | "providerUnavailable"
  | "refusal"
  | "maxTokens"
  | "cancelled"
  | "nodeOffline"
  | "harnessExited"
  | "harnessDisconnected"
  | "unknown";

/**
 * One model a failed turn tried, with identical attempts directly after it
 * folded in — `core::turn_error::TurnErrorAttempt`.
 */
export interface TurnErrorAttempt {
  provider: string;
  model: string;
  /** `provider / model`, composed by the core. */
  source: string;
  kind: TurnErrorKind;
  /** The kind's wording — "Request rejected". Render this, never `kind`. */
  label: string;
  message: string;
  /** How many identical attempts in a row this line stands for. Never 0. */
  count: number;
}

/**
 * A failed turn, ready to draw — `core::turn_error::TurnErrorCard`.
 *
 * Parsed and bounded by the core from the `dev.agentpod.turn_error` key the
 * hub puts on its error message. Every string here came from whoever sent the
 * message: render as text only, never `{@html}`, an `href`, a `src` or a
 * style.
 */
export interface TurnErrorCard {
  kind: TurnErrorKind;
  /** "Usage limit reached". */
  label: string;
  /** "kimi-coding / k2p6", or null when the sender named neither. */
  source: string | null;
  /** "Usage limit reached · kimi-coding / k2p6" — the card's first line. */
  headline: string;
  /** The provider's own words. Never empty. */
  message: string;
  /** Which harness ran the turn — "openclaw". May be empty. */
  harness: string;
  provider: string | null;
  model: string | null;
  retryable: boolean | null;
  /**
   * What `retryable` says, worded by the core: "Trying again may help." or "Trying again won't
   * help.". Null when the sender did not say.
   */
  retryHint: string | null;
  /** The fallback chain, first the model asked for. May be empty. */
  attempts: TurnErrorAttempt[];
}

/**
 * What a voice note said — `core::voice_transcript::VoiceNoteTranscript`.
 *
 * Parsed strictly by the core from the `dev.agentpod.voice_transcript` key on
 * the hub's transcript notice. Every string here came from whoever sent the
 * notice: render as text only, never `{@html}`, an `href`, a `src` or a style.
 */
export interface VoiceNoteTranscript {
  /** What was said, trimmed. Never empty. */
  text: string;
  /** The detected language as the hub wrote it — "en", "hi". */
  language: string | null;
  /** The note's length in whole seconds. */
  seconds: number | null;
  /** `seconds` as `m:ss` — "0:42". */
  duration: string | null;
  /** "Transcript · hi · 0:42" — only the parts the hub gave. */
  caption: string;
  /** "Transcript of voice note: …". */
  accessibilityLabel: string;
}

/**
 * An agent's answer, spoken, drawn on the message it speaks — mirrors
 * `core::voice_reply::VoiceReplyPlayer`. `eventId` is the **voice message's**:
 * the player fetches by it. Reactions and replies on the bubble address the
 * row's own item, the text.
 */
export interface VoiceReplyPlayer {
  eventId: string;
  /** Titled and read as a reply: "Voice reply", "Voice reply, 4 seconds". */
  audio: AudioView;
}

/** What a voice message says it speaks — mirrors `core::voice_reply::VoiceReplyLink`. */
export interface VoiceReplyLink {
  textEventId: string;
  voice: string;
  seconds: number | null;
}

/** A transcript notice as its own row remembers it: `core::voice_transcript::TranscriptNotice`. */
export interface TranscriptNotice {
  noteEventId: string | null;
  transcript: VoiceNoteTranscript;
  onOwnNote: boolean;
}

/**
 * The render decision for one item, made by `core::item_view::view_for`.
 */
export type ItemView =
  /**
   * `voice`, when present, is an agent's answer read aloud: its player above
   * the text, as one message. The voice message's own row is `none` — the
   * core paired them (`core::voice_reply`). Absent on every other bubble.
   */
  | { render: "bubble"; muted: boolean; blocks: RichBlock[]; voice?: VoiceReplyPlayer }
  | { render: "emote" }
  // `kind` beside `text`, mirroring the Rust. The web renders `text` and
  // ignores `kind`; it is here because this type is hand-maintained against
  // `ItemView`, and a mirror that omits a field is a mirror that will be
  // trusted and be wrong. See docs/i18n.md §2.2 for what the field is for.
  | { render: "system"; kind: SystemKind; text: string }
  | { render: "unreadMarker" }
  /**
   * The line between one day and the next. Carries no text: the date is
   * formatted by the host from the item's own `timestampMs`, because that
   * reads a clock and a locale and both belong where the rendering is.
   */
  | { render: "dateDivider" }
  | { render: "placeholder"; kind: PlaceholderKind; text: string }
  | {
      render: "image";
      alt: string;
      width: number | null;
      height: number | null;
      /** What the sender wrote with it (MSC2530), or null for a bare image. */
      caption: string | null;
    }
  /** An `m.audio`, drawn as a player; see {@link AudioView}. */
  | {
      render: "audio";
      audio: AudioView;
      /**
       * What the note said, drawn directly under it in the same row: the core
       * folded the hub's transcript notice in, wherever it landed, and hid the
       * notice's own row (`core::voice_transcript::reconcile`). Absent until
       * the note is transcribed.
       */
      transcript?: VoiceNoteTranscript;
    }
  | {
      render: "mediaFile";
      label: "File" | "Audio" | "Video";
      filename: string;
      size: number | null;
      mimetype: string | null;
    }
  | { render: "customEvent"; view: CustomEventView; label: string; eventType: string }
  /** An agent's turn failed; see {@link TurnErrorCard}. */
  | { render: "turnError"; card: TurnErrorCard }
  /**
   * The hub's transcript of a voice note; see {@link VoiceNoteTranscript}.
   * `onOwnNote`: the note it replies to is the reader's own, so it is drawn
   * on the trailing side, under that note.
   */
  | { render: "voiceTranscript"; transcript: VoiceNoteTranscript; onOwnNote: boolean }
  | { render: "none" };

/**
 * Where a membership row sits (the core's grouping pass). The host draws the
 * stretch line when `stretchId` is set and not opened, otherwise the run line;
 * a text is present only on the first row of its run or stretch.
 */
export interface MembershipPlacement {
  runId: string;
  runText?: string;
  stretchId?: string;
  stretchText?: string;
}

/**
 * A timeline item together with every decision the core made about it.
 *
 * The set of fields beyond `item` is not decoration. Each was a synchronous
 * helper this app called from inside its markup, and markup cannot `await` —
 * so anything needed *while drawing* has to arrive with the item rather than
 * be fetchable. That is why the timeline channel carries rows and not DTOs.
 */
export interface TimelineRow {
  item: TimelineItem;
  view: ItemView;
  /** Display name, then the raw sender id, then a placeholder. Never empty. */
  senderName: string;
  /**
   * The same attribution **without** the bridge's `(harness on host)` suffix,
   * when there is one — otherwise identical to {@link senderName}.
   *
   * A room where one agent speaks repeats that suffix under every message and
   * it never changes there; a room where several do needs it. Carried rather
   * than derived so a host chooses between two given strings instead of taking
   * a composed one back apart.
   */
  senderShort: string;
  /**
   * The one glyph or letter a sender's face shows.
   *
   * **{@link senderName} and {@link senderShort} carry no glyph**, because it
   * belongs to the face rather than to the line beside it. A host that instead
   * took `senderName[0]` got the glyph *and* left it in the name — which is
   * how iOS drew `✳ ✳ Atlas — Platform` under every message until someone
   * rendered a preview to an image.
   *
   * Nothing in this app displays it yet: the web timeline reads
   * {@link senderName} only for grouping and for a reply quote's attribution,
   * and draws no sender face. It is here so the mirror matches the DTO, and so
   * the glyph is reachable when this platform does grow one.
   */
  senderInitial: string;
  /**
   * The verb phrase for a membership change, `null` otherwise. Carried apart
   * from the rendered system sentence because a grouped run composes one
   * sentence from many names and a single verb.
   */
  membershipVerb: string | null;
  replyQuote: ReplyQuoteView | null;
  /** False while the item is still a local echo with no real event id. */
  canReplyOrReact: boolean;
  /**
   * A short preview of this item's body, for the composer's "Replying to …"
   * row when someone replies to it. `null` when there is nothing to show.
   */
  replyPreview: string | null;
  /**
   * For a voice message that is an agent's spoken answer: the text it speaks.
   * Absent on every other row. **Nothing here reads it** — the core already
   * drew the pair (the text's bubble carries the player, this row is `none`);
   * it is carried so the core can re-settle the pairing after every batch.
   */
  voiceReply?: VoiceReplyLink;
  /** An agent sent this row (the core's rule). Absent when false. */
  isAgent?: boolean;
  /** Long enough to be offered as a long read. Absent when false. */
  isLongRead?: boolean;
  /** This bubble continues the sender run above it: drop its header. Absent when false. */
  continuesRun?: boolean;
  /** The next drawn row does not continue this one: draw the tail. Absent when false. */
  endsRun?: boolean;
  /** This reply's quote only repeats the drawn row above it. Absent when false. */
  hidesQuote?: boolean;
  /** Show the bridge's runtime suffix on this row (several peers speak). Absent when false. */
  showsRuntime?: boolean;
  /** For a drawn membership row: its run and stretch. Absent on every other row. */
  membership?: MembershipPlacement;
  /** The reader hid this event on this device: leave the row undrawn. Absent when false. */
  hidden?: boolean;
  /**
   * What to say under the message about its thread, worded by the core: "In a
   * thread", "3 replies in a thread". Absent outside any thread.
   */
  threadNote?: string;
  /**
   * For a voice note's transcript notice: the note it transcribes. Absent on
   * every other row, and read by nothing here either — the core draws the
   * transcript under its note (the `audio` view's `transcript`) and hides
   * this row, and keeps this to put it back standalone if the note goes.
   */
  voiceTranscript?: TranscriptNotice;
}

/** A room name split into the suite's `<glyph> <Name> — <Role>` convention. */
export interface RoomIdentity {
  /** The leading emoji or symbol, `null` when the name has none. */
  glyph: string | null;
  /** Never empty — a blank name becomes the literal "Unnamed room". */
  name: string;
  role: string | null;
  /**
   * The single character for an avatar's fallback slot. Derived from the
   * *parsed* name, never the raw one.
   */
  initial: string;
}

/** A composed roster preview line. */
export interface RoomPreview {
  /** Ready to render. Never empty. */
  text: string;
  /**
   * Whether this is the pending-decision line — the row's amber switch.
   * `true` only ever means the operator owes someone an answer.
   */
  pending: boolean;
}

/** What the room pane may offer for a membership. */
export type RoomAffordance = "compose" | "respondToInvitation" | "nothing";

/**
 * A room together with every decision the core made about it.
 *
 * The roster mirror of {@link TimelineRow}, and for the same reason: a row is
 * drawn from a name already split, a preview already composed and an
 * affordance already chosen, none of which markup can go and fetch.
 */
export interface RoomRow {
  room: RoomSummary;
  identity: RoomIdentity;
  /** `null` when the row shows no preview line at all. */
  preview: RoomPreview | null;
  affordance: RoomAffordance;
}

/** A member a message can address, for {@link collectMentions}. */
export interface Mentionable {
  userId: string;
  displayName: string | null;
  /** Marks the agent in the `@` menu. Sent as-is; the core ignores unknown fields. */
  isAgent?: boolean;
}

/** What a parsed matrix.to or `matrix:` link addresses. */
export type MatrixLinkTarget =
  | { kind: "room"; roomId: string; eventId: string | null }
  | { kind: "roomAlias"; alias: string; eventId: string | null }
  | { kind: "user"; userId: string }
  /**
   * Recognisably a matrix link, but too malformed — or an address form the
   * grammar does not define — to extract anything from. Distinct from `null`,
   * which means "not a matrix link in the first place".
   */
  | { kind: "unknown" };

const ROOMS_DIFF_EVENT = "sm://rooms/diff";
const TIMELINE_DIFF_EVENT = "sm://timeline/diff";
const CONNECTION_EVENT = "sm://connection";
const TYPING_EVENT = "sm://typing";
/**
 * A turn's text while it is still being written — see `core::live`. Carried on
 * to-device messages, so it is **not history**: nothing here has been stored in
 * a room, and the real message follows when the turn ends.
 */
const LIVE_EVENT = "sm://live";
const THOUGHT_EVENT = "sm://thought";
const TOOL_EVENT = "sm://tool";
/** A room's agent turn moved — see `core::turns`. */
const TURN_EVENT = "sm://turn";
/**
 * A file dropped on the window and staged by the **Rust** drag-drop handler
 * (`core::attachments::on_files_dropped`). See {@link onStagedAttachment} —
 * and read that function's comment before adding any other drop handling.
 */
const STAGED_ATTACHMENT_EVENT = "sm://attachment/staged";

/** Queries the core's basic identity — platform, crypto provider, SDK link. */
export async function coreStatus(): Promise<CoreStatus> {
  return invoke<CoreStatus>("core_status");
}

/**
 * Builds the `login`/`restoreSession` commands, each wired to call `onArm`
 * *before* invoking the underlying Tauri command.
 *
 * `login` and `restore_session` are deliberately **not** exported as bare
 * functions the way every other command in this file is. The core restarts
 * its room-list sequence counter from scratch every time either of them
 * starts streaming (`SeqCounter::default()` inside `spawn_room_list`, run
 * again on every `start_streams` call), so whatever calls them must first
 * re-arm the room-list `DiffTracker` — see `rooms.svelte.ts`'s module doc
 * comment for the full hazard this guards against.
 *
 * A doc-comment warning on a bare exported function isn't enough — nothing
 * stops a future caller from importing it directly and skipping the
 * re-arm, silently reintroducing the corruption. Requiring `onArm` as a
 * constructor argument instead means there is no way to obtain a working
 * `login`/`restoreSession` function without supplying it: the arm is part
 * of the function's own body, not a step the caller has to remember to
 * take first. `rooms.svelte.ts` is the sole caller, passing its
 * `gapSync.resetForNewSubscription` as `onArm`.
 */
export function makeSessionCommands(onArm: () => void) {
  return {
    async login(homeserver: string, username: string, password: string): Promise<void> {
      onArm();
      await invoke<void>("login", { homeserver, username, password });
    },
    async restoreSession(): Promise<boolean> {
      onArm();
      return invoke<boolean>("restore_session");
    },
    /**
     * Signs in with OAuth 2.0 in the system browser, and starts streaming as
     * `login` does. Resolves once the browser has come back and the session
     * is up; rejects with an `auth` error when the person declined or
     * cancelled.
     */
    async oauthLogin(homeserver: string): Promise<void> {
      onArm();
      await invoke<void>("oauth_login", { homeserver });
    },
    /**
     * Signs a refused OAuth session in again in the system browser, keeping
     * this device when the homeserver still has it. The core restarts the
     * streams on the new tokens unless the answer is `deviceRemoved`.
     */
    async oauthReauth(): Promise<ReauthOutcome> {
      onArm();
      return invoke<ReauthOutcome>("oauth_reauth");
    },
  };
}

/** How signing in again ended (`core::auth::oauth::ReauthOutcome`). */
export type ReauthOutcome = "keptDevice" | "newDevice" | "deviceRemoved";

/** How a homeserver lets people sign in (`core::auth::oauth::LoginOptions`). */
export interface LoginOptions {
  /** Always true. */
  password: boolean;
  /** The homeserver advertises OAuth 2.0 sign-in. */
  oauth: boolean;
}

/** Asks `homeserver` how it lets people sign in. Touches no store. */
export async function loginOptions(homeserver: string): Promise<LoginOptions> {
  return invoke<LoginOptions>("login_options", { homeserver });
}

/** Gives up an OAuth sign-in under way. A no-op when there is none. */
export async function oauthLoginAbort(): Promise<void> {
  await invoke<void>("oauth_login_abort");
}

/** Logs out, clearing the session, secrets and local stores. */
/**
 * How recovery stands for this account.
 *
 * `"unknown"` is not a failure — it is what the SDK reports before the first
 * sync has told it anything, so a screen opened fast enough will see it and
 * should say "checking" rather than "not set up". Offering to generate a
 * second recovery key to somebody who already has one is how the first one
 * gets orphaned.
 */
export async function recoveryState(): Promise<
  "enabled" | "disabled" | "incomplete" | "unknown"
> {
  return invoke<"enabled" | "disabled" | "incomplete" | "unknown">(
    "recovery_state",
  );
}

/**
 * Turn recovery on if the account has none, returning the new key, or `null`
 * when it was already on.
 *
 * What a fresh sign-in calls. A returned key is **shown once and never
 * stored, logged or sent anywhere**: there is deliberately no way to ask for
 * it again, since an app that can re-display a recovery key is an app that
 * kept one.
 */
export async function ensureRecovery(): Promise<string | null> {
  return invoke<string | null>("ensure_recovery");
}

/** Use a recovery key on this device, to read what other devices already hold. */
export async function recoverWithKey(recoveryKey: string): Promise<void> {
  await invoke<void>("recover_with_key", { recoveryKey });
}

/**
 * Throw the old identity away and start again, returning the new key.
 *
 * The way out for somebody with no recovery key and no device that holds the
 * secrets — without it their account is a screen asking for something they
 * cannot produce.
 *
 * **Destructive.** The old backup is deleted and the cross-signing identity
 * replaced; anything still trusting the old one reads as unverified. The
 * password is used for one call and, like the returned key, must never be
 * logged or persisted.
 */
export async function resetRecovery(password: string): Promise<string> {
  return invoke<string>("reset_recovery", { password });
}

export async function logout(): Promise<void> {
  await invoke<void>("logout");
}

/**
 * A full snapshot of the room list for resync after a detected gap: the
 * sequence number of the last diff folded in, and the resulting list. The
 * core returns this as a 2-element JSON array, not an object — destructure
 * positionally (`const [seq, rooms] = await roomsResync();`).
 */
export async function roomsResync(): Promise<[number, RoomRow[]]> {
  return invoke<[number, RoomRow[]]>("rooms_resync");
}

/**
 * The account's joined spaces, sorted by name — see {@link SpaceSummary}.
 *
 * A one-shot fetch, not a third diff-streamed channel (spaces-rail design
 * §5): spaces change far less than the room list, so this is `room_info`'s
 * shape rather than `rooms_resync`'s. Re-invoke on session start, and after
 * an {@link spaceSelect} `"unknownSpace"` refusal.
 *
 * Rejects with a `"notReady"`-kind {@link CoreError} before login.
 */
export async function spacesList(): Promise<SpaceSummary[]> {
  return invoke<SpaceSummary[]>("spaces_list");
}

/**
 * Scopes the roster to `spaceId`'s flattened subtree; `null` restores every
 * room, which is the rail's "All rooms" entry.
 *
 * **Resolves as soon as the selection is queued, not once the roster has
 * changed** — and the re-filtered roster is not this function's return
 * value. It arrives afterwards on the ordinary {@link onRoomsDiff} channel
 * as a `Reset`-bearing envelope carrying **the next sequence number**, like
 * every other batch the core emits.
 *
 * So a caller must **not** call {@link roomsResync} and must **not** re-arm
 * the room-list `DiffTracker` in response to selecting a space. Both are the
 * corruption hazard `$lib/stores/rooms.svelte.ts`'s module doc comment
 * describes at length: the tracker only detects gaps *forward*, so telling
 * it to expect a fresh sequence for a stream that is not restarting makes
 * the very next envelope read as an already-applied duplicate, silently
 * dropped, with later ops folding onto stale items. The continuity is
 * structural core-side (`drive_room_list` has one counter and one emit
 * path), and this is the webview's half of keeping it.
 *
 * Never touches the focused room or its timeline (design §7): **a space
 * switch must not re-subscribe the timeline**, and if the open room is
 * filtered out of the roster the room pane keeps showing it.
 *
 * Rejects with a `"notReady"`-kind {@link CoreError} before login, and an
 * `"unknownSpace"`-kind one for a space this account has not joined —
 * without filtering anything. See {@link CoreErrorKind} for the recovery
 * that kind obliges.
 */
export async function spaceSelect(spaceId: string | null): Promise<void> {
  await invoke<void>("space_select", { spaceId });
}

/** Subscribes to `roomId`'s timeline, replacing any previously focused room. */
export async function timelineSubscribe(roomId: string): Promise<void> {
  await invoke<void>("timeline_subscribe", { roomId });
}

/**
 * Paginates `roomId`'s timeline backwards by up to `count` events. Resolves
 * `true` when the start of the timeline was reached.
 *
 * `roomId` must be the room the caller actually means: the core checks it
 * against whichever room is focused when the command runs and rejects with
 * a `"roomChanged"`-kind {@link CoreError} on a mismatch (e.g. the reader
 * switched rooms while this call was in flight) rather than silently
 * paginating whatever room ended up focused instead. See
 * {@link CoreErrorKind}'s doc comment.
 */
export async function timelinePaginateBack(roomId: string, count: number): Promise<boolean> {
  return invoke<boolean>("timeline_paginate_back", { roomId, count });
}

/**
 * A full snapshot of the focused timeline for resync after a detected gap.
 * A positional array like {@link roomsResync}, but a 3-element one:
 * `[subject, seq, items]`, where `subject` is the room id the snapshot
 * belongs to.
 *
 * The room id is load-bearing, not informational. The core serves this out
 * of whichever timeline subscription is currently installed, which during a
 * room switch is still the *previous* room's — a caller that folds the
 * result in without checking `subject` will show the previous room's
 * messages under the new room's header, permanently. See
 * `core::timeline::TimelineSnapshot` for the full sequence.
 */
export async function timelineResync(): Promise<[string, number, TimelineRow[]]> {
  return invoke<[string, number, TimelineRow[]]>("timeline_resync");
}

/**
 * Sends a message to `roomId`, with `mentions` carried as `m.mentions`.
 *
 * A mention is not decoration: `m.mentions` is what a client keys a highlight
 * off, and how an agent running its own Matrix client decides a message in a
 * room full of agents was addressed to it.
 *
 * `roomId` must be the room the caller actually means, same as
 * {@link timelinePaginateBack}'s `roomId` — the core verifies it against
 * whichever room is focused when the command runs and rejects with a
 * `"roomChanged"`-kind {@link CoreError} on a mismatch, **without sending**,
 * rather than silently delivering into whatever room ended up focused
 * instead. This is the command where that guard matters most: unlike
 * {@link sendReply}/{@link toggleReaction}, nothing about sending a plain
 * message would otherwise fail just because it landed in the wrong room —
 * see {@link CoreErrorKind}'s doc comment.
 */
export async function sendMessage(
  roomId: string,
  body: string,
  mentions: string[] = [],
): Promise<void> {
  return invoke<void>("send_message", { roomId, body, mentions });
}

/** Send a structured gate answer through the shared core, using a Matrix event address. */
export async function sendGateDecision(
  roomId: string, gateId: string, optionId: string, comment: string | null,
  inReplyTo: string, prompt: string,
): Promise<void> {
  await invoke<void>("send_gate_decision", { roomId, gateId, optionId, comment, inReplyTo, prompt });
}

/**
 * Sends a plain-text reply to `inReplyTo` (a parent event id) in `roomId`.
 * Does not append anything to `timelineStore.items` itself — same as
 * {@link sendMessage}, the SDK adds the local echo to the timeline, which
 * arrives back through the diff stream {@link onTimelineDiff} subscribes to.
 *
 * `roomId` is checked the same way, and for the same reason, as
 * {@link sendMessage}'s.
 *
 * `inReplyTo` must be a real Matrix event id, not a local echo's transaction
 * id — see `TimelineItem.sendState`'s doc comment and
 * `core::item_view`'s `core::item_view::can_reply_or_react` for the rule the
 * webview uses to only ever offer this for an item that already has one.
 */
export async function sendReply(roomId: string, body: string, inReplyTo: string): Promise<void> {
  await invoke<void>("send_reply", { roomId, body, inReplyTo });
}

/**
 * Toggles `key` as a reaction on `eventId` in `roomId`. Resolves to whether
 * the reaction was added (`true`) or removed (`false`) — mirrors
 * `Timeline::toggle_reaction`'s own return value. Does not append anything
 * to `timelineStore.items` itself, same reasoning as {@link sendReply}: the
 * SDK's local echo arrives back through the diff stream.
 *
 * `roomId` is checked the same way, and for the same reason, as
 * {@link sendMessage}'s. `eventId` has the same real-event-id requirement
 * as {@link sendReply}'s `inReplyTo`.
 */
export async function toggleReaction(roomId: string, eventId: string, key: string): Promise<boolean> {
  return invoke<boolean>("toggle_reaction", { roomId, eventId, key });
}

/**
 * Rewrites a message this account sent. `roomId` and `eventId` follow the
 * same rules as {@link toggleReaction}'s; the edit arrives back through the
 * diff stream like any other timeline change.
 */
export async function editMessage(roomId: string, eventId: string, body: string): Promise<void> {
  await invoke<void>("edit_message", { roomId, eventId, body });
}

/**
 * Deletes a message this account sent — a Matrix redaction, permanent and
 * visible to the room. The row turns into the redacted placeholder through
 * the diff stream. Rejects when the homeserver refuses.
 */
export async function deleteMessage(roomId: string, eventId: string): Promise<void> {
  await invoke<void>("delete_message", { roomId, eventId });
}

/**
 * Sets (or clears) this device's typing notice in `roomId`.
 *
 * `roomId` must be the room the caller actually means, same as
 * {@link sendMessage}'s — the core verifies it against whichever room is
 * focused when the command runs and rejects with a `"roomChanged"`-kind
 * {@link CoreError} on a mismatch, without sending, rather than telling
 * whichever room ended up focused instead that the reader is typing there.
 *
 * Cheap to call often — `Room::typing_notice` already throttles the actual
 * network request (see `core::timeline::FocusedTimeline::set_typing`'s doc
 * comment) — but callers should still not invoke this on every keystroke;
 * see `$lib/components/typingTracker.ts`.
 */
export async function setTyping(roomId: string, typing: boolean): Promise<void> {
  await invoke<void>("set_typing", { roomId, typing });
}

/**
 * Marks `roomId` read by sending a public read receipt on the latest event
 * the focused timeline knows about. Resolves to whether a receipt was
 * actually sent (`false` when the room's read state already covered it).
 *
 * `roomId` is checked the same way, and for the same reason, as
 * {@link sendMessage}'s — see `core::timeline::FocusedTimeline::mark_read`'s
 * doc comment. **Does not decide whether the room is actually read**: the
 * caller (`Timeline.svelte`, via `$lib/components/readTracking.ts`'s
 * `shouldMarkRead`) must only call this once the reader is genuinely at the
 * live end of the timeline with the window focused.
 */
export async function markRoomRead(roomId: string): Promise<boolean> {
  return invoke<boolean>("mark_room_read", { roomId });
}

/**
 * Marks `roomId` read without it being the open room: a row in the room list
 * (the roster's "Mark read"). Sends a public read receipt on the room's latest
 * event; when `roomId` is the open room it is {@link markRoomRead}. Resolves
 * to whether a receipt was sent.
 */
export async function markRoomReadFromList(roomId: string): Promise<boolean> {
  return invoke<boolean>("mark_room_read_from_list", { roomId });
}

/**
 * Resolves and fetches `roomId`'s avatar as a `data:` URI, or `null` when
 * the room genuinely has nothing to show (or the core couldn't identify the
 * fetched bytes as a renderable image format). Takes a room id, not an mxc
 * URI: resolution needs the room's member list for a DM whose "avatar" is
 * really the other member's profile picture — something `RoomSummary`'s
 * `avatarUrl` alone can't express, so **call this for every room**, not
 * only those with a non-null `avatarUrl` (see that field's doc comment).
 * Callers fetch this lazily and cache the result themselves, keyed on
 * `roomId` (see `$lib/stores/avatarCache.svelte.ts` for why room id rather
 * than mxc URI, and the trade-off that implies).
 */
/**
 * Accepts an invitation to `roomId`.
 *
 * Nothing is returned and nothing needs to be: joining changes the room's
 * state, and the room-list stream emits the resulting diff like any other
 * change, so the roster and the room pane update themselves. A homeserver
 * refusal **rejects** rather than resolving quietly — the invitation must
 * stay on screen when the join did not happen.
 */
/**
 * Creates a room and resolves to its id.
 *
 * `isDirect` decides which half of a client's list it lands in: a room with
 * one other person is a DM, and filing thirty of those as group rooms buries
 * the few group rooms that matter. Invitees are sent at creation, because that
 * is the only place the DM flag can be set.
 */
export async function createRoom(
  name: string,
  invite: string[],
  isDirect: boolean,
): Promise<string> {
  return invoke<string>("create_room", { name, invite, isDirect });
}

/**
 * Joins a room by id or alias, resolving to its id.
 *
 * Distinct from {@link joinRoom}, which accepts an invitation to a room the
 * client already knows: this one reaches a room it has never seen.
 */
export async function joinRoomByAlias(aliasOrId: string): Promise<string> {
  return invoke<string>("join_room_by_alias", { aliasOrId });
}

/** Invites somebody to a room this account is in. */
export async function inviteUser(roomId: string, userId: string): Promise<void> {
  return invoke<void>("invite_user", { roomId, userId });
}

export async function joinRoom(roomId: string): Promise<void> {
  return invoke<void>("join_room", { roomId });
}

/**
 * Declines an invitation to `roomId`, or leaves a room already joined — one
 * call for both, because Matrix has one call for both (declining an
 * invitation *is* `POST /leave`). The wording is the webview's to choose.
 */
export async function leaveRoom(roomId: string): Promise<void> {
  return invoke<void>("leave_room", { roomId });
}

export async function roomAvatar(roomId: string): Promise<string | null> {
  return invoke<string | null>("room_avatar", { roomId });
}

/**
 * Fetches `eventId`'s media (an `m.image`/`m.file`/`m.audio`/`m.video`
 * message's content) as a thumbnail `data:` URI, or `null` when the event
 * isn't in the focused timeline, isn't a media message, or its bytes don't
 * sniff to a renderable image format.
 *
 * Takes the item's **event id**, not an mxc URI — `TimelineItem.media`
 * never carries one (see its doc comment), and an mxc string alone
 * couldn't address encrypted media anyway; the core re-resolves the real
 * `MediaSource` from the live timeline item every call. Callers fetch this
 * lazily and cache the result themselves, keyed on the event id (see
 * `$lib/stores/mediaCache.svelte.ts`), the same pattern {@link roomAvatar}
 * uses keyed on room id.
 */
export async function mediaFetch(eventId: string): Promise<string | null> {
  return invoke<string | null>("media_fetch", { eventId });
}

/**
 * Saves an event's media **in full**, wherever the reader chooses. Resolves to
 * the path written, or `null` when they cancelled the dialog (or the event
 * carries no media).
 *
 * The counterpart to {@link mediaFetch}, which only ever returns a 640px
 * thumbnail: an agent sending a log, a diff or a full-size screenshot was
 * previously something you could see the existence of and nothing more.
 *
 * Takes an event id and nothing else. The save dialog is opened on the Rust
 * side, so no path the webview could name decides where bytes land.
 */
export async function mediaDownload(eventId: string): Promise<string | null> {
  return invoke<string | null>("media_download", { eventId });
}

/** Bytes an `<audio>` element can open — mirrors `PlayableAudioDto` (`src-tauri/src/commands.rs`). */
export interface PlayableAudio {
  /** Sniffed from the bytes by the core — `audio/ogg`, `audio/x-caf`, `audio/mp4`… */
  mimetype: string;
  dataBase64: string;
  /** The length the file itself holds, when its container says so exactly. */
  durationMs: number | null;
}

/**
 * Fetches an `m.audio`'s bytes in a form this webview's `<audio>` can play,
 * or `null` when the event is not in the focused timeline or is not audio.
 *
 * `opusInCaf`: this engine plays Opus only from CAF (a WebKit without Ogg),
 * so an Ogg/Opus voice note is remuxed — not transcoded — by the core. See
 * `$lib/audioPlayback` for how that is probed.
 */
export async function mediaAudio(eventId: string, opusInCaf: boolean): Promise<PlayableAudio | null> {
  return invoke<PlayableAudio | null>("media_audio", { eventId, opusInCaf });
}

/** One search hit, mirroring `SearchResultDto` in `src-tauri/src/core/search.rs`. */
export interface SearchResult {
  eventId: string;
  roomId: string;
  sender: string;
  /** The message text, never HTML — see the Rust struct's doc comment. */
  body: string;
  timestampMs: number | null;
}

/**
 * Which roster arrangement the reader chose — mirrors `core::roster`.
 *
 * Three rather than one, because a fleet is read for different reasons: to
 * find a room you have in mind, to answer whatever is waiting, or to see how
 * a machine is doing.
 */
export type RosterView = "recent" | "waiting" | "machine";

/**
 * What an agent is doing, as far as the roster can honestly tell.
 *
 * Not a health check: the roster does not know whether a process is running
 * and must not imply that it does.
 */
export type AgentState = "needsYou" | "active" | "idle" | "quiet";

/** A palette role an agent tile is drawn in. Never amber, never red. */
export type AvatarRole =
  | "accent"
  | "accentSoft"
  | "accentContent"
  | "ok"
  | "contentMuted"
  | "surface"
  | "surfaceRaised";

/** The generated tile of an agent's room — see `core::agent_avatar`. */
export interface AgentAvatarStyle {
  ground: AvatarRole;
  ink: AvatarRole;
  /** Index into the six variants. */
  variant: number;
}

/** One roster row, with the state the roster may say about it. */
export interface RosterRow {
  row: RoomRow;
  state: AgentState;
  /**
   * Whether `state`'s activity word (`active`, `idle`, `quiet`) describes
   * anything — true for an agent's room, false for a room of people, where
   * "idle" says nothing a reader wants to know. `needsYou` is shown
   * regardless. Mirrors `core::roster::RosterRow::describes_agent`.
   */
  describesAgent: boolean;
  /**
   * The generated tile for an agent's room; present exactly when
   * `describesAgent`. Mirrors `core::roster::RosterRow::avatar`.
   */
  avatar?: AgentAvatarStyle;
}

/** One section of the roster. */
export interface RosterSection {
  id: string;
  /** `null` for an arrangement that does not label its one section. */
  title: string | null;
  /** A count the header may show — waiting rooms, agents on a host. */
  detail: string | null;
  rows: RosterRow[];
  /** Whether this section is the one that wants attention. */
  attention: boolean;
}

/**
 * Order and group the roster.
 *
 * In the core rather than here because every rule inside it is a product
 * decision about what a fleet looks like — how long silence takes to become
 * quiet, which room outranks which, what a section is called when it is the
 * only one. Two clients each holding their own copy is two clients that
 * disagree about what a roster is, which is what this replaced.
 */
export async function rosterSections(
  rows: RoomRow[],
  view: RosterView,
  showsInvitations: boolean,
  nowMs: number,
): Promise<RosterSection[]> {
  return invoke<RosterSection[]>("roster_sections", {
    rows,
    view,
    showsInvitations,
    nowMs,
  });
}

/** How many invitations a filter is withholding — hidden must never mean gone. */
export async function rosterHiddenInvitations(
  rows: RoomRow[],
  showsInvitations: boolean,
): Promise<number> {
  return invoke<number>("roster_hidden_invitations", { rows, showsInvitations });
}

/** Mirrors `core::roster::RosterFilter`; the values are the keys a host stores. */
export type RosterFilter = "all" | "unread" | "agents" | "needsYou";

/** Mirrors `core::roster::RosterFilterChip`. */
export interface RosterFilterChip {
  filter: RosterFilter;
  title: string;
  count: number;
}

/** Mirrors `core::roster::RosterEmptyState`. */
export interface RosterEmptyState {
  title: string;
  description: string;
}

/** Mirrors `core::roster::NeedsYouInbox`. */
export interface NeedsYouInbox {
  decisions: RosterRow[];
  invitations: RosterRow[];
  /** Decisions and invitations together. */
  count: number;
  /** What a tab badge shows: decisions only. */
  badgeCount: number;
}

/** Mirrors `core::roster::RoomStatus`. */
export type RoomStatus = "working" | "needsYou" | "active" | "idle" | "quiet";

/** Keep the rows a filter admits; it keeps or drops, never orders. */
export async function rosterFilterSections(
  sections: RosterSection[],
  filter: RosterFilter,
): Promise<RosterSection[]> {
  return invoke<RosterSection[]>("roster_filter_sections", { sections, filter });
}

/** The offered filter chips, each with the count it would leave. */
export async function rosterFilterChips(sections: RosterSection[]): Promise<RosterFilterChip[]> {
  return invoke<RosterFilterChip[]>("roster_filter_chips", { sections });
}

/** A stored chip key read back; one that is not offered reads as `"all"`. */
export async function rosterFilterFromKey(key: string): Promise<RosterFilter> {
  return invoke<RosterFilter>("roster_filter_from_key", { key });
}

/** The key a filter is stored under. */
export async function rosterFilterKey(filter: RosterFilter): Promise<string> {
  return invoke<string>("roster_filter_key", { filter });
}

/** What to say when a filter leaves nothing. */
export async function rosterFilterEmptyState(filter: RosterFilter): Promise<RosterEmptyState> {
  return invoke<RosterEmptyState>("roster_filter_empty_state", { filter });
}

/** Pending decisions plus invitations. */
export async function rosterNeedsYouInbox(rows: RoomRow[], nowMs: number): Promise<NeedsYouInbox> {
  return invoke<NeedsYouInbox>("roster_needs_you_inbox", { rows, nowMs });
}

/** Agent rooms, newest first, without invitations. */
export async function rosterAgentDirectory(rows: RoomRow[], nowMs: number): Promise<RosterRow[]> {
  return invoke<RosterRow[]>("roster_agent_directory", { rows, nowMs });
}

/** The roster row the core arranged for one room, or `null` if it is not there. */
export async function rosterRow(
  rows: RoomRow[],
  roomId: string,
  nowMs: number,
): Promise<RosterRow | null> {
  return invoke<RosterRow | null>("roster_row", { rows, roomId, nowMs });
}

/** The header status of a room, or `null` when it has none to say. */
export async function roomStatus(
  state: AgentState,
  describesAgent: boolean,
  turnInProgress: boolean,
): Promise<RoomStatus | null> {
  return invoke<RoomStatus | null>("room_status", { state, describesAgent, turnInProgress });
}

/** The word the header shows for a status. */
export async function roomStatusWord(status: RoomStatus): Promise<string> {
  return invoke<string>("room_status_word", { status });
}

/** What the mute toggle sets next. */
export async function nextNotificationMode(current: NotificationMode): Promise<NotificationMode> {
  return invoke<NotificationMode>("next_notification_mode", { current });
}

/** The generated tile for a room, the same on every device. */
export async function agentAvatarStyle(roomId: string): Promise<AgentAvatarStyle> {
  return invoke<AgentAvatarStyle>("agent_avatar_style", { roomId });
}

/** Every avatar tile, in `variant` order. */
export async function agentAvatarVariants(): Promise<AgentAvatarStyle[]> {
  return invoke<AgentAvatarStyle[]>("agent_avatar_variants");
}

/**
 * Searches for `term`, newest first — in `roomId` when one is given, and in
 * every room this account can see otherwise.
 *
 * Server-side (`POST /_matrix/client/v3/search`), which rests on these rooms
 * being unencrypted — an encrypted room simply will not appear in results.
 * See `core::search`'s module doc for why that trade was taken.
 *
 * An empty term resolves to an empty list without asking the homeserver, since
 * it would otherwise ask for the whole of history.
 */
export async function searchMessages(
  term: string,
  roomId?: string,
): Promise<SearchResult[]> {
  return invoke<SearchResult[]>("search_messages", { term, roomId: roomId ?? null });
}

/**
 * Fetches `roomId`'s room-info panel data — name, topic, canonical alias,
 * alt aliases, room id and joined member list — mirroring `RoomInfoDto`
 * from `src-tauri/src/core/room_info.rs`.
 *
 * `roomId` must be the room the caller actually means: the core verifies it
 * against whichever room is focused when the command runs and rejects with
 * a `"roomChanged"`-kind {@link CoreError} on a mismatch (e.g. the reader
 * switched rooms while this call was in flight) rather than silently
 * showing one room's identity under another room's header — see
 * {@link CoreErrorKind}'s doc comment.
 */
export async function roomInfo(roomId: string): Promise<RoomInfo> {
  return invoke<RoomInfo>("room_info", { roomId });
}

/**
 * Fetches a room member's avatar as a `data:` URI, given the raw `mxc://`
 * URI already carried on their {@link RoomInfo.members} entry. `null` for
 * the same reasons {@link roomAvatar}'s are: nothing to show, or the
 * fetched bytes don't sniff to a renderable image format.
 *
 * Reuses the exact same authenticated-media fetch {@link roomAvatar} already
 * uses for a room's own avatar (`core::media::avatar_thumbnail`) — not a
 * second fetch path — called directly on the member's own mxc URI, since a
 * member's avatar (unlike a room's) has no hero/two-person fallback chain to
 * resolve first. Callers fetch this lazily and cache the result themselves,
 * keyed on the mxc URI (see `$lib/stores/memberAvatarCache.svelte.ts`), the
 * same pattern {@link roomAvatar}/{@link mediaFetch} use keyed on room id /
 * event id respectively.
 */
export async function memberAvatar(mxcUri: string): Promise<string | null> {
  return invoke<string | null>("member_avatar", { mxcUri });
}

/**
 * Opens the **native** file picker for `roomId` and stages whatever the
 * reader chooses, resolving to its metadata — or to `null` when they
 * cancelled.
 *
 * **`null` is not an error, and it is the common case.** Cancelling is the
 * most frequent outcome of opening a picker (design §7), so it comes back as
 * a normal empty result. Callers must branch on the value, never treat the
 * empty case as something to `catch` — a `try`/`catch` that reports "couldn't
 * attach that file" every time someone presses Escape in a file chooser will
 * also eventually swallow a real failure.
 *
 * The picker is opened from Rust, not from JavaScript, which is the whole
 * reason this command exists rather than the webview opening one itself:
 * `capabilities/default.json` grants no `dialog:*` and no `fs:*` permission,
 * so nothing running in this webview can learn — or read — a path. What
 * comes back is an opaque token (see {@link StagedAttachment}).
 *
 * Nothing is read here beyond a header: the file is `stat`ed and
 * size-checked against the homeserver's `m.upload.size` *before* any read
 * (design §4), and its first few KiB are probed for mime type and image
 * dimensions. The body is only read at {@link attachmentSend} time.
 *
 * `roomId` is verified against whichever room is actually focused, the same
 * way {@link sendMessage}'s is, before the dialog even opens. Rejects with a
 * `"roomChanged"`-kind {@link CoreError} on a mismatch, and with an
 * `"attachmentTooLarge"`-kind one — naming both sizes — for a file over the
 * limit. Staging a second file for the same room replaces the first; see
 * {@link StagedAttachment}.
 */
export async function attachmentStage(roomId: string): Promise<StagedAttachment | null> {
  return invoke<StagedAttachment | null>("attachment_stage", { roomId });
}

/**
 * Reads, uploads and sends the staged file `token` stands for, into
 * `roomId`. **Consumes the token**, whether or not the send then succeeds.
 *
 * Sends through the core's send queue, the same path {@link sendMessage}
 * uses, so the attachment gets a local echo immediately, retries across a
 * reconnect and orders against other sends. Like {@link sendMessage} it
 * appends nothing to `timelineStore.items` itself — the echo arrives through
 * the diff stream {@link onTimelineDiff} subscribes to, which is the rule
 * this codebase has broken once and paid for.
 *
 * Resolves with an {@link AttachmentSendOutcome}. A send that failed
 * **after** the token was consumed is not a rejection but
 * `{ outcome: "failed", error, restaged }`: the core has already staged the
 * same file again (re-applying a voice mark), and `restaged` is the fresh
 * token, or `null` when the file could not be staged again.
 *
 * The three refusals a caller has to tell apart (see {@link CoreErrorKind}),
 * of which the first two still reject, because they happen before the token is
 * taken:
 *
 * - `"roomChanged"` — either the room is no longer focused or the token was
 *   staged for a different one. Nothing was sent and **the token was not
 *   consumed**: the file is still staged for the room it was picked in.
 * - `"unknownAttachment"` — the token names nothing at all: spent, discarded,
 *   expired, or dropped by a room switch or logout. There is nothing to
 *   recover; the reader has to attach the file again.
 * - `"attachmentTooLarge"` — re-checked here, immediately before the read,
 *   because a file on disk can grow between staging and sending (a download
 *   completing, a log file, a video still rendering). This one arrives as a
 *   `failed` outcome, not a rejection: the token was already taken.
 */
/**
 * `caption` is the text typed with the file. It travels in the same event
 * (MSC2530), so the words never arrive without their picture.
 */
export async function attachmentSend(
  roomId: string,
  token: string,
  caption: string | null = null
): Promise<AttachmentSendOutcome> {
  return invoke<AttachmentSendOutcome>("attachment_send", { roomId, token, caption });
}

/**
 * Discards a staged file — what the composer's "remove" affordance calls,
 * and the way out the review step (design §2) requires.
 *
 * **Never rejects**, including for a token that is already gone: discarding
 * twice, discarding one the core's timeout already swept, or discarding one
 * a room switch already dropped is the outcome the caller wanted either way.
 * That is what makes it safe to call unconditionally on every path that
 * abandons an attachment (remove, room switch, a failed send, teardown)
 * without first working out whether the core still holds it.
 *
 * Takes no room id: a token identifies exactly one staged file, and the room
 * it belongs to is the core's business, not the caller's.
 */
export async function attachmentDiscard(token: string): Promise<void> {
  await invoke<void>("attachment_discard", { token });
}

/**
 * The recorder's numbers, from `core::voice_recording::spec` (camelCase). The desktop keeps no
 * copy of them.
 */
export interface VoiceRecordingSpec {
  fileStem: string;
  sampleRate: number;
  channels: number;
  bitRate: number;
  meterIntervalMs: number;
  waveformBins: number;
  shortestMs: number;
}

/** `core::voice_recording::spec`. */
export async function voiceRecordingSpec(): Promise<VoiceRecordingSpec> {
  return invoke<VoiceRecordingSpec>("voice_recording_spec");
}

/**
 * `core::voice_recording::waveform`: the meter's dBFS readings as 0..1 levels, squeezed into at
 * most `bins` points. Readings must be finite (silence is -160): JSON turns `-Infinity` into
 * `null`, which the command refuses.
 */
export async function voiceWaveform(decibels: number[], bins: number): Promise<number[]> {
  return invoke<number[]>("voice_waveform", { decibels, bins });
}

/** `core::voice_recording::long_enough`: whether a recording this long is a message at all. */
export async function voiceLongEnough(durationMs: number): Promise<boolean> {
  return invoke<boolean>("voice_long_enough", { durationMs });
}

/**
 * Stages a finished recording for `roomId`. The bytes travel as the raw IPC body and the room
 * and the recorder's mime type as headers; the core never hands back a path. Resolves with the
 * staged file, which is then marked with {@link attachmentMarkVoice} and sent.
 */
export async function attachmentStageRecording(
  roomId: string,
  mime: string,
  body: Blob,
): Promise<StagedAttachment> {
  const bytes = new Uint8Array(await body.arrayBuffer());
  return invoke<StagedAttachment>("attachment_stage_recording", bytes, {
    headers: { "x-room-id": roomId, "x-mime": mime },
  });
}

/** Marks a staged recording as a voice message with its length and waveform (0..1 levels). */
export async function attachmentMarkVoice(
  roomId: string,
  token: string,
  durationMs: number,
  waveform: number[],
): Promise<void> {
  await invoke<void>("attachment_mark_voice", { roomId, token, durationMs, waveform });
}

/**
 * Subscribes to files dropped on the window and staged by the core, on
 * {@link STAGED_ATTACHMENT_EVENT}.
 *
 * **This is the only drop channel the webview may listen on, and the rule is
 * enforced by review rather than by the platform.** Tauri's own
 * `tauri://drag-drop` (and its `drag-enter`/`drag-over` siblings) still reach
 * this webview carrying the **raw filesystem paths** of the dropped files,
 * and cannot be suppressed while keeping the Rust handler that stages them:
 * `disable_drag_drop_handler()` turns off both at once. So the honest
 * statement of what the design's §3 buys is narrower than "the webview never
 * sees a path" — it is that *our* IPC surface never carries one, no command
 * we expose will read a path the webview supplies, and no filesystem
 * capability is granted, so knowing a path confers nothing.
 *
 * The part that only discipline can hold is this one: nothing in this
 * codebase listens for `tauri://drag-drop`. Adding a second drop handler
 * "just to show a filename sooner" would put attacker-reachable paths into
 * webview memory for no capability we do not already have through this
 * event, and would be a review defect rather than a bug the type system can
 * catch. See `core::attachments::on_files_dropped`.
 *
 * The payload is the same {@link StagedAttachment} {@link attachmentStage}
 * returns, and it names **no room** — a drop lands on whatever room is
 * focused, so the core resolves that itself. The handler must therefore
 * attribute the file to the room it believes is focused *at the moment the
 * event arrives*, and re-check it before sending.
 */
export function onStagedAttachment(handler: (staged: StagedAttachment) => void): Promise<UnlistenFn> {
  return listen<StagedAttachment>(STAGED_ATTACHMENT_EVENT, (event) => handler(event.payload));
}

const NOTIFICATION_OPEN_EVENT = "sm://notification/open";

/**
 * A notification asked for a room to be opened (the reader clicked it). The window is already
 * in front; selecting the room is the page's.
 */
export function onNotificationOpen(handler: (roomId: string) => void): Promise<UnlistenFn> {
  return listen<{ roomId: string }>(NOTIFICATION_OPEN_EVENT, (event) => handler(event.payload.roomId));
}

const NAVIGATE_EVENT = "sm://navigate";

/**
 * The tray asked the page to go somewhere (its "Open Needs you"). The window is already in
 * front; `to` names a sidebar destination, and choosing it is the page's.
 */
export function onNavigate(handler: (to: string) => void): Promise<UnlistenFn> {
  return listen<{ to: string }>(NAVIGATE_EVENT, (event) => handler(event.payload.to));
}

/** Subscribes to room-list diff envelopes on {@link ROOMS_DIFF_EVENT}. */
export function onRoomsDiff(handler: (env: DiffEnvelope<RoomRow>) => void): Promise<UnlistenFn> {
  return listen<DiffEnvelope<RoomRow>>(ROOMS_DIFF_EVENT, (event) => handler(event.payload));
}

/**
 * Parses a matrix.to URL or a `matrix:` URI into what it addresses.
 *
 * `null` when the href is not a matrix link at all — the signal
 * `messageLinks.ts` uses to fall back to the system browser unchanged.
 */
export async function parseMatrixLink(href: string): Promise<MatrixLinkTarget | null> {
  return invoke<MatrixLinkTarget | null>("parse_matrix_link", { href });
}

/**
 * The user ids a finished message mentions, for `m.mentions`.
 *
 * Matched on the label the composer inserted, longest first, so a member
 * whose name is a prefix of another's is not reported alongside them.
 */
export async function collectMentions(
  text: string,
  members: readonly Mentionable[],
): Promise<string[]> {
  return invoke<string[]>("collect_mentions", { text, members });
}

/** Mirrors `core::dto::RuntimeDto`. */
export interface PersonRuntime {
  harness: string;
  host: string;
}

/** Mirrors `core::people::PersonDto` (serialize-only in Rust). */
export interface PersonDto {
  userId: string;
  name: string;
  initial: string;
  runtime: PersonRuntime | null;
  avatarUrl: string | null;
}

/** Mirrors `core::room_cast::Counterpart`: who the room header names. */
export interface Counterpart {
  userId: string;
  name: string;
}

/** Mirrors `core::room_cast::RoomCast` (serialize-only in Rust). */
export interface RoomCast {
  roomId: string;
  people: PersonDto[];
  counterpart: Counterpart | null;
  agentIds: string[];
  addressee: string | null;
  mentionables: Mentionable[];
}

/** Mirrors `core::typing_line::TypingView`. */
export interface TypingView {
  line: string | null;
  agents: string[];
}

/** Mirrors `core::acknowledgement::AcknowledgementKind`. */
export type AcknowledgementKind = "sent" | "onIt";

/** Mirrors `core::acknowledgement::Acknowledgement`. */
export interface Acknowledgement {
  kind: AcknowledgementKind;
  names: string[];
  text: string;
}

/** Who is in `roomId`: the composer's mentions, the counterpart, the addressee. */
export async function roomCast(roomId: string): Promise<RoomCast> {
  return invoke<RoomCast>("room_cast", { roomId });
}

/** The typing line, and the agents the acknowledgement names. */
export async function typingView(
  typers: readonly TypingUser[],
  agentIds: readonly string[],
  counterpart: Counterpart | null,
): Promise<TypingView> {
  return invoke<TypingView>("typing_view", { typers, agentIds, counterpart });
}

/** Whether this account has sent in `roomId` since signing in. */
export async function hasSent(roomId: string): Promise<boolean> {
  return invoke<boolean>("has_sent", { roomId });
}

/**
 * Tell the core which events the reader hid on this device. The focused
 * timeline groups as if they were absent and marks their rows `hidden`; the
 * host leaves those undrawn. Push the full set at sign-in and on every change.
 */
export async function setHiddenEvents(eventIds: string[]): Promise<void> {
  return invoke<void>("set_hidden_events", { eventIds });
}

/**
 * What the dock above the composer says, or `null` for nothing. The core reads
 * the timeline rows itself, so none are sent.
 */
export async function acknowledgement(
  roomId: string,
  addressee: string | null,
  agentIds: readonly string[],
  typingAgents: readonly string[],
  turnInProgress: boolean,
): Promise<Acknowledgement | null> {
  return invoke<Acknowledgement | null>("acknowledgement", {
    roomId,
    addressee,
    agentIds,
    typingAgents,
    turnInProgress,
  });
}

/**
 * The people an `@` query offers in `roomId`: its cast, agents first, matched by the core, at
 * most six. One call per query; the cast is a few dozen people.
 */
export async function roomMentionCandidates(roomId: string, query: string): Promise<PersonDto[]> {
  return invoke<PersonDto[]>("room_mention_candidates", { roomId, query });
}

/** Subscribes to focused-timeline diff envelopes on {@link TIMELINE_DIFF_EVENT}. */
export function onTimelineDiff(handler: (env: DiffEnvelope<TimelineRow>) => void): Promise<UnlistenFn> {
  return listen<DiffEnvelope<TimelineRow>>(TIMELINE_DIFF_EVENT, (event) => handler(event.payload));
}

/** Where the first-run demo conversation is; see `core::first_run`. */
export type FirstRunStep = "greeting" | "asking" | "waiting" | "approved";

/**
 * Everything the first-run demo says and shows — `core::first_run::script`.
 * Local content: nothing in the demo is sent to a homeserver, so the card
 * must be answered with a local closure, never a session command.
 */
export interface FirstRunScript {
  agentName: string;
  greeting: string;
  request: string;
  banner: string;
  typingLabel: string;
  agentTag: string;
  cardLabel: string;
  cardEventType: string;
  roomId: string;
  initial: string;
  approvedTitle: string;
  approvedBody: string;
  finishLabel: string;
  skipLabel: string;
  card: CustomEventView;
  /** Pause before each automatic advance: greeting to asking, asking to waiting. */
  stepDelaysMs: number[];
}

export async function firstRunScript(): Promise<FirstRunScript> {
  return invoke<FirstRunScript>("first_run_script");
}

/** The demo's next automatic step; it stops at the card. */
export async function firstRunAdvance(step: FirstRunStep): Promise<FirstRunStep> {
  return invoke<FirstRunStep>("first_run_advance", { step });
}

/** The step after the reader answers the card, or null when there is no card to answer. */
export async function firstRunAnswer(step: FirstRunStep): Promise<FirstRunStep | null> {
  return invoke<FirstRunStep | null>("first_run_answer", { step });
}

/**
 * How a space's raw name reads to a person — the core's rule, for a name
 * that is not (yet) on a {@link SpaceSummary}, which already carries it as
 * {@link SpaceSummary.displayName}.
 */
export async function spaceDisplayName(name: string): Promise<string> {
  return invoke<string>("space_display_name", { name });
}

/**
 * Parses a live turn's partial markdown into blocks.
 *
 * A landed message arrives with its blocks already on its {@link TimelineRow};
 * this is for a turn still being written on `sm://live`, which has no timeline
 * item yet. Same parser on the Rust side, so a turn does not change appearance
 * the instant it lands.
 */
export async function richBlocksFromMarkdown(source: string): Promise<RichBlock[]> {
  return invoke<RichBlock[]>("rich_blocks_from_markdown", { source });
}

/**
 * The core's connection health *right now*, rather than at the next
 * transition.
 *
 * {@link onConnection} only fires on change, so a webview that starts up
 * mid-session — a reload, or an HMR module swap — has no way to learn a
 * state it was not listening for when it happened. This is that way.
 * Reports `offline` when there is no session at all.
 */
export async function connectionState(): Promise<ConnectionPayload> {
  return invoke<ConnectionPayload>("connection_state");
}

/** Subscribes to connection-health updates on {@link CONNECTION_EVENT}. */
export function onConnection(handler: (payload: ConnectionPayload) => void): Promise<UnlistenFn> {
  return listen<ConnectionPayload>(CONNECTION_EVENT, (event) => handler(event.payload));
}

/**
 * One update to a turn in progress, mirroring `core::live::LivePayload`.
 *
 * `text` is **everything the agent has said this turn**, not the increment —
 * to-device delivery is at-least-once and unordered, so the core hands over
 * whole text and drops anything stale before it reaches here.
 */
export interface LivePayload {
  roomId: string;
  seq: number;
  text: string;
  /** The turn is over; the room now holds the real message. */
  done: boolean;
}

/** Subscribes to live turn text on {@link LIVE_EVENT}. */
export function onLive(handler: (payload: LivePayload) => void): Promise<UnlistenFn> {
  return listen<LivePayload>(LIVE_EVENT, (event) => handler(event.payload));
}

/**
 * Subscribes to an agent's reasoning.
 *
 * The same payload as {@link onLive}, on its own channel, because the shape is
 * reused and the meaning is not: this is what the agent is thinking, and it
 * never reaches a room on either side of the bridge. Watchable while it
 * happens, then gone.
 */
export function onThought(handler: (payload: LivePayload) => void): Promise<UnlistenFn> {
  return listen<LivePayload>(THOUGHT_EVENT, (event) => handler(event.payload));
}

/** Mirrors `core::live::ToolPhase`. `unknown` is a status this build was not taught. */
export type ToolPhase = "queued" | "running" | "done" | "failed" | "unknown";

/**
 * One tool call's state, mirroring `core::live::ToolPayload`.
 *
 * Unlike the two text channels this one is not de-duplicated by `LiveState`;
 * the turn book (`core::turns`) drops a stale report per tool call and
 * forwards nothing for it.
 */
export interface ToolPayload {
  roomId: string;
  seq: number;
  toolCallId: string;
  title: string;
  /** ACP's tool kind, or null. Opaque display text; never switch on it. */
  kind: string | null;
  /**
   * ACP's raw status: `pending` | `in_progress` | `completed` | `failed`, or
   * something newer. Kept for ordering; **not for display** — see `phase`
   * and `statusLabel`.
   */
  status: string;
  /** Where the call is, decided by the core (`core::live::ToolPhase`). Switch on this. */
  phase: ToolPhase;
  /** The word to show beside the call ("Queued", "Running", "Done", "Failed", "Working"). */
  statusLabel: string;
  locations: string[];
}

/** Subscribes to tool-call state on {@link TOOL_EVENT}. */
export function onTool(handler: (payload: ToolPayload) => void): Promise<UnlistenFn> {
  return listen<ToolPayload>(TOOL_EVENT, (event) => handler(event.payload));
}

/** One tool call as a turn's step, mirroring `core::turns::TurnStep`. */
export interface TurnStep {
  id: string;
  title: string;
  kind: string | null;
  status: string;
  phase: ToolPhase;
  statusLabel: string;
  locations: string[];
  seq: number;
  hasDetail: boolean;
}

/** What ended a turn, mirroring `core::turns::TurnEnding`. */
export type TurnEnding = "done" | "reply" | "timedOut";

/** A turn in few words, mirroring `core::turns::TurnSummary`. */
export interface TurnSummary {
  roomId: string;
  turnId: number;
  /** Discard an update whose revision is below the one held. */
  revision: number;
  inProgress: boolean;
  endedBy: TurnEnding | null;
  startedAtMs: number;
  endedAtMs: number | null;
  lastActivityMs: number;
  answering: boolean;
  hasThought: boolean;
  totalSteps: number;
  completedSteps: number;
  failedStep: string | null;
  currentStepTitle: string;
  stepIsTool: boolean;
  recordLabel: string | null;
  /** The Matrix user writing the turn (the sender of its first event), when known. */
  agentId?: string;
}

/** `core::turns::TurnUpdate`: a summary and at most one step that changed. */
export interface TurnUpdate {
  summary: TurnSummary;
  step: { index: number; step: TurnStep } | null;
}

/** `core::turns::TurnSnapshot`: the whole record. */
export interface TurnSnapshot {
  summary: TurnSummary;
  steps: TurnStep[];
  thought: string | null;
}

/** `core::turns::TurnInput`, for {@link foldTurn}. */
export type TurnInput =
  | { kind: "answer"; seq: number; done: boolean; atMs: number }
  | { kind: "thought"; seq: number; text: string; done: boolean; atMs: number }
  | { kind: "tool"; step: TurnStep; atMs: number }
  | { kind: "reply"; eventMs: number | null; atMs: number };

/** Subscribes to turn updates on {@link TURN_EVENT}. */
export function onTurn(handler: (update: TurnUpdate) => void): Promise<UnlistenFn> {
  return listen<TurnUpdate>(TURN_EVENT, (event) => handler(event.payload));
}

/** A room's turn record (`core::session::Session::turn`), or null. */
export async function turn(roomId: string): Promise<TurnSnapshot | null> {
  return invoke<TurnSnapshot | null>("turn", { roomId });
}

/** `core::turn_label::turn_record_label`. */
export async function turnRecordLabel(thought: boolean, steps: number, elapsedMs: number | null): Promise<string> {
  return invoke<string>("turn_record_label", { thought, steps, elapsedMs });
}

/** `core::turn_label::turn_status_word`: "Working", "Done", or "Stopped" for a turn that timed out. */
export async function turnStatusWord(endedBy: TurnEnding | null): Promise<string> {
  return invoke<string>("turn_status_word", { endedBy });
}

/** `core::turn_label::turn_duration_label`. */
export async function turnDurationLabel(elapsedMs: number): Promise<string> {
  return invoke<string>("turn_duration_label", { elapsedMs });
}

/** `core::turn_label::elapsed_label`. */
export async function elapsedLabel(elapsedMs: number): Promise<string> {
  return invoke<string>("elapsed_label", { elapsedMs });
}

/** `core::turns::fold_turn`, for fixtures. */
export async function foldTurn(roomId: string, inputs: TurnInput[]): Promise<TurnSnapshot | null> {
  return invoke<TurnSnapshot | null>("fold_turn", { roomId, inputs });
}

/** Subscribes to typing-state updates on {@link TYPING_EVENT}. */
export function onTyping(handler: (payload: TypingPayload) => void): Promise<UnlistenFn> {
  return listen<TypingPayload>(TYPING_EVENT, (event) => handler(event.payload));
}

/**
 * Scale the whole webview (text size, owner decision O3). A host call, not a
 * command: zoom scales the rem-wide columns and the px breakpoints together,
 * which a root font size would not. Needs `core:webview:allow-set-webview-zoom`.
 */
export async function setTextZoom(factor: number): Promise<void> {
  await getCurrentWebview().setZoom(factor);
}

/** The app's version (`core:default` allows `app:allow-version`). */
export async function appVersion(): Promise<string> {
  return getVersion();
}

/** Mirrors `core::dto::AccountDto`: who is signed in, and where. */
export interface AccountDto {
  userId: string;
  homeserver: string;
}

/** `Session::ignore_user`: blocks a person or an agent, on every device. */
export async function ignoreUser(userId: string): Promise<void> {
  await invoke<void>("ignore_user", { userId });
}

/** `Session::unignore_user`: unblocks them. A no-op when they were not blocked. */
export async function unignoreUser(userId: string): Promise<void> {
  await invoke<void>("unignore_user", { userId });
}

/** `Session::blocked_users`: everyone this account has blocked, named. */
export async function blockedUsers(): Promise<RoomMember[]> {
  return invoke<RoomMember[]>("blocked_users");
}

/** `Session::report_event`: reports one message to the homeserver's administrator. */
export async function reportEvent(roomId: string, eventId: string, reason: string): Promise<void> {
  await invoke<void>("report_event", { roomId, eventId, reason });
}

/** `Session::report_room`: reports a room, joined or only invited to. */
export async function reportRoom(roomId: string, reason: string): Promise<void> {
  await invoke<void>("report_room", { roomId, reason });
}

/** `Session::report_user`: reports a person or an agent. */
export async function reportUser(userId: string, reason: string): Promise<void> {
  await invoke<void>("report_user", { userId, reason });
}

/** `safety::report_reason_remaining`: how many characters a reason may still grow by. */
export async function reportReasonRemaining(reason: string): Promise<number> {
  return invoke<number>("report_reason_remaining", { reason });
}

/** `Session::set_room_notification_mode`: `"default"` unsets the room's own rule. */
export async function setRoomNotificationMode(roomId: string, mode: NotificationMode): Promise<void> {
  await invoke<void>("set_room_notification_mode", { roomId, mode });
}

/** `Session::set_room_pinned`. */
export async function setRoomPinned(roomId: string, pinned: boolean): Promise<void> {
  await invoke<void>("set_room_pinned", { roomId, pinned });
}

/**
 * `Session::known_people`, narrowed by `people::matching` when `query` is
 * given. The filter runs in Rust: `PersonDto` is serialize-only, and a
 * TypeScript filter would be a second copy of the rule.
 */
export async function knownPeople(query: string | null = null): Promise<PersonDto[]> {
  return invoke<PersonDto[]>("known_people", { query });
}

/** `Session::direct_room_with`: the direct room shared with `userId`, if any. */
export async function directRoomWith(userId: string): Promise<string | null> {
  return invoke<string | null>("direct_room_with", { userId });
}

/** `Session::room_inviter`: who invited this account to `roomId`, named. */
export async function roomInviter(roomId: string): Promise<string | null> {
  return invoke<string | null>("room_inviter", { roomId });
}

/** `Session::account`: the signed-in identity. */
export async function account(): Promise<AccountDto> {
  return invoke<AccountDto>("account");
}

/** `display_name::people_label`: the name the core gives a list of people. */
export async function peopleLabel(userIds: string[]): Promise<string> {
  return invoke<string>("people_label", { userIds });
}

/**
 * `Session::send_permission_answer`: answers a permission request in `roomId`
 * (open or not) and resolves once the homeserver has the event.
 */
export async function sendPermissionAnswer(roomId: string, optionId: string): Promise<void> {
  await invoke<void>("send_permission_answer", { roomId, optionId });
}

/**
 * `Session::send_permission_answer_v2`: answers a harness permission.v2 with a
 * `dev.agentpod.permission.answer.v2` bound to the request the card showed
 * (`permission`, handed back unchanged), referencing `inReplyTo`, the
 * permission's own message. The core refuses an option the request did not
 * offer and an allowing option on a preview it could not show in full.
 */
export async function sendPermissionAnswerV2(
  roomId: string,
  permission: PermissionV2Decision,
  optionId: string,
  inReplyTo: string,
): Promise<void> {
  await invoke<void>("send_permission_answer_v2", { roomId, permission, optionId, inReplyTo });
}

/** What the OS says about posting notifications. */
export type NotificationPermission = "granted" | "denied" | "prompt";

/**
 * Whether the app may post notifications. With `prompt` set the OS is asked when
 * the answer is still open; pass it after a fresh sign-in only, never on a restore.
 */
export async function notificationPermission(prompt: boolean): Promise<NotificationPermission> {
  return await invoke<NotificationPermission>("notification_permission", { prompt });
}

/**
 * Puts the Needs you count in the window title ("(3) supermessage"; zero is the plain name) and
 * both counts on the tray, which the core words.
 */
export async function setAttention(needsYou: number, working: number): Promise<void> {
  await invoke<void>("set_attention", { needsYou, working });
}

/**
 * Tells Rust whether closing the window should hide it to the tray instead of quitting.
 * Resolves to whether that can happen: false where no tray could be created.
 */
export async function windowCloseBehaviour(keepRunning: boolean): Promise<boolean> {
  return invoke<boolean>("window_close_behaviour", { keepRunning });
}

/** Removes every delivered notification (sign-out). */
export async function notificationClearAll(): Promise<void> {
  await invoke<void>("notification_clear_all");
}

/**
 * `Session::send_gate_decision_to`: answers a gate in `roomId`, open or not.
 * Rejects `protocol` for a malformed room id before anything is sent.
 */
export async function sendGateDecisionTo(
  roomId: string, gateId: string, optionId: string, comment: string | null,
  inReplyTo: string, prompt: string,
): Promise<void> {
  await invoke<void>("send_gate_decision_to", { roomId, gateId, optionId, comment, inReplyTo, prompt });
}

/** `core::notification::NotificationCategory`. */
export type NotificationCategory =
  | "message" | "permission" | "gate" | "gateReview" | "decision" | "permissionReject";

/** `core::notification::PermissionAnswers`: the two option ids a PERMISSION note answers with. */
export interface PermissionAnswers {
  allowOptionId: string;
  rejectOptionId: string;
}

/**
 * `core::notification::PermissionAnswersV2`: a PERMISSION_REJECT note's bound reject — the
 * request, its one reject-once option and label, and the subject binding. Never an allow.
 */
export interface PermissionAnswersV2 {
  requestId: string;
  rejectOptionId: string;
  rejectLabel: string;
  subject: { id: string; digest: string };
}

/** `core::notification::GateAnswers`: what a GATE note needs to answer with no room open. */
export interface GateAnswers {
  gateId: string;
  prompt: string;
  optionIds: string[];
}

/** `core::notification_policy::NotificationContext`: what the app is doing when the core decides. */
export interface NotificationContext {
  /** The room on screen, or null on the roster. */
  openRoomId: string | null;
  /** Whether the window is focused. */
  appActive: boolean;
  /** The room the timeline is subscribed to. */
  timelineRoomId: string | null;
  /** Always false on the desktop: there is no push. */
  remotePush: boolean;
}

/** `core::notification_policy::PlannedNotification`: one note to post, worded and categorised by the core. */
export interface PlannedNotification {
  id: string;
  roomId: string;
  eventId: string | null;
  title: string;
  subtitle: string | null;
  body: string;
  category: NotificationCategory;
  permission: PermissionAnswers | null;
  gate: GateAnswers | null;
  /** Present exactly when `category` is "permissionReject"; absent otherwise. */
  permissionV2?: PermissionAnswersV2;
}

/** Notes for rooms whose row changed between two rosters (the first roster is a baseline). */
export async function notificationsForRoster(
  previous: RoomRow[], next: RoomRow[], context: NotificationContext,
): Promise<PlannedNotification[]> {
  return await invoke<PlannedNotification[]>("notifications_for_roster", { previous, next, context });
}

/**
 * Notes for new rows in the focused timeline, which the core reads itself. Rejects `roomChanged`
 * when the focused room is not `roomId` and `notReady` when none is.
 */
export async function notificationsForFocused(
  roomId: string, roomName: string, sinceMs: number, alreadyNotified: string[], context: NotificationContext,
): Promise<PlannedNotification[]> {
  return await invoke<PlannedNotification[]>("notifications_for_focused", {
    roomId, roomName, sinceMs, alreadyNotified, context,
  });
}

/** Whether the room's notification setting lets `note` through. */
export async function notificationDelivers(note: PlannedNotification, mode: NotificationMode | null): Promise<boolean> {
  return await invoke<boolean>("notification_delivers", { note, mode });
}

/** Posts `note` locally, with the buttons the core gives its category. */
export async function notificationPost(note: PlannedNotification): Promise<void> {
  await invoke<void>("notification_post", { note });
}

/** `core::turn_card::TurnCard`: a turn in the Live Activity's words. */
export interface TurnCard {
  headline: string;
  subtitle: string;
  inProgress: boolean;
  failed: boolean;
}

/** A turn in the Live Activity's words (`core::turn_card::turn_card`); null for a timed-out turn. */
export async function turnCard(summary: TurnSummary, agentName: string): Promise<TurnCard | null> {
  return await invoke<TurnCard | null>("turn_card", { summary, agentName });
}

/** `core::safety::IGNORED_USERS_EVENT`: the blocked list, emitted by the core. */
const IGNORED_USERS_EVENT = "sm://ignored-users";

/**
 * Subscribes to the blocked list. The core emits the whole list whenever the
 * homeserver reports it, and once when the session starts, which can be
 * before this listener exists — see `safetyStore.seed`.
 */
export function onIgnoredUsers(handler: (userIds: string[]) => void): Promise<UnlistenFn> {
  return listen<string[]>(IGNORED_USERS_EVENT, (event) => handler(event.payload));
}

// ---- Calls with agents (desktop; `src-tauri/src/commands_call.rs`) ----------------------

/** Mirrors `core::calls::model::AgentCallState`: the agent's `superdial.state`. */
export type AgentCallState = "connecting" | "listening" | "thinking" | "speaking";

/** Mirrors `core::calls::model::CallPhase`. */
export type CallPhase = "connecting" | "live";

/** Mirrors `core::calls::model::CallView`: the call that is running. */
export interface CallView {
  roomId: string;
  agentUserId: string;
  agentName: string;
  phase: CallPhase;
  agentState: AgentCallState | null;
  /** Unix ms when we joined; the bar's clock counts from here. */
  startedAtMs: number | null;
  muted: boolean;
}

/** Mirrors `core::calls::model::CallNotice`: a refusal, a failure or an ending, for one room. */
export interface CallNotice {
  roomId: string;
  text: string;
}

/** Mirrors `core::calls::model::CallSnapshot`, sent whole on every change. */
export interface CallSnapshot {
  enabled: boolean;
  call: CallView | null;
  notice: CallNotice | null;
  /** A hung-up call has not finished leaving; no call starts until it has. */
  leaving: boolean;
  /** Rises with every change; the store keeps the highest it has seen. */
  seq: number;
}

const CALL_EVENT = "sm://call";

/** Tells Rust the "Calls" setting. Off hangs up and refuses new calls. */
export async function callsSetEnabled(enabled: boolean): Promise<CallSnapshot> {
  return invoke<CallSnapshot>("calls_set_enabled", { enabled });
}

/** Calls the room's agent; resolves once the call is live or did not start. */
export async function callStart(
  roomId: string,
  agentUserId: string,
  agentName: string,
): Promise<CallSnapshot> {
  return invoke<CallSnapshot>("call_start", { roomId, agentUserId, agentName });
}

export async function callHangUp(): Promise<CallSnapshot> {
  return invoke<CallSnapshot>("call_hang_up");
}

export async function callSetMuted(muted: boolean): Promise<CallSnapshot> {
  return invoke<CallSnapshot>("call_set_muted", { muted });
}

export async function callDismissNotice(): Promise<CallSnapshot> {
  return invoke<CallSnapshot>("call_dismiss_notice");
}

export async function callState(): Promise<CallSnapshot> {
  return invoke<CallSnapshot>("call_state");
}

export async function onCall(handler: (snapshot: CallSnapshot) => void): Promise<UnlistenFn> {
  return listen<CallSnapshot>(CALL_EVENT, (event) => handler(event.payload));
}
