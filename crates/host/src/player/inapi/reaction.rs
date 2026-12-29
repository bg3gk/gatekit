//! Retail single-player Opportunity Attack. Story wakes the server sampler.
//! A command is eligible only after a fresh server check and a client join
//! on the action UUID, participants, option and player in the UI callback.
use super::*;
use gatekit_session::inspector::Wake;
use inapi::*;
use std::sync::{
    LazyLock, Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering::*},
};

mod book;
mod data;
mod popup;
mod stock;
mod view;
use super::story::Event;
pub(super) use view::presented;
pub(crate) use view::view;
#[cfg(test)]
pub(in crate::player) mod fixture;
#[cfg(test)]
mod tests;
use book::Book;

type Id = [u8; 16];

#[derive(Clone, Copy, Debug, PartialEq)]
struct Question {
    offer: ReactionOffer,
    binding: Option<super::stats::Binding>,
    generation: u64,
    actors: [u64; 2],
    member: u64,
    interrupt: u32,
    shared: u64,
    choice: u64,
    controlled: u64,
}

static BOOK: LazyLock<Mutex<Book>> = LazyLock::new(Default::default);
static REQUESTED: AtomicBool = AtomicBool::new(false);
static SERVER: AtomicBool = AtomicBool::new(false);
static LISTEN: AtomicBool = AtomicBool::new(false);
static CANCEL: LazyLock<crossbeam_queue::ArrayQueue<(Box<str>, ReactionSubscription)>> =
    LazyLock::new(|| crossbeam_queue::ArrayQueue::new(128));
static UI: AtomicBool = AtomicBool::new(false);
static LOSS: AtomicBool = AtomicBool::new(false);
static RETIRED: AtomicU64 = AtomicU64::new(0);

pub(super) fn requested() -> bool {
    // A failed attachment may have no subsequent Story callback.
    if (LOSS.load(Acquire)
        || RETIRED.load(Acquire) != 0
        || LazyLock::get(&CANCEL).is_some_and(|q| !q.is_empty()))
        && let Ok(mut b) = book()
    {
        update(&mut b);
    }
    REQUESTED.swap(false, AcqRel)
}
pub(super) fn needs_server() -> bool {
    SERVER.load(Acquire) || LOSS.load(Acquire) || RETIRED.load(Acquire) != 0
}
pub(super) fn needs_ui() -> bool {
    UI.load(Acquire)
}
// Detachment can remove the only callback that would notice a lost source.
// The SDL owner drains the flag even if no more Story callbacks arrive.
pub(super) fn lost() {
    // The first reader may already hold BOOK and have checked the source
    // without publishing LISTEN yet. Drain under that same lock even then.
    LOSS.store(true, Release);
}
pub(super) fn session() -> Result<u64, Error> {
    gatekit_session::creation_time(unsafe {
        windows_sys::Win32::System::Threading::GetCurrentProcess()
    })
    .map_err(|_| Error::Unavailable)
}
fn world_id() -> Result<u64, Error> {
    Ok(LIVE.get().ok_or(Error::Unavailable)?.client_view()?.0)
}
fn book() -> Result<MutexGuard<'static, Book>, Error> {
    lock(false)
}

// Only the developer worker can queue behind another reader. Engine
// callbacks, including calls through a native package, never wait.
fn lock(worker: bool) -> Result<MutexGuard<'static, Book>, Error> {
    let mut b = if worker {
        BOOK.lock().map_err(|_| Error::Unavailable)?
    } else {
        BOOK.try_lock().map_err(|_| Error::Busy)?
    };
    let retired = RETIRED.swap(0, AcqRel);
    if retired != 0 {
        b.retire(retired);
        update(&mut b);
    }
    if let Some(queue) = LazyLock::get(&CANCEL) {
        for _ in 0..queue.capacity() {
            let Some((owner, id)) = queue.pop() else {
                break;
            };
            if b.events.cancel(&owner, id).is_ok() {
                update(&mut b);
            }
        }
    }
    if LOSS.swap(false, AcqRel) {
        fail_source(&mut b, Error::Unavailable);
    }
    Ok(b)
}

