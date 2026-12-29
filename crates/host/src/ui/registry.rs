//! One registry per verified game session. The owner publishes observations
//! and drains its own actions on the UI thread. Consumers only see owned data.
use super::*;
use std::collections::VecDeque;

const MAX_SURFACES: usize = 64;
const MAX_RECEIPTS: usize = 64;

#[derive(Clone, Debug)]
pub struct Capability {
    pub owner: Owner,
    pub surface: String,
    pub player: u32,
    pub authority: Authority,
    pub modes: BTreeSet<String>,
    pub actions: BTreeSet<String>,
}

/// Assigned by the Host. Never deserialize caller identity or grants from VM input.
#[derive(Clone, Debug)]
pub struct Access {
    pub owner: Owner,
    pub player: u32,
    pub actions: BTreeSet<String>,
}

struct Slot {
    cap: Capability,
    /// Registration can happen on a worker. The first valid publication
    /// identifies the owning UI thread for this open surface.
    thread: Option<std::thread::ThreadId>,
    generation: u64,
    /// Dispatch time advances independently of the last observation.
    now: u64,
    latest: Option<Snapshot>,
    active: bool,
    uncertain: bool,
}

impl Ticket {
    /// After handoff, neither a missing reply nor a missing observation
    /// establishes that it is safe to issue another command.
    fn expire(&mut self, frame: u64, uncertain: &mut bool) -> bool {
        if frame <= self.deadline {
            return false;
        }
        let reason = if self.queued() {
            Failure::Expired
        } else {
            *uncertain = true;
            Failure::UnknownCompletion("Action not confirmed by the deadline".into())
        };
        self.events.push((frame, Outcome::Failed(reason)));
        true
    }
}

