//! One producer per UI source. Only the predicate callback touches engine
//! objects. Each native package generation drains its own bounded queue.
use super::{Error, LIVE, container_ui::Ui, routing, story::image};
use std::{
    collections::VecDeque,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::*},
    },
};

type Result<T> = std::result::Result<T, Error>;
type Sample<P> = Result<Option<Arc<<P as Page>::State>>>;
type Survey<P> = Result<Option<<P as Page>::Snapshot>>;
type Receipt<P> = Arc<OnceLock<<P as Page>::Status>>;

const TARGETS: usize = 32;
const CLIENTS: usize = 128;
const RETIREMENTS: usize = 32;
pub(super) const HISTORY: usize = 16;

pub(super) trait Page: Default {
    type Target: Default + Copy + Eq;
    type Snapshot: Clone + PartialEq;
    type State: Clone;
    type Action;
    type Status: Copy;

    const NEEDS_WORLD: bool;
    const PENDING: Self::Status;
    const UNKNOWN: Self::Status;
    const DISPATCHED: Self::Status;
    fn rejected(error: Error) -> Self::Status;
    fn sample(ui: &Ui, target: Self::Target) -> Result<Option<Self::Snapshot>>;
    fn state(snapshot: &Self::Snapshot, world: u64, revision: u64) -> Result<Self::State>;
    fn revision(row: &Self::State) -> u64;
    fn requested(action: &Self::Action) -> u64;
    fn check(&self, row: &Self::State, action: &Self::Action) -> Result<()>;
    fn consume(&mut self, _row: &Self::State, _action: &Self::Action, _owner: &str, _ticket: u64) {}
    fn reset(&mut self, _same_world: bool) {}
    fn retire(&mut self, _owner: &str) {}
    // Only a pad connection can outlive its world's clients.
    fn connection_owner(&self) -> Option<&str> {
        None
    }
    fn active(&self) -> bool {
        false
    }
    fn observed(&mut self, _state: Option<&Self::Snapshot>) {}
    // A continuation must obtain another UI authorization before delivery.
    fn split(_action: &mut Self::Action) -> Option<Self::Action> {
        None
    }
    // Input crosses from the locked UI callback to the SDL event owner.
    // Keep the original input and tree epochs until the last cancellable point.
    // For these sources Ok(None) defers sampling while the renderer owns
    // the state. A missing recipient must be reported as an explicit error.
    fn input_epochs() -> Option<[u64; 2]> {
        None
    }
    fn dispatch(ui: &Ui, snapshot: &Self::Snapshot, action: Self::Action) -> Result<()>;
}

struct Reader<P: Page> {
    key: u64,
    initial: bool,
    gap: bool,
    rows: VecDeque<Sample<P>>,
}

impl<P: Page> Reader<P> {
    fn push(&mut self, row: &Sample<P>, changed: bool) {
        if self.gap || !self.initial && !changed {
            return;
        }
        self.initial = false;
        if self.rows.len() == HISTORY {
            self.rows.clear();
            self.gap = true;
        } else {
            self.rows.push_back(row.clone());
        }
    }
}

// The inspector worker can park a Rust future on either a fresh sample
// or the next reader row. Only a live receiver consumes a queued change.
struct Waiting<P: Page> {
    reader: Option<u64>,
    signal: std::sync::Weak<super::notice::Signal<Vec<u8>>>,
    encode: fn(P::State) -> Vec<u8>,
}

#[derive(Default)]
struct Client<P: Page> {
    owner: Box<str>,
    target: P::Target,
    waiting: Option<Waiting<P>>,
    reading: bool,
    reply: Option<Sample<P>>,
    reader: Option<Reader<P>>,
    delivered: Option<u64>,
}

impl<P: Page> Client<P> {
    fn occupied(&self) -> bool {
        self.reading
            || self.reply.is_some()
            || self.reader.is_some()
            || self
                .waiting
                .as_ref()
                .is_some_and(|w| w.signal.strong_count() != 0)
    }

    fn sampling(&self) -> bool {
        self.reading || self.waiting.is_some() || self.reader.as_ref().is_some_and(|r| !r.gap)
    }

    fn resume(&mut self, fresh: Option<&Sample<P>>) {
        let Some(waiting) = self.waiting.take() else {
            return;
        };
        let Some(signal) = waiting.signal.upgrade() else {
            return;
        };
        let row = if let Some(key) = waiting.reader {
            match self.reader(key) {
                Err(e) => Some(Err(e)),
                Ok(r) if r.gap => Some(Err(Error::Changed)),
                Ok(r) => r.rows.pop_front(),
            }
        } else {
            fresh.cloned()
        };
        if let Some(row) = row {
            signal.send(self.deliver(row).and_then(|state| {
                state
                    .as_deref()
                    .cloned()
                    .map(waiting.encode)
                    .ok_or(Error::Unavailable)
            }));
        } else {
            self.waiting = Some(waiting);
        }
    }

    fn invalidate(&mut self) {
        if let Some(waiting) = self.waiting.take()
            && let Some(signal) = waiting.signal.upgrade()
        {
            signal.send(Err(Error::Stale));
        }
    }

    fn deliver(&mut self, sample: Sample<P>) -> Sample<P> {
        self.delivered = sample
            .as_ref()
            .ok()
            .and_then(|s| s.as_ref())
            .map(|s| P::revision(s));
        sample
    }

