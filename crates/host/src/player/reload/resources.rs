//! Recompose on the inspector worker. One immutable generation supplies both
//! API reads and the save snapshot. No staging path survives verification.
use super::{Candidate, Context, Package};
use crate::player::CALL;
use gatekit_packages::{
    resources::{Index, Resolution, resolve},
    storage::{Adoption, Snapshot},
};
use gatekit_sdk as sdk;
use gatekit_session::packages::source::Source;
#[cfg(test)]
mod tests;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::{
        Arc, RwLock, RwLockWriteGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

pub(super) fn verify(ctx: &Context, folder: &Path) -> io::Result<(Package, Index)> {
    let mut source = Source::staged(folder)?;
    let (package, inventory) = source.checked_package()?;
    let manifest = &package.manifest;
    if manifest != &ctx.release.manifest || !manifest.generators.is_empty() {
        return Err(io::Error::other(
            "Changed contract or Prepare owner requires a restart",
        ));
    }
    let index = source.resource_index(manifest, &inventory)?;
    Ok((package, index))
}

pub(super) struct Generation {
    records: BTreeMap<String, Arc<[u8]>>,
    indexes: Vec<Index>,
    snapshot: Snapshot,
    changed: BTreeSet<String>,
    confirmed: AtomicBool,
}

impl Generation {
    fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.snapshot.clone();
        let status = if self.confirmed.load(Ordering::Acquire) {
            Adoption::Acknowledged
        } else {
            Adoption::Unknown
        };
        for schema in &self.changed {
            snapshot.reloads.insert(schema.clone(), status);
        }
        snapshot
    }

    fn new(
        indexes: Vec<Index>,
        resolved: Resolution,
        snapshot: Snapshot,
        developer: bool,
    ) -> io::Result<Self> {
        let mut records = indexes
            .iter()
            .flat_map(|i| &i.schemas)
            .map(|s| (s.id.clone(), BTreeMap::new()))
            .collect::<BTreeMap<_, _>>();
        for (key, record) in resolved.records {
            if let Some(value) = record.value {
                records.entry(key.schema).or_default().insert(key.id, value);
            }
        }
        Ok(Self {
            records: records
                .into_iter()
                .map(|(id, values)| Ok((id, serde_json::to_vec(&values)?.into())))
                .collect::<io::Result<_>>()?,
            indexes: if developer { indexes } else { vec![] },
            snapshot,
            changed: BTreeSet::new(),
            confirmed: AtomicBool::new(false),
        })
    }
}

#[derive(Default)]
pub(in crate::player) struct Hub(RwLock<Option<Arc<Generation>>>);

impl Hub {
    pub(in crate::player) fn activate(
        &self,
        indexes: Vec<Index>,
        resolved: Resolution,
        snapshot: Snapshot,
        developer: bool,
    ) -> io::Result<()> {
        let generation = Generation::new(indexes, resolved, snapshot, developer)?;
        *self
            .0
            .try_write()
            .map_err(|_| io::Error::other("Resources busy during activation"))? =
            Some(Arc::new(generation));
        Ok(())
    }

    fn current(&self) -> io::Result<Arc<Generation>> {
        self.0
            .try_read()
            .ok()
            .and_then(|state| state.clone())
            .ok_or_else(|| io::Error::other("Resources unavailable"))
    }

    pub(in crate::player) fn snapshot(&self) -> io::Result<Snapshot> {
        Ok(self.current()?.snapshot())
    }

    pub(in crate::player) fn read(
        &self,
        ctx: &Context,
        name: &str,
        copying: bool,
        cap: usize,
    ) -> Option<Arc<[u8]>> {
        let proposed = NOTICE.with_borrow_mut(|notice| {
            let notice = notice
                .as_mut()
                .filter(|notice| notice.owns(ctx) && notice.phase == sdk::RESOURCE_PREPARE)?;
            let bytes = notice.next.records.get(name).cloned();
            if copying && bytes.as_ref().is_some_and(|bytes| cap >= bytes.len()) {
                notice.missing.remove(name);
            }
            Some(bytes)
        });
        proposed.unwrap_or_else(|| self.current().ok()?.records.get(name).cloned())
    }

