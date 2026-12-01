package dev.supermessage

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.expandVertically
import androidx.compose.animation.scaleIn
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.hapticfeedback.HapticFeedback
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import java.time.Instant
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import uniffi.supermessage_core.AttentionV2Decision
import uniffi.supermessage_core.CustomEventDecision
import uniffi.supermessage_core.CustomEventDecisionOption
import uniffi.supermessage_core.CustomEventField
import uniffi.supermessage_core.CustomEventOutcome
import uniffi.supermessage_core.CustomEventView
import uniffi.supermessage_core.GateOptionV2
import uniffi.supermessage_core.GatePreviewBlock
import uniffi.supermessage_core.GateV2Decision
import uniffi.supermessage_core.GateVariantV2
import uniffi.supermessage_core.OptionInput
import uniffi.supermessage_core.OptionInputKind
import uniffi.supermessage_core.OptionRequires
import uniffi.supermessage_core.OptionScope
import uniffi.supermessage_core.PermissionV2Decision
import uniffi.supermessage_core.QuestionV2Decision
import uniffi.supermessage_ffi.decisionDeadlineLine
import uniffi.supermessage_ffi.gateReleaseLine
import uniffi.supermessage_ffi.gateHeldLine
import uniffi.supermessage_core.GateHold
import uniffi.supermessage_core.ChecksWaitingDecision
import uniffi.supermessage_core.GateCheck
import uniffi.supermessage_core.CheckStatus

/**
 * A suite event — a Superpipeline card or run, a permission request, station
 * status. `view` is the whole fallback-chain decision from
 * `core::custom_events::resolve_custom_event`: this renders its three states
 * and never makes the choice itself. Every field on it is **text**, bounded
 * and validated on the Rust side before it crossed, and nothing read out of
 * a payload may be rendered as anything but text. Mirrors
 * `apple/Supermessage/Timeline/DecisionCard.swift`.
 *
 * **D7, quiet metadata.** The header is the [label] alone; [eventType] is
 * spoken (`"$label, $eventType"`, as iOS does) and never drawn. That removes
 * the render-time right-to-left guard the old header needed: a crafted type
 * can no longer reorder anything on screen, because it is not on screen.
 *
 * **Answered on this device** lives in [answers], keyed by [answerKey] (the
 * event id), *not* in the row. The timeline recycles rows, and a row that
 * remembered its own answer forgot it on the way back into view and offered
 * the buttons again, so a second answer could go out before the board's
 * receipt. The same holder carries the in-flight send, so a row scrolled away
 * mid-send is not re-armed either. A card used on its own gets a holder of its
 * own.
 *
 * The `when` below has **no `else` branch**. Kotlin enforces exhaustiveness
 * over a sealed class, so a fourth `CustomEventView` variant this build has
 * never seen is a compile error here rather than a blank card.
 */
@Composable
fun DecisionCard(
    view: CustomEventView,
    label: String,
    eventType: String,
    senderName: String,
    modifier: Modifier = Modifier,
    answers: DecisionAnswers? = null,
    answerKey: String = "",
    detailsOpenInitially: Boolean = false,
    onDecide: (suspend (GateAnswer) -> Boolean)? = null,
) {
    when (view) {
        is CustomEventView.Rendered ->
            RenderedCard(
                label = label,
                eventType = eventType,
                senderName = senderName,
                fields = view.fields,
                reasoning = view.reasoning,
                newerVersion = view.newerVersion,
                decision = view.decision,
                link = view.link,
                outcome = view.outcome,
                answers = answers ?: rememberDecisionAnswers(),
                answerKey = answerKey,
                detailsOpenInitially = detailsOpenInitially,
                modifier = modifier,
                onDecide = onDecide,
            )

        // A type nothing here can render, but which carried a plain-text
        // `body` fallback, as Matrix convention asks. Show what it said.
        is CustomEventView.FallbackBody ->
            Text(
                view.text,
                style = MaterialTheme.typography.bodyMedium,
                modifier = modifier
                    .fillMaxWidth()
                    .padding(vertical = 6.dp)
                    .testTag("custom-event-fallback"),
            )

        // Not a card. A type we cannot render at all is not worth a
        // bordered object — the same quiet centred line every other
        // unrenderable item gets (mirrors `ItemView.Placeholder`'s
        // `SystemLine` in `TimelineRow.kt`).
        is CustomEventView.Placeholder ->
            Text(
                view.text,
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.outline,
                textAlign = TextAlign.Center,
                modifier = modifier
                    .fillMaxWidth()
                    .padding(vertical = 6.dp)
                    .testTag("custom-event-placeholder"),
            )
    }
}

/** [motion] for the animations that need a finite spec: the full spec, or a jump when motion is reduced. */
private fun <T> still(reduce: Boolean, full: FiniteAnimationSpec<T>): FiniteAnimationSpec<T> =
    if (reduce) snap() else full

/** What this device answered, and when. Only ever set once the send has landed. */
internal data class AnsweredHere(val outcome: String, val at: Instant)

/**
 * The answers this device has sent, and the sends still in flight, by event id.
 *
 * Held by the list (one per room, because the list is keyed by the room) and
 * not by a row, so a recycled or recomposed row cannot re-arm its buttons. It
 * also owns the coroutine that sends: a row scrolled out of composition
 * mid-send would otherwise cancel the send it started.
 */
@Stable
class DecisionAnswers internal constructor(
    private val scope: CoroutineScope,
    answered: Map<String, AnsweredHere> = emptyMap(),
    failed: Set<String> = emptySet(),
    /** Told once an answer has landed, with the answer key and the option sent: the widgets stop offering it. */
    private val onAnswered: (key: String, optionId: String) -> Unit = { _, _ -> },
) {
    private val answeredKeys = mutableStateMapOf<String, AnsweredHere>().apply { putAll(answered) }
    private val sendingKeys = mutableStateMapOf<String, Boolean>()
    private val failedKeys = mutableStateMapOf<String, Boolean>().apply { failed.forEach { put(it, true) } }

    internal fun answered(key: String): AnsweredHere? = answeredKeys[key]
    internal fun sending(key: String): Boolean = sendingKeys[key] == true
    internal fun failed(key: String): Boolean = failedKeys[key] == true

    /** Sends once per [key]: a second call while one is in flight, or after it landed, does nothing. */
    internal fun send(
        key: String,
        option: CustomEventDecisionOption,
        answer: GateAnswer,
        handler: suspend (GateAnswer) -> Boolean,
        haptics: HapticFeedback,
        onLanded: () -> Unit,
        /** The part the option played, when known from more than its id (a gate.v2 meaning). */
        role: DecisionOptionRole? = null,
        /** The receipt itself, when the option said more than its role (a permission's scope). */
        said: String? = null,
    ) {
        if (answeredKeys.containsKey(key) || sendingKeys[key] == true) return
        sendingKeys[key] = true
        failedKeys.remove(key)
        scope.launch {
            val landed = try {
                handler(answer)
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                false
            }
            // Answered first, so no frame sees neither state.
            if (landed) {
                answeredKeys[key] = AnsweredHere(said ?: receiptOutcome(option, role), Instant.now())
                haptics.play(Haptic.Success)
                onLanded()
                onAnswered(key, option.id)
            } else {
                failedKeys[key] = true
                haptics.play(Haptic.Failure)
            }
            sendingKeys.remove(key)
        }
    }
}

