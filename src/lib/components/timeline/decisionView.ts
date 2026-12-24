import type { CustomEventDecision, CustomEventOutcome, DecisionChoice } from "$lib/ipc";

export type { DecisionChoice };

/**
 * How a decision's answers are laid out and acknowledged — iOS's
 * `DecisionOptionRole` and `DecisionReceipt`. The role comes from the option
 * **id**, never its label: the label is the sender's wording.
 */
export type OptionRole = "approve" | "requestChanges" | "reject" | "other";


export function optionRole(option: DecisionChoice): OptionRole {
  // A harness permission.v2's option says what it means; its id is the harness's own.
  const { meaning } = option;
  if (meaning === "approve") return "approve";
  if (meaning === "reject") return "reject";
  if (meaning === "revise") return "requestChanges";
  if (meaning) return "other";
  switch (option.id.toLowerCase()) {
    case "approve":
      return "approve";
    case "request_changes":
      return "requestChanges";
    case "reject":
      return "reject";
    default:
      return "other";
  }
}

export interface ArrangedOptions {
  primary: DecisionChoice | null;
  secondaries: DecisionChoice[];
  rejections: DecisionChoice[];
}

/**
 * One answer leads (the first non-reject), the rest follow, rejections last. Options that say what
 * they mean (a permission.v2's) lead only with an approval, as on the phones: a neutral choice
 * never takes the filled button.
 */
export function arrangeOptions(options: DecisionChoice[]): ArrangedOptions {
  const rejections = options.filter((o) => optionRole(o) === "reject");
  const rest = options.filter((o) => optionRole(o) !== "reject");
  const byMeaning = options.some((o) => o.meaning !== undefined);
  const lead = byMeaning ? rest.findIndex((o) => o.meaning === "approve") : rest.length > 0 ? 0 : -1;
  if (lead < 0) return { primary: null, secondaries: rest, rejections };
  return { primary: rest[lead], secondaries: rest.filter((_, i) => i !== lead), rejections };
}

/**
 * Whether choosing `option` first asks "what needs changing?". A permission.v2's answer carries no
 * comment, so it never asks (the core forces `needsComment` off there); anything else asks for
 * "Request changes".
 */
export function asksForComment(decision: CustomEventDecision, option: DecisionChoice): boolean {
  if (decision.permissionV2) return false;
  return optionRole(option) === "requestChanges";
}

/**
 * The answers a card offers: a harness permission.v2's own options, by meaning and scope, once the
 * card draws its preview; for anything else, what a decision.v1 or a plain reply can send.
 */
export function decisionChoices(decision: CustomEventDecision): DecisionChoice[] {
  return decision.permissionV2?.options ?? decision.options;
}

/**
 * An option's reach as a caption under its label — "Once", "For this run", "Always", "Admins only",
 * joined by " · " — or null when it said neither. Shown, never judged: the producer does.
 */
export function optionCaption(option: DecisionChoice): string | null {
  const { scope, requires } = option;
  const parts: string[] = [];
  if (scope === "once") parts.push("Once");
  else if (scope === "run") parts.push("For this run");
  else if (scope === "always") parts.push("Always");
  if (requires === "workspaceAdmin") parts.push("Admins only");
  return parts.length > 0 ? parts.join(" · ") : null;
}

/**
 * A permission.v2 answer in the words the room's receipt will use
 * (`core::permission_v2::summary`), or null for an option that is not one.
 */
function permissionWords(option: DecisionChoice): string | null {
  const { meaning, scope } = option;
  if (meaning === "approve") {
    if (scope === "once") return "Allowed once";
    if (scope === "run") return "Allowed for this run";
    if (scope === "always") return "Allowed always";
    return "Allowed";
  }
  if (meaning === "reject") {
    if (scope === "run") return "Rejected for this run";
    if (scope === "always") return "Rejected always";
    return "Rejected";
  }
  return null;
}

export function receiptOutcome(option: DecisionChoice): string {
  const permission = permissionWords(option);
  if (permission) return `${permission} by you`;
  switch (optionRole(option)) {
    case "approve":
      return "Approved by you";
    case "requestChanges":
      return "Changes requested by you";
    case "reject":
      return "Rejected by you";
    case "other":
      return `You chose “${option.label}”`;
  }
}

/** "just now" under a minute, then the platform's relative phrasing. */
export function answeredWhen(atMs: number, nowMs: number): string {
  const elapsed = Math.max(0, nowMs - atMs);
  if (elapsed < 60_000) return "just now";
  const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });
  const minutes = Math.floor(elapsed / 60_000);
  if (minutes < 60) return rtf.format(-minutes, "minute");
  return rtf.format(-Math.floor(minutes / 60), "hour");
}

/**
 * The line a card shows when the decision can be answered in full only on a
 * phone or the board: a follow-up (it takes a link), a question that asks for
 * text, a gate.v2 whose options include ones a decision.v1 cannot send, or
 * one whose approvals the core withheld. `null` when the buttons here are the
 * whole of it.
 */
export const ANSWER_ELSEWHERE = "Open the card, or answer on your phone, for the rest of this one.";

/**
 * A card waiting on a person (attention.v2): every resume takes a typed
 * instruction the desktop does not send, so the whole card is answered on a
 * phone or on the board.
 */
export const RESUME_ELSEWHERE = "Resume or archive on your phone or the board.";

/**
 * A gate offering a choice of versions: the desktop draws no versions, so it
 * never approves one; request changes and reject stay answerable here.
 */
export const CHOOSE_ELSEWHERE = "Choose a version on your phone or the board.";