    fn reader(&mut self, key: u64) -> Result<&mut Reader<P>> {
        self.reader
            .as_mut()
            .filter(|r| r.key == key)
            .ok_or(Error::Stale)
    }
}

pub(super) struct Work<P: Page> {
    target: P::Target,
    owner: Box<str>,
    ticket: u64,
    input: Option<[u64; 2]>,
    partial: Option<[u64; 2]>,
    pub(super) action: P::Action,
    pub(super) receipt: Receipt<P>,
}

#[derive(Default)]
struct View<P: Page> {
    target: P::Target,
    created: u64,
    current: Option<Survey<P>>,
    published: Option<Sample<P>>,
    consumed: bool,
}

struct Mailbox<P: Page> {
    owner: Box<str>,
    tickets: VecDeque<(u64, Receipt<P>)>,
}

// After a one-shot delivery only its authorization is needed. It must
// neither hold a reader slot nor pin a target or an engine snapshot.
struct Delivery<T> {
    owner: Box<str>,
    target: T,
    revision: u64,
}

#[derive(Default)]
pub(super) struct Book<P: Page> {
    // Selection only applies to the current request under the lock. Later
    // operations resolve a reader, revision or ticket, never this selection.
    target: P::Target,
    serial: u64,
    world: u64,
    views: Vec<View<P>>,
    clients: Vec<Client<P>>,
    delivered: VecDeque<Delivery<P::Target>>,
    receipts: Vec<Mailbox<P>>,
    pub(super) policy: P,
    pending: Option<Work<P>>,
}

impl<P: Page> Book<P> {
    /// Bind only a read or new watch. Uncollected replies, pending actions
    /// and watches pin a view. A completed one-shot proof is expendable.
    pub(super) fn bind(&mut self, target: P::Target) -> Result<()> {
        if !self.views.iter().any(|v| v.target == target) {
            if self.views.len() == TARGETS {
                let index = self
                    .views
                    .iter()
                    .position(|v| {
                        !self.pending.as_ref().is_some_and(|w| w.target == v.target)
                            && !self
                                .clients
                                .iter()
                                .any(|c| c.target == v.target && c.occupied())
                    })
                    .ok_or(Error::Capacity)?;
                let old = self.views.remove(index);
                self.clients.retain(|c| c.target != old.target);
                self.delivered.retain(|d| d.target != old.target);
            }
            let created = self.id()?;
            self.views.push(View {
                target,
                created,
                ..Default::default()
            });
        }
        self.target = target;
        Ok(())
    }

    pub(super) fn targets(&self) -> Vec<P::Target> {
        self.views
            .iter()
            .filter(|v| {
                self.policy.active()
                    || self.pending.as_ref().is_some_and(|w| w.target == v.target)
                    || self
                        .clients
                        .iter()
                        .any(|c| c.target == v.target && c.sampling())
            })
            .map(|v| v.target)
            .collect()
    }

    fn id(&mut self) -> Result<u64> {
        self.serial = self.serial.checked_add(1).ok_or(Error::Capacity)?;
        Ok(self.serial)
    }

    fn select(&mut self, owner: &str) -> Result<&mut Client<P>> {
        self.bind(self.target)?;
        let index = match self
            .clients
            .iter()
            .position(|c| c.target == self.target && c.owner.as_ref() == owner)
        {
            Some(i) => i,
            None => {
                if self.clients.len() == CLIENTS {
                    self.release_idle();
                    if self.clients.len() == CLIENTS {
                        return Err(Error::Capacity);
                    }
                }
                let delivered = self
                    .delivered
                    .iter()
                    .position(|d| d.owner.as_ref() == owner && d.target == self.target)
                    .and_then(|i| self.delivered.remove(i))
                    .map(|d| d.revision);
                self.clients.push(Client {
                    owner: owner.into(),
                    target: self.target,
                    delivered,
                    ..Client::default()
                });
                self.clients.len() - 1
            }
        };
        Ok(&mut self.clients[index])
    }

    fn release_idle(&mut self) {
        self.clients.retain_mut(|client| {
            if client.occupied() {
                return true;
            }
            if let Some(revision) = client.delivered {
                if self.delivered.len() == CLIENTS {
                    self.delivered.pop_front();
                }
                self.delivered.push_back(Delivery {
                    owner: std::mem::take(&mut client.owner),
                    target: client.target,
                    revision,
                });
            }
            false
        });
    }

    fn subscription(&mut self, owner: &str, key: u64) -> Result<&mut Client<P>> {
        self.clients
            .iter_mut()
            .find(|c| c.owner.as_ref() == owner && c.reader.as_ref().is_some_and(|r| r.key == key))
            .ok_or(Error::Stale)
    }

    pub(super) fn active(&self) -> bool {
        self.policy.active() || self.pending.is_some() || self.clients.iter().any(Client::sampling)
    }

    pub(super) fn retire(&mut self, owner: &str) {
        self.policy.retire(owner);
        self.clients.retain_mut(|c| {
            if c.owner.as_ref() == owner {
                c.invalidate();
                return false;
            }
            true
        });
        self.receipts.retain(|c| c.owner.as_ref() != owner);
        self.delivered.retain(|d| d.owner.as_ref() != owner);
        self.pending.take_if(|w| w.owner.as_ref() == owner);
    }

