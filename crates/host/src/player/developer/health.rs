//! Ordinary HP uses the same one-shot delivery as membership changes.
use super::{
    super::inapi::{events::Signal, health::tool_next, health_arm, health_disconnect},
    watch::Service,
};
use crate::research::inspector::health;
use gatekit_sdk::inapi::{Error, HealthCursor, HealthUpdate};
use serde_json::Value;

const OWNER: &str = "developer:health-watch";

impl Service for HealthUpdate {
    fn subscribe(world: u64, request: &Value) -> Result<(HealthCursor, Value), String> {
        health::subscribe(world, OWNER, &request["target"])
    }
    fn arm(cursor: HealthCursor, signal: Signal) -> Result<bool, Error> {
        health_arm(OWNER, cursor, signal)
    }
    fn disconnect() {
        health_disconnect(OWNER);
    }
    fn read(cursor: HealthCursor) -> Result<Option<Self>, Error> {
        tool_next(OWNER, cursor)
    }
    fn encode(self, previous: HealthCursor) -> Result<(HealthCursor, bool, Value), String> {
        let row = health::update_json(previous.world, Some(previous), self)?;
        Ok((self.cursor, self.event.current() == Ok(None), row))
    }
}

#[cfg(test)]
mod tests {
    use super::super::watch::{Channel, Watch};
    use super::*;
    use gatekit_sdk::inapi::{HealthEvent, HitPoints};
    use std::sync::atomic::Ordering;

    fn reader(id: u64) -> Watch<HealthUpdate> {
        Watch::new(HealthCursor {
            world: 5,
            session: 3,
            id,
            position: 0,
        })
    }

    #[test]
    fn health_wakes_once_for_a_buffered_item_and_rearms_at_the_delivered_position() {
        let mut delivery = Channel(Some(reader(4)));
        let unexpected = |_| panic!("unrelated wake read the journal");
        assert!(!delivery.signalled());
        assert!(delivery.notice(unexpected, |_| panic!()).is_null());
        let ready = delivery.0.as_ref().unwrap().ready.clone();
        ready.store(true, Ordering::Release);
        for position in 1..=2 {
            assert!(delivery.signalled());
            assert!(!delivery.signalled());
            let row = delivery.notice(
                |cursor| {
                    assert_eq!(cursor.position + 1, position);
                    Ok(Some(HealthUpdate {
                        cursor: HealthCursor { position, ..cursor },
                        event: HealthEvent::Changed(HitPoints {
                            current: 5,
                            maximum: 9,
                        }),
                    }))
                },
                |watch| {
                    assert_eq!(watch.cursor.position, position);
                    // The second entry was published before this reader resumed.
                    if position == 1 {
                        watch.ready.store(true, Ordering::Release);
                    }
                    Ok(())
                },
            );
            assert_eq!(row["update"]["cursor"]["position"], position.to_string());
        }
        assert!(!delivery.signalled());
        assert!(delivery.notice(unexpected, |_| panic!()).is_null());
        for _ in 0..2 {
            assert_eq!(delivery.stop()["watching"], false);
        }
        delivery.0 = Some(reader(5));
        ready.store(true, Ordering::Release);
        assert!(!delivery.signalled());
        assert!(delivery.notice(unexpected, |_| panic!()).is_null());
    }

    #[test]
    fn health_world_loss_leaves_no_waiter_and_preserves_any_last_delivery() {
        for after_read in [false, true] {
            let mut delivery = Channel(Some(reader(17)));
            delivery.0.as_mut().unwrap().pending = true;
            let row = delivery.notice(
                |cursor| {
                    if !after_read {
                        return Err(Error::Stale);
                    }
                    Ok(Some(HealthUpdate {
                        cursor: HealthCursor {
                            position: 1,
                            ..cursor
                        },
                        event: HealthEvent::Gap(Err(Error::Unavailable)),
                    }))
                },
                |_| Err(Error::Stale.to_string()),
            );
            assert!(delivery.0.is_none());
            assert_eq!(row["error"], "Stale");
            assert_eq!(row["subscription"]["id"], "17");
            assert_eq!(row.get("update").is_some(), after_read);
        }
    }
}
