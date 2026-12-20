//! Observe a player interaction between explicit reads. Scene requests
//! and branch preparation need separate, explicit experiment features.
use super::*;
use crate::observations::{
    DIALOG_ENDED, DIALOG_FAILED, DIALOG_JOINED, DIALOG_LEFT, DIALOG_STARTED, interaction::REQUEST,
};

#[cfg(not(feature = "volo-dialog"))]
const SIGNALS: usize = 32;
#[cfg(feature = "volo-dialog")]
use crate::conversation::{self, LIMIT as SIGNALS};
#[cfg(feature = "volo-rehearsal")]
mod preparation;
#[cfg(feature = "volo-dialog")]
const REHEARSAL: bool = cfg!(feature = "volo-rehearsal");

#[derive(Default, PartialEq, Debug, Clone, Copy)]
enum Step {
    #[default]
    Waiting,
    Arrived,
    Inventory,
    Before,
    Listening,
    After,
    Complete,
}

#[derive(Default)]
pub(super) struct Inspection {
    step: Step,
    signals: usize,
    #[cfg(feature = "volo-dialog")]
    last: u64,
    #[cfg(feature = "volo-dialog")]
    events: Vec<Value>,
    #[cfg(feature = "volo-dialog")]
    requested: Option<u64>,
}

#[cfg(feature = "volo-dialog")]
impl Inspection {
    // Consume the request before calling into the engine. A nested queue
    // drain, a failed call or unwinding cannot retry this resource.
    fn reserve(&mut self, selector: u64) -> Result<()> {
        if self.step != Step::After
            || self.last != selector
            || !matches!(
                (selector, self.requested, REHEARSAL),
                (4, None, _) | (7, Some(4), false) | (10, Some(4), true) | (7, Some(10), true)
            )
        {
            return Err("duplicate or stale story request");
        }
        self.requested = Some(selector);
        Ok(())
    }
}

impl Trial {
    fn select(&mut self, selector: u64, world: u64, mapping: u64, verified: bool) -> Result<()> {
        if !self.local || self.phase != Phase::Observing || world != 1 || mapping != 1 {
            return Err("expired interaction");
        }
        self.interaction.step = match (self.interaction.step, selector, verified) {
            (Step::Arrived, 2, false) => Step::Inventory,
            (Step::Inventory, 3, true) => Step::Before,
            #[cfg(not(feature = "volo-dialog"))]
            (Step::Listening, 4, true) => Step::After,
            #[cfg(feature = "volo-dialog")]
            (Step::Listening, _, true)
                if std::iter::once(3)
                    .chain(conversation::sequence(REHEARSAL).iter().copied())
                    .zip(conversation::sequence(REHEARSAL))
                    .any(|(prev, &next)| self.interaction.last == prev && selector == next) =>
            {
                Step::After
            }
            _ => return Err("unexpected, unready or repeated interaction step"),
        };
        #[cfg(feature = "volo-dialog")]
        {
            self.interaction.last = selector;
        }
        self.issued = Some(Instant::now());
        Ok(())
    }

    pub(super) fn inspect(
        &mut self,
        probe: &Probe,
        event: &sdk::Event,
        mapping: u64,
    ) -> Result<()> {
        let _ = probe.experiment.with_scrolls()?;
        self.select(event.value, event.generation, mapping, true)
    }

    fn listening(&self) -> bool {
        self.local
            && self.phase == Phase::Observing
            && matches!(self.interaction.step, Step::Listening | Step::After)
    }
}

impl Gate {
    pub(super) fn positioned(&self) {
        if let Ok(mut trial) = self.trial.lock()
            && trial.phase == Phase::Observing
            && trial.interaction.step == Step::Waiting
        {
            self.listening.store(false, Ordering::Release);
            self.pending.store(false, Ordering::Release);
            trial.interaction.step = Step::Arrived;
        }
    }

    pub(crate) fn prepare_scrolls(&self, probe: &Probe, event: &sdk::Event) -> Result<u64> {
        self.trial
            .try_lock()
            .map_err(|_| "interaction busy")?
            .select(
                event.value,
                event.generation,
                probe.generation.load(Ordering::Acquire),
                false,
            )?;
        Ok(1)
    }

