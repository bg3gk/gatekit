//! One Story mapping, owner thread and UI binding for InAPI operations.
//! Read event arguments before forwarding. Commit successful Story transitions
//! on return. Reaction notifications may arrive synchronously during an action.
use super::{
    activation,
    check_api::SOURCE as check,
    creation_api::SOURCE as creation,
    dialogue_api::SOURCE as dialogue,
    events::{attack, cower, flag, status_change, status_request, travel},
    opening::engine as opening,
    reaction,
    split_api::SOURCE as split,
    story::{self, Route, image, thread},
    trade_api::SOURCE as trade,
    ui::focus::SOURCE as focus,
    ui::keyboard::SOURCE as keyboard,
    ui::mouse::SOURCE as mouse,
    ui::pad,
    ui::property::SOURCE as property,
    world,
};
mod inventory;
mod slots;
use crate::player::{bindings::Hub, visitor};
use gatekit_sdk::bindings as abi;
use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
    },
};

static SAVED_MAPPING: AtomicU64 = AtomicU64::new(0);

pub(in crate::player) fn saved() {
    if let Some(engine) = ENGINE.get() {
        SAVED_MAPPING.store(engine.generation.load(Acquire), Release);
    }
}

static ENGINE: OnceLock<Engine> = OnceLock::new();

pub(super) fn binding_hub() -> Option<Arc<Hub>> {
    ENGINE.get()?.hub.upgrade()
}

#[derive(Clone, Copy)]
struct Mapping {
    generation: u64,
    sources: story::Sources,
    owner: usize,
    thread: u32,
    scope: Option<story::Scope>,
}
struct Engine {
    slots: slots::Slots,
    session: image::Session,
    hub: Weak<Hub>,
    generation: AtomicU64,
    mapping: Mutex<Option<Mapping>>,
    call: u32,
    original: usize,
    relay: OnceLock<Option<usize>>,
    ready: AtomicBool,
    ui_ready: AtomicBool,
    servicing: AtomicBool,
}
pub(in crate::player) fn install(hub: &Arc<Hub>) -> io::Result<()> {
    let session = image::Session::resolve(hub.image)
        .ok_or_else(|| io::Error::other("Unsupported Story image"))?;
    let slots = slots::Slots::resolve(&session)
        .ok_or_else(|| io::Error::other("Story slots unavailable"))?;
    let claims = slots::Slots::claims(&session);
    let (call, target) = session.image.ui;
    let original = session.base + target;
    ENGINE
        .set(Engine {
            slots,
            session,
            hub: Arc::downgrade(hub),
            generation: 0.into(),
            mapping: Mutex::new(None),
            call,
            original,
            relay: OnceLock::new(),
            ready: false.into(),
            ui_ready: false.into(),
            servicing: false.into(),
        })
        .map_err(|_| io::Error::other("Duplicate InAPI adapter"))?;
    hub.register("gatekit/inapi-story", &claims)?;
    ENGINE.get().unwrap().ready.store(true, Release);
    Ok(())
}

const KEY: u64 = u64::from_le_bytes(*b"GKINAPUI");
unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    let Some(e) = ENGINE.get() else {
        return abi::REJECTED;
    };
    if key != KEY || generation != 0 {
        return abi::REJECTED;
    }
    if action == abi::DETACH {
        // Revoke admission even if verification finds a foreign change.
        e.ui_ready.store(false, Release);
        super::lose_ui_readers();
        super::ui::lost();
        activation::lost();
        reaction::lost();
    }
    let site = e.session.base + e.call as usize;
    let mut around = [0; 18];
    if !world::local(site - 7, &mut around)
        || around[..8] != [0x49, 0x8b, 0x8e, 0xa0, 0, 0, 0, 0xe8]
        || around[12..] != [0x90, 0x48, 0x8b, 0xcb, 0xff, 0x15]
    {
        return abi::REJECTED;
    }
    visitor::call::exchange(
        site,
        e.original,
        ui_callback as *const () as usize,
        &e.relay,
        [0x90, 0x48],
        action,
    )
}

