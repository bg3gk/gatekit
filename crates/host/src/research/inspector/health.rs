//! One representation for Console reads and asynchronous tool delivery.
use super::{
    JsonTarget,
    stream::{JsonCursor, check_world, cursor_json, subscription_json},
};
use gatekit_sdk::inapi::{
    Error, HEALTH_SUBSCRIBE, HEALTH_UNSUBSCRIBE, HealthCursor, HealthUpdate, Operation,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn description(op: &Operation) -> Value {
    let decimal = "canonical decimal u64 string";
    let mut info = json!({"session":decimal,"id":decimal});
    if op.name == HEALTH_SUBSCRIBE.name {
        info["uuid"] = json!("canonical UUID string");
        info["instance"] = json!(decimal);
    }
    if op.name != HEALTH_UNSUBSCRIBE.name {
        info["position"] = json!(decimal);
        info["cursor"] = json!(
            "Pass cursor to health.try_next and subscription to health.unsubscribe in the same client. A null reply means no new entry."
        );
        info["event"] = json!(
            "Snapshot or Changed gives health.current and health.maximum without temporary HP. Gap replaces the baseline or reports an error. Ended means the target was lost."
        );
        info["gatekit-dev"] = json!(
            "For automatic delivery send healthWatch with a target and keep stdin open. Stop with healthUnwatch."
        );
    }
    info
}

pub(crate) fn update_json(
    world: u64,
    previous: Option<HealthCursor>,
    update: HealthUpdate,
) -> Result<Value, String> {
    if !update.follows(previous) {
        return Err(Error::Unavailable.to_string());
    }
    check_world(world, update.cursor.world)?;
    let (subscription, cursor) = cursor_json(update.cursor);
    let health = update.event.current();
    Ok(json!({
        "subscription":subscription, "cursor":cursor, "event":update.event.name(),
        "health":health.ok().flatten().map(|hp| json!({"current":hp.current,"maximum":hp.maximum})),
        "error":health.err().map(Error::as_str)
    }))
}

pub(crate) fn failure(cursor: HealthCursor, error: String) -> Value {
    json!({"subscription":subscription_json(cursor.subscription()),"error":error})
}

pub(crate) fn subscribe(
    world: u64,
    owner: &str,
    hero: &Value,
) -> Result<(HealthCursor, Value), String> {
    if !hero.is_object() {
        return Err(Error::Invalid.to_string());
    }
    let target = JsonTarget::deserialize(hero)
        .map_err(|e| e.to_string())?
        .target()?;
    check_world(world, target.world)?;
    let initial = crate::player::health_subscribe(owner, target).map_err(|e| e.to_string())?;
    let json = update_json(world, None, initial).inspect_err(|_| {
        let _ = crate::player::health_unsubscribe(owner, initial.cursor.subscription());
    })?;
    Ok((initial.cursor, json))
}

pub(super) fn next(world: u64, owner: &str, input: &Value) -> Result<Value, String> {
    let cursor = JsonCursor::parse(input)?;
    check_world(world, cursor.world)?;
    match crate::player::health_next(owner, cursor).map_err(|e| e.to_string())? {
        Some(update) => update_json(world, Some(cursor), update),
        None => Ok(Value::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::{HealthEvent, HitPoints};

    #[test]
    fn inapi_health_keeps_zero_distinct_from_unknown_recovery_and_target_loss() {
        let start = HealthCursor {
            world: 3,
            session: u64::MAX,
            id: 7,
            position: 9_007_199_254_740_992,
        };
        let hp = HitPoints {
            current: 0,
            maximum: 15,
        };
        let snapshot = HealthUpdate {
            cursor: start,
            event: HealthEvent::Snapshot(hp),
        };
        let row = update_json(3, None, snapshot).unwrap();
        assert_eq!(row["health"], json!({"current":0,"maximum":15}));
        assert_eq!(row["cursor"]["position"], "9007199254740992");
        assert_eq!(JsonCursor::parse(&row["cursor"]).unwrap(), start);
        assert!(JsonCursor::parse(&row["subscription"]).is_err());
        assert_eq!(update_json(4, None, snapshot).unwrap_err(), "Stale");
        assert!(update_json(3, Some(start), snapshot).is_err());
        let update = |offset, event| {
            update_json(
                3,
                Some(start),
                HealthUpdate {
                    cursor: HealthCursor {
                        position: start.position + offset,
                        ..start
                    },
                    event,
                },
            )
        };
        assert!(update(2, HealthEvent::Changed(hp)).is_err());
        let missing = update(1, HealthEvent::Gap(Err(Error::Unavailable))).unwrap();
        assert_eq!(missing["event"], "Gap");
        assert!(missing["health"].is_null());
        assert_eq!(missing["error"], "Unavailable");
        let recovered = update(70, HealthEvent::Gap(Ok(Some(hp)))).unwrap();
        assert_eq!(recovered["health"], row["health"]);
        assert!(recovered["error"].is_null());
        let ended = update(1, HealthEvent::Ended).unwrap();
        assert_eq!(ended["event"], "Ended");
        assert!(ended["health"].is_null() && ended["error"].is_null());
    }
}
