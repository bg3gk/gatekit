//! Short-lived component writes share the adapter registry's physical
//! namespace. No engine calls or package callbacks run under either lock.
use super::*;
use crate::contracts::{Claim as Reservation, Error, Reservations};
use sdk::fields::*;
use std::{
    cell::Cell,
    hash::{BuildHasher, RandomState},
};

const MAX_LEASES: usize = 4096;

#[derive(Clone, Copy, Eq, PartialEq)]
struct Anchor {
    at: BindingPhase,
    world: u64,
    generation: u64,
}

impl Anchor {
    fn resolve(runtime: &Runtime, name: &str, at: BindingPhase) -> Option<Self> {
        let member = runtime.members.iter().find(|m| m.owner.package == name)?;
        let claim = member.claims.iter().find(|c| c.key == at.key)?;
        let source = runtime.sources.get(&claim.binding)?;
        (source.name == name && source.key == at.key && claim.instance.world != 0 && at.phase != 0)
            .then_some(Self {
                at,
                world: claim.instance.world,
                generation: claim.instance.generation,
            })
    }

    fn retained(self, runtime: &Runtime, name: &str) -> bool {
        Self::resolve(runtime, name, self.at) == Some(self)
    }
}

#[derive(Clone, Copy)]
struct Scope {
    context: usize,
    token: u64,
    anchor: Anchor,
}

thread_local! { static SCOPE: Cell<Option<Scope>> = const { Cell::new(None) }; }

struct Lease {
    owner: String,
    instance: abi::Instance,
    anchors: Vec<Anchor>,
    points: Vec<Binding>,
}

#[derive(Default)]
pub(super) struct Book {
    keys: RandomState,
    serial: u64,
    active: BTreeMap<u64, Lease>,
    points: Reservations,
    reported: BTreeSet<String>,
}

impl Book {
    fn issue(&mut self) -> Option<u64> {
        self.serial = self.serial.checked_add(1)?;
        Some(self.serial)
    }

    fn remove(&mut self, token: u64) {
        if let Some(lease) = self.active.remove(&token) {
            for point in lease.points {
                self.points.release_exclusive(&point);
            }
        }
    }

    // Member::prepare forbids reusing a retired generation or changing an
    // adapter without advancing it. Other bindings can change independently.
    fn reconcile(&mut self, runtime: &Runtime) {
        let restart = runtime.registry.restart_required().is_some();
        self.active.retain(|_, lease| {
            if !restart
                && lease
                    .anchors
                    .iter()
                    .all(|a| a.retained(runtime, &lease.owner))
            {
                return true;
            }
            for point in &lease.points {
                self.points.release_exclusive(point);
            }
            false
        });
    }

    fn storage(&self, family: &str, entity: u64, subkey: u64) -> Option<u64> {
        // A collision can only refuse another proposal. Identity and
        // authorization are checked separately, never inferred from this key.
        let key = self.keys.hash_one((family, entity, subkey));
        (key != 0 && entity != 0).then_some(key)
    }

    fn acquire(
        &mut self,
        runtime: &Runtime,
        current: Anchor,
        name: &str,
        set: FieldSet<'_>,
    ) -> Result<u64, Error> {
        let instance = set.instance;
        if instance.world != current.world
            || instance.generation == 0
            || !current.retained(runtime, name)
        {
            return Err(Error::StaleInstance);
        }
        if self.active.len() >= MAX_LEASES {
            return Err(Error::Exhausted);
        }
        let storage = self
            .storage(set.family, instance.entity, set.subkey)
            .ok_or(Error::InvalidBinding)?;
        let mut anchors = Vec::with_capacity(set.phases.len());
        for &at in set.phases {
            let anchor = Anchor::resolve(runtime, name, at).ok_or(Error::WrongPhase)?;
            if anchor.world != current.world || anchors.contains(&anchor) {
                return Err(Error::WrongPhase);
            }
            anchors.push(anchor);
        }
        if !anchors.contains(&current) {
            return Err(Error::WrongPhase);
        }
        let location = Location::Component {
            storage,
            instance: Instance {
                world: instance.world,
                entity: instance.entity,
                model: instance.model,
                skeleton: instance.skeleton,
                generation: instance.generation,
            },
        };
        let token = self.issue().ok_or(Error::Exhausted)?;
        let claim = Reservation {
            owner: Owner {
                package: name.into(),
                generation: token,
            },
            alias: set.family.into(),
            operation: None,
        };
        let mut points = Vec::with_capacity(set.ranges.len());
        for range in set.ranges {
            let point = Binding {
                location: location.clone(),
                offset: range.offset,
                length: range.length,
                access: Access::Exclusive,
                representation: set.representation.into(),
            };
            let reservation = runtime
                .registry
                .reservations()
                .check_disjoint(&point, &claim)
                .and_then(|()| self.points.reserve([0; 32], &point, claim.clone()));
            if let Err(error) = reservation {
                for prior in &points {
                    self.points.release_exclusive(prior);
                }
                return Err(error);
            }
            points.push(point);
        }
        self.active.insert(
            token,
            Lease {
                owner: name.to_owned(),
                instance,
                anchors,
                points,
            },
        );
        Ok(token)
    }
}

