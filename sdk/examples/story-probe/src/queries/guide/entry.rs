//! Explicit one-shot entry into the stock guide trigger. No public call
//! takes coordinates, resource names, actor IDs or client pointers.
use super::*;
use crate::observations::{
    DIALOG_ENDED, DIALOG_JOINED, DIALOG_STARTED, ENTER_TRIGGER, RESERVED, UNLOADING,
};
use std::time::{Duration, Instant};

mod events;
#[cfg(test)]
mod tests;

const ENTER: u64 = 1;
// The inspector's longest observation window. An idle story engine may
// miss that window. Never let an old request fire in a later encounter.
const LEASE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
struct Target {
    ticket: Ticket,
    world: u64,
}

impl Target {
    fn matches(&self, world: u64, mapping: u64) -> bool {
        self.world == world && self.ticket.mapping == mapping
    }
    fn row(self, phase: &str) -> Value {
        json!({"phase":phase,"mapping":self.ticket.mapping,"world":self.world})
    }
    fn current(&self, probe: &Probe, owner: usize) -> Result<Scope> {
        let s = scope(&probe.session, owner)?;
        if !probe.ready.load(Ordering::Acquire)
            || !self.matches(
                probe.guide.world.load(Ordering::Acquire),
                probe.generation.load(Ordering::Acquire),
            )
            || probe.owners.hash_one(s) != self.ticket.stamp
            || !probe.slots.owned()
        {
            return Err("expired entry owner or world");
        }
        Ok(s)
    }
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Queued,
    Calling,
    Observing,
}

#[derive(Default)]
struct Trial {
    target: Option<Target>,
    issued: Option<Instant>,
    phase: Phase,
    observed: usize,
}

fn starting_point(row: &Value) -> bool {
    let point = |v: &Value| serde_json::from_value::<[f32; 3]>(v.clone()).ok();
    fixture().is_ok_and(|config| {
        point(&config["origin"])
            .is_some_and(|origin| point(&row["host"]["GetPosition"]) == Some(origin))
    }) && row["eligible"] == true
        && row["IsSpeakerReserved"] == 0
}

impl Trial {
    fn offer(&mut self, target: Target, row: &mut Value) {
        let valid = starting_point(row);
        let initial = valid && target.world == 1 && self.issued.is_none();
        row["ready"] = json!(initial);
        if initial {
            self.target = Some(target);
        } else if self.issued.is_some()
            && let Some(previous) = self.target
        {
            row["restored"] = json!(
                valid
                    && target.world > previous.world
                    && target.ticket.mapping > previous.ticket.mapping
                    && self.phase == Phase::Idle
            );
        }
    }
    fn queue(&mut self, world: u64, mapping: u64, now: Instant) -> Result<()> {
        if self.issued.is_some() || self.phase != Phase::Idle {
            return Err("entry already requested");
        }
        if !self.target.is_some_and(|t| t.matches(world, mapping)) {
            return Err("no matching guide observation");
        }
        self.issued = Some(now);
        self.phase = Phase::Queued;
        Ok(())
    }
    fn expire(&mut self) {
        self.phase = Phase::Idle;
        if self.issued.is_none() {
            self.target = None;
        }
    }
    fn can_apply(&self, now: Instant) -> bool {
        self.phase == Phase::Calling
            && self
                .issued
                .is_some_and(|issued| now.saturating_duration_since(issued) <= LEASE)
    }
}

#[derive(Default)]
pub(crate) struct Gate {
    trial: Mutex<Trial>,
    pending: AtomicBool,
    listening: AtomicBool,
}

fn log(probe: &Probe, mapping: u64, row: Value) {
    if let Ok(mut state) = probe.state.lock() {
        probe.enqueue(&mut state, crate::EVENT, mapping, json!({"entry":row}));
    }
}

impl Gate {
    pub(super) fn expire(&self) {
        self.pending.store(false, Ordering::Release);
        self.listening.store(false, Ordering::Release);
        if let Ok(mut trial) = self.trial.lock() {
            trial.expire();
        }
    }
    pub(super) fn offer(&self, ticket: Ticket, world: u64, row: &mut Value) {
        if let Ok(mut trial) = self.trial.lock() {
            trial.offer(Target { ticket, world }, row);
        }
    }
    pub(super) fn request(&self, probe: &Probe, event: &sdk::Event) {
        let world = event.generation;
        let mapping = probe.generation.load(Ordering::Acquire);
        let mut row =
            json!({"phase":"Request","world":world,"mapping":mapping,"selector":event.value});
        let result = (|| {
            let config = fixture()?;
            let campaign = probe.client.read(sdk::CAMPAIGN, "", 0);
            if event.value != ENTER
                || world == 0
                || !probe.ready.load(Ordering::Acquire)
                || !probe.slots.owned()
                || probe.guide.world.load(Ordering::Acquire) != world
                || !config["campaign"]
                    .as_str()
                    .is_some_and(|id| campaign.as_deref() == Some(id.as_bytes()))
            {
                return Err("unconfirmed research request");
            }
            let mut trial = self.trial.try_lock().map_err(|_| "entry busy")?;
            trial.queue(world, mapping, Instant::now())?;
            drop(trial);
            row["accepted"] = json!(true);
            let mut state = probe.state.try_lock().map_err(|_| "telemetry busy")?;
            if state.pending.len() >= crate::PENDING_LIMIT {
                return Err("no capacity for the entry request");
            }
            probe.enqueue(&mut state, crate::EVENT, mapping, json!({"entry":row}));
            self.pending.store(true, Ordering::Release);
            Ok(())
        })();
        if let Err(e) = result {
            row["accepted"] = json!(false);
            row["error"] = json!(e);
            log(probe, mapping, row);
        }
    }

