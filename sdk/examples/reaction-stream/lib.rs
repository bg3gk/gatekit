//! In a developer session send RESEARCH selectors 1, 2 and 3 to this package.
//! The reader survives between commands. No selector submits an answer.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{Error, ReactionCursor, ReactionStream, ReactionUpdate, format_uuid},
};
use serde_json::{Value, json};
use std::{
    panic::catch_unwind,
    sync::{Mutex, OnceLock},
};

static CLIENT: OnceLock<Client> = OnceLock::new();
static STREAM: Mutex<Option<ReactionStream>> = Mutex::new(None);

fn report(cursor: ReactionCursor, event: &str) -> Value {
    json!({"world":cursor.world,"session":cursor.session.to_string(),
           "id":cursor.id.to_string(),"position":cursor.position.to_string(),"event":event})
}

fn describe(update: ReactionUpdate) -> Value {
    let mut row = report(update.cursor, update.event.name());
    match update.event.offer() {
        Ok(Some(offer)) => {
            row["question"] = json!(offer.question.to_string());
            row["option"] = json!(offer.option.to_string());
            row["interrupt"] = json!(format_uuid(offer.event));
            row["reactor"] = json!(format_uuid(offer.reactor));
            row["provoker"] = json!(format_uuid(offer.provoker));
            row["action"] = json!(offer.action_name());
            row["cost"] = json!(offer.reaction_cost());
            row["points"] = json!(offer.points);
        }
        Ok(None) => row["question"] = Value::Null,
        Err(error) => row["error"] = json!(error.as_str()),
    }
    row
}

fn invoke(client: Client, event: &sdk::Event) -> Result<Value, Error> {
    let mut held = STREAM.try_lock().map_err(|_| Error::Busy)?;
    if event.kind != sdk::RESEARCH {
        *held = None;
        return Ok(json!({"event":"Released","world":event.generation}));
    }
    if event.value == 1 {
        if held.is_some() {
            return Err(Error::Busy);
        }
        let stream = client.game().combat().subscribe()?;
        if stream.cursor().world != event.generation {
            return Err(Error::Stale);
        }
        let snapshot = stream.initial();
        *held = Some(stream);
        return Ok(describe(snapshot));
    }
    let stream = held.as_mut().ok_or(Error::Stale)?;
    if stream.cursor().world != event.generation {
        return Err(Error::Stale);
    }
    match event.value {
        2 => Ok(match stream.next_event()? {
            Some(update) => describe(update),
            None => report(stream.cursor(), "Idle"),
        }),
        3 => {
            stream.unsubscribe()?;
            let row = report(stream.cursor(), "Unsubscribed");
            *held = None;
            Ok(row)
        }
        _ => Err(Error::Invalid),
    }
}

unsafe extern "C" fn callback(event: *const sdk::Event) {
    // SAFETY: Host lends the event for the duration of this call.
    let (Some(&client), Some(event)) = (CLIENT.get(), unsafe { event.as_ref() }) else {
        return;
    };
    if catch_unwind(|| {
        let mut row = invoke(client, event).unwrap_or_else(|e| json!({"error":e.as_str()}));
        row["probe"] = json!("stream");
        row["selector"] = json!(event.value);
        client.log(&row.to_string());
    })
    .is_err()
    {
        client.log("Reaction observer failed");
    }
}

/// # Safety
/// Host supplies an immutable process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if !client.supports(sdk::CAN_WORLD | sdk::CAN_RESEARCH) || CLIENT.set(client).is_err() {
        return 2;
    }
    for kind in [sdk::WORLD_LEAVE, sdk::SHUTDOWN, sdk::RESEARCH] {
        if !client.subscribe(kind, callback) {
            return 3;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdk::inapi::ReactionEvent;

    #[test]
    fn log_distinguishes_snapshot_source_loss_and_idle_at_exact_positions() {
        let cursor = ReactionCursor {
            world: 4,
            session: u64::MAX,
            id: 1 << 53,
            position: (1 << 53) + 1,
        };
        let snapshot = describe(ReactionUpdate {
            cursor,
            event: ReactionEvent::Snapshot(None),
        });
        assert_eq!(snapshot["id"], "9007199254740992");
        assert_eq!(snapshot["position"], "9007199254740993");
        assert_eq!(snapshot["session"], "18446744073709551615");
        assert_eq!(snapshot.get("question"), Some(&Value::Null));
        let gap = describe(ReactionUpdate {
            cursor,
            event: ReactionEvent::Gap(Err(Error::Unavailable)),
        });
        assert_eq!(gap["event"], "Gap");
        assert_eq!(gap["error"], "Unavailable");
        assert!(gap.get("question").is_none());
        let idle = report(cursor, "Idle");
        assert_eq!(idle["event"], "Idle");
        assert!(idle.get("question").is_none());
    }
}
