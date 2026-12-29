//! One pending engine transaction per authoritative world.
pub(super) mod call;
mod campaign;
mod modules;
mod writer;
use super::world::protocol::Notice;
use gatekit_packages::storage::{Activation, Package, Snapshot, Staged};
use gatekit_session::{Plan, renderer_digest};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::BTreeSet,
    io,
    sync::{Arc, Mutex, OnceLock, Weak},
};

static CAPTURE: OnceLock<Arc<super::reload::resources::Hub>> = OnceLock::new();
static GATE: Mutex<Gate> = Mutex::new(Gate {
    sequence: 0,
    slot: None,
    pending: None,
});
static BACKUP: Mutex<Option<(u64, String)>> = Mutex::new(None);

pub(super) fn protected(id: u64, slot: &str) {
    if let Ok(mut receipt) = BACKUP.lock()
        && receipt.as_ref().is_none_or(|(previous, _)| id > *previous)
    {
        *receipt = Some((id, slot.to_owned()));
    }
}
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static HOOK: OnceLock<Hook> = OnceLock::new();
pub(super) enum Work {
    Refused(&'static str),
    Protect(u64, String),
    Campaign(&'static str, Option<(u32, String)>),
}

struct Hook {
    campaign: campaign::Generator,
    developer: bool,
    sources: modules::Sources,
    send: Box<dyn Fn(Work) + Send + Sync>,
    image: &'static writer::Layout,
    base: usize,
    relay: OnceLock<Option<usize>>,
}

pub(super) fn install(
    plan: &Plan,
    hub: &super::bindings::Hub,
    send: impl Fn(Work) + Send + Sync + 'static,
) -> io::Result<()> {
    let image = if plan.exe.ends_with("bg3.exe") {
        &writer::VK
    } else {
        &writer::DX
    };
    let digest = hub
        .image
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect::<String>();
    let base =
        unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) }
            as usize;
    if base == 0 || renderer_digest(&plan.exe)? != digest {
        return Err(io::Error::other("Unverified save image"));
    }
    let campaign = campaign::Generator::new(plan.exe.ends_with("bg3.exe"));
    let bindings = [
        gatekit_sdk::bindings::Binding::module(
            call::KEY,
            "server.globals.write",
            hub.image,
            image.call,
            5,
            "call-rel32",
            call::adapter,
        )
        .exclusive(),
        gatekit_sdk::bindings::Binding::module(
            campaign::KEY,
            "server.campaign.created",
            hub.image,
            campaign.call,
            5,
            "call-rel32",
            call::adapter,
        )
        .exclusive(),
    ];
    HOOK.set(Hook {
        developer: plan.startup.developer,
        campaign,
        sources: modules::Sources::new(&plan.startup.resources.modules),
        send: Box::new(send),
        image,
        base,
        relay: OnceLock::new(),
    })
    .map_err(|_| io::Error::other("Duplicate save visitor"))?;
    hub.register("gatekit/globals", &bindings)
}

pub(super) fn running(provider: &super::world::Provider, sample: super::world::Sample) {
    if let Some(hook) = HOOK.get()
        && hook.developer
    {
        for (event, key) in [
            ("Running", sample.campaign_key),
            ("Session", sample.session_key),
        ] {
            (hook.send)(Work::Campaign(
                event,
                provider.uuid(key).map(|uuid| (key, uuid)),
            ));
        }
    }
}

pub(super) fn refused(reason: &'static str) {
    if let Some(hook) = HOOK.get() {
        (hook.send)(Work::Refused(reason));
    }
}

pub(super) fn current(sequence: u64) -> bool {
    SEQUENCE.load(Ordering::Acquire) == sequence
}

pub(super) fn notice(event: &mut Notice) {
    // Invalidate a borrowed transaction immediately, even while the SDL
    // owner has yet to consume the cancellation or holds the gate.
    let sequence = SEQUENCE.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    if let Ok(mut gate) = GATE.try_lock() {
        gate.sequence = sequence;
        gate.notice(event);
        if let Notice::Saving(name, token) = event
            && gate.slot.is_some()
            && let Some(hook) = HOOK.get()
        {
            *token = sequence;
            drop(gate);
            // Start archive work before the SDL owner prepares records.
            (hook.send)(Work::Protect(sequence, name.clone()));
        }
    } else {
        refused("Missed save notice during a concurrent transition");
    }
}

unsafe extern "system" fn save(owner: usize, visitor: usize) -> u8 {
    let Some(hook) = HOOK.get() else { return 0 };
    // A rejected submission must still balance the original Osiris visit.
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize) -> u8>(
            hook.base + hook.image.original,
        )
    };
    let submitted = || -> Result<(Pending, Vec<u8>), &'static str> {
        let mut gate = GATE.try_lock().map_err(|_| "Save visitor busy")?;
        if gate.sequence != SEQUENCE.load(Ordering::Acquire) {
            return Err("Save notice superseded");
        }
        let data = gate.take(
            BACKUP
                .try_lock()
                .map_err(|_| "Save protection receipt busy")?
                .as_ref(),
        )?;
        drop(gate);
        let bytes = unsafe {
            hook.image
                .submit(hook.base, owner, visitor, &data.staged, &hook.sources)
        }?;
        Ok((data, bytes))
    };
    let submission = submitted();
    let result = unsafe { original(owner, visitor) };
    match submission {
        Err(reason) => refused(reason),
        Ok(_) if result == 0 => refused("Engine rejected the original Globals visit"),
        Ok((data, bytes)) => {
            if data.accept(bytes, SEQUENCE.load(Ordering::Acquire)) {
                return result;
            }
            refused("Save was cancelled during the Globals visit");
        }
    }
    0
}