fn fail_source(b: &mut Book, error: Error) {
    if let Some(e) = b.entries.last_mut() {
        e.fail(error)
    }
    b.replace(None);
    b.ask = None;
    b.scan = None;
    b.error = Some(error);
    update(b);
}
fn update(b: &mut Book) {
    // A ticket can outlive its last reader. Stop observing at the first
    // boundary where neither needs the source, including ticket completion.
    if !b.probe && !b.events.active() && !b.entries.last().is_some_and(|e| e.active()) {
        b.view_pending = false;
        b.view_only = false;
        b.scan = None;
        b.empty = None;
        b.ask = None;
        b.replace(None);
        b.error = None;
        REQUESTED.store(false, Release);
    }
    // An ActionNeeded or an unfinished client join is not an empty list.
    // Only server removal ends an offer. A failed read breaks continuity.
    if b.ask.is_some() || b.error.is_some() {
        b.empty = None;
    }
    if let Some(err) = b.error {
        // Before the first successful join a popup can still be under
        // construction. A partial offer is never a published source state.
        // Server failures and loss of a joined offer both clear current.
        if b.current.is_none_or(|q| q.shared != 0) {
            b.events.observe(Err(err), same_question);
        }
    } else if let Some(q) = b.current.filter(|q| q.shared != 0) {
        b.events.observe(Ok(Some(q.offer)), same_question);
    } else if b.empty.is_some() {
        b.events.observe(Ok(None), same_question);
    }
    if b.empty.is_none() {
        b.absent = None;
    }
    b.publish();
    let active = b.entries.last().filter(|e| e.active());
    let sample = b.ask.is_some() || active.is_some() || b.scan.is_some();
    SERVER.store(sample, Release);
    LISTEN.store(sample || b.events.active() || b.empty.is_some(), Release);
    UI.store(view::needs_ui(b), Release);
}

pub(in crate::player) fn retire(world: u64) {
    RETIRED.fetch_max(world, Release);
    if let Ok(mut b) = book() {
        update(&mut b)
    }
}

fn same_question(a: ReactionOffer, b: ReactionOffer) -> bool {
    (a.world, a.session, a.question) == (b.world, b.session, b.question)
}

fn prepare(b: &mut Book, world: u64, generation: u64, bound: bool) {
    if !bound {
        REQUESTED.store(true, Release);
    }
    if b.ask.is_none() && b.current.is_none() && !b.entries.last().is_some_and(|e| e.active()) {
        b.empty = None;
        b.error = None;
        b.scan = Some((world, generation));
    }
    update(b);
}

pub(in crate::player) fn begin(owner: &str, worker: bool) -> Result<ReactionSubscription, Error> {
    let mut b = lock(worker)?;
    let world = world_id()?;
    let (generation, bound) = routing::combat_source()?;
    if b.current
        .is_some_and(|q| (q.offer.world, q.generation) != (world, generation))
        || b.scan.is_some_and(|key| key != (world, generation))
    {
        return Err(Error::Stale);
    }
    let id = b.events.begin(owner, world, session()?)?;
    b.probe = false;
    view::full(&mut b);
    if bound && let Ok(value) = snapshot(&b, world, generation) {
        b.events.observe(Ok(value), same_question);
    } else {
        prepare(&mut b, world, generation, bound);
    }
    Ok(id)
}

pub(in crate::player) fn initial(
    owner: &str,
    id: ReactionSubscription,
    worker: bool,
) -> Result<Option<ReactionUpdate>, Error> {
    lock(worker)?.events.initial(owner, id, None)
}

pub(in crate::player) fn arm_initial(
    owner: &str,
    id: ReactionSubscription,
    signal: events::Signal,
) -> Result<bool, Error> {
    Ok(lock(matches!(signal, events::Signal::Inspector(..)))?
        .events
        .initial(owner, id, Some(signal))?
        .is_some())
}

