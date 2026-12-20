//! Observation of the nautiloid guide trigger. A candidate belongs
//! to one story generation and requires a separately confirmed Host world.
use super::*;
use crate::{
    observations::{CONDITIONS, IN_TRIGGER, Signature, TARGET_IN_TRIGGER, TELEPORT},
    scene::GUIDE_ENTRY,
};
use gatekit_sdk as sdk;
use std::{
    hash::BuildHasher,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64},
    },
};

#[cfg(feature = "guide-entry")]
mod entry;

#[derive(Default)]
pub(crate) struct Control {
    offered: Mutex<Option<Ticket>>,
    pending: AtomicBool,
    world: AtomicU64,
    #[cfg(feature = "guide-entry")]
    pub(crate) entry: entry::Gate,
}
#[derive(Clone, Copy)]
struct Ticket {
    stamp: u64,
    mapping: u64,
    candidate: [f32; 3],
}

fn fixture() -> Result<Value> {
    serde_json::from_str(include_str!("../../fixtures/nautiloid.json"))
        .map_err(|_| "invalid tutorial fixture")
}

fn eligible(config: &Value, report: &Value, generation: u64) -> Result<[f32; 3]> {
    let story = &report["dialogue"]["story"];
    let stage = &report["staging"];
    if generation == 0
        || config["host"] != report["GetHostCharacter"]
        || config["region"] != report["GetRegion"]
        || report["GetUserCount"] != 1
        || report["IsPlayer"] != 1
        || report["dialogue"]["generation"] != generation
        || stage["generation"] != generation
        || stage["completed"] != true
        || stage["IsControlled"] != 1
        || stage["anchor"] != GUIDE_ENTRY
        || stage["position"] != stage["valid"]
        || ["query", "definition", "adapter"]
            .iter()
            .any(|name| story[name]["shape_match"] != true)
    {
        return Err("unconfirmed host, guide or story mapping");
    }
    let xyz = |v: &Value| {
        serde_json::from_value::<[f32; 3]>(v.clone()).map_err(|_| "invalid trigger coordinates")
    };
    let point = xyz(&stage["valid"])?;
    if point != xyz(&config["anchor"])? || !point.iter().all(|v| v.is_finite()) {
        return Err("unexpected guide entry point");
    }
    Ok(point)
}