    pub(super) fn read_interaction(&self, probe: &Probe, owner: usize) -> bool {
        let Ok(trial) = self.trial.lock() else {
            return true;
        };
        let step = trial.interaction.step;
        if !matches!(step, Step::Before | Step::After) {
            return false;
        }
        #[cfg(feature = "volo-dialog")]
        let selector = trial.interaction.last;
        drop(trial);
        let mut row = json!({"phase":format!("{step:?}")});
        #[cfg(feature = "volo-dialog")]
        {
            if step == Step::After {
                row["phase"] = json!("Trial");
            }
            row["selector"] = json!(selector);
        }
        let result = (|| {
            let scope = self.confirmed(probe, owner)?;
            let current = || self.current(probe, owner).map(drop);
            let methods = Methods::resolve(&probe.session)?;
            let host = &mut row["host"];
            *host = json!({});
            let hero = inspect(&methods, current, host)?;
            inventory::sample(true, 1, &methods, current, &hero, host);
            let expected = probe.experiment.with_scrolls()?;
            inventory::baseline(&expected, host, |_| false)?;
            pair(&methods, current, &hero, &mut row, step == Step::Before)?;
            row["dialogs"] = resources::sample(&methods, &hero, |op| {
                current()?;
                target(probe, scope, op).map(drop)
            })?;
            #[cfg(feature = "volo-dialog")]
            {
                let verify = || {
                    self.confirmed(probe, owner)?;
                    let counters = &probe.counters;
                    if [
                        &counters.stale,
                        &counters.busy,
                        &counters.full,
                        &counters.closed,
                    ]
                    .iter()
                    .any(|n| n.load(Ordering::Relaxed) != 0)
                    {
                        return Err("lost story evidence");
                    }
                    Ok(())
                };
                verify()?;
                let base = {
                    let mut trial = self.trial.lock().map_err(|_| "invalid interaction")?;
                    let s = &mut trial.interaction;
                    if s.step != step || s.last != selector || s.signals != s.events.len() {
                        return Err("stale conversation boundary");
                    }
                    conversation::verify(selector, &row, &s.events, REHEARSAL)?;
                    if matches!(selector, 4 | 7 | 10) {
                        s.reserve(selector)?;
                    }
                    s.signals
                };
                row["prior_signals"] = json!(base);
                #[cfg(feature = "volo-rehearsal")]
                if selector == 10 {
                    preparation::run(
                        probe,
                        scope,
                        &methods,
                        &hero,
                        || {
                            verify()?;
                            let trial = self
                                .trial
                                .lock()
                                .map_err(|_| "invalid conversation boundary")?;
                            if trial.interaction.signals != base
                                || trial.interaction.requested != Some(10)
                            {
                                return Err("interrupted preparation");
                            }
                            Ok(())
                        },
                        &mut row,
                    )?;
                }
                if matches!(selector, 4 | 7) {
                    // Calling into the story can synchronously deliver events.
                    // Never hold the trial mutex or publish another ticket here.
                    let value =
                        dialogue::story::request(probe, &methods, &hero, selector == 7, verify)?;
                    row["story_result"] = json!(value);
                }
            }
            current()
        })();
        row["completed"] = json!(result.is_ok());
        if let Err(reason) = result {
            row["error"] = json!(reason);
            self.expire();
        } else if let Ok(mut trial) = self.trial.lock()
            && trial.phase == Phase::Observing
            && trial.interaction.step == step
        {
            #[cfg(not(feature = "volo-dialog"))]
            let more = step == Step::Before;
            #[cfg(feature = "volo-dialog")]
            let more = selector != 9 && row["story_result"] != false;
            trial.interaction.step = if more {
                Step::Listening
            } else {
                Step::Complete
            };
            row["signals"] = json!(trial.interaction.signals);
        }
        log(probe, row);
        true
    }

    pub(crate) fn dialog(
        &self,
        probe: &Probe,
        owner: usize,
        id: u32,
        args: usize,
    ) -> Option<Value> {
        let signature = [
            REQUEST,
            DIALOG_STARTED,
            DIALOG_JOINED,
            DIALOG_LEFT,
            DIALOG_ENDED,
            DIALOG_FAILED,
        ]
        .into_iter()
        .find(|sig| sig.handle() == id)?;
        if !probe.ready.load(Ordering::Acquire)
            || probe.generation.load(Ordering::Acquire) != 1
            || !probe.slots.owned()
        {
            return None;
        }
        let stamp = probe.owners.hash_one(scope(&probe.session, owner).ok()?);
        let trial = self.trial.lock().ok()?;
        if !trial.listening() || trial.stamp != Some(stamp) || trial.interaction.signals > SIGNALS {
            return None;
        }
        drop(trial);
        Some(
            dialogue::dialog_event(signature, args)
                .unwrap_or_else(|e| json!({"event":signature.name(),"error":e})),
        )
    }

