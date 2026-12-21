//! Pair the protocol observed on the game worker with stable client and
//! server phases on SDL. Filesystem operations stay on a private worker.
use super::{Phase, Role, Sections, Session, invalid, message, world};
use crate::player::{
    Plan, bindings,
    storage::Local,
    visitor,
    world::{
        Provider, Sample, Selection,
        protocol::{self, Notice, Slot},
    },
};
use gatekit_packages::storage::Envelope;
use gatekit_session::saves::{SaveRevision, SaveSource, modules};
use std::{
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::*},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};

pub(super) struct Restored {
    pub campaign: String,
    pub local: Option<Local>,
    pub sections: Sections,
}

struct Publication {
    campaign: String,
    expected: visitor::Receipt,
    active: Arc<AtomicBool>,
}

enum Job {
    Visitor(visitor::Work),
    Start(u64, String, Option<u64>),
    Release(u64),
    Complete(u64, Selection, Option<Publication>),
    Restore(u64, Arc<AtomicBool>),
    Fresh(u64, String, Arc<AtomicBool>),
}

struct Reply {
    id: u64,
    result: io::Result<Restored>,
}

struct Target {
    id: u64,
    name: String,
    version: io::Result<Option<String>>,
}

struct Verified {
    slot: Slot,
    revision: SaveRevision,
}

impl Target {
    fn verify(
        self,
        source: &SaveSource,
        id: u64,
        selection: Selection,
        saving: bool,
    ) -> io::Result<Verified> {
        let slot = &selection.slot;
        if id != self.id || slot.name != self.name {
            return Err(invalid("Mismatched save completion"));
        }
        let version = self.version?;
        let revision = source.revision(&slot.name, slot.time)?;
        let same = version.as_deref() == Some(revision.version());
        if same == saving {
            return Err(invalid("Expected an unchanged load or a new save revision"));
        }
        if !selection.matches(&revision.campaign, &revision.game) {
            return Err(invalid("Engine and archive UUIDs disagree"));
        }
        Ok(Verified {
            slot: selection.slot,
            revision,
        })
    }
}

impl Verified {
    fn finish(
        self,
        state: &Path,
        id: u64,
        publication: Option<Publication>,
        active: &AtomicBool,
        developer: bool,
    ) -> io::Result<Restored> {
        let Self { slot, revision } = self;
        let confirm = || {
            if !active.load(Acquire) {
                return Err(invalid("Transaction cancelled"));
            }
            revision.confirm()
        };
        confirm()?;
        let saved = revision.gatekit()?;
        let saving = publication.is_some();
        let envelope = saved.as_deref().map(Envelope::decode).transpose()?;
        if let Some(record) = &envelope {
            let captured = record.snapshot.modules.as_deref();
            let comparison = modules::compare_result(captured, &revision.modules);
            if saving && captured.is_some() && comparison != modules::Comparison::SameDeclarations {
                return Err(invalid(
                    "Published module declarations differ or are unavailable",
                ));
            }
            if developer {
                message(
                    state,
                    &format!("Save transaction {id} module declarations {comparison:?}"),
                );
            }
        }
        let (sections, local) = if let Some(data) = publication {
            if data.campaign != revision.campaign
                || saved.as_ref()
                    != Some(
                        data.expected
                            .get()
                            .ok_or_else(|| invalid("Save visitor did not finish"))?,
                    )
            {
                return Err(invalid("Published save did not carry the staged GKSV"));
            }
            (Sections::new(), None)
        } else {
            let sections = envelope.map(|e| e.frames).unwrap_or_default();
            let local = Local::open(state, &revision.campaign)
                .map_err(|e| message(state, &format!("Campaign storage unavailable. {e}")))
                .ok();
            (sections, local)
        };
        confirm()?;
        if developer {
            let operation = if saving { "save" } else { "load" };
            let digest = revision
                .digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            message(
                state,
                &format!(
                    "Verified {operation} {id} campaign={} game={} time={} archive={digest}",
                    revision.campaign, revision.game, slot.time
                ),
            );
        }
        Ok(Restored {
            campaign: revision.campaign,
            sections,
            local,
        })
    }
}

