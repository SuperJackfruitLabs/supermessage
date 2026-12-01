package dev.supermessage.kit.notify

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.async
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.supermessage_core.GateV2Decision
import uniffi.supermessage_core.NotificationAnswer
import uniffi.supermessage_core.PermissionAnswersV2

/**
 * The three core calls an answer from a notification needs
 * (`NotificationAnswerer.swift:19-84`). Implemented by `CoreClient`.
 */
interface NotificationAnswering {
    /** Picks up the stored session **without sync**; false when there is none. */
    suspend fun restoreSessionQuietly(): Boolean

    suspend fun sendPermissionAnswer(roomId: String, optionId: String)

    suspend fun sendGateDecisionTo(
        roomId: String,
        gateId: String,
        optionId: String,
        comment: String?,
        inReplyTo: String,
        prompt: String,
    )

    /**
     * A gate.v2's decision.v2 — a notification's `NotificationAnswer.GateV2`,
     * whose [gate] the core rebuilt from what the notification carried. A
     * double that predates it refuses, so the answer reads as not sent.
     */
    suspend fun sendGateDecisionV2To(
        roomId: String,
        gate: GateV2Decision,
        optionId: String,
        comment: String?,
        inReplyTo: String,
    ): Unit = throw UnsupportedOperationException("gate.v2 answers are not supported here")

    /**
     * A harness permission.v2's bound reject — a notification's
     * `NotificationAnswer.PermissionRejectV2`, referencing [inReplyTo], the
     * prose message that asked. Never an allow. A double that predates it
     * refuses, so the answer reads as not sent.
     */
    suspend fun sendPermissionRejectV2To(
        roomId: String,
        answers: PermissionAnswersV2,
        inReplyTo: String,
    ): Unit = throw UnsupportedOperationException("permission.v2 rejects are not supported here")
}

/**
 * Sends an answer straight to its room, with no room open: restore the stored
 * session without sync, then send. A missing session means "not sent".
 *
 * The core call cannot be cancelled, so the wait for it is bounded and the
 * work is not: it runs in [scope] (outside the caller's job) and the caller
 * stops waiting after the budget ("Not a task group", `:55-58`). Cancelling
 * the wait does not cancel the work.
 */
object NotificationAnswerer {
    /** True only when the homeserver accepted the answer inside [budgetMs]. */
    suspend fun send(
        answer: NotificationAnswer,
        client: NotificationAnswering,
        budgetMs: Long,
        scope: CoroutineScope,
    ): Boolean {
        val work = start(answer, client, scope)
        return withTimeoutOrNull(budgetMs) { work.await() } ?: false
    }

    /**
     * Starts the answer in [scope] and hands back the work itself, for a
     * caller that must tell "not sent" from "not finished yet": a send that
     * outruns the caller's wait may still land, so it must not be reported
     * as failed until [Deferred.await] says so.
     */
    fun start(answer: NotificationAnswer, client: NotificationAnswering, scope: CoroutineScope): Deferred<Boolean> =
        scope.async { attempt(answer, client) }

    private suspend fun attempt(answer: NotificationAnswer, client: NotificationAnswering): Boolean {
        return try {
            if (!client.restoreSessionQuietly()) {
                false
            } else {
                when (answer) {
                    is NotificationAnswer.Permission ->
                        client.sendPermissionAnswer(answer.roomId, answer.optionId)
                    is NotificationAnswer.Gate -> client.sendGateDecisionTo(
                        roomId = answer.roomId,
                        gateId = answer.gateId,
                        optionId = answer.optionId,
                        comment = answer.comment,
                        inReplyTo = answer.gateEventId,
                        prompt = answer.prompt,
                    )
                    is NotificationAnswer.GateV2 -> client.sendGateDecisionV2To(
                        roomId = answer.roomId,
                        gate = answer.gate,
                        optionId = answer.optionId,
                        comment = answer.comment,
                        inReplyTo = answer.gateEventId,
                    )
                    is NotificationAnswer.PermissionRejectV2 -> client.sendPermissionRejectV2To(
                        roomId = answer.roomId,
                        answers = answer.answers,
                        inReplyTo = answer.permissionEventId,
                    )
                }
                true
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            false
        }
    }
}
