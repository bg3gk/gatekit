//! One bounded history per source. The source holds its own lock through
//! observation or registration, then returns an owned copy before any client
//! code runs. Cancellation cannot recall an already returned copy.
use super::Error;
use gatekit_sdk::inapi::{
    ReactionCursor, ReactionEvent, ReactionOffer, ReactionSubscription, ReactionUpdate,
};
use gatekit_session::inspector::Wake;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(in crate::player) mod attack;
pub(in crate::player) mod cower;
pub(in crate::player) mod flag;
mod health;
mod native;
mod spatial;
pub(in crate::player) mod status_change;
pub(in crate::player) mod status_request;
pub(in crate::player) mod travel;
pub(in crate::player) use native::{Delivery, Request};
pub(super) use native::{arm, disarm};

#[cfg(test)]
mod tests;

const HISTORY: usize = 64;
const READERS: usize = 128;
// A package ID (up to 128 bytes) plus Host-owned generation/connection labels.
const OWNER_BYTES: usize = 256;

#[derive(Clone, Copy)]
enum Change<T> {
    Appeared(T),
    Changed(T),
    Ended(T),
    Gap(Result<Option<T>, Error>),
}

struct Reader {
    owner: Box<str>,
    id: u64,
    start: u64,
    wait: Option<Signal>,
    initial: Initial,
}

// Enrollment precedes observation. Keep the first complete publication even
// when another change arrives before the waiting callback runs.
enum Initial {
    Live,
    Waiting,
    Ready(Result<Box<ReactionUpdate>, Error>),
}

/// Only Host-owned primitives are signalled under the journal lock.
pub(crate) enum Signal {
    Inspector(Wake, Arc<AtomicBool>),
    Native(std::sync::Weak<native::Pending>),
}

impl Signal {
    pub(in crate::player) fn notify(self) {
        match self {
            Self::Inspector(wake, ready) => {
                ready.store(true, Ordering::Release);
                wake.notify();
            }
            Self::Native(pending) => {
                if let Some(wait) = pending.upgrade() {
                    wait.notify();
                }
            }
        }
    }
}

impl Reader {
    fn notify(&mut self) {
        if let Some(wait) = self.wait.take() {
            wait.notify();
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // Covers cancellation, disconnect, retirement and exhausted cursors.
        self.notify();
    }
}

pub(super) struct Stream<T> {
    generation: Option<(u64, u64)>,
    retired: u64,
    state: Result<Option<T>, Error>,
    position: u64,
    last_id: u64,
    readers: Vec<Reader>,
    history: VecDeque<Change<T>>,
}

impl<T> Default for Stream<T> {
    fn default() -> Self {
        Self {
            generation: None,
            retired: 0,
            state: Err(Error::Unavailable),
            position: 0,
            last_id: 0,
            readers: Vec::new(),
            history: VecDeque::new(),
        }
    }
}

impl<T: Clone + PartialEq> Stream<T> {
    pub(super) fn count(&self) -> usize {
        self.readers.len()
    }

    pub(super) fn contains(&self, id: u64) -> bool {
        self.readers.iter().any(|reader| reader.id == id)
    }

    pub(super) fn release(&mut self, owner: &str, id: u64) -> Result<(), Error> {
        self.remove(owner, id)
    }

    pub(super) fn active(&self) -> bool {
        !self.readers.is_empty()
    }

    fn register(&mut self, owner: &str, world: u64, session: u64) -> Result<u64, Error> {
        if world <= self.retired || self.generation.is_some_and(|g| g != (world, session)) {
            return Err(Error::Stale);
        }
        if session == 0 || owner.len() > OWNER_BYTES {
            return Err(Error::Invalid);
        }
        if self.readers.len() == READERS || self.position == u64::MAX {
            return Err(Error::Capacity);
        }
        self.last_id = self.last_id.checked_add(1).ok_or(Error::Capacity)?;
        self.generation = Some((world, session));
        self.readers.push(Reader {
            owner: owner.into(),
            id: self.last_id,
            start: self.position,
            wait: None,
            initial: Initial::Live,
        });
        Ok(self.last_id)
    }

    fn reader_mut(&mut self, owner: &str, cursor: ReactionCursor) -> Result<&mut Reader, Error> {
        if !cursor.valid() {
            return Err(Error::Invalid);
        }
        if self.generation != Some((cursor.world, cursor.session)) {
            return Err(Error::Stale);
        }
        let reader = self
            .readers
            .iter_mut()
            .find(|r| r.id == cursor.id && &*r.owner == owner)
            .ok_or(Error::Stale)?;
        if matches!(reader.initial, Initial::Waiting | Initial::Ready(Err(_)))
            || cursor.position < reader.start
            || cursor.position > self.position
        {
            return Err(Error::Invalid);
        }
        Ok(reader)
    }