@Composable
internal fun rememberDecisionAnswers(
    answered: Map<String, AnsweredHere> = emptyMap(),
    failed: Set<String> = emptySet(),
    onAnswered: (key: String, optionId: String) -> Unit = { _, _ -> },
): DecisionAnswers {
    val scope = rememberCoroutineScope()
    // The latest callback, without rebuilding the holder (which would forget what was answered).
    val latest = rememberUpdatedState(onAnswered)
    return remember(scope) { DecisionAnswers(scope, answered, failed) { key, option -> latest.value(key, option) } }
}

@Composable
private fun RenderedCard(
    label: String,
    eventType: String,
    senderName: String,
    fields: List<CustomEventField>,
    reasoning: String?,
    newerVersion: Boolean,
    decision: CustomEventDecision?,
    link: String?,
    outcome: CustomEventOutcome?,
    answers: DecisionAnswers,
    answerKey: String,
    detailsOpenInitially: Boolean,
    modifier: Modifier = Modifier,
    onDecide: (suspend (GateAnswer) -> Boolean)? = null,
) {
    val answeredHere = answers.answered(answerKey)
    // Amber marks a pending decision and nothing else on this card — see
    // `SupermessageColorRoles.signal`'s own note in `Theme.kt`. The core never
    // hands over both, and a resolved or answered gate must not be amber even
    // if it did.
    val pending = decision != null && outcome == null && answeredHere == null
    val signal = SupermessageTheme.colors.signal
    val reduce = reducesMotion()

    Column(
        modifier = modifier
            .fillMaxWidth()
            .padding(vertical = 6.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(if (pending) signal.copy(alpha = 0.10f) else Color.Transparent)
            .border(
                width = 1.dp,
                color = if (pending) signal else MaterialTheme.colorScheme.outline.copy(alpha = 0.35f),
                shape = RoundedCornerShape(8.dp),
            )
            .padding(12.dp)
            .testTag("decision-card"),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            // What it is, in the words the renderer uses — a reader should
            // not have to parse `dev.agentpod.turn.v1` to learn they are
            // looking at a turn. The schema address stays available to
            // accessibility for anyone debugging a room (D7).
            Text(
                label,
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.semantics { contentDescription = "$label, $eventType" }.testTag("decision-label"),
            )
            Spacer(Modifier.weight(1f))
            if (newerVersion) {
                // Rendered best-effort against a newer minor schema. Said
                // quietly rather than hidden, so a reader knows there may be
                // more to this event than is shown.
                Text(
                    "Newer version",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.outline,
                    modifier = Modifier.testTag("newer-version-badge"),
                )
            }
        }

        when {
            // The room says it is over, and who ended it. First, because it is
            // the strongest fact this card can have: whatever this device
            // remembers answering, the board has the answer.
            outcome != null ->
                ReceiptBody(
                    headline = outcome.prompt,
                    outcome = outcome.summary,
                    at = null,
                    awaitingBoard = false,
                    fields = fields,
                    reasoning = reasoning,
                    link = link,
                    detailsOpenInitially = detailsOpenInitially,
                    modifier = Modifier.testTag("decision-resolved"),
                    lineTag = "decision-outcome",
                    held = outcome.held,
                    failedCheck = outcome.failedCheck,
                    onDecide = onDecide,
                )

            // Pending and its receipt share one slot, so the change between
            // them is a transition rather than one row swapped for another:
            // a crossfade with a 0.97 scale from the top, or the fade alone
            // when motion is reduced (`DecisionCard.swift:192-194`).
            decision != null ->
                AnimatedContent(
                    targetState = answeredHere,
                    transitionSpec = {
                        val enter = if (reduce) {
                            fadeIn(still(reduce, tween(200)))
                        } else {
                            fadeIn(tween(200)) + scaleIn(tween(200), initialScale = 0.97f, transformOrigin = TransformOrigin(0.5f, 0f))
                        }
                        enter togetherWith fadeOut(still(reduce, tween(200))) using
                            SizeTransform(clip = false) { _, _ -> still(reduce, tween(200)) }
                    },
                    label = "decision-slot",
                ) { answer ->
                    if (answer != null) {
                        ReceiptBody(
                            headline = decision.prompt,
                            outcome = answer.outcome,
                            at = answer.at,
                            awaitingBoard = true,
                            fields = fields,
                            reasoning = reasoning,
                            link = link,
                            detailsOpenInitially = detailsOpenInitially,
                            lineTag = "decision-receipt",
                        )
                    } else {
                        PendingBody(
                            decision = decision,
                            senderName = senderName,
                            fields = fields,
                            reasoning = reasoning,
                            link = link,
                            answers = answers,
                            answerKey = answerKey,
                            detailsOpenInitially = detailsOpenInitially,
                            onDecide = onDecide,
                        )
                    }
                }

            else -> {
                fields.forEach { field -> FieldRow(field) }
                if (reasoning != null) ReasoningDisclosure(reasoning)
                LinkButton(link)
            }
        }
    }
}

/** Label beside value, or above it once the text is large — 84dp of label is not enough at 2x. */
@Composable
private fun FieldRow(field: CustomEventField) {
    if (LocalDensity.current.fontScale >= 1.3f) {
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(field.label, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.outline)
            FieldValue(field)
        }
    } else {
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Text(
                field.label,
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.outline,
                modifier = Modifier.width(84.dp),
            )
            FieldValue(field)
        }
    }
}

/**
 * The value, and under it the quieter line the core words for some rows: a
 * turn's tool kind and the paths it touched, verbatim, the fourth on counted.
 */
@Composable
private fun FieldValue(field: CustomEventField) {
    val detail = field.detail
    if (detail == null) {
        Text(field.value, style = MaterialTheme.typography.bodyMedium)
        return
    }
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text(field.value, style = MaterialTheme.typography.bodyMedium)
        Text(
            detail,
            style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.testTag("field-detail"),
        )
    }
}

/**
 * The one thing on this card that is not text.
 *
 * `link` came through `core::custom_events::safe_link`, which accepts
 * `https://` and printable ASCII and nothing else — so this is the only place
 * a payload may become somewhere a tap can go.
 */
