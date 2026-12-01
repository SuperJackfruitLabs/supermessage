import type { CustomEventDecision, CustomEventField, CustomEventOutcome, ItemView } from "$lib/ipc";

/**
 * Dispatch-card states.
 *
 * The signature element, per the console design's §7 — and the only place
 * `--color-signal` (amber) appears anywhere in the application. These three
 * fixtures are what make that rule checkable rather than merely written
 * down: exactly one of them should be amber.
 */

type CustomEventItemView = Extract<ItemView, { render: "customEvent" }>;

export function customEventView(
  overrides: Partial<CustomEventItemView> = {},
): CustomEventItemView {
  return {
    render: "customEvent",
    label: "Turn",
    eventType: "dev.agentpod.turn.v1",
    view: {
      status: "rendered",
      fields: [],
      reasoning: null,
      newerVersion: false,
      decision: null,
      outcome: null,
    },
    ...overrides,
  };
}

const fields: CustomEventField[] = [
  { label: "Station", value: "Rakeshs-MacBook-Pro.local" },
  { label: "Build", value: "214" },
  { label: "ABIs", value: "arm64-v8a, armeabi-v7a, x86, x86_64" },
];

const decision: CustomEventDecision = {
  subject: null,
  prompt: "Promote build 214 to production?",
  options: [
    { id: "approve", label: "Approve" },
    { id: "decline", label: "Decline" },
  ],
};

/**
 * The decision on {@link dispatchCardPending}, exported separately.
 *
 * `CustomEventView` is a union and only its `rendered` arm has a
 * `decision`, so a story cannot reach through the fixture to get it — which
 * svelte-check says out loud the moment a story tries.
 */
export const dispatchCardPendingDecision = decision;

/**
 * A pending decision — the one state that is amber.
 *
 * `--color-signal` means the operator owes someone an answer, and this is
 * the only thing in the product that may use it. The card's left edge, its
 * ground and its label all move; a story is where that is visible.
 */
export const dispatchCardPending = customEventView({
  label: "Permission",
  eventType: "dev.agentpod.permission.v1",
  view: { status: "rendered", fields, reasoning: null, newerVersion: false, decision, outcome: null },
});

/** A gate with the three answers the board offers; its subject makes it a gate, not a permission. */
export const dispatchCardGateDecision: CustomEventDecision = {
  subject: "gate_4e8b",
  prompt: "Promote build 214 to production?",
  options: [
    { id: "reject", label: "Reject" },
    { id: "approve", label: "Approve" },
    { id: "request_changes", label: "Request changes" },
  ],
};

export const dispatchCardGate = customEventView({
  label: "Gate",
  eventType: "dev.superpipeline.gate.v1",
  view: {
    status: "rendered", fields, reasoning: null, newerVersion: false,
    decision: dispatchCardGateDecision, outcome: null,
  },
});

/** Answered, so the amber is gone and the buttons have settled. */
export const dispatchCardAnswered = customEventView({
  label: "Permission",
  eventType: "dev.agentpod.permission.v1",
  view: { status: "rendered", fields, reasoning: null, newerVersion: false, decision: null, outcome: null },
});

const outcome: CustomEventOutcome = {
  decision: "approve",
  decidedBy: "priya",
  summary: "Approved by priya",
  prompt: "Promote build 214 to production?",
};

/**
 * Resolved in the room: the hub said the board accepted an answer, and whose
 * it was. No buttons and no amber — the core has dropped the decision.
 */
export const dispatchCardResolved = customEventView({
  label: "Approval",
  eventType: "dev.superpipeline.gate.v1",
  view: { status: "rendered", fields, reasoning: null, newerVersion: false, decision: null, outcome },
});

/** A card with the agent's reasoning attached. */
export const dispatchCardWithReasoning = customEventView({
  view: {
    status: "rendered",
    fields,
    reasoning: "Staging is green across all four ABIs and the 16KB device passed.",
    newerVersion: false,
    decision: null,
    outcome: null,
  },
});

/**
 * A schema this build is too old to render fully.
 *
 * `newerVersion` is the core telling the host that the sender knows more
 * about this event type than it does.
 */
export const dispatchCardNewerVersion = customEventView({
  view: { status: "rendered", fields, reasoning: null, newerVersion: true, decision: null, outcome: null },
});

/**
 * A field value that is one long unbroken run.
 *
 * The card's wrap guards — `break-words`, `max-w-[68ch]`, `min-w-0` — exist
 * because every value here is arbitrary JSON from anyone who can send to
 * the room. This is the fixture that shows them holding.
 */
export const dispatchCardLongValue = customEventView({
  view: {
    status: "rendered",
    fields: [
      { label: "Session", value: "wss://bridge.agentpod.dev/v1/sessions/" + "a".repeat(90) },
    ],
    reasoning: null,
    newerVersion: false,
    decision: null,
    outcome: null,
  },
});

/**
 * A harness permission.v2 (`core::permission_v2`): the request's own options, by meaning and
 * scope, and the preview a person must see before allowing — the tool, its command, a file it
 * would write, where, and a link the agent attached.
 */