    pub(super) fn advance(&self, probe: &Probe, owner: usize) {
        if !self.pending.swap(false, Ordering::AcqRel) {
            return;
        }
        let (target, apply) = {
            let Ok(mut trial) = self.trial.lock() else {
                return;
            };
            let Some(target) = trial.target else { return };
            let apply = match trial.phase {
                Phase::Queued => {
                    trial.phase = Phase::Calling;
                    true
                }
                Phase::Observing => false,
                _ => return,
            };
            (target, apply)
        };
        let mut row = target.row(if apply { "Entry" } else { "Position" });
        let result = if apply {
            self.enter(probe, owner, target, &mut row)
        } else {
            position(probe, owner, target, &mut row)
        };
        row["completed"] = json!(result.is_ok());
        if let Err(reason) = result {
            row["error"] = json!(reason);
            if apply {
                self.expire();
            }
        } else if apply
            && let Ok(mut trial) = self.trial.lock()
            && trial.phase == Phase::Calling
        {
            trial.phase = Phase::Observing;
            if trial.observed > 0 {
                self.pending.store(true, Ordering::Release);
            }
        }
        log(probe, target.ticket.mapping, row);
    }

    fn enter(&self, probe: &Probe, owner: usize, target: Target, row: &mut Value) -> Result<()> {
        if !self
            .trial
            .lock()
            .map_err(|_| "trial unavailable")?
            .can_apply(Instant::now())
        {
            return Err("entry lease expired");
        }
        target.current(probe, owner)?;
        let t = target.ticket;
        row["before"] = json!({"mapping":t.mapping,"world":target.world,"candidate":t.candidate});
        let before = &mut row["before"];
        let (s, methods, host) = probe.guide.check(probe, owner, t, target.world, before)?;
        before["completed"] = json!(true);
        if !starting_point(before) {
            return Err("guide baseline changed");
        }
        let callback = call(&probe.session, s, TELEPORT)?;
        if !self
            .trial
            .lock()
            .map_err(|_| "trial unavailable")?
            .can_apply(Instant::now())
        {
            return Err("entry lease expired");
        }
        target.current(probe, owner)?;
        self.listening.store(true, Ordering::Release);
        row["step"] = json!(TELEPORT.name());
        dispatch(&methods, callback, &host, t.candidate)?;
        row["returned"] = json!(true);
        target.current(probe, owner)?;
        Ok(())
    }
}

fn dispatch(methods: &Methods, callback: Query, host: &CStr, [x, y, z]: [f32; 3]) -> Result<()> {
    use Input::{Integer, Real, Text};
    Arguments::new(methods).invoke(
        callback,
        TELEPORT.handle(),
        TELEPORT.types(),
        &[
            Text(host),
            Real(x),
            Real(y),
            Real(z),
            Text(c""),
            Integer(0),
            Integer(0),
            Integer(0),
            Integer(0),
            Integer(1),
        ],
    )?;
    Ok(())
}

fn position(probe: &Probe, owner: usize, target: Target, row: &mut Value) -> Result<()> {
    let current = || target.current(probe, owner).map(drop);
    current()?;
    let methods = Methods::resolve(&probe.session)?;
    let config = fixture()?;
    let mut actor = json!({});
    let host = inspect(&methods, current, &mut actor)?;
    row["host"] = actor;
    if guid(&host)? != config["host"] || row["host"]["GetRegion"] != config["region"] {
        return Err("host changed after entry");
    }
    let trigger = CString::new(GUIDE_ENTRY).map_err(|_| "invalid guide trigger")?;
    use Input::Text;
    for (s, args) in [
        (IN_TRIGGER, &[Text(&host), Text(&trigger)][..]),
        (RESERVED, &[Text(&host)][..]),
    ] {
        current()?;
        let flag = Arguments::new(&methods)
            .invoke(methods.query, s.handle(), s.types(), args)?
            .last()
            .ok_or("missing guide flag")?
            .value as i32;
        if !matches!(flag, 0 | 1) {
            return Err("invalid guide flag");
        }
        row[s.name()] = json!(flag);
    }
    current()
}