@Composable
private fun LinkButton(link: String?, label: String = "Open the card", tag: String = "decision-link") {
    if (link == null) return
    val uriHandler = LocalUriHandler.current
    Text(
        label,
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier
            .heightIn(min = 44.dp)
            .clickable(role = Role.Button, onClickLabel = label) { uriHandler.openUri(link) }
            .testTag(tag),
    )
}

/** The digest line: one line, or four at accessibility sizes. */
@Composable
private fun Summary(summary: String?) {
    if (summary == null) return
    Text(
        summary,
        style = MaterialTheme.typography.bodyMedium,
        maxLines = if (LocalDensity.current.fontScale >= 1.3f) 4 else 1,
        overflow = TextOverflow.MiddleEllipsis,
        modifier = Modifier.testTag("decision-summary"),
    )
}

/** The remaining fields behind a disclosure. `DecisionCard.swift:340-352`. */
@Composable
private fun Details(fields: List<CustomEventField>, openInitially: Boolean) {
    if (fields.isEmpty()) return
    var open by remember { mutableStateOf(openInitially) }
    val reduce = reducesMotion()
    Column {
        Text(
            "Details",
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier
                .heightIn(min = 44.dp)
                .clickable(role = Role.Button, onClickLabel = if (open) "Hide details" else "Show details") { open = !open }
                .padding(vertical = 12.dp)
                .testTag("decision-details"),
        )
        AnimatedVisibility(
            visible = open,
            enter = expandVertically(still(reduce, tween(200))) + fadeIn(still(reduce, tween(200))),
            exit = shrinkVertically(still(reduce, tween(200))) + fadeOut(still(reduce, tween(200))),
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp), modifier = Modifier.padding(top = 4.dp)) {
                fields.forEach { FieldRow(it) }
            }
        }
    }
}

/**
 * What a decision looks like once it is over: a check in `ok`, who chose, and
 * (for an answer sent from here) when. A receipt, not a form — no controls,
 * and **no amber**: amber is a debt the reader owes, and a receipt drawn in
 * `signal` would say they still owe it.
 */