    /// Check and arm are one operation relative to publication. Return true
    /// if the cursor is already readable without installing a wait.
    pub(super) fn arm(
        &mut self,
        owner: &str,
        cursor: ReactionCursor,
        signal: Signal,
    ) -> Result<bool, Error> {
        let ready = cursor.position != self.position;
        let reader = self.reader_mut(owner, cursor)?;
        if !ready {
            reader.notify();
            reader.wait = Some(signal);
        }
        Ok(ready)
    }

    pub(super) fn retire(&mut self, world: u64) {
        self.retired = self.retired.max(world);
        if self.generation.is_none_or(|(current, _)| current <= world) {
            self.readers.clear();
            self.history.clear();
            self.generation = None;
            self.state = Err(Error::Unavailable);
            self.position = 0;
        }
    }

    pub(super) fn disconnect(&mut self, owner: &str) {
        self.readers.retain(|r| &*r.owner != owner);
        if !self.active() {
            self.history.clear();
        }
    }

    fn remove(&mut self, owner: &str, id: u64) -> Result<(), Error> {
        let Some(index) = self.readers.iter().position(|r| r.id == id) else {
            return Ok(());
        };
        if &*self.readers[index].owner != owner {
            return Err(Error::Stale);
        }
        self.readers.swap_remove(index);
        if !self.active() {
            self.history.clear();
        }
        Ok(())
    }

    /// A failed observation breaks continuity. Recovery supplies a new
    /// baseline, never a conjectured end or appearance during the gap.
    fn publish(&mut self, state: Result<Option<T>, Error>, same: fn(T, T) -> bool) -> usize
    where
        T: Copy,
    {
        self.publish_with(state, same, Signal::notify)
    }

    fn publish_with(
        &mut self,
        state: Result<Option<T>, Error>,
        same: fn(T, T) -> bool,
        mut notify: impl FnMut(Signal),
    ) -> usize
    where
        T: Copy,
    {
        let old = std::mem::replace(&mut self.state, state);
        if old == state || !self.active() {
            return 0;
        }
        let before = self.position;
        match (old, state) {
            (Err(_), _) | (_, Err(_)) => self.push_with(Change::Gap(state), &mut notify),
            (Ok(Some(a)), Ok(Some(b))) if same(a, b) => {
                self.push_with(Change::Changed(b), &mut notify)
            }
            (Ok(a), Ok(b)) => {
                if let Some(value) = a {
                    self.push_with(Change::Ended(value), &mut notify);
                }
                if let Some(value) = b {
                    self.push_with(Change::Appeared(value), &mut notify);
                }
            }
        }
        (self.position - before) as usize
    }

    fn push(&mut self, change: Change<T>) {
        self.push_with(change, Signal::notify);
    }

    fn push_with(&mut self, change: Change<T>, mut notify: impl FnMut(Signal)) {
        let Some(next) = self.position.checked_add(1) else {
            self.readers.clear();
            self.history.clear();
            return;
        };
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(change);
        self.position = next;
        for reader in &mut self.readers {
            if let Some(signal) = reader.wait.take() {
                notify(signal);
            }
        }
    }

    // A cursor is a replay position, not an acknowledgement. A client
    // retrying a lost response may read the same position again.
    fn read(&self, owner: &str, id: u64, after: u64) -> Result<Option<(u64, Change<T>)>, Error> {
        let reader = self
            .readers
            .iter()
            .find(|r| r.id == id && &*r.owner == owner)
            .ok_or(Error::Stale)?;
        if matches!(reader.initial, Initial::Waiting | Initial::Ready(Err(_)))
            || after < reader.start
            || after > self.position
        {
            return Err(Error::Invalid);
        }
        if after == self.position {
            return Ok(None);
        }
        let first = self.position - self.history.len() as u64;
        if after < first {
            return Ok(Some((self.position, Change::Gap(self.state.clone()))));
        }
        Ok(Some((
            after + 1,
            self.history[(after - first) as usize].clone(),
        )))
    }
}

impl Stream<ReactionOffer> {
    pub(super) fn begin(
        &mut self,
        owner: &str,
        world: u64,
        session: u64,
    ) -> Result<ReactionSubscription, Error> {
        let id = self.register(owner, world, session)?;
        self.readers.last_mut().unwrap().initial = Initial::Waiting;
        Ok(ReactionSubscription { world, session, id })
    }

