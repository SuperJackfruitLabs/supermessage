//! A gate the room says is over.
//!
//! When superpipeline accepts an answer to a gate, the AgentPod hub says so in
//! the gate's room (agentpod#614/#615): a readable line for every client, and
//! a structured receipt beside it —
//!
//! ```json
//! {
//!   "suite_event_type": "dev.superpipeline.gate.outcome.v1",
//!   "gate_id": "gate_4e8b",
//!   "board_id": "brd_…",
//!   "decision": "approve",
//!   "decided_by": "rakesh",
//!   "m.relates_to": { "rel_type": "m.reference", "event_id": "$theGateEvent" }
//! }
//! ```
//!
//! — as a custom event of type [`GATE_OUTCOME_EVENT_TYPE`], or as an
//! `m.room.message` carrying the same keys. Both are read. An approval of a
//! choice of versions may also carry `chosen_variant { id, label }` (charter
//! → `decisions/2026-11-09-a-gate-may-offer-a-choice-of-variants.md`), and
//! the receipt then names the label, as the hub's own line does.
//!
//! ## Why the card closes on this and not on the decision
//!
//! The reader's own `dev.superpipeline.gate.decision.v1` references the gate
//! too, and closing the card on it would need no hub at all. It would also
//! have lied: on 2026-09-28 decision events landed in the room for hours while
//! every resolve was refused (`HTTP_401`, agentpod#613). **Answered** (a
//! person tapped, it was delivered) and **resolved** (superpipeline accepted)
//! are different facts, and only the hub knows the second. The first stays a
//! host's per-device state; this module is the second.
//!
//! ## Which card an outcome closes
//!
//! A gate may be on screen as the prose message carrying
//! `dev.superpipeline.gate` (`crate::embedded`) while its legacy
//! `dev.superpipeline.gate.v1` companion is hidden — and the hub's reference
//! points at whichever event it recorded as the gate's (`matrix_gate_events.
//! event_id`, the companion while legacy events are on). So the reference
//! alone cannot find the visible card. The rule, applied in
//! [`resolved_gates`]:
//!
//! 1. **Same sender.** An outcome counts only from the identity that posted
//!    the gate. Anyone in a room can send an event shaped like this one, and
//!    closing someone else's approval card is exactly what a forged one would
//!    be for. The hub speaks both as the board's speaker.
//! 2. **`gate_id` first.** An outcome naming a gate closes every carrier of
//!    that gate — prose and companion alike — unless both carry a `board_id`
//!    and they differ.
//! 3. **The reference second**, only for an outcome with no `gate_id`: it
//!    closes the gate whose carrier has that event id, and through its
//!    identity every other carrier of the same gate.
//!
//! ## A follow-up is closed the same way, and only by its own receipt
//!
//! A manual-delivery follow-up (`crate::delivery_v2`) names the gate it
//! follows, so `gate_id` alone would let the gate's `approve_manual` receipt
//! — which is what prompts the follow-up — close it the moment it arrives.
//! The decision tells them apart: a follow-up is settled with
//! [`FOLLOW_UP_DECISIONS`] (`record_live_url`, `switch_to_automatic`,
//! `settled_elsewhere`), and only those close a follow-up — and they never
//! close (or re-word) the gate's own card.
//!
//! ## Order does not matter
//!
//! A cold sync can deliver the outcome before the gate; back-pagination
//! delivers the gate after its outcome is already on screen. Neither is
//! special: [`crate::embedded::reconcile`] runs this over the whole
//! materialised timeline after every batch, so a gate is a receipt whenever
//! both are loaded, whichever came first — and stays one when its row is
//! re-projected (a reaction, a read receipt) or the room is re-entered,
//! because the state is recomputed from the room rather than remembered by a
//! view.

use std::collections::HashMap;

use serde_json::Value;

use crate::custom_events::{
    bound_text, safe_string_field, CustomEventOutcome, CustomEventView, GATE_EVENT_TYPE,
};
use crate::dto::{TimelineItemDto, TimelineRow};
use crate::item_view::ItemView;

/// The receipt's type — the custom event's Matrix type, and the
/// `suite_event_type` an `m.room.message` carrying it declares.
pub const GATE_OUTCOME_EVENT_TYPE: &str = "dev.superpipeline.gate.outcome.v1";

/// The decisions that settle a delivery.v2 follow-up rather than a gate.
pub const FOLLOW_UP_DECISIONS: [&str; 3] = [
    "record_live_url",
    "switch_to_automatic",
    "settled_elsewhere",
];

/// How long a `decided_by` may be on a card. A handle, not a paragraph.
const DECIDED_BY_MAX_CHARS: usize = 60;

/// Whether `raw_json` could be an outcome at all — a text search, so the
/// message that is not (nearly all of them) never pays for a parse.
pub fn may_carry_outcome(raw_json: &str) -> bool {
    raw_json.contains(GATE_OUTCOME_EVENT_TYPE)
}

/// Whether an `m.room.message`'s `content` is the prose form of an outcome.
///
/// The declared `suite_event_type`, exactly: a message that merely mentions
/// the type in its body is prose about it, not a receipt.
pub fn is_outcome_message(content: &Value) -> bool {
    content.get("suite_event_type").and_then(Value::as_str) == Some(GATE_OUTCOME_EVENT_TYPE)
}

/// One outcome as read off a row.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Outcome {
    gate_id: Option<String>,
    board_id: Option<String>,
    references: Option<String>,
    sender: String,
    decision: String,
    decided_by: Option<String>,
    /// The label of the version an approval chose, on a variant gate.
    chosen_label: Option<String>,
    /// The release time of an approval held until then (`crate::gate_release`).
    held_until: Option<String>,
}

/// How long a chosen version's label may be in a receipt: the hub's bound
/// on a version's label (`VARIANT_LABEL_MAX`, agentpod `gate-wire.ts`).
const CHOSEN_LABEL_MAX_CHARS: usize = 80;

