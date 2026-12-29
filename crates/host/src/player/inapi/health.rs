//! A replication callback only marks a handle. The SDL owner publishes at
//! most one fresh pair per marked target, including a new baseline on recovery.
use super::{
    Error, Local, Target, World,
    events::{Signal, Stream},
    failure, health_source, reaction,
};
use gatekit_sdk::inapi::{HealthCursor, HealthSubscription, HealthUpdate, HitPoints};
use std::{
    cell::Cell,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
    },
};

const TARGETS: usize = 32;
const READERS: usize = 128;
// World::storage_index admits only handles with (handle >> 54) < 64.
// Keep the two flags in unused high bits so a late callback cannot mark
// another handle after the last reader released and reused this slot.
const VALUE: u64 = 1 << 63;
const REMOVE: u64 = 1 << 62;
const FLAGS: u64 = VALUE | REMOVE;
static MARKS: [AtomicU64; TARGETS] = [const { AtomicU64::new(0) }; TARGETS];
static PENDING: AtomicBool = AtomicBool::new(false);
static OFFLINE: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LOSS: AtomicBool = AtomicBool::new(false);
static RETIRED: AtomicU64 = AtomicU64::new(0);
static BOOK: Mutex<Book> = Mutex::new(Book {
    entries: Vec::new(),
    serial: 0,
});
// Drop cannot retry a busy unsubscribe. Drain requests under the book lock
// before the next publication, checking the original owner and world again.
static CANCEL: Mutex<Vec<(Box<str>, HealthSubscription)>> = Mutex::new(Vec::new());

pub(super) fn listens() -> bool {
    ACTIVE.load(Acquire)
}

pub(super) fn dirty(handle: u64) {
    mark_change(handle, VALUE);
}

pub(super) fn removing(handle: u64) {
    mark_change(handle, REMOVE);
}

fn mark_slot(mark: &AtomicU64, handle: u64, change: u64) -> bool {
    mark.try_update(AcqRel, Acquire, |state| {
        (state & !FLAGS == handle).then_some(state | change)
    })
    .is_ok()
}

fn mark_change(handle: u64, change: u64) {
    if handle == 0 {
        LOSS.store(true, Release);
        PENDING.store(true, Release);
    } else {
        for mark in &MARKS {
            if mark_slot(mark, handle, change) {
                PENDING.store(true, Release);
            }
        }
    }
}

struct Entry {
    target: Target,
    slot: usize,
    history: Stream<HitPoints>,
}

#[derive(Default)]
struct Book {
    entries: Vec<Entry>,
    serial: u64,
}

