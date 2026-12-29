//! One Fair action at a time on the shared UI. Only the verified adapter
//! decides whether to dispatch and which later observation proves its effect.
use super::{LIVE, controlled, notice, reaction, routing, story::image, ui};
use gatekit_sdk::inapi::{
    ACTIVATION_CANCELLED, ACTIVATION_CONFIRMED, ACTIVATION_PENDING, ACTIVATION_QUEUED,
    ACTIVATION_REJECTED, ACTIVATION_UNKNOWN_COMPLETION, ActivationKey, ActivationRequest,
    ActivationStatus, ActivationTicket, Controlled, Error,
};
use gatekit_session::inspector::Wake;
use std::{
    sync::{
        LazyLock, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
    },
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

const LIMIT: usize = 128;
type Result<T> = std::result::Result<T, Error>;
static BOOK: LazyLock<Mutex<Book>> = LazyLock::new(Default::default);
static WORK: AtomicBool = AtomicBool::new(false);
static SERVICING: AtomicBool = AtomicBool::new(false);
static LOST: AtomicBool = AtomicBool::new(false);
static RETIRED: AtomicU64 = AtomicU64::new(0);
// A concurrent reader must not force a wait on the UI thread or erase the
// result of a call. One producer drains the previous result before starting.
static RESULTS: LazyLock<crossbeam_queue::ArrayQueue<(ActivationTicket, Result<bool>)>> =
    LazyLock::new(|| crossbeam_queue::ArrayQueue::new(1));

#[derive(Default)]
struct Book {
    next: u64,
    retired: u64,
    keys: Vec<(ActivationKey, Box<str>)>,
    entries: Vec<Entry>,
    watchers: Vec<(ActivationTicket, Weak<notice::Signal<ActivationStatus>>)>,
}

struct Entry {
    owner: Box<str>,
    ticket: ActivationTicket,
    key: ActivationKey,
    request: ActivationRequest,
    status: ActivationStatus,
    accepted: Instant,
    observed: bool,
    selection: Option<&'static str>,
    inventory: Option<std::sync::Arc<ui::inventory::Plan>>,
    detached: bool,
}

impl Entry {
    fn active(&self) -> bool {
        matches!(self.status.state, ACTIVATION_QUEUED | ACTIVATION_PENDING)
    }

    fn blocks(&self) -> bool {
        self.active() || (self.status.dispatched != 0 && !self.observed)
    }

    fn elapsed(&self) -> u64 {
        (self.accepted.elapsed().as_micros() as u64).max(1)
    }

    fn fail(&mut self, reason: Error) {
        if self.active() {
            self.status.reason = reason as u8;
            self.status.state = if self.status.dispatched == 0 {
                ACTIVATION_REJECTED
            } else {
                ACTIVATION_UNKNOWN_COMPLETION
            };
        }
    }

    fn cancel(&mut self) {
        if self.active() {
            self.status.state = ACTIVATION_CANCELLED;
        }
    }

    fn expire(&mut self) {
        // End observation only. A missing response cannot clear a hazard.
        if self.blocks() && self.accepted.elapsed() >= Duration::from_secs(60) {
            self.detach(Error::Unavailable);
        }
    }

    fn detach(&mut self, error: Error) {
        self.fail(error);
        self.detached = true;
    }

    fn commit(&mut self, already_visible: bool) -> Result<()> {
        self.expire();
        if self.status.state != ACTIVATION_QUEUED {
            return Err(Error::Stale);
        }
        let elapsed = self.elapsed();
        if self.inventory.is_none() {
            self.status.ui_micros = elapsed.saturating_sub(self.status.queue_micros);
        }
        if already_visible {
            if self.request.reveal.is_none() {
                return Err(Error::Invalid);
            }
            self.observed = true;
            self.status.confirmed_micros = elapsed;
            self.status.state = ACTIVATION_CONFIRMED;
            return Ok(());
        }
        self.status.dispatch_micros = elapsed;
        self.status.dispatched = 1;
        self.status.state = ACTIVATION_PENDING;
        Ok(())
    }

    fn finish(&mut self, result: Result<bool>) {
        self.expire();
        if self.detached || !self.blocks() {
            return;
        }
        if self.status.dispatched == 0 {
            self.status.ui_micros = self.elapsed().saturating_sub(self.status.queue_micros);
            self.fail(result.err().unwrap_or(Error::Internal));
            return;
        }
        match result {
            Err(error) => self.fail(error),
            Ok(false) => (),
            Ok(true) => {
                // A late observation can clear the hazard. It never changes
                // a terminal receipt already delivered to another reader.
                self.observed = true;
                if self.status.state == ACTIVATION_PENDING {
                    self.status.state = ACTIVATION_CONFIRMED;
                    self.status.confirmed_micros = self.elapsed();
                }
            }
        }
    }
}

impl Book {
    fn reserve(&mut self, world: u64, session: u64, owner: &str) -> Result<ActivationKey> {
        if world <= self.retired {
            return Err(Error::Stale);
        }
        self.next = self.next.checked_add(2).ok_or(Error::Capacity)?;
        let key = ActivationKey {
            world,
            session,
            id: self.next - 1,
        };
        if self.keys.len() == LIMIT {
            let _ = self.keys.remove(0);
        }
        self.keys.push((key, owner.into()));
        Ok(key)
    }

    fn submit(
        &mut self,
        request: ActivationRequest,
        key: ActivationKey,
        owner: &str,
    ) -> Result<ActivationTicket> {
        request.validate()?;
        if !key.valid() {
            return Err(Error::Invalid);
        }
        if let Some(entry) = self
            .entries
            .iter()
            .find(|e| e.key == key && &*e.owner == owner)
        {
            return if request == entry.request {
                Ok(entry.ticket)
            } else {
                Err(Error::Conflict)
            };
        }
        let slot = self
            .keys
            .iter()
            .position(|(k, o)| *k == key && &**o == owner)
            .ok_or(Error::Stale)?;
        if request.actor.world != key.world {
            return Err(Error::Stale);
        }
        if request.button.player != 0 {
            return Err(Error::Unavailable);
        }
        if self.entries.last().is_some_and(Entry::blocks) {
            return Err(Error::Conflict);
        }
        if self.entries.len() == LIMIT {
            self.entries.remove(0);
        }
        let ticket = ActivationTicket {
            world: key.world,
            session: key.session,
            id: key.id + 1,
        };
        let (_, owner) = self.keys.remove(slot);
        self.entries.push(Entry {
            owner,
            ticket,
            key,
            request,
            accepted: Instant::now(),
            observed: false,
            selection: None,
            inventory: None,
            detached: false,
            status: ActivationStatus {
                state: ACTIVATION_QUEUED,
                dispatched: 0,
                reason: 0,
                queue_micros: 0,
                ui_micros: 0,
                client_micros: 0,
                dispatch_micros: 0,
                confirmed_micros: 0,
            },
        });
        Ok(ticket)
    }

    fn find(&mut self, ticket: ActivationTicket, owner: &str) -> Result<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|e| e.ticket == ticket && &*e.owner == owner)
            .ok_or(Error::Stale)
    }

    fn watch(
        &mut self,
        ticket: ActivationTicket,
        owner: &str,
        wake: Option<Wake>,
    ) -> Result<notice::Watch<ActivationStatus>> {
        self.find(ticket, owner)?;
        if self.watchers.len() >= LIMIT {
            return Err(Error::Capacity);
        }
        let (signal, watch) = notice::channel(wake);
        self.watchers.push((ticket, signal));
        self.publish();
        Ok(watch)
    }

    fn publish(&mut self) {
        self.watchers.retain(|(ticket, weak)| {
            let Some(signal) = weak.upgrade() else {
                return false;
            };
            let result = match self.entries.iter().find(|e| e.ticket == *ticket) {
                Some(e) if e.active() => return true,
                Some(e) => Ok(e.status),
                None => Err(Error::Stale),
            };
            signal.send(result);
            false
        });
    }

    fn retire(&mut self, world: u64) {
        self.retired = self.retired.max(world);
        if let Some(e) = self.entries.last_mut().filter(|e| e.ticket.world <= world) {
            e.detach(Error::Stale);
        }
        self.publish();
        self.entries.retain(|e| e.ticket.world > world);
        self.keys.retain(|(k, _)| k.world > world);
    }

    fn current(&mut self, ticket: ActivationTicket) -> Result<&mut Entry> {
        self.entries
            .last_mut()
            .filter(|e| e.ticket == ticket)
            .ok_or(Error::Stale)
    }

    fn needs_ui(&self) -> bool {
        self.entries
            .last()
            .is_some_and(|e| !e.detached && e.blocks())
    }
}

