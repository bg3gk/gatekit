//! Host-owned registration of cooperative native adapters. The driver
//! coordinates ownership. Only the selected adapter knows the actual slot.
use super::{CALL, Context, Plan, context, input, message, sdk};
use crate::contracts::{
    Access, Activation, Binding, Driver, Failure, Instance, Location, Owner, Registry,
};
use sdk::bindings::{self as abi, Adapter, Declaration, Observation, Observer};
mod fields;
pub(super) use fields::dispatch as field_request;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    io,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

const QUEUE_LIMIT: usize = 1024;
static LIVE: OnceLock<Arc<Hub>> = OnceLock::new();

#[derive(Clone)]
struct Claim {
    key: u64,
    alias: String,
    binding: Binding,
    adapter: Adapter,
    observer: Option<Observer>,
    instance: abi::Instance,
}

impl Claim {
    // SAFETY: The caller provides a complete declaration with both text
    // buffers valid for this synchronous call. Only owned data is retained.
    unsafe fn read(d: &Declaration) -> Option<Self> {
        if d.size != size_of::<Declaration>() as u32 || d.key == 0 || d.exclusive > 1 {
            return None;
        }
        let text = |data, len| {
            let value = unsafe { input(data, len) }?;
            (!value.is_empty() && len <= 256 && !value.chars().any(char::is_control))
                .then(|| value.to_owned())
        };
        let instance = d.instance;
        let location = if d.storage == 0 && instance == abi::Instance::default() {
            Location::Module {
                image_sha256: d.image,
                module_sha256: d.module,
            }
        } else if d.storage != 0 && d.image == [0; 32] && d.module == [0; 32] {
            Location::Component {
                storage: d.storage,
                instance: Instance {
                    world: instance.world,
                    entity: instance.entity,
                    model: instance.model,
                    skeleton: instance.skeleton,
                    generation: instance.generation,
                },
            }
        } else {
            return None;
        };
        Some(Self {
            key: d.key,
            alias: text(d.alias, d.alias_len)?,
            binding: Binding {
                location,
                offset: d.offset,
                length: d.length,
                representation: text(d.representation, d.representation_len)?,
                access: if d.exclusive == 0 {
                    Access::Observe
                } else {
                    Access::Exclusive
                },
            },
            adapter: d.adapter?,
            observer: d.observer,
            instance,
        })
    }
}

#[derive(Clone)]
struct Member {
    owner: Owner,
    revision: u64,
    claims: Vec<Claim>,
    generations: BTreeMap<u64, u64>,
}

impl Member {
    fn prepare(
        prior: Option<&Self>,
        name: &str,
        revision: u64,
        claims: Vec<Claim>,
    ) -> io::Result<Self> {
        if prior.map_or(0, |p| p.revision) != revision || claims.len() > abi::LIMIT {
            return Err(io::Error::other(
                "Stale binding revision or too many claims",
            ));
        }
        let mut keys = BTreeSet::new();
        let mut generations = prior.map(|p| p.generations.clone()).unwrap_or_default();
        for claim in &claims {
            if !keys.insert(claim.key) {
                return Err(io::Error::other("Duplicate binding key"));
            }
            let generation = claim.instance.generation;
            let retained = prior.is_some_and(|member| {
                member.claims.iter().any(|old| {
                    old.key == claim.key
                        && old.binding == claim.binding
                        && std::ptr::fn_addr_eq(old.adapter, claim.adapter)
                })
            });
            if let Some(&last) = generations.get(&claim.key)
                && !retained
                && (last == 0 || generation <= last)
            {
                return Err(io::Error::other("Stale binding generation"));
            }
            generations.insert(claim.key, generation);
        }
        if generations.len() > abi::LIMIT {
            return Err(io::Error::other("Too many independent binding keys"));
        }
        Ok(Self {
            owner: Owner {
                package: name.into(),
                generation: 0,
            },
            revision: revision
                .checked_add(1)
                .ok_or_else(|| io::Error::other("Binding revision exhausted"))?,
            claims,
            generations,
        })
    }
}

#[derive(Clone)]
struct Source {
    name: String,
    key: u64,
    adapter: Adapter,
    generation: u64,
}

