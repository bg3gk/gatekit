//! The Console and gatekit-dev pass back only the observed choice and a
//! reserved key. Re-reading the current offer here would break redelivery.
use super::stream::{JsonCursor, check_world, cursor_json};
use super::{JsonSessionId, decimal_id, tri};
use gatekit_sdk::inapi::{
    ACCEPT, ANSWER_ALLOWED, DECLINE, Error, Operation, REACTION_ACCEPT, REACTION_CANCEL,
    REACTION_DECLINE, REACTION_NEXT, REACTION_STATUS, REACTION_SUBSCRIBE, REACTIONS,
    ReactionCursor, ReactionKey, ReactionOffer, ReactionRequest, ReactionStatus, ReactionTicket,
    ReactionUpdate, answer_reason_name, format_uuid,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JsonChoice {
    world: u64,
    session: String,
    question: String,
    option: String,
}

pub(super) fn description(op: &Operation) -> Value {
    let decimal = "canonical decimal u64 string";
    let mut info = json!({"session":decimal});
    let update = op.name == REACTION_SUBSCRIBE.name || op.name == REACTION_NEXT.name;
    if update {
        info["position"] = json!(decimal);
        info["event"] = json!(
            "Snapshot, Appeared, Changed, Ended or Gap. Ended retains the previous offer. Gap with an error has no known state."
        );
        info["cursor"] = json!(
            "output_fields describes the cursor. Pass cursor to next and subscription to unsubscribe. Use the same client."
        );
    }
    if op.name != REACTIONS.name {
        info["id"] = json!(decimal);
    }
    if update
        || op.name == REACTIONS.name
        || op.name == REACTION_ACCEPT.name
        || op.name == REACTION_DECLINE.name
    {
        info["question"] = json!(decimal);
        info["option"] = json!(decimal);
        info["choice"] = json!("Keep world, session, question and option together from one offer.");
    }
    if update || op.name == REACTIONS.name {
        info["identities"] = json!(
            "Inside an offer, combat, event, reactor and provoker are canonical UUID strings."
        );
        info["definition"] =
            json!("Interrupt identifier for this option. action is the expected action or null.");
        info["cost"] = json!(
            "Reaction Points or null. cost_state is ReactionPoints, Unknown or UnsupportedResource. points is the current balance."
        );
        info["available"] = json!(
            "Game availability. Check can_accept and can_decline separately. Each blocked answer has an accept_reason or decline_reason."
        );
    } else if op.name == REACTION_STATUS.name || op.name == REACTION_CANCEL.name {
        info["actual_action"] =
            json!("Story action name or null. attack_id links launch to outcome.");
        info["expected_cost"] = json!(
            "Expected Reaction Points for Accept or null for Decline. spent is the observed decrease from before to after, including zero, or null."
        );
    }
    info
}

pub(super) fn offers(
    world: u64,
    read: impl FnOnce() -> Result<Option<ReactionOffer>, Error>,
) -> Result<Value, String> {
    if world == 0 {
        return Err(Error::NoWorld.to_string());
    }
    let Some(offer) = read().map_err(|e| e.to_string())? else {
        return Ok(json!([]));
    };
    if !offer.valid() {
        return Err(Error::Unavailable.to_string());
    }
    check_world(world, offer.world)?;
    Ok(json!([offer_json(offer)]))
}

fn offer_json(offer: ReactionOffer) -> Value {
    json!({
        "choice":{"world":offer.world,"session":offer.session.to_string(),
                  "question":offer.question.to_string(),"option":offer.option.to_string()},
        "kind":"OpportunityAttack", "player":offer.player,
        "combat":format_uuid(offer.combat), "event":format_uuid(offer.event),
        "reactor":format_uuid(offer.reactor), "provoker":format_uuid(offer.provoker),
        "definition":offer.definition_name(), "action":offer.action_name(),
        "available":offer.available != 0, "points":offer.points,
        "cost":offer.reaction_cost(), "cost_state":offer.cost_state_name(),
        "can_accept":offer.accept_reason == ANSWER_ALLOWED, "accept_reason":answer_reason_name(offer.accept_reason),
        "can_decline":offer.decline_reason == ANSWER_ALLOWED, "decline_reason":answer_reason_name(offer.decline_reason),
    })
}

fn update_json(
    world: u64,
    previous: Option<ReactionCursor>,
    update: ReactionUpdate,
) -> Result<Value, String> {
    if !update.follows(previous) {
        return Err(Error::Unavailable.to_string());
    }
    check_world(world, update.cursor.world)?;
    let (subscription, cursor) = cursor_json(update.cursor);
    let offer = update.event.offer();
    Ok(json!({
        "subscription":subscription, "cursor":cursor, "event":update.event.name(),
        "offer":offer.ok().flatten().map(offer_json), "error":offer.err().map(Error::as_str)
    }))
}

pub(super) fn subscribe(world: u64, owner: &str) -> Result<Value, String> {
    if world == 0 {
        return Err(Error::NoWorld.to_string());
    }
    let update = crate::player::reaction_subscribe(owner).map_err(|e| e.to_string())?;
    // Inspector and Host can observe a world transition at different times.
    // Do not leave an invisible reader behind when rejecting its snapshot.
    update_json(world, None, update).inspect_err(|_| {
        let _ = crate::player::reaction_unsubscribe(owner, update.cursor.subscription());
    })
}

pub(super) fn next(world: u64, owner: &str, input: &Value) -> Result<Value, String> {
    let cursor = JsonCursor::parse(input)?;
    check_world(world, cursor.world)?;
    match crate::player::reaction_next(owner, cursor).map_err(|e| e.to_string())? {
        Some(update) => update_json(world, Some(cursor), update),
        None => Ok(Value::Null),
    }
}

pub(super) fn key(
    world: u64,
    reserve: impl FnOnce() -> Result<ReactionKey, Error>,
) -> Result<Value, String> {
    if world == 0 {
        return Err(Error::NoWorld.to_string());
    }
    let key = reserve().map_err(|e| e.to_string())?;
    if !key.valid() {
        return Err(Error::Unavailable.to_string());
    }
    check_world(world, key.world)?;
    Ok(json!({"world":key.world,"session":key.session.to_string(),"id":key.id.to_string()}))
}

fn id(value: &str) -> Result<u64, String> {
    decimal_id(value).ok_or_else(|| "Expected a canonical decimal u64 string".into())
}

pub(super) fn answer(
    world: u64,
    choice: &Value,
    key: &Value,
    op: &str,
    submit: impl FnOnce(ReactionRequest, ReactionKey) -> Result<ReactionTicket, Error>,
) -> Result<Value, String> {
    if !choice.is_object() {
        return Err(Error::Invalid.to_string());
    }
    let choice = JsonChoice::deserialize(choice).map_err(|e| e.to_string())?;
    let request = ReactionRequest {
        world: choice.world,
        session: id(&choice.session)?,
        question: id(&choice.question)?,
        option: id(&choice.option)?,
        decision: if op == REACTION_ACCEPT.name {
            ACCEPT
        } else if op == REACTION_DECLINE.name {
            DECLINE
        } else {
            return Err(Error::Invalid.to_string());
        },
    };
    let (key_world, session, id) = JsonSessionId::parse(key)?;
    let key = ReactionKey {
        world: key_world,
        session,
        id,
    };
    if !request.valid() || !key.valid() {
        return Err(Error::Invalid.to_string());
    }
    check_world(world, request.world)?;
    if key.world != world || key.session != request.session {
        return Err(Error::Stale.to_string());
    }
    let ticket = submit(request, key).map_err(|e| e.to_string())?;
    if !ticket.valid() || ticket.world != world || ticket.session != session {
        return Err(Error::Unavailable.to_string());
    }
    Ok(
        json!({"world":ticket.world,"session":ticket.session.to_string(),"id":ticket.id.to_string()}),
    )
}

pub(crate) fn ticket(input: &Value) -> Result<ReactionTicket, String> {
    let (world, session, id) = JsonSessionId::parse(input)?;
    let ticket = ReactionTicket { world, session, id };
    ticket
        .valid()
        .then_some(ticket)
        .ok_or_else(|| Error::Invalid.to_string())
}

pub(super) fn result(
    world: u64,
    input: &Value,
    read: impl FnOnce(ReactionTicket) -> Result<ReactionStatus, Error>,
) -> Result<Value, String> {
    let ticket = ticket(input)?;
    check_world(world, ticket.world)?;
    status(read(ticket).map_err(|e| e.to_string())?)
}

pub(crate) fn status(value: ReactionStatus) -> Result<Value, String> {
    if !value.valid() {
        return Err(Error::Unavailable.to_string());
    }
    let known = value.cost_known != 0;
    Ok(json!({
        "state":value.state_name(), "reason":value.reason().map(Error::as_str),
        "dispatched":value.dispatched,
        "decision":if value.decision == ACCEPT { "Accept" } else { "Decline" },
        "manual":tri(value.manual), "resolved":tri(value.resolved), "resumed":tri(value.resumed),
        "attack":tri(value.attack), "attack_id":(value.attack_id != 0).then_some(value.attack_id), "hit":tri(value.hit),
        "actual_action":value.actual_action_name(),
        "expected_cost":(value.decision == ACCEPT).then_some(value.expected_cost),
        "spent":known.then(|| value.before.checked_sub(value.after)).flatten(),
        "cost_known":known, "before":known.then_some(value.before), "after":known.then_some(value.after),
        "dispatch_micros":value.dispatch_micros, "completion_micros":value.completion_micros,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::{
        ANSWER_INSUFFICIENT, ANSWER_UNAVAILABLE, ANSWER_UNKNOWN_ACTION, ANSWER_UNKNOWN_COST,
        ANSWER_UNSUPPORTED_RESOURCE, COST_REACTION, COST_UNKNOWN, COST_UNSUPPORTED, NO,
        REACTION_CONFIRMED, REACTION_UNKNOWN_COMPLETION, UNKNOWN, YES,
    };

    const fn name(text: &[u8]) -> [u8; 128] {
        let mut bytes = [0; 128];
        bytes.split_at_mut(text.len()).0.copy_from_slice(text);
        bytes
    }

    const OFFER: ReactionOffer = ReactionOffer {
        world: 7,
        session: u64::MAX,
        question: 9_007_199_254_740_992,
        option: 9_007_199_254_740_993,
        player: 3,
        combat: [1; 16],
        event: [2; 16],
        reactor: [3; 16],
        provoker: [4; 16],
        available: 1,
        cost: 1,
        points: 1,
        definition: name(b"Interrupt_AttackOfOpportunity"),
        action: name(b"Target_TestAttack"),
        cost_state: COST_REACTION,
        accept_reason: ANSWER_ALLOWED,
        decline_reason: ANSWER_ALLOWED,
    };

    #[test]
    fn inapi_stream_json_round_trips_positions_and_never_turns_an_end_into_an_answer() {
        use gatekit_sdk::inapi::ReactionEvent::*;
        let start = ReactionCursor {
            world: OFFER.world,
            session: OFFER.session,
            id: u64::MAX,
            position: 1 << 53,
        };
        let initial = ReactionUpdate {
            cursor: start,
            event: Snapshot(Some(OFFER)),
        };
        let row = update_json(7, None, initial).unwrap();
        assert_eq!(row["offer"], offers(7, || Ok(Some(OFFER))).unwrap()[0]);
        assert_eq!(row["cursor"]["position"], "9007199254740992");
        assert_eq!(JsonCursor::parse(&row["cursor"]).unwrap(), start);
        assert_eq!(
            JsonSessionId::parse(&row["subscription"]).unwrap(),
            (7, u64::MAX, u64::MAX)
        );
        assert!(JsonCursor::parse(&row["subscription"]).is_err());
        assert!(JsonSessionId::parse(&row["cursor"]).is_err());
        for value in [
            json!("01"),
            json!("-1"),
            json!(1),
            json!("18446744073709551616"),
        ] {
            let mut malformed = row["cursor"].clone();
            malformed["position"] = value;
            assert!(JsonCursor::parse(&malformed).is_err());
        }
        let next = ReactionCursor {
            position: start.position + 1,
            ..start
        };
        let read = |event| {
            update_json(
                7,
                Some(start),
                ReactionUpdate {
                    cursor: next,
                    event,
                },
            )
            .unwrap()
        };
        let end = read(Ended(OFFER));
        assert_eq!(end["cursor"]["position"], "9007199254740993");
        assert_eq!(end["offer"], row["offer"]);
        assert_eq!(end["event"], "Ended");
        assert!(end.get("decision").is_none());
        let unavailable = read(Gap(Err(Error::Unavailable)));
        assert_eq!(unavailable["error"], "Unavailable");
        assert_eq!(unavailable["offer"], Value::Null);
        let empty = read(Gap(Ok(None)));
        assert_eq!(empty["error"], Value::Null);
        assert_eq!(empty["offer"], Value::Null);
        assert_eq!(update_json(8, None, initial).unwrap_err(), "Stale");
        assert_eq!(
            update_json(7, Some(start), initial).unwrap_err(),
            "Unavailable"
        );
    }

    #[test]
    fn inapi_reactions_distinguish_empty_unavailable_and_changed_world() {
        assert_eq!(offers(7, || Ok(None)).unwrap(), json!([]));
        for reason in [Error::Unavailable, Error::Ambiguous, Error::Changed] {
            assert_eq!(offers(7, || Err(reason)).unwrap_err(), reason.as_str());
        }
        assert_eq!(offers(8, || Ok(Some(OFFER))).unwrap_err(), "Stale");
        let disabled = ReactionOffer {
            available: 0,
            points: 0,
            accept_reason: ANSWER_UNAVAILABLE,
            ..OFFER
        };
        let rows = offers(7, || Ok(Some(disabled))).unwrap();
        assert_eq!(rows[0]["available"], false);
        assert_eq!(rows[0]["can_accept"], false);
        assert_eq!(rows[0]["accept_reason"], "Unavailable");
        assert_eq!(rows[0]["cost"], 1);
        assert_eq!(rows[0]["points"], 0);
        assert_eq!(rows[0]["reactor"], "03030303-0303-0303-0303-030303030303");
        assert_eq!(rows[0]["provoker"], "04040404-0404-0404-0404-040404040404");
    }

    #[test]
    fn inapi_reactions_report_partial_answers_without_hiding_the_question() {
        let row = |offer| offers(7, || Ok(Some(offer))).unwrap()[0].take();
        let free = row(ReactionOffer {
            cost: 0,
            points: 0,
            ..OFFER
        });
        assert_eq!(free["cost"], 0);
        assert_eq!(free["cost_state"], "ReactionPoints");
        assert_eq!(free["can_accept"], true);
        assert_eq!(free["accept_reason"], Value::Null);
        for (cost_state, state, accept_reason, reason) in [
            (COST_UNKNOWN, "Unknown", ANSWER_UNKNOWN_COST, "UnknownCost"),
            (
                COST_UNSUPPORTED,
                "UnsupportedResource",
                ANSWER_UNSUPPORTED_RESOURCE,
                "UnsupportedResource",
            ),
        ] {
            let partial = row(ReactionOffer {
                cost: 0,
                cost_state,
                accept_reason,
                ..OFFER
            });
            assert_eq!(partial["definition"], "Interrupt_AttackOfOpportunity");
            assert_eq!(partial["action"], "Target_TestAttack");
            assert!(partial.get("cost").unwrap().is_null());
            assert_eq!(partial["cost_state"], state);
            assert_eq!(partial["available"], true);
            assert_eq!(partial["can_accept"], false);
            assert_eq!(partial["accept_reason"], reason);
            assert_eq!(partial["can_decline"], true);
            assert!(partial.get("decline_reason").unwrap().is_null());
        }
        let partial = row(ReactionOffer {
            action: [0; 128],
            accept_reason: ANSWER_UNKNOWN_ACTION,
            ..OFFER
        });
        assert!(partial.get("action").unwrap().is_null());
        assert_eq!(partial["cost"], 1);
        assert_eq!(partial["accept_reason"], "UnknownAction");
        let costly = row(ReactionOffer {
            cost: 3,
            accept_reason: ANSWER_INSUFFICIENT,
            decline_reason: ANSWER_UNAVAILABLE,
            ..OFFER
        });
        assert_eq!(costly["cost"], 3);
        assert_eq!(costly["accept_reason"], "Insufficient");
        assert_eq!(costly["can_decline"], false);
        assert_eq!(costly["decline_reason"], "Unavailable");
    }

    #[test]
    fn inapi_reaction_round_trips_each_explicit_answer_and_preserves_ticket_identity() {
        let rows = offers(7, || Ok(Some(OFFER))).unwrap();
        let choice = &rows[0]["choice"];
        assert_eq!(choice["question"], "9007199254740992");
        assert_eq!(choice["option"], "9007199254740993");
        assert_eq!(choice["session"], "18446744073709551615");
        for (op, decision) in [(REACTION_ACCEPT, ACCEPT), (REACTION_DECLINE, DECLINE)] {
            let reservation = ReactionKey {
                world: 7,
                session: u64::MAX,
                id: 1,
            };
            let saved = key(7, || Ok(reservation)).unwrap();
            let receipt = answer(7, choice, &saved, op.name, |req, key| {
                assert_eq!(req.decision, decision);
                assert_eq!((req.question, req.option), (OFFER.question, OFFER.option));
                assert_eq!(key, reservation);
                Ok(ReactionTicket {
                    world: 7,
                    session: key.session,
                    id: 2,
                })
            })
            .unwrap();
            assert_eq!(
                receipt,
                json!({"world":7, "session":"18446744073709551615","id":"2"})
            );
            assert_eq!(ticket(&receipt).unwrap().id, 2);
            assert_eq!(
                result(8, &receipt, |_| panic!("stale read")).unwrap_err(),
                "Stale"
            );
            assert_eq!(
                answer(7, choice, &saved, op.name, |_, _| Err(Error::Conflict)).unwrap_err(),
                "Conflict"
            );
        }
    }

    #[test]
    fn inapi_reaction_rejects_ambiguous_or_stale_delivery_before_submission() {
        let rows = offers(7, || Ok(Some(OFFER))).unwrap();
        let choice = &rows[0]["choice"];
        let saved = json!({"world":7, "session":choice["session"],"id":"1"});
        let submit = |_, _| panic!("unexpected submission");
        for value in [json!(0), json!("0"), json!("+2"), json!("02"), Value::Null] {
            let mut invalid = choice.clone();
            invalid["option"] = value;
            assert!(answer(7, &invalid, &saved, REACTION_DECLINE.name, submit).is_err());
        }
        assert!(answer(7, &rows[0], &saved, REACTION_DECLINE.name, submit).is_err());
        assert_eq!(
            answer(8, choice, &saved, REACTION_ACCEPT.name, submit).unwrap_err(),
            "Stale"
        );
        let other = json!({"world":7,"session":"1","id":"1"});
        assert_eq!(
            answer(7, choice, &other, REACTION_ACCEPT.name, submit).unwrap_err(),
            "Stale"
        );
        assert!(ticket(&json!({"world":7,"id":"2"})).is_err());
    }

    #[test]
    fn inapi_reaction_distinguishes_a_miss_from_decline_and_missing_evidence() {
        let miss = ReactionStatus {
            state: REACTION_CONFIRMED,
            dispatched: 1,
            decision: ACCEPT,
            manual: YES,
            resolved: YES,
            resumed: YES,
            attack: YES,
            hit: NO,
            reason: 0,
            cost_known: 1,
            before: 1,
            after: 0,
            attack_id: 1,
            dispatch_micros: 17,
            completion_micros: 43,
            expected_cost: 1,
            actual_action: OFFER.action,
        };
        let used = status(miss).unwrap();
        assert_eq!(used["state"], "Confirmed");
        assert_eq!(used["manual"], true);
        assert_eq!(used["hit"], false);
        assert_eq!(used["attack_id"], 1);
        assert_eq!(used["after"], 0);
        assert_eq!(used["expected_cost"], 1);
        assert_eq!(used["actual_action"], "Target_TestAttack");
        assert_eq!(used["spent"], 1);
        for cost in [0, 3] {
            let receipt = status(ReactionStatus {
                before: cost,
                expected_cost: cost,
                ..miss
            })
            .unwrap();
            assert_eq!(receipt["spent"], cost);
            assert_eq!(receipt["expected_cost"], cost);
        }
        let decline = ReactionStatus {
            decision: DECLINE,
            manual: NO,
            attack: NO,
            hit: UNKNOWN,
            attack_id: 0,
            after: 1,
            actual_action: [0; 128],
            expected_cost: 0,
            ..miss
        };
        let kept = status(decline).unwrap();
        assert_eq!(kept["decision"], "Decline");
        assert_eq!(kept["manual"], false);
        assert_eq!(kept["after"], 1);
        assert_eq!(kept["spent"], 0);
        assert!(kept.get("actual_action").unwrap().is_null());
        assert!(kept.get("expected_cost").unwrap().is_null());
        assert!(kept["hit"].is_null());
        assert!(
            status(ReactionStatus {
                after: 0,
                ..decline
            })
            .is_err()
        );
        let incomplete = status(ReactionStatus {
            state: REACTION_UNKNOWN_COMPLETION,
            cost_known: 0,
            resumed: UNKNOWN,
            ..miss
        })
        .unwrap();
        assert_eq!(incomplete["dispatched"], 1);
        assert!(incomplete["after"].is_null());
        assert!(incomplete.get("spent").unwrap().is_null());
        assert!(incomplete["resumed"].is_null());
    }
}