fn immediate(b: &mut Book, world: u64) -> Result<Option<ReactionOffer>, Error> {
    let (generation, bound) = routing::combat_source()?;
    let result = if bound {
        snapshot(b, world, generation)
    } else {
        Err(Error::Unavailable)
    };
    if result.is_err() {
        b.probe = !b.events.active();
        prepare(b, world, generation, bound);
    }
    result
}

pub(crate) fn tool_subscribe(owner: &str) -> Result<ReactionUpdate, Error> {
    subscribe(owner, true)
}

pub(super) fn subscribe(owner: &str, worker: bool) -> Result<ReactionUpdate, Error> {
    let world = world_id()?;
    let mut b = lock(worker)?;
    view::full(&mut b);
    let value = immediate(&mut b, world)?;
    b.events.observe(Ok(value), same_question);
    let snapshot = b.events.subscribe(owner, world, session()?)?;
    b.probe = false;
    Ok(snapshot)
}

pub(crate) fn tool_next(
    owner: &str,
    cursor: ReactionCursor,
) -> Result<Option<ReactionUpdate>, Error> {
    next(owner, cursor, true)
}

pub(super) fn next(
    owner: &str,
    cursor: ReactionCursor,
    worker: bool,
) -> Result<Option<ReactionUpdate>, Error> {
    lock(worker)?.events.next(owner, cursor)
}

pub(in crate::player) fn arm(
    owner: &str,
    cursor: ReactionCursor,
    signal: events::Signal,
) -> Result<bool, Error> {
    lock(matches!(signal, events::Signal::Inspector(..)))?
        .events
        .arm(owner, cursor, signal)
}

pub(crate) fn tool_unsubscribe(
    owner: &str,
    subscription: ReactionSubscription,
) -> Result<ReactionSubscription, Error> {
    unsubscribe(owner, subscription, true)
}

pub(super) fn unsubscribe(
    owner: &str,
    subscription: ReactionSubscription,
    worker: bool,
) -> Result<ReactionSubscription, Error> {
    match lock(worker) {
        Ok(mut b) => {
            b.events.cancel(owner, subscription)?;
            update(&mut b);
        }
        Err(Error::Busy) if !worker && subscription.valid() => {
            CANCEL
                .push((owner.into(), subscription))
                .map_err(|_| Error::Capacity)?;
        }
        Err(e) => return Err(e),
    }
    Ok(subscription)
}

// The developer worker serializes disconnect before accepting its successor.
// Game threads only ever try_lock, and no consumer runs with this lock held.
pub(crate) fn reaction_disconnect(owner: &str) {
    if let Ok(mut b) = BOOK.lock() {
        let count = b.events.count();
        b.events.disconnect(owner);
        if count != b.events.count() {
            update(&mut b);
        }
    }
}

pub(crate) fn reactions() -> Result<Option<ReactionOffer>, Error> {
    offers(true)
}
pub(super) fn offers(worker: bool) -> Result<Option<ReactionOffer>, Error> {
    let world = world_id()?;
    let mut b = lock(worker)?;
    view::full(&mut b);
    immediate(&mut b, world)
}