fn worker(
    source: SaveSource,
    state: &Path,
    developer: bool,
    receive: Receiver<Job>,
    sender: SyncSender<Reply>,
) {
    let mut target = None;
    let mut prepared = None;
    let mut checked = None;
    let mut protected: Option<(u64, gatekit_session::saves::Protection)> = None;
    while let Ok(job) = receive.recv() {
        let (id, result) = match job {
            Job::Visitor(visitor::Work::Campaign(event, identity)) => {
                if developer {
                    match identity {
                        Some((key, uuid)) => {
                            message(state, &format!("Campaign {event} key={key:#x} uuid={uuid}"))
                        }
                        None => message(state, &format!("Campaign {event} identity unavailable")),
                    }
                }
                continue;
            }
            Job::Visitor(visitor::Work::Protect(sequence, name)) => {
                if !visitor::current(sequence) {
                    continue;
                }
                prepared = None;
                match source.protect(state, &name) {
                    Ok(copy) if visitor::current(sequence) => {
                        visitor::protected(sequence, &name);
                        prepared = Some((sequence, name, copy));
                    }
                    Ok(_) => message(state, "Previous revision protection expired"),
                    Err(error) => message(state, &format!("Save protection unavailable. {error}")),
                }
                continue;
            }
            Job::Visitor(visitor::Work::Refused(reason)) => {
                message(state, &format!("Save refused. {reason}"));
                continue;
            }
            Job::Release(id) => {
                if let Some((_, copy)) = protected.take_if(|(transaction, _)| *transaction == id)
                    && let Err(e) = copy.release()
                {
                    message(state, &format!("Kept previous save revision. {e}"));
                }
                continue;
            }
            Job::Start(id, name, sequence) => {
                checked = None;
                protected = None;
                let version = if let Some(sequence) = sequence {
                    prepared
                        .take_if(|(token, slot, _)| *token == sequence && slot == &name)
                        .ok_or_else(|| invalid("Missing protection for this save notice"))
                        .map(|(_, _, copy)| {
                            copy.map(|(version, backup)| {
                                protected = Some((id, backup));
                                version
                            })
                        })
                } else {
                    source.version(&name)
                };
                target = Some(Target { id, version, name });
                continue;
            }
            Job::Complete(id, selection, publication) => {
                let verified = target
                    .take()
                    .ok_or_else(|| invalid("Missing transaction start"))
                    .and_then(|t| t.verify(&source, id, selection, publication.is_some()));
                let Some(data) = publication else {
                    // Hash the archive during loading. Only a later SDL
                    // qualification can authorize reading package sections.
                    checked = Some((id, verified));
                    continue;
                };
                let active = data.active.clone();
                (
                    id,
                    verified.and_then(|v| v.finish(state, id, Some(data), &active, developer)),
                )
            }
            Job::Fresh(id, campaign, active) => {
                if !active.load(Acquire) {
                    continue;
                }
                let local = Local::open(state, &campaign)
                    .map_err(|e| message(state, &format!("Campaign storage unavailable. {e}")))
                    .ok();
                (
                    id,
                    Ok(Restored {
                        campaign,
                        local,
                        sections: Sections::new(),
                    }),
                )
            }
            Job::Restore(id, active) => {
                let result = checked
                    .take()
                    .filter(|(key, _)| *key == id)
                    .ok_or_else(|| invalid("Missing verified load"))
                    .and_then(|(_, result)| result)
                    .and_then(|v| v.finish(state, id, None, &active, developer));
                (id, result)
            }
        };
        if let Err(e) = &result {
            message(state, &format!("Snapshot {id} unavailable. {e}"));
        }
        if sender.send(Reply { id, result }).is_err() {
            return;
        }
        protocol::wake();
    }
}

#[derive(Default)]
enum Step {
    #[default]
    Idle,
    Loading(Slot),
    Checking(Slot),
    Reading(Option<Slot>, Arc<AtomicBool>, Option<Restored>),
    Saving(String, u64, Option<visitor::Receipt>),
    Serialized(Slot, visitor::Receipt),
    Publishing {
        active: Arc<AtomicBool>,
        verified: bool,
    },
}

impl Step {
    fn revoke(&self) {
        if let Self::Publishing { active, .. } | Self::Reading(_, active, _) = self {
            active.store(false, Release);
        }
    }
}

struct Running {
    generation: u64,
    campaign: String,
    // An archive's GameID identifies the session which *wrote* it.
    // The live client gets a new GameID on load, even for the same slot.
    game: Option<String>,
}

struct Transfer {
    campaign_key: u32,
    game_key: u32,
    game: String,
    committed: Restored,
}

impl Transfer {
    fn detach(active: Running, session: &Session, phase: &mut Phase) -> Option<Self> {
        let sample = phase.observed?;
        let game = active.game?;
        if phase.generation != active.generation || phase.pending.is_some() {
            return None;
        }
        let world = session.detach_world(phase)?;
        if world.generation != active.generation
            || world.campaign.as_ref() != Some(&active.campaign)
            || world.staged.is_some()
        {
            return None;
        }
        Some(Self {
            campaign_key: sample.campaign_key,
            game_key: sample.session_key,
            game,
            committed: Restored {
                campaign: active.campaign,
                local: world.personal,
                sections: world.save?,
            },
        })
    }

    fn resume(self, next: Sample, provider: &Provider) -> Option<Restored> {
        (self.campaign_key == next.campaign_key
            && self.game_key == next.session_key
            && provider.uuid(self.campaign_key)? == self.committed.campaign
            && provider.uuid(self.game_key)? == self.game
            && provider.qualified(next, false))
        .then_some(self.committed)
    }
}

#[derive(Default)]
struct Flow {
    id: u64,
    step: Step,
    active: Option<Running>,
    transfer: Option<Transfer>,
    deferred: Option<Sample>,
    // Character creation and the first playable level have separate
    // Running generations. Only an unsaved generated campaign starts empty.
    fresh: Option<(u32, String)>,
}

type Stage = fn(u64, u64, u64, &str, Sections) -> io::Result<visitor::Receipt>;

fn stage(
    generation: u64,
    id: u64,
    sequence: u64,
    slot: &str,
    frames: Sections,
) -> io::Result<visitor::Receipt> {
    let snapshot = visitor::snapshot()?;
    visitor::stage(
        generation,
        id,
        sequence,
        slot,
        Envelope { snapshot, frames }.stage()?,
    )
}

pub(in crate::player) struct Live {
    stage: Stage,
    notices: Receiver<Notice>,
    sender: Arc<SyncSender<Job>>,
    results: Receiver<Reply>,
    flow: Flow,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.flow.step.revoke();
    }
}

impl Live {
    pub(super) fn idle(&self) -> bool {
        matches!(self.flow.step, Step::Idle) && self.flow.deferred.is_none()
    }

