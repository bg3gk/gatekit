//! A single, opt-in teleport of the existing stock speaker. Never move
//! the player, change a flag or set the stage. Conversation requests
//! require a separate build and explicit commands after arrival.
use super::*;
use crate::observations::{ENTERED, TELEPORTED, UNLOADING};
use std::{
    sync::{Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};
#[cfg(feature = "volo-interaction")]
pub(crate) mod interaction;

#[derive(Default, Debug, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Queued,
    Calling,
    Observing,
    Closed,
}

#[derive(Default)]
struct Trial {
    phase: Phase,
    stamp: Option<u64>,
    issued: Option<Instant>,
    local: bool,
    signals: usize,
    #[cfg(feature = "volo-interaction")]
    interaction: interaction::Inspection,
}

impl Trial {
    fn request(&mut self, selector: u64, world: u64, mapping: u64, now: Instant) -> Result<()> {
        if self.phase != Phase::Idle
            || self.stamp.is_none()
            || !self.local
            || selector != 1
            || world != 1
            || mapping != 1
        {
            return Err("not the offered Volo arrival");
        }
        self.phase = Phase::Queued;
        self.issued = Some(now);
        Ok(())
    }

    fn current(&self, stamp: u64, now: Instant) -> bool {
        self.local
            && self.stamp == Some(stamp)
            && matches!(self.phase, Phase::Calling | Phase::Observing)
            && self
                .issued
                .is_some_and(|at| now.saturating_duration_since(at) <= Duration::from_secs(10))
    }
}

#[derive(Default)]
pub(crate) struct Gate {
    trial: Mutex<Trial>,
    pending: AtomicBool,
    listening: AtomicBool,
}

fn log(probe: &Probe, row: Value) {
    if let Ok(mut state) = probe.state.lock() {
        probe.enqueue(
            &mut state,
            crate::EVENT,
            probe.generation.load(Ordering::Acquire),
            json!({"arrival":row}),
        );
    }
}

fn campaign(probe: &Probe) -> bool {
    let expected = serde_json::from_slice::<Value>(inventory::EXPERIMENT);
    let current = probe.client.read(sdk::CAMPAIGN, "", 0);
    expected.is_ok_and(|v| {
        v["campaign"]
            .as_str()
            .is_some_and(|id| current.as_deref() == Some(id.as_bytes()))
    })
}

impl Gate {
    pub(in crate::queries) fn offer(&self, probe: &Probe, before: Scope) {
        if let Ok(mut trial) = self.trial.lock()
            && trial.phase == Phase::Idle
        {
            trial.stamp = Some(probe.owners.hash_one(before));
        }
    }

    pub(crate) fn expire(&self) {
        self.pending.store(false, Ordering::Release);
        self.listening.store(false, Ordering::Release);
        if let Ok(mut trial) = self.trial.lock() {
            trial.phase = Phase::Closed;
            trial.local = false;
        }
    }