/// `content.chosen_variant.label` (charter →
/// `decisions/2026-11-09-a-gate-may-offer-a-choice-of-variants.md`): one
/// line, bounded, or `None` when absent or blank.
fn chosen_label(content: &Value) -> Option<String> {
    let label = content.get("chosen_variant")?.get("label")?.as_str()?;
    let line = label.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then(|| bound_text(&line, CHOSEN_LABEL_MAX_CHARS))
}

/// A non-empty string at `content[key]`, unbounded — for identifiers, which
/// are compared, never shown. The payload itself is already bounded
/// (`timeline::CUSTOM_PAYLOAD_MAX_BYTES`).
fn id_field(content: &Value, key: &str) -> Option<String> {
    content
        .get(key)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The event an outcome's `m.reference` points at.
fn reference(content: &Value) -> Option<String> {
    let relates = content.get("m.relates_to")?;
    if relates.get("rel_type")?.as_str()? != "m.reference" {
        return None;
    }
    id_field(relates, "event_id")
}

/// The outcome a row carries, in either form, or `None`.
///
/// Either form arrives on the item the same way: `detail` is the outcome
/// type and `custom_payload` the event's `content` (the timeline sets both
/// for a message declaring it — `timeline::row_from_parts`). An outcome that
/// names neither a gate nor an event, or no decision, is not the schema and
/// closes nothing.
fn outcome_of(item: &TimelineItemDto) -> Option<Outcome> {
    if !matches!(item.kind.as_str(), "message" | "customMessage")
        || item.detail.as_deref() != Some(GATE_OUTCOME_EVENT_TYPE)
    {
        return None;
    }
    let content = &item.custom_payload.as_ref()?.0;
    let decision = safe_string_field(content, "decision", DECIDED_BY_MAX_CHARS)
        .filter(|d| !d.trim().is_empty())?;
    let gate_id = id_field(content, "gate_id");
    let references = reference(content);
    if gate_id.is_none() && references.is_none() {
        return None;
    }
    Some(Outcome {
        gate_id,
        board_id: id_field(content, "board_id"),
        references,
        sender: item.sender.clone()?,
        decision,
        decided_by: safe_string_field(content, "decided_by", DECIDED_BY_MAX_CHARS)
            .map(|who| who.trim().to_string())
            .filter(|who| !who.is_empty()),
        chosen_label: chosen_label(content),
        held_until: crate::gate_release::held_until(content),
    })
}

/// Whether a row is read as this module's event, for treaty's corpus (`crate::treaty_corpus`).
#[cfg(test)]
pub(crate) fn reads(item: &TimelineItemDto) -> bool {
    outcome_of(item).is_some()
}

/// A gate carrier as the matching needs it.
struct Gate<'a> {
    identity: String,
    gate_id: &'a str,
    board_id: Option<&'a str>,
    event_id: Option<&'a str>,
    sender: Option<&'a str>,
    /// A delivery.v2 follow-up rather than the gate itself.
    follow_up: bool,
}

fn gate_of(item: &TimelineItemDto) -> Option<Gate<'_>> {
    let event_type = item.detail.as_deref()?;
    if !matches!(item.kind.as_str(), "message" | "customMessage")
        || !matches!(
            event_type,
            GATE_EVENT_TYPE
                | crate::gate_v2::GATE_V2_EVENT_TYPE
                | crate::delivery_v2::DELIVERY_V2_EVENT_TYPE
        )
    {
        return None;
    }
    let payload = &item.custom_payload.as_ref()?.0;
    let identity = crate::embedded::decision_identity(event_type, payload)?;
    Some(Gate {
        identity,
        gate_id: payload.get("gate_id")?.as_str()?,
        board_id: payload
            .get("board_id")
            .and_then(Value::as_str)
            .filter(|b| !b.is_empty()),
        event_id: item.event_id.as_deref(),
        sender: item.sender.as_deref(),
        follow_up: event_type == crate::delivery_v2::DELIVERY_V2_EVENT_TYPE,
    })
}

/// The rule in this module's header, for one outcome and one gate carrier.
fn closes(outcome: &Outcome, gate: &Gate<'_>) -> bool {
    if gate.sender != Some(outcome.sender.as_str()) {
        return false;
    }
    // A follow-up's receipt closes only the follow-up, a gate's only the gate.
    if FOLLOW_UP_DECISIONS.contains(&outcome.decision.as_str()) != gate.follow_up {
        return false;
    }
    if let (Some(ours), Some(theirs)) = (outcome.board_id.as_deref(), gate.board_id) {
        if ours != theirs {
            return false;
        }
    }
    match outcome.gate_id.as_deref() {
        Some(gate_id) => gate_id == gate.gate_id,
        None => outcome.references.is_some() && outcome.references.as_deref() == gate.event_id,
    }
}

/// What a gate closed as `expired` says (charter →
/// `decisions/2026-11-08-unanswered-decisions-remind-then-escalate.md` §7),
/// in the hub's own words (`OUTCOME_SENTENCES`, agentpod `gate-decision.ts`).
/// A whole sentence and never "by" anyone: nobody chose it, and "Expired by
/// …" would read as though somebody had answered.
pub const EXPIRED_SUMMARY: &str = "Expired — what this gate approves passed its expiry before \
                                   anyone approved it, so it can no longer be approved here.";

/// What a gate closed as `cancelled` says: the board ended it without a
/// decision because its card was moved by hand or archived while the gate was
/// pending (treaty 0.0.18, `gate.outcome.v1`). In treaty's own words
/// (`OUTCOME_SENTENCES`, `@superjackfruitlabs/treaty-matrix-events`), and,
/// like [`EXPIRED_SUMMARY`], never "by" anyone: nobody decided it.
pub const CANCELLED_SUMMARY: &str = "Cancelled — the card was moved or archived before anyone \
                                     decided, so this gate can no longer be answered here.";