    pub(crate) fn record(&self, probe: &Probe, event: Value, code: i32) {
        let Ok(mut trial) = self.trial.lock() else {
            return;
        };
        if !trial.listening() || trial.interaction.signals > SIGNALS {
            return;
        }
        trial.interaction.signals += 1;
        let n = trial.interaction.signals;
        #[cfg(feature = "volo-dialog")]
        if code == 0 && n <= SIGNALS {
            trial.interaction.events.push(event.clone());
        }
        drop(trial);
        log(
            probe,
            json!({"phase":"Dialog","index":n,"signal":event,"event_result":code,"overflow":n>SIGNALS}),
        );
    }
}

pub(in crate::queries) fn pair(
    methods: &Methods,
    current: impl Fn() -> Result<()> + Copy,
    hero: &CStr,
    row: &mut Value,
    require_ready: bool,
) -> Result<()> {
    let speaker = CString::new(VOLO).map_err(|_| "invalid Volo reference")?;
    let mut status = json!({});
    #[cfg(feature = "volo-dialog")]
    let values = conversation::required(row["selector"].as_u64().unwrap_or(0), REHEARSAL);
    #[cfg(not(feature = "volo-dialog"))]
    let values = [0, 0];
    let ready = speaker_state(methods, current, hero, &mut status, values)?;
    for (key, actor) in [("hero", hero), ("speaker", speaker.as_c_str())] {
        current()?;
        let value = Arguments::new(methods).read(Read::HasDialog, &[actor])?[1].value as i32;
        if !matches!(value, 0 | 1) {
            return Err("unexpected dialog registration");
        }
        status[key][Read::HasDialog.name()] = json!(value);
    }
    current()?;
    let controlled = Arguments::new(methods).read(Read::Controlled, &[hero])?[1].value as i32;
    current()?;
    let mut args = Arguments::new(methods);
    let v = args.read(Read::Region, &[&speaker])?;
    let region = text(&v[1])?;
    if region.to_str().ok() != row["host"]["GetRegion"].as_str() {
        return Err("speaker changed region");
    }
    current()?;
    let mut args = Arguments::new(methods);
    let v = args.read(Read::Position, &[&speaker])?;
    let xyz = std::array::from_fn(|i| f32::from_bits(v[i + 1].value as u32));
    current()?;
    let v = Arguments::new(methods).invoke(
        methods.query,
        DISTANCE.handle(),
        DISTANCE.types(),
        &[Input::Text(&speaker), Input::Text(hero)],
    )?[2]
        .value;
    let distance = f32::from_bits(v as u32);
    let close = nearby(point(&row["host"]["GetPosition"])?, xyz, distance);
    if !matches!(controlled, 0 | 1)
        || !distance.is_finite()
        || distance < 0.0
        || !xyz.into_iter().all(f32::is_finite)
    {
        return Err("invalid control or distance");
    }
    row["pair"] = json!({"conditions":status,"ready":ready,"controlled":controlled,"near":close,
        "region":region.to_str().ok(),"position":xyz,"distance":distance});
    if require_ready && (!ready || !close || controlled != 1) {
        return Err("unconfirmed speaker conditions before interaction");
    }
    current()
}

#[test]
fn only_one_fixed_scroll_request_then_two_reads_in_the_same_world() {
    let mut trial = Trial {
        phase: Phase::Observing,
        local: true,
        ..Trial::default()
    };
    assert!(trial.select(2, 1, 1, false).is_err());
    trial.interaction.step = Step::Arrived;
    for (selector, world, mapping) in [(3, 1, 1), (2, 2, 1), (2, 1, 2)] {
        assert!(trial.select(selector, world, mapping, false).is_err());
    }
    trial.select(2, 1, 1, false).unwrap();
    assert!(trial.select(2, 1, 1, false).is_err());
    assert!(trial.select(3, 1, 1, false).is_err());
    trial.select(3, 1, 1, true).unwrap();
    assert!(trial.select(3, 1, 1, true).is_err());
    assert!(!trial.listening());
    trial.interaction.step = Step::Listening;
    assert!(trial.listening());
    trial.select(4, 1, 1, true).unwrap();
    assert!(trial.select(4, 1, 1, true).is_err());
    #[cfg(feature = "volo-dialog")]
    for &key in &conversation::sequence(REHEARSAL)[1..] {
        assert!(trial.select(key, 1, 1, true).is_err());
        trial.interaction.step = Step::Listening;
        assert!(trial.select(key + 1, 1, 1, true).is_err());
        assert!(trial.select(key, 2, 1, true).is_err());
        assert!(trial.select(key, 1, 2, true).is_err());
        assert!(trial.select(key - 1, 1, 1, true).is_err());
        trial.select(key, 1, 1, true).unwrap();
    }
    trial.phase = Phase::Closed;
    assert!(!trial.listening());
}

