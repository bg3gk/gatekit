//! Semantic UI observations and bounded action tickets. Adapters own their
//! dispatch phase. This module never emits operating-system input.
use crate::contracts::Owner;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
};
pub(crate) mod console;
mod diff;
pub use diff::{Change, ChangeKind, Delta, DiffStatus};
pub mod fixture;
pub mod registry;
mod watch;
pub use watch::{ActiveRequest, SurfaceWatch, WatchState, after_mode};

pub const RETAIL_UNAVAILABLE: &str =
    "No qualified engine-native semantic UI tree or action adapter for this retail build";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Authority {
    Engine,
    /// A Host-owned panel. Never evidence of an engine layout or input mode.
    GateKit,
    Fixture,
    StaticAsset,
    /// Read-only observations of markers rendered by an instrumented game UI.
    RenderedMarker,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surface {
    pub profile: String,
    pub process_instance: String,
    pub build: String,
    pub surface: String,
    pub player: u32,
    pub input_mode: String,
    pub generation: u64,
}

impl Surface {
    fn retired_by(&self, retired: &[Self]) -> bool {
        retired
            .iter()
            .any(|old| old.same_layout(self) && self.generation <= old.generation)
    }

    fn same_layout(&self, other: &Self) -> bool {
        self.profile == other.profile
            && self.process_instance == other.process_instance
            && self.build == other.build
            && self.player == other.player
            && self.surface == other.surface
            && self.input_mode == other.input_mode
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterBinding {
    /// Unresolved markup for the converter and its ordered source declarations.
    pub converter: Option<String>,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub id: u64,
    pub parent: Option<u64>,
    pub role: String,
    pub key: Option<String>,
    pub text: Option<String>,
    /// Declared command metadata; it confers no dispatch authority.
    pub command: Option<String>,
    pub command_parameter: Option<String>,
    pub parameter_binding: Option<ParameterBinding>,
    pub visible: Option<bool>,
    pub enabled: Option<bool>,
    pub selected: Option<bool>,
    /// Surface-space x, y, width and height. The provider names its units.
    pub bounds: Option<[i32; 4]>,
    pub actions: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Selector {
    pub role: Option<String>,
    pub key: Option<String>,
    pub parent: Option<u64>,
    pub within: Option<u64>,
    pub text: Option<String>,
    pub command: Option<String>,
    pub command_parameter: Option<String>,
    pub visible: Option<bool>,
    pub enabled: Option<bool>,
    pub selected: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", content = "detail")]
pub enum Failure {
    Unsupported(String),
    UnknownProperty(&'static str),
    InvalidTree,
    Missing,
    Ambiguous,
    Stale,
    Disabled,
    AlreadySatisfied,
    Expired,
    Cancelled,
    UnknownCompletion(String),
    Busy,
    WrongThread,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub surface: Surface,
    pub revision: u64,
    pub frame: u64,
    pub authority: Authority,
    pub coordinate_space: Option<String>,
    provider: Option<Owner>,
    nodes: Arc<BTreeMap<u64, Node>>,
    children: BTreeMap<u64, Vec<u64>>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Handle {
    surface: Arc<Surface>,
    revision: u64,
    id: u64,
    authority: Authority,
    provider: Option<Owner>,
    observed_nodes: Arc<BTreeMap<u64, Node>>,
}
impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Receipts identify handles by scope and revision. The retained lookup
        // table is an internal validation aid and may contain unrelated UI data.
        f.debug_struct("Handle")
            .field("surface", &self.surface)
            .field("revision", &self.revision)
            .field("id", &self.id)
            .field("authority", &self.authority)
            .field("provider", &self.provider)
            .finish()
    }
}
impl Handle {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn surface(&self) -> &Surface {
        &self.surface
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
}

impl Snapshot {
    pub fn new(
        surface: Surface,
        revision: u64,
        frame: u64,
        authority: Authority,
        coordinate_space: Option<String>,
        nodes: Vec<Node>,
    ) -> Result<Self, Failure> {
        let mut indexed = BTreeMap::new();
        for node in nodes {
            if node.role.is_empty() || indexed.insert(node.id, node).is_some() {
                return Err(Failure::InvalidTree);
            }
        }
        // Validate all parents and acyclicity without recursively walking an
        // untrusted/deep tree. Already validated chains can share ancestors.
        let mut complete = BTreeSet::new();
        for id in indexed.keys() {
            let mut current = Some(*id);
            let mut path = BTreeSet::new();
            while let Some(id) = current {
                if complete.contains(&id) {
                    break;
                }
                if !path.insert(id) {
                    return Err(Failure::InvalidTree);
                }
                current = indexed.get(&id).ok_or(Failure::InvalidTree)?.parent;
            }
            complete.extend(path);
        }
        let mut children: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for node in indexed.values() {
            if let Some(p) = node.parent {
                children.entry(p).or_default().push(node.id);
            }
        }
        Ok(Self {
            surface,
            revision,
            frame,
            authority,
            coordinate_space,
            provider: None,
            nodes: Arc::new(indexed),
            children,
        })
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }
    pub fn handle(&self, id: u64) -> Result<Handle, Failure> {
        self.nodes.get(&id).ok_or(Failure::Missing)?;
        Ok(Handle {
            surface: Arc::new(self.surface.clone()),
            revision: self.revision,
            id,
            authority: self.authority,
            provider: self.provider.clone(),
            observed_nodes: Arc::clone(&self.nodes),
        })
    }
    pub fn children(&self, parent: &Handle) -> Result<Vec<Handle>, Failure> {
        self.inspect(parent)?;
        self.children
            .get(&parent.id)
            .into_iter()
            .flatten()
            .map(|id| self.handle(*id))
            .collect()
    }
    pub fn descendants(&self, parent: &Handle) -> Result<Vec<Handle>, Failure> {
        let mut list = self.children(parent)?;
        let mut i = 0;
        while i < list.len() {
            let id = list[i].id;
            for child in self.children.get(&id).into_iter().flatten() {
                list.push(self.handle(*child)?);
            }
            i += 1;
        }
        Ok(list)
    }
    pub fn find_all(&self, s: &Selector) -> Result<Vec<Handle>, Failure> {
        if let Some(parent) = s.parent {
            self.handle(parent)?;
        }
        let within = s
            .within
            .map(|id| self.descendants(&self.handle(id)?))
            .transpose()?
            .map(|list| list.into_iter().map(|h| h.id).collect::<BTreeSet<_>>());
        let mut hits = Vec::new();
        for n in self.nodes() {
            if s.role.as_ref().is_some_and(|r| r != &n.role)
                || s.key.as_ref().is_some_and(|k| n.key.as_ref() != Some(k))
                || s.parent.is_some_and(|p| n.parent != Some(p))
                || within.as_ref().is_some_and(|set| !set.contains(&n.id))
            {
                continue;
            }
            let props = [
                (
                    "text",
                    s.text.as_ref().map(|v| n.text.as_ref().map(|p| p == v)),
                ),
                ("visible", s.visible.map(|v| n.visible.map(|p| p == v))),
                ("enabled", s.enabled.map(|v| n.enabled.map(|p| p == v))),
                ("selected", s.selected.map(|v| n.selected.map(|p| p == v))),
            ];
            // Command identifiers are declarations like stable keys. An
            // undeclared binding cannot match a requested concrete command.
            if s.command
                .as_ref()
                .is_some_and(|c| n.command.as_ref() != Some(c))
                || s.command_parameter
                    .as_ref()
                    .is_some_and(|p| n.command_parameter.as_ref() != Some(p))
            {
                continue;
            }
            if props.iter().any(|(_, m)| *m == Some(Some(false))) {
                continue;
            }
            if let Some((name, _)) = props.iter().find(|(_, m)| *m == Some(None)) {
                return Err(Failure::UnknownProperty(name));
            }
            hits.push(self.handle(n.id)?);
        }
        Ok(hits)
    }
    pub fn query(&self, s: &Selector) -> Result<Handle, Failure> {
        let hits = self.find_all(s)?;
        match hits.len() {
            0 => Err(Failure::Missing),
            1 => Ok(hits.into_iter().next().unwrap()),
            _ => Err(Failure::Ambiguous),
        }
    }
    pub fn inspect(&self, h: &Handle) -> Result<&Node, Failure> {
        if &self.surface != h.surface()
            || self.revision != h.revision
            || self.authority != h.authority
            || self.provider != h.provider
        {
            return Err(Failure::Stale);
        }
        // A provider can rebuild a menu and accidentally recycle its revision
        // and IDs. Compare against the original observation before using a
        // separately constructed tree. Handles from this tree share the table.
        if !Arc::ptr_eq(&self.nodes, &h.observed_nodes) && self.nodes != h.observed_nodes {
            return Err(Failure::Stale);
        }
        self.nodes.get(&h.id).ok_or(Failure::Stale)
    }
    fn validate_successor(&self, new: &Self) -> Result<(), Failure> {
        if self.surface != new.surface
            || self.provider != new.provider
            || self.authority != new.authority
            || new.revision < self.revision
            || new.frame < self.frame
        {
            return Err(Failure::Stale);
        }
        if new.revision == self.revision
            && (self.nodes != new.nodes || self.coordinate_space != new.coordinate_space)
        {
            return Err(Failure::InvalidTree);
        }
        Ok(())
    }
    pub fn diff(&self, new: &Self) -> Result<Vec<u64>, Failure> {
        self.validate_successor(new)?;
        let ids: BTreeSet<_> = self.nodes.keys().chain(new.nodes.keys()).copied().collect();
        Ok(ids
            .into_iter()
            .filter(|id| self.nodes.get(id) != new.nodes.get(id))
            .collect())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Present,
    Absent,
    Visible(bool),
    Selected(bool),
}
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub selector: Selector,
    pub state: State,
}

impl Expected {
    fn satisfied(&self, tree: &Snapshot) -> Result<bool, Failure> {
        let h = match tree.query(&self.selector) {
            Ok(h) => h,
            Err(Failure::Missing) => return Ok(self.state == State::Absent),
            Err(e) => return Err(e),
        };
        let n = tree.inspect(&h)?;
        match self.state {
            State::Present => Ok(true),
            State::Absent => Ok(false),
            State::Visible(v) => n
                .visible
                .map(|b| b == v)
                .ok_or(Failure::Unsupported("visibility".into())),
            State::Selected(v) => n
                .selected
                .map(|b| b == v)
                .ok_or(Failure::Unsupported("selection".into())),
        }
    }
}

pub trait Adapter {
    fn snapshot(&self) -> Result<Snapshot, Failure>;
    /// Explicit observation of the active surface; never infer this from a
    /// catalogue entry, a mode request, a template name or a window title.
    fn active_surface(&self, _player: u32) -> Result<Snapshot, Failure> {
        Err(Failure::Unsupported(
            "Active game surface observation".into(),
        ))
    }
    fn surfaces(&self, player: u32) -> Result<Vec<Surface>, Failure> {
        let surface = self.snapshot()?.surface;
        Ok(if surface.player == player {
            vec![surface]
        } else {
            vec![]
        })
    }
    fn snapshot_for(&self, surface: &Surface) -> Result<Snapshot, Failure> {
        let tree = self.snapshot()?;
        if &tree.surface != surface {
            return Err(Failure::Stale);
        }
        Ok(tree)
    }
    /// Atomically revalidate surface, player, revision, action and node state
    /// on the provider's owning phase. Return UnknownCompletion for an
    /// indeterminate result. The service never retries a dispatched command.
    fn apply_checked(&mut self, handle: &Handle, action: &str) -> Result<(), Failure>;
}

pub struct Unavailable(pub &'static str);
impl Adapter for Unavailable {
    fn snapshot(&self) -> Result<Snapshot, Failure> {
        Err(Failure::Unsupported(self.0.into()))
    }
    fn apply_checked(&mut self, _: &Handle, _: &str) -> Result<(), Failure> {
        Err(Failure::Unsupported(self.0.into()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", content = "reason")]
pub enum Outcome {
    Accepted,
    /// Handed to the owning UI phase exactly once, awaiting its acknowledgement.
    Dispatched,
    Applied,
    Observed,
    Failed(Failure),
}

#[derive(Debug)]
pub struct Ticket {
    package: String,
    action: String,
    authority: Authority,
    target: Handle,
    expected: Expected,
    deadline: u64,
    first_match: Option<u64>,
    events: Vec<(u64, Outcome)>,
}

impl Ticket {
    pub fn package(&self) -> &str {
        &self.package
    }
    pub fn action(&self) -> &str {
        &self.action
    }
    pub fn target(&self) -> &Handle {
        &self.target
    }
    pub fn expected(&self) -> &Expected {
        &self.expected
    }
    pub fn deadline(&self) -> u64 {
        self.deadline
    }
    pub fn authority(&self) -> Authority {
        self.authority
    }
    pub fn events(&self) -> &[(u64, Outcome)] {
        &self.events
    }
    /// The first matching sample, exposed only once the action is confirmed.
    /// This may precede the Observed entry in the event log.
    pub fn observed_sample(&self) -> Option<u64> {
        self.first_match
            .filter(|_| matches!(self.events.last(), Some((_, Outcome::Observed))))
    }
    pub fn cancel(&mut self, frame: u64) {
        if self.pending() || self.queued() || self.dispatched() {
            let frame = frame.max(self.events.last().unwrap().0);
            self.events
                .push((frame, Outcome::Failed(Failure::Cancelled)));
        }
    }
    fn pending(&self) -> bool {
        matches!(self.events.last(), Some((_, Outcome::Applied)))
    }
    fn queued(&self) -> bool {
        matches!(self.events.last(), Some((_, Outcome::Accepted)))
    }
    fn dispatched(&self) -> bool {
        matches!(self.events.last(), Some((_, Outcome::Dispatched)))
    }
    pub fn observe(&mut self, tree: &Snapshot) {
        if !(self.pending() || self.dispatched()) || self.first_match.is_some() {
            return;
        }
        let outcome = if &tree.surface != self.target.surface()
            || tree.authority != self.authority
            || tree.provider != self.target.provider
        {
            Outcome::Failed(Failure::Cancelled)
        } else if tree.frame > self.deadline {
            Outcome::Failed(Failure::Expired)
        } else if tree.frame < self.events.last().unwrap().0 || tree.revision < self.target.revision
        {
            Outcome::Failed(Failure::Stale)
        } else {
            match self.expected.satisfied(tree) {
                Ok(true) if tree.revision == self.target.revision => {
                    Outcome::Failed(Failure::InvalidTree)
                }
                Ok(true) => {
                    self.first_match = Some(tree.frame);
                    Outcome::Observed
                }
                Ok(false) => return,
                Err(e) => Outcome::Failed(e),
            }
        };
        // Before acknowledgement only a positive observation is useful.
        // It cannot decide whether the provider accepted the command.
        if self.pending() {
            self.events.push((tree.frame, outcome));
        }
    }
    fn acknowledge(&mut self, frame: u64, result: Result<(), Failure>) {
        match result {
            Err(reason) => self.events.push((frame, Outcome::Failed(reason))),
            Ok(()) => {
                self.events.push((frame, Outcome::Applied));
                if self.first_match.is_some() {
                    self.events.push((frame, Outcome::Observed));
                }
            }
        }
    }
}

pub fn invoke(
    adapter: &mut impl Adapter,
    package: &str,
    handle: Handle,
    action: &str,
    expected: Expected,
    allowed: &BTreeSet<String>,
    window: u32,
) -> Result<Ticket, Failure> {
    let tree = adapter.snapshot_for(handle.surface())?;
    let mut receipt = accept(
        &tree,
        package,
        handle,
        action,
        expected,
        allowed,
        (tree.frame, window),
    )?;
    let result = adapter.apply_checked(&receipt.target, action);
    receipt.acknowledge(tree.frame, result);
    Ok(receipt)
}

fn accept(
    tree: &Snapshot,
    package: &str,
    handle: Handle,
    action: &str,
    expected: Expected,
    allowed: &BTreeSet<String>,
    (frame, window): (u64, u32),
) -> Result<Ticket, Failure> {
    if !matches!(
        tree.authority,
        Authority::Engine | Authority::GateKit | Authority::Fixture
    ) || !allowed.contains(action)
    {
        return Err(Failure::Unsupported(action.into()));
    }
    let node = tree.inspect(&handle)?;
    if !node.actions.contains(action) {
        return Err(Failure::Unsupported(action.into()));
    }
    if node.visible.is_none() || node.enabled.is_none() {
        return Err(Failure::Unsupported(
            "Control visibility or enabled state unavailable".into(),
        ));
    }
    let mut ancestor = Some(node);
    while let Some(control) = ancestor {
        if control.visible == Some(false) || control.enabled == Some(false) {
            return Err(Failure::Disabled);
        }
        ancestor = control.parent.and_then(|id| tree.nodes.get(&id));
    }
    if expected.satisfied(tree)? {
        return Err(Failure::AlreadySatisfied);
    }
    let deadline = frame
        .checked_add(window.into())
        .filter(|f| *f > frame)
        .ok_or(Failure::Expired)?;
    Ok(Ticket {
        package: package.into(),
        action: action.into(),
        authority: tree.authority,
        target: handle,
        expected,
        deadline,
        first_match: None,
        events: vec![(frame, Outcome::Accepted)],
    })
}

#[derive(Debug)]
pub enum PackageResult {
    Inspection(String),
    WaitActive(ActiveRequest),
    Intent {
        target: Handle,
        action: String,
        expected: Expected,
        frames: u32,
    },
}

/// Owns the pending observations for one package activation. Unload closes
/// every outstanding ticket and prevents later package code from dispatching.
pub struct PackageSession {
    name: String,
    generation: u64,
    allowed: BTreeSet<String>,
    active: bool,
    scope: Option<(String, String, String, u32, Authority)>,
    uncertain: Option<String>,
    retired: Vec<Surface>,
    diff_baseline: Option<Snapshot>,
    tickets: BTreeMap<u64, Ticket>,
    watches: BTreeMap<u64, SurfaceWatch>,
    next: u64,
}

#[derive(Debug)]
pub enum PackageStep {
    Inspection(String),
    Ticket(u64),
    Watch(u64),
}

impl PackageSession {
    pub fn new(name: String, generation: u64, allowed: BTreeSet<String>) -> Self {
        Self {
            name,
            generation,
            allowed,
            active: true,
            scope: None,
            uncertain: None,
            retired: Vec::new(),
            diff_baseline: None,
            tickets: BTreeMap::new(),
            watches: BTreeMap::new(),
            next: 0,
        }
    }
    pub fn run(
        &mut self,
        adapter: &mut impl Adapter,
        plan: impl FnOnce(&mut PackageView<'_>) -> Result<PackageResult, Failure>,
    ) -> Result<PackageStep, Failure> {
        if !self.active {
            return Err(Failure::Cancelled);
        }
        let tree = adapter.snapshot()?;
        self.activate(adapter, tree, plan)
    }

    pub fn run_on(
        &mut self,
        adapter: &mut impl Adapter,
        surface: &Surface,
        plan: impl FnOnce(&mut PackageView<'_>) -> Result<PackageResult, Failure>,
    ) -> Result<PackageStep, Failure> {
        if !self.active {
            return Err(Failure::Cancelled);
        }
        if surface.retired_by(&self.retired) {
            return Err(Failure::Stale);
        }
        let tree = adapter.snapshot_for(surface)?;
        if &tree.surface != surface {
            return Err(Failure::Stale);
        }
        self.activate(adapter, tree, plan)
    }

    fn activate(
        &mut self,
        adapter: &mut impl Adapter,
        tree: Snapshot,
        plan: impl FnOnce(&mut PackageView<'_>) -> Result<PackageResult, Failure>,
    ) -> Result<PackageStep, Failure> {
        let surface = &tree.surface;
        let scope = (
            surface.profile.clone(),
            surface.process_instance.clone(),
            surface.build.clone(),
            surface.player,
            tree.authority,
        );
        if surface.retired_by(&self.retired)
            || self.scope.as_ref().is_some_and(|bound| *bound != scope)
        {
            return Err(Failure::Stale);
        }
        let mut catalogue = adapter.surfaces(surface.player)?;
        catalogue.retain(|s| {
            s.profile == surface.profile
                && s.player == surface.player
                && s.process_instance == surface.process_instance
                && s.build == surface.build
                && s.input_mode == surface.input_mode
                && !s.retired_by(&self.retired)
        });
        if !catalogue.contains(surface) {
            return Err(Failure::Stale);
        }
        check_snapshot_budget(&tree, &catalogue)?;
        self.scope = Some(scope);
        let mut view = PackageView {
            tree: &tree,
            catalogue: &catalogue,
            previous: self.diff_baseline.as_ref(),
            read_diff: false,
        };
        // Planning sees only observations. A failed plan cannot dispatch a
        // command, start a watch or consume its package's diff cursor.
        let result = plan(&mut view)?;
        let read_diff = view.read_diff;
        let step = match result {
            PackageResult::Inspection(text) => PackageStep::Inspection(text),
            PackageResult::WaitActive(request) => {
                if request.mode.is_empty() || request.surface.as_ref().is_some_and(String::is_empty)
                {
                    return Err(Failure::Unsupported("Empty layout or surface".into()));
                }
                let id = self.next.checked_add(1).ok_or(Failure::Expired)?;
                let owner = format!("{}@{}", self.name, self.generation);
                let watch = SurfaceWatch::start(adapter, owner, surface, request)?;
                if watch.baseline.retired_by(&self.retired) {
                    return Err(Failure::Stale);
                }
                self.watches.insert(id, watch);
                self.next = id;
                PackageStep::Watch(id)
            }
            PackageResult::Intent {
                target,
                action,
                expected,
                frames,
            } => {
                if let Some(reason) = &self.uncertain {
                    return Err(Failure::UnknownCompletion(reason.clone()));
                }
                // A package can retain a handle from another surface or generation.
                // Require membership in this activation before rechecking at dispatch.
                tree.inspect(&target)?;
                let id = self.next.checked_add(1).ok_or(Failure::Expired)?;
                let owner = format!("{}@{}", self.name, self.generation);
                let ticket = invoke(
                    adapter,
                    &owner,
                    target,
                    &action,
                    expected,
                    &self.allowed,
                    frames,
                )?;
                if let Some((_, Outcome::Failed(Failure::UnknownCompletion(reason)))) =
                    ticket.events().last()
                {
                    self.uncertain = Some(reason.clone());
                }
                self.tickets.insert(id, ticket);
                self.next = id;
                PackageStep::Ticket(id)
            }
        };
        if read_diff {
            self.diff_baseline = Some(tree);
        }
        Ok(step)
    }
    pub fn ticket(&self, id: u64) -> Option<&Ticket> {
        self.tickets.get(&id)
    }
    pub fn watch(&self, id: u64) -> Option<&SurfaceWatch> {
        self.watches.get(&id)
    }
    pub fn poll_active(&mut self, adapter: &impl Adapter) {
        for w in self.watches.values_mut() {
            w.poll_excluding(adapter, &self.retired);
        }
    }
    pub fn take_finished_watch(&mut self, id: u64) -> Option<SurfaceWatch> {
        if self.watches.get(&id)?.state() == &WatchState::Pending {
            None
        } else {
            self.watches.remove(&id)
        }
    }
    pub fn take_finished(&mut self, id: u64) -> Option<Ticket> {
        if self.tickets.get(&id)?.pending() {
            None
        } else {
            self.tickets.remove(&id)
        }
    }
    pub fn observe(&mut self, tree: &Snapshot) {
        for t in self.tickets.values_mut() {
            let scope = t.target.surface();
            if scope.profile == tree.surface.profile
                && scope.process_instance == tree.surface.process_instance
                && scope.build == tree.surface.build
                && scope.player == tree.surface.player
                && scope.surface == tree.surface.surface
            {
                t.observe(tree);
            }
        }
    }
    /// A provider's surface retirement (modal replacement, world unload or
    /// reassignment) invalidates only tickets bound to that retired surface.
    pub fn retire(&mut self, surface: &Surface, frame: u64) {
        // A stale catalogue can outlive the retirement notification. Remember
        // only the newest retired generation per player and layout.
        if let Some(old) = self.retired.iter_mut().find(|old| old.same_layout(surface)) {
            old.generation = old.generation.max(surface.generation);
        } else {
            self.retired.push(surface.clone());
        }
        for t in self.tickets.values_mut() {
            let target = t.target.surface();
            if target.same_layout(surface) && target.generation <= surface.generation {
                t.cancel(frame);
            }
        }
    }
    pub fn unload(&mut self, frame: u64) {
        self.active = false;
        self.retired.clear();
        self.diff_baseline = None;
        for w in self.watches.values_mut() {
            w.cancel();
        }
        for t in self.tickets.values_mut() {
            t.cancel(frame);
        }
    }
}

/// A native Rust callback borrows observations for one package activation.
/// Its returned intent is checked again by the host. This is not a sandbox
/// for untrusted native code.
pub struct PackageView<'a> {
    tree: &'a Snapshot,
    catalogue: &'a [Surface],
    previous: Option<&'a Snapshot>,
    read_diff: bool,
}

impl<'a> PackageView<'a> {
    pub fn snapshot(&self) -> &'a Snapshot {
        self.tree
    }

    pub fn surfaces(&self) -> &'a [Surface] {
        self.catalogue
    }

    pub fn diff(&mut self) -> Result<Delta<'a>, Failure> {
        let delta = diff::changes(self.previous, self.tree)?;
        self.read_diff = true;
        Ok(delta)
    }
}

/// Declarative input for staging one UI action from a file. Parsing a
/// request and resolving its target never grants permission to invoke it.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionRequest {
    pub target: Selector,
    pub action: String,
    pub expected: Expected,
    pub frames: u32,
}

impl ActionRequest {
    pub const MAX_BYTES: usize = 8192;

    pub fn from_json(data: &[u8]) -> Result<Self, String> {
        if data.len() > Self::MAX_BYTES {
            return Err("UI request exceeds 8192 bytes".into());
        }
        let request: Self = serde_json::from_slice(data).map_err(|e| e.to_string())?;
        if request.frames == 0
            || request.action.is_empty()
            || request.target == Selector::default()
            || request.expected.selector == Selector::default()
        {
            return Err(
                "A UI request requires a target, action, postcondition and deadline".into(),
            );
        }
        Ok(request)
    }

    pub fn resolve(self, tree: &Snapshot) -> Result<PackageResult, Failure> {
        let target = tree.query(&self.target)?;
        Ok(PackageResult::Intent {
            target,
            action: self.action,
            expected: self.expected,
            frames: self.frames,
        })
    }
}

// Bound the retained snapshot and catalogue by typed rows and UTF-8 data.
// A package receives a complete view or no view, never a truncated tree.
fn check_snapshot_budget(tree: &Snapshot, catalogue: &[Surface]) -> Result<(), Failure> {
    let mut remaining = 256 * 1024usize;
    let mut charge = |bytes: usize, section: &str| {
        if bytes > 16 * 1024 || bytes > remaining {
            return Err(Failure::Unsupported(format!(
                "UI {section} exceeds the snapshot budget"
            )));
        }
        remaining -= bytes;
        Ok(())
    };
    let scope_bytes = |scope: &Surface| {
        size_of::<Surface>()
            + scope.surface.len()
            + scope.profile.len()
            + scope.build.len()
            + scope.process_instance.len()
            + scope.input_mode.len()
    };
    charge(
        scope_bytes(&tree.surface) + tree.coordinate_space.as_ref().map_or(0, String::len),
        "context",
    )?;
    for scope in catalogue {
        charge(scope_bytes(scope), "catalogue")?;
    }
    let string_bytes = |s: &String| size_of::<String>() + s.len();
    for n in tree.nodes() {
        let fields = [&n.key, &n.text, &n.command, &n.command_parameter];
        let bytes = size_of::<Node>()
            + n.role.len()
            + fields.into_iter().flatten().map(String::len).sum::<usize>()
            + n.actions.iter().map(string_bytes).sum::<usize>()
            + n.parameter_binding.as_ref().map_or(0, |p| {
                p.converter.as_ref().map_or(0, String::len)
                    + p.sources.iter().map(string_bytes).sum::<usize>()
            });
        charge(bytes, "node")?;
    }
    Ok(())
}
