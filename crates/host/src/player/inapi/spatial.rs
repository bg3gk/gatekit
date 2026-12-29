//! One moving sphere per distinct centre and radius, irrespective of reader count.
//! Sampling, baseline registration and cursor assignment share one critical section.
use super::{
    Error, Target,
    events::{Signal, Stream},
    reaction,
    spatial_source::{SourceIndex, removed},
};
use gatekit_sdk::inapi::{SpatialCursor, SpatialEvent, SpatialSubscription, SpatialUpdate};
use std::sync::{
    Mutex, MutexGuard,
    atomic::{
        AtomicBool, AtomicU64,
        Ordering::{AcqRel, Acquire, Release},
    },
};

const QUERIES: usize = 8;
const READERS: usize = 128;
static BOOK: Mutex<Book> = Mutex::new(Book {
    entries: Vec::new(),
    serial: 0,
});
static ACTIVE: AtomicBool = AtomicBool::new(false);
static RETIRED: AtomicU64 = AtomicU64::new(0);
static CANCEL: Mutex<Vec<(Box<str>, SpatialSubscription)>> = Mutex::new(Vec::new());

struct Entry {
    center: Target,
    radius: f32,
    source: SourceIndex,
    history: Stream<SpatialEvent>,
}

impl Entry {
    fn update(&mut self) {
        if self.history.finished() {
            return;
        }
        let world = self.center.world;
        let result = self.source.sample(self.center, self.radius);
        if world <= RETIRED.load(Acquire) {
            self.history.finish(SpatialEvent::WorldEnded);
        } else if matches!(result, Err(Error::Stale)) {
            self.history.finish(SpatialEvent::CenterLost);
        } else {
            self.history.membership(
                result.and_then(|sample| {
                    if sample.world != world {
                        return Err(Error::Unavailable);
                    }
                    Ok(sample.rows)
                }),
                |handle| removed(world, handle),
            );
        }
    }
}

struct Book {
    entries: Vec<Entry>,
    serial: u64,
}
impl Book {
    fn find(&mut self, id: u64) -> Result<&mut Entry, Error> {
        self.entries
            .iter_mut()
            .find(|e| e.history.contains(id))
            .ok_or(Error::Stale)
    }

    fn release(&mut self, owner: &str, id: SpatialSubscription) -> Result<(), Error> {
        if let Ok(entry) = self.find(id.id) {
            if entry.center.world != id.world {
                return Err(Error::Stale);
            }
            entry.history.release(owner, id.id)?;
        }
        Ok(())
    }

    fn drain(&mut self) {
        if let Ok(mut requests) = CANCEL.try_lock() {
            for (owner, id) in requests.drain(..) {
                let _ = self.release(&owner, id);
            }
        }
        self.entries.retain(|e| e.history.active());
        let retired = RETIRED.load(Acquire);
        for entry in &mut self.entries {
            if entry.center.world <= retired {
                entry.history.finish(SpatialEvent::WorldEnded);
            }
        }
    }

    fn subscribe(
        &mut self,
        owner: &str,
        center: Target,
        radius: f32,
        session: u64,
    ) -> Result<SpatialUpdate, Error> {
        if center.world <= RETIRED.load(Acquire) {
            return Err(Error::Stale);
        }
        if center.instance == 0 || center.uuid == [0; 16] || !radius.is_finite() || radius < 0.0 {
            return Err(Error::Invalid);
        }
        // Leave terminal cursors readable until cancellation or pressure
        // from a new reader. Never evict an active observation.
        if self
            .entries
            .iter()
            .map(|e| e.history.count())
            .sum::<usize>()
            >= READERS
        {
            let index = self
                .entries
                .iter()
                .position(|e| e.history.finished())
                .ok_or(Error::Capacity)?;
            self.entries.remove(index);
        }
        let entry = if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.center == center && e.radius == radius)
        {
            &mut self.entries[i]
        } else {
            if self
                .entries
                .iter()
                .filter(|e| !e.history.finished())
                .count()
                >= QUERIES
            {
                return Err(Error::Capacity);
            }
            self.entries.push(Entry {
                center,
                radius,
                source: SourceIndex::default(),
                history: Stream::default(),
            });
            self.entries.last_mut().unwrap()
        };
        entry.update();
        entry
            .history
            .start_spatial(owner, center.world, session, &mut self.serial)
    }
}

struct Guard(MutexGuard<'static, Book>);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.drain();
        ACTIVE.store(
            self.0.entries.iter().any(|e| !e.history.finished()),
            Release,
        );
    }
}
fn lock(worker: bool) -> Result<Guard, Error> {
    let mut book = if worker {
        BOOK.lock().map_err(|_| Error::Unavailable)?
    } else {
        BOOK.try_lock().map_err(|_| Error::Busy)?
    };
    book.drain();
    Ok(Guard(book))
}

pub(crate) fn spatial_subscribe(
    owner: &str,
    center: Target,
    radius: f32,
) -> Result<SpatialUpdate, Error> {
    lock(false)?
        .0
        .subscribe(owner, center, radius, reaction::session()?)
}
pub(crate) fn spatial_next(
    owner: &str,
    cursor: SpatialCursor,
) -> Result<Option<SpatialUpdate>, Error> {
    lock(false)?
        .0
        .find(cursor.id)?
        .history
        .spatial_change(owner, cursor)
}
pub(in crate::player) fn tool_next(
    owner: &str,
    cursor: SpatialCursor,
) -> Result<Option<SpatialUpdate>, Error> {
    lock(true)?
        .0
        .find(cursor.id)?
        .history
        .spatial_change(owner, cursor)
}
pub(crate) fn spatial_arm(
    owner: &str,
    cursor: SpatialCursor,
    signal: Signal,
) -> Result<bool, Error> {
    let mut guard = lock(matches!(signal, Signal::Inspector(..)))?;
    let history = &mut guard.0.find(cursor.id)?.history;
    if history.finished() {
        history.spatial_change(owner, cursor)?;
    }
    history.arm(owner, cursor, signal)
}
pub(crate) fn spatial_unsubscribe(
    owner: &str,
    id: SpatialSubscription,
) -> Result<SpatialSubscription, Error> {
    if !id.valid() {
        return Err(Error::Invalid);
    }
    if id.session != reaction::session()? {
        return Err(Error::Stale);
    }
    match lock(false) {
        Ok(mut guard) => guard.0.release(owner, id)?,
        Err(Error::Busy) => {
            let mut requests = CANCEL.try_lock().map_err(|_| Error::Busy)?;
            if requests.len() >= READERS {
                return Err(Error::Capacity);
            }
            requests.push((owner.into(), id));
            ACTIVE.store(true, Release);
        }
        Err(e) => return Err(e),
    }
    Ok(id)
}
pub(crate) fn spatial_disconnect(owner: &str) {
    if let Ok(mut guard) = lock(true) {
        for entry in &mut guard.0.entries {
            entry.history.disconnect(owner);
        }
    }
}
pub(in crate::player) fn retire(world: u64) {
    RETIRED.fetch_max(world, AcqRel);
    drop(lock(false));
}
pub(in crate::player) fn refresh() {
    if ACTIVE.load(Acquire)
        && let Ok(mut guard) = lock(false)
    {
        for entry in &mut guard.0.entries {
            entry.update();
        }
    }
}