impl Book {
    fn release(&mut self, owner: &str, id: HealthSubscription) -> Result<(), Error> {
        if let Ok(entry) = self.find(id.id) {
            if entry.target.world != id.world {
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
        } else {
            PENDING.store(true, Release);
        }
        self.retain();
    }

    fn find(&mut self, id: u64) -> Result<&mut Entry, Error> {
        self.entries
            .iter_mut()
            .find(|entry| entry.history.contains(id))
            .ok_or(Error::Stale)
    }

    fn retain(&mut self) {
        let retired = RETIRED.load(Acquire);
        self.entries.retain(|entry| {
            if entry.target.world > retired && entry.history.active() {
                return true;
            }
            MARKS[entry.slot].store(0, Release);
            false
        });
        ACTIVE.store(!self.entries.is_empty(), Release);
    }

    fn subscribe(
        &mut self,
        owner: &str,
        target: Target,
        session: u64,
        read: impl FnOnce(Target) -> Result<HitPoints, Error>,
    ) -> Result<HealthUpdate, Error> {
        if target.world <= RETIRED.load(Acquire) {
            return Err(Error::Stale);
        }
        if target.instance == 0 || target.instance & FLAGS != 0 || target.uuid == [0; 16] {
            return Err(Error::Invalid);
        }
        if self
            .entries
            .iter()
            .map(|entry| entry.history.count())
            .sum::<usize>()
            >= READERS
        {
            return Err(Error::Capacity);
        }
        let entry = if let Some(entry) = self.entries.iter_mut().find(|e| e.target == target) {
            if entry.history.terminal() {
                return Err(Error::Stale);
            }
            entry
        } else {
            let slot = MARKS
                .iter()
                .position(|mark| mark.load(Acquire) == 0)
                .ok_or(Error::Capacity)?;
            // Publish interest before sampling. A concurrent batch is either
            // in this baseline or leaves a mark for the next drain.
            MARKS[slot].store(target.instance, Release);
            ACTIVE.store(true, Release);
            self.entries.push(Entry {
                target,
                slot,
                history: Stream::default(),
            });
            self.entries.last_mut().unwrap()
        };
        let initial = read(target)?;
        if target.world <= RETIRED.load(Acquire) {
            return Err(Error::Stale);
        }
        entry.history.sample(Ok(Some(initial)));
        entry
            .history
            .watch(owner, target.world, session, &mut self.serial)
    }
}

struct Guard(MutexGuard<'static, Book>);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.retain();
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

pub(crate) fn health_subscribe(owner: &str, target: Target) -> Result<HealthUpdate, Error> {
    health_source::prepare()?;
    let session = reaction::session()?;
    lock(false)?
        .0
        .subscribe(owner, target, session, |t| super::health(t).map(Into::into))
}

pub(crate) fn health_next(
    owner: &str,
    cursor: HealthCursor,
) -> Result<Option<HealthUpdate>, Error> {
    lock(false)?
        .0
        .find(cursor.id)?
        .history
        .change(owner, cursor)
}

pub(in crate::player) fn tool_next(
    owner: &str,
    cursor: HealthCursor,
) -> Result<Option<HealthUpdate>, Error> {
    lock(true)?.0.find(cursor.id)?.history.change(owner, cursor)
}

pub(crate) fn health_arm(owner: &str, cursor: HealthCursor, signal: Signal) -> Result<bool, Error> {
    let mut guard = lock(matches!(signal, Signal::Inspector(..)))?;
    let history = &mut guard.0.find(cursor.id)?.history;
    if history.terminal() {
        history.change(owner, cursor)?;
    }
    history.arm(owner, cursor, signal)
}

// The worker already matched the complete subscription with its reader.
// Release it synchronously before the same future can subscribe again.
pub(in crate::player) fn worker_unsubscribe(
    owner: &str,
    id: HealthSubscription,
) -> Result<HealthSubscription, Error> {
    lock(true)?.0.release(owner, id)?;
    Ok(id)
}

pub(crate) fn health_unsubscribe(
    owner: &str,
    id: HealthSubscription,
) -> Result<HealthSubscription, Error> {
    if !id.valid() {
        return Err(Error::Invalid);
    }
    if id.world <= RETIRED.load(Acquire) || id.session != reaction::session()? {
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
            drop(requests);
            PENDING.store(true, Release);
        }
        Err(error) => return Err(error),
    }
    Ok(id)
}

pub(crate) fn health_disconnect(owner: &str) {
    if let Ok(mut guard) = lock(true) {
        for entry in &mut guard.0.entries {
            entry.history.disconnect(owner);
        }
    }
}

pub(crate) fn health_retire(world: u64) {
    RETIRED.fetch_max(world, AcqRel);
    PENDING.store(true, Release);
    drop(lock(false));
}

pub(in crate::player) fn refresh(inspector: &mut Vec<Signal>) {
    if !listens() {
        return;
    }
    let available = health_source::available();
    if OFFLINE.load(Acquire) == !available && !PENDING.load(Acquire) {
        return;
    }
    let Ok(mut guard) = lock(false) else {
        return;
    };
    PENDING.store(false, Release);
    guard.0.drain();
    let lost = LOSS.swap(false, AcqRel);
    let restored = OFFLINE.swap(!available, AcqRel);
    let view = super::LIVE.get().and_then(|s| s.client_view().ok());
    let source = Local {
        reads: Cell::new(TARGETS * 3),
        bytes: Cell::new(TARGETS * 32),
    };
    for entry in &mut guard.0.entries {
        if entry.history.terminal() {
            continue;
        }
        let mark = &MARKS[entry.slot];
        if lost || !available {
            entry.history.stage(Err(Error::Unavailable), inspector);
            if !available {
                continue;
            }
        }
        if restored || lost {
            mark.fetch_or(VALUE, Release);
        }
        let Some((world, proof)) = view else {
            PENDING.store(true, Release);
            continue;
        };
        if entry.target.world != world {
            continue;
        }
        let flags = mark.fetch_and(!FLAGS, AcqRel);
        if flags & REMOVE != 0 {
            // Remove signals a component transition. Only the salt directory
            // can establish retirement. It can change later than this batch.
            let slot = World::storage_index(&source, proof.directory(), entry.target.instance)
                .map_err(failure);
            if slot == Err(Error::Stale) {
                entry.history.stage(Ok(None), inspector);
                continue;
            }
            if flags & VALUE == 0 {
                entry.history.stage(Err(Error::Unavailable), inspector);
                mark.fetch_or(REMOVE, Release);
                PENDING.store(true, Release);
                continue;
            }
        }
        if flags & VALUE != 0 {
            let state = super::health(entry.target).map(|hp| Some(hp.into()));
            if state.is_err() && flags & REMOVE != 0 {
                // A failed read after a combined batch does not clear a
                // pending retirement. Only the directory is rechecked.
                mark.fetch_or(REMOVE, Release);
                PENDING.store(true, Release);
            }
            entry.history.stage(state, inspector);
        }
    }
}

#[cfg(test)]
pub(in crate::player) mod fixture {
    use super::*;
    // Both the production book and local Book tests share the mark table.
    pub(in crate::player) static TABLE: Mutex<()> = Mutex::new(());