@Composable
private fun ReceiptBody(
    headline: String?,
    outcome: String,
    at: Instant?,
    awaitingBoard: Boolean,
    fields: List<CustomEventField>,
    reasoning: String?,
    link: String?,
    detailsOpenInitially: Boolean,
    lineTag: String,
    modifier: Modifier = Modifier,
    held: GateHold? = null,
    failedCheck: GateCheck? = null,
    onDecide: (suspend (GateAnswer) -> Boolean)? = null,
) {
    val digest = remember(fields, headline) { fieldDigest(fields, headline.orEmpty()) }
    Column(modifier = modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (headline != null) {
            // Still said, because a receipt that does not say what was decided
            // is a checkmark about nothing — but muted, because it is no
            // longer a question.
            Text(headline, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.Top) {
            Text("✓", style = MaterialTheme.typography.labelLarge, color = SupermessageTheme.colors.ok)
            ReceiptSentence(outcome, at, Modifier.testTag(lineTag))
        }
        if (awaitingBoard) {
            // Answered is not resolved: the decision landed in the room, and
            // the board has not said it accepted it.
            Text(
                "Waiting for the board to confirm",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.testTag("decision-awaiting-board"),
            )
        }
        // Approved, and held until its release time (`core::gate_release`).
        if (held != null) HeldApproval(held, onDecide)
        // The check that sent the card back: what the board said about it,
        // and where its result is (`core::gate_checks`). The receipt's line
        // already names the check.
        if (failedCheck != null) FailedCheckResult(failedCheck)
        Summary(digest.summary)
        Details(digest.rest, detailsOpenInitially)
        if (reasoning != null) ReasoningDisclosure(reasoning)
        LinkButton(link)
    }
}

/** "Approved by you · just now", re-read once the first minute is over. */
@Composable
private fun ReceiptSentence(outcome: String, at: Instant?, modifier: Modifier) {
    var now by remember(at) { mutableStateOf(Instant.now()) }
    if (at != null) {
        LaunchedEffect(at) {
            val left = 60_000L - (Instant.now().toEpochMilli() - at.toEpochMilli())
            if (left > 0) delay(left)
            now = Instant.now()
        }
    }
    val sentence = if (at == null) outcome else "$outcome · ${receiptWhen(at, now)}"
    Text(
        sentence,
        style = MaterialTheme.typography.labelLarge.copy(fontWeight = FontWeight.SemiBold),
        color = MaterialTheme.colorScheme.onSurface,
        modifier = modifier,
    )
}

/**
 * How the agent got here, when it said. Collapsed by default: it is
 * context, not the conclusion, and a reader scanning a room wants the
 * conclusion first. Mirrors `LiveTurn`'s own reasoning toggle
 * (`thought-toggle`/`thought-body`), the same posture for the same reason —
 * except this reasoning is a room event rather than a live-only field, so
 * it is still here tomorrow and on every other client.
 */
@Composable
private fun ReasoningDisclosure(reasoning: String, modifier: Modifier = Modifier) {
    var expanded by remember { mutableStateOf(false) }
    Column(modifier = modifier) {
        Row(
            modifier = Modifier
                .clickable(onClickLabel = if (expanded) "Collapse reasoning" else "Expand reasoning") {
                    expanded = !expanded
                }
                .testTag("reasoning-toggle"),
        ) {
            Text("Reasoning", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.outline)
        }
        if (expanded) {
            Text(
                reasoning,
                modifier = Modifier.testTag("reasoning-body").fillMaxWidth(),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

/**
 * The question a pending decision asks, and the answers it offers.
 *
 * Answering means sending a Matrix event as this account, never an HTTP call
 * to a gate: the suite's separation-of-duties check refuses a decision whose
 * author it cannot attribute, so the sender has to be the person. That is what
 * [GateAnswer] carries up to a caller holding a session.
 *
 * A permission request has no `subject` (it is identified by the event it
 * arrived on) and is answered all the same. When there is nothing to answer
 * with — no [onDecide] in this context — the options render as **plainly
 * non-interactive labels rather than as disabled buttons**: a disabled button
 * still affords a tap, and this surface must not claim an affordance it does
 * not have; a wrong shape here approves things.
 */
@Composable
private fun PendingBody(
    decision: CustomEventDecision,
    senderName: String,
    fields: List<CustomEventField>,
    reasoning: String?,
    link: String?,
    answers: DecisionAnswers,
    answerKey: String,
    detailsOpenInitially: Boolean,
    onDecide: (suspend (GateAnswer) -> Boolean)?,
) {
    val digest = remember(fields, decision.prompt) { fieldDigest(fields, decision.prompt) }
    Column(modifier = Modifier.testTag("decision-pending"), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            // The question itself, first and in plain language, allowed the
            // height to ask it: no line limit.
            // A question.v2 carries its whole question; the prompt is the same
            // sentence cut at 300 characters.
            Text(decision.questionV2?.question ?: decision.prompt, style = MaterialTheme.typography.titleMedium)
            // Who is asking. A decision from nobody in particular is one a
            // reader cannot weigh. Then, when the stage has a timeout, when it
            // escalates — worded by the core against this device's clock
            // (`core::decision_timeout::deadline_line`).
            val deadline = decision.deadline?.let { decisionDeadlineLine(it, System.currentTimeMillis()) }
            Text(
                askedByLine(senderName, deadline),
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Summary(digest.summary)
        Details(digest.rest, detailsOpenInitially)
        // What is being approved, exactly — before the buttons that approve
        // it: a gate's or follow-up's post, a strict decision's operation, what
        // a harness would do. The core withheld every approving option when
        // this could not be drawn in full, and says so.
        val gate = decision.gateV2 ?: decision.deliveryV2
        val preview = gate?.preview
            ?: decision.permissionV2?.subject?.preview
            ?: decision.questionV2?.subject?.preview
            ?: emptyList()
        val withheld = gate?.approvalsWithheld
            ?: decision.permissionV2?.approvalsWithheld
            ?: decision.questionV2?.approvalsWithheld
        GatePreviewBlocks(preview)
        // The machine checks a gate ran before it opened, or a card's overdue
        // checks, one plain line each, worded by the core (`core::gate_checks`).
        CheckLines(decision.checksWaiting?.checks ?: decision.gateV2?.checks.orEmpty())
        decision.checksWaiting?.let {
            Text(
                it.overrideNote,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.testTag("decision-override-note"),
            )
        }
        // A gate that needs more than one approval: how far it has got,
        // worded by the core (`core::gate_quorum`).
        decision.gateV2?.quorum?.let {
            Text(
                it.progress,
                style = MaterialTheme.typography.bodySmall.copy(fontWeight = FontWeight.SemiBold),
                modifier = Modifier.testTag("decision-quorum-progress"),
            )
        }
        // An approval here would wait before it acts (`core::gate_release`).
        decision.gateV2?.release?.let { gateReleaseLine(it, System.currentTimeMillis()) }?.let {
            Text(
                it,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.testTag("decision-release"),
            )
        }
        withheld?.let {
            Text(
                it,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.testTag("decision-approvals-withheld"),
            )
        }
        if (reasoning != null) ReasoningDisclosure(reasoning)
        LinkButton(link)
        DecisionButtons(decision, answers, answerKey, onDecide)
    }
}

/**
 * A card's machine checks, one plain line each ("build (CI) — passed"), then
 * what the board said about a failed one, then its result's link when it has
 * one — the same order as a receipt's [FailedCheckResult].
 */
@Composable
internal fun CheckLines(checks: List<GateCheck>) {
    if (checks.isEmpty()) return
    Column(modifier = Modifier.testTag("decision-checks"), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        checks.forEach { check ->
            Text(
                check.line,
                style = MaterialTheme.typography.bodySmall,
                color = if (check.status == CheckStatus.FAILED) SupermessageTheme.colors.danger else MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.testTag("decision-check"),
            )
            check.detail?.let { CheckDetail(it) }
            CheckResultLink(check.url)
        }
    }
}

/**
 * The check that sent a card back, on its receipt: what the board said about
 * it, then its result's link. The receipt's own line already names the check.
 */
@Composable
internal fun FailedCheckResult(check: GateCheck) {
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        check.detail?.let { CheckDetail(it) }
        CheckResultLink(check.url)
    }
}

/**
 * "Open the result", and under it the address in full, so a reader sees where
 * it goes before following it — as a preview's link does. The URL came
 * through `safe_url` in the core: https and printable ASCII only.
 */
@Composable
private fun CheckResultLink(url: String?) {
    if (url == null) return
    Column {
        LinkButton(url, label = "Open the result", tag = "decision-check-link")
        Text(
            url,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.testTag("decision-check-link-url"),
        )
    }
}

/** What the board said about a failed check — "lint: failure". The sender's text, drawn as text. */
@Composable
private fun CheckDetail(detail: String) {
    Text(
        detail,
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.testTag("decision-check-detail"),
    )
}

/**
 * A held approval on its receipt: until when, worded by the core against this
 * device's clock, and a Pull back that sends the card back for changes with a
 * comment saying why. superpipeline judges whether this reader may; the hub
 * says so in the room either way.
 */
@Composable
private fun HeldApproval(held: GateHold, onDecide: (suspend (GateAnswer) -> Boolean)?) {
    val scope = rememberCoroutineScope()
    var asking by remember(held.gateId) { mutableStateOf(false) }
    var comment by remember(held.gateId) { mutableStateOf("") }
    var sending by remember(held.gateId) { mutableStateOf(false) }
    var sent by remember(held.gateId) { mutableStateOf(false) }
    var failed by remember(held.gateId) { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(
            gateHeldLine(held.heldUntil, System.currentTimeMillis()),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.testTag("decision-held"),
        )
        if (onDecide != null && !sent) {
            TextButton(
                onClick = { asking = true },
                enabled = !sending,
                modifier = Modifier.testTag("decision-pull-back"),
            ) { Text("Pull back") }
        }
        if (sent) {
            Text(
                "Pull-back sent",
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.testTag("decision-pull-back-sent"),
            )
        }
        if (failed) {
            Text(
                "Not sent. Try again.",
                style = MaterialTheme.typography.labelSmall,
                color = SupermessageTheme.colors.danger,
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }.testTag("decision-pull-back-failed"),
            )
        }
    }
    if (asking && onDecide != null) {
        val focus = remember { FocusRequester() }
        AlertDialog(
            onDismissRequest = { asking = false },
            title = { Text("Pull back this approval?") },
            text = {
                LaunchedEffect(Unit) { focus.requestFocus() }
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        "It will not go ahead. The card goes back for changes, with your comment as the reason.",
                        style = MaterialTheme.typography.bodySmall,
                    )
                    OutlinedTextField(
                        value = comment,
                        onValueChange = { comment = it },
                        label = { Text("Why?") },
                        modifier = Modifier.fillMaxWidth().focusRequester(focus).testTag("decision-pull-back-comment"),
                    )
                }
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        asking = false
                        sending = true
                        failed = false
                        val why = comment.trim()
                        scope.launch {
                            val ok = onDecide(
                                GateAnswer(subject = held.gateId, optionId = "", comment = why, prompt = "", pullBack = held),
                            )
                            sending = false
                            sent = ok
                            failed = !ok
                        }
                    },
                    // The board needs a reason; an empty one would be refused.
                    enabled = comment.isNotBlank(),
                    modifier = Modifier.testTag("decision-pull-back-send"),
                ) { Text("Pull back") }
            },
            dismissButton = {
                TextButton(onClick = { asking = false }, modifier = Modifier.testTag("decision-pull-back-cancel")) { Text("Cancel") }
            },
        )
    }
}

