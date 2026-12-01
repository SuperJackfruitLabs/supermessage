import { beforeEach, describe, expect, it, vi } from "vitest";

// Only the webview boundary is mocked: exercise the routing and actual IPC
// wrapper together, without sending a real message to a Matrix room.
const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

import { answerDecision, sendDecisionReply } from "./decisionReply";

const gate = {
  subject: "gate_4e8b",
  prompt: "Promote build 214?",
  options: [
    { id: "approve", label: "Approve" },
    { id: "request_changes", label: "Request changes" },
    { id: "reject", label: "Reject" },
  ],
};

beforeEach(() => { invoke.mockReset(); invoke.mockResolvedValue(undefined); });

describe("dispatch-card answers", () => {
  it.each(["approve", "request_changes", "reject"])("sends gate %s with its subject and Matrix event reference", async (optionId) => {
    await sendDecisionReply("!room:example.org", "$gate-event", gate, optionId);
    expect(invoke.mock.calls).toEqual([["send_gate_decision", {
      roomId: "!room:example.org", gateId: "gate_4e8b", optionId,
      comment: null, inReplyTo: "$gate-event", prompt: "Promote build 214?",
    }]]);
  });

  it("a permission answer goes through send_permission_answer", async () => {
    await sendDecisionReply("!room:example.org", "$permission-event", {
      subject: null, prompt: "Allow this tool?", options: [{ id: "Allow once", label: "Allow once" }],
    }, "Allow once");
    expect(invoke.mock.calls).toEqual([["send_permission_answer", {
      roomId: "!room:example.org", optionId: "Allow once",
    }]]);
    expect(invoke.mock.calls.some(([name]) => name === "send_message")).toBe(false);
  });

  const permissionV2 = {
    requestId: "acps_3f0c:12", title: "Run the migration", toolKind: "execute",
    options: [
      { id: "allow_once", label: "Allow once", meaning: "approve" as const, needsComment: false, scope: "once" as const },
      { id: "reject_once", label: "Reject", meaning: "reject" as const, needsComment: false, scope: "once" as const },
    ],
    subject: {
      binding: { id: "acps_3f0c:12", digest: "sha256:ab" }, schema: "harness-permission/v1",
      preview: [{ type: "field" as const, label: "Tool", value: "Run the migration" }], expiresAt: null,
    },
    approvalsWithheld: null,
  };
  const boundPermission = {
    subject: null, prompt: "Allow Run the migration?", options: [{ id: "Reject", label: "Reject" }], permissionV2,
  };

  it("a permission.v2 answer is bound to the request and references its message", async () => {
    await sendDecisionReply("!room:example.org", "$permission-event", boundPermission, "allow_once");
    expect(invoke.mock.calls).toEqual([["send_permission_answer_v2", {
      roomId: "!room:example.org", permission: permissionV2, optionId: "allow_once", inReplyTo: "$permission-event",
    }]]);
  });

  it("refuses an unconfirmed permission.v2 without falling back to a typed reply", async () => {
    await expect(sendDecisionReply("!room:example.org", null, boundPermission, "reject_once")).rejects.toThrow("event");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("refuses an unconfirmed gate without sending a plain-text substitute", async () => {
    await expect(sendDecisionReply("!room:example.org", null, gate, "approve")).rejects.toThrow("event");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("propagates gate-send failures without retrying as ordinary text", async () => {
    invoke.mockRejectedValueOnce(new Error("room changed"));
    await expect(sendDecisionReply("!room:example.org", "$gate-event", gate, "approve")).rejects.toThrow("room changed");
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke.mock.calls[0][0]).toBe("send_gate_decision");
  });
});

describe("answerDecision", () => {
  it("a refused permission answer reports false", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    invoke.mockRejectedValueOnce({ kind: "network", message: "" });
    const permission = { subject: null, prompt: "Allow?", options: [{ id: "Allow once", label: "Allow once" }] };
    await expect(answerDecision("!room:example.org", "$p", permission, "Allow once")).resolves.toBe(false);
    expect(invoke.mock.calls[0][0]).toBe("send_permission_answer");
    log.mockRestore();
  });

  it("answerDecisionReportsSuccess", async () => {
    await expect(answerDecision("!room:example.org", "$gate-event", gate, "approve")).resolves.toBe(true);
  });

  it("answerDecisionReportsFailure", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    invoke.mockRejectedValueOnce(new Error("offline"));
    await expect(answerDecision("!room:example.org", "$gate-event", gate, "approve")).resolves.toBe(false);
    expect(log).toHaveBeenCalledTimes(1);
    log.mockRestore();
  });

  it("answerDecision passes the comment and reports failure", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    await expect(
      answerDecision("!room:example.org", "$gate-event", gate, "request_changes", "tests fail"),
    ).resolves.toBe(true);
    expect(invoke.mock.calls).toEqual([["send_gate_decision", {
      roomId: "!room:example.org", gateId: "gate_4e8b", optionId: "request_changes",
      comment: "tests fail", inReplyTo: "$gate-event", prompt: "Promote build 214?",
    }]]);
    invoke.mockRejectedValueOnce({ kind: "network", message: "" });
    await expect(
      answerDecision("!room:example.org", "$gate-event", gate, "request_changes", "tests fail"),
    ).resolves.toBe(false);
    log.mockRestore();
  });

  it("ignores the comment for a permission request", async () => {
    await sendDecisionReply("!room:example.org", "$p", {
      subject: null, prompt: "Allow?", options: [{ id: "Allow once", label: "Allow once" }],
    }, "Allow once", "ignored");
    expect(invoke.mock.calls).toEqual([["send_permission_answer", {
      roomId: "!room:example.org", optionId: "Allow once",
    }]]);
  });
});
