//! The Story owner only invalidates the selected object flag or executes
//! one admitted job. SDL publishes completed reads to the native journal.
use super::*;
use crate::player::inapi::{character, reaction, routing, server_handles, story};
use gatekit_sdk::inapi::{StoryFlag, StoryFlagCommand, StoryFlagState, StoryFlagUpdate};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU64, Ordering::*},
};

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
static SERIAL: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LOST: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
// Separate from WATCH so a notification inside DIV cannot contend with
// the journal. Only registration and removal change this filter.
static FILTER: Mutex<Option<StoryFlag>> = Mutex::new(None);
static JOB: OnceLock<crossbeam_queue::ArrayQueue<Job>> = OnceLock::new();

struct Watch {
    key: StoryFlag,
    source: u64,
    package: &'static Context,
    revision: u64,
    subscription: ReactionSubscription,
    stream: Stream<StoryFlagState>,
    handle: Option<u64>,
    last: u64,
    pending: Option<StoryFlagCommand>,
    running: Option<Arc<Exchange>>,
}
type Sample = Result<(u64, StoryFlagState), Error>;
#[derive(Default)]
struct Exchange {
    cancelled: AtomicBool,
    result: OnceLock<(u64, Sample)>,
}
struct Job {
    key: StoryFlag,
    source: u64,
    package: &'static Context,
    revision: u64,
    prior: Option<u64>,
    command: Option<StoryFlagCommand>,
    exchange: Arc<Exchange>,
}

impl Watch {
    fn current(&self) -> bool {
        self.package.active.load(Acquire)
            && self.package.generation() == self.revision
            && !LOST.load(Acquire)
    }

    fn publish(&mut self, request: u64, result: Sample) {
        match result {
            Ok((handle, mut state)) => {
                self.handle = Some(handle);
                if request != 0 || self.stream.state != Ok(Some(state)) {
                    self.stream.state = Ok(Some(state));
                    state.request = request;
                    self.stream.push(Change::Changed(state));
                }
            }
            Err(e) => {
                self.stream.state = Err(e);
                self.stream.push(Change::Gap(Err(e)));
            }
        }
    }
}

fn admit(command: StoryFlagCommand, position: u64, last: u64, set: u32) -> Result<(), Error> {
    if !command.valid() {
        return Err(Error::Invalid);
    }
    if command.cursor.position != position || command.request <= last {
        return Err(Error::Stale);
    }
    match (command.operation, set) {
        (0, _) | (1, 0) | (2, 1) => Ok(()),
        _ => Err(Error::Changed),
    }
}

pub(in crate::player) fn begin(owner: &str, key: StoryFlag) -> Result<ReactionSubscription, Error> {
    if !key.valid() {
        return Err(Error::Invalid);
    }
    let target = key.target;
    let package = caller(owner, target.world)?;
    character(target, |_| Ok(()))?;
    let source = routing::flag_generation().ok_or(Error::Unavailable)?;
    let session = reaction::session()?;
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    if slot.is_some() {
        return Err(Error::Busy);
    }
    let mut filter = FILTER.try_lock().map_err(|_| Error::Busy)?;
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
    *slot = Some(Watch {
        key,
        source,
        package,
        revision: package.generation(),
        subscription,
        stream,
        handle: None,
        last: 0,
        pending: None,
        running: None,
    });
    *filter = Some(key);
    LOST.store(false, Release);
    drop(filter);
    ACTIVE.store(true, Release);
    DIRTY.store(true, Release);
    Ok(subscription)
}

fn with<T>(
    owner: &str,
    cursor: ReactionCursor,
    f: impl FnOnce(&mut Watch) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    let w = slot.as_mut().ok_or(Error::Stale)?;
    if !w.current() || w.subscription != cursor.subscription() {
        return Err(Error::Stale);
    }
    w.stream.reader_mut(owner, cursor)?;
    f(w)
}

pub(in crate::player) fn command(
    owner: &str,
    c: StoryFlagCommand,
) -> Result<StoryFlagCommand, Error> {
    with(owner, c.cursor, |w| {
        if !std::ptr::eq(caller(owner, c.cursor.world)?, w.package) {
            return Err(Error::Stale);
        }
        if w.pending.is_some() || w.running.is_some() {
            return Err(Error::Busy);
        }
        let state = w.stream.state?.ok_or(Error::Unavailable)?;
        admit(c, w.stream.position, w.last, state.set)?;
        character(w.key.target, |_| Ok(()))?;
        w.last = c.request;
        w.pending = Some(c);
        DIRTY.store(true, Release);
        Ok(c)
    })
}

pub(in crate::player) fn next(
    owner: &str,
    cursor: ReactionCursor,
) -> Result<Option<StoryFlagUpdate>, Error> {
    with(owner, cursor, |w| {
        if cursor.position
            < w.stream
                .position
                .saturating_sub(w.stream.history.len() as u64)
        {
            return Err(Error::Changed);
        }
        match w.stream.read(owner, cursor.id, cursor.position)? {
            None => Ok(None),
            Some((position, Change::Changed(state))) => Ok(Some(StoryFlagUpdate {
                cursor: ReactionCursor { position, ..cursor },
                state,
            })),
            Some((_, Change::Gap(Err(e)))) => Err(e),
            _ => Err(Error::Changed),
        }
    })
}

