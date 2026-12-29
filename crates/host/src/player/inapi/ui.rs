//! One pending observation per request. Only the locked predicate callback
//! touches Noesis. A parked task owns a receiver, never a visual.
use super::{Error, LIVE, container_ui::Ui, notice, routing, story::image};
use gatekit_sdk::inapi::{UiBatch, UiQuery, encode_ui};
use gatekit_session::inspector::Wake;
use std::{
    collections::VecDeque,
    sync::{
        Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
    },
    time::{Duration, Instant},
};
pub(in crate::player) mod focus;
pub(super) mod identity;
pub(in crate::player) mod keyboard;
pub(in crate::player) mod mouse;
pub(in crate::player) mod pad;
pub(super) mod property;
#[cfg(test)]
mod tests;
pub(super) mod tree;
mod visibility;

const LIMIT: usize = 32;
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    world: u64,
    binding: u64,
}

fn scope() -> Result<Scope> {
    if crate::player::CLOSED.load(Acquire) || !routing::available() {
        return Err(Error::Unavailable);
    }
    Ok(Scope {
        world: LIVE.get().ok_or(Error::Unavailable)?.extension_world(),
        binding: BINDING.load(Acquire),
    })
}

struct Request {
    queued: Instant,
    query: UiQuery,
    scope: Scope,
    signal: Weak<notice::Signal<UiBatch>>,
}
struct Slot {
    owner: String,
    generation: u64,
    scope: Scope,
    changes: u64,
    query: UiQuery,
    watch: notice::Watch<UiBatch>,
}
static NATIVE: Mutex<Vec<Slot>> = Mutex::new(Vec::new());
static QUEUE: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());
static PENDING: AtomicBool = AtomicBool::new(false);
static BINDING: AtomicU64 = AtomicU64::new(1);
static TREE: Mutex<tree::Tree> = Mutex::new(tree::Tree::new());

pub(super) fn requested() -> bool {
    PENDING.load(Acquire)
}

pub(super) fn prepare() -> bool {
    identity::prepare()
}

pub(super) fn lost() {
    BINDING.fetch_add(1, AcqRel);
    let Ok(mut queue) = QUEUE.try_lock() else {
        return;
    };
    let pending = std::mem::take(&mut *queue);
    PENDING.store(false, Release);
    drop(queue);
    for request in pending {
        if let Some(tx) = request.signal.upgrade() {
            tx.send(Err(Error::Unavailable));
        }
    }
}

fn validate(query: &UiQuery) -> Result<()> {
    if !query.valid() {
        return Err(Error::Invalid);
    }
    if let UiQuery::Read { key }
    | UiQuery::Children { key, .. }
    | UiQuery::Tabs { panel: key }
    | UiQuery::Items { owner: key, .. }
    | UiQuery::Slot { owner: key, .. }
    | UiQuery::Item {
        key: gatekit_sdk::inapi::UiItemKey { owner: key, .. },
    } = query
        && key.player != 0
    {
        return Err(Error::Unavailable);
    }
    Ok(())
}

pub(in crate::player) fn submit(
    query: UiQuery,
    wake: Option<Wake>,
) -> Result<notice::Watch<UiBatch>> {
    validate(&query)?;
    let scope = scope()?;
    let (signal, watch) = notice::channel(wake);
    let mut queue = QUEUE.try_lock().map_err(|_| Error::Busy)?;
    enqueue(
        &mut queue,
        Request {
            queued: Instant::now(),
            query,
            scope,
            signal,
        },
    )?;
    PENDING.store(true, Release);
    Ok(watch)
}

fn enqueue(queue: &mut VecDeque<Request>, request: Request) -> Result<()> {
    queue.retain(|r| r.signal.strong_count() != 0);
    if queue.len() >= LIMIT {
        return Err(Error::Busy);
    }
    queue.push_back(request);
    Ok(())
}

/// The synchronous inspector runs on a dedicated worker.
pub(crate) fn ui_query(query: UiQuery) -> Result<UiBatch> {
    submit(query, None)?.receive(Duration::from_secs(2))
}

