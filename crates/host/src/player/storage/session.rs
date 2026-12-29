//! The provider calls these methods at engine boundaries on the event thread.
//! Only the storage worker opens a selected LSV, always read-only.
mod live;
use super::{Hub, Local, Role, Sections, World, canonical, invalid};
use crate::player::inapi::events::{Delivery, Request, Signal};
use crate::player::{Context, Event, LIVE, message, reload, sdk, world};
use crate::research::inspector::ResearchTarget;
pub(in crate::player) use live::Live;
use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, ThreadId},
};

#[derive(Default)]
struct Phase {
    live: Option<Live>,
    generation: u64,
    observed: Option<world::Sample>,
    catalog_revision: u64,
    role: Option<Role>,
    pending: Option<u64>,
    last_transaction: u64,
    stopped: bool,
}

impl Phase {
    fn publication_state(&self) -> (u64, Option<Role>, u64) {
        (self.generation, self.role, self.catalog_revision)
    }

    fn running_world(&self) -> u64 {
        if !self.stopped
            && self.role == Some(Role::Host)
            && self.pending.is_none()
            && self.live.as_ref().is_none_or(Live::idle)
            && self.observed.is_none_or(|sample| sample.running())
        {
            self.generation
        } else {
            0
        }
    }
}

pub struct Session {
    storage: Arc<Hub>,
    plugins: Vec<&'static Context>,
    pub(in crate::player) scripts: crate::player::exchange::extensions::Scripts,
    capabilities: u64,
    owner: ThreadId,
    world: Option<world::Provider>,
    phase: Mutex<Phase>,
    dispatching: AtomicBool,
    // Target discovery must never take the provider transition lock on a worker.
    running_world: AtomicU64,
    observed: Mutex<Option<world::Sample>>,
    publish_pending: AtomicBool,
    publication_epoch: AtomicU64,
    closing: AtomicBool,
    // Admission closes before the registry drains. Only its completion
    // permits a returning dispatcher to release package resources.
    shutdown_requested: AtomicBool,
    pub(in crate::player) waits: Delivery,
    retiring_streams: AtomicU64,
}

// Move the phase to the admitted caller. No state lock is held across a
// native callback, including final wakes during a world transition.
struct Dispatch<'a> {
    session: &'a Session,
    phase: Phase,
}

impl Drop for Dispatch<'_> {
    fn drop(&mut self) {
        // Only an admitted dispatcher accesses the phase after startup.
        *self.session.phase.try_lock().expect("exclusive dispatcher") =
            std::mem::take(&mut self.phase);
        // Acquire a concurrent shutdown request before checking for completion.
        self.session.dispatching.swap(false, Ordering::AcqRel);
    }
}

