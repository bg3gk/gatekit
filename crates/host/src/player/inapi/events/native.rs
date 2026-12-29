//! Only the session owner handles admission and delivery. Publication sets
//! two flags. A future may be dropped on another thread, so cancellation
//! uses a bounded mailbox independent of the game source's lock.
use super::{Error, ReactionCursor, Signal};
use crate::player::{Context, Event, LIVE, exchange::extensions::Continuation, inapi, sdk};
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering::*},
    mpsc::{self, Receiver, SyncSender},
};

const LIMIT: usize = 256;

#[derive(Clone, Copy, PartialEq)]
pub(in crate::player) struct Request {
    pub(in crate::player) cursor: ReactionCursor,
    pub(in crate::player) key: u32,
    pub(in crate::player) token: u64,
}

pub(crate) struct Pending {
    owner: Box<str>,
    revision: u64,
    request: Request,
    ready: AtomicBool,
    dirty: Arc<AtomicBool>,
    guest: Option<Box<Continuation>>,
}

impl Pending {
    pub(super) fn notify(&self) {
        self.ready.store(true, Release);
        self.dirty.store(true, Release);
    }
}

struct Queue {
    waits: Vec<Arc<Pending>>,
    cancelled: Receiver<(Box<str>, Request)>,
}

pub(in crate::player) struct Delivery {
    dirty: Arc<AtomicBool>,
    queue: Mutex<Queue>,
    cancel: SyncSender<(Box<str>, Request)>,
}

impl Default for Delivery {
    fn default() -> Self {
        let (cancel, cancelled) = mpsc::sync_channel(LIMIT);
        Self {
            dirty: Arc::default(),
            queue: Mutex::new(Queue {
                waits: Vec::new(),
                cancelled,
            }),
            cancel,
        }
    }
}

impl Delivery {
    pub(in crate::player) fn ready(&self) -> bool {
        self.dirty.load(Acquire)
    }

    fn queue(&self) -> Result<MutexGuard<'_, Queue>, Error> {
        let mut queue = self.queue.try_lock().map_err(|_| Error::Busy)?;
        let Queue { waits, cancelled } = &mut *queue;
        for (owner, request) in cancelled.try_iter().take(LIMIT) {
            waits.retain(|w| w.guest.is_some() || w.owner != owner || w.request != request);
        }
        Ok(queue)
    }

    fn cancel(&self, owner: &str, request: Request) -> Result<(), Error> {
        self.cancel
            .try_send((owner.into(), request))
            .map_err(|_| Error::Capacity)?;
        self.dirty.store(true, Release);
        Ok(())
    }

    pub(in crate::player) fn register(
        &self,
        owner: &str,
        revision: u64,
        request: Request,
        arm: impl FnOnce(Signal) -> Result<bool, Error>,
    ) -> Result<bool, Error> {
        self.insert(owner, revision, request, None, arm)
    }

    pub(in crate::player) fn park(
        &self,
        owner: &str,
        revision: u64,
        request: Request,
        task: Continuation,
        arm: impl FnOnce(Signal) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        self.insert(owner, revision, request, Some(Box::new(task)), arm)?;
        Ok(())
    }

    fn insert(
        &self,
        owner: &str,
        revision: u64,
        request: Request,
        guest: Option<Box<Continuation>>,
        arm: impl FnOnce(Signal) -> Result<bool, Error>,
    ) -> Result<bool, Error> {
        let mut queue = self.queue()?;
        let replace = queue
            .waits
            .iter()
            .position(|w| &*w.owner == owner && w.request.token == request.token);
        if let Some(index) = replace {
            // Host assigns a unique call ID. Only that same listener can
            // rearm its slot from inside delivery, even with a full queue.
            let old = &queue.waits[index];
            if guest.is_none()
                || old.guest.is_none()
                || old.revision != revision
                || !old.ready.load(Acquire)
            {
                return Err(Error::Conflict);
            }
        } else if queue.waits.len() == LIMIT
            || (guest.is_some() && queue.waits.iter().filter(|w| &*w.owner == owner).count() >= 32)
        {
            return Err(Error::Capacity);
        }
        let wait = Arc::new(Pending {
            owner: owner.into(),
            revision,
            request,
            ready: false.into(),
            dirty: self.dirty.clone(),
            guest,
        });
        if arm(Signal::Native(Arc::downgrade(&wait)))? {
            if wait.guest.is_none() {
                return Ok(true);
            }
            // A backlogged Wasm reader yields to the next owner boundary.
            wait.notify();
        }
        if let Some(index) = replace {
            queue.waits[index] = wait;
        } else {
            queue.waits.push(wait);
        }
        Ok(false)
    }

    pub(in crate::player) fn cancel_guest(
        &self,
        owner: &str,
        revision: u64,
        token: u64,
    ) -> Result<(), Error> {
        let mut queue = self.queue()?;
        let index = queue
            .waits
            .iter()
            .position(|w| {
                w.guest.is_some()
                    && &*w.owner == owner
                    && w.revision == revision
                    && w.request.token == token
            })
            .ok_or(Error::Stale)?;
        queue.waits.remove(index);
        Ok(())
    }

    pub(in crate::player) fn retire_guests(&self) {
        if let Ok(mut queue) = self.queue() {
            queue
                .waits
                .retain(|w| w.guest.as_ref().is_none_or(|task| task.active()));
        }
    }

    fn take(&self, retiring: Option<u64>) -> Vec<Arc<Pending>> {
        self.dirty.swap(false, AcqRel);
        let Ok(mut queue) = self.queue() else {
            self.dirty.store(true, Release);
            return Vec::new();
        };
        let mut batch = Vec::new();
        queue.waits.retain(|wait| {
            if wait.ready.load(Acquire) || retiring == Some(wait.request.cursor.world) {
                batch.push(wait.clone());
                // Earlier callbacks in this batch may cancel a later task.
                // Reserve each slot until rearm, completion or cancellation.
                wait.guest.is_some() && retiring.is_none()
            } else {
                true
            }
        });
        batch
    }

    fn deliver_guest(&self, wait: &Arc<Pending>, task: &Continuation) {
        let position = |q: &Queue| q.waits.iter().position(|w| Arc::ptr_eq(w, wait));
        if !self.queue().is_ok_and(|q| position(&q).is_some()) {
            return;
        }
        let deferred = task.deliver();
        // A rearm replaced this exact Arc. A retired group removed it.
        if let Ok(mut queue) = self.queue()
            && let Some(index) = position(&queue)
        {
            if let Some(next) = deferred {
                queue.waits[index] = Arc::new(Pending {
                    owner: wait.owner.clone(),
                    revision: wait.revision,
                    request: wait.request,
                    ready: true.into(),
                    dirty: self.dirty.clone(),
                    guest: Some(Box::new(next)),
                });
                self.dirty.store(true, Release);
            } else {
                queue.waits.remove(index);
            }
        }
    }

    pub(in crate::player) fn dispatch(&self, plugins: &[&Context], world: u64, retiring: bool) {
        for wait in self.take(retiring.then_some(world)) {
            if let Some(task) = &wait.guest {
                if !retiring && wait.request.cursor.world == world {
                    self.deliver_guest(&wait, task);
                }
                continue;
            }
            if wait.request.cursor.world == world
                && let Some(ctx) = plugins
                    .iter()
                    .find(|ctx| ctx.id == *wait.owner && ctx.generation() == wait.revision)
            {
                ctx.deliver(&Event {
                    size: size_of::<Event>() as u32,
                    kind: sdk::INAPI_WAKE,
                    generation: world,
                    value: wait.request.token,
                });
            }
        }
    }
}