    pub(crate) fn lifecycle(&self, probe: &Probe, event: &sdk::Event) {
        match event.kind {
            sdk::WORLD_ENTER => {
                let valid = event.generation == 1 && event.value == 1 && campaign(probe);
                if let Ok(mut trial) = self.trial.lock() {
                    trial.local = valid && trial.phase == Phase::Idle;
                }
            }
            sdk::WORLD_LEAVE | sdk::BEFORE_SAVE | sdk::SHUTDOWN => self.expire(),
            sdk::RESEARCH => {
                let mapping = probe.generation.load(Ordering::Acquire);
                let mut row = json!({"phase":"Request","mapping":mapping,"world":event.generation,"selector":event.value});
                let result = (|| {
                    if !probe.ready.load(Ordering::Acquire)
                        || !probe.slots.owned()
                        || !campaign(probe)
                    {
                        return Err("unexpected arrival owner");
                    }
                    let mut trial = self.trial.try_lock().map_err(|_| "arrival busy")?;
                    #[cfg(feature = "volo-interaction")]
                    if matches!(event.value, 3 | 4)
                        || cfg!(feature = "volo-dialog") && matches!(event.value, 5..=9)
                        || cfg!(feature = "volo-rehearsal") && event.value == 10
                    {
                        row["phase"] = json!("Inspect");
                        trial.inspect(probe, event, mapping)?;
                    } else {
                        trial.request(event.value, event.generation, mapping, Instant::now())?;
                    }
                    #[cfg(not(feature = "volo-interaction"))]
                    trial.request(event.value, event.generation, mapping, Instant::now())?;
                    drop(trial);
                    let mut state = probe
                        .state
                        .try_lock()
                        .map_err(|_| "arrival telemetry busy")?;
                    if state.pending.len() >= crate::PENDING_LIMIT {
                        return Err("no arrival telemetry capacity");
                    }
                    row["accepted"] = json!(true);
                    probe.enqueue(&mut state, crate::EVENT, mapping, json!({"arrival":row}));
                    self.pending.store(true, Ordering::Release);
                    Ok(())
                })();
                if let Err(reason) = result {
                    row["accepted"] = json!(false);
                    row["error"] = json!(reason);
                    log(probe, row);
                }
            }
            _ => {}
        }
    }

    fn current(&self, probe: &Probe, owner: usize) -> Result<Scope> {
        let s = scope(&probe.session, owner)?;
        if !probe.ready.load(Ordering::Acquire)
            || probe.generation.load(Ordering::Acquire) != 1
            || !probe.slots.owned()
            || !self
                .trial
                .lock()
                .map_err(|_| "arrival unavailable")?
                .current(probe.owners.hash_one(s), Instant::now())
        {
            return Err("expired arrival owner, world or lease");
        }
        Ok(s)
    }