/** "Asked by Hermes", and the decision's deadline after it when it has one: "Asked by Hermes · Escalates in 3 h". */
internal fun askedByLine(senderName: String, deadline: String?): String =
    if (deadline.isNullOrBlank()) "Asked by $senderName" else "Asked by $senderName · $deadline"

/**
 * A gate.v2 subject's preview — what the reader approves, exactly.
 *
 * Every string is plain [Text], never parsed as markdown, with its line
 * breaks kept: a person approves bytes they can see, character for character.
 * A link block's URL already passed the core's `safe_url` (`https://`,
 * printable ASCII, a host alone), so it may be opened; its label is text, and the address is drawn under it.
 */
@Composable
internal fun GatePreviewBlocks(blocks: List<GatePreviewBlock>) {
    if (blocks.isEmpty()) return
    val uri = LocalUriHandler.current
    val scheme = MaterialTheme.colorScheme
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        blocks.forEach { block ->
            when (block) {
                is GatePreviewBlock.Text -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    block.label?.let {
                        Text(it, style = MaterialTheme.typography.labelSmall, color = scheme.onSurfaceVariant)
                    }
                    Text(
                        block.text,
                        style = MaterialTheme.typography.bodyMedium,
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(6.dp))
                            .background(scheme.surfaceVariant)
                            .padding(10.dp)
                            .testTag("gate-preview-text"),
                    )
                }
                is GatePreviewBlock.Field -> Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(block.label, style = MaterialTheme.typography.labelSmall, color = scheme.onSurfaceVariant)
                    Text(block.value, style = MaterialTheme.typography.bodyMedium)
                }
                // The address is drawn too, in full: the label is the sender's
                // words, and a reader approving what a card shows must see
                // where the link goes, not only what it says it is.
                is GatePreviewBlock.Link -> TextButton(onClick = { uri.openUri(block.url) }) {
                    Column(horizontalAlignment = Alignment.Start) {
                        Text("${block.label} ↗", style = MaterialTheme.typography.labelMedium)
                        Text(
                            block.url,
                            style = MaterialTheme.typography.bodySmall,
                            color = scheme.onSurfaceVariant,
                            modifier = Modifier.testTag("gate-preview-link-url"),
                        )
                    }
                }
            }
        }
    }
}

/**
 * Whether an approving option may be sent with [chosen] picked: always on a
 * gate without versions; on a choice of them, only when [chosen] is a version
 * the core marked approvable. Request changes and reject never wait on it. The
 * core refuses anything else (`gate_v2::decision_request`); this only keeps a
 * button that would be refused from looking pressable.
 */
internal fun variantApprovalReady(gate: GateV2Decision?, chosen: String?): Boolean {
    val variants = gate?.variants.orEmpty()
    if (variants.isEmpty()) return true
    return variants.any { it.id == chosen && it.approvable }
}

/**
 * The version an answer carries: [chosen] on an approval of a gate that offers
 * versions, `null` otherwise — the set is sent back or rejected whole, and a
 * gate without versions refuses one.
 */
internal fun chosenVariantFor(gate: GateV2Decision?, role: DecisionOptionRole, chosen: String?): String? =
    if (role == DecisionOptionRole.APPROVE && !gate?.variants.isNullOrEmpty()) chosen else null

/**
 * A gate's choice of versions (charter →
 * `decisions/2026-11-09-a-gate-may-offer-a-choice-of-variants.md`): one section
 * per version — a radio mark, its label and its preview, drawn verbatim as any
 * subject's — and at most one picked. A version the core could not show whole
 * is still shown as far as it goes, says it is chosen on the board, and never
 * enables an approval here. Mirrors `VariantPicker` in `DecisionCard.swift`.
 */
@Composable
private fun VariantPicker(
    variants: List<GateVariantV2>,
    chosen: String?,
    enabled: Boolean,
    onChoose: (String) -> Unit,
) {
    val colors = SupermessageTheme.colors
    val shape = RoundedCornerShape(6.dp)
    Column(
        modifier = Modifier.fillMaxWidth().testTag("gate-variants"),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        variants.forEach { variant ->
            val picked = chosen == variant.id
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(shape)
                    .border(1.dp, if (picked) colors.content else colors.border, shape)
                    .padding(10.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp)
                        .semantics {
                            role = Role.RadioButton
                            selected = picked
                        }
                        .clickable(enabled = enabled) { onChoose(variant.id) }
                        .testTag("gate-variant-${variant.id}"),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    // Drawn, not tapped: the whole row is the target.
                    RadioButton(selected = picked, onClick = null, enabled = enabled)
                    Text(
                        variant.label,
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
                GatePreviewBlocks(variant.subject.preview)
                variant.withheld?.let {
                    Text(
                        it,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.testTag("gate-variant-withheld"),
                    )
                }
            }
        }
    }
}

/**
 * One answer as the card draws it.
 *
 * From a gate.v2 option it is drawn by **meaning**, never by id; from a legacy
 * option by id, exactly as before. Presentation only — which options exist,
 * and which a reader may approve, is the core's.
 */
