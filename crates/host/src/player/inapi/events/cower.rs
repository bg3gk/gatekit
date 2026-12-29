//! Single-reader lease for one NPC. A Story notification invalidates the
//! previous sample. Only the Story owner reads the replacement.
use super::*;
use crate::player::{
    Context, LIVE,
    inapi::{character, reaction, routing, server_handles, story},
};
use gatekit_sdk::inapi::{CowerCommand, CowerState, CowerUpdate, Target};
use std::sync::{Mutex, OnceLock, atomic::Ordering::*};

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
// Only the SDL owner touches the journal. The Story owner takes one
// immutable job and returns a result without holding the reader lock.
static JOB: OnceLock<crossbeam_queue::ArrayQueue<Job>> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LOST: AtomicBool = AtomicBool::new(false);
static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
mod tests;

struct Watch {
    target: Target,
    source: u64,
    package: Box<str>,
    generation: u64,
    handle: Option<u64>,
    running: Option<Arc<Exchange>>,
    subscription: ReactionSubscription,
    stream: Stream<CowerState>,
    state: Option<CowerState>,
    pending: Option<CowerCommand>,
    last: u64,
    suppressed: bool,
    closing: bool,
}

impl Watch {
    fn check(&self, id: ReactionSubscription) -> Result<(), Error> {
        if self.subscription != id || self.closing {
            return Err(Error::Stale);
        }
        Ok(())
    }
    fn queue(&mut self, owner: &str, command: CowerCommand) -> Result<CowerCommand, Error> {
        if !command.valid() {
            return Err(Error::Invalid);
        }
        self.check(command.cursor.subscription())?;
        self.stream.reader_mut(owner, command.cursor)?;
        if self.pending.is_some() || self.running.is_some() {
            return Err(Error::Busy);
        }
        let state = self.state.ok_or(Error::Unavailable)?;
        if command.cursor.position != self.stream.position || command.request <= self.last {
            return Err(Error::Stale);
        }
        match command.operation {
            0 => {}
            1 if !self.suppressed
                && state.no_cower == 0
                && state.cowering == 1
                && state.status == 1 => {}
            2 if self.suppressed && state.no_cower == 1 => {}
            _ => return Err(Error::Changed),
        }
        self.last = command.request;
        self.pending = Some(command);
        Ok(command)
    }
    fn publish(&mut self, result: Result<CowerState, Error>, request: u64) {
        match result {
            Ok(mut state) => {
                if request != 0 || self.state != Some(state) {
                    self.state = Some(state);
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
    fn next(&self, owner: &str, cursor: ReactionCursor) -> Result<Option<CowerUpdate>, Error> {
        self.check(cursor.subscription())?;
        if cursor.position
            < self
                .stream
                .position
                .saturating_sub(self.stream.history.len() as u64)
        {
            return Err(Error::Changed);
        }
        match self.stream.read(owner, cursor.id, cursor.position)? {
            None => Ok(None),
            Some((position, Change::Changed(state))) => Ok(Some(CowerUpdate {
                cursor: ReactionCursor { position, ..cursor },
                state,
            })),
            Some((_, Change::Gap(Err(e)))) => Err(e),
            _ => Err(Error::Changed),
        }
    }
}

pub(in crate::player) fn begin(owner: &str, target: Target) -> Result<ReactionSubscription, Error> {
    let package = caller(owner, target.world)?;
    character(target, |_| Ok(()))?;
    let source = routing::cower_generation().ok_or(Error::Unavailable)?;
    let session = reaction::session()?;
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    if slot.is_some() {
        return Err(Error::Busy);
    }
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
        target,
        source,
        package: owner.into(),
        generation: package.generation(),
        handle: None,
        running: None,
        subscription,
        stream,
        state: None,
        pending: None,
        last: 0,
        suppressed: false,
        closing: false,
    });
    LOST.store(false, Release);
    ACTIVE.store(true, Release);
    DIRTY.store(true, Release);
    Ok(subscription)
}

fn with<T>(f: impl FnOnce(&mut Watch) -> Result<T, Error>) -> Result<T, Error> {
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    f(slot.as_mut().ok_or(Error::Stale)?)
}

pub(in crate::player) fn command(
    owner: &str,
    command: CowerCommand,
) -> Result<CowerCommand, Error> {
    with(|watch| {
        if caller(owner, command.cursor.world)?.generation() != watch.generation {
            return Err(Error::Stale);
        }
        character(watch.target, |_| Ok(()))?;
        let accepted = watch.queue(owner, command)?;
        DIRTY.store(true, Release);
        Ok(accepted)
    })
}
pub(in crate::player) fn next(
    owner: &str,
    cursor: ReactionCursor,
) -> Result<Option<CowerUpdate>, Error> {
    with(|watch| watch.next(owner, cursor))
}
pub(in crate::player) fn arm(
    owner: &str,
    cursor: ReactionCursor,
    signal: Signal,
) -> Result<bool, Error> {
    with(|watch| {
        watch.check(cursor.subscription())?;
        watch.stream.arm(owner, cursor, signal)
    })
}
pub(in crate::player) fn close(
    owner: &str,
    id: ReactionSubscription,
) -> Result<ReactionSubscription, Error> {
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    let watch = slot.as_mut().ok_or(Error::Stale)?;
    watch.check(id)?;
    watch.stream.release(owner, id.id)?;
    watch.pending = None;
    if let Some(job) = &watch.running {
        job.cancelled.store(true, Release)
    }
    if watch.suppressed || watch.running.is_some() {
        watch.closing = true;
        DIRTY.store(true, Release);
    } else {
        ACTIVE.store(false, Release);
        *slot = None;
    }
    Ok(id)
}

pub(in crate::player) fn retire(world: u64) {
    if let Ok(mut slot) = WATCH.try_lock() {
        if slot.as_ref().is_some_and(|w| w.target.world <= world) {
            remove(&mut slot);
        }
    } else {
        lost()
    }
}
pub(in crate::player) fn lost() {
    if ACTIVE.load(Acquire) {
        LOST.store(true, Release);
        DIRTY.store(true, Release);
    }
}
pub(in crate::player) fn needs_server() -> bool {
    JOB.get().is_some_and(|q| !q.is_empty())
}
pub(in crate::player) fn event(id: u32, args: usize) {
    if ACTIVE.load(Acquire) && story::cower::relevant(id, args) {
        DIRTY.store(true, Release)
    }
}

#[derive(Clone, Copy)]
struct Completion {
    result: Result<(u64, CowerState), Error>,
    operation: u32,
    request: u64,
}

impl Watch {
    // The owner may have cancelled while DIV was running. Keep the
    // obligation to release a confirmed override, never replay a command.
    fn finish(&mut self, done: Completion) -> bool {
        self.running = None;
        if let Ok((handle, state)) = done.result {
            self.handle = Some(handle);
            if done.operation == 1 {
                self.suppressed = true;
            }
            if state.no_cower == 0 {
                self.suppressed = false;
            }
        }
        if self.closing {
            return !self.suppressed || done.operation == 2;
        }
        self.publish(done.result.map(|(_, state)| state), done.request);
        false
    }
}

fn remove(slot: &mut Option<Watch>) {
    ACTIVE.store(false, Release);
    if let Some(job) = slot.as_ref().and_then(|w| w.running.as_ref()) {
        job.cancelled.store(true, Release)
    }
    if let Some(q) = JOB.get() {
        q.pop();
    }
    *slot = None;
}

#[derive(Default)]
struct Exchange {
    cancelled: AtomicBool,
    result: OnceLock<Completion>,
}

struct Job {
    target: Target,
    prior: Option<u64>,
    source: u64,
    package: &'static Context,
    revision: u64,
    closing: bool,
    operation: u32,
    request: u64,
    change: Option<(bool, CowerState)>,
    exchange: Arc<Exchange>,
}

// SDL publication runs outside native callbacks. A wake can no longer
// race a Story producer taking the journal for a subsequent notification.
pub(in crate::player::inapi) fn refresh() {
    if !ACTIVE.load(Acquire) || (!DIRTY.load(Acquire) && !READY.load(Acquire)) {
        return;
    }
    let Ok(mut slot) = WATCH.try_lock() else {
        return;
    };
    let Some(w) = slot.as_mut() else { return };
    if LOST.load(Acquire) {
        return remove(&mut slot);
    }
    if READY.swap(false, AcqRel)
        && let Some(done) = w.running.as_ref().and_then(|x| x.result.get()).copied()
        && w.finish(done)
    {
        return remove(&mut slot);
    }
    if w.running.is_some() || !DIRTY.swap(false, AcqRel) {
        return;
    }
    let Some(package) = LIVE.get().and_then(|s| {
        s.extension_endpoints()
            .iter()
            .copied()
            .find(|p| p.id == *w.package)
    }) else {
        return remove(&mut slot);
    };
    if !package.active.load(Acquire) || package.generation() != w.generation {
        if !w.suppressed {
            return remove(&mut slot);
        }
        w.closing = true;
    }
    let pending = w.pending.take();
    let operation = if w.closing {
        2
    } else {
        pending.map_or(0, |c| c.operation)
    };
    let change = match operation {
        1 | 2 => w.state.map(|s| (operation == 1, s)),
        _ => None,
    };
    let exchange = Arc::new(Exchange::default());
    let job = Job {
        target: w.target,
        prior: w.handle,
        source: w.source,
        package,
        revision: w.generation,
        closing: w.closing,
        operation,
        request: pending.map_or(0, |c| c.request),
        change,
        exchange: exchange.clone(),
    };
    if JOB
        .get_or_init(|| crossbeam_queue::ArrayQueue::new(1))
        .push(job)
        .is_ok()
    {
        w.running = Some(exchange);
    } else {
        w.pending = pending;
        DIRTY.store(true, Release);
    }
}

pub(in crate::player::inapi) fn server(
    session: &story::image::Session,
    generation: u64,
    scope: Option<story::Scope>,
    valid: impl Fn() -> bool,
) {
    let Some(Job {
        target,
        prior,
        source,
        package,
        revision,
        closing,
        operation,
        request,
        change,
        exchange,
    }) = JOB.get().and_then(|q| q.pop())
    else {
        return;
    };
    let current = || package.active.load(Acquire) && package.generation() == revision;
    let check = || !LOST.load(Acquire) && valid() && (closing || current());
    let result = (|| {
        let scope = scope
            .filter(|_| source == generation && check() && !exchange.cancelled.load(Acquire))
            .ok_or(Error::Stale)?;
        character(target, |_| Ok(()))?;
        let [handle] = server_handles(target.world, [target.uuid], prior.map(|h| [h]))?;
        if !check() {
            return Err(Error::Stale);
        }
        let state = story::cower::run(session, scope, target, change, &exchange.cancelled, check)?;
        if !check() {
            return Err(if change.is_some() {
                Error::OutcomeUnknown
            } else {
                Error::Stale
            });
        }
        Ok((handle, state))
    })();
    let done = Completion {
        result,
        operation,
        request,
    };
    let _ = exchange.result.set(done);
    READY.store(true, Release);
}