impl Source {
    fn change(&self, attach: bool) -> Result<(), Failure> {
        let invoke = |action| unsafe { (self.adapter)(self.key, self.generation, action) };
        let detail = |what| format!("{} binding {} {what}", self.name, self.key);
        let (change, check) = if attach {
            (abi::ATTACH, abi::VERIFY)
        } else {
            (abi::DETACH, abi::VERIFY_GONE)
        };
        match invoke(change) {
            abi::OK if invoke(check) == abi::OK => Ok(()),
            abi::REJECTED => Err(Failure::Rejected(detail("declined a change"))),
            changed => {
                // An initial attachment can fail its postcondition after
                // mutation. Ask the same adapter to undo only its own work.
                if attach
                    && invoke(abi::DETACH) == abi::OK
                    && invoke(abi::VERIFY_GONE) == abi::OK
                    && changed == abi::OK
                {
                    return Err(Failure::Rejected(detail(
                        "failed verification and was removed",
                    )));
                }
                Err(Failure::Uncertain(detail(
                    "could not verify ownership or restoration",
                )))
            }
        }
    }
}

type Sources = BTreeMap<Binding, Source>;

fn select(members: &[Member]) -> Sources {
    let mut sources = Sources::new();
    for member in members {
        for claim in &member.claims {
            sources
                .entry(claim.binding.clone())
                .or_insert_with(|| Source {
                    name: member.owner.package.clone(),
                    key: claim.key,
                    adapter: claim.adapter,
                    generation: claim.instance.generation,
                });
        }
    }
    sources
}

struct Transfer<'a> {
    old: &'a Sources,
    next: &'a Sources,
}

impl Driver for Transfer<'_> {
    fn retain(&self, point: &Binding, _: bool) -> bool {
        let a = &self.old[point];
        let b = &self.next[point];
        a.name == b.name && a.key == b.key && std::ptr::fn_addr_eq(a.adapter, b.adapter)
    }

    fn verify(&self, point: &Binding) -> Result<(), Failure> {
        let source = &self.old[point];
        if unsafe { (source.adapter)(source.key, source.generation, abi::VERIFY) } == abi::OK {
            Ok(())
        } else {
            Err(Failure::Uncertain(format!(
                "{} binding {} no longer confirms ownership",
                source.name, source.key
            )))
        }
    }

    fn change(&mut self, point: &Binding, attach: bool) -> Result<(), Failure> {
        let sources = if attach { self.next } else { self.old };
        sources[point].change(attach)
    }

    fn rollback(&mut self, point: &Binding, restore: bool) -> Result<(), Failure> {
        let sources = if restore { self.old } else { self.next };
        sources[point].change(restore)
    }
}

struct Notice {
    source: u64,
    target: u64,
    callback: Observer,
    value: Observation,
}

struct Runtime {
    registry: Registry,
    members: Vec<Member>,
    sources: Sources,
    queue: Vec<Notice>,
}

impl Runtime {
    fn update(
        &mut self,
        name: &str,
        version: &str,
        revision: u64,
        claims: Vec<Claim>,
    ) -> io::Result<u64> {
        let mut members = self.members.clone();
        let index = members
            .iter()
            .position(|m| m.owner.package == name)
            .unwrap_or(members.len());
        let member = Member::prepare(members.get(index), name, revision, claims)?;
        let next = member.revision;
        let mut activation = Activation::new(name, version, Default::default());
        for claim in &member.claims {
            activation.reserve(&claim.alias, claim.binding.clone());
        }
        if let Some(slot) = members.get_mut(index) {
            *slot = member;
        } else {
            members.push(member);
        }
        let sources = select(&members);
        let mut driver = Transfer {
            old: &self.sources,
            next: &sources,
        };
        let owner = if let Some(previous) = self.members.get(index) {
            self.registry
                .replace(&previous.owner, activation, &mut driver)
        } else {
            self.registry.activate(activation, &mut driver)
        }
        .map_err(io::Error::other)?;
        if let Some(previous) = self.members.get(index) {
            let generation = previous.owner.generation;
            self.queue
                .retain(|item| item.source != generation && item.target != generation);
        }
        members[index].owner = owner;
        self.sources = sources;
        self.members = members;
        Ok(next)
    }

