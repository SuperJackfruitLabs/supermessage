import { describe, expect, it } from "vitest";
import { reauthAfter, reauthFrom, reauthMessage } from "./reauth";

describe("signing in again after the homeserver refused the session", () => {
  it("asks, keeping the device when the core says so", () => {
    expect(reauthFrom({ state: "signed_out", message: "keeps_device" })).toEqual({
      keepsDevice: true,
      problem: null,
    });
    expect(reauthFrom({ state: "signed_out", message: "new_device" })).toEqual({
      keepsDevice: false,
      problem: null,
    });
  });

  it("asks nothing for any other connection state", () => {
    for (const state of ["live", "offline", "error", "syncing"] as const) {
      expect(reauthFrom({ state, message: null })).toBeNull();
    }
  });

  it("tells a new device it needs the recovery key, and a kept one that nothing changes", () => {
    expect(reauthMessage({ keepsDevice: false, problem: null })).toContain("recovery key");
    expect(reauthMessage({ keepsDevice: true, problem: null })).not.toContain("recovery key");
    expect(reauthMessage({ keepsDevice: true, problem: null })).toContain("stay");
  });

  it("ends the prompt, unless the device turned out to be gone", () => {
    expect(reauthAfter("keptDevice")).toBeNull();
    expect(reauthAfter("newDevice")).toBeNull();
    expect(reauthAfter("deviceRemoved")).toMatchObject({ keepsDevice: false });
    expect(reauthAfter("deviceRemoved")?.problem).toBeTruthy();
  });
});