pub(super) type Receipt = Arc<OnceLock<Vec<u8>>>;

struct Pending {
    sequence: u64,
    generation: u64,
    id: u64,
    slot: String,
    staged: Staged,
    receipt: Weak<OnceLock<Vec<u8>>>,
}

impl Pending {
    fn accept(self, bytes: Vec<u8>, sequence: u64) -> bool {
        self.sequence == sequence
            && self
                .receipt
                .upgrade()
                .is_some_and(|receipt| receipt.set(bytes).is_ok())
    }
}

#[derive(Default)]
struct Gate {
    sequence: u64,
    slot: Option<String>,
    pending: Option<Pending>,
}

impl Gate {
    fn notice(&mut self, event: &Notice) {
        self.slot = match event {
            Notice::Saving(name, _) if self.slot.is_none() && self.pending.is_none() => {
                Some(name.clone())
            }
            _ => None,
        };
        // A terminal notice before the visit cannot authorize another save.
        self.pending = None;
    }

    fn stage(
        &mut self,
        generation: u64,
        id: u64,
        sequence: u64,
        slot: &str,
        staged: Staged,
    ) -> io::Result<Receipt> {
        if self.pending.is_some()
            || sequence == 0
            || sequence != self.sequence
            || generation == 0
            || id == 0
            || slot.is_empty()
            || self.slot.as_deref() != Some(slot)
        {
            return Err(io::Error::other("Invalid or overlapping save transaction"));
        }
        let receipt = Receipt::default();
        self.pending = Some(Pending {
            sequence: self.sequence,
            generation,
            id,
            slot: slot.into(),
            staged,
            receipt: Arc::downgrade(&receipt),
        });
        Ok(receipt)
    }

    fn take(&mut self, backup: Option<&(u64, String)>) -> Result<Pending, &'static str> {
        let name = self
            .slot
            .take()
            .ok_or("Missing, expired or overlapping save notice")?;
        let pending = self
            .pending
            .take()
            .ok_or("No staged records for the current save")?;
        if pending.receipt.strong_count() == 0 {
            return Err("Save generation expired before the Globals visit");
        }
        let (id, protected) = backup.ok_or("Previous revision protection not confirmed")?;
        if pending.sequence != *id {
            return Err("No protection receipt for this transaction");
        }
        if pending.slot != name || protected != &name {
            return Err("Protection, visitor and staged slot names differ");
        }
        Ok(pending)
    }

    fn retire(&mut self, generation: u64, id: u64) {
        if self
            .pending
            .take_if(|p| p.generation == generation && p.id == id)
            .is_some()
        {
            self.slot = None;
        }
    }
}

pub(super) fn activated(
    plan: &Plan,
    order: &[&gatekit_packages::Package],
    indexes: &[gatekit_packages::resources::Index],
    active: &BTreeSet<&String>,
    resolved: &gatekit_packages::resources::Resolution,
    requirements: &gatekit_packages::contracts::Report,
) -> io::Result<Snapshot> {
    let mut packages = Vec::with_capacity(order.len());
    for pkg in order {
        let index = indexes
            .iter()
            .find(|i| i.package == pkg.manifest.id)
            .ok_or_else(|| io::Error::other("Missing activation index"))?;
        packages.push(Package {
            id: pkg.manifest.id.clone(),
            activation: if active.contains(&pkg.manifest.id) {
                Activation::Active
            } else {
                Activation::Failed
            },
            version: pkg.manifest.version.clone(),
            variant: if index.variant.is_empty() {
                "default".into()
            } else {
                index.variant.clone()
            },
            sha256: pkg.sha256.clone(),
            options: requirements.options(&pkg.manifest.id, |id| {
                active.iter().any(|provider| provider.as_str() == id)
            }),
            schemas: index
                .schemas
                .iter()
                .map(|s| Ok((s.id.clone(), s.digest()?)))
                .collect::<io::Result<_>>()?,
        });
    }
    let (renderer, image_sha256) = if gatekit_session::is_sdl_fixture(&plan.exe) {
        ("sdl-lab", gatekit_session::digest(&plan.exe)?)
    } else {
        let renderer = if plan.exe.ends_with("bg3.exe") {
            "vulkan"
        } else {
            "dx11"
        };
        (renderer, renderer_digest(&plan.exe)?.into())
    };
    Ok(Snapshot {
        build: plan
            .runtime_build()
            .ok_or_else(|| io::Error::other("Unverified game image"))?
            .to_string(),
        image_sha256,
        renderer: renderer.into(),
        packages: Some(packages),
        physical: plan.startup.resources.physical.clone(),
        modules: None,
        outcomes: gatekit_packages::storage::outcomes(resolved)?,
        reloads: Default::default(),
        decisions: plan
            .startup
            .resources
            .choices
            .iter()
            .filter(|d| !resolved.stale.contains(d))
            .map(|choice| {
                let result = resolved.explain(&choice.record, &choice.path)?.result;
                Ok(gatekit_packages::storage::Decision {
                    choice: choice.clone(),
                    result: serde_json::to_string(&result)?,
                })
            })
            .collect::<io::Result<_>>()?,
    })
}

