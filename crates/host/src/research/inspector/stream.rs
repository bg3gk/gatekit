//! Shared JSON representation of an InAPI journal position and its reader.
use super::{JsonSessionId, decimal_id};
use gatekit_sdk::inapi::{Error, ReactionCursor as Cursor, ReactionSubscription as Subscription};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn check_world(world: u64, observed: u64) -> Result<(), String> {
    if world == 0 {
        Err(Error::NoWorld.to_string())
    } else if world != observed {
        Err(Error::Stale.to_string())
    } else {
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JsonCursor {
    world: u64,
    session: String,
    id: String,
    position: String,
}

impl JsonCursor {
    pub(super) fn parse(input: &Value) -> Result<Cursor, String> {
        if !input.is_object() {
            return Err(Error::Invalid.to_string());
        }
        let cursor = Self::deserialize(input).map_err(|e| e.to_string())?;
        let id = |value: &str| decimal_id(value).ok_or("Expected a canonical decimal u64 string");
        let cursor = Cursor {
            world: cursor.world,
            session: id(&cursor.session)?,
            id: id(&cursor.id)?,
            position: id(&cursor.position)?,
        };
        cursor
            .valid()
            .then_some(cursor)
            .ok_or_else(|| Error::Invalid.to_string())
    }
}

pub(super) fn subscription_json(key: Subscription) -> Value {
    json!({"world":key.world,"session":key.session.to_string(),"id":key.id.to_string()})
}

pub(super) fn cursor_json(key: Cursor) -> (Value, Value) {
    let subscription = subscription_json(key.subscription());
    let mut cursor = subscription.clone();
    cursor["position"] = json!(key.position.to_string());
    (subscription, cursor)
}

pub(super) fn unsubscribe(
    active_world: Option<u64>,
    owner: &str,
    input: &Value,
    cancel: impl FnOnce(&str, Subscription) -> Result<Subscription, Error>,
) -> Result<Value, String> {
    let (generation, session, id) = JsonSessionId::parse(input)?;
    let subscription = Subscription {
        world: generation,
        session,
        id,
    };
    if !subscription.valid() {
        return Err(Error::Invalid.to_string());
    }
    if let Some(world) = active_world {
        check_world(world, subscription.world)?;
    }
    let reply = cancel(owner, subscription).map_err(|e| e.to_string())?;
    if reply != subscription {
        return Err(Error::Unavailable.to_string());
    }
    Ok(subscription_json(reply))
}