internal data class DecisionChoice(
    val id: String,
    val label: String,
    val role: DecisionOptionRole,
    val comment: CommentAsk,
    /** What the option asks for before it is sent — a question's typed answer, a follow-up's live link. */
    val input: OptionInput? = null,
    /** How far the option reaches and who may take it ("Always · Admins only"), drawn under its label. */
    val qualifier: String? = null,
    /** The local receipt when the meaning and scope say more than [role] (a harness permission). */
    val receipt: String? = null,
) {
    enum class CommentAsk {
        /** Sent as tapped. */
        NONE,
        /** A v1 `request_changes`: asked for, sent without if left empty. */
        OPTIONAL,
        /** A gate.v2 `needs_comment`: never sent empty — the core refuses it too. */
        REQUIRED,
    }

    /** What the receipt names. */
    val record: CustomEventDecisionOption get() = CustomEventDecisionOption(label = label, id = id)

    /** Whether [text] leaves a required comment unwritten. */
    fun lacksComment(text: String): Boolean = comment == CommentAsk.REQUIRED && text.isBlank()

    /**
     * Why [text] cannot be sent for this option's input, or null when it can.
     * The core checks the same three things (`checked_input`).
     */
    fun inputProblem(text: String): String? {
        val input = input ?: return null
        val trimmed = text.trim()
        if (trimmed.isEmpty()) return if (input.required) "${input.label} is needed." else null
        if (trimmed.length > input.maxLength.toInt()) return "At most ${input.maxLength} characters."
        if (input.kind == OptionInputKind.URL &&
            (!trimmed.lowercase().startsWith("https://") || trimmed.length <= "https://".length)
        ) {
            return "The link must start with https://."
        }
        return null
    }

    companion object {
        fun legacy(option: CustomEventDecisionOption) = DecisionChoice(
            id = option.id,
            label = option.label,
            role = DecisionOptionRole.of(option),
            comment = if (option.id == GateAnswer.REQUEST_CHANGES) CommentAsk.OPTIONAL else CommentAsk.NONE,
        )

        fun v2(option: GateOptionV2) = DecisionChoice(
            id = option.id,
            label = option.label,
            role = DecisionOptionRole.of(option.meaning),
            comment = if (option.needsComment) CommentAsk.REQUIRED else CommentAsk.NONE,
            input = option.input,
            qualifier = qualifier(option.scope, option.requires),
        )

        /** A harness permission's option: by meaning, with a receipt that says its scope. */
        fun permission(option: GateOptionV2) = v2(option).copy(
            receipt = permissionReceipt(option.meaning, option.scope),
        )

        /**
         * A waiting card's option: by meaning (resume here leads, resume at an
         * earlier stage is neutral, archive is the quiet rejection), every
         * resume asking for its required instruction, with a receipt in the
         * board's words.
         */
        fun attention(option: GateOptionV2) = v2(option).copy(
            receipt = attentionReceipt(option.id, option.label),
        )

        /**
         * Override, on each check of a card of overdue checks that the core
         * says may be overridden, always with a comment saying why. "Admins
         * only" is shown, never judged: the board decides who may, and its
         * refusal comes back as a reply in the room.
         */
        fun overrides(waiting: ChecksWaitingDecision): List<DecisionChoice> =
            waiting.checks.filter { it.overridable }.map {
                DecisionChoice(
                    id = it.name,
                    label = "Override ${it.name}",
                    role = DecisionOptionRole.OTHER,
                    comment = CommentAsk.REQUIRED,
                    qualifier = "Admins only",
                    receipt = "Override of ${it.name} sent by you",
                )
            }

        /**
         * The caption under an option: its reach, then who may take it. Shown,
         * never judged — the producer decides who may take an option.
         */
        fun qualifier(scope: OptionScope?, requires: OptionRequires?): String? {
            val reach = when (scope) {
                OptionScope.ONCE -> "Once"
                OptionScope.RUN -> "For this run"
                OptionScope.ALWAYS -> "Always"
                null -> null
            }
            val who = when (requires) {
                OptionRequires.WORKSPACE_ADMIN -> "Admins only"
                null -> null
            }
            return listOfNotNull(reach, who).joinToString(" · ").ifEmpty { null }
        }

        /** A free-text answer: no option, so an empty id, and the text as what the receipt names. */
        fun freeText(text: String) = DecisionChoice(
            id = "",
            label = text,
            role = DecisionOptionRole.OTHER,
            comment = CommentAsk.NONE,
        )

        /**
         * Every answer in [decision], and which of them lead. A gate.v2 is
         * drawn from its own options, and every approving one is a main
         * action (a publishing gate approves automatically or manually); a
         * legacy decision keeps its one primary, the first answer that is not
         * a rejection.
         */
        fun of(decision: CustomEventDecision): Pair<List<DecisionChoice>, List<DecisionChoice>> {
            // The decision envelope — a gate, a question, a follow-up — is
            // drawn by meaning: only an approving option leads, so a question's
            // `choose` options are all neutral.
            decision.permissionV2?.let { asked ->
                val all = asked.options.map { permission(it) }
                return all to all.filter { it.role == DecisionOptionRole.APPROVE }
            }
            decision.attentionV2?.let { waiting ->
                val all = waiting.options.map { attention(it) }
                return all to all.filter { it.role == DecisionOptionRole.APPROVE }
            }
            // Overdue checks: an Override on each pending or failed one, none
            // leading — the reader owes no answer unless they are an admin.
            decision.checksWaiting?.let { waiting ->
                return overrides(waiting) to emptyList()
            }
            val envelope = decision.gateV2?.options
                ?: decision.questionV2?.options
                ?: decision.deliveryV2?.options
            return if (envelope != null) {
                val all = envelope.map { v2(it) }
                all to all.filter { it.role == DecisionOptionRole.APPROVE }
            } else {
                val all = decision.options.map { legacy(it) }
                all to listOfNotNull(all.firstOrNull { it.role != DecisionOptionRole.REJECT })
            }
        }
    }
}

/**
 * The answers to a pending decision. **This is the only place that may use
 * `signal`**, and only for the primary answer: amber means one thing, that the
 * reader owes someone an answer.
 *
 * One answer leads — the first whose role is not reject — full width and
 * filled. Every other answer is a bordered secondary; a rejection comes last,
 * as quiet danger-coloured text, present and plainly labelled but never as loud
 * as the answer that moves work on (`DecisionCard.swift:481-600`).
 */