#[test]
fn request_is_a_target_and_a_player_even_when_the_second_argument_looks_like_an_instance() {
    let target = CString::new(VOLO).unwrap();
    let read = |tag| {
        let mut player = Node {
            value: c"Hero_11111111-2222-3333-4444-555555555555".as_ptr() as u64,
            tag,
            external: 1,
            ..Node::default()
        };
        let first = Node {
            value: target.as_ptr() as u64,
            next: &mut player,
            tag: 5,
            external: 1,
            ..Node::default()
        };
        dialogue::dialog_event(REQUEST, ptr::from_ref(&first) as usize)
    };
    let observed = read(5).unwrap();
    assert_eq!(
        observed,
        json!({"event":"DialogStartRequested","target":VOLO,
        "player":"11111111-2222-3333-4444-555555555555"})
    );
    assert!(read(1).is_err());
}

#[test]
fn exits_for_both_roles_can_have_the_same_instance_ended_argument() {
    let config: Value = serde_json::from_slice(inventory::EXPERIMENT).unwrap();
    let ordinary = CString::new(crate::dialogs::ORDINARY).unwrap();
    let read = |sig: crate::observations::Signature, actor: &str, field: u64| {
        let actor = CString::new(actor).unwrap();
        let mut nodes = [Node::default(); 4];
        for (i, val) in [ordinary.as_ptr() as u64, 1, actor.as_ptr() as u64, field]
            .into_iter()
            .enumerate()
        {
            nodes[i].tag = u16::from(sig.types()[i]);
            nodes[i].external = u8::from(nodes[i].tag != 1);
            nodes[i].value = val;
            if i > 0 {
                nodes[i - 1].next = ptr::from_mut(&mut nodes[i]);
            }
        }
        dialogue::dialog_event(sig, nodes.as_ptr() as usize)
    };
    for (id, role) in [(VOLO, 0), (config["host"].as_str().unwrap(), 1)] {
        let joined = read(DIALOG_JOINED, id, role).unwrap();
        let left = read(DIALOG_LEFT, id, 1).unwrap();
        assert_eq!(joined["speaker"], role);
        assert!(joined["instance_ended"].is_null());
        assert!(left["speaker"].is_null());
        assert_eq!(left["instance_ended"], 1);
        assert_eq!(left["actor"], id);
        assert_eq!(left["instance"], joined["instance"]);
        assert_eq!(left["dialog"], joined["dialog"]);
        assert!(read(DIALOG_LEFT, id, 2).is_err());
    }
}

#[cfg(feature = "volo-dialog")]
#[test]
fn the_lease_bounds_each_command_and_never_the_dialog_itself() {
    let stamp = 5;
    let mut trial = Trial {
        phase: Phase::Observing,
        stamp: Some(stamp),
        local: true,
        ..Trial::default()
    };
    trial.interaction.step = Step::Listening;
    trial.interaction.last = 3;
    for &selector in conversation::sequence(REHEARSAL) {
        trial.issued = Instant::now().checked_sub(Duration::from_secs(120));
        assert!(!trial.current(stamp, Instant::now()));
        assert!(trial.listening());
        trial.select(selector, 1, 1, true).unwrap();
        assert!(trial.current(stamp, Instant::now()));
        let action = matches!(selector, 4 | 7 | 10);
        assert_eq!(trial.interaction.reserve(selector).is_ok(), action);
        assert!(trial.interaction.reserve(selector).is_err());
        assert!(trial.select(selector, 1, 1, true).is_err());
        trial.interaction.step = Step::Listening;
    }
}