    fn notify(
        &mut self,
        name: &str,
        key: u64,
        revision: u64,
        phase: u32,
        epoch: u64,
    ) -> Option<()> {
        if phase == 0 || epoch == 0 || self.registry.restart_required().is_some() {
            return None;
        }
        let sender = self
            .members
            .iter()
            .find(|m| m.owner.package == name && m.revision == revision)?;
        let binding = &sender.claims.iter().find(|c| c.key == key)?.binding;
        let source = self.sources.get(binding)?;
        if source.name != name || source.key != key {
            return None;
        }
        let start = self.queue.len();
        for member in &self.members {
            for claim in &member.claims {
                if claim.binding == *binding
                    && let Some(callback) = claim.observer
                {
                    if self.queue.len() == QUEUE_LIMIT {
                        self.queue.truncate(start);
                        return None;
                    }
                    self.queue.push(Notice {
                        source: sender.owner.generation,
                        target: member.owner.generation,
                        callback,
                        value: Observation {
                            size: size_of::<Observation>() as u32,
                            phase,
                            key: claim.key,
                            revision: member.revision,
                            epoch,
                            instance: claim.instance,
                        },
                    });
                }
            }
        }
        Some(())
    }

    fn shutdown(self) -> io::Result<()> {
        // Dynamic claims first. A failed detach never authorizes a restore
        // on another generation and never prevents independent cleanup.
        let mut errors = Vec::new();
        for source in self.sources.values().rev() {
            if let Err(e) = source.change(false) {
                errors.push(format!("{e:?}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(errors.join(". ")))
        }
    }
}

/// A transition temporarily owns the entire roster. Reentry fails without
/// waiting. No mutex is held over an adapter call or observer callback.
pub(super) struct Hub {
    pub(super) image: [u8; 32],
    slot: Mutex<Option<Runtime>>,
    fields: Mutex<fields::Book>,
    closed: AtomicBool,
    queued: AtomicBool,
}

#[cfg(test)]
impl Default for Hub {
    fn default() -> Self {
        Self::new([0; 32])
    }
}

impl Hub {
    fn new(image: [u8; 32]) -> Self {
        Self {
            image,
            fields: Mutex::default(),
            slot: Mutex::new(Some(Runtime {
                registry: Registry::new(image),
                members: vec![],
                sources: Sources::new(),
                queue: vec![],
            })),
            closed: AtomicBool::new(false),
            queued: AtomicBool::new(false),
        }
    }

    pub(super) fn for_plan(plan: &Plan) -> io::Result<Arc<Self>> {
        // Plan::read independently verified the renderer digest and held
        // the launch route. Reuse its exact approved identity here.
        let name = plan
            .exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let binaries = gatekit_session::media::stock_images();
        let hex = match binaries.get(name) {
            Some(known) => known.clone(),
            None => gatekit_session::digest(&plan.exe)?,
        };
        let mut image = [0; 32];
        for (byte, pair) in image.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).map_err(io::Error::other)?, 16)
                .map_err(io::Error::other)?;
        }
        Ok(Arc::new(Self::new(image)))
    }

    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, Option<Runtime>>> {
        self.slot
            .lock()
            .map_err(|_| io::Error::other("Binding registry unavailable"))
    }

    fn transition<T>(&self, task: impl FnOnce(&mut Runtime) -> io::Result<T>) -> io::Result<T> {
        let mut runtime = self
            .lock()?
            .take()
            .ok_or_else(|| io::Error::other("Binding transition in progress"))?;
        let result = task(&mut runtime);
        let mut slot = self.lock()?;
        if self.closed.load(Ordering::Acquire) {
            drop(slot);
            runtime.shutdown()?;
            return Err(io::Error::other("Binding registry closed"));
        }
        self.queued
            .store(!runtime.queue.is_empty(), Ordering::Release);
        *slot = Some(runtime);
        result
    }

    pub(super) fn register(&self, name: &str, declarations: &[abi::Binding<'_>]) -> io::Result<()> {
        let claims = declarations
            .iter()
            .map(|d| unsafe { Claim::read(d.declaration()) })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| io::Error::other("Invalid native binding"))?;
        self.update(name, env!("CARGO_PKG_VERSION"), 0, claims)
            .map(drop)
    }