    pub(super) fn clear(&mut self, world: u64) {
        for client in &mut self.clients {
            client.invalidate();
        }
        self.policy.reset(self.world == world);
        *self = Self {
            serial: self.serial,
            world,
            policy: std::mem::take(&mut self.policy),
            ..Self::default()
        };
    }

    pub(super) fn wait(
        &mut self,
        owner: &str,
        reader: Option<u64>,
        wake: Option<gatekit_session::inspector::Wake>,
        encode: fn(P::State) -> Vec<u8>,
    ) -> Result<super::notice::Watch<Vec<u8>>> {
        let client = match reader {
            Some(key) => self.subscription(owner, key)?,
            None => self.select(owner)?,
        };
        if client
            .waiting
            .as_ref()
            .is_some_and(|w| w.signal.strong_count() != 0)
        {
            return Err(Error::Busy);
        }
        let (signal, watch) = super::notice::channel(wake);
        client.waiting = Some(Waiting {
            reader,
            signal,
            encode,
        });
        client.resume(None);
        Ok(watch)
    }

    pub(super) fn read(&mut self, owner: &str) -> Sample<P> {
        let client = self.select(owner)?;
        if let Some(reply) = client.reply.take() {
            let row = client.deliver(reply);
            self.release_idle();
            return row;
        }
        client.reading = true;
        Err(Error::Busy)
    }

    pub(super) fn watch(&mut self, owner: &str) -> Result<u64> {
        let key = self.id()?;
        let client = self.select(owner)?;
        if client.reader.is_some() {
            return Err(Error::Busy);
        }
        client.reader = Some(Reader {
            key,
            initial: true,
            gap: false,
            rows: VecDeque::new(),
        });
        Ok(key)
    }

    pub(super) fn next(&mut self, owner: &str, key: u64) -> Sample<P> {
        let client = self.subscription(owner, key)?;
        let reader = client.reader(key)?;
        if reader.gap {
            return Err(Error::Changed);
        }
        let row = reader.rows.pop_front().ok_or(Error::Busy)?;
        client.deliver(row)
    }

    pub(super) fn stop(&mut self, owner: &str, key: u64) -> Result<u64> {
        let client = self.subscription(owner, key)?;
        client.reader = None;
        if client
            .waiting
            .as_ref()
            .is_some_and(|w| w.reader == Some(key))
        {
            client.invalidate();
        }
        self.release_idle();
        Ok(key)
    }

