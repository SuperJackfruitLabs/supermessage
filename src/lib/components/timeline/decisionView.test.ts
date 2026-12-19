import { describe, expect, it } from "vitest";

import type { CustomEventDecision } from "$lib/ipc";
import {
  ANSWER_ELSEWHERE,
  APPROVAL_REQUEST_ELSEWHERE,
  CHOOSE_ELSEWHERE,
  RESUME_ELSEWHERE,
  answerElsewhere,
  asksForComment,
  answeredWhen,
  arrangeOptions,
  checkLines,
  decisionChoices,
  OVERRIDE_ELSEWHERE,
  optionCaption,
  optionRole,
  PULL_BACK_ELSEWHERE,
  heldLine,
  quorumProgress,
  receiptOutcome,
  releaseLine,
  waitingLine,
} from "./decisionView";

const opt = (id: string, label = id) => ({ id, label });

describe("optionRole", () => {
  it("is by id, case-insensitive", () => {
    expect(optionRole(opt("Reject"))).toBe("reject");
    expect(optionRole(opt("approve"))).toBe("approve");
    expect(optionRole(opt("request_changes"))).toBe("requestChanges");
    expect(optionRole(opt("decline"))).toBe("other");
  });
});

describe("arrangeOptions", () => {
  it("puts reject last", () => {
    const [reject, approve, changes] = [opt("reject"), opt("approve"), opt("request_changes")];
    expect(arrangeOptions([reject, approve, changes])).toEqual({
      primary: approve,
      secondaries: [changes],
      rejections: [reject],
    });
  });

  it("has no primary when every option is a reject", () => {
    const r = opt("reject");
    expect(arrangeOptions([r])).toEqual({ primary: null, secondaries: [], rejections: [r] });
  });
});

describe("receiptOutcome", () => {
  it("names the four outcomes", () => {
    expect(receiptOutcome(opt("approve"))).toBe("Approved by you");
    expect(receiptOutcome(opt("request_changes"))).toBe("Changes requested by you");
    expect(receiptOutcome(opt("reject"))).toBe("Rejected by you");
    expect(receiptOutcome(opt("Allow once", "Allow once"))).toBe("You chose “Allow once”");
  });
});

describe("answeredWhen", () => {
  it("says just now under a minute, then relative minutes and hours", () => {
    const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });
    expect(answeredWhen(0, 59_000)).toBe("just now");
    expect(answeredWhen(0, 120_000)).toBe(rtf.format(-2, "minute"));
    expect(answeredWhen(0, 3 * 3_600_000)).toBe(rtf.format(-3, "hour"));
  });
});

