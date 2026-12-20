//! Pair the protocol observed on the game worker with stable client and
//! server phases on SDL. Filesystem operations stay on a private worker.
use super::{Phase, Role, Sections, Session, invalid, message, world};
use crate::player::{
    Plan, bindings,
    storage::revisions::Record,
    world::{
        Provider, Sample, Selection,
        protocol::{self, Notice, Slot},
    },
};
use gatekit_session::saves::{SaveRevision, SaveSource};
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
    pub sections: Sections,
}

struct Publication {
    campaign: String,
    sections: Sections,
    active: Arc<AtomicBool>,
}

enum Job {
    Start(u64, String),
    Complete(u64, Selection, Option<Publication>),
    Restore(u64, Arc<AtomicBool>),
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
        let record = Record::select(state, &slot, &revision);
        let saving = publication.is_some();
        let sections = if let Some(data) = publication {
            if data.campaign != revision.campaign {
                return Err(invalid("Save campaign changed during serialization"));
            }
            record.publish(&data.sections, confirm)?;
            Sections::new()
        } else {
            let sections = record.restore()?;
            confirm()?;
            sections
        };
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
    let mut checked = None;
    while let Ok(job) = receive.recv() {
        let (id, result) = match job {
            Job::Start(id, name) => {
                checked = None;
                target = Some(Target {
                    id,
                    version: source.version(&name),
                    name,
                });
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
    Reading(Slot, Arc<AtomicBool>, Option<Restored>),
    Saving(String, Option<Sections>),
    Serialized(Slot, Sections),
    Publishing(Arc<AtomicBool>),
}

impl Step {
    fn revoke(&self) {
        if let Self::Publishing(active) | Self::Reading(_, active, _) = self {
            active.store(false, Release);
        }
    }
}

#[derive(Default)]
struct Flow {
    id: u64,
    step: Step,
    active: Option<(u64, String)>,
    deferred: Option<Sample>,
}

pub(in crate::player) struct Live {
    notices: Receiver<Notice>,
    sender: SyncSender<Job>,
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
        let (sender, receive) = sync_channel(4);
        let (tx, results) = sync_channel(4);
        // Closing the Session drops both ends. The worker holds no game
        // object, SDL lock or callback, and never waits on the game.
        thread::Builder::new()
            .name("GateKit saves".into())
            .spawn(move || worker(source, &state, developer, receive, tx))?;
        let notices = provider.save_protocol(hub)?;
        Ok(Self {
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
        mut change: Option<world::Change>,
        healthy: bool,
    ) -> io::Result<()> {
        let flow = &mut self.flow;
        if !healthy {
            flow.cancel(session, phase);
            flow.active = None;
        }
        for reply in self.results.try_iter().take(4) {
            if reply.id != flow.id {
                continue;
            }
            match (&mut flow.step, reply.result) {
                (Step::Reading(_, _, ready), Ok(data)) => *ready = Some(data),
                (Step::Publishing(_), Ok(_)) => {
                    if phase.pending == Some(reply.id) {
                        session.finish(phase, phase.generation, reply.id, true)?;
                    }
                    flow.step = Step::Idle;
                }
                _ => flow.cancel(session, phase),
            }
        }
        // Consume already published receipts before accepting the next
        // transaction. A load supersedes an unfinished save. Its own start
        // must not get discarded together with the previous transaction.
        let current = change.as_ref().map_or(phase.observed, |event| event.sample);
        for notice in self.notices.try_iter().take(16) {
            if matches!(notice, Notice::Loading(_)) {
                flow.cancel(session, phase);
                flow.active = None;
                flow.deferred = None;
            }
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
        if let Some(ref observed) = change {
            let continuous = !observed.interrupted
                && observed.sample.is_some_and(|s| {
                    phase
                        .observed
                        .is_some_and(|old| s.continues(old, observed.resumed))
                });
            if !continuous {
                flow.active = None;
                if matches!(
                    flow.step,
                    Step::Saving(..) | Step::Serialized(..) | Step::Publishing(_)
                ) {
                    flow.cancel(session, phase);
                }
                if let Some(next) = observed.sample.filter(|s| s.running()) {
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
                            flow.step = Step::Reading(slot.clone(), active, None);
                        } else {
                            flow.cancel(session, phase);
                        }
                    }
                    if matches!(flow.step, Step::Reading(_, _, None)) {
                        session.end_world(phase);
                        flow.deferred = Some(next);
                        return Ok(());
                    }
                    if let Step::Reading(slot, _, Some(data)) = std::mem::take(&mut flow.step)
                        && next.campaign_key == slot.keys[0]
                        && provider.loaded(&slot)
                        && provider.qualified(next, false)
                    {
                        restored = Some(data);
                    }
                    flow.deferred = None;
                }
            }
        }
        let campaign = restored.as_ref().map(|r| r.campaign.clone());
        session.apply_world(phase, change, restored)?;
        if let Some(campaign) = campaign {
            flow.active = Some((phase.generation, campaign));
        }
        if let Step::Saving(_, sections @ None) = &mut flow.step
            && phase.observed.is_some_and(|s| provider.qualified(s, true))
        {
            match session.prepare(phase, phase.generation, flow.id) {
                Ok(data) => *sections = Some(data),
                Err(e) => {
                    flow.cancel(session, phase);
                    return Err(e);
                }
            }
        }
        Ok(())
    }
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
        let start = |id: &mut u64, name: &str| {
            *id = id
                .checked_add(1)
                .ok_or_else(|| invalid("Storage sequence exhausted"))?;
            send(Job::Start(*id, name.into()))
        };
        self.step = match (&mut self.step, notice) {
            (Step::Idle, Notice::Loading(slot)) => {
                start(&mut self.id, &slot.name)?;
                Step::Loading(slot)
            }
            (Step::Loading(start), Notice::Loaded(slot)) if *start == slot => {
                let selection = provider
                    .select(slot.clone())
                    .ok_or_else(|| invalid("Missing load identity"))?;
                send(Job::Complete(self.id, selection, None))?;
                Step::Checking(slot)
            }
            (Step::Idle, Notice::Saving(name))
                if phase.role == Some(Role::Host)
                    && self
                        .active
                        .as_ref()
                        .is_some_and(|(generation, _)| *generation == phase.generation) =>
            {
                start(&mut self.id, &name)?;
                Step::Saving(name, None)
            }
            (Step::Saving(name, Some(data)), Notice::Serialized(slot)) if *name == slot.name => {
                Step::Serialized(slot, std::mem::take(data))
            }
            (Step::Serialized(start, data), Notice::Saved(slot))
                if *start == slot
                    && phase.pending == Some(self.id)
                    && current.is_some_and(|s| {
                        s.campaign_key == slot.keys[0]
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
                    .1
                    .clone();
                let publication = Publication {
                    campaign,
                    sections: std::mem::take(data),
                    active: active.clone(),
                };
                let selection = provider
                    .select(slot)
                    .ok_or_else(|| invalid("Missing save identity"))?;
                send(Job::Complete(self.id, selection, Some(publication)))?;
                Step::Publishing(active)
            }
            _ => return Err(invalid("Unqualified save or load phase")),
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{clients, edit, session};
    use super::*;
    use crate::player::{sdk, storage::tests::Profile};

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
            notices,
            sender,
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
            assert!(client.read(sdk::SNAPSHOT, "", 0).is_none());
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
            notices,
            sender,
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
            assert!(client.read(sdk::SNAPSHOT, "", 0).is_none());
            assert!(client.read(sdk::CAMPAIGN, "", 0).is_none());
        }
        post.send(Notice::Saving("Other".into())).unwrap();
        live.update(&app, &mut phase, provider, None, true)?;
        assert!(jobs.try_recv().is_err());
        assert!(app.prepare(&mut phase, 1, 2).is_err());
        drop(phase);
        app.shutdown();
        Ok(())
    }

    #[test]
    fn stage_order_holds_across_worker_lag_and_aborted_saves() -> io::Result<()> {
        let home = Profile::new();
        let app = session(&home, sdk::CAN_WORLD | sdk::CAN_INPUT | sdk::CAN_SAVE)?;
        let mut fixture = world::tests::Fixture::local();
        let (post, notices) = sync_channel(16);
        let (sender, jobs) = sync_channel(4);
        let (reply, results) = sync_channel(4);
        let mut live = Live {
            notices,
            sender,
            results,
            flow: Flow::default(),
        };
        let mut phase = app.phase.lock().unwrap();
        let mut deliver = |fixture: &world::tests::Fixture, change| {
            live.update(&app, &mut phase, &fixture.provider, change, true)
        };
        let input = world::tests::Fixture::loaded();
        post.send(Notice::Loading(input.clone())).unwrap();
        post.send(Notice::Loaded(input.clone())).unwrap();
        deliver(&fixture, None)?;
        assert!(matches!(jobs.try_recv(), Ok(Job::Start(1, _))));
        assert!(matches!(jobs.try_recv(), Ok(Job::Complete(1, _, None))));
        assert!(jobs.try_recv().is_err());
        let running = signal(fixture.phase(18));
        deliver(&fixture, running)?;
        assert!(matches!(jobs.try_recv(), Ok(Job::Restore(1, _))));
        let [first, second] = clients();
        // An equipment update can precede the next SDL delivery. Running
        // alone never authorizes campaign or snapshot data for that pass.
        assert!(first.read(sdk::CAMPAIGN, "", 0).is_none());
        assert!(first.read(sdk::SNAPSHOT, "", 0).is_none());
        let campaign = "aaaaaaaa-1234-1234-1234-123456789abc";
        let restored = || {
            Ok(Restored {
                campaign: campaign.into(),
                sections: Sections::new(),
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
        for id in [2, 3] {
            edit(b"north", b"south");
            post.send(Notice::Saving(target.name.clone())).unwrap();
            fixture.server(true);
            let saving = signal(fixture.phase(21));
            deliver(&fixture, saving)?;
            assert!(matches!(jobs.try_recv(),Ok(Job::Start(key,_)) if key==id));
            post.send(Notice::Serialized(target.clone())).unwrap();
            fixture.server(false);
            let running = signal(fixture.phase(18));
            deliver(&fixture, running)?;
            let finish = Slot {
                time: if id == 2 { 54 } else { 53 },
                ..target.clone()
            };
            post.send(Notice::Saved(finish)).unwrap();
            deliver(&fixture, None)?;
            if id == 2 {
                assert!(jobs.try_recv().is_err());
                assert_eq!(first.read(sdk::SNAPSHOT, "", 0), Some(vec![]));
                continue;
            }
            let Job::Complete(3, _, Some(publication)) = jobs.try_recv().unwrap() else {
                panic!("missing save")
            };
            assert_eq!(publication.sections.len(), 2);
            assert!(publication.active.load(Acquire));
            reply
                .send(Reply {
                    id: 2,
                    result: restored(),
                })
                .unwrap();
            deliver(&fixture, None)?;
            assert_eq!(first.read(sdk::SNAPSHOT, "", 0), Some(vec![]));
            reply
                .send(Reply {
                    id: 3,
                    result: restored(),
                })
                .unwrap();
            deliver(&fixture, None)?;
            assert_eq!(first.read(sdk::SNAPSHOT, "", 0), Some(b"north".to_vec()));
            assert_eq!(second.read(sdk::SNAPSHOT, "", 0), Some(b"south".to_vec()));
        }
        deliver(&fixture, signal(None))?;
        assert!(first.read(sdk::CAMPAIGN, "", 0).is_none());
        drop(phase);
        app.shutdown();
        Ok(())
    }
}