pub(super) fn capture(hub: Arc<super::reload::resources::Hub>) -> io::Result<()> {
    CAPTURE
        .set(hub)
        .map_err(|_| io::Error::other("Activation already captured"))
}

pub(super) fn snapshot() -> io::Result<Snapshot> {
    CAPTURE
        .get()
        .ok_or_else(|| io::Error::other("Activation is unconfirmed"))?
        .snapshot()
}

pub(super) fn stage(
    generation: u64,
    id: u64,
    sequence: u64,
    slot: &str,
    staged: Staged,
) -> io::Result<Receipt> {
    GATE.try_lock()
        .map_err(|_| io::Error::other("Save visitor busy"))?
        .stage(generation, id, sequence, slot, staged)
}

pub(super) fn retire(generation: u64, id: u64) {
    if let Ok(mut gate) = GATE.try_lock() {
        gate.retire(generation, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_packages::storage::Envelope;

    fn staged() -> Staged {
        Envelope {
            snapshot: Snapshot {
                build: "test".into(),
                renderer: "dx11".into(),
                image_sha256: "0".repeat(64),
                modules: None,
                packages: None,
                decisions: vec![],
                outcomes: vec![],
                physical: None,
                reloads: Default::default(),
            },
            frames: vec![],
        }
        .stage()
        .unwrap()
    }

    #[test]
    fn stale_slot_or_missing_protection_cannot_be_retried() {
        for backup in [None, Some((1, "A".into())), Some((2, "B".into()))] {
            let mut gate = Gate::default();
            assert!(gate.stage(1, 2, 2, "A", staged()).is_err());
            gate.sequence = 2;
            gate.notice(&Notice::Saving("A".into(), 0));
            assert!(gate.stage(1, 2, 1, "A", staged()).is_err());
            assert!(gate.stage(1, 2, 2, "B", staged()).is_err());
            let receipt = gate.stage(1, 2, 2, "A", staged()).unwrap();
            assert!(gate.take(backup.as_ref()).is_err());
            assert!(gate.take(Some(&(2, "A".into()))).is_err());
            assert!(receipt.get().is_none());
        }
    }

    #[test]
    fn cancellation_or_expiry_during_a_visit_cannot_publish_or_be_reused() {
        let mut gate = Gate::default();
        let slot = Notice::Saving("A".into(), 0);
        for id in 1..=3 {
            gate.sequence = id;
            gate.notice(&slot);
            let receipt = gate.stage(1, id, id, "A", staged()).unwrap();
            let pending = gate.take(Some(&(id, "A".into()))).unwrap();
            match id {
                1 => {
                    drop(receipt);
                    assert!(!pending.accept(vec![1], id));
                }
                2 => {
                    gate.notice(&Notice::Cancel);
                    assert!(!pending.accept(vec![2], id + 1));
                    assert!(receipt.get().is_none());
                }
                _ => {
                    assert!(pending.accept(vec![3], id));
                    assert_eq!(receipt.get().unwrap(), &[3]);
                }
            }
        }
    }

    #[test]
    fn cancellation_and_overlap_invalidate_receipts() {
        let mut gate = Gate::default();
        let slot = Notice::Saving("A".into(), 0);
        let backup = (2, "A".to_string());
        gate.sequence = 1;
        gate.notice(&slot);
        let previous = gate.stage(1, 1, 1, "A", staged()).unwrap();
        assert!(gate.stage(1, 2, 2, "A", staged()).is_err());
        gate.notice(&slot);
        assert!(gate.take(Some(&(1, "A".into()))).is_err());
        assert!(previous.get().is_none());
        gate.notice(&Notice::Cancel);
        gate.sequence = 2;
        gate.notice(&slot);
        let late = gate.stage(2, 2, 2, "A", staged()).unwrap();
        drop(late);
        assert!(gate.take(Some(&backup)).is_err());
        gate.notice(&slot);
        let receipt = gate.stage(2, 2, 2, "A", staged()).unwrap();
        gate.retire(1, 2);
        let pending = gate.take(Some(&backup)).unwrap();
        assert!(gate.take(Some(&backup)).is_err());
        let rows = vec![gatekit_packages::storage::Module {
            uuid: "12345678-1234-1234-1234-123456789abc".into(),
            version: "15".into(),
            sha256: None,
        }];
        let data = pending.staged.finish(Some(rows.clone())).unwrap();
        assert!(pending.accept(data, gate.sequence));
        assert_eq!(
            Envelope::decode(receipt.get().unwrap())
                .unwrap()
                .snapshot
                .modules,
            Some(rows)
        );
    }
}