// Native reads report Busy on normal submission and while awaiting the
// callback. Keep those distinct from actual contention or a busy UI.
static SUBMITTED: AtomicU64 = AtomicU64::new(0);
static WAITING: AtomicU64 = AtomicU64::new(0);
static CONTENDED: AtomicU64 = AtomicU64::new(0);
static CALLBACK_BUSY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn tab_page_busy() -> [u64; 4] {
    action::tabs::busy_counts()
}

pub(crate) fn native_ui_busy() -> [u64; 4] {
    [&SUBMITTED, &WAITING, &CONTENDED, &CALLBACK_BUSY].map(|n| n.load(Relaxed))
}

fn collect(owner: &str, generation: u64, query: &UiQuery) -> Result<UiBatch> {
    validate(query)?;
    let current = scope()?;
    let mut slots = NATIVE.try_lock().map_err(|_| {
        CONTENDED.fetch_add(1, Relaxed);
        Error::Busy
    })?;
    if let Some(i) = slots.iter().position(|s| s.owner == owner) {
        let slot = &mut slots[i];
        if slot.generation == generation && &slot.query == query {
            if slot.scope != current || slot.changes != identity::changes() {
                slots.swap_remove(i);
                return Err(Error::Stale);
            }
            let result = slot.watch.take().ok_or_else(|| {
                WAITING.fetch_add(1, Relaxed);
                Error::Busy
            })?;
            if matches!(result, Err(Error::Busy)) {
                CALLBACK_BUSY.fetch_add(1, Relaxed);
            }
            slots.swap_remove(i);
            return result;
        }
        // A different request supersedes this package's pending read.
        slots.swap_remove(i);
    }
    let changes = identity::changes();
    slots.retain(|s| s.scope == current && s.changes == changes);
    if slots.len() >= LIMIT {
        return Err(Error::Capacity);
    }
    let watch = submit(query.clone(), None).inspect_err(|e| {
        if *e == Error::Busy {
            CONTENDED.fetch_add(1, Relaxed);
        }
    })?;
    slots.push(Slot {
        owner: owner.to_owned(),
        generation,
        scope: current,
        changes,
        query: query.clone(),
        watch,
    });
    SUBMITTED.fetch_add(1, Relaxed);
    Err(Error::Busy)
}

pub(in crate::player) fn native(owner: &str, generation: u64, input: &[u8]) -> Option<Vec<u8>> {
    let query = UiQuery::decode(input)?;
    Some(encode_ui(&query, collect(owner, generation, &query)))
}

pub(super) fn serve(pred: usize, session: &image::Session) {
    if !identity::ready() {
        return;
    }
    let start = Instant::now();
    let Ok(mut queue) = QUEUE.try_lock() else {
        return;
    };
    let request = queue.pop_front();
    PENDING.store(!queue.is_empty(), Release);
    drop(queue);
    let Some(request) = request else { return };
    let Some(tx) = request.signal.upgrade() else {
        return;
    };
    let result = std::panic::catch_unwind(|| {
        if request.scope != scope()? {
            return Err(Error::Stale);
        }
        // SAFETY: routing invokes us after the original call and before the
        // verified critical section is released, on the authenticated image.
        let ui = unsafe {
            Ui::locked(
                pred,
                session.base,
                session.image.name == "bg3.exe",
                request.scope.world,
            )?
        };
        let mut tree = TREE.try_lock().map_err(|_| Error::Busy)?;
        let mut batch = tree.sample(&ui, request.scope, request.query)?;
        if request.scope != scope()? {
            return Err(Error::Stale);
        }
        batch.ui_micros = start.elapsed().as_micros() as u64;
        batch.queue_micros = start.duration_since(request.queued).as_micros() as u64;
        Ok(batch)
    })
    .unwrap_or(Err(Error::Internal));
    tx.send(result);
}

pub(super) mod action;
pub(super) mod check;
pub(super) use action::inventory;
pub(super) use action::tabs::hud;
pub(super) use action::{activate, confirmed};
