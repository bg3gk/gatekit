//! Event-invalidated Story samples. The engine owner takes a job without
//! retaining the reader lock. SDL publishes only completed, owned results.
use super::*;
use crate::player::{
    Context,
    inapi::{controlled, reaction, roster, routing, server_handles, story},
};
use gatekit_sdk::inapi::{
    Controlled, PartyState, PartyUpdate, Target, ZoneKey, ZoneState, ZoneUpdate,
};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU64, Ordering::*},
};

pub(in crate::player) static PARTY: Channel = Channel::new();
pub(in crate::player) static ZONE: Channel = Channel::new();
static SERIAL: AtomicU64 = AtomicU64::new(0);
static CONTROL: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Party(PartyState),
    Zone(ZoneState),
}
impl State {
    fn actor(self) -> Target {
        match self {
            Self::Party(p) => p.controlled,
            Self::Zone(z) => z.actor,
        }
    }
    fn stamp(mut self, n: u64) -> Self {
        match &mut self {
            Self::Party(p) => p.request = n,
            Self::Zone(z) => z.request = n,
        }
        self
    }
    fn action(self, operation: u32) -> Result<Action, Error> {
        match (self, operation) {
            (_, 0) => Ok(Action::Read),
            (Self::Party(p), n) => {
                let to = *p.roster().get((n - 1) as usize).ok_or(Error::Invalid)?;
                if to == p.controlled {
                    return Err(Error::Invalid);
                }
                Ok(Action::Select(to))
            }
            (Self::Zone(_), 1) => Ok(Action::Walk),
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Read,
    Select(Target),
    Walk,
}
#[derive(Clone, Copy)]
struct Order {
    action: Action,
    request: u64,
}
#[derive(Clone, Copy)]
struct Selection {
    initial: Controlled,
    zone: Option<ZoneKey>,
    source: u64,
    package: &'static Context,
    generation: u64,
}
impl Selection {
    fn active(self) -> bool {
        self.package.active.load(Acquire) && self.package.generation() == self.generation
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    state: State,
    epoch: u64,
    handles: [u64; 4],
}
impl Sample {
    fn authorize(
        self,
        operation: u32,
        request: u64,
        last: u64,
        position: u64,
        head: u64,
        epoch: u64,
    ) -> Result<Action, Error> {
        if request == 0 || request <= last || position != head {
            return Err(Error::Stale);
        }
        let action = self.state.action(operation)?;
        if operation != 0 && self.epoch != epoch {
            return Err(Error::Changed);
        }
        Ok(action)
    }
}
#[derive(Default)]
struct Exchange {
    cancelled: AtomicBool,
    done: OnceLock<(Result<Sample, Error>, u64)>,
}
struct Watch {
    selection: Selection,
    id: ReactionSubscription,
    stream: Stream<State>,
    sample: Option<Sample>,
    last: u64,
    pending: Option<Order>,
    running: Option<Arc<Exchange>>,
}
impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(x) = &self.running {
            x.cancelled.store(true, Release)
        }
    }
}
impl Watch {
    fn queue(
        &mut self,
        owner: &str,
        cursor: ReactionCursor,
        operation: u32,
        request: u64,
    ) -> Result<(), Error> {
        self.stream.reader_mut(owner, cursor)?;
        if self.pending.is_some() || self.running.is_some() {
            return Err(Error::Busy);
        }
        let sample = self.sample.ok_or(Error::Unavailable)?;
        let action = sample.authorize(
            operation,
            request,
            self.last,
            cursor.position,
            self.stream.position,
            CONTROL.load(Acquire),
        )?;
        self.last = request;
        self.pending = Some(Order { action, request });
        Ok(())
    }
    fn publish(&mut self, result: Result<Sample, Error>, request: u64) {
        match result {
            Ok(sample) => {
                let prior = self.sample.replace(sample);
                if request != 0
                    || prior.is_none_or(|s| s.state != sample.state || s.epoch != sample.epoch)
                {
                    self.stream
                        .push(Change::Changed(sample.state.stamp(request)))
                }
            }
            Err(e) => {
                self.sample = None;
                self.stream.push(Change::Gap(Err(e)));
            }
        }
    }
}

pub(in crate::player) struct Channel {
    reader: Mutex<Option<Watch>>,
    active: AtomicBool,
    dirty: AtomicBool,
    ready: AtomicBool,
    lost: AtomicBool,
}
impl Channel {
    const fn new() -> Self {
        Self {
            reader: Mutex::new(None),
            active: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            lost: AtomicBool::new(false),
        }
    }
    fn begin(
        &self,
        owner: &str,
        initial: Controlled,
        zone: Option<ZoneKey>,
    ) -> Result<ReactionSubscription, Error> {
        let world = initial.world;
        let package = caller(owner, world)?;
        let current = controlled()?;
        if !current.same_instance(&initial) || current.player != initial.player {
            return Err(Error::NotControlled);
        }
        let source = routing::travel_generation(zone.is_some()).ok_or(Error::Unavailable)?;
        let session = reaction::session()?;
        let mut slot = self.reader.try_lock().map_err(|_| Error::Busy)?;
        if slot.as_ref().is_some_and(|w| w.selection.active()) {
            return Err(Error::Busy);
        }
        let last_id = SERIAL
            .try_update(AcqRel, Acquire, |s| s.checked_add(1))
            .map_err(|_| Error::Capacity)?;
        let mut stream = Stream {
            last_id,
            ..Default::default()
        };
        let id = ReactionSubscription {
            world,
            session,
            id: stream.register(owner, world, session)?,
        };
        let selection = Selection {
            initial,
            zone,
            source,
            package,
            generation: package.generation(),
        };
        *slot = Some(Watch {
            selection,
            id,
            stream,
            sample: None,
            last: 0,
            pending: None,
            running: None,
        });
        self.lost.store(false, Release);
        self.active.store(true, Release);
        self.dirty.store(true, Release);
        Ok(id)
    }
    fn with<T>(
        &self,
        id: ReactionSubscription,
        f: impl FnOnce(&mut Watch) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut slot = self.reader.try_lock().map_err(|_| Error::Busy)?;
        let w = slot
            .as_mut()
            .filter(|w| w.id == id && w.selection.active())
            .ok_or(Error::Stale)?;
        f(w)
    }
    pub(in crate::player) fn command(
        &self,
        owner: &str,
        cursor: ReactionCursor,
        op: u32,
        n: u64,
    ) -> Result<(), Error> {
        let ctx = caller(owner, cursor.world)?;
        self.with(cursor.subscription(), |w| {
            if !std::ptr::eq(ctx, w.selection.package) {
                return Err(Error::Stale);
            }
            w.queue(owner, cursor, op, n)?;
            self.dirty.store(true, Release);
            Ok(())
        })
    }
    pub(in crate::player) fn arm(
        &self,
        owner: &str,
        cursor: ReactionCursor,
        signal: Signal,
    ) -> Result<bool, Error> {
        self.with(cursor.subscription(), |w| {
            w.stream.arm(owner, cursor, signal)
        })
    }
    pub(in crate::player) fn close(
        &self,
        owner: &str,
        id: ReactionSubscription,
    ) -> Result<ReactionSubscription, Error> {
        let mut slot = self.reader.try_lock().map_err(|_| Error::Busy)?;
        let w = slot.as_mut().filter(|w| w.id == id).ok_or(Error::Stale)?;
        w.stream.release(owner, id.id)?;
        self.active.store(false, Release);
        *slot = None;
        Ok(id)
    }
    fn next(
        &self,
        owner: &str,
        c: ReactionCursor,
    ) -> Result<Option<(ReactionCursor, State)>, Error> {
        self.with(c.subscription(), |w| {
            match w.stream.read(owner, c.id, c.position)? {
                None => Ok(None),
                Some((position, Change::Changed(s))) => {
                    Ok(Some((ReactionCursor { position, ..c }, s)))
                }
                Some((_, Change::Gap(Err(e)))) => Err(e),
                _ => Err(Error::Changed),
            }
        })
    }
    fn invalidate(&self) {
        if self.active.load(Acquire) {
            self.dirty.store(true, Release)
        }
    }
    fn refresh(&self) {
        if !self.active.load(Acquire) {
            return;
        }
        let Ok(mut slot) = self.reader.try_lock() else {
            return;
        };
        let Some(w) = slot.as_mut() else { return };
        if self.lost.load(Acquire) || !w.selection.active() {
            self.active.store(false, Release);
            *slot = None;
        } else if self.ready.swap(false, AcqRel)
            && let Some(&(result, n)) = w.running.as_ref().and_then(|x| x.done.get())
        {
            w.running = None;
            w.publish(result, n)
        }
    }
    fn needed(&self) -> bool {
        self.active.load(Acquire) && self.dirty.load(Acquire)
    }
    fn serve(
        &self,
        session: &story::image::Session,
        generation: u64,
        scope: Option<story::Scope>,
        valid: &impl Fn(bool) -> bool,
    ) {
        if !self.needed() {
            return;
        }
        let (key, prior, order, x) = {
            let Ok(mut slot) = self.reader.try_lock() else {
                return;
            };
            let Some(w) = slot.as_mut() else { return };
            if w.running.is_some() || !self.dirty.swap(false, AcqRel) {
                return;
            }
            let x = Arc::new(Exchange::default());
            w.running = Some(x.clone());
            (
                w.selection,
                w.sample,
                w.pending.take().unwrap_or(Order {
                    action: Action::Read,
                    request: 0,
                }),
                x,
            )
        };
        let check = || {
            key.source == generation
                && key.active()
                && !self.lost.load(Acquire)
                && !x.cancelled.load(Acquire)
                && valid(key.zone.is_some())
        };
        let result = scope
            .filter(|_| check())
            .ok_or(Error::Stale)
            .and_then(|scope| execute(session, scope, key, prior, order, &check));
        let _ = x.done.set((result, order.request));
        self.ready.store(true, Release);
    }
}

fn handles(members: &[Target], prior: Option<Sample>) -> Result<[u64; 4], Error> {
    fn resolve<const N: usize>(
        members: [Target; N],
        prior: Option<Sample>,
    ) -> Result<[u64; 4], Error> {
        let mut out = [0; 4];
        out[..N].copy_from_slice(&server_handles(
            members[0].world,
            members.map(|t| t.uuid),
            prior.map(|s| std::array::from_fn(|i| s.handles[i])),
        )?);
        Ok(out)
    }
    match *members {
        [a] => resolve([a], prior),
        [a, b] => resolve([a, b], prior),
        [a, b, c] => resolve([a, b, c], prior),
        [a, b, c, d] => resolve([a, b, c, d], prior),
        _ => Err(Error::Capacity),
    }
}
fn execute(
    session: &story::image::Session,
    scope: story::Scope,
    key: Selection,
    prior: Option<Sample>,
    order: Order,
    check: &impl Fn() -> bool,
) -> Result<Sample, Error> {
    let epoch = CONTROL.load(Acquire);
    let initial = key.initial;
    let player = initial.player;
    let (state, handles) = if let Some(zone) = key.zone {
        let actor = initial.target();
        let current = controlled()?;
        if current.player != player || current.target() != actor {
            return Err(Error::NotControlled);
        }
        let [hero, trigger] = server_handles(
            actor.world,
            [actor.uuid, zone.trigger],
            prior.map(|s| [s.handles[0], s.handles[1]]),
        )?;
        let ([x, y, z], inside) = story::zone::inspect(session, actor, zone.trigger)?;
        (
            State::Zone(ZoneState {
                actor,
                trigger: zone.trigger,
                x,
                y,
                z,
                inside: u32::from(inside),
                request: 0,
            }),
            [hero, trigger, 0, 0],
        )
    } else {
        let roster = roster::roster(initial.world, player)?;
        if let Some(Sample {
            state: State::Party(p),
            ..
        }) = prior
            && p.roster() != roster
        {
            return Err(Error::Changed);
        }
        let handles = handles(&roster, prior)?;
        let selected = story::party::inspect(session, player, &roster)?;
        if prior.is_none() && initial.target() != selected {
            return Err(Error::NotControlled);
        }
        // Recheck the client for every explicit read and action. A passive
        // Story notification can precede client publication of the new actor.
        if prior.is_none() || order.request != 0 {
            let current = controlled()?;
            if current.player != player || current.target() != selected {
                return Err(Error::NotControlled);
            }
        }
        let mut members = [PartyState::EMPTY; 4];
        members[..roster.len()].copy_from_slice(&roster);
        (
            State::Party(PartyState {
                player,
                controlled: selected,
                members,
                count: roster.len() as u32,
                request: 0,
            }),
            handles,
        )
    };
    let sample = Sample {
        state,
        epoch,
        handles,
    };
    let selected = state.actor();
    let valid = || check() && epoch == CONTROL.load(Acquire);
    if !valid() {
        return Err(Error::Changed);
    }
    if matches!(order.action, Action::Read) {
        return Ok(sample);
    }
    let old = prior.ok_or(Error::Stale)?;
    if old != sample {
        return Err(Error::Changed);
    }
    match (order.action, key.zone, state) {
        (Action::Select(to), None, State::Party(_)) => {
            story::party::switch(session, scope, player, selected, to, valid)?
        }
        (Action::Walk, Some(z), State::Zone(from)) => story::zone::walk(
            session,
            scope,
            selected,
            [z.x, z.y, z.z],
            z.trigger,
            from.inside == 1,
            order.request,
            valid,
        )?,
        _ => return Err(Error::Invalid),
    }
    // The command row carries the last pre-dispatch observation. Only
    // subsequent notifications or explicit reads can report the effect.
    if !check() {
        return Err(Error::OutcomeUnknown);
    }
    Ok(sample)
}

pub(in crate::player) fn begin_party(
    o: &str,
    key: Controlled,
) -> Result<ReactionSubscription, Error> {
    PARTY.begin(o, key, None)
}
pub(in crate::player) fn begin_zone(o: &str, key: ZoneKey) -> Result<ReactionSubscription, Error> {
    ZONE.begin(o, key.actor, Some(key))
}
pub(in crate::player) fn next_party(
    o: &str,
    c: ReactionCursor,
) -> Result<Option<PartyUpdate>, Error> {
    PARTY
        .next(o, c)?
        .map(|(cursor, s)| match s {
            State::Party(state) => Ok(PartyUpdate { cursor, state }),
            _ => Err(Error::Stale),
        })
        .transpose()
}
pub(in crate::player) fn next_zone(
    o: &str,
    c: ReactionCursor,
) -> Result<Option<ZoneUpdate>, Error> {
    ZONE.next(o, c)?
        .map(|(cursor, s)| match s {
            State::Zone(state) => Ok(ZoneUpdate { cursor, state }),
            _ => Err(Error::Stale),
        })
        .transpose()
}

pub(in crate::player) fn retire(world: u64) {
    for ch in [&PARTY, &ZONE] {
        if let Ok(mut slot) = ch.reader.try_lock() {
            if slot.as_ref().is_some_and(|w| w.id.world <= world) {
                ch.active.store(false, Release);
                *slot = None;
            }
        } else {
            ch.lost.store(true, Release)
        }
    }
}
pub(in crate::player::inapi) fn lost() {
    for ch in [&PARTY, &ZONE] {
        ch.lost.store(true, Release)
    }
}
pub(in crate::player::inapi) fn event(id: u32, args: usize) {
    if story::party::relevant(id) {
        CONTROL.fetch_add(1, AcqRel);
        PARTY.invalidate();
        ZONE.invalidate()
    } else if ZONE.active.load(Acquire) && story::zone::relevant(id) {
        use story::zone::Observed::*;
        let Ok(slot) = ZONE.reader.try_lock() else {
            return ZONE.invalidate();
        };
        let Some(key) = slot.as_ref().and_then(|w| w.selection.zone) else {
            return;
        };
        let matches = match story::zone::event(id, args) {
            Ok(Some(Crossing(a, t, _))) => a == key.actor.uuid && t == key.trigger,
            Ok(Some(Teleported(a) | Cancelled(a, _) | Arrived(a, _))) => a == key.actor.uuid,
            Ok(None) => false,
            Err(()) => true,
        };
        if matches {
            ZONE.invalidate()
        }
    }
}
pub(in crate::player::inapi) fn refresh() {
    PARTY.refresh();
    ZONE.refresh()
}
pub(in crate::player::inapi) fn needs_server() -> bool {
    PARTY.needed() || ZONE.needed()
}

#[cfg(test)]
mod tests;
pub(in crate::player::inapi) fn server(
    session: &story::image::Session,
    generation: u64,
    scope: Option<story::Scope>,
    valid: impl Fn(bool) -> bool,
) {
    for ch in [&PARTY, &ZONE] {
        ch.serve(session, generation, scope, &valid)
    }
}