unsafe extern "C" fn ui_callback(pred: usize) {
    let Some(e) = ENGINE.get() else { return };
    let original: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(e.original) };
    unsafe { original(pred) };
    if crate::player::CLOSED.load(Acquire) {
        return;
    }
    if e.ui_ready.load(Acquire)
        && reaction::needs_ui()
        && std::panic::catch_unwind(|| reaction::ui(pred)).is_err()
    {
        reaction::lost();
    }
    if e.ui_ready.load(Acquire) && opening::needs_ui() {
        let _ = std::panic::catch_unwind(|| opening::ui(pred));
    }
    if e.ui_ready.load(Acquire) && super::ui::requested() {
        let _ = std::panic::catch_unwind(|| super::ui::serve(pred, &e.session));
    }
    if e.ui_ready.load(Acquire)
        && dialogue.requested()
        && std::panic::catch_unwind(|| dialogue.serve(pred, &e.session)).is_err()
    {
        dialogue.lost();
    }
    if e.ui_ready.load(Acquire)
        && creation.requested()
        && std::panic::catch_unwind(|| creation.serve(pred, &e.session)).is_err()
    {
        creation.lost();
    }
    if e.ui_ready.load(Acquire)
        && split.requested()
        && std::panic::catch_unwind(|| split.serve(pred, &e.session)).is_err()
    {
        split.lost();
    }
    if e.ui_ready.load(Acquire)
        && trade.requested()
        && std::panic::catch_unwind(|| trade.serve(pred, &e.session)).is_err()
    {
        trade.lost();
    }
    if e.ui_ready.load(Acquire)
        && check.requested()
        && std::panic::catch_unwind(|| check.serve(pred, &e.session)).is_err()
    {
        check.lost();
    }
    if e.ui_ready.load(Acquire)
        && property.requested()
        && std::panic::catch_unwind(|| property.serve(pred, &e.session)).is_err()
    {
        property.lost();
    }
    if e.ui_ready.load(Acquire)
        && keyboard.requested()
        && std::panic::catch_unwind(|| keyboard.serve(pred, &e.session)).is_err()
    {
        keyboard.lost();
    }
    if e.ui_ready.load(Acquire) {
        for source in &pad::SOURCES {
            if source.requested()
                && std::panic::catch_unwind(|| source.serve(pred, &e.session)).is_err()
            {
                source.lost();
            }
        }
    }
    if e.ui_ready.load(Acquire)
        && mouse.requested()
        && std::panic::catch_unwind(|| mouse.serve(pred, &e.session)).is_err()
    {
        mouse.lost();
    }
    if e.ui_ready.load(Acquire)
        && focus.requested()
        && std::panic::catch_unwind(|| focus.serve(pred, &e.session)).is_err()
    {
        focus.lost();
    }
    if e.ui_ready.load(Acquire)
        && std::panic::catch_unwind(|| activation::serve(pred, &e.session)).is_err()
    {
        activation::lost();
    }
}

pub(super) fn available() -> bool {
    ENGINE.get().is_some_and(|e| e.ready.load(Acquire))
}

pub(super) fn ui_available() -> bool {
    ENGINE
        .get()
        .is_some_and(|e| e.ready.load(Acquire) && e.ui_ready.load(Acquire))
}

pub(super) fn open_generation() -> Option<u64> {
    ENGINE.get()?.source(|s| s.open)
}
pub(super) fn flag_generation() -> Option<u64> {
    ENGINE.get()?.source(|s| s.flag)
}

pub(super) fn status_change_generation() -> Option<u64> {
    ENGINE.get()?.source(|s| s.status_change)
}

pub(super) fn status_request_generation() -> Option<u64> {
    ENGINE.get()?.source(|s| s.status_request)
}

pub(super) fn attack_generation() -> Option<u64> {
    ENGINE.get()?.source(|s| s.attack)
}