    pub(super) fn stage(
        &self,
        replacements: Vec<Index>,
        updates: &[Candidate],
        plugins: &[&Context],
    ) -> io::Result<Option<Change>> {
        // A standalone guest session can run without an activated resource catalog.
        if replacements.is_empty() && self.0.try_read().is_ok_and(|slot| slot.is_none()) {
            return Ok(None);
        }
        let old = self.current()?;
        let mut indexes = old.indexes.clone();
        for index in replacements {
            let installed = indexes
                .iter_mut()
                .find(|i| i.package == index.package)
                .ok_or_else(|| io::Error::other("Package outside active resources"))?;
            replace(installed, index)?;
        }
        let mut snapshot = old.snapshot();
        for update in updates {
            if update.code.is_some() {
                let index = indexes
                    .iter_mut()
                    .find(|index| index.package == update.ctx.id)
                    .ok_or_else(|| io::Error::other("Guest absent from activation index"))?;
                index.build.clone_from(&update.revision.sha256);
            }
            let package = snapshot
                .packages
                .iter_mut()
                .flatten()
                .find(|p| p.id == update.ctx.id)
                .ok_or_else(|| io::Error::other("Package absent from activation snapshot"))?;
            package.sha256.clone_from(&update.revision.sha256);
            package.version.clone_from(&update.revision.version);
        }
        let choices = snapshot
            .decisions
            .iter()
            .map(|d| d.choice.clone())
            .collect::<Vec<_>>();
        let resolved = resolve(&indexes, &choices)?;
        if !resolved.stale.is_empty() {
            return Err(io::Error::other("Resource conflict choices need review"));
        }
        for decision in &mut snapshot.decisions {
            let choice = &decision.choice;
            decision.result =
                serde_json::to_string(&resolved.explain(&choice.record, &choice.path)?.result)?;
        }
        snapshot.outcomes = gatekit_packages::storage::outcomes(&resolved)?;
        let mut next = Generation::new(indexes, resolved, snapshot, true)?;
        next.changed = next
            .records
            .iter()
            .filter(|(id, bytes)| old.records.get(*id) != Some(*bytes))
            .map(|(id, _)| id.clone())
            .collect::<BTreeSet<_>>();
        for generator in plugins
            .iter()
            .flat_map(|ctx| ctx.release.manifest.generators.values())
        {
            if generator
                .reads
                .iter()
                .any(|key| next.changed.contains(&key.schema))
            {
                return Err(io::Error::other("Changed input needs a new Prepare run"));
            }
        }
        // A missing commit receipt leaves consumer state unknown. Even a retry
        // with identical bytes must obtain a fresh receipt for those schemas.
        if !old.confirmed.load(Ordering::Acquire) {
            next.changed.extend(old.changed.iter().cloned());
        }
        Ok(Some(Change {
            old,
            next: Arc::new(next),
        }))
    }

    pub(super) fn lock(
        &self,
        change: &Change,
    ) -> io::Result<RwLockWriteGuard<'_, Option<Arc<Generation>>>> {
        let slot = self
            .0
            .try_write()
            .map_err(|_| io::Error::other("Resource reader busy"))?;
        if !slot
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, &change.old))
        {
            return Err(io::Error::other("Stale resource generation"));
        }
        Ok(slot)
    }
}

fn replace(active: &mut Index, candidate: Index) -> io::Result<()> {
    if active.package != candidate.package
        || active.variant != candidate.variant
        || active.schemas != candidate.schemas
        || active.requires != candidate.requires
        || active.files != candidate.files
        || active
            .operations
            .iter()
            .chain(&candidate.operations)
            .any(|op| op.native.is_some())
    {
        return Err(io::Error::other(format!(
            "{}: changed files, schema or native resources require a restart",
            active.package
        )));
    }
    *active = candidate;
    Ok(())
}

#[derive(Clone)]
pub(in crate::player) struct Change {
    old: Arc<Generation>,
    pub(super) next: Arc<Generation>,
}

// Attempt IDs include rejected generations. Retrying a revision never makes
// an earlier callback's receipt valid again.
static ATTEMPT: AtomicU64 = AtomicU64::new(1);

struct Notice {
    owner: *const Context,
    generation: u64,
    phase: u64,
    next: Arc<Generation>,
    missing: BTreeSet<String>,
    accepted: bool,
}

