//! Watch one pair of live instances. Story callbacks only copy events.
//! Read costs and HP at a Story drain and publish on SDL, including when
//! the notification arrived synchronously inside the attack command.
use super::*;
use crate::player::inapi::{
    character, reaction, routing,
    story::{self, Event, combat::roll},
};
use crossbeam_queue::ArrayQueue;
use gatekit_sdk::inapi::{AttackCommand, AttackRoll, AttackState, AttackUpdate, WeaponAttack};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU64, Ordering::*},
};

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
// Never take the journal lock from an engine callback. A detached source
// retains its own queue even if a new reader has already been admitted.
static SOURCE: Mutex<Option<Arc<Source>>> = Mutex::new(None);
static SERIAL: AtomicU64 = AtomicU64::new(0);
static ROLLS: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LOST: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);

struct Source {
    key: WeaponAttack,
    generation: u64,
    package: &'static Context,
    revision: u64,
    cancelled: AtomicBool,
    roll: AtomicU64,
    queue: ArrayQueue<Notice>,
}

struct Watch {
    source: Arc<Source>,
    subscription: ReactionSubscription,
    stream: Stream<AttackState>,
    last: u64,
    pending: Option<AttackCommand>,
    running: Option<Arc<OnceLock<Result<AttackState, Error>>>>,
    sent: bool,
    track: Track,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Notice {
    Launch(i32, u32),
    Miss(i32),
    Critical(i32),
    Damage(i32, i32),
}

fn notice(actor: [u8; 16], enemy: [u8; 16], event: Event) -> Option<Notice> {
    match event {
        Event::Attack(a, t, spell, id) if (a, t) == (actor, enemy) && id > 0 => {
            let action = match spell.as_bytes() {
                b"Target_MainHandAttack" => 1,
                b"Projectile_MainHandAttack" => 2,
                _ => return None,
            };
            Some(Notice::Launch(id, action))
        }
        Event::Miss(t, a, id) if (a, t) == (actor, enemy) => Some(Notice::Miss(id)),
        Event::Critical(t, a, id) if (a, t) == (actor, enemy) => Some(Notice::Critical(id)),
        Event::Result(t, a, id, damage) if (a, t) == (actor, enemy) => {
            Some(Notice::Damage(id, damage))
        }
        _ => None,
    }
}

#[derive(Default, Clone, Copy)]
struct Track {
    id: i32,
    spell: u32,
    missed: bool,
    critical: bool,
    outcome: u32,
    damage: i32,
}

impl Track {
    // Zero damage alone is ambiguous. A miss requires the matching
    // MissedBy notification as well as the direct AttackedBy record.
    fn accept(&mut self, notice: Notice) -> Result<bool, Error> {
        match notice {
            Notice::Launch(id, spell) => {
                if self.outcome == 1 || self.id == id {
                    return Err(Error::Ambiguous);
                }
                *self = Self {
                    id,
                    spell,
                    outcome: 1,
                    ..Default::default()
                };
            }
            Notice::Miss(id) if self.outcome == 1 && self.id == id => {
                if self.critical {
                    return Err(Error::Ambiguous);
                }
                self.missed = true;
                return Ok(false);
            }
            Notice::Critical(id) if self.outcome == 1 && self.id == id => {
                if self.missed {
                    return Err(Error::Ambiguous);
                }
                self.critical = true;
                return Ok(false);
            }
            Notice::Damage(id, damage) if self.outcome == 1 && self.id == id => {
                self.damage = damage;
                self.outcome = match (self.missed, damage) {
                    (true, 0) => 2,
                    (false, 1..) => 3,
                    (false, 0) => 4,
                    _ => return Err(Error::Ambiguous),
                };
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl Source {
    fn current(&self) -> bool {
        !self.cancelled.load(Acquire)
            && !LOST.load(Acquire)
            && self.package.active.load(Acquire)
            && self.package.generation() == self.revision
    }

    fn release(&self) -> Result<AttackRoll, Error> {
        let id = self.roll.swap(0, AcqRel);
        if id == 0 {
            return Ok(AttackRoll::default());
        }
        roll::release(id)
    }

    fn prepare(
        &self,
        session: &story::image::Session,
        state: &AttackState,
        threshold: i32,
    ) -> Result<(), Error> {
        if !self.current() || !self.queue.is_empty() {
            return Err(Error::Changed);
        }
        let id = ROLLS
            .try_update(AcqRel, Acquire, |n| n.checked_add(1))
            .map_err(|_| Error::Capacity)?
            + 1;
        self.roll
            .compare_exchange(0, id, AcqRel, Acquire)
            .map_err(|_| Error::Busy)?;
        let result = roll::arm(
            session,
            state.actor_handle,
            state.enemy_handle,
            self.key.actor.world,
            id,
            threshold,
        );
        if let Err(error) = result {
            self.roll.store(0, Release);
            if threshold != 0 || error != Error::Unavailable {
                return Err(error);
            }
        }
        if !self.current() || !self.queue.is_empty() {
            // Cancellation can race admission, including before arm returns.
            if result.is_ok() {
                self.roll.store(0, Release);
                let _ = roll::release(id);
            }
            return Err(Error::Stale);
        }
        Ok(())
    }
}

pub(in crate::player::inapi) fn live_roll(id: u64) -> bool {
    id != 0
        && SOURCE.try_lock().is_ok_and(|s| {
            s.as_ref()
                .is_some_and(|source| source.roll.load(Acquire) == id && source.current())
        })
}

pub(in crate::player) fn begin(
    owner: &str,
    key: WeaponAttack,
) -> Result<ReactionSubscription, Error> {
    if !key.valid() {
        return Err(Error::Invalid);
    }
    let world = key.actor.world;
    let package = caller(owner, world)?;
    character(key.actor, |_| Ok(()))?;
    character(key.enemy, |_| Ok(()))?;
    let generation = routing::attack_generation().ok_or(Error::Unavailable)?;
    let session = reaction::session()?;
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    if slot.is_some() {
        return Err(Error::Busy);
    }
    let mut filter = SOURCE.try_lock().map_err(|_| Error::Busy)?;
    let mut stream = Stream {
        last_id: SERIAL.load(Relaxed),
        ..Stream::default()
    };
    let id = stream.register(owner, world, session)?;
    SERIAL.store(id, Relaxed);
    let subscription = ReactionSubscription { world, session, id };
    let source = Arc::new(Source {
        key,
        generation,
        package,
        revision: package.generation(),
        cancelled: false.into(),
        roll: 0.into(),
        queue: ArrayQueue::new(HISTORY),
    });
    *filter = Some(source.clone());
    *slot = Some(Watch {
        source,
        subscription,
        stream,
        last: 0,
        pending: None,
        running: None,
        sent: false,
        track: Track::default(),
    });
    LOST.store(false, Release);
    drop(filter);
    ACTIVE.store(true, Release);
    DIRTY.store(true, Release);
    Ok(subscription)
}

fn with<T>(
    owner: &str,
    cursor: ReactionCursor,
    f: impl FnOnce(&mut Watch) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    let w = slot.as_mut().ok_or(Error::Stale)?;
    if !w.source.current() || w.subscription != cursor.subscription() {
        return Err(Error::Stale);
    }
    w.stream.reader_mut(owner, cursor)?;
    f(w)
}

fn admit(
    c: AttackCommand,
    position: u64,
    last: u64,
    sent: bool,
    state: AttackState,
) -> Result<(), Error> {
    if !c.valid() {
        return Err(Error::Invalid);
    }
    if c.cursor.position != position || c.request <= last {
        return Err(Error::Stale);
    }
    if sent && c.operation != 0 {
        return Err(Error::Busy);
    }
    match c.operation {
        1 if state.active != 1 || state.available != 1 || state.actions == 0 => Err(Error::Changed),
        2..=20 if state.threshold == c.operation as i32 => Err(Error::Changed),
        21 if state.threshold == 0 => Err(Error::Changed),
        _ => Ok(()),
    }
}

pub(in crate::player) fn command(owner: &str, c: AttackCommand) -> Result<AttackCommand, Error> {
    with(owner, c.cursor, |w| {
        if !std::ptr::eq(caller(owner, c.cursor.world)?, w.source.package) {
            return Err(Error::Stale);
        }
        if w.pending.is_some() || w.running.is_some() || !w.source.queue.is_empty() {
            return Err(Error::Busy);
        }
        let state = w.stream.state?.ok_or(Error::Unavailable)?;
        admit(
            c,
            w.stream.position,
            w.last,
            w.sent || w.track.outcome == 1,
            state,
        )?;
        w.last = c.request;
        w.pending = Some(c);
        DIRTY.store(true, Release);
        Ok(c)
    })
}

pub(in crate::player) fn next(
    owner: &str,
    cursor: ReactionCursor,
) -> Result<Option<AttackUpdate>, Error> {
    with(owner, cursor, |w| {
        match w.stream.read(owner, cursor.id, cursor.position)? {
            None => Ok(None),
            Some((position, Change::Changed(state))) => Ok(Some(AttackUpdate {
                cursor: ReactionCursor { position, ..cursor },
                state,
            })),
            Some((_, Change::Gap(Err(e)))) => Err(e),
            _ => Err(Error::Changed),
        }
    })
}

pub(in crate::player) fn arm(
    owner: &str,
    cursor: ReactionCursor,
    signal: Signal,
) -> Result<bool, Error> {
    with(owner, cursor, |w| w.stream.arm(owner, cursor, signal))
}

fn remove(slot: &mut Option<Watch>) -> Result<(), Error> {
    ACTIVE.store(false, Release);
    let w = slot.take().ok_or(Error::Stale)?;
    w.source.cancelled.store(true, Release);
    if let Ok(mut filter) = SOURCE.try_lock() {
        *filter = None;
    }
    w.source
        .release()
        .map(|_| ())
        .map_err(|_| Error::OutcomeUnknown)
}

pub(in crate::player) fn close(
    owner: &str,
    id: ReactionSubscription,
) -> Result<ReactionSubscription, Error> {
    let mut slot = WATCH.try_lock().map_err(|_| Error::Busy)?;
    let w = slot.as_mut().ok_or(Error::Stale)?;
    if id != w.subscription {
        return Err(Error::Stale);
    }
    w.stream.release(owner, id.id)?;
    remove(&mut slot)?;
    Ok(id)
}

pub(in crate::player) fn retire(world: u64) {
    if let Ok(mut slot) = WATCH.try_lock() {
        if slot.as_ref().is_some_and(|w| w.subscription.world <= world) {
            let _ = remove(&mut slot);
        }
    } else {
        lost();
    }
}

pub(in crate::player::inapi) fn listens() -> bool {
    ACTIVE.load(Acquire)
}
pub(in crate::player::inapi) fn lost() {
    if listens() {
        LOST.store(true, Release);
    }
}

pub(in crate::player::inapi) fn event(event: Option<(u64, Event, bool)>) {
    let (Ok(filter), Some((generation, event, direct))) = (SOURCE.try_lock(), event) else {
        return lost();
    };
    let Some(s) = filter.as_ref() else { return };
    if generation != s.generation || !s.current() {
        return lost();
    }
    if direct && let Some(signal) = notice(s.key.actor.uuid, s.key.enemy.uuid, event) {
        if s.queue.push(signal).is_err() {
            return lost();
        }
        DIRTY.store(true, Release);
    }
}

pub(in crate::player::inapi) fn needs_server() -> bool {
    listens() && DIRTY.load(Acquire)
}

pub(in crate::player::inapi) fn refresh() {
    if !listens() {
        return;
    }
    let Ok(mut slot) = WATCH.try_lock() else {
        return;
    };
    let Some(w) = slot.as_mut() else { return };
    if !w.source.current() {
        let _ = remove(&mut slot);
        return;
    }
    if let Some(&result) = w.running.as_ref().and_then(|x| x.get()) {
        w.running = None;
        match result {
            Ok(state) => {
                if state.outcome >= 2 {
                    w.sent = false;
                }
                w.stream.state = Ok(Some(state));
                w.stream.push(Change::Changed(state));
            }
            Err(error) => {
                w.stream.state = Err(error);
                w.stream.push(Change::Gap(Err(error)));
            }
        }
    }
}

impl Watch {
    fn take_event(&mut self) -> Result<Option<Track>, Error> {
        for _ in 0..HISTORY {
            let Some(signal) = self.source.queue.pop() else {
                break;
            };
            if self.track.accept(signal)? {
                return Ok(Some(self.track));
            }
        }
        Ok(None)
    }
}

// BG3 proposes a threshold only while processing the attack. A direct
// sample at its result cursor can return that exact observation alongside
// fresh resource and health readings. Never predict a later roll.
fn sampled_decision(state: &mut AttackState, prior: Option<AttackState>) {
    if let Some(last) = prior
        && last.outcome >= 2
        && last.roll.original != 0
        && state.combat == last.combat
        && state.actor_handle == last.actor_handle
        && state.enemy_handle == last.enemy_handle
    {
        state.action_id = last.action_id;
        state.action_spell = last.action_spell;
        state.roll = last.roll;
    }
}

pub(in crate::player::inapi) fn server(
    session: &story::image::Session,
    generation: u64,
    scope: Option<story::Scope>,
    valid: impl Fn() -> bool,
) {
    let Ok(mut slot) = WATCH.try_lock() else {
        return;
    };
    let Some(w) = slot.as_mut() else { return };
    if w.running.is_some() || !DIRTY.swap(false, AcqRel) {
        return;
    }
    let source = w.source.clone();
    let prior = w.stream.state.ok().flatten();
    let command = w.pending.take();
    let observation = if command.is_none() && w.stream.position != 0 {
        match w.take_event() {
            Ok(Some(event)) => Some(event),
            Ok(None) => return,
            Err(_) => return lost(),
        }
    } else {
        None
    };
    if !source.queue.is_empty() {
        DIRTY.store(true, Release);
    }
    let dispatch = command.is_some_and(|c| c.operation == 1);
    w.sent |= dispatch;
    let result = Arc::new(OnceLock::new());
    w.running = Some(result.clone());
    drop(slot);

    let check = || source.generation == generation && source.current() && valid();
    let read = || {
        let scope = scope.filter(|_| check()).ok_or(Error::Stale)?;
        let threshold = match command.map(|c| c.operation) {
            Some(n @ 2..=20) => n as i32,
            Some(21) => 0,
            _ => prior.map_or(0, |s| s.threshold),
        };
        let mut state = story::combat::run(
            session,
            scope,
            source.key,
            prior,
            dispatch,
            check,
            |verified| source.prepare(session, verified, threshold),
        )?;
        if !check()
            || prior.is_some_and(|p| {
                (p.actor_handle, p.enemy_handle) != (state.actor_handle, state.enemy_handle)
            })
        {
            return Err(if dispatch {
                Error::OutcomeUnknown
            } else {
                Error::Stale
            });
        }
        state.request = command.map_or(0, |c| c.request);
        state.threshold = threshold;
        if command.is_some_and(|c| c.operation == 0) {
            sampled_decision(&mut state, prior);
        }
        if let Some(event) = observation {
            state.action_id = event.id;
            state.action_spell = event.spell;
            state.critical_hit = u32::from(event.critical);
            state.outcome = event.outcome;
            state.damage = event.damage;
            if event.outcome >= 2 {
                state.roll = source.release()?;
            }
        }
        Ok(state)
    };
    let sample = read();
    let _ = result.set(if sample.is_err() && source.release().is_err() {
        Err(Error::OutcomeUnknown)
    } else {
        sample
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_binds_the_actor_target_and_observed_weapon_spell() {
        let hero = [1; 16];
        let enemy = [2; 16];
        let launch = |name, id| Event::Attack(hero, enemy, story::Name::new(name).unwrap(), id);
        for (spell, kind) in [
            (b"Target_MainHandAttack".as_slice(), 1),
            (b"Projectile_MainHandAttack", 2),
        ] {
            let event = launch(spell, 3);
            assert_eq!(notice(hero, enemy, event), Some(Notice::Launch(3, kind)));
            assert_eq!(notice(enemy, hero, event), None);
            assert_eq!(notice(hero, enemy, launch(spell, 0)), None);
        }
        assert_eq!(
            notice(
                hero,
                enemy,
                launch(b"Target_MainHandAttack_OpportunityAttack", 3)
            ),
            None
        );
        assert_eq!(notice(hero, enemy, Event::Critical([9; 16], hero, 3)), None);
        assert_eq!(notice(hero, enemy, Event::Miss(enemy, [4; 16], 3)), None);
        assert_eq!(notice(hero, enemy, Event::Result(hero, enemy, 3, 12)), None);
    }

    #[test]
    fn miss_critical_and_zero_damage_require_exact_story_evidence() {
        let mut t = Track::default();
        assert_eq!(t.accept(Notice::Damage(3, 5)), Ok(false));
        assert_eq!(t.accept(Notice::Launch(3, 1)), Ok(true));
        assert_eq!(t.accept(Notice::Miss(2)), Ok(false));
        assert_eq!(t.accept(Notice::Damage(2, 0)), Ok(false));
        assert_eq!(t.accept(Notice::Critical(3)), Ok(false));
        assert_eq!(t.accept(Notice::Damage(3, 8)), Ok(true));
        assert_eq!((t.outcome, t.critical, t.damage), (3, true, 8));
        assert_eq!(t.accept(Notice::Damage(3, 4)), Ok(false));
        assert_eq!(t.accept(Notice::Launch(4, 2)), Ok(true));
        assert_eq!(t.accept(Notice::Critical(3)), Ok(false));
        assert_eq!(t.accept(Notice::Miss(4)), Ok(false));
        assert_eq!(t.accept(Notice::Damage(4, 0)), Ok(true));
        assert_eq!((t.outcome, t.critical, t.damage), (2, false, 0));
        assert_eq!(t.accept(Notice::Launch(5, 1)), Ok(true));
        assert_eq!(t.accept(Notice::Damage(5, 0)), Ok(true));
        assert_eq!((t.outcome, t.critical), (4, false));
    }

    #[test]
    fn overlapping_actions_and_contradictory_reports_are_ambiguous() {
        let mut t = Track::default();
        assert_eq!(t.accept(Notice::Launch(1, 2)), Ok(true));
        assert_eq!(t.accept(Notice::Launch(2, 2)), Err(Error::Ambiguous));
        assert_eq!(t.accept(Notice::Miss(1)), Ok(false));
        assert_eq!(t.accept(Notice::Critical(1)), Err(Error::Ambiguous));
        assert_eq!(t.accept(Notice::Damage(1, 1)), Err(Error::Ambiguous));
    }

    #[test]
    fn decision_query_keeps_fresh_cost_and_never_crosses_combat_instances() {
        let last = AttackState {
            combat: 1,
            actor_handle: 2,
            enemy_handle: 3,
            actions: 2,
            hp: 30,
            action_id: 7,
            action_spell: 1,
            outcome: 3,
            damage: 10,
            roll: AttackRoll {
                original: 20,
                applied: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        let now = AttackState {
            combat: 1,
            actor_handle: 2,
            enemy_handle: 3,
            actions: 1,
            hp: 20,
            request: 9,
            ..Default::default()
        };
        let mut sample = now;
        sampled_decision(&mut sample, Some(last));
        assert!(sample.valid());
        assert_eq!((sample.action_id, sample.roll), (7, last.roll));
        assert_eq!((sample.actions, sample.hp, sample.outcome), (1, 20, 0));
        for old in [
            AttackState { combat: 4, ..last },
            AttackState {
                actor_handle: 4,
                ..last
            },
            AttackState {
                enemy_handle: 4,
                ..last
            },
            AttackState { outcome: 1, ..last },
            sample,
        ] {
            let mut fresh = now;
            sampled_decision(&mut fresh, Some(old));
            assert_eq!(fresh, now);
        }
    }

    #[test]
    fn no_replay_or_rule_change_during_an_unresolved_attack() {
        let command = AttackCommand {
            cursor: ReactionCursor {
                world: 11,
                session: 22,
                id: 33,
                position: 4,
            },
            operation: 1,
            request: 5,
        };
        let ready = AttackState {
            active: 1,
            available: 1,
            actions: 1,
            ..Default::default()
        };
        assert_eq!(admit(command, 4, 4, false, ready), Ok(()));
        assert_eq!(admit(command, 4, 5, false, ready), Err(Error::Stale));
        assert_eq!(admit(command, 5, 4, false, ready), Err(Error::Stale));
        for operation in [1, 2, 20, 21] {
            assert_eq!(
                admit(
                    AttackCommand {
                        operation,
                        ..command
                    },
                    4,
                    4,
                    true,
                    ready
                ),
                Err(Error::Busy)
            );
        }
        for state in [
            AttackState { active: 0, ..ready },
            AttackState {
                available: 0,
                ..ready
            },
            AttackState {
                actions: 0,
                ..ready
            },
        ] {
            assert_eq!(admit(command, 4, 4, false, state), Err(Error::Changed));
        }
    }
}