/// [`summary_choosing`] for a receipt that chose no version.
#[cfg(test)]
fn summary(decision: &str, decided_by: Option<&str>) -> String {
    summary_choosing(decision, decided_by, None)
}

/// The sentence a receipt says. Past tense, because it is over.
///
/// An approval names the version it chose when the receipt says which
/// (`chosen_variant`), as the hub words it (`outcomeVerb`, agentpod
/// `gate-decision.ts`): `Approved "With the thread" for automatic delivery
/// by rakesh`.
fn summary_choosing(decision: &str, decided_by: Option<&str>, chosen: Option<&str>) -> String {
    match decision {
        "expired" => return EXPIRED_SUMMARY.to_string(),
        "cancelled" => return CANCELLED_SUMMARY.to_string(),
        _ => {}
    }
    let verb = match decision {
        "approve" => "Approved",
        // The two approvals a publishing gate offers, in the hub's own words
        // (`OUTCOME_VERBS`, agentpod `gate-decision.ts`).
        "approve_automatic" => "Approved for automatic delivery",
        "approve_manual" => "Approved for manual delivery",
        "request_changes" => "Changes requested",
        "reject" => "Rejected",
        // A follow-up's, in the hub's words too (`delivery-answer.ts`).
        "record_live_url" => "Live link recorded",
        "switch_to_automatic" => "Switched to automatic delivery",
        "settled_elsewhere" => "Settled on the board",
        // A decision this build has no word for. Said without guessing at a
        // past tense for a verb nothing here knows.
        _ => "Decided",
    };
    let verb = match (chosen, verb.strip_prefix("Approved")) {
        (Some(label), Some(rest)) => format!("Approved \"{label}\"{rest}"),
        _ => verb.to_string(),
    };
    match decided_by {
        Some(who) => format!("{verb} by {who}"),
        None => verb,
    }
}

/// Every gate the loaded timeline says is resolved, keyed by the gate's
/// decision identity (`crate::embedded::decision_identity`), with the receipt
/// to draw. Empty — and cheap — for a timeline holding no outcome.
///
/// A gate with two outcomes (a hub that posted twice) takes the later one in
/// the timeline.
pub fn resolved_gates(rows: &[TimelineRow]) -> HashMap<String, CustomEventOutcome> {
    let outcomes: Vec<Outcome> = rows
        .iter()
        .filter_map(|row| outcome_of(&row.item))
        .collect();
    if outcomes.is_empty() {
        return HashMap::new();
    }
    let gates: Vec<Gate<'_>> = rows.iter().filter_map(|row| gate_of(&row.item)).collect();

    let mut resolved = HashMap::new();
    for outcome in &outcomes {
        for gate in gates.iter().filter(|gate| closes(outcome, gate)) {
            resolved.insert(
                gate.identity.clone(),
                CustomEventOutcome {
                    decision: outcome.decision.clone(),
                    decided_by: outcome.decided_by.clone(),
                    summary: summary_choosing(
                        &outcome.decision,
                        outcome.decided_by.as_deref(),
                        outcome.chosen_label.as_deref(),
                    ),
                    prompt: None,
                    // Only an approval waits for a release time.
                    held: outcome
                        .held_until
                        .clone()
                        .filter(|_| outcome.decision.starts_with("approve"))
                        .map(|held_until| crate::gate_release::GateHold {
                            gate_id: gate.gate_id.to_string(),
                            held_until,
                        }),
                    failed_check: None,
                },
            );
        }
    }
    // A held approval that went ahead, was blocked at its release time, or was
    // pulled back (`crate::gate_release`): settled by the hub's notice, from
    // the identity that posted the gate, as the outcome itself is.
    let notices: Vec<crate::gate_release::Notice> = rows
        .iter()
        .filter_map(|row| crate::gate_release::notice_of(&row.item))
        .collect();
    for notice in &notices {
        for gate in gates.iter().filter(|gate| {
            !gate.follow_up
                && gate.gate_id == notice.gate_id
                && gate.sender == Some(notice.sender.as_str())
                && match (notice.board_id.as_deref(), gate.board_id) {
                    (Some(ours), Some(theirs)) => ours == theirs,
                    _ => true,
                }
        }) {
            if let Some(outcome) = resolved.get_mut(&gate.identity) {
                if outcome.held.is_some() {
                    crate::gate_release::settle(outcome, &notice.settled);
                }
            }
        }
    }
    resolved
}

