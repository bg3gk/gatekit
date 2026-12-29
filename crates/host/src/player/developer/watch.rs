//! One automatic reader per service and connection. Only signalled readers
//! touch their journal. A single notification may cover both services.
use super::super::inapi::{events::Signal, spatial::tool_next, spatial_arm, spatial_disconnect};
use crate::research::inspector::{health, spatial};
use gatekit_sdk::inapi::{Error, HealthUpdate, ReactionCursor as Cursor, SpatialUpdate};
use gatekit_session::inspector::Wake;
use serde_json::{Value, json};
use std::{
    marker::PhantomData,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) trait Service: Sized {
    fn subscribe(world: u64, request: &Value) -> Result<(Cursor, Value), String>;
    fn arm(cursor: Cursor, signal: Signal) -> Result<bool, Error>;
    fn disconnect();
    fn read(cursor: Cursor) -> Result<Option<Self>, Error>;
    fn encode(self, previous: Cursor) -> Result<(Cursor, bool, Value), String>;
}

const SPATIAL: &str = "developer:spatial-watch";

impl Service for SpatialUpdate {
    fn subscribe(world: u64, request: &Value) -> Result<(Cursor, Value), String> {
        spatial::subscribe(world, SPATIAL, &request["target"], &request["radius"])
    }
    fn arm(cursor: Cursor, signal: Signal) -> Result<bool, Error> {
        spatial_arm(SPATIAL, cursor, signal)
    }
    fn disconnect() {
        spatial_disconnect(SPATIAL);
    }
    fn read(cursor: Cursor) -> Result<Option<Self>, Error> {
        tool_next(SPATIAL, cursor)
    }
    fn encode(self, previous: Cursor) -> Result<(Cursor, bool, Value), String> {
        let row = spatial::update_json(previous.world, Some(previous), &self)?;
        Ok((self.cursor, self.event.ended(), row))
    }
}

#[derive(Default)]
pub(super) struct Delivery {
    health: Channel<HealthUpdate>,
    spatial: Channel<SpatialUpdate>,
}

impl Delivery {
    pub(super) fn clear(&mut self) {
        self.health.0 = None;
        self.spatial.0 = None;
    }

    pub(super) fn signalled(&mut self) -> bool {
        // Mark both pending even if the first was already signalled.
        self.health.signalled() | self.spatial.signalled()
    }

    pub(super) fn command(
        &mut self,
        request: &Value,
        world: u64,
        wake: &Wake,
    ) -> Result<Value, String> {
        match request["op"].as_str() {
            Some("healthWatch") => self.health.start(request, world, wake),
            Some("spatialWatch") => self.spatial.start(request, world, wake),
            Some("healthUnwatch") => Ok(self.health.stop()),
            Some("spatialUnwatch") => Ok(self.spatial.stop()),
            Some("watchNotice") => {
                let mut notice = json!({});
                for (name, row) in [
                    ("health", self.health.take(wake)),
                    ("spatial", self.spatial.take(wake)),
                ] {
                    if !row.is_null() {
                        notice[name] = row;
                    }
                }
                Ok(notice)
            }
            _ => Err("Unknown watch request".into()),
        }
    }
}

pub(super) struct Channel<T: Service>(pub(super) Option<Watch<T>>);

impl<T: Service> Default for Channel<T> {
    fn default() -> Self {
        Self(None)
    }
}

pub(super) struct Watch<T: Service> {
    pub(super) cursor: Cursor,
    pub(super) ready: Arc<AtomicBool>,
    pub(super) pending: bool,
    service: PhantomData<T>,
}

impl<T: Service> Drop for Watch<T> {
    fn drop(&mut self) {
        T::disconnect();
    }
}

impl<T: Service> Watch<T> {
    pub(super) fn new(cursor: Cursor) -> Self {
        Self {
            cursor,
            ready: Arc::default(),
            pending: false,
            service: PhantomData,
        }
    }

    fn arm(&self, wake: &Wake) -> Result<(), String> {
        let signal = Signal::Inspector(wake.clone(), self.ready.clone());
        if T::arm(self.cursor, signal).map_err(|e| e.to_string())? {
            // Already buffered. The worker checks readiness after dispatch.
            self.ready.store(true, Ordering::Release);
        }
        Ok(())
    }
}

impl<T: Service> Channel<T> {
    pub(super) fn signalled(&mut self) -> bool {
        let Some(watch) = self.0.as_mut() else {
            return false;
        };
        if watch.pending || !watch.ready.swap(false, Ordering::Acquire) {
            return false;
        }
        watch.pending = true;
        true
    }

    fn start(&mut self, request: &Value, world: u64, wake: &Wake) -> Result<Value, String> {
        if self.0.is_some() {
            return Err("A watch for this service is already active".into());
        }
        let (cursor, update) = T::subscribe(world, request)?;
        let watch = Watch::new(cursor);
        watch.arm(wake)?;
        self.0 = Some(watch);
        Ok(json!({"watching":true, "update":update}))
    }