impl Slot {
    fn check_thread(&self) -> Result<(), Failure> {
        if self
            .thread
            .is_some_and(|t| t != std::thread::current().id())
        {
            return Err(Failure::WrongThread);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Request {
    session: Arc<()>,
    id: u64,
    caller: Owner,
    ticket: Ticket,
}

impl Request {
    pub fn id(&self) -> u64 {
        self.id
    }
    fn active(&self) -> bool {
        self.ticket.queued() || self.ticket.dispatched() || self.ticket.pending()
    }
    fn matches(&self, player: u32, surface: &str) -> bool {
        let target = self.ticket.target.surface();
        target.player == player && target.surface == surface
    }
}

/// A single handoff to the owner. Dropping it never causes a retry.
#[derive(Debug)]
pub struct Dispatch {
    session: Arc<()>,
    pub id: u64,
    pub target: Handle,
    pub action: String,
}

pub struct Registry {
    session: Arc<()>,
    profile: String,
    process: String,
    build: String,
    slots: BTreeMap<(u32, String), Slot>,
    retired: BTreeMap<String, u64>,
    sequence: u64,
    history: VecDeque<Request>,
}

impl Registry {
    pub fn new(profile: String, process: String, build: String) -> Result<Self, Failure> {
        if profile.is_empty() || process.is_empty() || build.is_empty() {
            return Err(Failure::Stale);
        }
        Ok(Self {
            session: Arc::new(()),
            profile,
            process,
            build,
            slots: BTreeMap::new(),
            retired: BTreeMap::new(),
            sequence: 0,
            history: VecDeque::new(),
        })
    }

    pub fn register(&mut self, cap: Capability) -> Result<(), Failure> {
        if cap.surface.is_empty()
            || cap.owner.package.is_empty()
            || cap.owner.generation == 0
            || cap.modes.is_empty()
            || cap.modes.iter().any(String::is_empty)
            || cap.actions.iter().any(String::is_empty)
            || cap.authority == Authority::Unavailable
            || (!cap.actions.is_empty()
                && matches!(
                    cap.authority,
                    Authority::StaticAsset | Authority::RenderedMarker
                ))
        {
            return Err(Failure::Unsupported("Invalid surface capability".into()));
        }
        let key = (cap.player, cap.surface.clone());
        if self.slots.contains_key(&key) {
            return Err(Failure::Ambiguous);
        }
        if self.slots.len() == MAX_SURFACES {
            return Err(Failure::Busy);
        }
        if self.retired(&cap.owner) {
            return Err(Failure::Stale);
        }
        self.slots.insert(
            key,
            Slot {
                cap,
                thread: None,
                generation: 0,
                now: 0,
                latest: None,
                active: false,
                uncertain: false,
            },
        );
        Ok(())
    }

    pub fn surfaces(&self, player: u32) -> impl Iterator<Item = (&Capability, &Snapshot)> {
        self.slots
            .values()
            .filter(move |s| s.cap.player == player)
            .filter_map(|slot| slot.latest.as_ref().map(|tree| (&slot.cap, tree)))
    }

    pub fn snapshot(&self, player: u32, name: &str) -> Result<&Snapshot, Failure> {
        self.slots
            .get(&(player, name.to_owned()))
            .and_then(|slot| slot.latest.as_ref())
            .ok_or(Failure::Missing)
    }

    /// A visible tree is not evidence that it owns input. A GateKit panel and
    /// an engine menu can both be active within their respective domains.
    pub fn active(&self, player: u32, authority: Authority) -> Result<&Snapshot, Failure> {
        let mut reported = self
            .slots
            .values()
            .filter(|s| s.active && s.cap.player == player && s.cap.authority == authority)
            .filter_map(|s| s.latest.as_ref());
        let tree = reported.next().ok_or(Failure::Missing)?;
        if reported.next().is_some() {
            return Err(Failure::Ambiguous);
        }
        Ok(tree)
    }

    fn slot(&mut self, owner: &Owner, player: u32, name: &str) -> Result<&mut Slot, Failure> {
        self.slots
            .get_mut(&(player, name.to_owned()))
            .filter(|s| s.cap.owner == *owner)
            .ok_or(Failure::Stale)
    }

    /// Publish a layout without claiming activity. This supersedes any
    /// previous activity report for this surface.
    pub fn publish(&mut self, owner: &Owner, tree: Snapshot) -> Result<(), Failure> {
        self.observe(owner, tree, false)
    }

    /// Called by the owner after directly observing the active surface.
    pub fn publish_active(&mut self, owner: &Owner, tree: Snapshot) -> Result<(), Failure> {
        if matches!(
            tree.authority,
            Authority::StaticAsset | Authority::RenderedMarker
        ) {
            return Err(Failure::Unsupported(
                "No input ownership observation".into(),
            ));
        }
        self.observe(owner, tree, true)
    }

    fn observe(&mut self, owner: &Owner, mut tree: Snapshot, active: bool) -> Result<(), Failure> {
        let surface = &tree.surface;
        if surface.profile != self.profile
            || surface.process_instance != self.process
            || surface.build != self.build
            || surface.generation == 0
            || surface.input_mode.is_empty()
            || tree.provider.is_some()
        {
            return Err(Failure::Stale);
        }
        let key = (surface.player, surface.surface.clone());
        let slot = self
            .slots
            .get_mut(&key)
            .filter(|s| s.cap.owner == *owner)
            .ok_or(Failure::Stale)?;
        slot.check_thread()?;
        if tree.authority != slot.cap.authority
            || !slot.cap.modes.contains(&surface.input_mode)
            || tree.nodes.len() > 4096
            || tree.nodes().any(|n| {
                !n.actions.is_subset(&slot.cap.actions)
                    || (n.bounds.is_some()
                        && tree.coordinate_space.as_deref().is_none_or(str::is_empty))
            })
        {
            return Err(Failure::InvalidTree);
        }
        tree.provider = Some(owner.clone());
        if surface.generation <= slot.generation {
            let current = slot.latest.as_ref().ok_or(Failure::Stale)?;
            if tree.frame < slot.now {
                return Err(Failure::Stale);
            }
            current.validate_successor(&tree)?;
        } else {
            slot.generation = surface.generation;
            slot.uncertain = false;
        }
        slot.thread = Some(std::thread::current().id());
        slot.now = tree.frame;
        slot.active = active;
        for request in self
            .history
            .iter_mut()
            .filter(|r| r.active() && r.matches(key.0, &key.1))
        {
            let ticket = &mut request.ticket;
            if ticket.target.surface() != surface {
                ticket.cancel(tree.frame);
            } else if ticket.expire(tree.frame, &mut slot.uncertain) {
                continue;
            } else if ticket.queued() && tree.inspect(ticket.target()).is_err() {
                ticket
                    .events
                    .push((tree.frame, Outcome::Failed(Failure::Stale)));
            } else {
                ticket.observe(&tree);
            }
        }
        slot.latest = Some(tree);
        Ok(())
    }

    pub fn close(&mut self, owner: &Owner, surface: &Surface, frame: u64) -> Result<(), Failure> {
        let slot = self.slot(owner, surface.player, &surface.surface)?;
        if slot
            .latest
            .as_ref()
            .is_none_or(|tree| tree.surface != *surface)
        {
            return Err(Failure::Stale);
        }
        slot.latest = None;
        slot.thread = None;
        slot.active = false;
        for r in &mut self.history {
            if r.ticket.target.surface() == surface {
                r.ticket.cancel(frame);
            }
        }
        Ok(())
    }

    pub fn unload(&mut self, owner: &Owner, frame: u64) {
        self.retired
            .entry(owner.package.clone())
            .and_modify(|g| *g = (*g).max(owner.generation))
            .or_insert(owner.generation);
        self.slots.retain(|_, slot| slot.cap.owner != *owner);
        for r in &mut self.history {
            if &r.caller == owner || r.ticket.target.provider.as_ref() == Some(owner) {
                if r.ticket.dispatched()
                    && let Some(slot) = self.slots.get_mut(&(
                        r.ticket.target.surface.player,
                        r.ticket.target.surface.surface.clone(),
                    ))
                {
                    slot.uncertain = true;
                }
                r.ticket.cancel(frame);
            }
        }
    }

    fn retired(&self, owner: &Owner) -> bool {
        self.retired
            .get(&owner.package)
            .is_some_and(|&generation| owner.generation <= generation)
    }

    /// Reserve an ID without exposing an action to the provider. Commit only
    /// after the caller's script and result conversion have both succeeded.
    pub fn prepare(
        &mut self,
        access: &Access,
        target: Handle,
        action: &str,
        expected: Expected,
        window: u32,
    ) -> Result<Request, Failure> {
        if target.surface.player != access.player
            || access.owner.generation == 0
            || access.owner.package.is_empty()
            || self.retired(&access.owner)
        {
            return Err(Failure::Stale);
        }
        let slot = self
            .slots
            .get(&(access.player, target.surface.surface.clone()))
            .ok_or(Failure::Missing)?;
        let tree = slot.latest.as_ref().ok_or(Failure::Missing)?;
        let ticket = accept(
            tree,
            &access.owner.package,
            target,
            action,
            expected,
            &access.actions,
            (slot.now, window),
        )?;
        self.sequence = self.sequence.checked_add(1).ok_or(Failure::Busy)?;
        Ok(Request {
            session: self.session.clone(),
            id: self.sequence,
            caller: access.owner.clone(),
            ticket,
        })
    }

    pub fn commit(&mut self, request: Request) -> Result<(), Failure> {
        if !Arc::ptr_eq(&self.session, &request.session) || self.retired(&request.caller) {
            return Err(Failure::Stale);
        }
        let target = request.ticket.target();
        let surface = target.surface();
        let slot = self
            .slots
            .get(&(surface.player, surface.surface.clone()))
            .ok_or(Failure::Stale)?;
        let tree = slot.latest.as_ref().ok_or(Failure::Stale)?;
        tree.inspect(target)?;
        if slot.now > request.ticket.deadline {
            return Err(Failure::Expired);
        }
        if slot.uncertain {
            return Err(Failure::UnknownCompletion(
                "Await a new surface generation".into(),
            ));
        }
        if self
            .history
            .iter()
            .any(|r| r.active() && r.matches(surface.player, &surface.surface))
        {
            return Err(Failure::Busy);
        }
        if self.history.len() == MAX_RECEIPTS {
            let index = self
                .history
                .iter()
                .position(|r| !r.active())
                .ok_or(Failure::Busy)?;
            self.history.remove(index);
        }
        self.history.push_back(request);
        Ok(())
    }

    pub fn ticket(&self, access: &Access, id: u64) -> Result<&Ticket, Failure> {
        self.history
            .iter()
            .find(|r| {
                r.id == id
                    && r.caller == access.owner
                    && r.ticket.target.surface.player == access.player
            })
            .map(|r| &r.ticket)
            .ok_or(Failure::Missing)
    }

    /// Drive a synchronous adapter on its owning phase. The registry's
    /// provider tag is private to the service. Adapter handles are local.
    pub fn update(&mut self, owner: &Owner, adapter: &mut impl Adapter) -> Result<(), Failure> {
        let tree = adapter.snapshot()?;
        let frame = tree.frame;
        let surface = tree.surface.clone();
        self.publish(owner, tree)?;
        if let Some(delivery) = self.dispatch(owner, &surface, frame)? {
            let mut local = delivery.target.clone();
            local.provider = None;
            let result = adapter.apply_checked(&local, &delivery.action);
            self.acknowledge(owner, delivery, frame, result)?;
        }
        Ok(())
    }

    /// The UI thread calls this with the generation it currently owns, after
    /// publishing any intervening layout, selection or enablement changes.
    pub fn dispatch(
        &mut self,
        owner: &Owner,
        surface: &Surface,
        frame: u64,
    ) -> Result<Option<Dispatch>, Failure> {
        let slot = self
            .slots
            .get_mut(&(surface.player, surface.surface.clone()))
            .filter(|s| s.cap.owner == *owner)
            .ok_or(Failure::Stale)?;
        slot.check_thread()?;
        let tree = slot
            .latest
            .as_ref()
            .filter(|t| t.surface == *surface && frame >= slot.now)
            .ok_or(Failure::Stale)?;
        slot.now = frame;
        let Some(request) = self
            .history
            .iter_mut()
            .find(|r| r.active() && r.matches(surface.player, &surface.surface))
        else {
            return Ok(None);
        };
        let ticket = &mut request.ticket;
        if ticket.expire(frame, &mut slot.uncertain) || !ticket.queued() {
            return Ok(None);
        }
        // Equality includes every node and action, authority, provider
        // generation, player, mode, surface generation and revision.
        if tree.inspect(ticket.target()).is_err() {
            ticket.events.push((frame, Outcome::Failed(Failure::Stale)));
            return Ok(None);
        }
        ticket.events.push((frame, Outcome::Dispatched));
        Ok(Some(Dispatch {
            session: self.session.clone(),
            id: request.id,
            target: ticket.target.clone(),
            action: ticket.action.clone(),
        }))
    }

    pub fn acknowledge(
        &mut self,
        owner: &Owner,
        dispatch: Dispatch,
        frame: u64,
        result: Result<(), Failure>,
    ) -> Result<(), Failure> {
        if !Arc::ptr_eq(&self.session, &dispatch.session) {
            return Err(Failure::Stale);
        }
        let request = self
            .history
            .iter_mut()
            .find(|r| {
                r.id == dispatch.id
                    && r.ticket.dispatched()
                    && r.ticket.action == dispatch.action
                    && r.ticket.target == dispatch.target
                    && r.ticket.target.provider.as_ref() == Some(owner)
            })
            .ok_or(Failure::Stale)?;
        let ticket = &mut request.ticket;
        let s = ticket.target.surface();
        let slot = self
            .slots
            .get_mut(&(s.player, s.surface.clone()))
            .ok_or(Failure::Stale)?;
        slot.check_thread()?;
        if frame < slot.now {
            return Err(Failure::Stale);
        }
        slot.now = frame;
        if result.is_ok() && ticket.expire(frame, &mut slot.uncertain) {
            return Ok(());
        }
        if matches!(result, Err(Failure::UnknownCompletion(_))) {
            slot.uncertain = true;
        }
        ticket.acknowledge(frame, result);
        Ok(())
    }
}