    pub(in crate::player) fn open(
        plan: &Plan,
        provider: &Provider,
        hub: &bindings::Hub,
    ) -> io::Result<Self> {
        let source = gatekit_session::saves::save_source(plan)?;
        let state = plan.state.clone();
        let developer = plan.startup.developer;
        let (sender, receive) = sync_channel(16);
        let (tx, results) = sync_channel(4);
        // Closing the Session drops both ends. The worker holds no game
        // object, SDL lock or callback, and never waits on the game.
        thread::Builder::new()
            .name("GateKit saves".into())
            .spawn(move || worker(source, &state, developer, receive, tx))?;
        let notices = provider.save_protocol(hub)?;
        let sender = Arc::new(sender);
        let archive = Arc::downgrade(&sender);
        visitor::install(plan, hub, move |work| {
            if let Some(worker) = archive.upgrade() {
                let _ = worker.try_send(Job::Visitor(work));
            }
        })?;
        Ok(Self {
            stage,
            notices,
            sender,
            results,
            flow: Flow::default(),
        })
    }

    pub(super) fn update(
        &mut self,
        session: &Session,
        phase: &mut Phase,
        provider: &Provider,
        change: Option<world::Change>,
        healthy: bool,
    ) -> io::Result<()> {
        self.deliver(session, phase, provider, change, healthy, protocol::wake)
    }