@Composable
private fun DecisionButtons(
    decision: CustomEventDecision,
    answers: DecisionAnswers,
    answerKey: String,
    onDecide: (suspend (GateAnswer) -> Boolean)?,
) {
    val haptics = LocalHapticFeedback.current
    val (choices, primaries) = DecisionChoice.of(decision)
    val secondaries = choices.filter { it !in primaries && it.role != DecisionOptionRole.REJECT }
    val rejections = choices.filter { it.role == DecisionOptionRole.REJECT }

    // The option awaiting a comment, if one is: a v1 `request_changes`, or a
    // gate.v2 option that needs one. Request-changes is feedback that becomes
    // the rework's context — Superpipeline merges it into the card's handoff,
    // so an empty one costs the next agent the reason.
    var commenting by remember { mutableStateOf<DecisionChoice?>(null) }
    // Kept until the answer lands, so a failed send does not cost the typing.
    var comment by remember { mutableStateOf("") }
    // The option awaiting its input (a question's typed answer, a follow-up's
    // live link), and what has been typed.
    var inputting by remember { mutableStateOf<DecisionChoice?>(null) }
    var inputText by remember { mutableStateOf("") }
    // A free-text question's answer, typed in the card.
    var freeText by remember { mutableStateOf("") }
    // The version picked on a gate that offers a choice of them (charter
    // 2026-11-09). None until the reader picks one: an approval names exactly
    // what they chose, never a default.
    var chosenVariant by remember(decision.gateV2?.gateId) { mutableStateOf<String?>(null) }
    val variants = decision.gateV2?.variants.orEmpty()

    val interactive = onDecide != null
    val enabled = interactive && !answers.sending(answerKey)

    fun send(choice: DecisionChoice, text: String?, typed: String? = null) {
        val handler = onDecide ?: return
        val trimmed = text?.trim()
        val input = typed?.trim()
        answers.send(
            key = answerKey,
            option = choice.record,
            answer = GateAnswer(
                subject = decision.subject,
                optionId = choice.id,
                comment = if (trimmed.isNullOrEmpty()) null else trimmed,
                prompt = decision.prompt,
                gateV2 = decision.gateV2,
                questionV2 = decision.questionV2,
                deliveryV2 = decision.deliveryV2,
                text = if (input.isNullOrEmpty()) null else input,
                permissionV2 = decision.permissionV2,
                attentionV2 = decision.attentionV2,
                chosenVariant = chosenVariantFor(decision.gateV2, choice.role, chosenVariant),
                checksWaiting = decision.checksWaiting,
            ),
            handler = handler,
            haptics = haptics,
            onLanded = { comment = ""; inputText = ""; freeText = "" },
            role = choice.role,
            said = choice.receipt,
        )
    }

    fun tapped(choice: DecisionChoice) {
        when {
            choice.input != null -> inputting = choice
            choice.comment != DecisionChoice.CommentAsk.NONE -> commenting = choice
            else -> send(choice, null)
        }
    }

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        decision.questionV2?.freeText?.let { free ->
            // A question with nothing to choose: the answer is typed here.
            val max = free.maxLength.toInt()
            val trimmed = freeText.trim()
            val over = freeText.length > max
            OutlinedTextField(
                value = freeText,
                onValueChange = { freeText = it },
                label = { Text("Your answer") },
                enabled = interactive,
                minLines = 2,
                maxLines = 6,
                isError = over,
                supportingText = {
                    Text(if (over) "At most $max characters" else "${freeText.length}/$max")
                },
                modifier = Modifier.fillMaxWidth().testTag("question-free-text"),
            )
            DecisionButton(
                text = "Send answer",
                kind = ButtonKind.Primary,
                interactive = interactive,
                enabled = enabled && trimmed.isNotEmpty() && !over,
                onClick = { send(DecisionChoice.freeText(trimmed), null, trimmed) },
                modifier = Modifier.fillMaxWidth().testTag("question-free-text-send"),
            )
        }
        if (variants.isNotEmpty()) {
            // What each version is, exactly, before the buttons that approve
            // one. No editing here: a change is "Request changes".
            VariantPicker(variants, chosenVariant, enabled = enabled) { chosenVariant = it }
        }
        val approvalReady = variantApprovalReady(decision.gateV2, chosenVariant)
        primaries.forEach { primary ->
            DecisionButton(
                text = primary.label,
                kind = ButtonKind.Primary,
                interactive = interactive,
                enabled = enabled && approvalReady,
                onClick = { tapped(primary) },
                modifier = Modifier.fillMaxWidth().testTag("decision-primary"),
                caption = primary.qualifier,
            )
        }
        if (secondaries.isNotEmpty() || rejections.isNotEmpty()) {
            // A row while the rest fit, a column when they do not — measured,
            // not a font-scale threshold, as iOS's `ViewThatFits`. At 2x a row
            // once drew "Re-ques t chan ges" over five lines on the one control
            // in this product that must not be missed.
            RowOrColumn(spacing = 8.dp) {
                secondaries.forEach {
                    DecisionButton(
                        text = it.label,
                        kind = ButtonKind.Secondary,
                        interactive = interactive,
                        enabled = enabled,
                        onClick = { tapped(it) },
                        modifier = Modifier.testTag("decision-secondary"),
                        caption = it.qualifier,
                    )
                }
                rejections.forEach {
                    DecisionButton(
                        text = it.label,
                        kind = ButtonKind.Reject,
                        interactive = interactive,
                        enabled = enabled,
                        onClick = { tapped(it) },
                        modifier = Modifier.testTag("decision-reject"),
                        caption = it.qualifier,
                    )
                }
            }
        }
        if (answers.failed(answerKey)) {
            // The buttons stay enabled; the line says why nothing changed.
            // iOS has no visible copy; this is R1's, and it is `danger`, never
            // amber.
            Text(
                "Not sent. Try again.",
                style = MaterialTheme.typography.labelSmall,
                color = SupermessageTheme.colors.danger,
                modifier = Modifier
                    .semantics { liveRegion = LiveRegionMode.Polite }
                    .testTag("decision-failed"),
            )
        }
    }

    val pendingOption = commenting
    if (pendingOption != null) {
        val focus = remember { FocusRequester() }
        // A dialog, so TalkBack and a keyboard land in it, and Cancel, the
        // Back key and a tap outside all leave it.
        AlertDialog(
            onDismissRequest = { commenting = null; comment = "" },
            title = { Text(pendingOption.label) },
            text = {
                // In the dialog's own composition, where the field exists.
                LaunchedEffect(Unit) { focus.requestFocus() }
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        if (pendingOption.comment == DecisionChoice.CommentAsk.REQUIRED) {
                            "This answer needs a comment. It goes back to the agent as the reason."
                        } else {
                            "This goes back to the agent as the reason, so it can pick the work up again."
                        },
                        style = MaterialTheme.typography.bodySmall,
                    )
                    OutlinedTextField(
                        value = comment,
                        onValueChange = { comment = it },
                        label = { Text("What needs changing?") },
                        modifier = Modifier.fillMaxWidth().focusRequester(focus).testTag("decision-comment"),
                    )
                }
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        if (!pendingOption.lacksComment(comment)) send(pendingOption, comment)
                        commenting = null
                    },
                    // A required comment is required: the core refuses it
                    // empty, and a Send that does nothing reads as a failure.
                    enabled = !pendingOption.lacksComment(comment),
                    modifier = Modifier.testTag("decision-comment-send"),
                ) { Text("Send") }
            },
            dismissButton = {
                TextButton(
                    onClick = { commenting = null; comment = "" },
                    modifier = Modifier.testTag("decision-comment-cancel"),
                ) { Text("Cancel") }
            },
        )
    }

    val inputOption = inputting
    val asked = inputOption?.input
    if (inputOption != null && asked != null) {
        val focus = remember { FocusRequester() }
        val problem = inputOption.inputProblem(inputText)
        AlertDialog(
            onDismissRequest = { inputting = null; inputText = "" },
            title = { Text(inputOption.label) },
            text = {
                LaunchedEffect(Unit) { focus.requestFocus() }
                OutlinedTextField(
                    value = inputText,
                    onValueChange = { inputText = it },
                    label = { Text(asked.label) },
                    placeholder = { if (asked.kind == OptionInputKind.URL) Text("https://") },
                    singleLine = asked.kind == OptionInputKind.URL,
                    isError = problem != null && inputText.isNotEmpty(),
                    supportingText = { problem?.let { Text(it) } },
                    modifier = Modifier.fillMaxWidth().focusRequester(focus).testTag("decision-input"),
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        if (inputOption.inputProblem(inputText) == null) send(inputOption, null, inputText)
                        inputting = null
                    },
                    // The core refuses the same things; a Send that does
                    // nothing reads as a failure.
                    enabled = problem == null,
                    modifier = Modifier.testTag("decision-input-send"),
                ) { Text("Send") }
            },
            dismissButton = {
                TextButton(
                    onClick = { inputting = null; inputText = "" },
                    modifier = Modifier.testTag("decision-input-cancel"),
                ) { Text("Cancel") }
            },
        )
    }
}

