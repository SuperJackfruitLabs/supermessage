// "Sign in again": what the app asks when the homeserver refuses an OAuth
// session (`core::auth::oauth::spawn_expiry_watch`), instead of signing out.
//
// Nothing is signed out while it waits: the rooms, the keys and the history
// stay on the device, and only talking to the homeserver has stopped. The
// core decides whether signing in again keeps this device, and says so in the
// connection's `signed_out` state; this only words it. iOS's and Android's
// `ReauthPrompt`, word for word.

import type { ConnectionPayload, ReauthOutcome } from "$lib/ipc";

export interface ReauthPrompt {
  /**
   * Whether signing in again keeps this device, its keys and the history it
   * can read. When false the homeserver removed the device, and signing in
   * again makes a new one.
   */
  keepsDevice: boolean;
  /** What went wrong with the last attempt, when something did. */
  problem: string | null;
}

/**
 * The prompt `payload` asks for, or `null` when it asks for none. A password
 * session never asks: only an OAuth session is watched.
 */
export function reauthFrom(payload: ConnectionPayload): ReauthPrompt | null {
  if (payload.state !== "signed_out") return null;
  return { keepsDevice: payload.message !== "new_device", problem: null };
}

export function reauthMessage(prompt: ReauthPrompt): string {
  return prompt.keepsDevice
    ? "Your homeserver ended this session. Sign in again to keep reading and sending. " +
        "Your messages and this device's keys stay as they are."
    : "Your homeserver removed this device. Sign in again to continue as a new device. " +
        "To read earlier encrypted messages there, you'll need your recovery key.";
}

/**
 * What is still to ask once signing in again ended with `outcome`: nothing,
 * or, when the device had been removed after all, one more sign-in for a new
 * device.
 */
export function reauthAfter(outcome: ReauthOutcome): ReauthPrompt | null {
  switch (outcome) {
    case "keptDevice":
    case "newDevice":
      return null;
    case "deviceRemoved":
      return {
        keepsDevice: false,
        problem: "This device had been removed after all. Sign in once more to continue as a new device.",
      };
  }
}
