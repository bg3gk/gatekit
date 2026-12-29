//! One health history per exact identity. Reader IDs are global to the book,
//! including after the last reader releases a target.
use super::*;
use gatekit_sdk::inapi::{HealthCursor, HealthEvent, HealthUpdate, HitPoints};

impl Stream<HitPoints> {
    pub(in crate::player::inapi) fn sample(
        &mut self,
        state: Result<Option<HitPoints>, Error>,
    ) -> usize {
        self.publish(state, |_, _| true)
    }

    pub(in crate::player::inapi) fn terminal(&self) -> bool {
        self.state == Ok(None)
    }

    // Native callbacks run on the publishing thread and cannot wait for
    // the history lock. Keep the inspector asleep until those callbacks
    // have read and rearmed. Each reader contributes at most one signal.
    pub(in crate::player::inapi) fn stage(
        &mut self,
        state: Result<Option<HitPoints>, Error>,
        inspector: &mut Vec<Signal>,
    ) -> usize {
        self.publish_with(
            state,
            |_, _| true,
            |signal| match signal {
                Signal::Inspector(..) => inspector.push(signal),
                Signal::Native(..) => signal.notify(),
            },
        )
    }

    pub(in crate::player::inapi) fn watch(
        &mut self,
        owner: &str,
        world: u64,
        session: u64,
        serial: &mut u64,
    ) -> Result<HealthUpdate, Error> {
        let initial = self.state?.ok_or(Error::Stale)?;
        self.last_id = *serial;
        let id = self.register(owner, world, session)?;
        *serial = id;
        Ok(HealthUpdate {
            cursor: HealthCursor {
                world,
                session,
                id,
                position: self.position,
            },
            event: HealthEvent::Snapshot(initial),
        })
    }

    pub(in crate::player::inapi) fn change(
        &self,
        owner: &str,
        cursor: HealthCursor,
    ) -> Result<Option<HealthUpdate>, Error> {
        if !cursor.valid() {
            return Err(Error::Invalid);
        }
        if self.generation != Some((cursor.world, cursor.session)) {
            return Err(Error::Stale);
        }
        let Some((position, change)) = self.read(owner, cursor.id, cursor.position)? else {
            return if self.terminal() {
                Err(Error::Stale)
            } else {
                Ok(None)
            };
        };
        let event = match change {
            Change::Changed(h) => HealthEvent::Changed(h),
            Change::Ended(_) => HealthEvent::Ended,
            Change::Gap(state) => HealthEvent::Gap(state),
            Change::Appeared(_) => return Err(Error::Unavailable),
        };
        Ok(Some(HealthUpdate {
            cursor: HealthCursor { position, ..cursor },
            event,
        }))
    }
}