impl Notice {
    fn owns(&self, ctx: &Context) -> bool {
        std::ptr::eq(self.owner, ctx)
            && CALL.get() == (ctx, sdk::RESOURCES_CHANGED, self.generation)
    }
}

thread_local! {
    static NOTICE: RefCell<Option<Notice>> = const { RefCell::new(None) };
}

pub(in crate::player) fn acknowledge(ctx: &Context, generation: u64, phase: u8) -> i32 {
    NOTICE.with_borrow_mut(|slot| {
        let Some(notice) = slot else { return -1 };
        if !notice.owns(ctx)
            || notice.generation != generation
            || notice.phase != u64::from(phase)
            || notice.phase == sdk::RESOURCE_ABORT
            || notice.accepted
        {
            return -1;
        }
        notice.accepted = true;
        0
    })
}

pub(super) struct Delivery<'a> {
    receivers: Vec<(&'a Context, sdk::Callback)>,
    notice: Option<Notice>,
    committed: bool,
}

impl Change {
    pub(super) fn prepare<'a>(&self, plugins: &[&'a Context]) -> io::Result<Delivery<'a>> {
        let generation = ATTEMPT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |g| g.checked_add(1))
            .map_err(|_| io::Error::other("Resource attempts exhausted"))?;
        let mut delivery = Delivery {
            receivers: vec![],
            notice: Some(Notice {
                owner: std::ptr::null(),
                generation,
                phase: sdk::RESOURCE_PREPARE,
                next: self.next.clone(),
                missing: self.next.changed.clone(),
                accepted: false,
            }),
            committed: false,
        };
        if self.next.changed.is_empty() {
            return Ok(delivery);
        }
        for &ctx in plugins {
            let callback = ctx
                .events
                .try_lock()
                .map_err(|_| io::Error::other("Subscriber busy"))?
                .get(&sdk::RESOURCES_CHANGED)
                .copied();
            if let Some((0, callback)) = callback {
                delivery.receivers.push((ctx, callback));
                if !delivery.send(ctx, callback, sdk::RESOURCE_PREPARE) {
                    return Err(io::Error::other(format!(
                        "{} did not accept resource preparation",
                        ctx.id
                    )));
                }
            }
        }
        if let Some(schema) = delivery.notice.as_ref().unwrap().missing.first() {
            return Err(io::Error::other(format!(
                "No live consumer accepted {schema}"
            )));
        }
        Ok(delivery)
    }
}

impl Delivery<'_> {
    fn send(&mut self, ctx: &Context, callback: sdk::Callback, phase: u64) -> bool {
        if !ctx.active.load(Ordering::Acquire) {
            return false;
        }
        let mut notice = self.notice.take().unwrap();
        notice.owner = ctx;
        notice.phase = phase;
        notice.accepted = false;
        let event = sdk::Event {
            size: size_of::<sdk::Event>() as u32,
            kind: sdk::RESOURCES_CHANGED,
            generation: notice.generation,
            value: phase,
        };
        let previous = NOTICE.replace(Some(notice));
        ctx.call(event.kind, event.generation, || unsafe { callback(&event) });
        self.notice = NOTICE.replace(previous);
        self.notice.as_ref().unwrap().accepted
    }

    pub(super) fn commit(&mut self, revision: u64) -> io::Result<()> {
        self.committed = true;
        let mut missing = Vec::new();
        for i in 0..self.receivers.len() {
            let (ctx, callback) = self.receivers[i];
            if !self.send(ctx, callback, sdk::RESOURCE_COMMIT) {
                missing.push(ctx.id.as_str());
            }
        }
        if !missing.is_empty() {
            return Err(io::Error::other(format!(
                "Revision {revision} published, consumer result unknown for {}",
                missing.join(", ")
            )));
        }
        self.notice
            .as_ref()
            .unwrap()
            .next
            .confirmed
            .store(true, Ordering::Release);
        Ok(())
    }
}

impl Drop for Delivery<'_> {
    fn drop(&mut self) {
        if !self.committed {
            while let Some((ctx, callback)) = self.receivers.pop() {
                self.send(ctx, callback, sdk::RESOURCE_ABORT);
            }
        }
    }
}