fn update(b: &mut Book) {
    b.publish();
    WORK.store(b.needs_ui(), Release);
}

fn book() -> Result<MutexGuard<'static, Book>> {
    let mut b = BOOK.try_lock().map_err(|_| Error::Busy)?;
    let retired = RETIRED.swap(0, AcqRel);
    if retired != 0 {
        b.retire(retired);
    }
    let lost = LOST.swap(false, AcqRel);
    if let Some(e) = b.entries.last_mut() {
        if lost {
            e.detach(Error::Unavailable);
        }
        e.expire();
    }
    if let Some((ticket, outcome)) = RESULTS.pop()
        && let Ok(e) = b.current(ticket)
    {
        e.finish(outcome);
    }
    update(&mut b);
    Ok(b)
}

pub(in crate::player) fn retire(world: u64) {
    RETIRED.fetch_max(world, Release);
    drop(book());
}

pub(super) fn lost() {
    LOST.store(true, Release);
    drop(book());
}

pub(super) fn requested() -> bool {
    if RETIRED.load(Acquire) != 0 || LOST.load(Acquire) || WORK.load(Acquire) {
        drop(book());
    }
    WORK.load(Acquire)
}

fn world() -> Result<u64> {
    if crate::player::CLOSED.load(Acquire) {
        return Err(Error::Unavailable);
    }
    Ok(LIVE.get().ok_or(Error::Unavailable)?.client_view()?.0)
}