impl Control {
    pub(crate) fn changed(&self) {
        self.pending.store(false, Ordering::Release);
        #[cfg(feature = "guide-entry")]
        self.entry.expire();
        if let Ok(mut lock) = self.offered.lock() {
            *lock = None;
        }
    }
    pub(crate) fn lifecycle(&self, probe: &Probe, event: &sdk::Event) {
        match event.kind {
            #[cfg(feature = "guide-entry")]
            sdk::RESEARCH => self.entry.request(probe, event),
            #[cfg(feature = "guide-entry")]
            sdk::BEFORE_SAVE => self.entry.expire(),
            sdk::WORLD_ENTER => {
                let campaign = probe.client.read(sdk::CAMPAIGN, "", 0);
                let valid = event.value == 1
                    && event.generation != 0
                    && fixture().is_ok_and(|v| {
                        v["campaign"]
                            .as_str()
                            .is_some_and(|s| campaign.as_deref() == Some(s.as_bytes()))
                    });
                self.world
                    .store(if valid { event.generation } else { 0 }, Ordering::Release);
                if valid {
                    self.pending.store(true, Ordering::Release);
                }
            }
            sdk::WORLD_LEAVE | sdk::SHUTDOWN => {
                self.world.store(0, Ordering::Release);
                self.changed();
            }
            _ => (),
        }
    }
    pub(in crate::queries) fn offer(
        &self,
        probe: &Probe,
        scope: Scope,
        mapping: u64,
        report: &Value,
    ) {
        let Ok(config) = fixture() else { return };
        let Ok(candidate) = eligible(&config, report, mapping) else {
            return;
        };
        if let Ok(mut lock) = self.offered.lock() {
            *lock = Some(Ticket {
                stamp: probe.owners.hash_one(scope),
                mapping,
                candidate,
            });
            self.pending.store(true, Ordering::Release);
        }
    }
    pub(crate) fn drained(&self, probe: &Probe, owner: usize) {
        #[cfg(feature = "guide-entry")]
        self.entry.advance(probe, owner);
        if !self.pending.swap(false, Ordering::AcqRel) {
            return;
        }
        let world = self.world.load(Ordering::Acquire);
        if world == 0 {
            return;
        }
        let Some(t) = self.offered.lock().ok().and_then(|mut lock| lock.take()) else {
            return;
        };
        let mut row =
            json!({"mapping":t.mapping,"world":world,"completed":false,"candidate":t.candidate});
        match self.check(probe, owner, t, world, &mut row) {
            Ok(_) => {
                row["completed"] = json!(true);
                #[cfg(feature = "guide-entry")]
                self.entry.offer(t, world, &mut row);
            }
            Err(e) => row["error"] = json!(e),
        }
        if let Ok(mut state) = probe.state.lock() {
            probe.enqueue(&mut state, crate::EVENT, t.mapping, json!({"guide":row}));
        }
    }
    fn check(
        &self,
        probe: &Probe,
        owner: usize,
        t: Ticket,
        world: u64,
        out: &mut Value,
    ) -> Result<(Scope, Methods, CString)> {
        let initial = scope(&probe.session, owner)?;
        let current = || {
            if self.world.load(Ordering::Acquire) != world
                || !probe.ready.load(Ordering::Acquire)
                || probe.generation.load(Ordering::Acquire) != t.mapping
                || !probe.slots.owned()
                || probe.owners.hash_one(initial) != t.stamp
                || scope(&probe.session, owner)? != initial
            {
                return Err("stale tutorial observation");
            }
            Ok(())
        };
        current()?;
        if !probe
            .state
            .lock()
            .map_err(|_| "missing probe state")?
            .active
            .as_ref()
            .is_some_and(|a| {
                a.current(t.mapping, probe.owners.hash_one(owner))
                    && a.thread == thread()
                    && a.table.complete()
            })
        {
            return Err("guide mapping mismatch");
        }
        let methods = Methods::resolve(&probe.session)?;
        let config = fixture()?;
        let mut sample = json!({});
        let host = inspect(&methods, current, &mut sample)?;
        out["host"] = sample;
        out["campaign"] = config["campaign"].clone();
        if out["host"]["GetRegion"] != config["region"] || config["host"] != guid(&host)? {
            return Err("unexpected host");
        }
        let trigger = CString::new(GUIDE_ENTRY).map_err(|_| "invalid guide trigger")?;
        let mut checked = true;
        for op in [
            Read::Template,
            Read::Controlled,
            Read::InCombat,
            Read::OnStage,
        ] {
            out["step"] = json!(op.name());
            current()?;
            let mut args = Arguments::new(&methods);
            let val = args.read(op, &[&host])?[1];
            current()?;
            if op == Read::Template {
                out[op.name()] = json!(guid(&text(&val)?)?);
                if out[op.name()] != config["template"] {
                    return Err("unexpected host template");
                }
            } else {
                let flag = val.value as i32;
                if !matches!(flag, 0 | 1) {
                    return Err("invalid host condition");
                }
                out[op.name()] = json!(flag);
                checked &= flag == i32::from(op != Read::InCombat);
            }
        }
        out["step"] = json!(TELEPORT.name());
        out["row"] = target(probe, initial, TELEPORT)?;
        current()?;
        let point =
            staging::position(&Arguments::new(&methods).read(Read::Position, &[&trigger])?[1..])?;
        current()?;
        if point != t.candidate || staging::find(&methods, point, &host)? != t.candidate {
            return Err("guide point changed");
        }
        let mut flag = |s: Signature, inputs: &[Input<'_>], wanted: i32| -> Result<()> {
            out["step"] = json!(s.name());
            current()?;
            let mut args = Arguments::new(&methods);
            let bits = args
                .invoke(methods.query, s.handle(), s.types(), inputs)?
                .last()
                .ok_or("missing guide condition")?
                .value as i32;
            current()?;
            if !matches!(bits, 0 | 1) {
                return Err("invalid guide condition");
            }
            out[s.name()] = json!(bits);
            checked &= bits == wanted;
            Ok(())
        };
        use Input::{Real, Text};
        for s in CONDITIONS {
            flag(s, &[Text(&host)], i32::from(s.name() == "CanMove"))?;
        }
        #[cfg(feature = "guide-entry")]
        flag(crate::observations::RESERVED, &[Text(&host)], 0)?;
        flag(IN_TRIGGER, &[Text(&host), Text(&trigger)], 0)?;
        let [x, y, z] = point;
        flag(
            TARGET_IN_TRIGGER,
            &[Real(x), Real(y), Real(z), Text(&trigger)],
            1,
        )?;
        out["eligible"] = json!(checked);
        current()?;
        Ok((initial, methods, host))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_candidate_follows_current_mapping_only_with_confirmed_actor_trigger_and_nodes() {
        let c = fixture().unwrap();
        let report = json!({"GetHostCharacter":c["host"],"GetRegion":c["region"],"GetUserCount":1,"IsPlayer":1,
        "dialogue":{"generation":2,"story":{"query":{"shape_match":true},"definition":{"shape_match":true},"adapter":{"shape_match":true}}},
        "staging":{"generation":2,"completed":true,"IsControlled":1,"anchor":GUIDE_ENTRY,"position":c["anchor"],"valid":c["anchor"]}});
        assert!(eligible(&c, &report, 2).is_ok());
        assert!(eligible(&c, &report, 1).is_err());
        for key in [
            "GetHostCharacter",
            "GetRegion",
            "GetUserCount",
            "IsPlayer",
            "dialogue",
            "staging",
        ] {
            let mut changed = report.clone();
            changed[key] = Value::Null;
            assert!(eligible(&c, &changed, 2).is_err());
        }
        for key in ["anchor", "valid", "generation", "position", "IsControlled"] {
            let mut changed = report.clone();
            changed["staging"][key] = Value::Null;
            assert!(eligible(&c, &changed, 2).is_err());
        }
    }
}
