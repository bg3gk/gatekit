//! One fixed set of scrolls per explicit developer request. A reload
//! permits a second inventory read but cannot advance or rearm the trial.
use super::*;
use gatekit_sdk as sdk;
use std::{
    sync::{OnceLock, atomic::AtomicU64},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Gate {
    world: AtomicU64,
    request: OnceLock<Instant>,
    pub(super) completed: OnceLock<Vec<String>>,
}

impl Gate {
    fn accept(&self, world: u64, selector: u64, now: Instant) -> Result<Plan> {
        let plan = scrolls(selector).ok_or("unknown scroll set")?;
        if world != 1 || self.world.load(Ordering::Acquire) != world {
            return Err("scrolls require the original local world");
        }
        self.request
            .set(now)
            .map_err(|_| "scroll request already consumed")?;
        Ok(plan)
    }
    pub(super) fn validate(&self) -> Result<()> {
        if self.world.load(Ordering::Acquire) != 1
            || !self
                .request
                .get()
                .is_some_and(|start| start.elapsed() <= Duration::from_secs(10))
        {
            return Err("expired scroll request");
        }
        Ok(())
    }
}

fn config() -> Result<Value> {
    serde_json::from_slice(inventory::EXPERIMENT).map_err(|_| "invalid basic level fixture")
}

pub(super) fn controlled(
    methods: &Methods,
    host: &CStr,
    current: impl Fn() -> Result<()>,
    row: &mut Value,
) -> Result<()> {
    for op in [Read::Controlled, Read::OnStage, Read::InCombat] {
        current()?;
        let flag = Arguments::new(methods).read(op, &[host])?[1].value as i32;
        row[op.name()] = json!(flag);
        if flag != i32::from(op != Read::InCombat) {
            return Err("uncontrolled, missing or fighting host");
        }
    }
    current()
}

pub(super) fn audit(
    t: &Trial,
    methods: &Methods,
    host: &CStr,
    current: impl Fn() -> Result<()>,
    report: &mut Value,
) -> Result<()> {
    let sample = &mut report["host"];
    inventory::sample(true, 1, methods, current, host, sample);
    let expected = expected(t.plan, &t.verified)?;
    inventory::baseline(&expected, sample, |_| false)?;
    Ok(())
}

fn expected(plan: Plan, verified: &[String]) -> Result<Value> {
    let mut expected = config()?;
    for (slot, id) in plan.steps.iter().zip(verified) {
        expected["initial_inventory"][format!("{:?}", slot.item())] = json!(id);
    }
    Ok(expected)
}

impl Control {
    #[cfg(feature = "volo-interaction")]
    pub(crate) fn with_scrolls(&self) -> Result<Value> {
        let plan = selected();
        let ids = self
            .manual
            .completed
            .get()
            .filter(|ids| ids.len() == plan.steps.len())
            .ok_or("unconfirmed Volo scroll inventory")?;
        expected(plan, ids)
    }

    pub(in crate::queries) fn sample(
        &self,
        probe: &Probe,
        before: Scope,
        generation: u64,
        methods: &Methods,
        host: &CStr,
        report: &mut Value,
    ) -> Result<()> {
        let current = || {
            if !probe.ready.load(Ordering::Acquire)
                || generation != probe.generation.load(Ordering::Acquire)
                || !probe.slots.owned()
                || scope(&probe.session, before.owner)? != before
            {
                return Err("changed scroll context");
            }
            Ok(())
        };
        let valid = probe
            .state
            .lock()
            .map_err(|_| "invalid story state")?
            .active
            .as_ref()
            .is_some_and(|a| {
                a.current(generation, probe.owners.hash_one(before.owner))
                    && a.thread == thread()
                    && a.table.complete()
            });
        if !valid {
            return Err("unconfirmed scroll mappings");
        }
        controlled(methods, host, current, report)?;
        let config = config()?;
        inventory::baseline(&config, report, |_| false)?;
        report["scrolls"] = if generation == 1 {
            self.arm(probe, before, report)
        } else {
            json!({"armed":false,"ready":false,
                "restored":self.retired.load(Ordering::Acquire)&&self.manual.completed.get().is_some()})
        };
        current()
    }

    fn campaign(&self, probe: &Probe) -> bool {
        let campaign = probe.client.read(sdk::CAMPAIGN, "", 0);
        config().is_ok_and(|v| {
            v["campaign"]
                .as_str()
                .is_some_and(|s| campaign.as_deref() == Some(s.as_bytes()))
        })
    }

    pub(crate) fn lifecycle(&self, probe: &Probe, event: &sdk::Event) {
        match event.kind {
            sdk::WORLD_ENTER => {
                let valid = event.value == 1 && self.campaign(probe);
                self.manual
                    .world
                    .store(if valid { event.generation } else { 0 }, Ordering::Release);
                if let Ok(mut state) = probe.state.lock() {
                    probe.enqueue(
                        &mut state,
                        crate::EVENT,
                        probe.generation.load(Ordering::Acquire),
                        json!({"scroll_world":{"world":event.generation,"campaign_matched":valid}}),
                    );
                }
            }
            sdk::WORLD_LEAVE | sdk::BEFORE_SAVE | sdk::SHUTDOWN => {
                self.manual.world.store(0, Ordering::Release);
                self.revoke(probe, "research world withdrawn");
            }
            sdk::RESEARCH => {
                let status = (|| {
                    if self.retired.load(Ordering::Acquire)
                        || !probe.ready.load(Ordering::Acquire)
                        || probe.generation.load(Ordering::Acquire) != 1
                        || !probe.slots.owned()
                        || !self.campaign(probe)
                    {
                        return Err("unconfirmed scroll world");
                    }
                    let mut state = self.trial.try_lock().map_err(|_| "scroll trial busy")?;
                    let trial = state
                        .as_mut()
                        .filter(|t| t.phase == Phase::Add && t.verified.is_empty())
                        .ok_or("no initial scroll baseline")?;
                    #[cfg(feature = "volo-interaction")]
                    let selector = probe.arrival.prepare_scrolls(probe, event)?;
                    #[cfg(not(feature = "volo-interaction"))]
                    let selector = event.value;
                    trial.plan = self
                        .manual
                        .accept(event.generation, selector, Instant::now())?;
                    drop(state);
                    let mut output = probe.state.try_lock().map_err(|_| "telemetry busy")?;
                    if output.pending.len() >= crate::PENDING_LIMIT {
                        return Err("no space for scroll request");
                    }
                    probe.enqueue(
                        &mut output,
                        crate::EVENT,
                        1,
                        json!({"scrolls":{"phase":"Request","accepted":true,
                        "world":event.generation,"selector":selector,"request":event.value}}),
                    );
                    self.runnable.store(true, Ordering::Release);
                    Ok(())
                })();
                if let Err(reason) = status {
                    self.log(probe,json!({"phase":"Request","accepted":false,"error":reason,"world":event.generation,"selector":event.value}));
                }
            }
            _ => {}
        }
    }
}

#[test]
fn selectors_cannot_authorize_themselves_or_cross_a_reload() {
    let gate = Gate::default();
    let now = Instant::now();
    assert!(gate.validate().is_err());
    assert!(gate.accept(1, 1, now).is_err());
    gate.world.store(1, Ordering::Release);
    for invalid in [0, 4, u64::MAX] {
        assert!(gate.accept(1, invalid, now).is_err())
    }
    assert!(gate.accept(2, 1, now).is_err());
    gate.accept(1, 1, now).unwrap();
    gate.validate().unwrap();
    assert!(gate.accept(1, 2, now).is_err());
    gate.world.store(2, Ordering::Release);
    assert!(gate.validate().is_err());
    assert!(gate.accept(2, 2, now).is_err());
}