pub(crate) fn reserve(owner: &str) -> Result<ActivationKey> {
    book()?.reserve(world()?, reaction::session()?, owner)
}

pub(crate) fn submit(
    request: ActivationRequest,
    key: ActivationKey,
    owner: &str,
) -> Result<ActivationTicket> {
    let mut b = book()?;
    super::unchanged(key.world, world()?)?;
    let ticket = b.submit(request, key, owner)?;
    update(&mut b);
    Ok(ticket)
}

pub(crate) fn read(
    ticket: ActivationTicket,
    cancel: bool,
    owner: &str,
) -> Result<ActivationStatus> {
    if !ticket.valid() {
        return Err(Error::Invalid);
    }
    let mut b = book()?;
    super::unchanged(ticket.world, world()?)?;
    let entry = b.find(ticket, owner)?;
    if cancel {
        entry.cancel();
    }
    let status = entry.status;
    update(&mut b);
    Ok(status)
}

pub(in crate::player) fn watch(
    ticket: ActivationTicket,
    wake: &Wake,
    owner: &str,
) -> Result<notice::Watch<ActivationStatus>> {
    let mut b = book()?;
    super::unchanged(ticket.world, world()?)?;
    b.watch(ticket, owner, Some(wake.clone()))
}

fn authority(request: ActivationRequest, hero: Controlled) -> Result<()> {
    super::unchanged(request.actor.world, hero.world)?;
    if request.actor != hero.target() || request.player != hero.player {
        return Err(Error::NotControlled);
    }
    Ok(())
}

// Installed callers have a generation-scoped action owner. The developer
// session deliberately shares its empty owner across task replacements.
fn package(owner: &str) -> Result<Option<(&str, u64)>> {
    if owner.is_empty() {
        return Ok(None);
    }
    let (name, revision) = owner
        .strip_prefix("wasm:")
        .or_else(|| owner.strip_prefix("native:"))
        .and_then(|s| s.rsplit_once(':'))
        .ok_or(Error::Stale)?;
    Ok(Some((name, revision.parse().map_err(|_| Error::Stale)?)))
}