    /// A frame belongs to an observation the caller actually received.
    /// Keep observing it through acquisition, even after an action.
    pub(super) fn validate(&mut self, owner: &str, expected: &P::State) -> Result<()>
    where
        P::State: PartialEq,
    {
        let view = self.delivered(owner, P::revision(expected))?;
        if !self.clients.iter().any(|c| {
            c.target == view.target
                && c.owner.as_ref() == owner
                && c.reader.as_ref().is_some_and(|r| !r.gap && !r.initial)
        }) || !matches!(&view.published, Some(Ok(Some(row))) if row.as_ref() == expected)
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub(super) fn publish(&mut self, state: &Survey<P>) {
        self.policy
            .observed(state.as_ref().ok().and_then(Option::as_ref));
        // An unkeyed producer may publish its baseline before a reader joins.
        if self.views.is_empty() && self.bind(self.target).is_err() {
            return;
        }
        let Some(index) = self.views.iter().position(|v| v.target == self.target) else {
            return;
        };
        let changed = self.views[index].current.as_ref() != Some(state);
        if changed {
            self.delivered.retain(|d| d.target != self.target);
            let sample = match state {
                Err(error) => Err(*error),
                Ok(None) => Ok(None),
                Ok(Some(snapshot)) => self.id().and_then(|revision| {
                    Ok(Some(Arc::new(P::state(snapshot, self.world, revision)?)))
                }),
            };
            let view = &mut self.views[index];
            view.current = Some(state.clone());
            view.published = Some(sample);
            view.consumed = false;
        }
        let Some(sample) = &self.views[index].published else {
            return;
        };
        let mut waited = false;
        for client in self.clients.iter_mut().filter(|c| c.target == self.target) {
            if client.reading {
                client.reading = false;
                client.reply = Some(sample.clone());
            }
            if let Some(r) = &mut client.reader {
                r.push(sample, changed);
            }
            if client.waiting.is_some() {
                client.resume(Some(sample));
                waited = true;
            }
        }
        if waited {
            self.release_idle();
        }
    }

    fn delivered(&self, owner: &str, revision: u64) -> Result<&View<P>> {
        let target = self
            .clients
            .iter()
            .find(|c| c.owner.as_ref() == owner && c.delivered == Some(revision))
            .map(|c| c.target)
            .or_else(|| {
                self.delivered
                    .iter()
                    .find(|d| d.owner.as_ref() == owner && d.revision == revision)
                    .map(|d| d.target)
            })
            .ok_or(Error::Stale)?;
        self.views
            .iter()
            .find(|v| v.target == target)
            .ok_or(Error::Stale)
    }

    fn check(&self, view: &View<P>, action: &P::Action) -> Result<()> {
        let Some(Ok(Some(state))) = &view.published else {
            return Err(Error::Stale);
        };
        if view.consumed || P::revision(state) != P::requested(action) {
            return Err(Error::Stale);
        }
        self.policy.check(state, action)
    }

    pub(super) fn submit(&mut self, owner: &str, action: P::Action) -> Result<u64> {
        let view = self.delivered(owner, P::requested(&action))?;
        self.check(view, &action)?;
        let target = view.target;
        if self.pending.is_some() {
            return Err(Error::Busy);
        }
        let ticket = self.id()?;
        let receipt = Arc::new(OnceLock::new());
        let index = match self.receipts.iter().position(|m| m.owner.as_ref() == owner) {
            Some(i) => i,
            None if self.receipts.len() == CLIENTS => return Err(Error::Capacity),
            None => {
                self.receipts.push(Mailbox {
                    owner: owner.into(),
                    tickets: VecDeque::new(),
                });
                self.receipts.len() - 1
            }
        };
        let client = &mut self.receipts[index];
        if client.tickets.len() == HISTORY {
            if client
                .tickets
                .front()
                .is_some_and(|(_, r)| r.get().is_none())
            {
                return Err(Error::Capacity);
            }
            client.tickets.pop_front();
        }
        client.tickets.push_back((ticket, receipt.clone()));
        self.pending = Some(Work {
            target,
            owner: owner.into(),
            ticket,
            input: None,
            partial: None,
            action,
            receipt,
        });
        Ok(ticket)
    }

    pub(super) fn cancel(&mut self, owner: &str, ticket: u64) -> Result<u64> {
        let pending = self
            .pending
            .take_if(|p| p.owner.as_ref() == owner && p.ticket == ticket)
            .ok_or(Error::Stale)?;
        let _ = pending.receipt.set(if pending.partial.is_some() {
            P::UNKNOWN
        } else {
            P::rejected(Error::Stale)
        });
        Ok(ticket)
    }

    pub(super) fn status(&mut self, owner: &str, ticket: u64) -> Result<P::Status> {
        let (_, receipt) = self
            .receipts
            .iter()
            .find(|m| m.owner.as_ref() == owner)
            .ok_or(Error::Stale)?
            .tickets
            .iter()
            .find(|(id, _)| *id == ticket)
            .ok_or(Error::Stale)?;
        Ok(receipt.get().copied().unwrap_or(P::PENDING))
    }

    // Called after publishing the fresh sample, on the dispatch owner.
    pub(super) fn commit(
        &mut self,
        authorize: impl FnOnce(&str, u64) -> Result<()>,
    ) -> Option<Work<P>> {
        let mut pending = self.pending.take()?;
        let Some(index) = self.views.iter().position(|v| v.target == pending.target) else {
            let _ = pending.receipt.set(P::UNKNOWN);
            return None;
        };
        if let Err(error) = self
            .check(&self.views[index], &pending.action)
            .and_then(|_| {
                if pending.partial.is_some() && pending.partial != pending.input {
                    Err(Error::Stale)
                } else {
                    Ok(())
                }
            })
            .and_then(|_| authorize(&pending.owner, self.world))
        {
            let _ = pending.receipt.set(if pending.partial.is_some() {
                P::UNKNOWN
            } else {
                P::rejected(error)
            });
            return None;
        }
        if pending.input.is_some()
            && let Some(rest) = P::split(&mut pending.action)
        {
            self.pending = Some(Work {
                target: pending.target,
                ticket: pending.ticket,
                owner: pending.owner.clone(),
                input: None,
                partial: pending.input,
                action: rest,
                receipt: pending.receipt.clone(),
            });
            pending.receipt = Arc::new(OnceLock::new());
            return Some(pending);
        }
        self.views[index].consumed = true;
        if let Some(Ok(Some(state))) = &self.views[index].published {
            self.policy
                .consume(state, &pending.action, &pending.owner, pending.ticket);
        }
        Some(pending)
    }
}

pub(super) struct Source<P: Page> {
    book: LazyLock<Mutex<Book<P>>>,
    retired: LazyLock<crossbeam_queue::ArrayQueue<String>>,
    sweep: AtomicBool,
    requested: AtomicBool,
    lost: AtomicBool,
    serving: AtomicBool,
}

fn package(owner: &str, world: u64) -> Result<(&str, u64)> {
    let name = if let Some(name) = owner.strip_prefix("native:") {
        name
    } else {
        let (name, scope) = owner
            .strip_prefix("wasm:")
            .and_then(|name| name.rsplit_once(':'))
            .ok_or(Error::Stale)?;
        // Only a session task has no bound world. A world task must
        // still match when the UI thread dispatches its queued action.
        let bound = scope.parse::<u64>().map_err(|_| Error::Stale)?;
        if bound != 0 && bound != world {
            return Err(Error::Stale);
        }
        name
    };
    package_revision(name)
}

fn package_revision(name: &str) -> Result<(&str, u64)> {
    let (id, generation) = name.rsplit_once(':').ok_or(Error::Stale)?;
    Ok((id, generation.parse().map_err(|_| Error::Stale)?))
}

fn world<P: Page>() -> Result<u64> {
    if crate::player::CLOSED.load(Acquire) {
        return Err(Error::Unavailable);
    }
    scope::<P>(LIVE.get().ok_or(Error::Unavailable)?)
}

fn scope<P: Page>(live: &crate::player::storage::Session) -> Result<u64> {
    let generation = live.extension_world();
    // A suspended world also reports zero. Do not mistake it for a menu.
    if !P::NEEDS_WORLD && generation == 0 && !live.owns_world(0) {
        return Err(Error::Busy);
    }
    (!P::NEEDS_WORLD || generation != 0)
        .then_some(generation)
        .ok_or(Error::NoWorld)
}

struct Guard<'a>(&'a AtomicBool);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Release);
    }
}

