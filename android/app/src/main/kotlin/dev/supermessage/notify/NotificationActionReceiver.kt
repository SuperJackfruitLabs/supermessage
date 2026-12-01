package dev.supermessage.notify

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.RemoteInput
import dev.supermessage.AppCore
import dev.supermessage.kit.CoreClient
import dev.supermessage.kit.notify.NotificationAnswering
import dev.supermessage.kit.notify.NotificationAnswerer
import android.os.SystemClock
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.supermessage_ffi.CoreInterface
import uniffi.supermessage_core.NotificationAnswer
import uniffi.supermessage_core.NotificationResponse
import dev.supermessage.kit.widgets.DecisionAnswersUnderWay
import uniffi.supermessage_ffi.answerFailedNotification
import uniffi.supermessage_ffi.notificationResponse

/**
 * Runs an answer from a notification's button, with no Activity
 * (`AppDelegate.swift:172-180`).
 *
 * - **Off the main thread.** `onReceive` only hands the work to
 *   [AppCore.scope] and keeps the receiver alive with `goAsync()`, whose
 *   limit is 10 s; the answer's budget is [BUDGET_MS], inside it.
 * - **The core decodes the action** (`notificationResponse`), including
 *   "Request changes" with typed text. Anything that cannot be answered
 *   exactly as labelled comes back as `Open`.
 * - **Never another account's.** The account the note was made for rides in
 *   its extras. It must equal the signed-in account, and an unknown account
 *   counts as no match: nothing is sent.
 * - **Cannot start an Activity** (Android 12+ trampoline restriction), so an
 *   `Open` decided here re-posts the note unchanged, for the reader to tap.
 * - The notification is withdrawn at once, as a RemoteInput requires.
 * - **Once per note.** A second delivery for a note whose answer is under way
 *   (a quick double tap, a repeated broadcast) is dropped, so nothing is sent
 *   twice.
 * - **The budget counts from the broadcast**, not from the send: building a
 *   cold core happens inside it. A send that outruns it may still land, so
 *   the reader is told "wasn't sent" only once it has definitely failed, and
 *   only while the note's account is still signed in.
 * - **One answer per decision, across surfaces.** While a widget's answer to
 *   the same decision is under way, this sends nothing
 *   ([DecisionAnswersUnderWay]); once this answer lands, the widgets mark the
 *   decision sent (the core's `mark_answered`, [AppCore.widgetsAnswered]), so
 *   they no longer offer it.
 */
class NotificationActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val receivedAt = SystemClock.elapsedRealtime()
        val pending = goAsync()
        val job = handle(context.applicationContext, intent, receivedAt = receivedAt)
        job.invokeOnCompletion { pending?.finish() }
    }

    internal fun handle(
        context: Context,
        intent: Intent,
        scope: CoroutineScope = AppCore.scope,
        budgetMs: Long = BUDGET_MS,
        clock: () -> Long = SystemClock::elapsedRealtime,
        receivedAt: Long = clock(),
        core: () -> CoreInterface = { AppCore.core(context) },
        answered: suspend (roomId: String, eventId: String, optionId: String) -> Unit =
            { room, event, option -> AppCore.widgetsAnswered(context, room, event, option) },
    ): Job = scope.launch {
        val tag = intent.getStringExtra(AndroidPoster.EXTRA_TAG)
        // A repeat of a note whose answer is under way is dropped.
        if (tag != null && !inFlight.add(tag)) return@launch
        var releasedLater = false
        try {
            releasedLater = run(context, intent, scope, deadline = receivedAt + budgetMs, clock, core, answered) {
                if (tag != null) inFlight.remove(tag)
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // Nothing more can be done from a receiver.
        } finally {
            if (!releasedLater && tag != null) inFlight.remove(tag)
        }
    }

    /** True when the answer is still under way, and [release] will run when it ends. */
    private suspend fun run(
        context: Context,
        intent: Intent,
        scope: CoroutineScope,
        deadline: Long,
        clock: () -> Long,
        core: () -> CoreInterface,
        answered: suspend (roomId: String, eventId: String, optionId: String) -> Unit,
        release: () -> Unit,
    ): Boolean {
        val tag = intent.getStringExtra(AndroidPoster.EXTRA_TAG)
        if (tag != null) NotificationManagerCompat.from(context).cancel(tag, AndroidPoster.NOTIFICATION_ID)
        val info = intent.getBundleExtra(AndroidPoster.EXTRA_USER_INFO) ?: return false
        val userInfo = info.keySet().mapNotNull { k -> info.getString(k)?.let { k to it } }.toMap()
        val typed = RemoteInput.getResultsFromIntent(intent)?.getCharSequence(AndroidPoster.KEY_TEXT)?.toString()
        val account = intent.getStringExtra(AndroidPoster.EXTRA_ACCOUNT)
        val poster = AndroidPoster(context, accountId = account)
        when (val response = notificationResponse(intent.getStringExtra(AndroidPoster.EXTRA_ACTION_ID) ?: "", userInfo, typed)) {
            is NotificationResponse.Answer -> {
                val decision = decisionOf(response.answer, userInfo)
                // A widget is answering this decision right now: a second answer is not sent.
                if (decision != null && !DecisionAnswersUnderWay.claim(decision.roomId, decision.eventId)) return false
                var handedOn = false
                try {
                    // The core is built inside the work, so a cold start is inside the budget too.
                    val client = LazyCoreAnswering(core)
                    val guarded = AccountScopedAnswering(client, account) { client.account().userId }
                    val work = NotificationAnswerer.start(response.answer, guarded, scope)
                    val left = deadline - clock()
                    val sent = if (left > 0) withTimeoutOrNull(left) { work.await() } else null
                    val failed = answerFailedNotification(roomOf(response))
                    // Another account's note is dropped without a word; and once
                    // its account has signed out (sign-out withdrew everything),
                    // nothing goes up for it.
                    suspend fun tell() {
                        if (!guarded.refusedOtherAccount && stillSignedInAs(client, account)) poster.postFailure(failed)
                    }
                    // Landed: the widgets stop offering it. Their failure is theirs alone.
                    suspend fun landed() {
                        if (decision == null) return
                        try {
                            answered(decision.roomId, decision.eventId, decision.optionId)
                        } catch (e: CancellationException) {
                            throw e
                        } catch (e: Exception) {
                        }
                    }
                    when (sent) {
                        false -> tell()
                        true -> landed()
                        null -> {
                            // Still under way, and it may yet land: say so only if it fails.
                            handedOn = true
                            scope.launch {
                                try {
                                    if (work.await()) landed() else tell()
                                } finally {
                                    decision?.let { DecisionAnswersUnderWay.release(it.roomId, it.eventId) }
                                    release()
                                }
                            }
                            return true
                        }
                    }
                } finally {
                    if (!handedOn) decision?.let { DecisionAnswersUnderWay.release(it.roomId, it.eventId) }
                }
            }
            is NotificationResponse.Open -> AndroidPoster.noteFromExtras(intent)?.let { poster.postAgain(it) }
            NotificationResponse.Ignore -> Unit
        }
        return false
    }

    /** Which decision an answer is to, as the widgets' snapshot keys it; null when the note did not carry its event. */
    private fun decisionOf(answer: NotificationAnswer, userInfo: Map<String, String>): Decision? = when (answer) {
        is NotificationAnswer.Permission -> userInfo[KEY_EVENT_ID]?.let { Decision(answer.roomId, it, answer.optionId) }
        is NotificationAnswer.Gate -> Decision(answer.roomId, answer.gateEventId, answer.optionId)
        is NotificationAnswer.GateV2 -> Decision(answer.roomId, answer.gateEventId, answer.optionId)
        // The widgets name an answer by the decision's own options, and a permission.v2's
        // widget decision has none (it only opens), so its line would read the raw id
        // ("Sent: reject_once"). The label is what the reader pressed: "Sent: Reject".
        is NotificationAnswer.PermissionRejectV2 ->
            Decision(answer.roomId, answer.permissionEventId, answer.answers.rejectLabel)
    }

    private data class Decision(val roomId: String, val eventId: String, val optionId: String)

    private fun roomOf(response: NotificationResponse.Answer): String = when (val a = response.answer) {
        is uniffi.supermessage_core.NotificationAnswer.Permission -> a.roomId
        is uniffi.supermessage_core.NotificationAnswer.Gate -> a.roomId
        is uniffi.supermessage_core.NotificationAnswer.GateV2 -> a.roomId
        is uniffi.supermessage_core.NotificationAnswer.PermissionRejectV2 -> a.roomId
    }

    companion object {
        /**
         * Inside `goAsync()`'s 10 s, counted from `onReceive`; not iOS's 15 s,
         * which is half its system's 30 s.
         */
        const val BUDGET_MS = 9_000L

        /** `notification_policy::KEY_EVENT_ID`: the user-info key the core puts the event under. */
        private const val KEY_EVENT_ID = "sm.eventId"

        /** The tags of notes whose answer is under way, process-wide. */
        private val inFlight: MutableSet<String> = ConcurrentHashMap.newKeySet()
    }
}

