//! The provider calls these methods at engine boundaries on the event thread.
//! Only the storage worker opens a selected LSV, always read-only.
mod live;
use super::{ENTRY_LIMIT, HEADER_LEN, Role, Storage, invalid};
use crate::player::{Context, Event, LIVE, message, reload, sdk, world};
use crate::research::inspector::ResearchTarget;
pub(in crate::player) use live::Live;
use std::{
    collections::BTreeMap,
    io,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, ThreadId},
};

pub type Sections = BTreeMap<String, Vec<u8>>;

#[derive(Default)]
struct Phase {
    live: Option<Live>,
    generation: u64,
    observed: Option<world::Sample>,
    catalog_revision: u64,
    role: Option<Role>,
    pending: Option<u64>,
    last_transaction: u64,
    unclaimed: Sections,
    stopped: bool,
}

impl Phase {
    fn publication_state(&self) -> (u64, Option<Role>, u64) {
        (self.generation, self.role, self.catalog_revision)
    }

    fn research_world(&self) -> u64 {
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
    plugins: Vec<&'static Context>,
    capabilities: u64,
    owner: ThreadId,
    world: Option<world::Provider>,
    phase: Mutex<Phase>,
    // Target discovery must never take the provider transition lock on a worker.
    research_world: AtomicU64,
    publication_epoch: AtomicU64,
    closing: AtomicBool,
}

impl Session {
    pub(in crate::player) fn new(plugins: Vec<&'static Context>, capabilities: u64) -> Self {
        Self {
            plugins,
            capabilities,
            owner: thread::current().id(),
            world: None,
            phase: Mutex::default(),
            research_world: AtomicU64::new(0),
            publication_epoch: AtomicU64::new(0),
            closing: AtomicBool::new(false),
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

    pub(in crate::player) fn refresh_world(&self) {
        if let Some(provider) = &self.world {
            let _ = self.changed(|| provider.take());
        }
    }

    fn changed(&self, read: impl FnOnce() -> Option<world::Change>) -> io::Result<()> {
        self.transition(sdk::CAN_WORLD, |phase| {
            let prior = if self.capabilities & sdk::CAN_RESEARCH != 0 {
                // Invalidate the worker's read window before consuming a
                // pending state transition, including a same-process reload.
                self.research_world.store(0, Ordering::Release);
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
            let campaign = loaded.as_ref().map(|r| r.campaign.as_str());
            self.enter_phase(phase, generation, Role::Host, campaign, sections)?;
        }
        phase.observed = Some(next);
        Ok(())
    }

    /// Internal Rust provider access. The SDK only exposes the context of the
    /// calling plugin. This is deliberately absent from the DLL's C exports.
    pub fn current() -> Option<&'static Self> {
        LIVE.get()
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
                && self.research_world.load(Ordering::Acquire) == generation
        };
        if !ready() {
            return None;
        }
        let view = self.world.as_ref()?.inspection(observed)?;
        ready().then_some(view)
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
        let mut phase = self
            .phase
            .try_lock()
            .map_err(|_| invalid("Overlapping provider callbacks"))?;
        if phase.stopped {
            return Err(invalid("Session already ended"));
        }
        let before = phase.publication_state();
        let result = f(&mut phase);
        // Only the event owner writes this stamp. A staging worker must
        // never acquire the phase lock and interfere with event delivery.
        if before != phase.publication_state() {
            let epoch = self.publication_epoch.load(Ordering::Relaxed);
            self.publication_epoch
                .store(epoch.saturating_add(1), Ordering::Release);
        }
        if self.capabilities & sdk::CAN_RESEARCH != 0 {
            self.research_world
                .store(phase.research_world(), Ordering::Release);
        }
        drop(phase);
        if self.closing.load(Ordering::Acquire) {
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
        let world = self.research_world.load(Ordering::Acquire);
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
                self.research_subscriber(phase.research_world(), &target.package)?;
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
            self.send(sdk::READY, 0, 0);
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

    pub(in crate::player) fn shutdown(&self) {
        self.closing.store(true, Ordering::Release);
        if let Ok(mut phase) = self.phase.try_lock()
            && !phase.stopped
        {
            self.end_world(&mut phase);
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
            self.enter_phase(phase, generation, role, verified_campaign, sections)
        })
    }

    // A failed namespace must not leave the first packages on a different
    // revision. Lock in activation order and release before any callback.
    fn stores(&self) -> io::Result<Vec<MutexGuard<'_, Storage>>> {
        self.plugins
            .iter()
            .map(|ctx| {
                ctx.storage
                    .lock()
                    .map_err(|_| invalid("Storage unavailable"))
            })
            .collect()
    }

    fn enter_phase(
        &self,
        phase: &mut Phase,
        generation: u64,
        role: Role,
        verified_campaign: Option<&str>,
        mut sections: Sections,
    ) -> io::Result<()> {
        if generation <= phase.generation {
            return Err(invalid("Stale world generation"));
        }
        self.end_world(phase);
        phase.generation = generation;
        phase.last_transaction = 0;
        let host = role == Role::Host;
        if !host || self.capabilities & sdk::CAN_SAVE == 0 {
            sections.clear();
        } else if sections
            .values()
            .any(|v| v.len() > ENTRY_LIMIT + HEADER_LEN)
        {
            return Err(invalid("Save section exceeds the package limit"));
        }
        let campaign = if host || self.capabilities & sdk::CAN_GUEST != 0 {
            verified_campaign
        } else {
            None
        };
        let mut stores = self.stores()?;
        if stores.iter().any(|s| generation <= s.last_generation) {
            return Err(invalid("Stale package world generation"));
        }
        for (ctx, store) in self.plugins.iter().zip(&mut stores) {
            let bytes = sections.remove(&ctx.id).unwrap_or_default();
            let result = store.enter(generation, role, campaign, &bytes);
            if host
                && self.world.is_some()
                && campaign.is_none()
                && let Some(world) = store.world.as_mut()
            {
                world.readable = false;
            }
            if let Err(error) = result {
                if host {
                    return Err(error);
                }
                // Guest storage keeps a session-only world on cache errors.
                message(&ctx.home, &format!("Guest settings are temporary: {error}"));
            }
        }
        phase.role = Some(role);
        phase.unclaimed = sections;
        drop(stores);
        self.send(sdk::WORLD_ENTER, generation, if host { 1 } else { 2 });
        Ok(())
    }

    fn end_world(&self, phase: &mut Phase) {
        phase.observed = None;
        if phase.role.take().is_none() {
            return;
        }
        let generation = phase.generation;
        if let Some(id) = phase.pending.take() {
            self.cancel(generation, id);
        }
        for ctx in &self.plugins {
            if let Ok(mut store) = ctx.storage.lock() {
                store.leave(generation);
            }
        }
        phase.unclaimed.clear();
        self.send(sdk::WORLD_LEAVE, generation, 0);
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
        for ctx in &self.plugins {
            if let Ok(mut store) = ctx.storage.lock() {
                let _ = store.finish(generation, id, false);
            }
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
            || phase.pending.is_some()
            || id <= phase.last_transaction
        {
            return Err(invalid("Unexpected save transaction"));
        }
        for (i, ctx) in self.plugins.iter().enumerate() {
            let result = ctx
                .storage
                .lock()
                .map_err(|_| invalid("Storage unavailable"))
                .and_then(|mut s| s.begin_save(generation, id));
            if let Err(error) = result {
                for earlier in &self.plugins[..i] {
                    if let Ok(mut s) = earlier.storage.lock() {
                        let _ = s.finish(generation, id, false);
                    }
                }
                return Err(error);
            }
        }
        self.send(sdk::BEFORE_SAVE, generation, id);
        phase.last_transaction = id;
        let mut sections = phase.unclaimed.clone();
        for ctx in &self.plugins {
            let result = ctx
                .storage
                .lock()
                .map_err(|_| invalid("Storage unavailable"))
                .and_then(|mut s| s.prepare(generation, id).map(|b| b.map(<[u8]>::to_vec)));
            match result {
                Ok(Some(bytes)) => {
                    sections.insert(ctx.id.clone(), bytes);
                }
                Ok(None) => {}
                Err(error) => {
                    self.cancel(generation, id);
                    return Err(error);
                }
            }
        }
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
        let publication = self.stores().and_then(|mut stores| {
            for store in &mut stores {
                store.validate_finish(generation, id, success)?;
            }
            for store in &mut stores {
                store.finish(generation, id, success)?;
            }
            Ok(())
        });
        phase.pending = None;
        if let Err(error) = publication {
            self.cancel(generation, id);
            return Err(error);
        }
        self.send(sdk::AFTER_SAVE, generation, if success { id } else { 0 });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