impl Hub {
    pub(super) fn update(
        &self,
        name: &str,
        version: &str,
        revision: u64,
        claims: Vec<Claim>,
    ) -> io::Result<u64> {
        self.transition(|runtime| {
            // New acquisitions need the runtime slot and cannot race
            // between this check and publication. Drop remains available.
            {
                let book = self
                    .fields
                    .lock()
                    .map_err(|_| io::Error::other("Field registry unavailable"))?;
                for claim in &claims {
                    if matches!(claim.binding.location, Location::Component { .. }) {
                        book.points
                            .check_disjoint(
                                &claim.binding,
                                &Reservation {
                                    owner: Owner {
                                        package: name.into(),
                                        generation: revision,
                                    },
                                    alias: claim.alias.clone(),
                                    operation: None,
                                },
                            )
                            .map_err(io::Error::other)?;
                    }
                }
            }
            let result = runtime.update(name, version, revision, claims);
            if let Ok(mut book) = self.fields.lock() {
                book.reconcile(runtime);
            }
            result
        })
    }
}

// SAFETY: The native caller supplies all referenced buffers for this call.
unsafe fn family(r: &FieldRequest) -> Option<&str> {
    let value = unsafe { input(r.family, r.family_len) }?;
    (!value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'_')
        }))
    .then_some(value)
}

unsafe fn array<'a, T>(data: *const T, count: usize) -> Option<&'a [T]> {
    if data.is_null() || !data.is_aligned() || !(1..=FIELD_LIMIT).contains(&count) {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(data, count) })
}

unsafe fn set(r: &FieldRequest) -> Option<FieldSet<'_>> {
    let representation = unsafe { input(r.representation, r.representation_len) }?;
    if representation.is_empty()
        || representation.len() > 256
        || representation.chars().any(char::is_control)
    {
        return None;
    }
    Some(FieldSet {
        family: unsafe { family(r) }?,
        subkey: r.subkey,
        instance: r.instance,
        representation,
        ranges: unsafe { array(r.ranges, r.range_count) }?,
        phases: unsafe { array(r.phases, r.phase_count) }?,
    })
}

pub(in crate::player) unsafe extern "C" fn dispatch(
    raw: *mut c_void,
    action: u32,
    token: u64,
    data: *const FieldRequest,
) -> u64 {
    unsafe { request(raw, action, token, data) }.unwrap_or(0)
}

unsafe fn request(
    raw: *mut c_void,
    action: u32,
    token: u64,
    data: *const FieldRequest,
) -> Option<u64> {
    let scope = || SCOPE.get().filter(|s| s.context == raw.addr());
    if action == FIELD_LEAVE {
        // Shutdown can revoke the context on another thread. Only the
        // original callback can clear its thread-local scope on return.
        if scope()?.token != token {
            return None;
        }
        SCOPE.set(None);
        return Some(1);
    }
    let ctx = unsafe { context(raw) }?;
    ctx.bindings.as_ref()?;
    let hub = &ctx.services.bindings;
    if action == FIELD_RELEASE {
        let mut book = hub.fields.lock().ok()?;
        if book.active.get(&token)?.owner != ctx.id {
            return None;
        }
        book.remove(token);
        return Some(1);
    }
    if hub.closed.load(Ordering::Acquire)
        || data.is_null()
        || !data.is_aligned()
        || unsafe { data.cast::<u32>().read() } != size_of::<FieldRequest>() as u32
    {
        return None;
    }
    let r = unsafe { &*data };
    if action == FIELD_STORAGE && token == 0 {
        return hub
            .fields
            .lock()
            .ok()?
            .storage(unsafe { family(r) }?, r.instance.entity, r.subkey);
    }
    if action == FIELD_CURRENT {
        let current = scope()?.anchor;
        let book = hub.fields.lock().ok()?;
        let lease = book.active.get(&token)?;
        return (lease.owner == ctx.id
            && r.instance == lease.instance
            && lease.anchors.contains(&current))
        .then_some(1);
    }
    let slot = hub.lock().ok()?;
    let runtime = slot.as_ref()?;
    if token != 0 || runtime.registry.restart_required().is_some() {
        return None;
    }
    match action {
        FIELD_ENTER => {
            if SCOPE.get().is_some()
                || r.epoch == 0
                || !runtime
                    .members
                    .iter()
                    .any(|m| m.owner.package == ctx.id && m.revision == r.revision)
            {
                return None;
            }
            let at = BindingPhase {
                key: r.key,
                phase: r.phase,
            };
            let anchor = Anchor::resolve(runtime, &ctx.id, at)?;
            let token = hub.fields.lock().ok()?.issue()?;
            SCOPE.set(Some(Scope {
                context: raw.addr(),
                token,
                anchor,
            }));
            Some(token)
        }
        FIELD_CLAIM => {
            let current = scope()?.anchor;
            let proposal = unsafe { set(r) }?;
            let mut book = hub.fields.lock().ok()?;
            match book.acquire(runtime, current, &ctx.id, proposal) {
                Ok(token) => Some(token),
                Err(error @ Error::Overlap(_)) if book.reported.len() < 64 => {
                    let detail = error.to_string();
                    if book.reported.insert(detail.clone()) {
                        drop(book);
                        drop(slot);
                        message(&ctx.home, &detail);
                    }
                    None
                }
                Err(_) => None,
            }
        }
        _ => None,
    }
}