/** The account [account] is the one signed in, still; anything unknown is no. */
internal suspend fun stillSignedInAs(client: LazyCoreAnswering, account: String?): Boolean = try {
    account != null && client.restoreSessionQuietly() && client.account().userId == account
} catch (e: CancellationException) {
    throw e
} catch (e: Exception) {
    false
}

/**
 * The answering calls on the process's one core, which is fetched (built, in
 * a cold process) on the first call, inside the answer's own work and off
 * every cooperative thread.
 */
internal class LazyCoreAnswering(private val core: () -> CoreInterface) : NotificationAnswering {
    @Volatile
    private var client: CoreClient? = null

    private suspend fun client(): CoreClient =
        client ?: withContext(Dispatchers.IO) { CoreClient(core()) }.also { client = it }

    suspend fun account() = client().account()

    override suspend fun restoreSessionQuietly(): Boolean = client().restoreSessionQuietly()

    override suspend fun sendPermissionAnswer(roomId: String, optionId: String) =
        client().sendPermissionAnswer(roomId, optionId)

    override suspend fun sendGateDecisionTo(
        roomId: String,
        gateId: String,
        optionId: String,
        comment: String?,
        inReplyTo: String,
        prompt: String,
    ) = client().sendGateDecisionTo(roomId, gateId, optionId, comment, inReplyTo, prompt)

    override suspend fun sendGateDecisionV2To(
        roomId: String,
        gate: uniffi.supermessage_core.GateV2Decision,
        optionId: String,
        comment: String?,
        inReplyTo: String,
    ) = client().sendGateDecisionV2To(roomId, gate, optionId, comment, inReplyTo)

    override suspend fun sendPermissionRejectV2To(
        roomId: String,
        answers: uniffi.supermessage_core.PermissionAnswersV2,
        inReplyTo: String,
    ) = client().sendPermissionRejectV2To(roomId, answers, inReplyTo)
}

/**
 * Restores only when the signed-in account is the one the notification was
 * made for. An answer from account A's notification must never act on B.
 * [expected] null (the feed had not recorded it yet) is no match.
 */
internal class AccountScopedAnswering(
    private val inner: NotificationAnswering,
    private val expected: String?,
    private val signedIn: suspend () -> String?,
) : NotificationAnswering by inner {
    @Volatile
    var refusedOtherAccount = false
        private set

    override suspend fun restoreSessionQuietly(): Boolean {
        if (expected == null) return false
        if (!inner.restoreSessionQuietly()) return false
        val me = try {
            signedIn()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            null
        }
        if (me != expected) {
            refusedOtherAccount = me != null
            return false
        }
        return true
    }
}