    pub(super) fn stop(&mut self) -> Value {
        self.0 = None;
        json!({"watching":false})
    }

    fn take(&mut self, wake: &Wake) -> Value {
        self.notice(T::read, |watch| watch.arm(wake))
    }

    pub(super) fn notice(
        &mut self,
        read: impl FnOnce(Cursor) -> Result<Option<T>, Error>,
        arm: impl FnOnce(&Watch<T>) -> Result<(), String>,
    ) -> Value {
        let Some(mut watch) = self.0.take_if(|watch| watch.pending) else {
            return Value::Null;
        };
        watch.pending = false;
        let previous = watch.cursor;
        let update = match read(previous) {
            Ok(Some(update)) => update,
            Ok(None) => return health::failure(previous, Error::Unavailable.to_string()),
            Err(error) => return health::failure(previous, error.to_string()),
        };
        let (cursor, ended, row) = match update.encode(previous) {
            Ok(row) => row,
            Err(error) => return health::failure(previous, error),
        };
        let mut notice = Value::Null;
        if !ended {
            watch.cursor = cursor;
            if let Err(error) = arm(&watch) {
                notice = health::failure(cursor, error);
            } else {
                self.0 = Some(watch);
            }
        }
        notice["update"] = row;
        notice
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::{CHARACTER, Found, SpatialEvent};

    fn cursor(id: u64) -> Cursor {
        Cursor {
            world: 4,
            session: 3,
            id,
            position: (1 << 53) + 1,
        }
    }

    #[test]
    fn spatial_coalesced_wakes_rearm_only_the_service_that_delivered() {
        let mut delivery = Delivery {
            health: Channel(Some(Watch::new(cursor(1)))),
            spatial: Channel(Some(Watch::new(cursor(2)))),
        };
        let signal = delivery.spatial.0.as_ref().unwrap().ready.clone();
        signal.store(true, Ordering::Release);
        delivery
            .health
            .0
            .as_ref()
            .unwrap()
            .ready
            .store(true, Ordering::Release);
        assert!(delivery.signalled());
        assert!(!delivery.signalled());
        assert!(delivery.health.0.as_ref().unwrap().pending);
        let item = Found {
            instance: 7,
            uuid: [0; 16],
            kind: CHARACTER,
            x: 0.,
            y: 1.,
            z: 2.,
        };
        let row = delivery.spatial.notice(
            |previous| {
                assert_eq!(previous, cursor(2));
                Ok(Some(SpatialUpdate {
                    cursor: Cursor {
                        position: previous.position + 1,
                        ..previous
                    },
                    event: SpatialEvent::Changed {
                        entered: vec![item],
                        left: vec![],
                        removed: vec![],
                    },
                }))
            },
            |watch| {
                assert_eq!(watch.cursor.position, cursor(2).position + 1);
                watch.ready.store(true, Ordering::Release);
                Ok(())
            },
        );
        assert_eq!(row["update"]["entered"][0]["instance"], "7");
        assert!(delivery.health.0.as_ref().unwrap().pending);
        assert!(delivery.signalled());
        let done = delivery.spatial.notice(
            |cursor| {
                Ok(Some(SpatialUpdate {
                    cursor: Cursor {
                        position: cursor.position + 10,
                        ..cursor
                    },
                    event: SpatialEvent::WorldEnded,
                }))
            },
            |_| panic!("terminal publication rearmed"),
        );
        assert_eq!(done["update"]["event"], "WorldEnded");
        assert!(delivery.spatial.0.is_none());
        signal.store(true, Ordering::Release);
        assert!(!delivery.signalled());
        delivery.clear();
    }

    #[test]
    fn spatial_tool_cancellation_detaches_old_notifications_and_leaves_hp_armed() {
        let mut delivery = Delivery {
            health: Channel(Some(Watch::new(cursor(1)))),
            spatial: Channel(Some(Watch::new(cursor(2)))),
        };
        let old = delivery.spatial.0.as_ref().unwrap().ready.clone();
        let wake = Wake::new().unwrap();
        let stop = json!({"op":"spatialUnwatch"});
        for _ in 0..2 {
            assert_eq!(
                delivery.command(&stop, 4, &wake).unwrap()["watching"],
                false
            );
        }
        delivery.spatial.0 = Some(Watch::new(cursor(3)));
        old.store(true, Ordering::Release);
        assert!(!delivery.signalled());
        assert_eq!(
            delivery
                .command(&json!({"op":"watchNotice"}), 4, &wake)
                .unwrap(),
            json!({})
        );
        assert_eq!(delivery.health.0.as_ref().unwrap().cursor, cursor(1));
        assert_eq!(delivery.spatial.0.as_ref().unwrap().cursor, cursor(3));
    }
}