describe("answerElsewhere", () => {
  const base: CustomEventDecision = { prompt: "Ship it?", options: [opt("approve")], subject: "gate_1" };

  it("is null for a v1 gate and a permission request", () => {
    expect(answerElsewhere(base)).toBeNull();
    expect(answerElsewhere({ ...base, subject: null })).toBeNull();
  });

  it("points elsewhere for a follow-up and a question that takes text", () => {
    const delivery = { gateId: "gate_1", options: [], approvalsWithheld: null };
    expect(answerElsewhere({ ...base, options: [], subject: null, deliveryV2: delivery })).toBe(ANSWER_ELSEWHERE);
    expect(
      answerElsewhere({ ...base, subject: null, questionV2: { options: [], freeText: { maxLength: 2000 } } }),
    ).toBe(ANSWER_ELSEWHERE);
    const typed = { id: "other", label: "Other", input: { kind: "text" as const, label: "What?", required: true, maxLength: 500 } };
    expect(answerElsewhere({ ...base, subject: null, questionV2: { options: [typed], freeText: null } })).toBe(
      ANSWER_ELSEWHERE,
    );
    expect(
      answerElsewhere({ ...base, subject: null, questionV2: { options: [opt("run")], freeText: null } }),
    ).toBeNull();
  });

  it("answers a permission.v2 here in full, and says why when the core withheld its allow", () => {
    const allow = { id: "allow_once", label: "Allow once", meaning: "approve" as const, scope: "once" as const };
    const reject = { id: "reject_once", label: "Reject", meaning: "reject" as const, scope: "once" as const };
    const permission = {
      requestId: "acps_3f0c:12", title: "Run the migration", toolKind: "execute",
      options: [allow, reject], approvalsWithheld: null,
      subject: { binding: { id: "acps_3f0c:12", digest: "sha256:ab" }, schema: "harness-permission/v1", preview: [], expiresAt: null },
    };
    expect(answerElsewhere({ ...base, options: [opt("Reject")], subject: null, permissionV2: permission })).toBeNull();
    const withheld = { ...permission, options: [reject], approvalsWithheld: "Answer it in the console to allow it." };
    expect(answerElsewhere({ ...base, options: [opt("Reject")], subject: null, permissionV2: withheld })).toBe(
      "Answer it in the console to allow it.",
    );
  });

  it("points elsewhere for a question bound to a subject", () => {
    const approve = { id: "approve", label: "Approve" };
    const deny = { id: "deny", label: "Deny" };
    const strict = { options: [approve, deny], freeText: null, subject: { schema: "salaam-operation/v1" } };
    expect(answerElsewhere({ ...base, options: [opt("Deny")], subject: null, questionV2: strict })).toBe(
      ANSWER_ELSEWHERE,
    );
    const withheld = { ...strict, options: [deny], approvalsWithheld: "Open the card to approve it." };
    expect(answerElsewhere({ ...base, options: [opt("Deny")], subject: null, questionV2: withheld })).toBe(
      "Open the card to approve it.",
    );
  });

  it("sends a waiting card to a phone or the board", () => {
    const instruction = { kind: "text" as const, label: "What should the next attempt do?", required: true, maxLength: 2730 };
    const attention = {
      boardId: "brd_7c1f",
      cardId: "crd_6b40",
      waitId: "wait_0123456789abcdef",
      options: [{ id: "resume_here", label: "Resume here", input: instruction }, opt("archive")],
    };
    expect(answerElsewhere({ ...base, options: [], subject: null, attentionV2: attention })).toBe(RESUME_ELSEWHERE);
  });

  it("names who may allow a SuperToolkit approval request, with no card to open", () => {
    const allow = { id: "allow_once", label: "Allow once" };
    const deny = { id: "deny", label: "Deny" };
    const request = {
      options: [allow, deny],
      freeText: null,
      subject: { schema: "stk-capability/v1" },
      approvalRequestId: "apr_5d2e9c41",
    };
    expect(answerElsewhere({ ...base, options: [opt("Deny")], subject: null, questionV2: request })).toBe(
      APPROVAL_REQUEST_ELSEWHERE,
    );
    const withheld = { ...request, options: [deny], approvalsWithheld: "It can't be allowed from here." };
    expect(answerElsewhere({ ...base, options: [opt("Deny")], subject: null, questionV2: withheld })).toBe(
      "It can't be allowed from here.",
    );
  });

  it("treats an access request as a SuperToolkit approval request: deny here, grant on a phone", () => {
    const grant = { id: "allow_once", label: "Grant access" };
    const deny = { id: "deny", label: "Deny" };
    const request = {
      options: [grant, deny],
      freeText: null,
      subject: { schema: "access-request/v1" },
      approvalRequestId: "apr_0e7b3a9c51d24f68",
    };
    expect(answerElsewhere({ ...base, options: [opt("Deny")], subject: null, questionV2: request })).toBe(
      APPROVAL_REQUEST_ELSEWHERE,
    );
    const withheld = { ...request, options: [deny], approvalsWithheld: "It can't be allowed from here." };
    expect(answerElsewhere({ ...base, options: [opt("Deny")], subject: null, questionV2: withheld })).toBe(
      "It can't be allowed from here.",
    );
  });

  it("says why when a gate.v2's approvals were withheld", () => {
    const gate = { gateId: "gate_1", options: [opt("reject")], approvalsWithheld: "Open the card to approve it." };
    expect(answerElsewhere({ ...base, options: [opt("reject")], gateV2: gate })).toBe("Open the card to approve it.");
  });

  it("says where to choose when a gate offers versions", () => {
    const options = ["approve_manual", "approve_automatic", "request_changes", "reject"].map((id) => opt(id));
    const gate = { gateId: "gate_5d72", options, approvalsWithheld: null, variants: [{ id: "short" }] };
    const legacy = [opt("request_changes"), opt("reject")];
    expect(answerElsewhere({ ...base, options: legacy, gateV2: gate })).toBe(CHOOSE_ELSEWHERE);
  });
});