    pub(crate) fn drained(&self, probe: &Probe, owner: usize) {
        if !self.pending.swap(false, Ordering::AcqRel) {
            return;
        }
        #[cfg(feature = "volo-interaction")]
        if self.read_interaction(probe, owner) {
            return;
        }
        let apply = {
            let Ok(mut trial) = self.trial.lock() else {
                return;
            };
            match trial.phase {
                Phase::Queued => {
                    trial.phase = Phase::Calling;
                    true
                }
                Phase::Observing => false,
                _ => return,
            }
        };
        let mut row = json!({"phase":if apply{"Move"}else{"Position"}});
        let result = self.inspect(probe, owner, apply, &mut row);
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
            // One observation after returning to the scheduler. Further
            // observations require an accepted movement event for this UUID.
            self.pending.store(true, Ordering::Release);
        } else if !apply {
            #[cfg(feature = "volo-interaction")]
            self.positioned();
        }
        log(probe, row);
    }

    fn confirmed(&self, probe: &Probe, owner: usize) -> Result<Scope> {
        let before = self.current(probe, owner)?;
        let active = probe
            .state
            .lock()
            .map_err(|_| "arrival state unavailable")?
            .active
            .as_ref()
            .is_some_and(|a| {
                a.current(1, probe.owners.hash_one(owner))
                    && a.thread == thread()
                    && a.table.complete()
            });
        if !active {
            return Err("arrival mapping changed");
        }
        Ok(before)
    }

    fn inspect(&self, probe: &Probe, owner: usize, apply: bool, row: &mut Value) -> Result<()> {
        let before = self.confirmed(probe, owner)?;
        let current = || self.current(probe, owner).map(drop);
        let methods = Methods::resolve(&probe.session)?;
        let mut host = json!({});
        let hero = inspect(&methods, current, &mut host)?;
        inventory::sample(true, 1, &methods, current, &hero, &mut host);
        current()?;
        let config: Value = serde_json::from_slice(inventory::EXPERIMENT)
            .map_err(|_| "invalid inventory experiment")?;
        inventory::baseline(&config, &host, |_| false)?;
        host["dialogue"] = dialogue::sample(probe, before, 1, &methods, current);
        current()?;
        host["staging"] = staging::sample(probe, before, 1, &methods, current, &hero, &host);
        current()?;
        let mut out = json!({"generation":1});
        let volo = CString::new(VOLO).map_err(|_| "invalid Volo reference")?;
        if apply {
            if !sample(probe, before, &methods, current, &hero, &host, &mut out)? {
                return Err("arrival eligibility changed");
            }
            row["preflight"] = out;
            row["valid"] = host["staging"]["valid"].clone();
            row["hero"] = host["GetHostCharacter"].clone();
            let callback = call(&probe.session, before, TO_ACTOR)?;
            current()?;
            self.listening.store(true, Ordering::Release);
            row["issued"] = json!(true);
            teleport(&methods, callback, &volo, &hero)?;
            row["returned"] = json!(true);
        } else {
            let actor = &host["dialogue"]["actors"][0];
            row["player"] = host["GetHostCharacter"].clone();
            row["region"] = host["GetRegion"].clone();
            row["position"] = host["GetPosition"].clone();
            row["controlled"] = host["staging"]["IsControlled"].clone();
            row["speaker"] = actor.clone();
            if actor["global"] != VOLO
                || actor["GetRegion"] != config["region"]
                || actor["IsOnStage"] != 1
                || host["staging"]["IsControlled"] != 1
                || host["dialogue"]["completed"] != true
                || !actor["error"].is_null()
            {
                return Err("Volo not yet present in the loaded region");
            }
            let eligible = speakers(&methods, current, &hero, &mut out)?;
            row["conditions"] = out;
            current()?;
            row["operation"] = target(probe, before, DISTANCE)?;
            let distance = Arguments::new(&methods).invoke(
                methods.query,
                DISTANCE.handle(),
                DISTANCE.types(),
                &[Input::Text(&volo), Input::Text(&hero)],
            )?[2]
                .value as u32;
            let distance = f32::from_bits(distance);
            row["distance"] = json!(distance);
            if !eligible
                || !nearby(
                    point(&host["GetPosition"])?,
                    point(&actor["GetPosition"])?,
                    distance,
                )
            {
                return Err("unconfirmed Volo proximity or speaker conditions");
            }
        }
        current()
    }

    pub(crate) fn capture(
        &self,
        probe: &Probe,
        owner: usize,
        id: u32,
        args: usize,
    ) -> Option<&'static str> {
        if id == UNLOADING.handle() {
            self.expire();
            return None;
        }
        if !self.listening.load(Ordering::Acquire) {
            return None;
        }
        let sig = [TELEPORTED, ENTERED]
            .into_iter()
            .find(|s| s.handle() == id)?;
        self.current(probe, owner).ok()?;
        let raw = Local.read::<24>(args).filter(|_| args.is_multiple_of(8))?;
        if raw[16..19] != [sig.types()[0], 0, 1] {
            return None;
        }
        let node = Node {
            value: u64::from_le_bytes(raw[8..16].try_into().ok()?),
            ..Node::default()
        };
        (guid(&text(&node).ok()?).ok()? == VOLO).then_some(sig.name())
    }

    pub(crate) fn observe(&self, probe: &Probe, name: &str, code: i32) {
        let Ok(mut trial) = self.trial.lock() else {
            return;
        };
        if !matches!(trial.phase, Phase::Calling | Phase::Observing) || trial.signals >= 8 {
            return;
        }
        trial.signals += 1;
        if code == 0 && trial.phase == Phase::Observing {
            self.pending.store(true, Ordering::Release);
        }
        drop(trial);
        log(
            probe,
            json!({"phase":"Signal","event":name,"actor":VOLO,"event_result":code}),
        );
    }
}

fn nearby(a: [f32; 3], b: [f32; 3], distance: f32) -> bool {
    let r = crate::scene::RADIUS;
    let squared = a
        .into_iter()
        .zip(b)
        .map(|(x, y)| (x - y) * (x - y))
        .sum::<f32>();
    (0.0..=r).contains(&distance) && squared <= r * r
}