    pub(super) fn initial(
        &mut self,
        owner: &str,
        id: ReactionSubscription,
        signal: Option<Signal>,
    ) -> Result<Option<ReactionUpdate>, Error> {
        if !id.valid() {
            return Err(Error::Invalid);
        }
        if self.generation != Some((id.world, id.session)) {
            return Err(Error::Stale);
        }
        let reader = self
            .readers
            .iter_mut()
            .find(|r| r.id == id.id && &*r.owner == owner)
            .ok_or(Error::Stale)?;
        match &reader.initial {
            Initial::Live => Err(Error::Invalid),
            Initial::Ready(result) => result.as_deref().copied().map(Some).map_err(|e| *e),
            Initial::Waiting => {
                if let Some(signal) = signal {
                    reader.notify();
                    reader.wait = Some(signal);
                }
                Ok(None)
            }
        }
    }

    fn resolve(&mut self) -> usize {
        let Some((world, session)) = self.generation else {
            return 0;
        };
        let mut count = 0;
        for reader in &mut self.readers {
            if matches!(reader.initial, Initial::Waiting) {
                reader.start = self.position;
                reader.initial = Initial::Ready(self.state.map(|value| {
                    Box::new(ReactionUpdate {
                        cursor: ReactionCursor {
                            world,
                            session,
                            id: reader.id,
                            position: self.position,
                        },
                        event: ReactionEvent::Snapshot(value),
                    })
                }));
                count += usize::from(reader.wait.is_some());
                reader.notify();
            }
        }
        count
    }

    pub(super) fn observe(
        &mut self,
        state: Result<Option<ReactionOffer>, Error>,
        same: fn(ReactionOffer, ReactionOffer) -> bool,
    ) -> usize {
        if state == self.state {
            return self.resolve();
        }
        let state = state.and_then(|value| {
            if let Some(offer) = value {
                if offer.world <= self.retired
                    || self
                        .generation
                        .is_some_and(|g| g != (offer.world, offer.session))
                {
                    return Err(Error::Stale);
                }
                if !offer.valid() {
                    return Err(Error::Unavailable);
                }
            }
            Ok(value)
        });
        // No older reader needs a change record for its own initial state.
        if !self.readers.is_empty()
            && self
                .readers
                .iter()
                .all(|r| matches!(r.initial, Initial::Waiting))
        {
            self.state = state;
        }
        let count = self.publish(state, same);
        count + self.resolve()
    }

    pub(super) fn subscribe(
        &mut self,
        owner: &str,
        world: u64,
        session: u64,
    ) -> Result<ReactionUpdate, Error> {
        let initial = self.state?;
        if initial.is_some_and(|o| (o.world, o.session) != (world, session)) {
            return Err(Error::Stale);
        }
        let id = self.register(owner, world, session)?;
        Ok(ReactionUpdate {
            cursor: ReactionCursor {
                world,
                session,
                id,
                position: self.position,
            },
            event: ReactionEvent::Snapshot(initial),
        })
    }

    pub(super) fn next(
        &mut self,
        owner: &str,
        cursor: ReactionCursor,
    ) -> Result<Option<ReactionUpdate>, Error> {
        if !cursor.valid() {
            return Err(Error::Invalid);
        }
        if self.generation != Some((cursor.world, cursor.session)) {
            return Err(Error::Stale);
        }
        let Some((position, change)) = self.read(owner, cursor.id, cursor.position)? else {
            return Ok(None);
        };
        let event = match change {
            Change::Appeared(o) => ReactionEvent::Appeared(o),
            Change::Changed(o) => ReactionEvent::Changed(o),
            Change::Ended(o) => ReactionEvent::Ended(o),
            Change::Gap(state) => ReactionEvent::Gap(state),
        };
        Ok(Some(ReactionUpdate {
            cursor: ReactionCursor { position, ..cursor },
            event,
        }))
    }

    pub(super) fn cancel(
        &mut self,
        owner: &str,
        subscription: ReactionSubscription,
    ) -> Result<(), Error> {
        if !subscription.valid() {
            return Err(Error::Invalid);
        }
        if self.generation != Some((subscription.world, subscription.session)) {
            return Err(Error::Stale);
        }
        self.remove(owner, subscription.id)
    }
}

use crate::player::{CALL, Context, LIVE};
use std::sync::atomic::Ordering::Acquire;
fn caller(owner: &str, world: u64) -> Result<&'static Context, Error> {
    let (ctx, kind, generation) = CALL.get();
    if generation != world
        || !matches!(
            kind,
            crate::player::sdk::RESEARCH
                | crate::player::sdk::INAPI_WAKE
                | crate::player::sdk::KEY_DOWN
        )
    {
        return Err(Error::Stale);
    }
    LIVE.get()
        .ok_or(Error::Unavailable)?
        .extension_endpoints()
        .iter()
        .copied()
        .find(|p| p.id == owner && std::ptr::eq(ctx, *p) && p.active.load(Acquire))
        .ok_or(Error::Stale)
}