fn commit(
    ticket: ActivationTicket,
    selection: Option<&'static str>,
    already_visible: bool,
) -> Result<()> {
    let mut b = book()?;
    let entry = b.current(ticket)?;
    let session = LIVE.get().ok_or(Error::Unavailable)?;
    let caller = package(&entry.owner)?;
    let _publication;
    if let Some((id, generation)) = caller {
        let ctx = session
            .extension_endpoints()
            .iter()
            .find(|ctx| ctx.id == id)
            .ok_or(Error::Stale)?;
        _publication = ctx.services.code.try_read().map_err(|_| Error::Busy)?;
        if !ctx.active.load(Acquire) || ctx.generation() != generation {
            return Err(Error::Stale);
        }
    }
    if crate::player::CLOSED.load(Acquire)
        || !routing::ui_available()
        || session.extension_world() != ticket.world
        || LOST.load(Acquire)
        || RETIRED.load(Acquire) >= ticket.world
    {
        return Err(Error::Unavailable);
    }
    entry.selection = selection;
    entry.commit(already_visible)
}

// UI samples and the client drain share a single nonblocking producer.
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        SERVICING.store(false, Release);
    }
}
fn enter() -> Option<Guard> {
    if !WORK.load(Acquire) || SERVICING.swap(true, AcqRel) {
        return None;
    }
    Some(Guard)
}

pub(super) fn serve(pred: usize, session: &image::Session) {
    let Some(_guard) = enter() else { return };
    let (ticket, request, sent, selection, plan) = {
        let Ok(mut b) = book() else { return };
        if !b.needs_ui() {
            return;
        }
        let e = b.entries.last_mut().unwrap();
        if e.status.dispatched == 0 && e.inventory.is_none() {
            e.status.queue_micros = e.elapsed();
        }
        (
            e.ticket,
            e.request,
            e.status.dispatched != 0,
            e.selection,
            e.inventory.clone(),
        )
    };
    if request.move_item.is_some() && !sent {
        let started = Instant::now();
        let prepared = controlled()
            .and_then(|hero| authority(request, hero))
            .and_then(|()| ui::inventory::prepare(pred, session, request));
        if let Ok(mut b) = book()
            && let Ok(e) = b.current(ticket)
            && e.status.state == ACTIVATION_QUEUED
        {
            match prepared {
                Ok(current) => {
                    if plan
                        .as_deref()
                        .is_some_and(|old| !old.same_inventory(&current))
                    {
                        e.fail(Error::Changed);
                    } else {
                        e.inventory = Some(std::sync::Arc::new(current));
                    }
                }
                Err(err) => e.fail(err),
            }
            e.status.ui_micros += started.elapsed().as_micros() as u64;
            update(&mut b);
        }
        return;
    }
    let result = std::panic::catch_unwind(|| {
        authority(request, controlled()?)?;
        if sent {
            if let Some(plan) = plan {
                return plan.confirm(pred, session, request);
            }
            if !ui::confirmed(pred, session, request, selection)? {
                return Ok(false);
            }
            authority(request, controlled()?)?;
            Ok(true)
        } else {
            // The adapter releases its visual registry before this commit.
            // No Host lock or borrowed visual survives into the command.
            ui::activate(pred, session, request, |selection, already_visible| {
                authority(request, controlled()?)?;
                commit(ticket, selection, already_visible)
            })?;
            Ok(false)
        }
    })
    .unwrap_or(Err(Error::Internal));
    if RESULTS.push((ticket, result)).is_err() {
        lost();
    }
    drop(book());
}

pub(super) fn needs_inventory() -> bool {
    book().is_ok_and(|b| {
        b.entries
            .last()
            .is_some_and(|e| e.request.move_item.is_some() && e.active())
    })
}

pub(super) fn client(session: &image::Session, queue: usize, ctx: usize) {
    let Some(_guard) = enter() else { return };
    let (ticket, request, plan) = {
        let Ok(mut b) = book() else { return };
        let Some(e) = b.entries.last_mut() else {
            return;
        };
        let Some(plan) = &e.inventory else { return };
        if e.status.state != ACTIVATION_QUEUED || plan.queue != queue {
            return;
        }
        (e.ticket, e.request, plan.clone())
    };
    let start = Instant::now();
    let result = plan.send(session, ctx, request, || {
        authority(request, controlled()?)?;
        commit(ticket, None, false)
    });
    let cost = start.elapsed().as_micros() as u64;
    if let Ok(mut b) = book()
        && let Ok(e) = b.current(ticket)
    {
        e.status.client_micros = cost;
        if let Err(err) = result {
            e.fail(err)
        }
        update(&mut b);
    } else if let Err(err) = result
        && RESULTS.push((ticket, Err(err))).is_err()
    {
        lost()
    }
}