pub(super) fn travel_generation(zone: bool) -> Option<u64> {
    ENGINE
        .get()?
        .source(|s| if zone { s.zone } else { s.party })
}

pub(super) fn cower_generation() -> Option<u64> {
    ENGINE.get()?.source(|s| s.cower)
}

pub(super) fn reaction_generation() -> Option<u64> {
    let engine = ENGINE.get()?;
    engine
        .ui_ready
        .load(Acquire)
        .then(|| engine.source(|s| s.combat))
        .flatten()
}

pub(super) fn combat_source() -> Result<(u64, bool), super::Error> {
    use super::Error;
    let e = ENGINE.get().ok_or(Error::Unavailable)?;
    let m = e
        .current()
        .map_err(|_| Error::Busy)?
        .ok_or(Error::Unavailable)?;
    if !m.sources.combat || m.scope.is_none() || !e.slots.owned() {
        return Err(Error::Unavailable);
    }
    Ok((m.generation, e.ui_ready.load(Acquire)))
}

enum Event {
    Start(u64, story::Scope),
    Observation(opening::Observation),
}

impl Engine {
    fn begin_mapping(&self) -> u64 {
        attack::lost();
        cower::lost();
        travel::lost();
        flag::lost();
        status_change::lost();
        status_request::lost();
        let generation = self.generation.fetch_add(1, AcqRel) + 1;
        reaction::lost();
        generation
    }
    fn mapping(&self, generation: u64, owner: usize, rows: usize, count: usize) {
        if owner != 0
            && let Some(sources) = story::mappings(rows, count)
            && let Ok(mut m) = self.mapping.try_lock()
            && generation == self.generation.load(Acquire)
        {
            *m = Some(Mapping {
                generation,
                sources,
                owner,
                thread: thread(),
                scope: None,
            });
        }
    }
    fn current(&self) -> Result<Option<Mapping>, ()> {
        if crate::player::CLOSED.load(Acquire) {
            return Ok(None);
        }
        let m = *self.mapping.try_lock().map_err(|_| ())?;
        Ok(m.filter(|m| m.generation == self.generation.load(Acquire) && self.ready.load(Acquire)))
    }
    fn source(&self, includes: impl FnOnce(story::Sources) -> bool) -> Option<u64> {
        self.current()
            .ok()?
            .filter(|m| includes(m.sources) && m.scope.is_some() && self.slots.owned())
            .map(|m| m.generation)
    }
    fn same_scope(&self, m: Mapping) -> bool {
        m.scope.is_some() && story::scope(&self.session, m.owner).ok() == m.scope
    }

