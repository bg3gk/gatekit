//! One explicitly requested comparison. The controlled hero is read-only.
//! Only the new character returned by CreateAt may receive an item.
use super::*;
use crate::{
    kit::Item,
    observations::{ADDED, EQUIPPED},
};
use driver::View;
use gatekit_sdk as sdk;
use gear::{Command, Game};
use std::{
    sync::{OnceLock, atomic::AtomicU64},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Request {
    world: AtomicU64,
    started: OnceLock<Instant>,
    pub(super) dispatch: Mutex<()>,
}

#[cfg(test)]
mod tests;

impl Request {
    fn authorize(&self, world: u64, selector: u64) -> Result<()> {
        if selector != 1 || world != 1 || self.world.load(Ordering::Acquire) != world {
            return Err("expected selector 1 in the first local world");
        }
        self.started
            .set(Instant::now())
            .map_err(|_| "comparison already requested")
    }

    pub(super) fn current(&self) -> Result<()> {
        if self.world.load(Ordering::Acquire) != 1
            || !self
                .started
                .get()
                .is_some_and(|start| start.elapsed() <= Duration::from_secs(10))
        {
            return Err("comparison request expired");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Step {
    Give,
    Added,
    Equip,
    Equipped,
    Check,
}
impl Step {
    pub(super) fn runnable(self) -> bool {
        matches!(self, Self::Give | Self::Equip | Self::Check)
    }
}

pub(super) fn item_event(id: u32) -> bool {
    id == ADDED.handle() || id == EQUIPPED.handle()
}

#[derive(Clone, Debug)]
pub(super) struct Daggers {
    hero: String,
    original: String,
    issued: Option<String>,
}

fn key(value: &str) -> Result<CString> {
    CString::new(value).map_err(|_| "invalid dagger identity")
}

fn weapon(
    game: &impl Game,
    actor: &CStr,
    expected: &str,
    equipped: bool,
    out: &mut Value,
) -> Result<CString> {
    let root = key(Item::Dagger.root())?;
    let count = game.count(&root, actor)?;
    out["count"] = json!(count);
    if count != 1 {
        return Err("expected one dagger");
    }
    let item = game.id(Read::FindItem, &[&root, actor])?;
    let id = guid(&item)?;
    let template = game.id(Read::Template, &[&item])?;
    let owner = game.id(Read::Owner, &[&item])?;
    out["instance"] = json!(id);
    out["template"] = json!(guid(&template)?);
    out["owner"] = json!(guid(&owner)?);
    if id != expected || guid(&template)? != Item::Dagger.root() || guid(&owner)? != guid(actor)? {
        return Err("dagger instance, template or owner changed");
    }
    if equipped {
        let actual = game.id(Read::EquippedItem, &[actor, c"Melee Main Weapon"])?;
        out["melee_main"] = json!(guid(&actual)?);
        if guid(&actual)? != id {
            return Err("dagger is not in the melee main hand");
        }
    }
    Ok(item)
}

impl Daggers {
    pub(super) fn new(config: &Value) -> Result<Self> {
        Ok(Self {
            hero: config["host"].as_str().ok_or("missing host")?.into(),
            original: config["initial_inventory"]["Dagger"]
                .as_str()
                .ok_or("missing original dagger")?
                .into(),
            issued: None,
        })
    }

    pub(super) fn hero(
        &self,
        view: &View,
        game: &impl Game,
        host: &CStr,
        out: &mut Value,
    ) -> Result<()> {
        if guid(host)? != self.hero {
            return Err("different control actor");
        }
        for (op, expected) in [
            (Read::Controlled, 1),
            (Read::OnStage, 1),
            (Read::InCombat, 0),
        ] {
            let flag = view.flag(op, host)?;
            out[op.name()] = json!(flag);
            if flag != expected {
                return Err("control actor unavailable");
            }
        }
        weapon(game, host, &self.original, true, out)?;
        Ok(())
    }

    pub(super) fn restored(
        &self,
        view: &View,
        game: &impl Game,
        host: &CStr,
        out: &mut Value,
    ) -> Result<()> {
        self.hero(view, game, host, &mut out["control"])?;
        let item = self.issued.as_deref().ok_or("missing issued dagger")?;
        let exists = view.flag(Read::Exists, &key(item)?)?;
        out["temporary_item"] = json!({"instance":item,"Exists":exists});
        if exists != 0 {
            return Err("temporary dagger survived reload");
        }
        Ok(())
    }
}

impl Trial {
    fn item_signal(&mut self, event: &gear::Signal) -> Result<bool> {
        let actor = self.instance.as_deref().ok_or("missing temporary actor")?;
        match self.phase {
            Phase::Gear(Step::Added)
                if event.id == ADDED.handle()
                    && event.template.as_deref() == Some(Item::Dagger.root()) =>
            {
                if actor == self.host
                    || event.actor != actor
                    || self.daggers.issued.is_some()
                    || [
                        actor,
                        self.host.as_str(),
                        self.daggers.original.as_str(),
                        Item::Dagger.root(),
                        TEMPLATE,
                    ]
                    .contains(&event.item.as_str())
                {
                    return Err("wrong dagger target or reused identity");
                }
                self.daggers.issued = Some(event.item.clone());
                self.phase = Phase::Gear(Step::Equip);
            }
            Phase::Gear(Step::Equipped)
                if event.id == EQUIPPED.handle()
                    && self.daggers.issued.as_ref() == Some(&event.item) =>
            {
                if event.actor != actor {
                    return Err("wrong equipped owner");
                }
                self.phase = Phase::Gear(Step::Check);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn action(
        &self,
        step: Step,
        game: &impl Game,
        out: &mut Value,
        reserve: impl FnOnce(Phase) -> Result<()>,
    ) -> Result<()> {
        let actor = self.instance.as_deref().ok_or("missing temporary actor")?;
        if self.phase != Phase::Gear(step)
            || actor == self.host
            || actor == self.daggers.hero
            || actor == TEMPLATE
        {
            return Err("invalid comparison recipient");
        }
        let actor = key(actor)?;
        match step {
            Step::Give => {
                let root = key(Item::Dagger.root())?;
                let count = game.count(&root, &actor)?;
                out["count"] = json!(count);
                if count != 0 || self.daggers.issued.is_some() {
                    return Err("temporary actor already holds a dagger");
                }
                reserve(Phase::Gear(Step::Added))?;
                game.command(&actor, Command::Add(&root))
            }
            Step::Equip | Step::Check => {
                let id = self.daggers.issued.as_deref().ok_or("unconfirmed dagger")?;
                let item = weapon(game, &actor, id, step == Step::Check, out)?;
                if step == Step::Equip {
                    reserve(Phase::Gear(Step::Equipped))?;
                    game.command(&actor, Command::Equip(&item))
                } else {
                    reserve(Phase::Complete)
                }
            }
            _ => Err("missing item event"),
        }
    }
}

impl Control {
    pub(super) fn advance(
        &self,
        t: &Trial,
        step: Step,
        view: &View,
        game: &impl Game,
        report: &mut Value,
    ) -> Result<()> {
        report["instance"] = json!(t.instance);
        report["phase"] = json!(format!("{step:?}"));
        view.verify(t, report)?;
        let actor = key(t.instance.as_deref().ok_or("missing temporary actor")?)?;
        for op in [Read::Player, Read::Controlled, Read::InCombat] {
            let flag = view.flag(op, &actor)?;
            report[op.name()] = json!(flag);
            if flag != 0 {
                return Err("temporary actor is controlled or fighting");
            }
        }
        // Reserve the wait state before dispatch. A nested event can satisfy
        // it immediately, but cannot cause this command to be issued twice.
        t.action(step, game, &mut report["item"], |next| {
            let mut q = self.trial.lock().map_err(|_| "invalid comparison trial")?;
            let current = q
                .as_mut()
                .filter(|s| s.phase == t.phase && s.instance == t.instance)
                .ok_or("stale comparison phase")?;
            self.request.current()?;
            if self.retired.load(Ordering::Acquire) {
                return Err("retired comparison");
            }
            current.phase = next;
            if next == Phase::Complete {
                self.retired.store(true, Ordering::Release);
            }
            Ok(())
        })
    }

    pub(super) fn capture_item(
        &self,
        probe: &Probe,
        owner: usize,
        id: u32,
        args: usize,
    ) -> Option<Event> {
        let stamp = {
            let q = self.trial.lock().ok()?;
            let t = q.as_ref()?;
            if !(id == ADDED.handle() && t.phase == Phase::Gear(Step::Added)
                || id == EQUIPPED.handle() && t.phase == Phase::Gear(Step::Equipped))
            {
                return None;
            }
            t.stamp
        };
        let signal = self
            .request
            .current()
            .and_then(|_| self.check(probe, owner, stamp))
            .and_then(|_| gear::signal(id, args));
        match signal {
            Ok(event) => Some(Event::Gear(event)),
            Err(reason) => {
                self.revoke(probe, reason);
                None
            }
        }
    }

    pub(super) fn observe_item(&self, probe: &Probe, event: gear::Signal) {
        let accepted = {
            let Ok(mut q) = self.trial.lock() else { return };
            let Some(t) = q.as_mut() else { return };
            t.item_signal(&event)
        };
        match accepted {
            Ok(true) => {
                Self::log(
                    probe,
                    json!({"event":if event.id==ADDED.handle(){"TemplateAddedTo"}else{"Equipped"},
                    "instance":event.actor,"item":event.item,"value":event.template}),
                );
                self.runnable.store(true, Ordering::Release);
            }
            Err(reason) => self.revoke(probe, reason),
            _ => (),
        }
    }

    fn campaign(probe: &Probe) -> bool {
        let campaign = probe.client.read(sdk::CAMPAIGN, "", 0);
        serde_json::from_slice::<Value>(inventory::EXPERIMENT).is_ok_and(|config| {
            config["campaign"]
                .as_str()
                .is_some_and(|s| campaign.as_deref() == Some(s.as_bytes()))
        })
    }

    pub(crate) fn lifecycle(&self, probe: &Probe, event: &sdk::Event) {
        match event.kind {
            sdk::WORLD_ENTER => {
                let valid = event.value == 1 && event.generation == 1 && Self::campaign(probe);
                self.request
                    .world
                    .store(if valid { 1 } else { 0 }, Ordering::Release);
                if valid {
                    Self::log(
                        probe,
                        json!({"phase":"World","campaign_matched":true,"world":event.generation}),
                    );
                }
            }
            sdk::WORLD_LEAVE | sdk::BEFORE_SAVE | sdk::SHUTDOWN => {
                self.request.world.store(0, Ordering::Release);
                self.revoke(probe, "research world withdrawn");
            }
            sdk::RESEARCH => {
                let status = (|| {
                    if self.retired.load(Ordering::Acquire)
                        || !probe.ready.load(Ordering::Acquire)
                        || probe.generation.load(Ordering::Acquire) != 1
                        || !probe.slots.owned()
                        || !Self::campaign(probe)
                    {
                        return Err("unconfirmed comparison world");
                    }
                    let trial = self.trial.try_lock().map_err(|_| "actor trial busy")?;
                    if !trial.as_ref().is_some_and(|t| t.phase == Phase::Ready) {
                        return Err("no ready comparison");
                    }
                    let mut state = probe.state.try_lock().map_err(|_| "telemetry busy")?;
                    if state.pending.len() >= crate::PENDING_LIMIT {
                        return Err("comparison telemetry full");
                    }
                    self.request.authorize(event.generation, event.value)?;
                    probe.enqueue(&mut state,crate::EVENT,1,json!({"actor":{"phase":"Request","accepted":true,"world":event.generation,"selector":event.value}}));
                    self.runnable.store(true, Ordering::Release);
                    Ok(())
                })();
                if let Err(error) = status {
                    Self::log(
                        probe,
                        json!({"phase":"Request","accepted":false,"world":event.generation,"selector":event.value,"error":error}),
                    );
                }
            }
            _ => (),
        }
    }
}