fn snapshot(b: &Book, world: u64, generation: u64) -> Result<Option<ReactionOffer>, Error> {
    if let Some(err) = b.error {
        return Err(err);
    }
    match b.current {
        Some(q) if q.offer.world != world || q.generation != generation => Err(Error::Stale),
        Some(q) if q.shared == 0 => Err(Error::Unavailable),
        Some(q) => Ok(Some(q.offer)),
        None if b.ask.is_some() => Err(Error::Unavailable),
        None if b.empty != Some((world, generation)) => Err(Error::Unavailable),
        None => Ok(None),
    }
}
pub(crate) fn reaction_key() -> Result<ReactionKey, Error> {
    reserve("")
}
pub(super) fn reserve(owner: &str) -> Result<ReactionKey, Error> {
    let world = world_id()?;
    lock(owner.is_empty())?.reserve(world, session()?, owner)
}
pub(crate) fn reaction_answer(r: ReactionRequest, k: ReactionKey) -> Result<ReactionTicket, Error> {
    submit(r, k, "")
}
pub(super) fn submit(
    r: ReactionRequest,
    k: ReactionKey,
    owner: &str,
) -> Result<ReactionTicket, Error> {
    let mut b = lock(owner.is_empty())?;
    unchanged(world_id()?, r.world)?;
    let t = b.submit(r, k, owner)?;
    if b.entries
        .last()
        .is_some_and(|e| e.ticket == t && e.active())
    {
        b.probe = false;
    }
    update(&mut b);
    Ok(t)
}
pub(crate) fn reaction_status(ticket: ReactionTicket) -> Result<ReactionStatus, Error> {
    status(ticket, "")
}
pub(super) fn status(ticket: ReactionTicket, owner: &str) -> Result<ReactionStatus, Error> {
    unchanged(world_id()?, ticket.world)?;
    lock(owner.is_empty())?
        .entries
        .iter()
        .find(|e| e.ticket == ticket && &*e.owner == owner)
        .map(|e| e.status)
        .ok_or(Error::Stale)
}
pub(crate) fn reaction_cancel(ticket: ReactionTicket) -> Result<ReactionStatus, Error> {
    cancel(ticket, "")
}
pub(super) fn cancel(ticket: ReactionTicket, owner: &str) -> Result<ReactionStatus, Error> {
    unchanged(world_id()?, ticket.world)?;
    let mut b = lock(owner.is_empty())?;
    let e = b
        .entries
        .iter_mut()
        .find(|e| e.ticket == ticket && &*e.owner == owner)
        .ok_or(Error::Stale)?;
    e.cancel();
    let status = e.status;
    update(&mut b);
    Ok(status)
}
pub(in crate::player) fn watch(
    ticket: ReactionTicket,
    wake: &Wake,
    owner: &str,
) -> Result<notice::Watch<ReactionStatus>, Error> {
    unchanged(world_id()?, ticket.world)?;
    lock(true)?.watch(ticket, wake, owner)
}

pub(super) fn listens() -> bool {
    LISTEN.load(Acquire)
}

// ActionNeeded is a notification, including when Story has no consuming
// script. Its return code does not establish whether there is an offer.
pub(super) fn event(ev: Option<(u64, Event)>) {
    let (Ok(mut b), Some((generation, ev))) = (book(), ev) else {
        lost();
        return;
    };
    if let Some(e) = b.entries.last_mut() {
        if generation != e.question.generation {
            e.fail(Error::Stale);
        } else {
            e.signal(ev)
        }
    }
    if let Event::Ask(actor) = ev {
        if invalidate_probe(&mut b) {
            return;
        }
        b.scan = None;
        b.replace(None);
        let Some(serial) = b.serial.checked_add(2) else {
            b.error = Some(Error::Capacity);
            b.ask = None;
            update(&mut b);
            return;
        };
        b.serial = serial;
        b.ask = Some(actor);
        b.error = None;
    }
    update(&mut b);
}

// A cached empty result must expire on ActionNeeded. It carries no request
// to inspect the next question or start sampling its popup.
fn invalidate_probe(b: &mut Book) -> bool {
    if b.probe && b.empty.is_some() && !b.events.active() {
        b.probe = false;
        update(b);
        return true;
    }
    false
}