private enum class ButtonKind { Primary, Secondary, Reject }

@Composable
private fun DecisionButton(
    text: String,
    kind: ButtonKind,
    interactive: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    /** An option's reach and who may take it, under its label ("Always · Admins only"). */
    caption: String? = null,
) {
    val colors = SupermessageTheme.colors
    val shape = RoundedCornerShape(if (kind == ButtonKind.Primary) 10.dp else 16.dp)
    val scheme = MaterialTheme.colorScheme
    // Plainly neutral when nothing can resolve the decision: a filled amber
    // pill would claim an affordance this card does not have.
    val look = when {
        !interactive -> Modifier.clip(shape).background(scheme.surfaceVariant)
        kind == ButtonKind.Primary ->
            Modifier.clip(shape).background(if (enabled) colors.signal else colors.signal.copy(alpha = 0.25f))
        kind == ButtonKind.Secondary ->
            Modifier.clip(shape).border(1.dp, scheme.onSurfaceVariant.copy(alpha = 0.6f), shape)
        else -> Modifier.clip(shape)
    }
    // The label colour is set, not inherited: `signal-soft` on `signal` is the
    // pair the token contract holds at 6:1 in every appearance. A disabled
    // label drops to `content` at 0.45, still legible and plainly not pressable.
    val labelColor = when {
        !interactive -> scheme.onSurface
        !enabled -> scheme.onSurface
        kind == ButtonKind.Primary -> colors.signalSoft
        kind == ButtonKind.Reject -> colors.danger
        else -> scheme.onSurface
    }
    val style = MaterialTheme.typography.labelMedium.let {
        if (kind == ButtonKind.Primary) it.copy(fontWeight = FontWeight.SemiBold) else it
    }
    Box(
        modifier = modifier
            .then(look)
            .then(
                if (interactive) {
                    Modifier.clickable(enabled = enabled, role = Role.Button, onClickLabel = text, onClick = onClick)
                } else {
                    Modifier
                },
            )
            .heightIn(min = 44.dp)
            .padding(horizontal = 12.dp, vertical = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            modifier = Modifier.alpha(if (interactive && !enabled) 0.45f else 1f),
        ) {
            Text(
                // `option.label` only. `option.id` is an identifier handed back
                // verbatim when the reader answers, never rendered.
                text,
                style = style,
                color = labelColor,
                textAlign = TextAlign.Center,
            )
            caption?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.labelSmall,
                    color = labelColor.copy(alpha = 0.8f),
                    textAlign = TextAlign.Center,
                    modifier = Modifier.testTag("decision-option-qualifier"),
                )
            }
        }
    }
}

/**
 * Lays its children in one row when every one fits at its natural width (the
 * extra shared out equally), and in a full-width column otherwise.
 */
@Composable
private fun RowOrColumn(spacing: androidx.compose.ui.unit.Dp, content: @Composable () -> Unit) {
    Layout(content = content, modifier = Modifier.fillMaxWidth()) { measurables, constraints ->
        val gap = spacing.roundToPx()
        val natural = measurables.map { it.maxIntrinsicWidth(Constraints.Infinity) }
        val available = constraints.maxWidth
        val rowFits = natural.sum() + gap * (measurables.size - 1) <= available
        if (rowFits) {
            val extra = (available - natural.sum() - gap * (measurables.size - 1)) / measurables.size
            val placeables = measurables.mapIndexed { i, m ->
                val w = natural[i] + extra
                m.measure(Constraints(minWidth = w, maxWidth = w))
            }
            val height = placeables.maxOfOrNull { it.height } ?: 0
            layout(available, height) {
                var x = 0
                placeables.forEach { p ->
                    p.place(x, (height - p.height) / 2)
                    x += p.width + gap
                }
            }
        } else {
            val placeables = measurables.map { it.measure(Constraints(minWidth = available, maxWidth = available)) }
            val height = placeables.sumOf { it.height } + gap / 2 * (placeables.size - 1).coerceAtLeast(0)
            layout(available, height) {
                var y = 0
                placeables.forEach { p ->
                    p.place(0, y)
                    y += p.height + gap / 2
                }
            }
        }
    }
}

/**
 * One answer to a decision, on its way out of the card.
 *
 * Carries [subject] — what the decision resolves, a Superpipeline `gate_id` today,
 * or `null` for a permission request, which has no gate — because the card is
 * the only place that knows it: the renderer read it out of the payload, and
 * the row above has only an event id. Both are needed to
 * answer and neither side has both.
 */
data class GateAnswer(
    val subject: String?,
    val optionId: String,
    val comment: String?,
    val prompt: String,
    /** The gate.v2 the card was drawn from, when it was one; answered with `Session.answerGateV2`. */
    val gateV2: GateV2Decision? = null,
    /** The question.v2 the card was drawn from; an empty [optionId] is a free-text answer. */
    val questionV2: QuestionV2Decision? = null,
    /** The delivery.v2 follow-up the card was drawn from. */
    val deliveryV2: GateV2Decision? = null,
    /** An option's input, or a free-text answer. */
    val text: String? = null,
    /** The harness permission.v2 the card was drawn from; answered with `Session.answerPermissionV2`. */
    val permissionV2: PermissionV2Decision? = null,
    /** The card waiting on a person (attention.v2); answered with `Session.answerAttentionV2`. */
    val attentionV2: AttentionV2Decision? = null,
    /** The version picked on a gate.v2 that offers a choice of them, sent with an approval of it. */
    val chosenVariant: String? = null,
    /** A held approval being pulled back, with [comment] as the reason; sent with `Session.pullBackGate`. */
    val pullBack: GateHold? = null,
    /**
     * A card of overdue checks; [optionId] is the check overridden and
     * [comment] why. Sent with `Session.overrideCheck`.
     */
    val checksWaiting: ChecksWaitingDecision? = null,
) {
    companion object {
        /** Superpipeline's only option id that expects a comment. */
        const val REQUEST_CHANGES = "request_changes"
    }
}