impl<P: Page> Source<P> {
    pub(super) const fn new() -> Self {
        Self {
            book: LazyLock::new(Default::default),
            retired: LazyLock::new(|| crossbeam_queue::ArrayQueue::new(RETIREMENTS)),
            sweep: AtomicBool::new(false),
            requested: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            serving: AtomicBool::new(false),
        }
    }

    fn with_book<T>(&self, f: impl FnOnce(&mut Book<P>) -> Result<T>) -> Result<T> {
        let mut book = self.book.try_lock().map_err(|_| Error::Busy)?;
        if self.lost.swap(false, AcqRel) {
            let world = book.world;
            book.clear(world);
        }
        if let Some(queue) = LazyLock::get(&self.retired) {
            for _ in 0..RETIREMENTS {
                let Some(owner) = queue.pop() else { break };
                book.retire(&owner);
            }
        }
        if self.sweep.swap(false, AcqRel) {
            // Shutdown/reload publishes the inactive bit or new generation
            // before retire. Workers unregister their leases first as well.
            // A contended registry is not evidence of retirement.
            let mut expired = std::collections::BTreeSet::new();
            for owner in book
                .clients
                .iter()
                .map(|c| c.owner.as_ref())
                .chain(book.receipts.iter().map(|m| m.owner.as_ref()))
                .chain(book.delivered.iter().map(|d| d.owner.as_ref()))
                .chain(book.policy.connection_owner())
            {
                if let Some(name) = owner.strip_prefix("native:") {
                    if let Ok((id, generation)) = package_revision(name)
                        && LIVE.get().is_some_and(|live| {
                            !live.extension_endpoints().iter().any(|ctx| {
                                ctx.id == id
                                    && ctx.active.load(Acquire)
                                    && ctx.generation() == generation
                            })
                        })
                    {
                        expired.insert(owner.to_owned());
                    }
                } else {
                    match super::input_clients::authorize(owner) {
                        Ok(()) => (),
                        Err(Error::Stale) => {
                            expired.insert(owner.to_owned());
                        }
                        Err(_) => self.sweep.store(true, Release),
                    }
                }
            }
            for owner in expired {
                book.retire(&owner);
            }
        }
        let result = f(&mut book);
        self.requested.store(book.active(), Release);
        result
    }

    pub(super) fn requested(&self) -> bool {
        // A final, idle read can race retirement of an attached controller.
        // Even without another reader its connection still needs releasing.
        self.requested.load(Acquire)
            || self.sweep.load(Acquire)
            || self.lost.load(Acquire)
            || LazyLock::get(&self.retired).is_some_and(|q| !q.is_empty())
    }

    pub(super) fn lost(&self) {
        self.lost.store(true, Release);
        let _ = self.with_book(|_| Ok(()));
    }

    pub(super) fn retire(&self, owner: &str, generation: u64) {
        self.retire_client(&format!("native:{owner}:{generation}"));
    }

    pub(super) fn retire_client(&self, key: &str) {
        if LazyLock::get(&self.book).is_none() {
            return;
        }
        if self
            .with_book(|b| {
                b.retire(key);
                Ok(())
            })
            .is_err()
            && self.retired.push(key.to_owned()).is_err()
        {
            self.sweep.store(true, Release);
        }
    }