export const dispatchCardPermissionV2Decision: CustomEventDecision = {
  subject: null,
  prompt: "Allow Run the migration?",
  options: [{ id: "Reject", label: "Reject" }],
  permissionV2: {
    requestId: "acps_3f0c:12",
    title: "Run the migration",
    toolKind: "execute",
    options: [
      { id: "allow_once", label: "Allow once", meaning: "approve", needsComment: false, scope: "once" },
      { id: "allow_always", label: "Allow always", meaning: "approve", needsComment: false, scope: "always" },
      { id: "reject_once", label: "Reject", meaning: "reject", needsComment: false, scope: "once" },
    ],
    subject: {
      binding: { id: "acps_3f0c:12", digest: "sha256:4f1c" },
      schema: "harness-permission/v1",
      preview: [
        { type: "field", label: "Tool", value: "Run the migration" },
        { type: "field", label: "Kind", value: "execute" },
        { type: "text", label: "Command", text: "bun run db:migrate --env staging" },
        { type: "text", label: "migrations/0042_add_index.sql", text: "CREATE INDEX runs_card_id ON runs (card_id);\n" },
        { type: "field", label: "Location", value: "migrations/0042_add_index.sql:1" },
        { type: "link", label: "Migration plan", url: "https://library.example.org/artifacts/a7f3/plan" },
      ],
      expiresAt: null,
    },
    approvalsWithheld: null,
  },
};

export const dispatchCardPermissionV2 = customEventView({
  label: "Permission",
  eventType: "dev.agentpod.permission.v2",
  view: {
    status: "rendered",
    fields: [{ label: "Wants to", value: "Run the migration" }],
    reasoning: null,
    newerVersion: false,
    decision: dispatchCardPermissionV2Decision,
    outcome: null,
  },
});

/** The same request with a preview the core could not show in full: no allow, and why. */
export const dispatchCardPermissionV2WithheldDecision: CustomEventDecision = {
  ...dispatchCardPermissionV2Decision,
  permissionV2: {
    ...dispatchCardPermissionV2Decision.permissionV2!,
    options: [dispatchCardPermissionV2Decision.permissionV2!.options[2]],
    approvalsWithheld: "This card can't show everything the agent would do. Answer it in the console to allow it.",
  },
};

export const dispatchCardPermissionV2Withheld = customEventView({
  label: "Permission",
  eventType: "dev.agentpod.permission.v2",
  view: {
    status: "rendered",
    fields: [{ label: "Wants to", value: "Run the migration" }],
    reasoning: null,
    newerVersion: false,
    decision: dispatchCardPermissionV2WithheldDecision,
    outcome: null,
  },
});

/**
 * A turn's record (`dev.agentpod.turn.v1`) whose tools said their kind and the paths they
 * touched: the core puts both on a quieter line under each row (`CustomEventField.detail`),
 * the paths verbatim and the fourth onward counted.
 */
export const dispatchCardTurnWithPaths = customEventView({
  view: {
    status: "rendered",
    fields: [
      { label: "Did", value: "3 things, 1 failed" },
      { label: "completed", value: "Read the config", detail: "read · src/config.ts" },
      {
        label: "completed",
        value: "Edit the parser",
        detail: "edit · crates/core/src/parse.rs, crates/core/src/lib.rs:12, docs/parser.md +2 more",
      },
      { label: "failed", value: "cargo test -p core", detail: "execute" },
    ],
    reasoning: null,
    newerVersion: false,
    decision: null,
    outcome: null,
  },
});

/**
 * A card of overdue checks that a failed check sent back: the receipt, then what the board said
 * about the check and a link to its result (`CustomEventOutcome.failedCheck`).
 */
export const dispatchCardChecksReturned = customEventView({
  label: "Checks overdue",
  eventType: "dev.agentpod.checks.waiting.v2",
  view: {
    status: "rendered",
    fields: [
      { label: "Card", value: "Ship the sign-in page" },
      { label: "Stage", value: "review" },
    ],
    reasoning: null,
    newerVersion: false,
    decision: null,
    outcome: {
      decision: "returned",
      decidedBy: null,
      summary: "Returned for changes — CI check “build” failed",
      prompt: "Checks overdue on “Ship the sign-in page”",
      failedCheck: {
        name: "build",
        status: "failed",
        line: "build (CI) — failed",
        overridable: false,
        url: "https://forge.example/acme/app/actions/runs/413",
        detail: "lint: failure",
      },
    },
  },
});

/**
 * A card of overdue checks still waiting, one of whose checks failed without sending it back: the
 * line, what the board said, and its result's link (`GateCheck.detail` and `url`).
 */
export const dispatchCardChecksWaitingDecision: CustomEventDecision = {
  subject: null,
  prompt: "Checks overdue on “Ship the sign-in page”",
  options: [],
  checksWaiting: {
    boardId: "brd_1",
    cardId: "crd_1",
    stageKey: "review",
    checks: [
      {
        name: "build",
        status: "passed",
        line: "build (CI) — passed",
        overridable: false,
        url: "https://forge.example/acme/app/actions/runs/412",
      },
      {
        name: "quality",
        status: "failed",
        line: "quality (verdict) — failed",
        overridable: true,
        url: "https://witness.example/runs/9",
        detail: "0.62 is under 0.8",
      },
    ],
    overrideNote: "Only a workspace owner or admin may override a check, with a comment.",
  },
};

export const dispatchCardChecksWaiting = customEventView({
  label: "Checks overdue",
  eventType: "dev.agentpod.checks.waiting.v2",
  view: {
    status: "rendered",
    fields: [
      { label: "Card", value: "Ship the sign-in page" },
      { label: "Stage", value: "review" },
    ],
    reasoning: null,
    newerVersion: false,
    decision: dispatchCardChecksWaitingDecision,
    outcome: null,
  },
});
