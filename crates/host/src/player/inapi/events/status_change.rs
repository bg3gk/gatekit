//! Only the Story callback captures changes. Its queue stays separate from
//! the journal so a synchronous notification never waits on the reader.
use super::*;
use crate::player::inapi::{character, reaction, routing, server_handles, story};
use crossbeam_queue::ArrayQueue;
use gatekit_sdk::inapi::{StatusChange, StatusChangeUpdate, Target};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering::*},
};

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
static SOURCE: Mutex<Option<Arc<Source>>> = Mutex::new(None);
static SERIAL: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LOST: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);

struct Watch {
    source: Arc<Source>,
    stream: Stream<StatusChange>,
}

struct Source {
    target: Target,
    generation: u64,
    package: &'static Context,
    revision: u64,
    subscription: ReactionSubscription,
    server_handle: std::sync::OnceLock<u64>,
    pending: ArrayQueue<StatusChange>,
    checked: ArrayQueue<StatusChange>,
    failed: AtomicBool,
}

impl Source {
    fn current(&self) -> bool {
        !LOST.load(Acquire)
            && !self.failed.load(Acquire)
            && self.package.active.load(Acquire)
            && self.package.generation() == self.revision
    }

    fn check_actor(&self) -> Result<(), Error> {
        character(self.target, |_| Ok(()))?;
        let prior = self.server_handle.get().map(|&h| [h]);
        let [handle] = server_handles(self.target.world, [self.target.uuid], prior)?;
        if *self.server_handle.get_or_init(|| handle) != handle {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

pub(in crate::player) fn begin(owner: &str, target: Target) -> Result<ReactionSubscription, Error> {
    if target.world == 0 || target.instance == 0 || target.uuid == [0; 16] {
        return Err(Error::Invalid);
    }
    let package = caller(owner, target.world)?;
    character(target, |_| Ok(()))?;
    let generation = routing::status_change_generation().ok_or(Error::Unavailable)?;
    let session = reaction::session()?;
    let mut watch = WATCH.try_lock().map_err(|_| Error::Busy)?;
    if watch.is_some() {
        return Err(Error::Busy);
    }
    let mut slot = SOURCE.try_lock().map_err(|_| Error::Busy)?;
    let mut stream = Stream {
        last_id: SERIAL.load(Relaxed),
        ..Stream::default()
    };
    let id = stream.register(owner, target.world, session)?;
    SERIAL.store(id, Relaxed);
    let subscription = ReactionSubscription {
        world: target.world,
        session,
        id,
    };
    let source = Arc::new(Source {
        target,
        generation,
        package,
        revision: package.generation(),
        subscription,
        server_handle: std::sync::OnceLock::new(),
        pending: ArrayQueue::new(HISTORY),
        checked: ArrayQueue::new(HISTORY),
        failed: false.into(),
    });
    *slot = Some(source.clone());
    *watch = Some(Watch { source, stream });
    LOST.store(false, Release);
    drop(slot);
    ACTIVE.store(true, Release);
    DIRTY.store(true, Release);
    Ok(subscription)
}

fn with<T>(
    owner: &str,
    cursor: ReactionCursor,
    f: impl FnOnce(&mut Stream<StatusChange>) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut watch = WATCH.try_lock().map_err(|_| Error::Busy)?;
    let w = watch.as_mut().ok_or(Error::Stale)?;
    if !w.source.current() || w.source.subscription != cursor.subscription() {
        return Err(Error::Stale);
    }
    w.stream.reader_mut(owner, cursor)?;
    f(&mut w.stream)
}

pub(in crate::player) fn next(
    owner: &str,
    cursor: ReactionCursor,
) -> Result<Option<StatusChangeUpdate>, Error> {
    with(owner, cursor, |stream| read(stream, owner, cursor))
}

fn read(
    stream: &Stream<StatusChange>,
    owner: &str,
    cursor: ReactionCursor,
) -> Result<Option<StatusChangeUpdate>, Error> {
    match stream.read(owner, cursor.id, cursor.position)? {
        None => Ok(None),
        Some((position, Change::Changed(state))) => Ok(Some(StatusChangeUpdate {
            cursor: ReactionCursor { position, ..cursor },
            state,
        })),
        _ => Err(Error::Changed),
    }
}

pub(in crate::player) fn arm(
    owner: &str,
    cursor: ReactionCursor,
    signal: Signal,
) -> Result<bool, Error> {
    with(owner, cursor, |stream| stream.arm(owner, cursor, signal))
}

fn remove(watch: &mut Option<Watch>) {
    ACTIVE.store(false, Release);
    if let Some(w) = watch.take() {
        w.source.failed.store(true, Release);
    }
    if let Ok(mut slot) = SOURCE.try_lock() {
        *slot = None;
    }
}

pub(in crate::player) fn close(
    owner: &str,
    id: ReactionSubscription,
) -> Result<ReactionSubscription, Error> {
    let mut watch = WATCH.try_lock().map_err(|_| Error::Busy)?;
    let w = watch.as_mut().ok_or(Error::Stale)?;
    if id != w.source.subscription {
        return Err(Error::Stale);
    }
    w.stream.release(owner, id.id)?;
    remove(&mut watch);
    Ok(id)
}

pub(in crate::player) fn retire(world: u64) {
    if let Ok(mut watch) = WATCH.try_lock() {
        if watch
            .as_ref()
            .is_some_and(|w| w.source.target.world <= world)
        {
            remove(&mut watch);
        }
    } else {
        lost();
    }
}

pub(in crate::player::inapi) fn lost() {
    if ACTIVE.load(Acquire) {
        LOST.store(true, Release);
    }
}

fn source() -> Option<Arc<Source>> {
    match SOURCE.try_lock() {
        Ok(slot) => slot.clone().filter(|s| s.current()),
        Err(_) => {
            lost();
            None
        }
    }
}

pub(in crate::player::inapi) fn event(id: u32, args: usize, valid: impl FnOnce(u64) -> bool) {
    if !ACTIVE.load(Acquire) || !story::status_change::relevant(id) {
        return;
    }
    let Some(s) = source() else { return };
    if !valid(s.generation) {
        s.failed.store(true, Release);
        return;
    }
    match story::status_change::event(id, args, s.target.uuid) {
        Ok(None) => (),
        Ok(Some(row)) if s.pending.push(row).is_ok() => DIRTY.store(true, Release),
        _ => s.failed.store(true, Release),
    }
}

pub(in crate::player::inapi) fn needs_server() -> bool {
    ACTIVE.load(Acquire) && DIRTY.load(Acquire)
}

// Resolve the server instance on the first drain and retain it across batches.
pub(in crate::player::inapi) fn server(generation: u64, valid: impl FnOnce() -> bool) {
    if !DIRTY.swap(false, AcqRel) {
        return;
    }
    let Some(s) = source() else { return };
    if generation != s.generation || !valid() || s.check_actor().is_err() {
        s.failed.store(true, Release);
        return;
    }
    for _ in 0..HISTORY {
        let Some(row) = s.pending.pop() else { break };
        if s.checked.push(row).is_err() {
            s.failed.store(true, Release);
            break;
        }
    }
}

pub(in crate::player::inapi) fn refresh() {
    if !ACTIVE.load(Acquire) {
        return;
    }
    let Ok(mut watch) = WATCH.try_lock() else {
        return;
    };
    let Some(w) = watch.as_mut() else { return };
    if !w.source.current() {
        return remove(&mut watch);
    }
    for _ in 0..HISTORY {
        let Some(row) = w.source.checked.pop() else {
            break;
        };
        w.stream.push(Change::Changed(row));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::inapi::Query;
    use gatekit_sdk::{self as sdk, inapi::STATUS_CHANGE_UPDATE_SIZE};

    #[test]
    fn invalid_inputs_never_create_a_subscription() {
        let begin = Query::for_request(sdk::INAPI_STATUS_CHANGE_BEGIN, Target::SIZE).unwrap();
        assert_eq!(
            (begin.input, begin.output),
            (Target::SIZE, ReactionSubscription::SIZE + 1)
        );
        assert!((begin.invoke)("reader", &[0; 31]).is_none());
        assert_eq!(
            (begin.invoke)("reader", &[0; 32]).unwrap()[0],
            Error::Invalid as u8
        );
        let next = Query::for_request(sdk::INAPI_STATUS_CHANGE_NEXT, ReactionCursor::SIZE).unwrap();
        assert_eq!(next.output, STATUS_CHANGE_UPDATE_SIZE);
        let close = Query::for_request(
            sdk::INAPI_STATUS_CHANGE_UNSUBSCRIBE,
            ReactionSubscription::SIZE,
        )
        .unwrap();
        assert_eq!(close.output, ReactionSubscription::SIZE + 1);
    }

    #[test]
    fn no_snapshot_coalescing_or_synthetic_removal_on_overflow() {
        let mut stream = Stream::default();
        let start = ReactionCursor {
            world: 1,
            session: 2,
            id: stream.register("reader", 1, 2).unwrap(),
            position: 0,
        };
        assert_eq!(read(&stream, "reader", start), Ok(None));
        let mut row = StatusChange {
            applied: 1,
            definition: [0; 128],
            cause: [3; 16],
            action_id: -1,
        };
        row.definition[0] = b'X';
        for _ in 0..HISTORY {
            stream.push(Change::Changed(row));
        }
        let first = read(&stream, "reader", start).unwrap().unwrap();
        assert_eq!(first.state, row);
        assert_eq!(first.cursor.position, 1);
        stream.push(Change::Changed(row));
        assert_eq!(read(&stream, "reader", start), Err(Error::Changed));
        assert_eq!(read(&stream, "other", first.cursor), Err(Error::Stale));
        assert_eq!(
            read(&stream, "reader", first.cursor)
                .unwrap()
                .unwrap()
                .cursor
                .position,
            2
        );
        stream.retire(1);
        assert_eq!(read(&stream, "reader", first.cursor), Err(Error::Stale));
    }
}
