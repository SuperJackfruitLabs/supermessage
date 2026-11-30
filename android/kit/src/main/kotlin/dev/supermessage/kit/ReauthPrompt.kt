package dev.supermessage.kit

import uniffi.supermessage_ffi.ConnectionState
import uniffi.supermessage_ffi.ReauthOutcome

/**
 * The homeserver refused this OAuth session and it waits for the reader to sign in again
 * (`core::auth::oauth::spawn_expiry_watch`). iOS's `ReauthPrompt`, word for word.
 *
 * Nothing is signed out while it waits: the rooms, the keys and the history stay on the device,
 * and only talking to the homeserver has stopped. The core decides whether signing in again keeps
 * this device, and says so in the connection's `signed_out` state; this only words it.
 *
 * [keepsDevice]: whether signing in again keeps this device, its keys and the history it can
 * read. When false the homeserver removed the device, and signing in again makes a new one.
 * [problem]: what went wrong with the last attempt, when something did.
 */
data class ReauthPrompt(val keepsDevice: Boolean, val problem: String? = null) {
    val title: String get() = "Sign in again"

    val message: String
        get() = if (keepsDevice) {
            "Your homeserver ended this session. Sign in again to keep reading and sending. " +
                "Your messages and this device's keys stay as they are."
        } else {
            "Your homeserver removed this device. Sign in again to continue as a new device. " +
                "To read earlier encrypted messages there, you'll need your recovery key."
        }

    companion object {
        /**
         * The prompt [connection] asks for, or `null` when it asks for none. A password session
         * never asks: only an OAuth session is watched.
         */
        fun from(connection: ConnectionState): ReauthPrompt? =
            if (connection.state == "signed_out") ReauthPrompt(keepsDevice = connection.message != "new_device") else null

        /**
         * What is still to ask once signing in again ended with [outcome]: nothing, or, when the
         * device had been removed after all, one more sign-in for a new device.
         */
        fun after(outcome: ReauthOutcome): ReauthPrompt? = when (outcome) {
            ReauthOutcome.KEPT_DEVICE, ReauthOutcome.NEW_DEVICE -> null
            ReauthOutcome.DEVICE_REMOVED -> ReauthPrompt(
                keepsDevice = false,
                problem = "This device had been removed after all. Sign in once more to continue as a new device.",
            )
        }
    }
}