    fn deliver(
        &mut self,
        session: &Session,
        phase: &mut Phase,
        provider: &Provider,
        mut change: Option<world::Change>,
        healthy: bool,
        wake: impl FnOnce(),
    ) -> io::Result<()> {
        let flow = &mut self.flow;
        if !healthy {
            // A protocol overflow or lost dispatch can occur without a
            // client state transition. Withdraw storage before callbacks.
            session.storage.generation.store(0, Release);
            flow.cancel(session, phase);
            flow.active = None;
            flow.transfer = None;
            flow.fresh = None;
        }
        // A reply and a replacement world can arrive in the same SDL pass.
        // Never acknowledge the old publication or release its backup after
        // the listener has already invalidated that generation.
        if matches!(flow.step, Step::Publishing { .. })
            && change
                .as_ref()
                .is_some_and(|signal| !continues(phase, signal))
        {
            flow.cancel(session, phase);
            flow.active = None;
        }
        for reply in self.results.try_iter().take(4) {
            if reply.id != flow.id {
                continue;
            }
            match (&mut flow.step, reply.result) {
                (Step::Reading(_, _, ready), Ok(data)) => *ready = Some(data),
                (Step::Publishing { verified, .. }, Ok(_)) => *verified = true,
                _ => flow.cancel(session, phase),
            }
        }
        if matches!(flow.step, Step::Publishing { verified: true, .. }) {
            match session.finish(phase, phase.generation, flow.id, true) {
                Ok(()) => {
                    flow.step = Step::Idle;
                    let _ = self.sender.try_send(Job::Release(flow.id));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    // This pass consumed the worker's wake. The receipt
                    // needs another SDL dispatch even in an idle world.
                    wake();
                    return session.apply_world(phase, change, None);
                }
                Err(e) => {
                    flow.cancel(session, phase);
                    flow.active = None;
                    return Err(e);
                }
            }
        }
        // Consume already published receipts before accepting the next
        // transaction. A load supersedes an unfinished save. Its own start
        // must not get discarded together with the previous transaction.
        let current = change.as_ref().map_or(phase.observed, |event| event.sample);
        for notice in self.notices.try_iter().take(16) {
            if matches!(notice, Notice::Loading(_) | Notice::Created(_)) {
                flow.cancel(session, phase);
                flow.active = None;
                flow.transfer = None;
                flow.deferred = None;
                flow.fresh = None;
            }
            if let Notice::Created(identity) = notice {
                if healthy {
                    flow.fresh = identity;
                }
                continue;
            }
            if matches!(
                notice,
                Notice::Loaded(_) | Notice::Serialized(_) | Notice::Saved(_)
            ) {
                flow.fresh = None;
            }
            // Any transaction while no world is qualified breaks the
            // chain, including a terminal message without its start.
            flow.transfer = None;
            if !healthy
                || flow
                    .notice(notice, &self.sender, phase, provider, current)
                    .is_err()
            {
                flow.cancel(session, phase);
            }
        }

        // If hashing outlasted loading, wait for its actual completion and
        // requalify the world. A later state event supersedes the old sample.
        if change.is_none() {
            if !matches!(flow.step, Step::Reading(_, _, None))
                && let Some(next) = flow.deferred.take()
            {
                let sample = provider.qualified(next, false).then_some(next);
                if sample.is_none() {
                    flow.cancel(session, phase);
                }
                change = Some(world::Change {
                    sample,
                    interrupted: false,
                    resumed: world::Resume::None,
                });
            }
        } else if let Some(held) = flow.deferred
            && let Some(signal) = change.as_ref()
            && (signal.interrupted || signal.sample != Some(held))
        {
            // A late archive reply belongs to the world that first reached
            // Running. A replacement can reuse its roots and loaded slot.
            flow.cancel(session, phase);
            flow.deferred = None;
        }
        let mut restored = None;
        if let Some(ref observed) = change
            && !continues(phase, observed)
        {
            if let Some(active) = flow.active.take()
                && matches!(flow.step, Step::Idle)
                && flow.fresh.is_none()
            {
                flow.transfer = Transfer::detach(active, session, phase);
            }
            if matches!(
                flow.step,
                Step::Saving(..) | Step::Serialized(..) | Step::Publishing { .. }
            ) {
                flow.cancel(session, phase);
            }
            if let Some(next) = observed.sample.filter(|s| s.running()) {
                if let Some(transfer) = flow.transfer.take() {
                    restored = transfer.resume(next, provider);
                }
                if !matches!(flow.step, Step::Reading(..)) && provider.qualified(next, false) {
                    visitor::running(provider, next);
                }
                if let Step::Checking(slot) = &flow.step {
                    let active = Arc::new(AtomicBool::new(true));
                    if next.campaign_key == slot.keys[0]
                        && provider.loaded(slot)
                        && provider.qualified(next, false)
                        && self
                            .sender
                            .try_send(Job::Restore(flow.id, active.clone()))
                            .is_ok()
                    {
                        flow.step = Step::Reading(Some(slot.clone()), active, None);
                    } else {
                        flow.cancel(session, phase);
                    }
                }
                if matches!(flow.step, Step::Idle)
                    && flow.deferred.is_none()
                    && let Some((key, campaign)) = &flow.fresh
                    && *key == next.campaign_key
                    && provider.qualified(next, false)
                    && provider.uuid(*key).as_ref() == Some(campaign)
                {
                    let active = Arc::new(AtomicBool::new(true));
                    flow.id = flow
                        .id
                        .checked_add(1)
                        .ok_or_else(|| invalid("Storage sequence exhausted"))?;
                    if self
                        .sender
                        .try_send(Job::Fresh(flow.id, campaign.clone(), active.clone()))
                        .is_ok()
                    {
                        flow.step = Step::Reading(None, active, None);
                    }
                }
                if matches!(flow.step, Step::Reading(_, _, None)) {
                    session.end_world(phase);
                    flow.deferred = Some(next);
                    return Ok(());
                }
                if let Step::Reading(slot, _, Some(data)) = std::mem::take(&mut flow.step)
                    && provider.qualified(next, false)
                    && match slot {
                        Some(slot) => next.campaign_key == slot.keys[0] && provider.loaded(&slot),
                        None => flow.fresh.as_ref().is_some_and(|(key, uuid)| {
                            *key == next.campaign_key
                                && uuid == &data.campaign
                                && provider.uuid(*key).as_ref() == Some(uuid)
                        }),
                    }
                {
                    restored = Some(data);
                }
                flow.deferred = None;
            }
        }
        let campaign = restored.as_ref().map(|r| r.campaign.clone());
        session.apply_world(phase, change, restored)?;
        if let Some(campaign) = campaign {
            flow.active = Some(Running {
                generation: phase.generation,
                campaign,
                game: phase.observed.and_then(|s| provider.uuid(s.session_key)),
            });
        }
        if let Step::Saving(slot, sequence, sections @ None) = &mut flow.step
            && phase.observed.is_some_and(|s| provider.qualified(s, true))
        {
            match session
                .prepare(phase, phase.generation, flow.id)
                .and_then(|frames| (self.stage)(phase.generation, flow.id, *sequence, slot, frames))
            {
                Ok(data) => *sections = Some(data),
                Err(e) => {
                    visitor::refused("Owner staging or snapshot preparation failed");
                    flow.cancel(session, phase);
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

fn continues(phase: &Phase, observed: &world::Change) -> bool {
    !observed.interrupted
        && observed.sample.is_some_and(|s| {
            phase
                .observed
                .is_some_and(|old| s.continues(old, observed.resumed))
        })
}

impl Flow {
    fn cancel(&mut self, session: &Session, phase: &mut Phase) {
        std::mem::take(&mut self.step).revoke();
        if let Some(id) = phase.pending.take() {
            session.cancel(phase.generation, id);
        }
    }

    fn notice(
        &mut self,
        notice: Notice,
        sender: &SyncSender<Job>,
        phase: &Phase,
        provider: &Provider,
        current: Option<Sample>,
    ) -> io::Result<()> {
        let send = |job| {
            sender
                .try_send(job)
                .map_err(|_| invalid("Storage queue unavailable"))
        };
        let start = |id: &mut u64, name: &str, sequence| {
            *id = id
                .checked_add(1)
                .ok_or_else(|| invalid("Storage sequence exhausted"))?;
            send(Job::Start(*id, name.into(), sequence))
        };
        self.step = match (&mut self.step, notice) {
            (Step::Idle, Notice::Loading(slot)) => {
                start(&mut self.id, &slot.name, None)?;
                Step::Loading(slot)
            }
            (Step::Loading(start), Notice::Loaded(slot)) if *start == slot => {
                let selection = provider
                    .select(slot.clone())
                    .ok_or_else(|| invalid("Missing load identity"))?;
                send(Job::Complete(self.id, selection, None))?;
                Step::Checking(slot)
            }
            (Step::Idle, Notice::Saving(name, sequence))
                if sequence != 0
                    && phase.role == Some(Role::Host)
                    && self
                        .active
                        .as_ref()
                        .is_some_and(|active| active.generation == phase.generation) =>
            {
                start(&mut self.id, &name, Some(sequence))?;
                Step::Saving(name, sequence, None)
            }
            (Step::Idle, Notice::Saving(_, sequence)) => {
                visitor::refused(if sequence == 0 {
                    "Concurrent or overlapping save start"
                } else if phase.role != Some(Role::Host) {
                    "No verified local host world"
                } else {
                    "No verified storage context in this world generation"
                });
                return Err(invalid("Unqualified save context"));
            }
            (_, Notice::Saving(..)) => {
                visitor::refused("A previous save or load is still pending");
                return Err(invalid("Overlapping transaction"));
            }
            (Step::Saving(name, _, Some(data)), Notice::Serialized(slot))
                if *name == slot.name && data.get().is_some() =>
            {
                Step::Serialized(slot, std::mem::take(data))
            }
            (Step::Serialized(start, data), Notice::Saved(slot))
                if *start == slot
                    && phase.pending == Some(self.id)
                    && current.is_some_and(|s| {
                        [s.campaign_key, s.session_key] == slot.keys
                            && provider.qualified(s, false)
                            && phase
                                .observed
                                .is_some_and(|old| s.continues(old, world::Resume::None))
                    }) =>
            {
                let active = Arc::new(AtomicBool::new(true));
                let campaign = self
                    .active
                    .as_ref()
                    .ok_or_else(|| invalid("Missing campaign"))?
                    .campaign
                    .clone();
                let publication = Publication {
                    campaign,
                    expected: std::mem::take(data),
                    active: active.clone(),
                };
                let selection = provider
                    .select(slot)
                    .ok_or_else(|| invalid("Missing save identity"))?;
                send(Job::Complete(self.id, selection, Some(publication)))?;
                Step::Publishing {
                    active,
                    verified: false,
                }
            }
            _ => return Err(invalid("Unqualified save or load phase")),
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{clients, edit, save_acknowledgements, session};
    use super::*;
    use crate::player::{sdk, storage::tests::Profile};

    fn fixture_stage(
        _: u64,
        _: u64,
        _: u64,
        _: &str,
        frames: Sections,
    ) -> io::Result<visitor::Receipt> {
        let snapshot = gatekit_packages::storage::Snapshot {
            build: "fixture".into(),
            image_sha256: "a".repeat(64),
            renderer: "dx11".into(),
            packages: None,
            modules: None,
            decisions: vec![],
            outcomes: vec![],
            physical: None,
            reloads: Default::default(),
        };
        Ok(Arc::new(std::sync::OnceLock::from(
            Envelope { snapshot, frames }.stage()?.finish(None)?,
        )))
    }

    fn signal(sample: Option<Sample>) -> Option<world::Change> {
        Some(world::Change {
            sample,
            interrupted: false,
            resumed: world::Resume::None,
        })
    }

    #[test]
    fn interrupted_world_cannot_inherit_a_deferred_load_of_the_same_slot() -> io::Result<()> {
        interrupted_load(true)?;
        interrupted_load(false)
    }

    fn interrupted_load(explicit_event: bool) -> io::Result<()> {
        let home = Profile::new();
        let mut fixture = world::tests::Fixture::local();
        let running = fixture.phase(18);
        let app = session(&home, sdk::CAN_WORLD | sdk::CAN_INPUT | sdk::CAN_SAVE)?
            .with_world(Some(fixture.provider), None);
        let provider = app.world.as_ref().unwrap();
        let (post, notices) = sync_channel(2);
        let (sender, jobs) = sync_channel(3);
        let (reply, results) = sync_channel(1);
        let mut live = Live {
            stage: fixture_stage,
            notices,
            sender: Arc::new(sender),
            results,
            flow: Flow::default(),
        };
        let mut phase = app.phase.lock().unwrap();
        let input = world::tests::Fixture::loaded();
        post.send(Notice::Loading(input.clone())).unwrap();
        post.send(Notice::Loaded(input)).unwrap();
        live.update(&app, &mut phase, provider, signal(running), true)?;
        assert!(live.flow.deferred.is_some());
        let Some(Job::Restore(1, permit)) = jobs.try_iter().nth(2) else {
            panic!("Missing load permit")
        };
        assert!(permit.load(Acquire));
        reply
            .send(Reply {
                id: 1,
                result: Ok(Restored {
                    campaign: "aaaaaaaa-1234-1234-1234-123456789abc".into(),
                    sections: Sections::new(),
                    local: None,
                }),
            })
            .unwrap();
        if explicit_event {
            let mut replaced = signal(running).unwrap();
            replaced.interrupted = true;
            live.update(&app, &mut phase, provider, Some(replaced), true)?;
        } else {
            // The second qualification sees another identity even before
            // the next listener notification reaches the SDL owner.
            live.flow.deferred.as_mut().unwrap().campaign_key ^= 1;
            live.update(&app, &mut phase, provider, None, true)?;
            assert!(matches!(live.flow.step, Step::Idle));
            live.update(&app, &mut phase, provider, signal(running), true)?;
        }
        assert!(!permit.load(Acquire));
        assert!(live.flow.active.is_none());
        for client in clients() {
            assert!(client.read(sdk::CAMPAIGN, "", 0).is_none());
            assert!(super::super::tests::read_save(client, 1).is_none());
        }
        drop(phase);
        app.shutdown();
        Ok(())
    }

    #[test]
    fn generated_campaign_matches_both_running_worlds_and_expires_on_load() -> io::Result<()> {
        let home = Profile::new();
        let mut fixture = world::tests::Fixture::local();
        let running = fixture.phase(18);
        let key = running.unwrap().campaign_key;
        let app = session(&home, sdk::CAN_WORLD | sdk::CAN_INPUT | sdk::CAN_SAVE)?
            .with_world(Some(fixture.provider), None);
        let provider = app.world.as_ref().unwrap();
        let (post, notices) = sync_channel(4);
        let (sender, jobs) = sync_channel(4);
        let (reply, results) = sync_channel(4);
        let mut live = Live {
            stage: fixture_stage,
            notices,
            sender: Arc::new(sender),
            results,
            flow: Flow::default(),
        };
        let mut phase = app.phase.lock().unwrap();
        let uuid = provider.uuid(key).unwrap();
        for bad in [
            None,
            Some((key ^ 1, uuid.clone())),
            Some((key, "bbbbbbbb-1234-1234-1234-123456789abc".into())),
        ] {
            post.send(Notice::Created(bad)).unwrap();
            live.update(&app, &mut phase, provider, signal(running), true)?;
            assert!(jobs.try_recv().is_err() && live.flow.active.is_none());
            live.update(&app, &mut phase, provider, signal(None), true)?;
        }
        post.send(Notice::Created(Some((key, uuid.clone()))))
            .unwrap();
        for id in 1..=2 {
            live.update(&app, &mut phase, provider, signal(running), true)?;
            let Job::Fresh(request, campaign, permit) = jobs.try_recv().unwrap() else {
                panic!("Missing campaign preparation")
            };
            assert_eq!((request, &campaign), (id, &uuid));
            assert!(permit.load(Acquire) && live.flow.active.is_none());
            reply
                .send(Reply {
                    id,
                    result: Ok(Restored {
                        campaign,
                        local: None,
                        sections: Sections::new(),
                    }),
                })
                .unwrap();
            live.update(&app, &mut phase, provider, None, true)?;
            let active = live.flow.active.as_ref().unwrap();
            assert_eq!(
                (active.generation, &active.campaign),
                (phase.generation, &uuid)
            );
            for client in clients() {
                assert_eq!(
                    super::super::tests::read_save(client, phase.generation),
                    Some(vec![])
                );
            }
            live.update(&app, &mut phase, provider, signal(None), true)?;
        }
        post.send(Notice::Loading(world::tests::Fixture::loaded()))
            .unwrap();
        post.send(Notice::Cancel).unwrap();
        live.update(&app, &mut phase, provider, signal(running), true)?;
        assert!(live.flow.fresh.is_none() && live.flow.active.is_none());
        assert!(matches!(jobs.try_recv(), Ok(Job::Start(3, _, None))));
        assert!(jobs.try_recv().is_err());
        drop(phase);
        app.shutdown();
        Ok(())
    }

    #[test]
    fn running_alone_cannot_imply_an_empty_campaign() -> io::Result<()> {
        let home = Profile::new();
        let mut fixture = world::tests::Fixture::local();
        let enter = signal(fixture.phase(18));
        let app = session(&home, sdk::CAN_WORLD | sdk::CAN_INPUT | sdk::CAN_SAVE)?
            .with_world(Some(fixture.provider), None);
        let provider = app.world.as_ref().unwrap();
        let (post, notices) = sync_channel(2);
        let (sender, jobs) = sync_channel(3);
        let (_reply, results) = sync_channel(1);
        let mut live = Live {
            stage: fixture_stage,
            notices,
            sender: Arc::new(sender),
            results,
            flow: Flow::default(),
        };
        let mut phase = app.phase.lock().unwrap();
        live.update(&app, &mut phase, provider, enter, true)?;
        assert!(phase.role == Some(Role::Host));
        post.send(Notice::Saving("First".into(), 1)).unwrap();
        live.update(&app, &mut phase, provider, None, true)?;
        assert!(jobs.try_recv().is_err());
        assert!(live.flow.active.is_none() && phase.pending.is_none());
        for client in clients() {
            assert!(super::super::tests::read_save(client, 1).is_none());
            assert!(client.read(sdk::CAMPAIGN, "", 0).is_none());
        }
        drop(phase);
        app.shutdown();
        Ok(())
    }

    #[test]
    fn archive_failure_keeps_world_events_but_grants_no_snapshot() -> io::Result<()> {
        let home = Profile::new();
        let mut fixture = world::tests::Fixture::local();
        let enter = signal(fixture.phase(18));
        let app = session(&home, sdk::CAN_WORLD | sdk::CAN_INPUT | sdk::CAN_SAVE)?
            .with_world(Some(fixture.provider), None);
        let provider = app.world.as_ref().unwrap();
        let (post, notices) = sync_channel(2);
        let (sender, jobs) = sync_channel(3);
        let (reply, results) = sync_channel(1);
        let mut live = Live {
            stage: fixture_stage,
            notices,
            sender: Arc::new(sender),
            results,
            flow: Flow::default(),
        };
        let mut phase = app.phase.lock().unwrap();
        let input = world::tests::Fixture::loaded();
        post.send(Notice::Loading(input.clone())).unwrap();
        post.send(Notice::Loaded(input)).unwrap();
        live.update(&app, &mut phase, provider, enter, true)?;
        assert_eq!(jobs.try_iter().count(), 3);
        reply
            .send(Reply {
                id: 1,
                result: Err(invalid("Damaged LSV")),
            })
            .unwrap();
        live.update(&app, &mut phase, provider, None, true)?;
        assert_eq!(phase.generation, 1);
        assert!(phase.observed.is_some() && phase.role == Some(Role::Host));
        for client in clients() {
            assert!(super::super::tests::read_save(client, 1).is_none());
            assert!(client.read(sdk::CAMPAIGN, "", 0).is_none());
        }
        post.send(Notice::Saving("Other".into(), 3)).unwrap();
        live.update(&app, &mut phase, provider, None, true)?;
        assert!(jobs.try_recv().is_err());
        assert!(app.prepare(&mut phase, 1, 2).is_err());
        drop(phase);
        app.shutdown();
        Ok(())
    }

    #[test]
    fn lost_protocol_revokes_storage_without_a_world_change() -> io::Result<()> {
        use super::super::tests::{SCHEMA, read_save};
        use sdk::storage::Scope;
        let home = Profile::new();
        let mut fixture = world::tests::Fixture::local();
        let running = fixture.phase(18).unwrap();
        let campaign = fixture.provider.uuid(running.campaign_key).unwrap();
        let app = session(&home, sdk::CAN_WORLD | sdk::CAN_INPUT | sdk::CAN_SAVE)?;
        let mut phase = app.phase.lock().unwrap();
        app.apply_world(
            &mut phase,
            signal(Some(running)),
            Some(Restored {
                local: Some(Local::open(&home.0, &campaign)?),
                campaign,
                sections: Sections::new(),
            }),
        )?;
        let client = clients()[0];
        assert_eq!(client.load(Scope::Campaign(1), SCHEMA), Ok(None));
        assert_eq!(read_save(client, 1), Some(vec![]));
        let (_, notices) = sync_channel(1);
        let (sender, _) = sync_channel(1);
        let (_, results) = sync_channel(1);
        let mut live = Live {
            stage: fixture_stage,
            notices,
            sender: Arc::new(sender),
            results,
            flow: Flow::default(),
        };
        let reader = app.storage.world.lock().unwrap();
        live.update(&app, &mut phase, &fixture.provider, None, false)?;
        drop(reader);
        assert!(client.read(sdk::CAMPAIGN, "", 0).is_none());
        assert!(client.load(Scope::Campaign(1), SCHEMA).is_err());
        assert!(client.store(Scope::Campaign(1), SCHEMA, None).is_err());
        assert!(read_save(client, 1).is_none());
        assert!(app.prepare(&mut phase, 1, 1).is_err());
        assert_eq!(client.load(Scope::Profile, SCHEMA), Ok(None));
        drop(phase);
        app.shutdown();
        Ok(())
    }

    #[test]
    fn stage_order_holds_across_worker_lag_and_aborted_saves() -> io::Result<()> {
        publication_sequence(Scenario::Normal)
    }

    #[test]
    fn busy_world_retains_a_verified_save_only_until_generation_change() -> io::Result<()> {
        publication_sequence(Scenario::Busy)
    }

    #[test]
    fn late_save_confirmation_cannot_publish_after_cancel_or_load() -> io::Result<()> {
        publication_sequence(Scenario::Cancel)?;
        publication_sequence(Scenario::Load)
    }

    enum Scenario {
        Normal,
        Busy,
        Cancel,
        Load,
    }

    fn publication_sequence(scenario: Scenario) -> io::Result<()> {
        let busy = matches!(scenario, Scenario::Busy);
        let home = Profile::new();
        let app = session(&home, sdk::CAN_WORLD | sdk::CAN_INPUT | sdk::CAN_SAVE)?;
        let mut fixture = world::tests::Fixture::local();
        let (post, notices) = sync_channel(16);
        let (sender, jobs) = sync_channel(4);
        let (reply, results) = sync_channel(4);
        let mut live = Live {
            stage: fixture_stage,
            notices,
            sender: Arc::new(sender),
            results,
            flow: Flow::default(),
        };
        let mut phase = app.phase.lock().unwrap();
        // Keep the process-wide protocol mailbox out of concurrent tests.
        let pending = std::cell::Cell::new(false);
        let mut deliver = |fixture: &world::tests::Fixture, change| {
            live.deliver(&app, &mut phase, &fixture.provider, change, true, || {
                pending.set(true)
            })
        };
        let input = world::tests::Fixture::loaded();
        post.send(Notice::Loading(input.clone())).unwrap();
        post.send(Notice::Loaded(input.clone())).unwrap();
        deliver(&fixture, None)?;
        assert!(matches!(jobs.try_recv(), Ok(Job::Start(1, _, None))));
        assert!(matches!(jobs.try_recv(), Ok(Job::Complete(1, _, None))));
        assert!(jobs.try_recv().is_err());
        let running = signal(fixture.phase(18));
        deliver(&fixture, running)?;
        assert!(matches!(jobs.try_recv(), Ok(Job::Restore(1, _))));
        let [first, second] = clients();
        // An equipment update can precede the next SDL delivery. Running
        // alone never authorizes campaign or snapshot data for that pass.
        assert!(first.read(sdk::CAMPAIGN, "", 0).is_none());
        assert!(super::super::tests::read_save(first, 1).is_none());
        let campaign = "aaaaaaaa-1234-1234-1234-123456789abc";
        let restored = || {
            Ok(Restored {
                campaign: campaign.into(),
                sections: Sections::new(),
                local: None,
            })
        };
        reply
            .send(Reply {
                id: 1,
                result: restored(),
            })
            .unwrap();
        deliver(&fixture, None)?;
        assert_eq!(
            first.read(sdk::CAMPAIGN, "", 0),
            Some(campaign.as_bytes().to_vec())
        );
        let target = world::tests::Fixture::destination();
        for id in 2..=5 {
            let mut target = target.clone();
            if id == 3 {
                // Earlier archive from this campaign, not the live GameID.
                target.keys[1] = world::tests::Fixture::loaded().keys[1];
            }
            edit(b"north", b"south");
            post.send(Notice::Saving(target.name.clone(), id + 10))
                .unwrap();
            fixture.server(true);
            let saving = signal(fixture.phase(21));
            deliver(&fixture, saving)?;
            assert!(
                matches!(jobs.try_recv(),Ok(Job::Start(key,_,Some(token))) if key==id && token==id+10)
            );
            post.send(Notice::Serialized(target.clone())).unwrap();
            fixture.server(false);
            let running = signal(fixture.phase(18));
            deliver(&fixture, running)?;
            // Running and serialized bytes still lack the engine's final receipt.
            assert!(jobs.try_recv().is_err());
            if matches!(scenario, Scenario::Cancel | Scenario::Load) {
                assert!(save_acknowledgements().is_empty());
                assert_eq!(super::super::tests::read_save(first, 1), Some(vec![]));
                if matches!(scenario, Scenario::Cancel) {
                    post.send(Notice::Cancel).unwrap();
                } else {
                    post.send(Notice::Loading(input.clone())).unwrap();
                }
                post.send(Notice::Saved(target)).unwrap();
                deliver(&fixture, None)?;
                if matches!(scenario, Scenario::Load) {
                    assert!(matches!(jobs.try_recv(), Ok(Job::Start(3, _, None))));
                }
                assert!(jobs.try_recv().is_err());
                assert_eq!(save_acknowledgements(), [(0, 0), (1, 0)]);
                let world = app.storage.world.lock().unwrap();
                assert!(world.as_ref().unwrap().staged.is_none());
                drop(world);
                assert_eq!(super::super::tests::read_save(first, 1), Some(vec![]));
                break;
            }
            let finish = Slot {
                time: if id == 2 { 54 } else { 53 },
                ..target.clone()
            };
            post.send(Notice::Saved(finish)).unwrap();
            deliver(&fixture, None)?;
            if id <= 3 {
                assert!(jobs.try_recv().is_err());
                assert_eq!(super::super::tests::read_save(first, 1), Some(vec![]));
                continue;
            }
            let Job::Complete(transaction, _, Some(publication)) = jobs.try_recv().unwrap() else {
                panic!("missing save")
            };
            assert_eq!(transaction, id);
            if id == 5 {
                reply
                    .send(Reply {
                        id,
                        result: restored(),
                    })
                    .unwrap();
                if busy {
                    let _reader = app.storage.world.lock().unwrap();
                    deliver(&fixture, None)?;
                    assert!(pending.take());
                    assert!(publication.active.load(Acquire));
                    assert!(jobs.try_recv().is_err());
                }
                deliver(&fixture, signal(None))?;
                assert!(!pending.get());
                assert!(!publication.active.load(Acquire));
                assert!(jobs.try_recv().is_err());
                continue;
            }
            assert_eq!(
                Envelope::decode(publication.expected.get().unwrap())?
                    .frames
                    .len(),
                2
            );
            assert!(publication.active.load(Acquire));
            reply
                .send(Reply {
                    id: 2,
                    result: restored(),
                })
                .unwrap();
            deliver(&fixture, None)?;
            assert_eq!(super::super::tests::read_save(first, 1), Some(vec![]));
            reply
                .send(Reply {
                    id,
                    result: restored(),
                })
                .unwrap();
            if busy {
                let reader = app.storage.world.lock().unwrap();
                for _ in 0..2 {
                    deliver(&fixture, None)?;
                    assert!(pending.take(), "idle SDL loop would miss the receipt");
                    assert!(reader.as_ref().unwrap().staged.is_some());
                    assert!(jobs.try_recv().is_err());
                }
                drop(reader);
                assert_eq!(super::super::tests::read_save(first, 1), Some(vec![]));
            }
            deliver(&fixture, None)?;
            assert!(!pending.get());
            assert_eq!(
                super::super::tests::read_save(first, 1),
                Some(b"north".to_vec())
            );
            assert_eq!(
                super::super::tests::read_save(second, 1),
                Some(b"south".to_vec())
            );
            assert!(matches!(jobs.try_recv(), Ok(Job::Release(4))));
            // A level transition opens a new generation. Both owners see
            // the most recent committed state, not the original input slot.
            deliver(&fixture, signal(None))?;
            assert!(super::super::tests::read_save(first, 1).is_none());
            let running = signal(fixture.phase(18));
            deliver(&fixture, running)?;
            assert_eq!(
                super::super::tests::read_save(first, 2),
                Some(b"north".to_vec())
            );
            assert_eq!(
                super::super::tests::read_save(second, 2),
                Some(b"south".to_vec())
            );
            assert!(jobs.try_recv().is_err());
        }
        deliver(&fixture, signal(None))?;
        assert!(first.read(sdk::CAMPAIGN, "", 0).is_none());
        drop(phase);
        app.shutdown();
        Ok(())
    }

    #[test]
    fn level_transfer_requires_the_same_live_game_even_with_reused_roots() -> io::Result<()> {
        let home = Profile::new();
        let app = session(&home, sdk::CAN_WORLD | sdk::CAN_INPUT | sdk::CAN_SAVE)?;
        let mut fixture = world::tests::Fixture::local();
        let sample = fixture.phase(18).unwrap();
        assert_eq!(
            sample.session_key,
            world::tests::Fixture::destination().keys[1]
        );
        let campaign = fixture.provider.uuid(sample.campaign_key).unwrap();
        let mut phase = app.phase.lock().unwrap();
        app.apply_world(
            &mut phase,
            signal(Some(sample)),
            Some(Restored {
                campaign: campaign.clone(),
                local: None,
                sections: Sections::new(),
            }),
        )?;
        let active = Running {
            generation: phase.generation,
            campaign,
            game: fixture.provider.uuid(sample.session_key),
        };
        let transfer = Transfer::detach(active, &app, &mut phase).unwrap();
        fixture.replace_session();
        let different = fixture.phase(18).unwrap();
        assert!(!different.continues(sample, world::Resume::Save));
        assert!(transfer.resume(different, &fixture.provider).is_none());
        drop(phase);
        app.shutdown();
        Ok(())
    }
}
