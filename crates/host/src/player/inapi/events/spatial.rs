//! Store one current snapshot and bounded, atomic membership deltas.
//! The session and world belong to the stream. Instance includes the salt.
//! UUID and position are descriptive and may change without a transition.
use super::*;
#[cfg(test)]
mod tests;
use gatekit_sdk::inapi::{
    Found, MAX_SPATIAL_ROWS, SpatialCursor, SpatialEvent as Event, SpatialUpdate,
};

impl Stream<Event> {
    pub(in crate::player::inapi) fn finished(&self) -> bool {
        matches!(self.state, Ok(Some(Event::CenterLost | Event::WorldEnded)))
    }

    pub(in crate::player::inapi) fn finish(&mut self, end: Event) {
        if !self.finished() {
            if end == Event::WorldEnded {
                self.history.clear();
            }
            self.state = Ok(Some(end.clone()));
            self.push(Change::Ended(end));
        }
    }

    pub(in crate::player::inapi) fn membership(
        &mut self,
        rows: Result<Vec<Found>, Error>,
        removed: impl Fn(u64) -> bool,
    ) {
        if self.finished() {
            return;
        }
        let rows = rows.and_then(|mut rows| {
            if rows.len() > MAX_SPATIAL_ROWS {
                return Err(Error::Capacity);
            }
            rows.sort_unstable_by_key(|r| r.instance);
            if rows.windows(2).any(|w| w[0].instance == w[1].instance) {
                return Err(Error::Unavailable);
            }
            Ok(Some(Event::Snapshot(rows)))
        });
        let old = std::mem::replace(&mut self.state, rows);
        if !self.active() {
            return;
        }
        match (&old, &self.state) {
            (Ok(Some(Event::Snapshot(a))), Ok(Some(Event::Snapshot(b)))) => {
                let (mut entered, mut left, mut gone) = (Vec::new(), Vec::new(), Vec::new());
                let mut rest = b.iter().peekable();
                for prev in a {
                    while rest.peek().is_some_and(|n| n.instance < prev.instance) {
                        entered.push(*rest.next().unwrap());
                    }
                    if rest.next_if(|r| r.instance == prev.instance).is_none() {
                        if removed(prev.instance) {
                            gone.push(*prev);
                        } else {
                            left.push(*prev);
                        }
                    }
                }
                entered.extend(rest.copied());
                if !(entered.is_empty() && left.is_empty() && gone.is_empty()) {
                    self.push(Change::Changed(Event::Changed {
                        entered,
                        left,
                        removed: gone,
                    }));
                }
            }
            _ if old != self.state => self.push(Change::Gap(self.state.clone())),
            _ => {}
        }
    }

    pub(in crate::player::inapi) fn start_spatial(
        &mut self,
        owner: &str,
        world: u64,
        session: u64,
        serial: &mut u64,
    ) -> Result<SpatialUpdate, Error> {
        let event = self.state.clone()?.ok_or(Error::Stale)?;
        if !matches!(event, Event::Snapshot(_)) {
            return Err(Error::Stale);
        }
        self.last_id = *serial;
        *serial = self.register(owner, world, session)?;
        Ok(SpatialUpdate {
            cursor: SpatialCursor {
                world,
                session,
                id: *serial,
                position: self.position,
            },
            event,
        })
    }

    pub(in crate::player::inapi) fn spatial_change(
        &self,
        owner: &str,
        cursor: SpatialCursor,
    ) -> Result<Option<SpatialUpdate>, Error> {
        if !cursor.valid() {
            return Err(Error::Invalid);
        }
        if self.generation != Some((cursor.world, cursor.session)) {
            return Err(Error::Stale);
        }
        let Some((position, change)) = self.read(owner, cursor.id, cursor.position)? else {
            return if self.finished() {
                Err(Error::Stale)
            } else {
                Ok(None)
            };
        };
        let event = match change {
            Change::Changed(event) | Change::Ended(event) => event,
            Change::Gap(Ok(Some(Event::Snapshot(rows)))) => Event::Gap(Ok(rows)),
            Change::Gap(Ok(Some(end @ (Event::CenterLost | Event::WorldEnded)))) => end,
            Change::Gap(Err(e)) => Event::Gap(Err(e)),
            _ => return Err(Error::Unavailable),
        };
        Ok(Some(SpatialUpdate {
            cursor: SpatialCursor { position, ..cursor },
            event,
        }))
    }
}