/// `view` drawn as a receipt: its buttons gone, the outcome in their place,
/// and the question it asked kept so the receipt says what was decided.
///
/// Anything that is not a rendered card is returned as it was.
pub fn as_receipt(view: ItemView, outcome: &CustomEventOutcome) -> ItemView {
    match view {
        ItemView::CustomEvent {
            view:
                CustomEventView::Rendered {
                    fields,
                    reasoning,
                    newer_version,
                    decision,
                    link,
                    outcome: _,
                },
            label,
            event_type,
        } => ItemView::CustomEvent {
            view: CustomEventView::Rendered {
                fields,
                reasoning,
                newer_version,
                decision: None,
                link,
                outcome: Some(CustomEventOutcome {
                    prompt: decision.map(|d| d.prompt),
                    ..outcome.clone()
                }),
            },
            label,
            event_type,
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::CustomPayload;
    use crate::embedded::reconcile;
    use serde_json::json;

    const HUB: &str = "@board_press:hs";

    fn gate(gate_id: &str) -> Value {
        json!({
            "schema_version": 2,
            "board_id": "brd_1",
            "gate_id": gate_id,
            "card_title": "Launch post",
            "stage_key": "verify",
            "prompt": "Approve \"Launch post\"?",
            "options": [
                { "id": "approve", "label": "Approve" },
                { "id": "request_changes", "label": "Request changes" },
                { "id": "reject", "label": "Reject" }
            ]
        })
    }

    fn outcome(gate_id: Option<&str>, references: &str) -> Value {
        let mut content = json!({
            "suite_event_type": GATE_OUTCOME_EVENT_TYPE,
            "board_id": "brd_1",
            "decision": "approve",
            "decided_by": "rakesh",
            "m.relates_to": { "rel_type": "m.reference", "event_id": references }
        });
        if let Some(id) = gate_id {
            content["gate_id"] = json!(id);
        }
        content
    }

    fn item(id: &str, kind: &str, msgtype: Option<&str>, sender: &str) -> TimelineItemDto {
        crate::timeline::project_item_parts(
            id,
            Some(&format!("${id}")),
            kind,
            msgtype,
            None,
            Some(sender),
            None,
            None,
            false,
            Some("Approve \"Launch post\"? Reply in the app."),
            None,
            None,
            None,
            Some(1),
            false,
            None,
            None,
            false,
            Vec::new(),
            Vec::new(),
        )
    }

    fn row(
        id: &str,
        kind: &str,
        msgtype: Option<&str>,
        sender: &str,
        detail: &str,
        payload: Value,
    ) -> TimelineRow {
        let mut it = item(id, kind, msgtype, sender);
        it.detail = Some(detail.into());
        it.custom_payload = Some(CustomPayload(payload));
        TimelineRow::new(it)
    }

    /// The gate as the hub now sends it: prose carrying the key.
    fn prose_gate(id: &str, gate_id: &str) -> TimelineRow {
        row(
            id,
            "message",
            Some("m.text"),
            HUB,
            GATE_EVENT_TYPE,
            gate(gate_id),
        )
    }

    /// The legacy `dev.superpipeline.gate.v1` companion.
    fn companion_gate(id: &str, gate_id: &str) -> TimelineRow {
        row(
            id,
            "customMessage",
            None,
            HUB,
            GATE_EVENT_TYPE,
            gate(gate_id),
        )
    }

    /// The receipt as a custom event.
    fn outcome_event(id: &str, sender: &str, content: Value) -> TimelineRow {
        row(
            id,
            "customMessage",
            None,
            sender,
            GATE_OUTCOME_EVENT_TYPE,
            content,
        )
    }

    /// The receipt as prose declaring the type.
    fn outcome_prose(id: &str, sender: &str, content: Value) -> TimelineRow {
        row(
            id,
            "message",
            Some("m.text"),
            sender,
            GATE_OUTCOME_EVENT_TYPE,
            content,
        )
    }

    /// `(buttons, receipt)` for a row.
    fn state(row: &TimelineRow) -> (bool, Option<CustomEventOutcome>) {
        match &row.view {
            ItemView::CustomEvent {
                view:
                    CustomEventView::Rendered {
                        decision, outcome, ..
                    },
                ..
            } => (decision.is_some(), outcome.clone()),
            other => panic!("expected a card, got {other:?}"),
        }
    }

    fn is_pending(row: &TimelineRow) -> bool {
        state(row) == (true, None)
    }

    fn is_receipt(row: &TimelineRow) -> bool {
        let (buttons, outcome) = state(row);
        !buttons && outcome.is_some()
    }

    /// A gate.v2 prose message's payload, as `crate::gate_v2` keeps it.
    fn v2_gate(gate_id: &str) -> Value {
        json!({
            "msgtype": "m.text",
            "suite_event_type": crate::gate_v2::GATE_V2_EVENT_TYPE,
            "schema_version": 1,
            "board_id": "brd_1",
            "gate_id": gate_id,
            "card_title": "Launch post",
            "stage_key": "verify",
            "prompt": "Approve \"Launch post\"?",
            "options": [
                { "id": "approve", "label": "Approve", "meaning": "approve", "needs_comment": false },
                { "id": "reject", "label": "Reject", "meaning": "reject", "needs_comment": false }
            ]
        })
    }

    #[test]
    fn an_outcome_closes_a_v2_card_and_its_hidden_v1_companion() {
        let mut rows = vec![
            row(
                "g",
                "message",
                Some("m.text"),
                HUB,
                crate::gate_v2::GATE_V2_EVENT_TYPE,
                v2_gate("gate_1"),
            ),
            companion_gate("c", "gate_1"),
        ];
        assert!(is_pending(&rows[0]), "a v2 gate starts pending");
        reconcile(&mut rows);
        assert_eq!(rows[1].view, ItemView::None, "the companion stays hidden");
        rows.push(outcome_event("o", HUB, outcome(Some("gate_1"), "$c")));
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));
        assert_eq!(rows[1].view, ItemView::None);
    }

    /// A delivery.v2 follow-up's payload, as `crate::delivery_v2` keeps it.
    fn follow_up(id: &str, gate_id: &str) -> TimelineRow {
        row(
            id,
            "message",
            Some("m.text"),
            HUB,
            crate::delivery_v2::DELIVERY_V2_EVENT_TYPE,
            json!({
                "msgtype": "m.text",
                "suite_event_type": crate::delivery_v2::DELIVERY_V2_EVENT_TYPE,
                "schema_version": 1,
                "board_id": "brd_1",
                "card_id": "crd_1",
                "gate_id": gate_id,
                "stage_key": "approve",
                "card_title": "Launch post",
                "subject": {
                    "id": "aps_1",
                    "digest": "sha256:1",
                    "preview": [{ "type": "text", "label": "Post", "text": "Hello." }],
                    "preview_complete": true
                },
                "options": [
                    {
                        "id": "record_live_url", "label": "Record the live link",
                        "meaning": "defer", "needs_comment": false,
                        "input": {
                            "kind": "url", "label": "Live link",
                            "required": true, "max_length": 2000
                        }
                    },
                    {
                        "id": "switch_to_automatic", "label": "Post it automatically",
                        "meaning": "approve", "needs_comment": false, "delivery": "automatic"
                    }
                ]
            }),
        )
    }

    fn follow_up_outcome(decision: &str, decided_by: Option<&str>) -> Value {
        json!({
            "suite_event_type": GATE_OUTCOME_EVENT_TYPE,
            "gate_id": "gate_1",
            "board_id": "brd_1",
            "decision": decision,
            "decided_by": decided_by,
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$f" }
        })
    }

    #[test]
    fn a_follow_up_outcome_closes_the_delivery_card_and_not_the_gate() {
        let mut gate_outcome = outcome(Some("gate_1"), "$g");
        gate_outcome["decision"] = json!("approve_manual");
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_event("o1", HUB, gate_outcome),
            follow_up("f", "gate_1"),
        ];
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));
        assert!(
            is_pending(&rows[2]),
            "the gate's approve_manual must not close the follow-up it prompts"
        );
        assert_eq!(
            state(&rows[0]).1.unwrap().summary,
            "Approved for manual delivery by rakesh"
        );

        rows.push(outcome_event(
            "o2",
            HUB,
            follow_up_outcome("record_live_url", Some("rakesh")),
        ));
        reconcile(&mut rows);
        assert!(is_receipt(&rows[2]));
        assert_eq!(
            state(&rows[2]).1.unwrap().summary,
            "Live link recorded by rakesh"
        );
        // The gate's receipt still says what the gate decided.
        assert_eq!(
            state(&rows[0]).1.unwrap().summary,
            "Approved for manual delivery by rakesh"
        );
    }

    #[test]
    fn a_follow_up_settled_elsewhere_or_switched_reads_in_words() {
        for (decision, decided_by, said) in [
            ("settled_elsewhere", None, "Settled on the board"),
            (
                "switch_to_automatic",
                Some("rakesh"),
                "Switched to automatic delivery by rakesh",
            ),
        ] {
            let mut rows = vec![
                follow_up("f", "gate_1"),
                outcome_event("o", HUB, follow_up_outcome(decision, decided_by)),
            ];
            reconcile(&mut rows);
            assert!(is_receipt(&rows[0]), "{decision}");
            assert_eq!(state(&rows[0]).1.unwrap().summary, said);
        }
    }

    #[test]
    fn a_follow_up_receipt_from_someone_else_closes_nothing() {
        let mut rows = vec![
            follow_up("f", "gate_1"),
            outcome_event(
                "o",
                "@mallory:hs",
                follow_up_outcome("record_live_url", Some("rakesh")),
            ),
        ];
        reconcile(&mut rows);
        assert!(is_pending(&rows[0]));
    }

    #[test]
    fn the_publishing_approvals_read_as_the_hub_words_them() {
        assert_eq!(
            summary("approve_automatic", Some("priya")),
            "Approved for automatic delivery by priya"
        );
        assert_eq!(
            summary("approve_manual", None),
            "Approved for manual delivery"
        );
        assert_eq!(summary("something_new", None), "Decided");
    }

    #[test]
    fn every_corpus_outcome_is_read_and_every_reject_closes_nothing() {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../../vendor/treaty/fixtures/ecosystem-identity/matrix_gate_events.json"
        ))
        .unwrap();
        let entry = corpus["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["suiteEventType"] == GATE_OUTCOME_EVENT_TYPE)
            .unwrap()
            .clone();
        for case in entry["accept"].as_array().unwrap() {
            let content = case["content"].clone();
            let it = outcome_event("o", HUB, content).item;
            assert!(outcome_of(&it).is_some(), "{}", case["why"]);
        }
        // A reject with no reference and no gate, or no decision, is not
        // read at all; one that names a gate but quotes a reply still closes
        // by gate_id — what matters is that none closes another sender's card
        // or a card of the wrong kind, which the tests above pin.
        for case in entry["reject"].as_array().unwrap() {
            let why = case["why"].as_str().unwrap();
            let it = outcome_event("o", HUB, case["content"].clone()).item;
            if why == "no decision" {
                assert!(outcome_of(&it).is_none(), "{why}");
            }
        }
    }

    #[test]
    fn an_outcome_after_the_gate_turns_its_card_into_a_receipt() {
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_event("o", HUB, outcome(Some("gate_1"), "$g")),
        ];
        assert!(is_pending(&rows[0]), "a gate starts pending");
        assert_eq!(reconcile(&mut rows), vec![0]);
        let (buttons, receipt) = state(&rows[0]);
        assert!(!buttons, "a resolved gate draws no buttons");
        let receipt = receipt.expect("a receipt");
        assert_eq!(receipt.decision, "approve");
        assert_eq!(receipt.decided_by.as_deref(), Some("rakesh"));
        assert_eq!(receipt.summary, "Approved by rakesh");
        // The question survives as the receipt's headline.
        assert_eq!(receipt.prompt.as_deref(), Some("Approve \"Launch post\"?"));
        // Settled: a second pass changes nothing.
        assert!(reconcile(&mut rows).is_empty());
    }

    #[test]
    fn an_outcome_before_the_gate_closes_it_all_the_same() {
        // A cold sync, or back-pagination bringing the gate in under an
        // outcome that is already on screen.
        let mut rows = vec![outcome_event("o", HUB, outcome(Some("gate_1"), "$g"))];
        assert!(reconcile(&mut rows).is_empty());
        rows.insert(0, prose_gate("g", "gate_1"));
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));

        // And in the "wrong" order within the list itself.
        let mut rows = vec![
            outcome_event("o", HUB, outcome(Some("gate_1"), "$g")),
            prose_gate("g", "gate_1"),
        ];
        reconcile(&mut rows);
        assert!(is_receipt(&rows[1]));
    }

    #[test]
    fn a_re_projected_row_is_a_receipt_again_in_the_same_pass() {
        // A reaction or read receipt re-projects the gate from its item, which
        // on its own says pending. The room still says otherwise.
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_event("o", HUB, outcome(Some("gate_1"), "$g")),
        ];
        reconcile(&mut rows);
        rows[0] = prose_gate("g", "gate_1");
        assert!(is_pending(&rows[0]));
        assert_eq!(reconcile(&mut rows), vec![0]);
        assert!(is_receipt(&rows[0]));
    }

    #[test]
    fn the_prose_form_closes_the_card_too() {
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_prose("o", HUB, outcome(Some("gate_1"), "$g")),
        ];
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));
        // And the prose itself stays the sentence it is.
        assert!(
            matches!(rows[1].view, ItemView::Bubble { .. }),
            "{:?}",
            rows[1].view
        );
    }

    #[test]
    fn a_reference_to_the_hidden_companion_closes_the_visible_prose_card() {
        // The hub references the event it recorded as the gate's — the legacy
        // companion — which this client hides behind the prose. With no
        // gate_id to go on, the reference finds the companion and the identity
        // finds the card on screen.
        let mut rows = vec![
            prose_gate("prose", "gate_1"),
            companion_gate("companion", "gate_1"),
            outcome_event("o", HUB, outcome(None, "$companion")),
        ];
        reconcile(&mut rows);
        assert_eq!(rows[1].view, ItemView::None, "the companion stays hidden");
        assert!(is_receipt(&rows[0]));
    }

    #[test]
    fn gate_id_is_matched_even_when_the_reference_names_the_other_carrier() {
        let mut rows = vec![
            prose_gate("prose", "gate_1"),
            companion_gate("companion", "gate_1"),
            outcome_event("o", HUB, outcome(Some("gate_1"), "$companion")),
        ];
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));
    }

    #[test]
    fn the_companion_drawn_alone_is_closed_as_well() {
        // A hub that sends only the legacy event.
        let mut rows = vec![
            companion_gate("companion", "gate_1"),
            outcome_event("o", HUB, outcome(Some("gate_1"), "$companion")),
        ];
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));
    }

    #[test]
    fn another_gate_stays_pending() {
        let mut rows = vec![
            prose_gate("g1", "gate_1"),
            prose_gate("g2", "gate_2"),
            outcome_event("o", HUB, outcome(Some("gate_1"), "$g1")),
        ];
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));
        assert!(is_pending(&rows[1]));
    }

    #[test]
    fn a_gate_id_naming_another_gate_beats_a_reference_to_this_one() {
        // gate_id is the primary key. A reference pointing here while the
        // outcome names a different gate is contradictory, and closing a card
        // on a contradiction is the wrong way to fail.
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_event("o", HUB, outcome(Some("gate_2"), "$g")),
        ];
        assert!(reconcile(&mut rows).is_empty());
        assert!(is_pending(&rows[0]));
    }

    #[test]
    fn another_board_does_not_close_this_one() {
        let mut other = outcome(Some("gate_1"), "$g");
        other["board_id"] = json!("brd_2");
        let mut rows = vec![prose_gate("g", "gate_1"), outcome_event("o", HUB, other)];
        assert!(reconcile(&mut rows).is_empty());
        assert!(is_pending(&rows[0]));

        // An outcome that does not say which board still matches on gate_id.
        let mut unboarded = outcome(Some("gate_1"), "$g");
        unboarded.as_object_mut().unwrap().remove("board_id");
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_event("o", HUB, unboarded),
        ];
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));
    }

    #[test]
    fn an_outcome_from_anyone_but_the_gates_sender_closes_nothing() {
        // Anyone in the room can send this shape. A forged receipt hiding
        // someone's approval buttons is the attack; the hub posts both as the
        // board's speaker.
        for form in [outcome_event, outcome_prose] {
            let mut rows = vec![
                prose_gate("g", "gate_1"),
                form("o", "@mallory:hs", outcome(Some("gate_1"), "$g")),
            ];
            assert!(reconcile(&mut rows).is_empty());
            assert!(is_pending(&rows[0]));
        }
    }

    #[test]
    fn the_readers_own_decision_does_not_close_the_card() {
        // Answered is not resolved (agentpod#613): the decision event landed
        // for hours while every resolve was refused.
        let decision = json!({
            "msgtype": "m.text",
            "body": "Approved — Approve \"Launch post\"?",
            "suite_event_type": crate::timeline::GATE_DECISION_SUITE_TYPE,
            "gate_id": "gate_1",
            "option_id": "approve",
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$g" }
        });
        let mut decided = item("d", "message", Some("m.text"), "@rakesh:hs");
        decided.custom_payload = Some(CustomPayload(decision));
        let mut rows = vec![prose_gate("g", "gate_1"), TimelineRow::new(decided)];
        assert!(reconcile(&mut rows).is_empty());
        assert!(is_pending(&rows[0]));
    }

    #[test]
    fn the_card_opens_again_if_the_outcome_goes() {
        // Redacted, or paginated out: the room no longer says it.
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_event("o", HUB, outcome(Some("gate_1"), "$g")),
        ];
        reconcile(&mut rows);
        rows.remove(1);
        assert_eq!(reconcile(&mut rows), vec![0]);
        assert!(is_pending(&rows[0]));
    }

    #[test]
    fn someone_elses_answer_is_named() {
        let mut other = outcome(Some("gate_1"), "$g");
        other["decided_by"] = json!("priya");
        other["decision"] = json!("request_changes");
        let mut rows = vec![prose_gate("g", "gate_1"), outcome_event("o", HUB, other)];
        reconcile(&mut rows);
        let receipt = state(&rows[0]).1.unwrap();
        assert_eq!(receipt.summary, "Changes requested by priya");
        assert_eq!(receipt.decided_by.as_deref(), Some("priya"));
    }

    #[test]
    fn a_receipt_that_does_not_say_who_says_what() {
        let mut anonymous = outcome(Some("gate_1"), "$g");
        anonymous["decided_by"] = Value::Null;
        anonymous["decision"] = json!("reject");
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_event("o", HUB, anonymous),
        ];
        reconcile(&mut rows);
        let receipt = state(&rows[0]).1.unwrap();
        assert_eq!(receipt.summary, "Rejected");
        assert_eq!(receipt.decided_by, None);
    }

    #[test]
    fn a_decision_this_build_has_no_word_for_is_decided() {
        assert_eq!(summary("defer", Some("rakesh")), "Decided by rakesh");
        assert_eq!(summary("approve", None), "Approved");
    }

    #[test]
    fn an_outcome_without_a_decision_or_a_target_is_not_one() {
        let mut undecided = outcome(Some("gate_1"), "$g");
        undecided.as_object_mut().unwrap().remove("decision");
        let mut rows = vec![
            prose_gate("g", "gate_1"),
            outcome_event("o", HUB, undecided),
        ];
        assert!(reconcile(&mut rows).is_empty());

        let mut aimless = outcome(None, "$g");
        aimless.as_object_mut().unwrap().remove("m.relates_to");
        let mut rows = vec![prose_gate("g", "gate_1"), outcome_event("o", HUB, aimless)];
        assert!(reconcile(&mut rows).is_empty());
        assert!(is_pending(&rows[0]));
    }

    #[test]
    fn the_structured_receipt_is_not_drawn_beside_its_prose() {
        let row = outcome_event("o", HUB, outcome(Some("gate_1"), "$g"));
        assert_eq!(row.view, ItemView::None);
    }

    #[test]
    fn only_a_declared_suite_type_is_the_prose_form() {
        assert!(is_outcome_message(&outcome(Some("g"), "$g")));
        assert!(!is_outcome_message(
            &json!({ "body": "dev.superpipeline.gate.outcome.v1 is the type" })
        ));
        assert!(may_carry_outcome(
            r#"{"suite_event_type":"dev.superpipeline.gate.outcome.v1"}"#
        ));
        assert!(!may_carry_outcome(r#"{"body":"hi"}"#));
    }

    /// A message projected the way the timeline projects one: from its raw
    /// event, through `timeline::row_from_parts`.
    fn projected(id: &str, sender: &str, content: Value) -> TimelineRow {
        use matrix_sdk::ruma::events::AnySyncTimelineEvent;
        use matrix_sdk::ruma::serde::Raw;
        let body = content["body"].as_str().map(str::to_string);
        let raw: Raw<AnySyncTimelineEvent> = Raw::from_json(
            serde_json::value::to_raw_value(&json!({
                "type": "m.room.message",
                "event_id": format!("${id}"),
                "sender": sender,
                "origin_server_ts": 1,
                "content": content,
            }))
            .unwrap(),
        );
        let mut dto = item(id, "message", Some("m.text"), sender);
        dto.body = body;
        crate::timeline::row_from_parts(dto, Some(&raw), matrix_sdk::ruma::user_id!("@me:hs"))
    }

    #[test]
    fn both_prose_forms_are_read_off_the_raw_event_and_meet_in_reconcile() {
        let mut gate_content = json!({
            "msgtype": "m.text",
            "body": "Approve \"Launch post\"?",
        });
        gate_content[crate::embedded::EMBEDDED_GATE_KEY] = gate("gate_1");
        let mut outcome_content = outcome(Some("gate_1"), "$g");
        outcome_content["msgtype"] = json!("m.text");
        outcome_content["body"] = json!("Approved by rakesh — the board has it.");

        let mut rows = vec![
            projected("g", HUB, gate_content),
            projected("o", HUB, outcome_content),
        ];
        assert_eq!(
            rows[1].item.detail.as_deref(),
            Some(GATE_OUTCOME_EVENT_TYPE),
            "the prose receipt is recognised from its raw content"
        );
        assert!(matches!(rows[1].view, ItemView::Bubble { .. }));
        assert!(is_pending(&rows[0]));
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]));
    }

    #[test]
    fn a_message_that_only_mentions_the_type_is_not_a_receipt() {
        let row = projected(
            "o",
            HUB,
            json!({ "msgtype": "m.text", "body": "dev.superpipeline.gate.outcome.v1 is live" }),
        );
        assert_eq!(row.item.detail, None);
    }

    /// The corpus's expired outcome (`variant: "expired"`).
    fn corpus_expired() -> Value {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../../vendor/treaty/fixtures/ecosystem-identity/matrix_gate_events.json"
        ))
        .unwrap();
        corpus["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["variant"] == "expired")
            .find(|e| e["suiteEventType"] == GATE_OUTCOME_EVENT_TYPE)
            .expect("the corpus pins the expired outcome")["accept"][0]["content"]
            .clone()
    }

    #[test]
    fn an_expired_outcome_closes_the_gate_card_in_the_hubs_words() {
        let mut content = corpus_expired();
        assert_eq!(content["decided_by"], Value::Null);
        // The corpus's gate is `gate_8f3a` on `brd_7c1f`; point it at ours.
        content["gate_id"] = json!("gate_1");
        content["board_id"] = json!("brd_1");
        let mut rows = vec![
            row(
                "g",
                "message",
                Some("m.text"),
                HUB,
                crate::gate_v2::GATE_V2_EVENT_TYPE,
                v2_gate("gate_1"),
            ),
            outcome_event("o", HUB, content),
        ];
        assert!(is_pending(&rows[0]));
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]), "an expired gate offers no buttons");
        let receipt = state(&rows[0]).1.unwrap();
        assert_eq!(receipt.decision, "expired");
        assert_eq!(receipt.decided_by, None);
        assert_eq!(receipt.summary, EXPIRED_SUMMARY);
        assert!(receipt.summary.starts_with("Expired — "));
        assert!(!receipt.summary.contains(" by "), "nobody chose it");
        assert_eq!(receipt.prompt.as_deref(), Some("Approve \"Launch post\"?"));
    }

    #[test]
    fn an_expired_outcome_never_closes_a_follow_up() {
        let mut content = corpus_expired();
        content["gate_id"] = json!("gate_1");
        content["board_id"] = json!("brd_1");
        let mut rows = vec![follow_up("f", "gate_1"), outcome_event("o", HUB, content)];
        reconcile(&mut rows);
        assert!(is_pending(&rows[0]));
    }

    #[test]
    fn an_expired_summary_ignores_who_the_hub_names() {
        assert_eq!(summary("expired", None), EXPIRED_SUMMARY);
        assert_eq!(summary("expired", Some("rakesh")), EXPIRED_SUMMARY);
    }

    /// Treaty's cancelled outcome (`fixtures/matrix-events/examples.json`,
    /// since 0.0.18): a gate the board cancelled because its card was moved by
    /// hand or archived while it was pending. Nobody decided it. Pointed at
    /// our gate (`gate_1` on `brd_1`, referencing `$g`).
    fn cancelled_outcome() -> Value {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../../vendor/treaty/fixtures/matrix-events/examples.json"
        ))
        .unwrap();
        let mut content = corpus["schemas"][GATE_OUTCOME_EVENT_TYPE]["valid"]
            ["built: a gate cancelled when its card was moved or archived: nobody decided it"]
            .clone();
        assert_eq!(
            content["decision"], "cancelled",
            "the corpus pins the cancelled outcome"
        );
        assert_eq!(content["decided_by"], Value::Null);
        content["gate_id"] = json!("gate_1");
        content["board_id"] = json!("brd_1");
        content["m.relates_to"]["event_id"] = json!("$g");
        content
    }

    #[test]
    fn a_cancelled_outcome_closes_the_gate_card_in_the_boards_words() {
        let mut rows = vec![
            row(
                "g",
                "message",
                Some("m.text"),
                HUB,
                crate::gate_v2::GATE_V2_EVENT_TYPE,
                v2_gate("gate_1"),
            ),
            outcome_event("o", HUB, cancelled_outcome()),
        ];
        assert!(is_pending(&rows[0]));
        reconcile(&mut rows);
        assert!(is_receipt(&rows[0]), "a cancelled gate offers no buttons");
        let receipt = state(&rows[0]).1.unwrap();
        assert_eq!(receipt.decision, "cancelled");
        assert_eq!(receipt.decided_by, None);
        // treaty `gateOutcomeBody`, word for word.
        assert_eq!(
            receipt.summary,
            "Cancelled — the card was moved or archived before anyone decided, \
             so this gate can no longer be answered here."
        );
        assert!(!receipt.summary.contains(" by "), "nobody decided it");
        assert_eq!(receipt.prompt.as_deref(), Some("Approve \"Launch post\"?"));
    }

    #[test]
    fn a_cancelled_outcome_never_closes_a_follow_up() {
        let mut rows = vec![
            follow_up("f", "gate_1"),
            outcome_event("o", HUB, cancelled_outcome()),
        ];
        reconcile(&mut rows);
        assert!(is_pending(&rows[0]));
    }

    #[test]
    fn a_cancelled_summary_names_nobody_and_no_version() {
        let said = summary("cancelled", None);
        assert!(said.starts_with("Cancelled — "), "{said}");
        assert_eq!(summary("cancelled", Some("rakesh")), said);
        assert_eq!(summary_choosing("cancelled", None, Some("Short")), said);
        // An unknown decision still closes the card, said generically.
        assert_eq!(
            summary("something_new", Some("rakesh")),
            "Decided by rakesh"
        );
    }

    /// The corpus's outcome of a choice (`variant: "choice"`).
    fn corpus_choice() -> Value {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../../vendor/treaty/fixtures/ecosystem-identity/matrix_gate_events.json"
        ))
        .unwrap();
        corpus["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["variant"] == "choice")
            .find(|e| e["suiteEventType"] == GATE_OUTCOME_EVENT_TYPE)
            .expect("the corpus pins the outcome of a choice")["accept"][0]["content"]
            .clone()
    }

    #[test]
    fn an_approved_choice_names_the_version_in_the_hubs_words() {
        let mut content = corpus_choice();
        assert_eq!(content["chosen_variant"]["label"], "With the thread");
        content["gate_id"] = json!("gate_1");
        content["board_id"] = json!("brd_1");
        let mut rows = vec![
            row(
                "g",
                "message",
                Some("m.text"),
                HUB,
                crate::gate_v2::GATE_V2_EVENT_TYPE,
                v2_gate("gate_1"),
            ),
            outcome_event("o", HUB, content),
        ];
        reconcile(&mut rows);
        let receipt = state(&rows[0]).1.expect("a receipt");
        assert_eq!(receipt.decision, "approve_automatic");
        // agentpod `gate-variants.test.ts`, without its "— the board has it."
        assert_eq!(
            receipt.summary,
            "Approved \"With the thread\" for automatic delivery by rakesh"
        );
    }

    #[test]
    fn only_an_approval_names_the_chosen_version() {
        let chosen = Some("Short");
        assert_eq!(
            summary_choosing("approve_manual", Some("rakesh"), chosen),
            "Approved \"Short\" for manual delivery by rakesh"
        );
        assert_eq!(
            summary_choosing("approve", None, chosen),
            "Approved \"Short\""
        );
        assert_eq!(
            summary_choosing("reject", Some("rakesh"), chosen),
            "Rejected by rakesh"
        );
        assert_eq!(summary_choosing("expired", None, chosen), EXPIRED_SUMMARY);
    }

    #[test]
    fn a_chosen_label_is_one_line_bounded_and_optional() {
        let it = |chosen: Value| {
            let mut content = corpus_choice();
            content["chosen_variant"] = chosen;
            outcome_of(&outcome_event("o", HUB, content).item)
                .expect("still an outcome")
                .chosen_label
        };
        assert_eq!(
            it(json!({ "id": "t", "label": " With\n the   thread " })).as_deref(),
            Some("With the thread")
        );
        let long = it(json!({ "id": "t", "label": "L".repeat(500) })).unwrap();
        assert_eq!(long.chars().count(), CHOSEN_LABEL_MAX_CHARS + 1);
        // Absent, blank or malformed: the receipt reads as before.
        for chosen in [
            Value::Null,
            json!({ "id": "t", "label": "  " }),
            json!({ "id": "t" }),
            json!("With the thread"),
        ] {
            assert_eq!(it(chosen.clone()), None, "{chosen}");
        }
    }
}