    fn event(&self, owner: usize, id: u32, args: usize) -> Option<Event> {
        cower::event(id, args);
        travel::event(id, args);
        story::runtime_status::event(id, args, || {
            self.current().ok().flatten().is_some_and(|m| {
                m.sources.status_change
                    && m.sources.status_request
                    && m.owner == owner
                    && m.thread == thread()
                    && self.slots.owned()
                    && self.same_scope(m)
            })
        });
        status_change::event(id, args, |generation| {
            self.current().ok().flatten().is_some_and(|m| {
                m.sources.status_change
                    && m.generation == generation
                    && m.owner == owner
                    && m.thread == thread()
                    && self.slots.owned()
                    && self.same_scope(m)
            })
        });
        flag::event(id, args, || {
            self.current().ok().flatten().is_some_and(|m| {
                m.sources.flag && m.owner == owner && m.thread == thread() && self.same_scope(m)
            })
        });
        let reactions = reaction::listens();
        let attacks = attack::listens();
        let route = story::route(id, reactions || attacks, opening::listens())?;
        if let Route::Reaction(ord) = route {
            // An empty snapshot only needs ActionNeeded for invalidation.
            let reaction = reactions && ord != 263 && (ord == 1203 || reaction::needs_server());
            let attack = attacks && story::attack_event(ord);
            if !reaction && !attack {
                return None;
            }
            let mapping = self.current().ok().flatten().filter(|m| {
                ((attack && m.sources.attack) || (reaction && m.sources.combat))
                    && m.owner == owner
                    && m.thread == thread()
                    && self.same_scope(*m)
            });
            let event = mapping.and_then(|m| {
                let (event, direct) = story::combat_event(ord, args)?;
                Some((m.generation, event, direct))
            });
            if attack {
                if mapping.is_some_and(|m| m.sources.attack) {
                    attack::event(event);
                } else {
                    attack::lost();
                }
            }
            if reaction {
                reaction::event(
                    event
                        .filter(|_| mapping.is_some_and(|m| m.sources.combat))
                        .map(|(generation, event, _)| (generation, event)),
                );
            }
            return None;
        }
        let m = self.current().ok()??;
        if m.owner != owner || m.thread != thread() {
            return None;
        }
        if matches!(route, Route::Start | Route::Leave) {
            {
                let mut current = self.mapping.try_lock().ok()?;
                let current = current.as_mut()?;
                if current.generation != m.generation {
                    return None;
                }
                SAVED_MAPPING.store(0, Release);
                current.scope = None;
                attack::lost();
                cower::lost();
                travel::lost();
                flag::lost();
                status_change::lost();
                status_request::lost();
                reaction::lost();
            }
            if route == Route::Start && story::retail(args) {
                return Some(Event::Start(
                    m.generation,
                    story::scope(&self.session, owner).ok()?,
                ));
            }
            return None;
        }
        if !m.sources.open {
            return None;
        }
        opening::event(id, args, m.generation, || self.same_scope(m)).map(Event::Observation)
    }

    fn finish(&self, owner: usize, event: Event, code: i32) {
        if code != 0 {
            return;
        }
        match event {
            Event::Start(generation, scope) => {
                if let Ok(mut g) = self.mapping.try_lock()
                    && let Some(m) = g.as_mut()
                    && m.owner == owner
                    && m.generation == generation
                {
                    m.scope = Some(scope);
                }
            }
            Event::Observation(observation) => opening::finish(observation),
        }
    }
}

// SDL owner, outside the binding registry drain. Resolve the UI source on
// demand, preserving exclusive bindings already claimed by another provider.
pub(in crate::player) fn refresh() {
    if crate::player::CLOSED.load(Acquire) {
        return;
    }
    let work = opening::requested();
    attack::refresh();
    cower::refresh();
    travel::refresh();
    flag::refresh();
    status_change::refresh();
    status_request::refresh();
    let combat = reaction::requested();
    let query = super::ui::requested();
    let activate = activation::requested();
    let watch = dialogue.requested()
        || creation.requested()
        || split.requested()
        || trade.requested()
        || check.requested()
        || property.requested()
        || keyboard.requested()
        || mouse.requested()
        || pad::requested()
        || focus.requested();
    if !combat && work.is_none() && !query && !activate && !watch {
        return;
    }
    let ready = ENGINE.get().is_some_and(Engine::ensure_ui);
    if watch && !ready {
        super::lose_ui_readers();
    }
    if (creation.requested()
        || split.requested()
        || trade.requested()
        || check.requested()
        || property.requested()
        || keyboard.requested()
        || mouse.requested()
        || pad::requested()
        || focus.requested())
        && ready
        && !super::ui::prepare()
    {
        creation.lost();
        split.lost();
        trade.lost();
        check.lost();
        property.lost();
        focus.lost();
        keyboard.lost();
        mouse.lost();
        for source in &pad::SOURCES {
            source.lost();
        }
    }
    if activate && activation::needs_inventory() && !inventory::ensure() {
        activation::lost();
    }
    if (query || activate) && (!ready || !super::ui::prepare()) {
        super::ui::lost();
        activation::lost();
    }
    if combat && !ready {
        reaction::lost();
    }
    if let Some(work) = work {
        work.bound(ready);
    }
}