pub(super) fn server(generation: u64, control: impl FnOnce(Id) -> Result<(), Error>) {
    let (serial, ask, current, pending, scan) = {
        let Ok(mut b) = book() else { return };
        update(&mut b);
        let pending = b
            .entries
            .last()
            .filter(|e| e.active())
            .map(|e| (e.ticket, e.question, e.status.state));
        (b.serial, b.ask, b.current, pending, b.scan)
    };
    let actor = ask.or_else(|| pending.map(|(_, q, _)| q.offer.reactor));
    if actor.is_none() && scan.is_none() {
        return;
    }
    let sent = pending.is_some_and(|(_, _, state)| state == REACTION_PENDING);
    let result = (|| {
        // No ActionNeeded is required. Resolve the one pending participant
        // from this drain and validate its authority before publishing.
        let candidate = if actor.is_none() {
            serial.checked_add(2).ok_or(Error::Capacity)?
        } else {
            serial
        };
        let result = data::server(
            actor,
            generation,
            candidate,
            pending.map(|(_, q, _)| q).or(current),
        )?;
        if scan.is_some_and(|key| key != (result.0, generation)) {
            return Err(Error::Stale);
        }
        if !sent
            && (current.is_none() || pending.is_some())
            && let Some(actor) = actor.or_else(|| result.1.map(|q| q.offer.reactor))
        {
            control(actor)?;
        }
        Ok(result)
    })();
    let Ok(mut b) = book() else { return };
    if b.serial != serial || b.current != current || b.scan != scan || b.ask != ask {
        return;
    }
    b.scan = None;
    match result {
        Ok((world, next, points)) => {
            if actor.is_none()
                && let Some(q) = next
            {
                b.serial = q.offer.option;
                b.ask = Some(q.offer.reactor);
            }
            if next.is_none() {
                b.empty = Some((world, generation));
            }
            b.error = None;
            if let Some((ticket, q, state)) = pending {
                let Some(e) = b
                    .entries
                    .last_mut()
                    .filter(|e| e.ticket == ticket && e.status.state == state)
                else {
                    return;
                };
                if sent {
                    let gone = next.is_none();
                    if next.is_some_and(|n| n.offer.event != q.offer.event) {
                        e.fail(Error::Changed);
                        b.replace(None);
                        b.ask = None;
                        b.error = Some(Error::Changed);
                        update(&mut b);
                        return;
                    }
                    e.sample(gone, points);
                    if gone {
                        b.replace(None);
                        b.ask = None;
                    }
                } else if next != Some(q) {
                    e.fail(Error::Stale);
                    b.replace(None);
                } else {
                    e.checked = true;
                }
            } else {
                b.replace(next);
                if next.is_none() {
                    b.ask = None
                }
            }
        }
        Err(err) => return fail_source(&mut b, err),
    }
    update(&mut b)
}

pub(super) fn ui(pred: usize) {
    let (q, queued) = {
        let Ok(b) = book() else { return };
        let Some(q) = b.current else {
            let sample = b.empty.map(|key| (key, b.serial));
            drop(b);
            if let Some((key, serial)) = sample {
                view::empty(pred, key, serial);
            }
            return;
        };
        let queued = b
            .entries
            .last()
            .filter(|e| e.checked && e.status.state == REACTION_QUEUED)
            .map(|e| (e.ticket, e.status.decision));
        (q, queued)
    };
    let result = popup::inspect(pred, q, queued.map(|(_, choice)| choice));
    let Ok(mut b) = book() else { return };
    if b.current != Some(q) {
        return;
    }
    b.view_pending = false;
    match result {
        Ok((verified, button, shown)) => {
            b.error = None;
            if let Some((ticket, _)) = queued {
                let Some(e) = b.entries.last_mut().filter(|e| e.ticket == ticket) else {
                    return;
                };
                if verified != q
                    || routing::reaction_generation() != Some(q.generation)
                    || button.is_none()
                {
                    e.fail(Error::Stale);
                } else if e.checked && e.dispatch() {
                    update(&mut b);
                    drop(b);
                    // All observers are armed before possible synchronous callbacks.
                    if let Some(button) = button {
                        unsafe { button.invoke() }
                    }
                    return;
                }
            } else {
                b.replace(Some(verified));
                b.shown = Some(shown);
            }
        }
        Err(err) => {
            if queued.is_some()
                && let Some(e) = b.entries.last_mut()
            {
                e.fail(err)
            }
            b.error = Some(err);
            if q.shared != 0 {
                b.replace(None)
            } else if !matches!(err, Error::Unavailable | Error::Stale | Error::Busy) {
                // A known invalid source cannot become ready by waiting
                // for the missing controls of a partially built popup.
                b.replace(None);
                b.ask = None;
            }
        }
    }
    update(&mut b)
}