impl Session {
    fn admit(&self) -> Option<Dispatch<'_>> {
        if self.dispatching.swap(true, Ordering::AcqRel) {
            return None;
        }
        let Ok(mut phase) = self.phase.try_lock() else {
            self.dispatching.store(false, Ordering::Release);
            return None;
        };
        Some(Dispatch {
            session: self,
            phase: std::mem::take(&mut *phase),
        })
    }

    pub(in crate::player) fn new(plugins: Vec<&'static Context>, capabilities: u64) -> Self {
        Self {
            storage: plugins
                .first()
                .map(|ctx| ctx.services.storage.clone())
                .unwrap_or_default(),
            plugins,
            scripts: Default::default(),
            capabilities,
            owner: thread::current().id(),
            world: None,
            phase: Mutex::default(),
            dispatching: false.into(),
            running_world: AtomicU64::new(0),
            observed: Mutex::default(),
            publish_pending: AtomicBool::new(false),
            publication_epoch: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            shutdown_requested: AtomicBool::new(false),
            waits: Delivery::default(),
            retiring_streams: AtomicU64::new(0),
        }
    }

    pub(in crate::player) fn with_world(
        mut self,
        world: Option<world::Provider>,
        live: Option<Live>,
    ) -> Self {
        self.world = world;
        self.phase.get_mut().unwrap().live = live;
        self
    }

    pub(in crate::player) fn refresh_world(&self, signalled: bool) {
        if signalled && let Some(provider) = &self.world {
            let _ = self.changed(|| provider.take());
        } else if self.publish_pending.load(Ordering::Acquire) {
            // A reader held the old copy when the owner replaced the world.
            // Publish the current phase without replaying any event.
            let _ = self.transition(sdk::CAN_WORLD, |_| Ok(()));
        }
        // Publish after world transitions, before taking the ready batch.
        let mut inspector = Vec::new();
        crate::player::inapi::health::refresh(&mut inspector);
        crate::player::inapi::spatial::refresh();
        let retired = self.retiring_streams.load(Ordering::Acquire);
        if retired != 0 {
            self.retire_streams(retired);
        }
        if self.waits.ready() {
            let _ = self.transition(sdk::CAN_WORLD, |phase| {
                self.waits.dispatch(&self.plugins, phase.generation, false);
                Ok(())
            });
        }
        for signal in inspector {
            signal.notify();
        }
    }

    pub(in crate::player) fn arm_wait(
        &self,
        owner: &str,
        request: Request,
        arm: impl FnOnce(Signal) -> Result<bool, sdk::inapi::Error>,
    ) -> Result<bool, sdk::inapi::Error> {
        use sdk::inapi::Error;
        let (caller, kind, generation) = crate::player::CALL.get();
        let world = request.cursor.world;
        if thread::current().id() != self.owner
            || generation != world
            || matches!(kind, sdk::WORLD_LEAVE | sdk::SHUTDOWN)
            || self.closing.load(Ordering::Acquire)
            || self.storage.generation.load(Ordering::Acquire) != world
        {
            return Err(Error::Stale);
        }
        let ctx = self
            .plugins
            .iter()
            .copied()
            .find(|&ctx| std::ptr::eq(ctx, caller) && ctx.id == owner)
            .ok_or(Error::Stale)?;
        ctx.callback(sdk::INAPI_WAKE, world)
            .ok_or(Error::Unavailable)?;
        self.waits.register(owner, ctx.generation(), request, arm)
    }

    fn changed(&self, read: impl FnOnce() -> Option<world::Change>) -> io::Result<()> {
        self.transition(sdk::CAN_WORLD, |phase| {
            // Close the read window before consuming a pending load signal.
            self.running_world.store(0, Ordering::Release);
            let prior = if self.capabilities & sdk::CAN_RESEARCH != 0 {
                Some((phase.generation, phase.observed))
            } else {
                None
            };
            let mut live = phase.live.take();
            let change = read();
            let result = if let (Some(live), Some(provider)) = (&mut live, &self.world) {
                live.update(self, phase, provider, change, world::protocol::consume())
            } else {
                self.apply_world(phase, change, None)
            };
            phase.live = live;
            if result.is_ok()
                && let Some(before) = prior
                && before != (phase.generation, phase.observed)
                && let Some(observed) = phase.observed.filter(|sample| sample.running())
            {
                crate::player::developer::observed(phase.generation, observed);
            }
            result
        })
    }

    fn apply_world(
        &self,
        phase: &mut Phase,
        change: Option<world::Change>,
        mut loaded: Option<live::Restored>,
    ) -> io::Result<()> {
        let Some(change) = change else { return Ok(()) };
        if change.interrupted {
            self.end_world(phase);
        }
        let Some(next) = change.sample else {
            self.end_world(phase);
            return Ok(());
        };
        if !phase
            .observed
            .is_some_and(|old| next.continues(old, change.resumed))
        {
            self.end_world(phase);
            if !next.running() {
                return Ok(());
            }
            let generation = phase
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("World generations exhausted"))?;
            let sections = loaded
                .as_mut()
                .map(|r| std::mem::take(&mut r.sections))
                .unwrap_or_default();
            let local = loaded.as_mut().and_then(|r| r.local.take());
            let campaign = loaded.as_ref().map(|r| r.campaign.as_str());
            self.enter_phase(phase, generation, Role::Host, campaign, sections, local)?;
        }
        phase.observed = Some(next);
        Ok(())
    }

    /// Internal Rust provider access. The SDK only exposes the context of the
    /// calling plugin. This is deliberately absent from the DLL's C exports.
    pub fn current() -> Option<&'static Self> {
        LIVE.get()
    }

    pub(in crate::player) fn extension_endpoints(&self) -> &[&'static Context] {
        &self.plugins
    }

    pub(in crate::player) fn extension_world(&self) -> u64 {
        let world = self.running_world.load(Ordering::Acquire);
        if self.closing.load(Ordering::Acquire)
            || world != self.storage.generation.load(Ordering::Acquire)
        {
            return 0;
        }
        world
    }

    // A save can temporarily suspend admission without retiring the world.
    pub(in crate::player) fn owns_world(&self, generation: u64) -> bool {
        self.storage.generation.load(Ordering::Acquire) == generation
    }

    // Developer requests enter the same event-thread scope as native
    // callers. A concurrent shutdown revokes admission and drains this
    // transition before running any package's shutdown callback.
    pub(in crate::player) fn extension_call<T>(
        &self,
        run: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        self.transition(sdk::CAN_WORLD | sdk::CAN_RESEARCH, |_| run())
    }

    pub(in crate::player) fn ui_providers(&self) -> Vec<crate::contracts::Owner> {
        use sdk::ui::observe;
        self.plugins
            .iter()
            .filter(|ctx| {
                ctx.active.load(Ordering::Acquire)
                    && ctx.capabilities & sdk::CAN_RESEARCH != 0
                    && ctx.bindings.is_some()
                    && ctx.contracts.exports.iter().any(|key| {
                        key.operation == observe::OPERATION && key.generation == observe::GENERATION
                    })
            })
            .map(|ctx| crate::contracts::Owner {
                package: ctx.id.clone(),
                generation: ctx.generation(),
            })
            .collect()
    }

    pub(in crate::player) fn inspectable(&self) -> bool {
        let required = sdk::CAN_RESEARCH | sdk::CAN_WORLD;
        self.capabilities & required == required && self.world.is_some()
    }

    pub(in crate::player) fn inspection(
        &self,
        generation: u64,
        observed: world::Sample,
    ) -> Option<world::Inspection> {
        let ready = || {
            generation != 0
                && self.inspectable()
                && !self.closing.load(Ordering::Acquire)
                && self.running_world.load(Ordering::Acquire) == generation
        };
        if !ready() {
            return None;
        }
        let view = self.world.as_ref()?.inspection(observed)?;
        ready().then_some(view)
    }

    // Native callbacks can run inside transition(). Never acquire the phase
    // lock from a reader or retain a lock while copying published game rows.
    pub(in crate::player) fn client_view(
        &self,
    ) -> Result<(u64, world::Inspection), sdk::inapi::Error> {
        use sdk::inapi::Error;
        let provider = self.world.as_ref().ok_or(Error::Unavailable)?;
        let generation = self.storage.generation.load(Ordering::Acquire);
        if generation == 0 {
            return Err(Error::NoWorld);
        }
        let ready = || {
            !self.closing.load(Ordering::Acquire)
                && self.running_world.load(Ordering::Acquire) == generation
                && self.storage.generation.load(Ordering::Acquire) == generation
        };
        if !ready() {
            return Err(Error::Unavailable);
        }
        let observed = self
            .observed
            .try_lock()
            .map_err(|_| Error::Unavailable)?
            .ok_or(Error::Unavailable)?;
        let proof = provider.inspection(observed).ok_or(Error::Stale)?;
        ready().then_some((generation, proof)).ok_or(Error::Stale)
    }

    fn send(&self, kind: u32, generation: u64, value: u64) {
        crate::player::developer::event(kind, generation, value);
        let event = Event {
            size: size_of::<Event>() as u32,
            kind,
            generation,
            value,
        };
        if kind == sdk::SHUTDOWN {
            for ctx in self.plugins.iter().rev() {
                ctx.deliver(&event);
            }
        } else {
            for ctx in &self.plugins {
                ctx.deliver(&event);
            }
            crate::player::exchange::drain(&self.plugins, generation);
        }
    }

    // The caller owns delivery order but releases every individual plugin
    // lock before crossing the ABI. Nested provider transitions fail closed.
    fn transition<T>(
        &self,
        required: u64,
        f: impl FnOnce(&mut Phase) -> io::Result<T>,
    ) -> io::Result<T> {
        if self.capabilities & required != required || self.closing.load(Ordering::Acquire) {
            return Err(invalid("Provider capability unavailable"));
        }
        if thread::current().id() != self.owner {
            return Err(invalid("Provider event arrived on the wrong thread"));
        }
        let mut dispatch = self
            .admit()
            .ok_or_else(|| invalid("Overlapping provider callbacks"))?;
        let phase = &mut dispatch.phase;
        if phase.stopped {
            return Err(invalid("Session already ended"));
        }
        let before = phase.publication_state();
        let result = if self.closing.load(Ordering::Acquire) {
            Err(invalid("Session closing"))
        } else {
            f(phase)
        };
        // Only the event owner writes this stamp. A staging worker must
        // never acquire the phase lock and interfere with event delivery.
        if before != phase.publication_state() {
            let epoch = self.publication_epoch.load(Ordering::Relaxed);
            self.publication_epoch
                .store(epoch.saturating_add(1), Ordering::Release);
        }
        let generation = phase.running_world();
        let mut published = false;
        if generation == 0 {
            self.running_world.store(0, Ordering::Release);
            self.publish_pending.store(false, Ordering::Release);
        } else if self.running_world.load(Ordering::Relaxed) != generation {
            self.running_world.store(0, Ordering::Release);
            if let Ok(mut observed) = self.observed.try_lock() {
                *observed = phase.observed;
                self.running_world.store(generation, Ordering::Release);
                published = true;
                self.publish_pending.store(false, Ordering::Release);
            } else {
                self.publish_pending.store(true, Ordering::Release);
            }
        }
        drop(dispatch);
        if published && !self.closing.load(Ordering::Acquire) {
            crate::player::world_tasks::publish(generation);
            if self.capabilities & sdk::CAN_RESEARCH != 0 {
                crate::player::developer::task_world(generation);
            }
        }
        if self.shutdown_requested.load(Ordering::Acquire) {
            self.shutdown();
        }
        result
    }

    fn staging_epoch(&self) -> io::Result<u64> {
        if self.closing.load(Ordering::Acquire) {
            return Err(invalid("Session closing"));
        }
        match self.publication_epoch.load(Ordering::Acquire) {
            u64::MAX => Err(invalid("Publication epochs exhausted")),
            epoch => Ok(epoch),
        }
    }

    pub(in crate::player) fn stage(
        &self,
        state: &std::path::Path,
        id: Option<&str>,
    ) -> io::Result<reload::Staged> {
        reload::read(&self.plugins, self.staging_epoch()?, state, id)
    }

    pub(in crate::player) fn stage_responder(
        &self,
        state: &std::path::Path,
        id: &str,
        image: &str,
    ) -> io::Result<reload::Replacement> {
        reload::Replacement::stage(&self.plugins, self.staging_epoch()?, state, id, image)
    }

    pub(in crate::player) fn replace_responder(
        &self,
        staged: reload::Replacement,
    ) -> io::Result<u64> {
        self.transition(0, |phase| {
            if phase.pending.is_some() {
                return Err(invalid(
                    "Cannot replace a responder during a save transaction",
                ));
            }
            staged.commit(&self.plugins, self.staging_epoch()?)
        })
    }

    fn research_subscriber(&self, world: u64, id: &str) -> io::Result<(&Context, sdk::Callback)> {
        let required = sdk::CAN_WORLD | sdk::CAN_RESEARCH;
        if self.capabilities & required != required
            || self.closing.load(Ordering::Acquire)
            || world == 0
        {
            return Err(invalid(
                "Research requires an active local world outside a save",
            ));
        }
        self.plugins
            .iter()
            .find(|ctx| ctx.id == id)
            .and_then(|ctx| {
                ctx.callback(sdk::RESEARCH, world)
                    .map(|callback| (*ctx, callback))
            })
            .ok_or_else(|| invalid("No active native research subscriber for this package"))
    }

    pub(crate) fn research_target(&self, session: &str, id: &str) -> io::Result<ResearchTarget> {
        let world = self.running_world.load(Ordering::Acquire);
        let (ctx, _) = self.research_subscriber(world, id)?;
        Ok(ResearchTarget {
            session: session.into(),
            package: id.into(),
            revision: ctx.revision().sha256,
            generation: ctx.generation(),
            world,
        })
    }

    pub(in crate::player) fn research(
        &self,
        target: &ResearchTarget,
        selector: std::num::NonZeroU32,
    ) -> io::Result<u64> {
        self.transition(sdk::CAN_WORLD | sdk::CAN_RESEARCH, |phase| {
            let (ctx, callback) =
                self.research_subscriber(phase.running_world(), &target.package)?;
            if target.world != phase.generation
                || target.generation != ctx.generation()
                || target.revision != ctx.revision().sha256
                || self
                    .world
                    .as_ref()
                    .is_some_and(|p| !p.research_ready(phase.observed))
            {
                return Err(invalid("Research target expired"));
            }
            let event = Event {
                size: size_of::<Event>() as u32,
                kind: sdk::RESEARCH,
                generation: phase.generation,
                value: u64::from(selector.get()),
            };
            ctx.call(event.kind, event.generation, || unsafe { callback(&event) });
            Ok(phase.generation)
        })
    }

    pub(in crate::player) fn reload(&self, staged: reload::Staged) -> io::Result<u64> {
        self.transition(0, |phase| {
            if phase.pending.is_some() {
                return Err(invalid("Cannot replace code during a save transaction"));
            }
            reload::apply(&self.plugins, self.staging_epoch()?, staged)
        })
    }

    pub(in crate::player) fn ready(&self) {
        let _ = self.transition(0, |phase| {
            if self.capabilities & sdk::CAN_LOCALIZE != 0 {
                phase.catalog_revision = 1;
                self.send(sdk::CATALOG_CHANGED, 0, phase.catalog_revision);
            }
            if !self.closing.load(Ordering::Acquire) {
                self.send(sdk::READY, 0, 0);
            }
            Ok(())
        });
    }

    /// Atomically replace the package translations for the running game
    /// language. Subscribers can query the new catalog from the callback.
    pub fn publish_catalog(&self, catalog: gatekit_i18n::Catalog) -> io::Result<()> {
        use crate::player::localization::Messages;
        let messages = Messages::new(catalog)?;
        self.publish_messages(messages, None).map(|_| ())
    }

    pub(in crate::player) fn catalog(&self) -> Option<&'static crate::player::CatalogService> {
        let ctx = *self.plugins.first()?;
        Some(&ctx.services.localization)
    }

    pub(in crate::player) fn stage_catalog(
        &self,
        state: &std::path::Path,
        id: &str,
    ) -> io::Result<(crate::player::localization::Messages, u64)> {
        let epoch = self.staging_epoch()?;
        let ctx = self
            .plugins
            .iter()
            .find(|ctx| ctx.id == id && ctx.active.load(Ordering::Acquire))
            .ok_or_else(|| invalid("Package is unavailable"))?;
        Ok((ctx.services.localization.stage(state, ctx)?, epoch))
    }

    pub(in crate::player) fn publish_messages(
        &self,
        mut messages: crate::player::localization::Messages,
        expected: Option<u64>,
    ) -> io::Result<u64> {
        self.transition(sdk::CAN_LOCALIZE, |phase| {
            if let Some(epoch) = expected
                && epoch != self.staging_epoch()?
            {
                return Err(invalid("World or catalog changed during staging"));
            }
            let revision = phase
                .catalog_revision
                .checked_add(1)
                .ok_or_else(|| invalid("Catalog revision exhausted"))?;
            let Some(ctx) = self.plugins.first() else {
                return Ok(phase.catalog_revision);
            };
            messages.revision = revision;
            ctx.services.localization.publish(messages)?;
            phase.catalog_revision = revision;
            let generation = if phase.role.is_some() {
                phase.generation
            } else {
                0
            };
            self.send(sdk::CATALOG_CHANGED, generation, revision);
            Ok(revision)
        })
    }

    pub(in crate::player) fn key_down(&self, key: u64) {
        let _ = self.transition(sdk::CAN_INPUT, |phase| {
            let generation = if phase.role.is_some() {
                phase.generation
            } else {
                0
            };
            self.send(sdk::KEY_DOWN, generation, key);
            Ok(())
        });
    }

    pub(in crate::player) fn close_admission(&self) {
        self.closing.store(true, Ordering::Release);
    }

    pub(in crate::player) fn shutdown(&self) {
        self.close_admission();
        self.shutdown_requested.store(true, Ordering::Release);
        if let Some(mut dispatch) = self.admit()
            && !dispatch.phase.stopped
        {
            let phase = &mut dispatch.phase;
            self.end_world(phase);
            phase.live = None;
            self.send(sdk::SHUTDOWN, 0, 0);
            phase.stopped = true;
        }
    }

    /// A fresh generation is required even when the same slot is reloaded.
    /// Omit verified_campaign if its stability is unknown. Guest worlds never
    /// receive a host section, even if the provider supplied one by mistake.
    pub fn enter(
        &self,
        generation: u64,
        role: Role,
        verified_campaign: Option<&str>,
        sections: Sections,
    ) -> io::Result<()> {
        self.transition(sdk::CAN_WORLD, |phase| {
            self.enter_phase(phase, generation, role, verified_campaign, sections, None)
        })
    }

    fn enter_phase(
        &self,
        phase: &mut Phase,
        generation: u64,
        role: Role,
        verified_campaign: Option<&str>,
        sections: Sections,
        local: Option<Local>,
    ) -> io::Result<()> {
        if generation <= phase.generation {
            return Err(invalid("Stale world generation"));
        }
        let host = role == Role::Host;
        let campaign = verified_campaign
            .map(|id| canonical(id).ok_or_else(|| invalid("Invalid GameSessionID")))
            .transpose()?;
        let available = host
            && self.capabilities & sdk::CAN_SAVE != 0
            && (self.world.is_none() || campaign.is_some());
        self.end_world(phase);
        let world = World {
            generation,
            campaign: if host { campaign } else { None },
            personal: if host { local } else { None },
            save: available.then_some(sections),
            staged: None,
        };
        *self
            .storage
            .world
            .try_lock()
            .map_err(|_| invalid("Storage busy"))? = Some(world);
        self.storage.generation.store(generation, Ordering::Release);
        phase.generation = generation;
        phase.last_transaction = 0;
        phase.role = Some(role);
        self.send(sdk::WORLD_ENTER, generation, if host { 1 } else { 2 });
        Ok(())
    }

    fn end_world(&self, phase: &mut Phase) {
        self.detach_world(phase);
    }

    fn retire_streams(&self, world: u64) {
        // An inspector may still own a short journal or catalog read.
        let pending = !crate::player::exchange::extensions::retire_world(self, world);
        self.retiring_streams
            .store(if pending { world } else { 0 }, Ordering::Release);
    }

    fn detach_world(&self, phase: &mut Phase) -> Option<World> {
        crate::player::world_tasks::publish(0);
        crate::player::inapi::opening::retire(phase.generation);
        crate::player::inapi::activation::retire(phase.generation);
        // A menu or character editor can stay active during a non-world transition.
        if phase.role.is_some() {
            crate::player::inapi::lose_ui_readers();
        }
        crate::player::inapi::reaction::retire(phase.generation);
        crate::player::inapi::health_retire(phase.generation);
        crate::player::inapi::events::cower::retire(phase.generation);
        crate::player::inapi::events::travel::retire(phase.generation);
        crate::player::inapi::events::flag::retire(phase.generation);
        crate::player::inapi::events::status_change::retire(phase.generation);
        crate::player::inapi::events::status_request::retire(phase.generation);
        crate::player::inapi::events::attack::retire(phase.generation);
        crate::player::inapi::spatial::retire(phase.generation);
        phase.observed = None;
        phase.role.take()?;
        let generation = phase.generation;
        self.storage.generation.store(0, Ordering::Release);
        // Revoke guest bindings before the journal sends its stale wake.
        if self.capabilities & sdk::CAN_RESEARCH != 0 {
            crate::player::developer::task_world(0);
        }
        self.retire_streams(generation);
        if let Some(id) = phase.pending.take() {
            self.cancel(generation, id);
        }
        let previous = self
            .storage
            .world
            .try_lock()
            .ok()
            .and_then(|mut world| world.take());
        // Wake the old world's futures before releasing its event routes.
        self.waits.dispatch(&self.plugins, generation, true);
        self.send(sdk::WORLD_LEAVE, generation, 0);
        previous
    }

    pub fn leave(&self, generation: u64) -> io::Result<()> {
        self.transition(sdk::CAN_WORLD, |phase| {
            if phase.role.is_none() || phase.generation != generation {
                return Err(invalid("Stale world generation"));
            }
            self.end_world(phase);
            Ok(())
        })
    }

    fn cancel(&self, generation: u64, id: u64) {
        crate::player::visitor::retire(generation, id);
        if let Ok(mut current) = self.storage.world.try_lock()
            && let Some(world) = current.as_mut().filter(|w| w.generation == generation)
            && world
                .staged
                .as_ref()
                .is_some_and(|(transaction, _)| *transaction == id)
        {
            world.staged = None;
        }
        self.send(sdk::AFTER_SAVE, generation, 0);
    }

    /// Freeze the namespace while the engine is building a save. The caller
    /// supplies an increasing transaction ID and later confirms its outcome.
    pub fn prepare_save(&self, generation: u64, id: u64) -> io::Result<Sections> {
        self.transition(sdk::CAN_WORLD | sdk::CAN_SAVE, |phase| {
            self.prepare(phase, generation, id)
        })
    }

    fn prepare(&self, phase: &mut Phase, generation: u64, id: u64) -> io::Result<Sections> {
        if phase.role != Some(Role::Host)
            || phase.generation != generation
            || self.storage.generation.load(Ordering::Acquire) != generation
            || phase.pending.is_some()
            || id <= phase.last_transaction
        {
            return Err(invalid("Unexpected save transaction"));
        }
        {
            let mut current = self
                .storage
                .world
                .try_lock()
                .map_err(|_| invalid("Storage busy"))?;
            let world = current
                .as_mut()
                .filter(|w| w.generation == generation)
                .ok_or_else(|| invalid("Storage world expired"))?;
            world.staged = Some((
                id,
                world
                    .save
                    .clone()
                    .ok_or_else(|| invalid("Save unavailable"))?,
            ));
        }
        phase.last_transaction = id;
        self.send(sdk::BEFORE_SAVE, generation, id);
        let prepared = self
            .storage
            .world
            .try_lock()
            .ok()
            .and_then(|current| current.as_ref()?.staged.clone());
        let Some((_, sections)) = prepared else {
            self.cancel(generation, id);
            return Err(invalid("Staged records unavailable"));
        };
        phase.pending = Some(id);
        Ok(sections)
    }

    /// Pass true only after the engine has completed this exact save.
    pub fn finish_save(&self, generation: u64, id: u64, success: bool) -> io::Result<()> {
        self.transition(sdk::CAN_WORLD | sdk::CAN_SAVE, |phase| {
            self.finish(phase, generation, id, success)
        })
    }

    fn finish(&self, phase: &mut Phase, generation: u64, id: u64, success: bool) -> io::Result<()> {
        if phase.generation != generation || phase.pending != Some(id) {
            return Err(invalid("Stale save confirmation"));
        }
        if !success {
            phase.pending = None;
            self.cancel(generation, id);
            return Ok(());
        }
        let apply = || -> io::Result<()> {
            let mut current = self.storage.world.try_lock().map_err(|error| match error {
                std::sync::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
                std::sync::TryLockError::Poisoned(_) => invalid("Storage unavailable"),
            })?;
            let world = current
                .as_mut()
                .filter(|w| w.generation == generation)
                .ok_or_else(|| invalid("Expired save world"))?;
            let (_, frames) = world
                .staged
                .take()
                .filter(|(transaction, _)| *transaction == id)
                .ok_or_else(|| invalid("Expired save transaction"))?;
            world.save = Some(frames);
            Ok(())
        };
        let result = apply();
        // A concurrent SDK read can hold the committed view. Leave this
        // transaction staged until its owner can apply the same receipt.
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
        {
            return result;
        }
        phase.pending = None;
        if let Err(e) = result {
            self.cancel(generation, id);
            return Err(e);
        }
        crate::player::visitor::retire(generation, id);
        crate::player::inapi::routing::saved();
        self.send(sdk::AFTER_SAVE, generation, id);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
