//! Single-shot lab experiment. Only a matching event followed by a drained
//! queue can advance it. Dropping a notification cannot repeat a command.
use super::gear::{Command, Game, Interface, Signal, signal};
use super::*;
#[cfg(test)]
use crate::observations::{ADD, EQUIP};
use crate::{
    loadouts::{COMBINED, CROSSBOWS, Plan, SHIELD, Slot, scrolls},
    observations::{ADDED, EQUIPPED, UNLOADING},
};
use std::{
    hash::BuildHasher,
    sync::{Mutex, atomic::AtomicBool},
};

#[cfg(test)]
use crate::kit::ITEMS;
#[cfg(feature = "scrolls")]
mod manual;
mod step;

pub(crate) fn single_selection() -> bool {
    [
        cfg!(feature = "shield-experiment"),
        cfg!(feature = "crossbows"),
        cfg!(feature = "shield-and-crossbows"),
        cfg!(feature = "scrolls"),
    ]
    .into_iter()
    .filter(|v| *v)
    .count()
        == 1
}

pub(super) fn selected() -> Plan {
    if cfg!(feature = "scrolls") {
        scrolls(1).unwrap()
    } else if cfg!(feature = "shield-and-crossbows") {
        COMBINED
    } else if cfg!(feature = "crossbows") {
        CROSSBOWS
    } else {
        SHIELD
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Add,
    AddedEvent,
    Equip,
    EquippedEvent,
    Verify,
    Done,
}

impl Phase {
    fn runnable(self) -> bool {
        matches!(self, Self::Add | Self::Equip | Self::Verify)
    }
}

struct Trial {
    stamp: u64,
    actor: String,
    instance: Option<String>,
    phase: Phase,
    plan: Plan,
    verified: Vec<String>,
}

impl Trial {
    fn arm(stamp: u64, config: &Value, report: &Value, plan: Plan) -> Result<Self> {
        let actor = inventory::baseline(config, report, |role| {
            plan.steps.iter().any(|s| s.item() == role)
        })?;
        Ok(Self {
            stamp,
            actor: actor.into(),
            instance: None,
            phase: Phase::Add,
            plan,
            verified: vec![],
        })
    }

    fn slot(&self) -> Result<Slot> {
        self.plan
            .steps
            .get(self.verified.len())
            .copied()
            .ok_or("experiment finished")
    }

    fn event(&mut self, signal: &Signal) -> Result<bool> {
        match self.phase {
            Phase::AddedEvent
                if signal.id == ADDED.handle()
                    && signal.template.as_deref() == Some(self.slot()?.item().root()) =>
            {
                if signal.actor != self.actor
                    || self
                        .plan
                        .steps
                        .iter()
                        .any(|s| s.item().root() == signal.item)
                    || signal.item == self.actor
                    || self.verified.contains(&signal.item)
                {
                    return Err("wrong addition owner or instance");
                }
                self.instance = Some(signal.item.clone());
                self.phase = match self.slot()? {
                    Slot::Inventory(_) => Phase::Verify,
                    _ => Phase::Equip,
                };
            }
            Phase::EquippedEvent
                if signal.id == EQUIPPED.handle()
                    && self.instance.as_ref() == Some(&signal.item) =>
            {
                if signal.actor != self.actor {
                    return Err("wrong equipped owner");
                }
                self.phase = Phase::Verify;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

#[derive(Default)]
pub(crate) struct Control {
    trial: Mutex<Option<Trial>>,
    issued: AtomicBool,
    retired: AtomicBool,
    runnable: AtomicBool,
    #[cfg(feature = "scrolls")]
    manual: manual::Gate,
}

impl Control {
    fn log(&self, probe: &Probe, entry: Value) {
        if let Ok(mut state) = probe.state.lock() {
            probe.enqueue(
                &mut state,
                crate::EVENT,
                probe.generation.load(Ordering::Acquire),
                json!({(selected().name):entry}),
            );
        }
    }

    pub(crate) fn revoke(&self, probe: &Probe, reason: &'static str) {
        if !self.retired.swap(true, Ordering::AcqRel) && self.issued.load(Ordering::Acquire) {
            let phase = self
                .trial
                .lock()
                .ok()
                .and_then(|mut q| q.take())
                .map(|t| format!("{:?}", t.phase));
            self.runnable.store(false, Ordering::Release);
            self.log(probe, json!({"revoked":reason,"phase":phase}));
        }
    }

    fn check(&self, probe: &Probe, owner: usize, stamp: u64) -> Result<Scope> {
        if self.retired.load(Ordering::Acquire)
            || !probe.ready.load(Ordering::Acquire)
            || probe.generation.load(Ordering::Acquire) != 1
            || !probe.slots.owned()
        {
            return Err("experiment generation or bindings expired");
        }
        let now = scope(&probe.session, owner)?;
        if probe.owners.hash_one(now) != stamp {
            return Err("changed thread, world or story context");
        }
        Ok(now)
    }

    pub(super) fn arm(&self, probe: &Probe, before: Scope, report: &Value) -> Value {
        let start = (|| {
            if self.issued.swap(true, Ordering::AcqRel) {
                return Err("already attempted");
            }
            let stamp = probe.owners.hash_one(before);
            self.check(probe, before.owner, stamp)?;
            let mapped = probe
                .state
                .lock()
                .map_err(|_| "invalid mapping state")?
                .active
                .as_ref()
                .is_some_and(|active| {
                    active.current(1, probe.owners.hash_one(before.owner))
                        && active.thread == thread()
                        && active.table.equipment()
                });
            if !mapped {
                return Err("missing experiment signatures");
            }
            let config: Value =
                serde_json::from_slice(inventory::EXPERIMENT).map_err(|_| "invalid experiment")?;
            let t = Trial::arm(stamp, &config, report, selected())?;
            *self.trial.lock().map_err(|_| "invalid experiment state")? = Some(t);
            if !cfg!(feature = "scrolls") {
                self.runnable.store(true, Ordering::Release);
            }
            Ok(())
        })();
        match start {
            Ok(()) if cfg!(feature = "scrolls") => json!({"ready":true,"armed":false}),
            Ok(()) => json!({"armed":true,"template":selected().steps[0].item().root()}),
            Err(e) => {
                self.retired.store(true, Ordering::Release);
                json!({"armed":false,"error":e})
            }
        }
    }

    pub(crate) fn capture(
        &self,
        probe: &Probe,
        owner: usize,
        id: u32,
        args: usize,
    ) -> Option<Signal> {
        if self.retired.load(Ordering::Acquire) || !self.issued.load(Ordering::Acquire) {
            return None;
        }
        if id == UNLOADING.handle() {
            self.revoke(probe, "level unloading");
            return None;
        }
        if id != ADDED.handle() && id != EQUIPPED.handle() {
            return None;
        }
        let stamp = {
            let lock = self.trial.lock().ok()?;
            let t = lock.as_ref()?;
            if !(id == ADDED.handle() && t.phase == Phase::AddedEvent
                || id == EQUIPPED.handle() && t.phase == Phase::EquippedEvent)
            {
                return None;
            }
            t.stamp
        };
        match self
            .check(probe, owner, stamp)
            .and_then(|_| signal(id, args))
        {
            Ok(s) => Some(s),
            Err(e) => {
                self.revoke(probe, e);
                None
            }
        }
    }

    pub(crate) fn observe(&self, probe: &Probe, signal: Signal, code: i32) {
        if code != 0 {
            self.revoke(probe, "event handler declined");
            return;
        }
        let result = {
            let Ok(mut q) = self.trial.lock() else { return };
            let Some(t) = q.as_mut() else { return };
            t.event(&signal)
        };
        match result {
            Ok(true) => {
                self.log(probe,json!({"event":format!("{:08x}",signal.id),"instance":signal.item,"actor":signal.actor,"template":signal.template}));
                self.runnable.store(true, Ordering::Release);
            }
            Err(e) => self.revoke(probe, e),
            _ => (),
        }
    }

    pub(crate) fn drained(&self, probe: &Probe, owner: usize) {
        if !self.runnable.swap(false, Ordering::AcqRel) {
            return;
        }
        // Remove the ticket before making a call. A nested callback can
        // neither take the same ticket nor advance an incomplete step.
        let Some(mut t) = self.trial.lock().ok().and_then(|mut q| q.take()) else {
            return;
        };
        if !t.phase.runnable() {
            self.revoke(probe, "unexpected phase");
            return;
        }
        let Ok(slot) = t.slot() else {
            self.revoke(probe, "experiment finished");
            return;
        };
        let mut report = json!({"phase":format!("{:?}",t.phase),"template":slot.item().root(),"completed":false});
        let attempt = (|| {
            let scope = self.check(probe, owner, t.stamp)?;
            let methods = Methods::resolve(&probe.session)?;
            let stamp = t.stamp;
            let current = || {
                #[cfg(feature = "scrolls")]
                self.manual.validate()?;
                self.check(probe, owner, stamp).map(drop)
            };
            let mut sample = json!({});
            let host = inspect(&methods, current, &mut sample)?;
            let config: Value =
                serde_json::from_slice(inventory::EXPERIMENT).map_err(|_| "invalid experiment")?;
            inventory::admit(&config, true, 1, &host, &sample)?;
            #[cfg(feature = "scrolls")]
            manual::controlled(&methods, &host, current, &mut sample)?;
            report["host"] = sample;
            let interface = Interface {
                methods: &methods,
                session: &probe.session,
                scope,
                current: &current,
            };
            #[cfg(feature = "scrolls")]
            if t.phase == Phase::Add && t.verified.is_empty() {
                manual::audit(&t, &methods, &host, current, &mut report)?;
                #[cfg(feature = "volo-interaction")]
                super::volo::arrival::interaction::pair(
                    &methods,
                    current,
                    &host,
                    &mut report,
                    true,
                )?;
            }
            t.advance(&interface, &host, &mut report)?;
            #[cfg(feature = "scrolls")]
            if t.phase == Phase::Done {
                manual::audit(&t, &methods, &host, current, &mut report)?;
            }
            current()
        })();
        match attempt {
            Ok(()) => {
                report["completed"] = json!(true);
                report["next"] = json!(format!("{:?}", t.phase));
                if t.phase == Phase::Done {
                    #[cfg(feature = "scrolls")]
                    let _ = self.manual.completed.set(t.verified);
                    self.retired.store(true, Ordering::Release);
                } else if let Ok(mut q) = self.trial.lock()
                    && !self.retired.load(Ordering::Acquire)
                {
                    // A verified slot can schedule the next item at the next
                    // drain. The previous command ticket cannot run again.
                    let schedule = t.phase == Phase::Add;
                    *q = Some(t);
                    if schedule {
                        self.runnable.store(true, Ordering::Release);
                    }
                }
            }
            Err(e) => {
                report["error"] = json!(e);
                self.retired.store(true, Ordering::Release);
            }
        }
        self.log(probe, report)
    }
}