    fn authorize(&self, owner: &str, world: u64) -> Result<()> {
        let live = LIVE.get().ok_or(Error::Unavailable)?;
        if !owner.starts_with("native:") {
            super::input_clients::authorize(owner)?;
        }
        if owner.starts_with("native:") || owner.starts_with("wasm:") {
            let (id, generation) = package(owner, world)?;
            let ctx = live
                .extension_endpoints()
                .iter()
                .find(|ctx| ctx.id == id)
                .ok_or(Error::Stale)?;
            let _publication = ctx.services.code.try_read().map_err(|_| Error::Busy)?;
            if !ctx.active.load(Acquire) || ctx.generation() != generation {
                return Err(Error::Stale);
            }
        }
        if live.extension_world() != world || !live.owns_world(world) {
            return Err(Error::Stale);
        }
        if self.lost.load(Acquire)
            || crate::player::CLOSED.load(Acquire)
            || !routing::ui_available()
        {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    pub(super) fn access<T>(
        &self,
        owner: &str,
        f: impl FnOnce(&mut Book<P>) -> Result<T>,
    ) -> Result<T> {
        if let Some(name) = owner.strip_prefix("native:") {
            package_revision(name)?;
        }
        self.with_book(|b| {
            if !owner.starts_with("native:") {
                super::input_clients::authorize(owner)?;
            }
            let world = world::<P>()?;
            if owner.starts_with("wasm:") {
                package(owner, world)?;
            }
            if b.world != world {
                b.clear(world);
            }
            f(b)
        })
    }

    pub(super) fn read(&self, owner: &str) -> Result<Option<P::State>> {
        self.access(owner, |b| b.read(owner))
            .map(|row| row.as_deref().cloned())
    }
    pub(super) fn watch(&self, owner: &str) -> Result<u64> {
        self.access(owner, |b| b.watch(owner))
    }
    pub(super) fn next(&self, owner: &str, key: u64) -> Result<Option<P::State>> {
        self.access(owner, |b| b.next(owner, key))
            .map(|row| row.as_deref().cloned())
    }
    pub(super) fn stop(&self, owner: &str, key: u64) -> Result<u64> {
        self.access(owner, |b| b.stop(owner, key))
    }
    pub(super) fn submit(&self, owner: &str, action: P::Action) -> Result<u64> {
        self.access(owner, |b| b.submit(owner, action))
    }
    pub(super) fn status(&self, owner: &str, ticket: u64) -> Result<P::Status> {
        self.access(owner, |b| b.status(owner, ticket))
    }
    pub(super) fn cancel(&self, owner: &str, ticket: u64) -> Result<u64> {
        self.access(owner, |b| b.cancel(owner, ticket))
    }

    /// No engine pointers cross this boundary. Only a request sampled
    /// by the UI thread can be committed at an empty SDL queue.
    pub(super) fn input(&self, accept: impl FnOnce(&P::Action) -> Result<()>) -> Option<Work<P>> {
        // The UI producer can be sampling continuously during gameplay.
        // Consume only a completed authorization, under the book lock.
        // An in-progress sample has no authority to arm a different ticket.
        if !self.requested() {
            return None;
        }
        self.with_book(|b| {
            let Some(Work {
                input: Some(epochs),
                action,
                ..
            }) = &b.pending
            else {
                return Ok(None);
            };
            let epochs = *epochs;
            let accepted = accept(action);
            Ok(b.commit(|owner, world| {
                accepted?;
                if P::input_epochs() != Some(epochs) {
                    return Err(Error::Stale);
                }
                self.authorize(owner, world)
            }))
        })
        .ok()
        .flatten()
    }

    pub(super) fn serve(&self, pred: usize, session: &image::Session) {
        if !self.requested() || self.serving.swap(true, AcqRel) {
            return;
        }
        let _guard = Guard(&self.serving);
        let Ok(generation) = world::<P>() else { return };
        let Ok((mut targets, candidate, serial)) = self.with_book(|b| {
            if b.world != generation {
                b.clear(generation);
                return Err(Error::Stale);
            }
            Ok((
                b.targets(),
                b.pending.as_ref().map(|w| (w.target, w.ticket)),
                b.serial,
            ))
        }) else {
            return;
        };
        // A setter can synchronously invalidate the entire tree. Sample its
        // target last and leave the callback immediately after dispatch.
        if let Some((key, _)) = candidate
            && let Some(index) = targets.iter().position(|t| *t == key)
        {
            let last = targets.len() - 1;
            targets.swap(index, last);
        }
        // SAFETY: only routing's authenticated post-predicate callback enters here.
        let ui = unsafe {
            Ui::locked(
                pred,
                session.base,
                session.image.name == "bg3.exe",
                generation,
            )
        };
        for target in targets {
            let input = P::input_epochs();
            let sample = ui
                .as_ref()
                .map_err(|e| *e)
                .and_then(|ui| P::sample(ui, target));
            if input.is_some() && matches!(sample, Ok(None)) {
                continue;
            }
            let Ok(Some(work)) = self.with_book(|b| {
                if world::<P>()? != generation || b.world != generation || !routing::ui_available()
                {
                    return Err(Error::Stale);
                }
                // A reset or eviction during sampling can recreate the
                // same key, including () for an unkeyed source.
                if !b
                    .views
                    .iter()
                    .any(|v| v.target == target && v.created <= serial)
                {
                    return Ok(None);
                }
                b.target = target;
                b.publish(&sample);
                let Some(work) = &mut b.pending else {
                    return Ok(None);
                };
                if candidate != Some((target, work.ticket)) {
                    return Ok(None);
                }
                if let Some(epochs) = input {
                    work.input.get_or_insert(epochs);
                    return Ok(None);
                }
                Ok(b.commit(|owner, world| self.authorize(owner, world)))
            }) else {
                continue;
            };
            let outcome = match (&ui, &sample) {
                (Ok(ui), Ok(Some(fresh))) => {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        P::dispatch(ui, fresh, work.action)
                    }))
                    .map_or(P::UNKNOWN, |result| match result {
                        Ok(()) => P::DISPATCHED,
                        Err(Error::OutcomeUnknown) => P::UNKNOWN,
                        Err(error) => P::rejected(error),
                    })
                }
                _ => P::UNKNOWN,
            };
            let _ = work.receipt.set(outcome);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::{
        inapi::{
            creation_api::Policy as Creation, dialogue_api::Policy as Dialogue, input_clients, ui,
        },
        storage::{Role, Session},
    };
    use gatekit_sdk::{CAN_SAVE, CAN_WORLD, inapi::UiKey};

    #[test]
    fn scale_regression_churn() {
        let mut b = Book::<Creation>::default();
        for id in 1..=2 * CLIENTS {
            let name = format!("native:test/{id}:1");
            let reader = b
                .watch(&name)
                .unwrap_or_else(|e| panic!("owner {id}: {e:?}"));
            b.stop(&name, reader).unwrap();
            assert_eq!(b.read(&name), Err(Error::Busy));
            b.publish(&Ok(None));
            assert_eq!(b.read(&name), Ok(None));
            assert!(b.clients.is_empty());
            assert!(!b.active());
        }
    }

    #[test]
    fn scale_regression_distinct_targets() {
        let mut b = Book::<ui::property::Policy>::default();
        let key = |id| {
            Some(UiKey {
                generation: 1,
                id,
                player: 0,
            })
        };
        let mut readers = Vec::new();
        for id in 1..=TARGETS {
            b.bind(key(id as u64)).unwrap();
            readers.push(b.watch("one").unwrap());
        }
        assert_eq!(b.targets().len(), TARGETS);
        assert_eq!(b.bind(key(100)), Err(Error::Capacity));
        b.stop("one", readers[0]).unwrap();
        b.bind(key(100)).unwrap();
        let fresh = b.watch("one").unwrap();
        for target in b.targets() {
            b.bind(target).unwrap();
            b.publish(&Err(Error::Unavailable));
        }
        assert_eq!(b.next("one", readers[0]), Err(Error::Stale));
        for reader in readers.into_iter().skip(1).chain([fresh]) {
            assert_eq!(b.next("one", reader), Err(Error::Unavailable));
        }
    }

    #[test]
    fn scale_regression_retire_under_contention() {
        let source = Source::<ui::keyboard::Policy>::new();
        let survivor = "tools:770000";
        input_clients::input_register(survivor).unwrap();
        let mut watches = Vec::new();
        let reader = source
            .with_book(|b| {
                let reader = b.watch(survivor)?;
                for id in 1..=100 {
                    let owner = format!("tools:{}", 770000 + id);
                    input_clients::input_register(&owner)?;
                    let key = b.watch(&owner)?;
                    watches.push(b.wait(&owner, Some(key), None, |_| vec![])?);
                    input_clients::input_retire(&owner);
                    source.retire_client(&owner);
                }
                Ok(reader)
            })
            .unwrap();
        source
            .with_book(|b| {
                assert_eq!(b.clients.len(), 1);
                assert!(
                    watches
                        .iter_mut()
                        .all(|w| w.take() == Some(Err(Error::Stale)))
                );
                b.publish(&Err(Error::Unavailable));
                assert_eq!(b.next(survivor, reader), Err(Error::Unavailable));
                b.stop(survivor, reader)?;
                Ok(())
            })
            .unwrap();
        input_clients::input_retire(survivor);
        assert!(!source.requested());
    }

    #[test]
    fn reader_budget_is_reusable_without_retiring_any_package() {
        let mut b = Book::<Creation>::default();
        let mut readers = Vec::new();
        for id in 0..CLIENTS {
            let name = format!("native:example/{id}:1");
            readers.push((b.watch(&name).unwrap(), name));
        }
        assert_eq!(b.watch("extra"), Err(Error::Capacity));
        assert_eq!(b.targets(), [()]);
        b.publish(&Ok(None));
        for (reader, name) in readers {
            assert_eq!(b.next(&name, reader), Ok(None));
            b.stop(&name, reader).unwrap();
        }
        assert!(b.clients.is_empty());
        assert!(b.watch("extra").is_ok());
    }

    #[test]
    fn only_session_input_accepts_a_new_world_for_the_same_package_generation() {
        let id = Ok(("example/input", 7));
        assert_eq!(package("native:example/input:7", 4), id);
        assert_eq!(package("wasm:example/input:7:0", 0), id);
        assert_eq!(package("wasm:example/input:7:0", 4), id);
        assert_eq!(package("wasm:example/input:7:4", 4), id);
        assert_eq!(package("wasm:example/input:7:4", 5), Err(Error::Stale));
        assert_eq!(package("wasm:example/input:7:4", 0), Err(Error::Stale));
        assert_eq!(package("wasm:example/input:7", 0), Err(Error::Stale));
    }

    #[test]
    fn keyboard_waiters_do_not_follow_a_world_change() {
        use crate::player::inapi::ui::keyboard::Policy;
        let mut book = Book::<Policy>::default();
        let owner = "wasm:example/input:1:0";
        let mut read = book.wait(owner, None, None, |_| vec![]).unwrap();
        assert!(book.active());
        book.publish(&Err(Error::Unavailable));
        assert_eq!(read.take(), Some(Err(Error::Unavailable)));
        assert!(!book.active());
        let reader = book.watch(owner).unwrap();
        let mut pending = book.wait(owner, Some(reader), None, |_| vec![]).unwrap();
        book.clear(1);
        assert_eq!(pending.take(), Some(Err(Error::Stale)));
        assert_eq!(read.take(), None);
        assert!(!book.active());
    }

    #[test]
    fn interrupted_text_does_not_retarget_or_report_a_clean_rejection() {
        use crate::player::inapi::ui::focus::{Action, Policy};
        use gatekit_sdk::inapi::{UiDispatch, UiFocus, UiKey};
        let owner = "native:example/input:1";
        let row = UiFocus {
            key: UiKey {
                generation: 3,
                id: 1,
                player: 0,
            },
            world: 1,
            player: 1,
            actor: [1; 16],
            session: 2,
            device: 3,
            revision: 5,
            focused: true,
        };
        let text = "Яркая звезда над крепостью";
        let mut chunk = (row, Action::Text("я".repeat(64)));
        let mut lengths = Vec::new();
        loop {
            let rest = Policy::split(&mut chunk);
            let Action::Text(part) = chunk.1 else {
                panic!()
            };
            lengths.push(part.len());
            let Some(next) = rest else { break };
            chunk = next;
        }
        assert_eq!(lengths, [30, 30, 30, 30, 8]);
        for cancel in [true, false] {
            let mut b = Book::<Policy>::default();
            b.select(owner).unwrap().delivered = Some(5);
            b.views[0].published = Some(Ok(Some(Arc::new(row))));
            let ticket = b.submit(owner, (row, Action::Text(text.into()))).unwrap();
            b.pending.as_mut().unwrap().input = Some([2, 3]);
            let prefix = b.commit(|_, _| Ok(())).unwrap();
            let Action::Text(prefix) = prefix.action.1 else {
                panic!()
            };
            let remaining = b.pending.as_ref().unwrap();
            let Action::Text(suffix) = &remaining.action.1 else {
                panic!()
            };
            assert_eq!(prefix.len(), 31);
            assert_eq!(format!("{prefix}{suffix}"), text);
            assert!(remaining.input.is_none());
            assert_eq!(b.status(owner, ticket), Ok(UiDispatch::Pending));
            if cancel {
                assert_eq!(b.cancel(owner, ticket), Ok(ticket));
            } else {
                b.pending.as_mut().unwrap().input = Some([2, 4]);
                assert!(b.commit(|_, _| panic!()).is_none());
            }
            assert_eq!(b.status(owner, ticket), Ok(UiDispatch::Unknown));
            assert!(b.pending.is_none());
        }
    }

    #[test]
    fn a_tap_waits_for_ui_validation_and_expires_on_intervening_input() {
        use crate::player::inapi::ui::focus::Action;
        use crate::player::inapi::ui::focus::Policy;
        use gatekit_sdk::inapi::{UiDispatch, UiFocus, UiKey};

        let owner = "native:example/page:1";
        let source = Source::<Policy>::new();
        let row = UiFocus {
            key: UiKey {
                generation: 3,
                id: 1,
                player: 0,
            },
            world: 2,
            player: 1,
            actor: [1; 16],
            session: 9,
            device: 4,
            revision: 2,
            focused: true,
        };
        let ticket = source
            .with_book(|b| {
                b.select(owner)?.delivered = Some(row.revision);
                b.views[0].published = Some(Ok(Some(Arc::new(row))));
                b.submit(owner, (row, Action::Escape))
            })
            .unwrap();
        assert!(source.input(|_| panic!()).is_none());
        source
            .with_book(|b| {
                assert_eq!(b.status(owner, ticket), Ok(UiDispatch::Pending));
                let [tree, input] = Policy::input_epochs().unwrap();
                b.pending.as_mut().unwrap().input = Some([tree, input.wrapping_sub(1)]);
                Ok(())
            })
            .unwrap();
        // A subsequent UI sample can overlap every empty poll. The last
        // completed authorization must still be checked and consumed.
        source.serving.store(true, Release);
        assert!(source.input(|_| Ok(())).is_none());
        assert_eq!(
            source.with_book(|b| b.status(owner, ticket)),
            Ok(UiDispatch::Rejected(Error::Stale))
        );
        assert!(!source.requested());
    }

    #[test]
    fn editor_accepts_no_world_but_not_a_suspended_world() -> std::io::Result<()> {
        let session = Session::new(vec![], CAN_WORLD | CAN_SAVE);
        assert_eq!(scope::<Creation>(&session), Ok(0));
        assert_eq!(scope::<Dialogue>(&session), Err(Error::NoWorld));
        session.enter(1, Role::Host, None, vec![])?;
        assert_eq!(scope::<Creation>(&session), Ok(1));
        assert_eq!(scope::<Dialogue>(&session), Ok(1));
        session.prepare_save(1, 1)?;
        assert_eq!(scope::<Creation>(&session), Err(Error::Busy));
        assert_eq!(scope::<Dialogue>(&session), Err(Error::NoWorld));
        session.finish_save(1, 1, false)?;
        assert_eq!(scope::<Creation>(&session), Ok(1));
        session.leave(1)?;
        assert_eq!(scope::<Creation>(&session), Ok(0));
        Ok(())
    }

    #[test]
    fn deferred_retirement_wakes_even_an_idle_source() {
        let source = Source::<Creation>::new();
        source
            .with_book(|_| {
                source.retire_client("tools:23");
                Ok(())
            })
            .unwrap();
        assert!(source.requested());
        source.with_book(|_| Ok(())).unwrap();
        assert!(!source.requested());
    }

    #[test]
    fn retirement_during_a_read_discards_only_the_retired_generation() {
        let source = Source::<Creation>::new();
        let first = "native:example/page:1";
        let next = "native:example/page:2";
        let (old, new) = source
            .with_book(|b| {
                let keys = (b.watch(first)?, b.watch(next)?);
                source.retire("example/page", 1);
                Ok(keys)
            })
            .unwrap();
        source
            .with_book(|b| {
                assert_eq!(b.next(first, old), Err(Error::Stale));
                assert_eq!(b.next(next, new), Err(Error::Busy));
                source.lost();
                Ok(())
            })
            .unwrap();
        assert_eq!(source.with_book(|b| b.next(next, new)), Err(Error::Stale));
        assert!(!source.requested());
    }
}