    fn close(&self) -> io::Result<()> {
        let mut slot = self.lock()?;
        self.closed.store(true, Ordering::Release);
        let runtime = slot.take();
        drop(slot);
        if let Ok(mut fields) = self.fields.lock() {
            *fields = fields::Book::default();
        }
        if let Some(runtime) = runtime {
            runtime.shutdown()?;
        }
        Ok(())
    }

    fn drain(&self) {
        if self.queued.load(Ordering::Acquire) {
            let _ = self.transition(|runtime| {
                if runtime.registry.restart_required().is_none() {
                    for event in runtime.queue.drain(..) {
                        if self.closed.load(Ordering::Acquire) {
                            break;
                        }
                        unsafe { (event.callback)(&event.value) };
                    }
                } else {
                    runtime.queue.clear();
                }
                Ok(())
            });
        }
    }
}

pub(super) struct Startup {
    pub(super) hub: Arc<Hub>,
    pub(super) plugins: Vec<&'static Context>,
}
impl Startup {
    pub(super) fn new(hub: Arc<Hub>) -> Self {
        Self {
            hub,
            plugins: vec![],
        }
    }

    pub(super) fn publish(&self) -> io::Result<()> {
        LIVE.set(self.hub.clone())
            .map_err(|_| io::Error::other("Duplicate binding session"))
    }
}
impl Drop for Startup {
    fn drop(&mut self) {
        if LIVE.get().is_some_and(|live| Arc::ptr_eq(live, &self.hub)) {
            return;
        }
        if let Err(error) = self.hub.close()
            && let Some(Some(plan)) = super::LAUNCH.get()
        {
            message(&plan.state, &format!("Binding rollback failed. {error}"));
        }
        // A later startup error can prevent READY for an entire group.
        // All adapter callbacks must finish before package cleanup starts.
        for ctx in self.plugins.iter().rev() {
            ctx.cancel_startup();
        }
    }
}

pub(super) fn drain() {
    if let Some(hub) = LIVE.get() {
        hub.drain();
    }
}

/// An image provider registered at startup has a single fixed revision.
/// Only enqueue copied notices. Never call package code on the producer.
pub(super) fn notify_module(name: &str, key: u64, phase: u32, epoch: u64) -> bool {
    if let Some(hub) = LIVE.get()
        && let Ok(mut slot) = hub.slot.try_lock()
        && let Some(runtime) = slot.as_mut()
        && runtime.notify(name, key, 1, phase, epoch).is_some()
    {
        hub.queued
            .store(!runtime.queue.is_empty(), Ordering::Release);
        return true;
    }
    false
}

pub(super) fn shutdown() {
    if let Some(hub) = LIVE.get()
        && let Err(error) = hub.close()
        && let Some(Some(plan)) = super::LAUNCH.get()
    {
        message(&plan.state, &format!("Binding cleanup failed. {error}"));
    }
}

pub(super) struct Staging {
    version: String,
    prepared: Mutex<Option<Vec<Claim>>>,
}

impl Staging {
    pub(super) fn new(version: String) -> Self {
        Self {
            version,
            prepared: Mutex::default(),
        }
    }
}

pub(super) fn commit(ctx: &Context) -> io::Result<()> {
    if let Some(stage) = &ctx.bindings {
        let claims = stage
            .prepared
            .lock()
            .map_err(|_| io::Error::other("Binding preparation failed"))?
            .take();
        if let Some(claims) = claims {
            ctx.services
                .bindings
                .update(&ctx.id, &stage.version, 0, claims)?;
        }
    }
    Ok(())
}

pub(super) unsafe extern "C" fn replace(
    raw: *mut c_void,
    expected: u64,
    items: *const Declaration,
    length: usize,
) -> u64 {
    let Some(ctx) = (unsafe { context(raw) }) else {
        return 0;
    };
    let Some(stage) = &ctx.bindings else { return 0 };
    if length > abi::LIMIT || (length != 0 && (items.is_null() || !items.is_aligned())) {
        return 0;
    }
    let items = if length == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(items, length) }
    };
    let Some(claims) = items
        .iter()
        .map(|d| unsafe { Claim::read(d) })
        .collect::<Option<Vec<_>>>()
    else {
        return 0;
    };
    if expected == 0 {
        if CALL.get() == (std::ptr::from_ref(ctx), 0, 0)
            && let Ok(mut prepared) = stage.prepared.lock()
            && prepared.is_none()
        {
            *prepared = Some(claims);
            return 1;
        }
        return 0;
    }
    let result = ctx
        .services
        .bindings
        .update(&ctx.id, &stage.version, expected, claims);
    result.unwrap_or_else(|error| {
        message(&ctx.home, &error.to_string());
        0
    })
}