fn handle(owner: &str, bytes: &[u8], remove: bool) -> Result<bool, Error> {
    let (head, tail) = bytes.split_at_checked(12).ok_or(Error::Invalid)?;
    let key = u32::from_le_bytes(head[..4].try_into().unwrap());
    let token = u64::from_le_bytes(head[4..].try_into().unwrap());
    let cursor = ReactionCursor::decode(tail).ok_or(Error::Invalid)?;
    if !cursor.valid() || token == 0 {
        return Err(Error::Invalid);
    }
    let arm: fn(&str, ReactionCursor, Signal) -> Result<bool, Error> = match key {
        sdk::INAPI_COMBAT_INITIAL if cursor.position == 0 => {
            |owner, cursor: ReactionCursor, signal| {
                inapi::reaction::arm_initial(owner, cursor.subscription(), signal)
            }
        }
        sdk::INAPI_COMBAT_NEXT => inapi::reaction::arm,
        sdk::INAPI_ATTACK_NEXT => super::attack::arm,
        sdk::INAPI_HEALTH_NEXT => inapi::health_arm,
        sdk::INAPI_COWER_NEXT => super::cower::arm,
        sdk::INAPI_PARTY_NEXT => |o, c, s| super::travel::PARTY.arm(o, c, s),
        sdk::INAPI_ZONE_NEXT => |o, c, s| super::travel::ZONE.arm(o, c, s),
        sdk::INAPI_STORY_FLAG_NEXT => super::flag::arm,
        sdk::INAPI_STATUS_CHANGE_NEXT => super::status_change::arm,
        sdk::INAPI_STATUS_REPLY => super::status_request::arm,
        sdk::INAPI_SPATIAL_NEXT => inapi::spatial_arm,
        sdk::INAPI_EXTENSION_NEXT => crate::player::exchange::extensions::arm_native,
        _ => return Err(Error::Invalid),
    };
    let session = LIVE.get().ok_or(Error::Unavailable)?;
    let request = Request { cursor, key, token };
    if remove {
        session.waits.cancel(owner, request)?;
        return Ok(false);
    }
    session.arm_wait(owner, request, |signal| arm(owner, cursor, signal))
}

fn reply(result: Result<bool, Error>) -> Vec<u8> {
    match result {
        Ok(ready) => vec![0, u8::from(ready)],
        Err(error) => vec![error as u8, 0],
    }
}

pub(in crate::player::inapi) fn arm(owner: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    Some(reply(handle(owner, bytes, false)))
}

pub(in crate::player::inapi) fn disarm(owner: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    Some(reply(handle(owner, bytes, true)))
}

#[cfg(test)]
mod tests;