describe("quorumProgress", () => {
  const base: CustomEventDecision = { prompt: "Approve?", options: [opt("approve"), opt("reject")], subject: "gate_6e19" };

  it("is the core's line on a gate that needs more than one approval", () => {
    const quorum = { required: 2, progress: "1 of 2 approvals. Waiting for 1 more.", approvedByYou: false };
    const gate = { gateId: "gate_6e19", options: [opt("approve"), opt("reject")], approvalsWithheld: null, quorum };
    expect(quorumProgress({ ...base, gateV2: gate })).toBe("1 of 2 approvals. Waiting for 1 more.");
  });

  it("is nothing on any other decision", () => {
    expect(quorumProgress(base)).toBeNull();
    const gate = { gateId: "gate_1", options: [opt("approve")], approvalsWithheld: null };
    expect(quorumProgress({ ...base, gateV2: gate })).toBeNull();
  });

  it("leaves a reader who approved told why approve is gone", () => {
    const quorum = { required: 2, progress: "1 of 2 approvals. Waiting for 1 more.", approvedByYou: true };
    const note = "You approved. It passes once enough others approve too.";
    const gate = { gateId: "gate_6e19", options: [opt("reject")], approvalsWithheld: note, quorum };
    expect(answerElsewhere({ ...base, options: [opt("reject")], gateV2: gate })).toBe(note);
  });
});

describe("releaseLine and heldLine", () => {
  const MONDAY_9 = Date.parse("2026-11-16T09:00:00.000Z");
  const base: CustomEventDecision = { prompt: "Approve?", options: [opt("approve")], subject: "gate_6e19" };
  const gate = (release: { holdForMinutes: number | null; notBefore: string | null }) => ({
    ...base,
    gateV2: { gateId: "gate_6e19", options: [opt("approve")], approvalsWithheld: null, release },
  });

  it("says what would hold an approval, in the core's words", () => {
    expect(releaseLine(gate({ holdForMinutes: 30, notBefore: null }), 0)).toBe("If approved, it waits 30 min before it goes ahead.");
    const embargo = gate({ holdForMinutes: null, notBefore: "2026-11-16T09:00:00.000Z" });
    expect(releaseLine(embargo, MONDAY_9 - 3 * 86_400_000)).toBe("If approved, it goes ahead in 3 d at the earliest.");
    expect(releaseLine(embargo, MONDAY_9 + 60_000)).toBeNull();
    expect(releaseLine(gate({ holdForMinutes: 30, notBefore: "2026-11-16T09:00:00.000Z" }), MONDAY_9 - 5 * 3_600_000)).toBe(
      "If approved, it goes ahead in 5 h at the earliest, and no sooner than 30 min after the approval.",
    );
    expect(releaseLine(base, 0)).toBeNull();
  });

  it("says until when a held approval waits, and where to pull it back", () => {
    const outcome = { decision: "approve", decidedBy: "rakesh", summary: "Approved by rakesh", prompt: null };
    expect(heldLine(outcome, 0)).toBeNull();
    const held = { ...outcome, held: { gateId: "gate_6e19", heldUntil: "2026-11-16T09:00:00.000Z" } };
    expect(heldLine(held, MONDAY_9 - 25 * 60_000)).toBe(`Goes ahead in 25 min unless pulled back. ${PULL_BACK_ELSEWHERE}`);
    expect(heldLine(held, MONDAY_9 + 60_000)).toBe(`Going ahead now. ${PULL_BACK_ELSEWHERE}`);
  });
});

describe("machine checks", () => {
  const check = (name: string, status: "pending" | "passed" | "failed" | "overridden", overridable = false) => ({
    name,
    status,
    line: `${name} — ${status}`,
    overridable,
  });

  it("draws a gate's checks as the core's lines and sends nothing elsewhere for them", () => {
    const gate = { gateId: "gate_6e19", options: [opt("approve")], approvalsWithheld: null, checks: [check("build", "passed")] };
    const decision: CustomEventDecision = { prompt: "Approve?", options: [opt("approve")], subject: "gate_6e19", gateV2: gate };
    expect(checkLines(decision)).toEqual(["build — passed"]);
    expect(answerElsewhere(decision)).toBeNull();
  });

  it("says who overrides overdue checks, and where", () => {
    const waiting = (checks: ReturnType<typeof check>[]): CustomEventDecision => ({
      prompt: "Checks overdue on “Ship the release”",
      options: [],
      subject: null,
      checksWaiting: { boardId: "brd_7c1f", cardId: "crd_8a40", stageKey: "review", checks, overrideNote: "" },
    });
    const open = waiting([check("build", "passed"), check("quality", "pending", true)]);
    expect(checkLines(open)).toEqual(["build — passed", "quality — pending"]);
    expect(answerElsewhere(open)).toBe(OVERRIDE_ELSEWHERE);
    expect(answerElsewhere(waiting([check("quality", "overridden")]))).toBeNull();
  });

  it("is nothing on a decision without checks", () => {
    expect(checkLines({ prompt: "Approve?", options: [opt("approve")], subject: "gate_1" })).toEqual([]);
  });
});