pub(super) unsafe extern "C" fn notify(
    raw: *mut c_void,
    key: u64,
    revision: u64,
    phase: u32,
    epoch: u64,
) -> i32 {
    let Some(ctx) = (unsafe { context(raw) }) else {
        return abi::REJECTED;
    };
    let hub = &ctx.services.bindings;
    if ctx.bindings.is_some()
        && let Ok(mut slot) = hub.lock()
        && let Some(runtime) = slot.as_mut()
        && runtime
            .notify(&ctx.id, key, revision, phase, epoch)
            .is_some()
    {
        hub.queued
            .store(!runtime.queue.is_empty(), Ordering::Release);
        return abi::OK;
    }
    abi::REJECTED
}

#[cfg(test)]
mod packages;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const IMAGE: [u8; 32] = [93; 32];
    const PRIMARY: &str = "example/primary";
    const SECONDARY: &str = "example/secondary";
    #[derive(Default)]
    struct Proof {
        attached: BTreeSet<(u64, u64)>,
        changed: Vec<(u64, u64, u32)>,
        received: Vec<(u64, u64, u64)>,
        fail: Option<(u64, u32)>,
    }
    thread_local! { static PROOF: RefCell<Proof> = RefCell::default(); }

    unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
        PROOF.with_borrow_mut(|proof| {
            proof.changed.push((key, generation, action));
            if proof.fail == Some((key, action)) {
                return abi::REJECTED;
            }
            let target = (key, generation);
            let ok = match action {
                abi::ATTACH => proof.attached.insert(target),
                abi::DETACH => proof.attached.remove(&target),
                abi::VERIFY => proof.attached.contains(&target),
                abi::VERIFY_GONE => !proof.attached.contains(&target),
                _ => false,
            };
            if ok { abi::OK } else { abi::UNCERTAIN }
        })
    }

    unsafe extern "C" fn observer(event: *const Observation) {
        let event = unsafe { &*event };
        PROOF.with_borrow_mut(|p| {
            p.received
                .push((event.key, event.epoch, event.instance.generation))
        });
    }

    fn module(key: u64, offset: u32) -> abi::Binding<'static> {
        abi::Binding::module(key, "client", IMAGE, offset, 8, "client-update", adapter)
    }

    fn component(generation: u64) -> abi::Binding<'static> {
        abi::Binding::component(
            3,
            "update",
            103,
            abi::Instance {
                world: 4,
                generation,
                ..Default::default()
            },
            16,
            8,
            "system-update",
            adapter,
        )
        .observe(observer)
    }

    fn replace(hub: &Hub, revision: u64, bindings: &[abi::Binding<'_>]) -> io::Result<u64> {
        let claims = bindings
            .iter()
            .map(|d| unsafe { Claim::read(d.declaration()) }.unwrap())
            .collect();
        hub.update(PRIMARY, "1.0.0", revision, claims)
    }

    #[test]
    fn shared_point_attaches_once_and_transfers_to_an_independent_observer() -> io::Result<()> {
        PROOF.replace(Proof::default());
        let hub = Hub::new(IMAGE);
        hub.register(PRIMARY, &[module(1, 8)])?;
        hub.register(SECONDARY, &[module(2, 8).observe(observer)])?;
        assert!(
            hub.register("example/conflict", &[module(3, 12).exclusive()])
                .is_err()
        );
        assert!(
            hub.register("example/writer", &[module(4, 8).exclusive()])
                .is_err()
        );
        hub.transition(|runtime| {
            assert_eq!(runtime.registry.bindings().count(), 1);
            assert_eq!(runtime.registry.bindings().next().unwrap().1.len(), 2);
            assert_eq!(runtime.notify(SECONDARY, 2, 1, 1, 1), None);
            assert_eq!(runtime.notify(PRIMARY, 1, 1, 1, 10), Some(()));
            assert!(hub.transition(|_| Ok(())).is_err());
            Ok(())
        })?;
        PROOF.with_borrow(|p| {
            assert!(p.received.is_empty());
            assert_eq!(p.attached, BTreeSet::from([(1, 0)]));
        });
        hub.drain();
        PROOF.with_borrow(|p| assert_eq!(p.received, [(2, 10, 0)]));
        assert_eq!(replace(&hub, 1, &[])?, 2);
        PROOF.with_borrow(|p| assert_eq!(p.attached, BTreeSet::from([(2, 0)])));
        hub.close()?;
        hub.close()?;
        PROOF.with_borrow(|p| assert!(p.attached.is_empty()));
        Ok(())
    }

    #[test]
    fn a_shared_adapter_must_still_own_the_slot_before_accepting_observers() -> io::Result<()> {
        PROOF.replace(Proof::default());
        let hub = Hub::new(IMAGE);
        hub.register(PRIMARY, &[module(1, 8)])?;
        PROOF.with_borrow_mut(|p| p.fail = Some((1, abi::VERIFY)));
        assert!(
            hub.register(SECONDARY, &[module(2, 8).observe(observer)])
                .is_err()
        );
        hub.transition(|runtime| {
            assert!(runtime.registry.restart_required().is_some());
            assert_eq!(runtime.notify(PRIMARY, 1, 1, 1, 10), None);
            Ok(())
        })?;
        hub.close()
    }

    #[test]
    fn rejected_registration_removes_every_prepared_slot_before_publication() -> io::Result<()> {
        PROOF.replace(Proof {
            fail: Some((2, abi::VERIFY)),
            ..Default::default()
        });
        let hub = Hub::new(IMAGE);
        assert!(
            hub.register(PRIMARY, &[module(1, 8), module(2, 16)])
                .is_err()
        );
        PROOF.with_borrow(|p| {
            assert!(p.attached.is_empty());
            assert_eq!(
                &p.changed[4..],
                &[
                    (2, 0, abi::DETACH),
                    (2, 0, abi::VERIFY_GONE),
                    (1, 0, abi::DETACH),
                    (1, 0, abi::VERIFY_GONE),
                ]
            );
        });
        let wrong = abi::Binding::module(5, "wrong", [8; 32], 8, 8, "version", adapter);
        assert!(hub.register(PRIMARY, &[wrong]).is_err());
        hub.register(PRIMARY, &[module(1, 8)])?;
        PROOF.with_borrow_mut(|p| p.fail = Some((1, abi::VERIFY_GONE)));
        assert!(hub.close().is_err());
        assert!(hub.register(SECONDARY, &[module(2, 8)]).is_err());
        Ok(())
    }

    #[test]
    fn reused_storage_rejects_old_generations_and_cancels_observations() -> io::Result<()> {
        PROOF.replace(Proof::default());
        let hub = Hub::new(IMAGE);
        let app = module(1, 8).exclusive();
        hub.register(PRIMARY, &[app])?;
        assert_eq!(replace(&hub, 1, &[app, component(4)])?, 2);
        hub.transition(|runtime| {
            assert_eq!(runtime.notify(PRIMARY, 3, 2, 1, 12), Some(()));
            Ok(())
        })?;
        assert!(replace(&hub, 1, &[app]).is_err());
        assert_eq!(replace(&hub, 2, &[app])?, 3);
        assert!(replace(&hub, 3, &[app, component(4)]).is_err());
        assert_eq!(replace(&hub, 3, &[app, component(5)])?, 4);
        hub.transition(|runtime| {
            assert_eq!(runtime.notify(PRIMARY, 3, 2, 1, 13), None);
            assert_eq!(runtime.notify(PRIMARY, 3, 4, 1, 14), Some(()));
            Ok(())
        })?;
        hub.drain();
        hub.close()?;
        PROOF.with_borrow(|p| {
            assert_eq!(p.received, [(3, 14, 5)]);
            assert!(p.attached.is_empty());
            assert_eq!(
                p.changed
                    .iter()
                    .filter(|e| **e == (1, 0, abi::ATTACH))
                    .count(),
                1
            );
        });
        Ok(())
    }
}