impl Engine {
    fn ensure_ui(&self) -> bool {
        if !self.ui_ready.load(Acquire) {
            let claim = abi::Binding::module(
                KEY,
                "inapi.ui",
                self.session.digest,
                self.call,
                5,
                "x64-direct-call",
                adapter,
            )
            .exclusive();
            if self
                .hub
                .upgrade()
                .is_none_or(|h| h.register("gatekit/inapi-ui", &[claim]).is_err())
            {
                return false;
            }
            self.ui_ready.store(true, Release);
        }
        true
    }

    fn drained(&self, owner: usize) {
        if (!opening::needs_server()
            && !attack::needs_server()
            && !reaction::needs_server()
            && !cower::needs_server()
            && !travel::needs_server()
            && !status_change::needs_server()
            && !status_request::needs_server()
            && !flag::needs_server())
            || self.servicing.load(Acquire)
        {
            return;
        }
        // A busy snapshot skips this drain only. No event was consumed, so
        // contention here must not invalidate an already dispatched action.
        let Ok(current) = self.current() else { return };
        let Some(mapping) = current else {
            if reaction::needs_server() {
                reaction::lost();
            }
            return;
        };
        if thread() != mapping.thread || owner != mapping.owner || self.servicing.swap(true, AcqRel)
        {
            return;
        }
        struct ReleaseGuard<'a>(&'a AtomicBool);
        impl Drop for ReleaseGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Release);
            }
        }
        let mut mapping = mapping;
        let _reset = ReleaseGuard(&self.servicing);
        // Only a verified save authorizes rebinding Running. Never rebase
        // across Story transitions or while servicing a nested request.
        if SAVED_MAPPING.load(Acquire) == mapping.generation
            && let Some(prior) = mapping.scope
            && self.slots.owned()
            && let Ok(now) = story::scope(&self.session, owner)
            && let Ok(mut current) = self.mapping.try_lock()
            && let Some(m) = current.as_mut()
            && m.generation == mapping.generation
            && m.scope == Some(prior)
            && SAVED_MAPPING
                .compare_exchange(mapping.generation, 0, AcqRel, Acquire)
                .is_ok()
            && now.resumes(prior)
        {
            mapping.scope = Some(now);
            m.scope = Some(now);
        }
        if status_change::needs_server() {
            status_change::server(mapping.generation, || {
                mapping.sources.status_change && self.slots.owned() && self.same_scope(mapping)
            });
        }
        if status_request::needs_server() {
            status_request::server(&self.session, mapping.generation, mapping.scope, || {
                mapping.sources.status_request
                    && mapping.sources.status_change
                    && self.slots.owned()
                    && self.same_scope(mapping)
            });
        }
        if travel::needs_server() {
            travel::server(&self.session, mapping.generation, mapping.scope, |zone| {
                (if zone {
                    mapping.sources.zone
                } else {
                    mapping.sources.party
                }) && self.slots.owned()
                    && self.same_scope(mapping)
            });
        }
        if attack::needs_server() {
            attack::server(&self.session, mapping.generation, mapping.scope, || {
                mapping.sources.attack && self.slots.owned() && self.same_scope(mapping)
            });
        }
        if flag::needs_server() {
            flag::server(&self.session, mapping.generation, mapping.scope, || {
                mapping.sources.flag && self.slots.owned() && self.same_scope(mapping)
            });
        }
        if cower::needs_server() {
            cower::server(&self.session, mapping.generation, mapping.scope, || {
                mapping.sources.cower && self.slots.owned() && self.same_scope(mapping)
            });
        }
        if reaction::needs_server() {
            if mapping.sources.combat && self.slots.owned() && self.same_scope(mapping) {
                if self.ui_ready.load(Acquire) {
                    reaction::server(mapping.generation, |actor| {
                        story::reaction_control(&self.session, actor)
                    });
                }
            } else {
                reaction::lost();
            }
        }
        if opening::needs_server() {
            opening::server(&self.session, || self.same_scope(mapping));
        }
    }
}