describe("a permission.v2 on the desktop", () => {
  const allowOnce = { id: "allow_once", label: "Allow once", meaning: "approve" as const, scope: "once" as const };
  const allowAlways = { id: "allow_always", label: "Allow always", meaning: "approve" as const, scope: "always" as const };
  const rejectOnce = { id: "reject_once", label: "Reject", meaning: "reject" as const, scope: "once" as const };
  const rejectAlways = { id: "reject_always", label: "Reject always", meaning: "reject" as const, scope: "always" as const };
  const permission = {
    requestId: "acps_3f0c:12", title: "Run the migration", toolKind: "execute",
    options: [allowOnce, allowAlways, rejectOnce, rejectAlways], approvalsWithheld: null,
    subject: { binding: { id: "acps_3f0c:12", digest: "sha256:ab" }, schema: "harness-permission/v1", preview: [], expiresAt: null },
  };
  const decision: CustomEventDecision = {
    prompt: "Allow Run the migration?", subject: null, options: [opt("Reject")], permissionV2: permission,
  };

  it("offers the request's own options, not the plain-reply ones", () => {
    expect(decisionChoices(decision).map((o) => o.id)).toEqual(["allow_once", "allow_always", "reject_once", "reject_always"]);
    expect(decisionChoices({ ...decision, permissionV2: undefined })).toEqual([opt("Reject")]);
  });

  it("lays out by meaning: an allow leads, rejections last", () => {
    const arranged = arrangeOptions(decisionChoices(decision));
    expect(arranged.primary?.id).toBe("allow_once");
    expect(arranged.secondaries.map((o) => o.id)).toEqual(["allow_always"]);
    expect(arranged.rejections.map((o) => o.id)).toEqual(["reject_once", "reject_always"]);
  });

  it("captions each option's reach and who may take it", () => {
    expect(optionCaption(allowOnce)).toBe("Once");
    expect(optionCaption(allowAlways)).toBe("Always");
    expect(optionCaption({ ...allowOnce, scope: "run" as const })).toBe("For this run");
    expect(optionCaption({ ...allowOnce, requires: "workspaceAdmin" as const })).toBe("Once · Admins only");
    expect(optionCaption(opt("Reject"))).toBeNull();
  });

  it("says the answer in the room receipt's words", () => {
    expect(receiptOutcome(allowOnce)).toBe("Allowed once by you");
    expect(receiptOutcome(allowAlways)).toBe("Allowed always by you");
    expect(receiptOutcome({ ...allowOnce, scope: "run" as const })).toBe("Allowed for this run by you");
    expect(receiptOutcome(rejectOnce)).toBe("Rejected by you");
    expect(receiptOutcome(rejectAlways)).toBe("Rejected always by you");
  });

  it("is confirmed by the agent's host; anything else, a v1 permission and a question included, by the board", () => {
    expect(waitingLine(decision)).toBe("Waiting for the agent to confirm");
    expect(waitingLine({ ...decision, subject: "gate_1", permissionV2: undefined })).toBe("Waiting for the board to confirm");
    expect(waitingLine({ ...decision, permissionV2: undefined })).toBe("Waiting for the board to confirm");
    const question = { options: [], freeText: null };
    expect(waitingLine({ ...decision, permissionV2: undefined, questionV2: question })).toBe("Waiting for the board to confirm");
  });

  it("never leads with a neutral choice, and leads with nothing when nothing approves", () => {
    const defer = { id: "later", label: "Later", meaning: "defer" as const };
    const arranged = arrangeOptions([defer, allowAlways, rejectOnce]);
    expect(arranged.primary?.id).toBe("allow_always");
    expect(arranged.secondaries.map((o) => o.id)).toEqual(["later"]);
    const none = arrangeOptions([defer, rejectOnce]);
    expect(none.primary).toBeNull();
    expect(none.secondaries.map((o) => o.id)).toEqual(["later"]);
  });

  it("never asks for a comment its answer cannot carry", () => {
    const revise = { id: "revise", label: "Revise", meaning: "revise" as const };
    expect(asksForComment(decision, revise)).toBe(false);
    const gate: CustomEventDecision = { prompt: "Ship?", subject: "gate_1", options: [opt("request_changes")] };
    expect(asksForComment(gate, opt("request_changes"))).toBe(true);
    expect(asksForComment(gate, opt("approve"))).toBe(false);
  });
});
