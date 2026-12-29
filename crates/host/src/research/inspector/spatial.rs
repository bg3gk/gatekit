//! One membership publication for both Console and automatic delivery.
use super::{
    JsonTarget, checked_radius, found_json,
    stream::{JsonCursor, check_world, cursor_json},
};
use gatekit_sdk::inapi::{
    Error, Found, MAX_SPATIAL_ROWS, Operation, SPATIAL_SUBSCRIBE, SPATIAL_UNSUBSCRIBE,
    SpatialCursor, SpatialEvent, SpatialUpdate,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// Validate one delivered membership payload before a tool advances its reader.
/// The caller checks subscription identity and position across deliveries.
pub fn validate_spatial_payload(update: &Value) -> Result<(), String> {
    let invalid = "Invalid spatial update";
    let world = update["cursor"]["world"].as_u64().ok_or(invalid)?;
    let mut instances = std::collections::HashSet::new();
    let mut count = |field: &str| -> Result<usize, String> {
        let rows = update[field].as_array().ok_or(invalid)?;
        if rows.len() > MAX_SPATIAL_ROWS {
            return Err(invalid.into());
        }
        for row in rows {
            let target = JsonTarget::deserialize(row)
                .map_err(|_| invalid)?
                .target()?;
            if target.world != world
                || target.instance == 0
                || !instances.insert(target.instance)
                || !["x", "y", "z"]
                    .iter()
                    .all(|key| row[*key].as_f64().is_some_and(|v| (v as f32).is_finite()))
            {
                return Err(invalid.into());
            }
        }
        Ok(rows.len())
    };
    let absent = |key: &str| update.get(key).is_some_and(Value::is_null);
    let no_changes = ["entered", "left", "removed"].into_iter().all(absent);
    let valid = match update["event"].as_str() {
        Some("Snapshot" | "Gap") if absent("error") => no_changes && count("members").is_ok(),
        Some("Gap") => {
            no_changes
                && absent("members")
                && update["error"].as_str().is_some_and(|s| !s.is_empty())
        }
        Some("CenterLost" | "WorldEnded") => no_changes && absent("members") && absent("error"),
        Some("Changed") => {
            let exits = count("left")? + count("removed")?;
            exits <= MAX_SPATIAL_ROWS
                && exits + count("entered")? > 0
                && absent("members")
                && absent("error")
        }
        _ => false,
    };
    valid.then_some(()).ok_or_else(|| invalid.into())
}

pub(super) fn description(op: &Operation) -> Value {
    let decimal = "canonical decimal u64 string";
    let mut info = json!({"session":decimal,"id":decimal});
    if op.name == SPATIAL_SUBSCRIBE.name {
        info["uuid"] = json!("canonical UUID string");
        info["instance"] = json!(decimal);
        info["radius"] = json!("finite nonnegative metres");
    }
    if op.name != SPATIAL_UNSUBSCRIBE.name {
        info["position"] = json!(decimal);
        info["cursor"] = json!(
            "Pass cursor to spatial.try_next and subscription to spatial.unsubscribe in the same client. Null means idle."
        );
        info["event"] = json!(
            "Snapshot and recovered Gap supply members. Gap with error means unknown. Changed supplies entered, left and removed as nearby character rows. CenterLost or WorldEnded stops delivery."
        );
        info["gatekit-dev"] = json!(
            "Send spatialWatch with target and radius. Keep stdin open for automatic delivery. Stop with spatialUnwatch."
        );
    }
    info
}

pub(crate) fn update_json(
    world: u64,
    previous: Option<SpatialCursor>,
    update: &SpatialUpdate,
) -> Result<Value, String> {
    if !update.follows(previous) {
        return Err(Error::Unavailable.to_string());
    }
    if previous.is_none() || update.event != SpatialEvent::WorldEnded {
        check_world(world, update.cursor.world)?;
    }
    let (subscription, cursor) = cursor_json(update.cursor);
    let mut output = json!({
        "subscription":subscription, "cursor":cursor, "event":update.event.name(),
        "members":null, "entered":null, "left":null, "removed":null, "error":null
    });
    let list =
        |rows: &[Found]| Value::Array(rows.iter().map(|row| found_json(world, row)).collect());
    match &update.event {
        SpatialEvent::Snapshot(rows) | SpatialEvent::Gap(Ok(rows)) => {
            output["members"] = list(rows)
        }
        SpatialEvent::Gap(Err(e)) => output["error"] = json!(e.as_str()),
        SpatialEvent::Changed {
            entered,
            left,
            removed,
        } => {
            output["entered"] = list(entered);
            output["left"] = list(left);
            output["removed"] = list(removed);
        }
        SpatialEvent::CenterLost | SpatialEvent::WorldEnded => (),
    }
    Ok(output)
}

pub(crate) fn subscribe(
    world: u64,
    owner: &str,
    hero: &Value,
    radius: &Value,
) -> Result<(SpatialCursor, Value), String> {
    if !hero.is_object() {
        return Err(Error::Invalid.to_string());
    }
    let target = JsonTarget::deserialize(hero)
        .map_err(|e| e.to_string())?
        .target()?;
    let radius = checked_radius(radius.as_f64().ok_or(Error::Invalid.as_str())?)
        .map_err(|e| e.to_string())?;
    check_world(world, target.world)?;
    let initial =
        crate::player::spatial_subscribe(owner, target, radius).map_err(|e| e.to_string())?;
    let row = update_json(world, None, &initial).inspect_err(|_| {
        let _ = crate::player::spatial_unsubscribe(owner, initial.cursor.subscription());
    })?;
    Ok((initial.cursor, row))
}

pub(super) fn next(world: u64, owner: &str, input: &Value) -> Result<Value, String> {
    let cursor = JsonCursor::parse(input)?;
    // A retired world may still have its terminal marker for this owner.
    match crate::player::spatial_next(owner, cursor) {
        Ok(Some(update)) => update_json(world, Some(cursor), &update),
        result => {
            check_world(world, cursor.world)?;
            result.map(|_| Value::Null).map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::CHARACTER;

    const CURSOR: SpatialCursor = SpatialCursor {
        world: u64::MAX,
        session: u64::MAX,
        id: (1 << 53) + 1,
        position: (1 << 53) + 2,
    };

    fn row(offset: u64) -> Found {
        Found {
            instance: u64::MAX - offset,
            uuid: [0; 16],
            kind: CHARACTER,
            x: -f32::MAX,
            y: -f32::MIN_POSITIVE,
            z: -f32::MAX,
        }
    }

    #[test]
    fn spatial_largest_replacement_and_concurrent_hp_fit_one_notice() {
        let n = MAX_SPATIAL_ROWS as u64;
        let event = SpatialEvent::Changed {
            entered: (0..n).map(row).collect(),
            left: (n..n + 1).map(row).collect(),
            removed: (n + 1..2 * n).map(row).collect(),
        };
        let prior = SpatialCursor {
            position: CURSOR.position - 1,
            ..CURSOR
        };
        let update = SpatialUpdate {
            cursor: CURSOR,
            event,
        };
        let output = update_json(CURSOR.world, Some(prior), &update).unwrap();
        assert_eq!(output["entered"][0]["instance"], u64::MAX.to_string());
        assert_eq!(
            output["entered"][0]["uuid"],
            "00000000-0000-0000-0000-000000000000"
        );
        assert_eq!(JsonCursor::parse(&output["cursor"]).unwrap(), CURSOR);
        validate_spatial_payload(&output).unwrap();
        // Also reserve room for an HP delivery and both rearm errors.
        let reply = json!({"result":{"spatial":{"update":output},"health":"x".repeat(2048)}});
        let bytes = serde_json::to_vec(&reply).unwrap();
        assert!(
            bytes.len() <= gatekit_session::inspector::LIMIT,
            "{} bytes",
            bytes.len()
        );
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        validate_spatial_payload(&parsed["result"]["spatial"]["update"]).unwrap();
        let mut invalid = output;
        invalid["left"][0] = invalid["entered"][0].clone();
        assert!(validate_spatial_payload(&invalid).is_err());
    }

    #[test]
    fn spatial_json_separates_unknown_empty_recovery_and_retirement() {
        let previous = SpatialCursor {
            position: 0,
            ..CURSOR
        };
        let render = |world, event| {
            update_json(
                world,
                Some(previous),
                &SpatialUpdate {
                    cursor: CURSOR,
                    event,
                },
            )
        };
        let unknown = render(CURSOR.world, SpatialEvent::Gap(Err(Error::Unavailable))).unwrap();
        assert!(unknown["members"].is_null());
        assert_eq!(unknown["error"], "Unavailable");
        let recovered = render(CURSOR.world, SpatialEvent::Gap(Ok(vec![]))).unwrap();
        assert_eq!(recovered["members"], json!([]));
        assert!(recovered["error"].is_null());
        assert!(render(5, SpatialEvent::Gap(Ok(vec![row(0)]))).is_err());
        let lost = render(CURSOR.world, SpatialEvent::CenterLost).unwrap();
        assert_eq!(lost["event"], "CenterLost");
        let retired = render(5, SpatialEvent::WorldEnded).unwrap();
        assert_eq!(retired["event"], "WorldEnded");
        assert_eq!(retired["cursor"]["world"], CURSOR.world);
        for output in [unknown, recovered, lost, retired] {
            validate_spatial_payload(&output).unwrap();
        }
    }
}