/**
 * An approval request on no board card (a SuperToolkit approval or an agent's access request):
 * only a workspace owner or admin may allow it, on a phone that shows the request.
 */
export const APPROVAL_REQUEST_ELSEWHERE = "To allow this, a workspace owner or admin answers on their phone.";

/**
 * A card of overdue checks: an override needs a comment the desktop does not send, so a workspace
 * owner or admin overrides on a phone or the board.
 */
export const OVERRIDE_ELSEWHERE = "A workspace owner or admin may override a check, with a comment, on their phone or the board.";

export function answerElsewhere(decision: CustomEventDecision): string | null {
  if (decision.attentionV2) return RESUME_ELSEWHERE;
  if (decision.checksWaiting) return decision.checksWaiting.checks.some((c) => c.overridable) ? OVERRIDE_ELSEWHERE : null;
  if (decision.deliveryV2) return ANSWER_ELSEWHERE;
  // A harness permission.v2 is answered here in full: the card draws its preview, so it offers
  // every option the core left — and says why when the core withheld the allowing ones.
  const permission = decision.permissionV2;
  if (permission) return permission.approvalsWithheld;
  const question = decision.questionV2;
  if (question && (question.freeText !== null || question.options.some((o) => o.input))) {
    return ANSWER_ELSEWHERE;
  }
  // A question bound to a subject: its approvals are never among `options`.
  if (question?.subject && (question.approvalsWithheld || question.options.length > decision.options.length)) {
    // An approval request (SuperToolkit or access) has no card to open.
    if (question.approvalRequestId) return question.approvalsWithheld ?? APPROVAL_REQUEST_ELSEWHERE;
    return question.approvalsWithheld ?? ANSWER_ELSEWHERE;
  }
  const gate = decision.gateV2;
  if (gate?.variants?.length) return CHOOSE_ELSEWHERE;
  if (gate && (gate.approvalsWithheld !== null || gate.options.length > decision.options.length)) {
    return gate.approvalsWithheld ?? ANSWER_ELSEWHERE;
  }
  return null;
}

/**
 * How far a gate that needs more than one approval has got ("1 of 2 approvals. Waiting for 1
 * more."), worded by the core (`core::gate_quorum`); null for any other decision.
 */
export function quorumProgress(decision: CustomEventDecision): string | null {
  return decision.gateV2?.quorum?.progress ?? null;
}

/**
 * A card's machine checks, one plain line each ("build (CI) — passed"), worded by the core
 * (`core::gate_checks`): a card of overdue checks', or the checks a gate ran before it opened.
 */
export function checkLines(decision: CustomEventDecision): string[] {
  return (decision.checksWaiting?.checks ?? decision.gateV2?.checks ?? []).map((c) => c.line);
}

/**
 * The same checks whole, for what is drawn under each line: what the board said about a failed
 * one (`detail`) and its result's link (`url`, already through the core's `safe_url`).
 */
export function decisionChecks(
  decision: CustomEventDecision,
): NonNullable<CustomEventDecision["checksWaiting"]>["checks"] {
  return decision.checksWaiting?.checks ?? decision.gateV2?.checks ?? [];
}

/** "25 min", "3 h", "6 d" — the core's own words for a span (`core::gate_release`). */
function span(ms: number): string {
  const minutes = Math.floor(ms / 60_000);
  if (minutes < 60) return `${Math.max(1, minutes)} min`;
  const hours = Math.floor(minutes / 60);
  return hours < 48 ? `${hours} h` : `${Math.floor(hours / 24)} d`;
}

/**
 * The line an open gate shows when an approval would wait, at `nowMs`, or null when nothing would
 * hold it any more. The same words as `core::gate_release::release_line`, which the phones call.
 */
export function releaseLine(decision: CustomEventDecision, nowMs: number): string | null {
  const release = decision.gateV2?.release;
  if (!release) return null;
  const hold = release.holdForMinutes ? span(release.holdForMinutes * 60_000) : null;
  const at = release.notBefore ? Date.parse(release.notBefore) : Number.NaN;
  const notBefore = Number.isFinite(at) && at > nowMs ? span(at - nowMs) : null;
  if (notBefore && hold) return `If approved, it goes ahead in ${notBefore} at the earliest, and no sooner than ${hold} after the approval.`;
  if (notBefore) return `If approved, it goes ahead in ${notBefore} at the earliest.`;
  if (hold) return `If approved, it waits ${hold} before it goes ahead.`;
  return null;
}

/** Where a held approval is pulled back from: the desktop sends no pull-back. */
export const PULL_BACK_ELSEWHERE = "To pull it back, use your phone or the board.";

/**
 * The line a held receipt shows at `nowMs` (`core::gate_release::held_line`), with where to pull
 * it back; null for a receipt that is not held.
 */
export function heldLine(outcome: CustomEventOutcome, nowMs: number): string | null {
  const held = outcome.held;
  if (!held) return null;
  const at = Date.parse(held.heldUntil);
  const when = Number.isFinite(at) && at > nowMs ? `Goes ahead in ${span(at - nowMs)} unless pulled back.` : "Going ahead now.";
  return `${when} ${PULL_BACK_ELSEWHERE}`;
}

/**
 * Who confirms an answer this device sent: the agent's host for a harness permission.v2 (whose
 * outcome closes the card, `core::permission_v2::resolved_permissions`), the board for anything
 * else. A v1 permission keeps the line it always had, as on the phones.
 */
export function waitingLine(decision: CustomEventDecision): string {
  return decision.permissionV2 ? "Waiting for the agent to confirm" : "Waiting for the board to confirm";
}