fn teleport(methods: &Methods, callback: Query, actor: &CStr, hero: &CStr) -> Result<()> {
    use Input::{Integer, Text};
    Arguments::new(methods).invoke(
        callback,
        TO_ACTOR.handle(),
        TO_ACTOR.types(),
        &[
            Text(actor),
            Text(hero),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    thread_local! {static RELEASES:Cell<usize>=const{Cell::new(0)};}

    unsafe extern "system" fn construct(node: *mut Node) -> *mut Node {
        node
    }
    unsafe extern "system" fn set_type(node: *mut Node, tag: u16) {
        unsafe {
            (*node).tag = tag;
        }
    }
    unsafe extern "system" fn copy(node: *mut Node, s: *const u8) {
        unsafe {
            (*node).value = s as usize as u64;
        }
    }
    unsafe extern "system" fn destroy(node: *mut Node) {
        if unsafe { (*node).next.is_null() } {
            RELEASES.set(RELEASES.get() + 1);
        }
    }
    unsafe extern "system" fn verify(id: u32, first: *mut Node) -> u8 {
        if first.is_null() || id != 0x80001019 {
            return 0;
        }
        let rows = unsafe { std::slice::from_raw_parts(first, 8) };
        if !rows.iter().map(|n| n.tag).eq([5, 5, 4, 1, 1, 1, 1, 1])
            || !rows[..7]
                .iter()
                .enumerate()
                .all(|(i, n)| n.next == first.wrapping_add(i + 1))
            || !rows[7].next.is_null()
            || !rows[3..].iter().map(|n| n.value).eq([0, 0, 0, 0, 1])
            || rows[..3].iter().any(|n| n.value == 0)
        {
            return 0;
        }
        let arg = |i: usize| unsafe { CStr::from_ptr(rows[i].value as *const _) };
        u8::from(arg(0) == c"speaker" && arg(1) == c"hero" && arg(2) == c"")
    }

    pub(super) fn methods(query: Query) -> Methods {
        RELEASES.set(0);
        Methods {
            construct,
            destroy,
            set_type,
            set_string: copy,
            query,
        }
    }

    pub(super) fn releases() -> usize {
        RELEASES.get()
    }

    #[test]
    fn only_move_the_speaker_and_release_all_eight_descriptors() {
        let methods = methods(verify);
        teleport(&methods, verify, c"speaker", c"hero").unwrap();
        assert_eq!(releases(), 8);
        assert!(teleport(&methods, verify, c"hero", c"speaker").is_err());
        assert_eq!(releases(), 16);
    }
    #[test]
    fn one_request_only_in_the_offered_local_world() {
        let now = Instant::now();
        let mut trial = Trial::default();
        assert!(trial.request(1, 1, 1, now).is_err());
        trial.stamp = Some(22);
        assert!(trial.request(1, 1, 1, now).is_err());
        trial.local = true;
        for (selector, world, mapping) in [(2, 1, 1), (1, 0, 1), (1, 2, 1), (1, 1, 2)] {
            assert!(trial.request(selector, world, mapping, now).is_err());
        }
        trial.request(1, 1, 1, now).unwrap();
        assert!(trial.request(1, 1, 1, now).is_err());
        trial.phase = Phase::Calling;
        assert!(!trial.current(21, now));
        assert!(!trial.current(22, now + Duration::from_secs(11)));
        assert!(trial.current(22, now));
        trial.phase = Phase::Closed;
        assert!(!trial.current(22, now));
        assert!(trial.request(1, 1, 1, now).is_err());
    }

    #[test]
    fn require_nearby_coordinates_and_game_distance() {
        assert!(nearby([0.; 3], [2., 0., -2.], 2.83));
        assert!(!nearby([0.; 3], [1., 0., 1.], f32::NAN));
        assert!(!nearby([0.; 3], [1., 0., 1.], 5.));
        assert!(!nearby([0.; 3], [1., 20., 1.], 1.));
    }
}