pub(in crate::player) fn arm(
    owner: &str,
    cursor: ReactionCursor,
    signal: Signal,
) -> Result<bool, Error> {
    with(owner, cursor, |w| w.stream.arm(owner, cursor, signal))
}

fn remove(slot: &mut Option<Watch>) {
    ACTIVE.store(false, Release);
    if let Some(w) = slot.take()
        && let Some(exchange) = w.running
    {
        exchange.cancelled.store(true, Release);
    }
    if let Some(q) = JOB.get() {
        q.pop();
    }
}

pub(in crate::player) fn close(
    owner: &str,
    id: ReactionSubscription,
) -> Result<ReactionSubscription, Error> {
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    let w = slot.as_mut().ok_or(Error::Stale)?;
    if id != w.subscription {
        return Err(Error::Stale);
    }
    w.stream.release(owner, id.id)?;
    remove(&mut slot);
    Ok(id)
}
pub(in crate::player) fn retire(world: u64) {
    if let Ok(mut slot) = WATCH.try_lock() {
        if slot.as_ref().is_some_and(|w| w.key.target.world <= world) {
            remove(&mut slot)
        }
    } else {
        lost()
    }
}
pub(in crate::player) fn lost() {
    if ACTIVE.load(Acquire) {
        LOST.store(true, Release)
    }
}
pub(in crate::player) fn event(id: u32, args: usize, valid: impl FnOnce() -> bool) {
    if !ACTIVE.load(Acquire) {
        return;
    }
    let pair = match story::flag::event(id, args) {
        Ok(None) => return,
        Err(()) => return lost(),
        Ok(Some(pair)) => pair,
    };
    let Ok(filter) = FILTER.try_lock() else {
        return lost();
    };
    if filter.is_some_and(|key| (key.uuid, key.target.uuid) == pair) {
        if valid() {
            DIRTY.store(true, Release)
        } else {
            lost()
        }
    }
}
pub(in crate::player) fn needs_server() -> bool {
    JOB.get().is_some_and(|q| !q.is_empty())
}

pub(in crate::player::inapi) fn refresh() {
    if !ACTIVE.load(Acquire) {
        return;
    }
    let Ok(mut slot) = WATCH.try_lock() else {
        return;
    };
    let Some(w) = slot.as_mut() else { return };
    if !w.current() {
        return remove(&mut slot);
    }
    if READY.swap(false, AcqRel)
        && let Some(&(request, result)) = w.running.as_ref().and_then(|x| x.result.get())
    {
        w.running = None;
        w.publish(request, result);
    }
    if w.running.is_some() || !DIRTY.swap(false, AcqRel) {
        return;
    }
    let exchange = Arc::new(Exchange::default());
    let job = Job {
        key: w.key,
        source: w.source,
        package: w.package,
        revision: w.revision,
        prior: w.handle,
        command: w.pending.take(),
        exchange: exchange.clone(),
    };
    match JOB
        .get_or_init(|| crossbeam_queue::ArrayQueue::new(1))
        .push(job)
    {
        Ok(()) => w.running = Some(exchange),
        Err(job) => {
            w.pending = job.command;
            DIRTY.store(true, Release);
        }
    }
}
pub(in crate::player::inapi) fn server(
    session: &story::image::Session,
    generation: u64,
    scope: Option<story::Scope>,
    valid: impl Fn() -> bool,
) {
    let Some(job) = JOB.get().and_then(|q| q.pop()) else {
        return;
    };
    let target = job.key.target;
    let check = || {
        job.source == generation
            && !LOST.load(Acquire)
            && !job.exchange.cancelled.load(Acquire)
            && job.package.active.load(Acquire)
            && job.package.generation() == job.revision
            && valid()
    };
    let result = (|| {
        let scope = scope.filter(|_| check()).ok_or(Error::Stale)?;
        character(target, |_| Ok(()))?;
        let [handle] = server_handles(target.world, [target.uuid], job.prior.map(|h| [h]))?;
        let change = job.command.and_then(|c| match c.operation {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        });
        if !check() {
            return Err(Error::Stale);
        }
        let state = story::flag::run(
            session,
            scope,
            target,
            job.key.uuid,
            change,
            &job.exchange.cancelled,
            check,
        )?;
        if !check() {
            return Err(if change.is_some() {
                Error::OutcomeUnknown
            } else {
                Error::Stale
            });
        }
        Ok((handle, state))
    })();
    let _ = job
        .exchange
        .result
        .set((job.command.map_or(0, |c| c.request), result));
    READY.store(true, Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_replay_or_unconditional_write() {
        let cursor = ReactionCursor {
            world: 1,
            session: 2,
            id: 3,
            position: 4,
        };
        let set = StoryFlagCommand {
            cursor,
            operation: 1,
            request: 8,
        };
        let clear = StoryFlagCommand {
            operation: 2,
            ..set
        };
        assert_eq!(admit(set, 4, 7, 0), Ok(()));
        assert_eq!(admit(set, 4, 8, 0), Err(Error::Stale));
        assert_eq!(admit(clear, 5, 7, 1), Err(Error::Stale));
        assert_eq!(admit(set, 4, 7, 1), Err(Error::Changed));
        assert_eq!(admit(clear, 4, 7, 0), Err(Error::Changed));
        assert_eq!(admit(clear, 4, 7, 1), Ok(()));
    }
}
