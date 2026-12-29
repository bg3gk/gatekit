//! Replay uses the submitted identities, even if the visual has gone away.
use super::{
    JsonSessionId, JsonTarget, UI_ACTIVATE, UI_MOVE_ITEM, UI_REVEAL, stream::check_world, ui,
};
use gatekit_sdk::inapi::{
    ActivationKey, ActivationRequest, ActivationStatus, ActivationTicket, Error, InventoryMove,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn description() -> Value {
    let decimal = "canonical decimal u64 string";
    json!({
        "generation":decimal, "instance":decimal, "session":decimal, "id":decimal,
        "queue_micros":decimal, "ui_micros":decimal, "client_micros":decimal, "dispatch_micros":decimal, "confirmed_micros":decimal,
        "button":"Copy the exact key from inapi.ui.find for Resume or inapi.ui.tabs for a Character Panel tab. Keep player as a number.",
        "item":"For reveal or move_item copy the entire items.rows[i].key from inapi.ui.items. Keep both generations and the owner ID as decimal strings.",
        "from":"Numeric inventory slot from the row in 0..=16. Its index can differ.",
        "to":"Different empty slot in the same inventory, as a number in 0..=16.",
        "count":"Full stack count from the same row, as a number.",
        "actor":"Copy the inapi.party.controlled result including player.",
        "key":"Keep the inapi.ui.key reservation with the original target and actor for redelivery.",
        "ticket":"Pass the ticket from inapi.ui.activate, inapi.ui.reveal or inapi.ui.move_item to inapi.ui.status or inapi.ui.cancel."
    })
}

pub(super) fn reserve(world: u64) -> Result<Value, String> {
    if world == 0 {
        return Err(Error::NoWorld.to_string());
    }
    let key = crate::player::activation::reserve("").map_err(|e| e.to_string())?;
    check_world(world, key.world)?;
    Ok(json!({"world":world, "session":key.session.to_string(), "id":key.id.to_string()}))
}

pub(super) fn activate(
    world: u64,
    op: &str,
    target: &[Value],
    actor: &Value,
    reservation: &Value,
    submit: impl FnOnce(ActivationRequest, ActivationKey, &str) -> Result<ActivationTicket, Error>,
) -> Result<Value, String> {
    let invalid = || Error::Invalid.to_string();
    let (button, reveal, move_item) = match target {
        [button] if op == UI_ACTIVATE.name => (ui::key(button).ok_or_else(invalid)?, None, None),
        [row] if op == UI_REVEAL.name => {
            let item = ui::item_key(row).ok_or_else(invalid)?;
            (item.owner, Some(item), None)
        }
        [row, from, to, count] if op == UI_MOVE_ITEM.name => {
            let item = ui::item_key(row).ok_or_else(invalid)?;
            let movement = InventoryMove {
                item,
                from: u32::deserialize(from).map_err(|_| invalid())?,
                to: u32::deserialize(to).map_err(|_| invalid())?,
                count: u32::deserialize(count).map_err(|_| invalid())?,
            };
            (item.owner, None, Some(movement))
        }
        _ => return Err(invalid()),
    };
    if !actor.is_object() {
        return Err(Error::Invalid.to_string());
    }
    let actor = JsonTarget::deserialize(actor).map_err(|e| e.to_string())?;
    let request = ActivationRequest {
        button,
        reveal,
        move_item,
        player: actor.player,
        actor: actor.target()?,
    };
    request.validate().map_err(|e| e.to_string())?;
    let (scope, session, id) = JsonSessionId::parse(reservation)?;
    let key = ActivationKey {
        world: scope,
        session,
        id,
    };
    if !key.valid() {
        return Err(Error::Invalid.to_string());
    }
    check_world(world, request.actor.world)?;
    check_world(world, key.world)?;
    let ticket = submit(request, key, "").map_err(|e| e.to_string())?;
    if !ticket.valid() || ticket.world != world || ticket.session != session {
        return Err(Error::Unavailable.to_string());
    }
    Ok(json!({"world":world, "session":session.to_string(), "id":ticket.id.to_string()}))
}

pub(crate) fn ticket(input: &Value) -> Result<ActivationTicket, String> {
    let (world, session, id) = JsonSessionId::parse(input)?;
    let ticket = ActivationTicket { world, session, id };
    ticket
        .valid()
        .then_some(ticket)
        .ok_or_else(|| Error::Invalid.to_string())
}

pub(super) fn result(world: u64, input: &Value, cancel: bool) -> Result<Value, String> {
    let ticket = ticket(input)?;
    check_world(world, ticket.world)?;
    status(crate::player::activation::read(ticket, cancel, "").map_err(|e| e.to_string())?)
}

pub(crate) fn status(value: ActivationStatus) -> Result<Value, String> {
    if !value.valid() {
        return Err(Error::Unavailable.to_string());
    }
    Ok(json!({
        "state":value.state_name(), "reason":value.reason().map(Error::as_str),
        "dispatched":value.dispatched,
        "queue_micros":value.queue_micros.to_string(),
        "ui_micros":value.ui_micros.to_string(),
        "client_micros":value.client_micros.to_string(),
        "dispatch_micros":value.dispatch_micros.to_string(),
        "confirmed_micros":value.confirmed_micros.to_string()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::inspector::parse_command;
    use gatekit_sdk::inapi::ACTIVATION_CONFIRMED;
    use std::slice::from_ref;

    #[test]
    fn move_binds_the_row_and_real_slots_before_submission() {
        let (op, args) = UI_MOVE_ITEM.console_example.split_once(' ').unwrap();
        let args: [Value; 6] = serde_json::from_str(args).unwrap();
        let (target, [actor, key]) = args.split_at(4) else {
            unreachable!()
        };
        let accepted = activate(1, op, target, actor, key, |request, key, _| {
            let change = request.move_item.unwrap();
            assert!(request.reveal.is_none());
            assert_eq!(change.item.owner, request.button);
            assert_eq!(change.item.generation, 9_007_199_254_740_994);
            assert_eq!((change.item.index, change.item.uuid), (4, [1; 16]));
            assert_eq!((change.from, change.to, change.count), (7, 16, 1));
            Ok(ActivationTicket {
                world: key.world,
                session: key.session,
                id: u64::MAX,
            })
        })
        .unwrap();
        assert_eq!(ticket(&accepted).unwrap().id, u64::MAX);
        for (i, value) in [
            (0, target[0]["owner"].clone()),
            (1, json!(-1)),
            (2, json!(7)),
            (2, json!(65535)),
            (3, json!("1")),
            (3, json!(0)),
        ] {
            let mut bad = target.to_vec();
            bad[i] = value;
            assert_eq!(
                activate(1, op, &bad, actor, key, |_, _, _| unreachable!()).unwrap_err(),
                "Invalid"
            );
        }
        for name in [UI_ACTIVATE.name, UI_REVEAL.name] {
            assert_eq!(
                activate(1, name, target, actor, key, |_, _, _| unreachable!()).unwrap_err(),
                "Invalid"
            );
        }
    }

    #[test]
    fn reveal_preserves_the_model_key_and_never_accepts_just_a_visual() {
        let (_, args) = UI_REVEAL.console_example.split_once(' ').unwrap();
        let [item, actor, key]: [Value; 3] = serde_json::from_str(args).unwrap();
        let accepted = activate(
            1,
            UI_REVEAL.name,
            from_ref(&item),
            &actor,
            &key,
            |request, key, _| {
                let row = request.reveal.unwrap();
                assert_eq!(row.owner, request.button);
                assert_eq!(row.owner.generation, 9_007_199_254_740_993);
                assert_eq!(row.generation, 9_007_199_254_740_994);
                assert_eq!((row.index, row.uuid), (4, [1; 16]));
                assert_eq!(request.player, 1);
                assert_eq!(request.actor.instance, 108_086_395_351_860_760);
                Ok(ActivationTicket {
                    world: key.world,
                    session: key.session,
                    id: u64::MAX,
                })
            },
        )
        .unwrap();
        assert_eq!(ticket(&accepted).unwrap().id, u64::MAX);
        let mut stale = key.clone();
        stale["world"] = json!(2);
        assert_eq!(
            activate(
                1,
                UI_REVEAL.name,
                from_ref(&item),
                &actor,
                &stale,
                |_, _, _| unreachable!()
            )
            .unwrap_err(),
            "Stale"
        );
        for (name, target) in [(UI_REVEAL.name, &item["owner"]), (UI_ACTIVATE.name, &item)] {
            assert_eq!(
                activate(
                    1,
                    name,
                    from_ref(target),
                    &actor,
                    &key,
                    |_, _, _| unreachable!()
                )
                .unwrap_err(),
                "Invalid"
            );
        }
        for (field, invalid) in [
            ("generation", json!("01")),
            ("generation", json!(1)),
            ("index", json!(-1)),
            ("uuid", json!("01010101010101010101010101010101")),
            ("uuid", json!("00000000-0000-0000-0000-000000000000")),
        ] {
            let mut bad = item.clone();
            bad[field] = invalid;
            assert_eq!(
                activate(
                    1,
                    UI_REVEAL.name,
                    from_ref(&bad),
                    &actor,
                    &key,
                    |_, _, _| unreachable!()
                )
                .unwrap_err(),
                "Invalid"
            );
        }
    }

    #[test]
    fn activation_json_preserves_the_exact_request_and_timing() {
        let args = UI_ACTIVATE
            .console_example
            .strip_prefix(UI_ACTIVATE.name)
            .unwrap();
        let call = format!(
            r#"{{"op":"call","name":"{}","args":{args}}}"#,
            UI_ACTIVATE.name
        );
        let parsed = parse_command(call.as_bytes()).unwrap();
        let [button, actor, key] = parsed["args"].as_array().unwrap().as_slice() else {
            unreachable!()
        };
        let accepted = activate(
            1,
            UI_ACTIVATE.name,
            from_ref(button),
            actor,
            key,
            |r, k, owner| {
                assert_eq!(owner, "");
                assert_eq!(r.reveal, None);
                assert_eq!(r.button.generation, 9_007_199_254_740_993);
                assert_eq!((r.button.player, r.player), (0, 1));
                assert_eq!(r.actor.instance, 108_086_395_351_860_760);
                Ok(ActivationTicket {
                    world: k.world,
                    session: k.session,
                    id: k.id + 1,
                })
            },
        )
        .unwrap();
        assert_eq!(ticket(&accepted).unwrap().session, 9_007_199_254_740_993);
        assert_eq!(
            activate(
                2,
                UI_ACTIVATE.name,
                from_ref(button),
                actor,
                key,
                |_, _, _| unreachable!()
            )
            .unwrap_err(),
            "Stale"
        );
        for field in ["generation", "instance", "session"] {
            let duplicate = call.replace(
                &format!(r#""{field}":"#),
                &format!(r#""{field}":"1","{field}":"#),
            );
            assert!(parse_command(duplicate.as_bytes()).is_err());
        }
        let confirmed = ActivationStatus {
            state: ACTIVATION_CONFIRMED,
            reason: 0,
            dispatched: 1,
            queue_micros: 2,
            ui_micros: 5,
            client_micros: 9_007_199_254_740_993,
            dispatch_micros: 7,
            confirmed_micros: u64::MAX,
        };
        assert_eq!(
            status(confirmed).unwrap()["client_micros"],
            "9007199254740993"
        );
        assert_eq!(
            status(confirmed).unwrap()["confirmed_micros"],
            u64::MAX.to_string()
        );
        assert!(
            status(ActivationStatus {
                dispatched: 0,
                ..confirmed
            })
            .is_err()
        );
        let already_inside = status(ActivationStatus {
            dispatched: 0,
            client_micros: 0,
            dispatch_micros: 0,
            ..confirmed
        })
        .unwrap();
        assert_eq!(already_inside["state"], "Confirmed");
        assert_eq!(already_inside["dispatched"], 0);
        assert_eq!(already_inside["dispatch_micros"], "0");
    }
}