    pub(in crate::player) fn subscribe(owner: &str, target: Target) -> Result<HealthUpdate, Error> {
        lock(true)?.0.subscribe(owner, target, u64::MAX, |_| {
            Ok(HitPoints {
                current: 10,
                maximum: 10,
            })
        })
    }

    pub(in crate::player) fn publish(
        cursor: HealthCursor,
        hp: Option<i32>,
    ) -> Result<usize, Error> {
        let state = hp.map(|current| HitPoints {
            current,
            maximum: 10,
        });
        let mut signals = Vec::new();
        let count = lock(true)?
            .0
            .find(cursor.id)?
            .history
            .stage(Ok(state), &mut signals);
        for signal in signals {
            signal.notify();
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::{Health, HealthEvent};

    #[test]
    fn inspector_wakes_once_after_the_native_read_window() {
        let mut history = Stream::default();
        let hp = |current| {
            Ok(Some(HitPoints {
                current,
                maximum: 10,
            }))
        };
        history.sample(hp(10));
        let mut serial = 0;
        let worker = history.watch("script", 1, 2, &mut serial).unwrap();
        let native = history.watch("mod", 1, 2, &mut serial).unwrap();
        let ready = std::sync::Arc::new(AtomicBool::new(false));
        let wake = gatekit_session::inspector::Wake::new().unwrap();
        let signal = Signal::Inspector(wake, ready.clone());
        assert!(!history.arm("script", worker.cursor, signal).unwrap());
        let mut signals = Vec::new();
        history.stage(hp(10), &mut signals);
        assert!(signals.is_empty());
        history.stage(hp(7), &mut signals);
        history.stage(hp(10), &mut signals);
        assert_eq!(signals.len(), 1);
        assert!(!ready.load(Acquire));
        let first = history.change("mod", native.cursor).unwrap().unwrap();
        assert_eq!(first.event.current(), hp(7));
        signals.pop().unwrap().notify();
        assert!(ready.load(Acquire));
        let next = history.change("script", worker.cursor).unwrap().unwrap();
        assert_eq!(next.event, first.event);
        assert_eq!(
            history
                .change("script", next.cursor)
                .unwrap()
                .unwrap()
                .event
                .current(),
            hp(10)
        );
    }

    #[test]
    fn late_removal_cannot_mark_a_recycled_slot() {
        let old = 0x01c0_0001_0000_002a;
        let fresh = 0x01c0_0002_0000_002a;
        let mark = AtomicU64::new(old);
        assert!(mark_slot(&mark, old, REMOVE));
        mark.store(fresh, Release);
        assert!(!mark_slot(&mark, old, REMOVE));
        assert!(mark_slot(&mark, fresh, VALUE));
        assert_eq!(mark.fetch_and(!FLAGS, AcqRel), fresh | VALUE);
        assert!(mark_slot(&mark, fresh, REMOVE));
        assert!(mark_slot(&mark, fresh, VALUE));
        assert_eq!(mark.fetch_and(!FLAGS, AcqRel), fresh | FLAGS);
        assert_eq!(mark.load(Acquire), fresh);
    }

    #[test]
    fn hp_pairs_ignore_metadata_but_preserve_distinct_publications() {
        let base = Health {
            current: 4,
            maximum: 8,
            revision: 1,
            age_micros: 2,
        };
        let a = HitPoints::from(base);
        let b = HitPoints {
            current: 4,
            maximum: 10,
        };
        let c = HitPoints {
            current: 8,
            maximum: 16,
        };
        let mut history = Stream::default();
        let mut id = 0;
        history.sample(Ok(Some(a)));
        let start = history.watch("a", 1, 2, &mut id).unwrap();
        let later = Health {
            revision: 8,
            age_micros: 300,
            ..base
        };
        assert_eq!(history.sample(Ok(Some(later.into()))), 0);
        assert_eq!(history.change("a", start.cursor), Ok(None));
        assert_eq!(history.sample(Ok(Some(b))), 1);
        assert_eq!(history.sample(Ok(Some(a))), 1);
        assert_eq!(history.sample(Ok(Some(c))), 1);
        let mut cursor = start.cursor;
        for expected in [b, a, c] {
            let update = history.change("a", cursor).unwrap().unwrap();
            assert_eq!(update.event, HealthEvent::Changed(expected));
            assert!(update.follows(Some(cursor)));
            cursor = update.cursor;
        }
        assert_eq!(history.sample(Err(Error::Unavailable)), 1);
        assert_eq!(history.sample(Err(Error::Unavailable)), 0);
        assert_eq!(history.sample(Ok(Some(c))), 1);
        let lost = history.change("a", cursor).unwrap().unwrap();
        assert_eq!(lost.event, HealthEvent::Gap(Err(Error::Unavailable)));
        let fresh = history.change("a", lost.cursor).unwrap().unwrap();
        assert_eq!(fresh.event, HealthEvent::Gap(Ok(Some(c))));
    }

    #[test]
    fn two_targets_and_a_reused_slot_never_share_history_or_reader_ids() {
        let _table = fixture::TABLE.lock().unwrap();
        let mut book = Book::default();
        let first = Target {
            world: u64::MAX,
            instance: 0x100000002,
            uuid: [1; 16],
        };
        let second = Target {
            instance: 0x200000002,
            uuid: [2; 16],
            ..first
        };
        let full = HitPoints {
            current: 10,
            maximum: 10,
        };
        let hit = HitPoints { current: 7, ..full };
        let a = book.subscribe("a", first, 5, |_| Ok(full)).unwrap();
        let other = book.subscribe("b", second, 5, |_| Ok(full)).unwrap();
        let b = book.subscribe("b", first, 5, |_| Ok(hit)).unwrap();
        assert_eq!(book.entries.len(), 2);
        assert_ne!(a.cursor.id, other.cursor.id);
        assert_eq!(b.cursor.position, 1);
        assert_eq!(b.event, HealthEvent::Snapshot(hit));
        let history = &mut book.find(a.cursor.id).unwrap().history;
        assert_eq!(
            history.change("a", a.cursor).unwrap().unwrap().event,
            HealthEvent::Changed(hit)
        );
        assert_eq!(history.change("b", b.cursor), Ok(None));
        assert_eq!(history.release("b", a.cursor.id), Err(Error::Stale));
        history.release("a", a.cursor.id).unwrap();
        history.release("a", a.cursor.id).unwrap();
        history.sample(Ok(Some(full)));
        let healed = history.change("b", b.cursor).unwrap().unwrap();
        assert_eq!(healed.event, HealthEvent::Changed(full));
        history.sample(Ok(None));
        let end = history.change("b", healed.cursor).unwrap().unwrap();
        assert_eq!(end.event, HealthEvent::Ended);
        assert_eq!(history.change("b", end.cursor), Err(Error::Stale));
        let untouched = &mut book.find(other.cursor.id).unwrap().history;
        assert_eq!(untouched.change("b", other.cursor), Ok(None));
        for entry in &mut book.entries {
            entry.history.disconnect("b");
        }
        book.retain();
        assert!(book.entries.is_empty());
        assert!(!listens());
        let new = book.subscribe("b", second, 5, |_| Ok(hit)).unwrap();
        assert!(new.cursor.id > b.cursor.id);
        assert!(book.find(b.cursor.id).is_err());
        // A late cancellation can neither release a replacement nor cross owners.
        let deferred = |owner: &str, cursor: HealthCursor| {
            CANCEL
                .lock()
                .unwrap()
                .push((owner.into(), cursor.subscription()));
        };
        deferred("b", b.cursor);
        deferred("a", new.cursor);
        book.drain();
        assert!(book.find(new.cursor.id).is_ok());
        deferred("b", new.cursor);
        book.drain();
        assert!(book.entries.is_empty());
    }
}
