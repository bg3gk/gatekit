//! One independent observation stream per virtual connector. A connection
//! outlives world changes. A hold and its authorization belong to one world.
use super::{
    super::{
        reaction,
        ui_watch::{Page, Source},
    },
    Error, Result, Ui, identity, scope,
};
use crate::player::virtual_input::{pad::public, sdl};
use gatekit_sdk::inapi::{
    PadAction, PadRequest, PadSample, PadState, PadTicket, PadWatch, UiDispatch,
    encode_trade_status,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::*},
};
use std::time::{Duration, Instant};

pub(in crate::player::inapi) static SOURCES: [Source<Policy>; 2] = [Source::new(), Source::new()];

pub(in crate::player::inapi) fn source(slot: u8) -> Result<&'static Source<Policy>> {
    if !sdl::pointer::ready() {
        return Err(Error::Unavailable);
    }
    SOURCES.get(usize::from(slot)).ok_or(Error::Invalid)
}
pub(in crate::player) fn requested() -> bool {
    SOURCES.iter().any(Source::requested)
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::player::inapi) struct Snapshot {
    row: PadState,
    pages: u64,
    changes: u64,
    window: u64,
    epoch: u64,
}

pub(in crate::player) struct Connection {
    owner: Box<str>,
    pub retired: AtomicBool,
}
pub(in crate::player) struct Command {
    pub state: PadState,
    pub action: PadAction,
    pub connection: Arc<Connection>,
    pub window: u64,
    started: Instant,
    release: AtomicBool,
    pub held: AtomicBool,
}
impl Command {
    fn new(state: PadState, action: PadAction, connection: Arc<Connection>, window: u64) -> Self {
        Self {
            state,
            action,
            connection,
            window,
            started: Instant::now(),
            release: AtomicBool::new(false),
            held: AtomicBool::new(false),
        }
    }
    pub fn releasing(&self) -> bool {
        self.release.load(Acquire)
            || self.connection.retired.load(Acquire)
            || self.started.elapsed() >= Duration::from_secs(30)
    }
    pub(in crate::player) fn cancel(&self) {
        self.release.store(true, Release);
    }
    pub fn sample(&self) -> PadSample {
        match self.action {
            PadAction::Set(s) => s,
            PadAction::Tap(b) => PadSample {
                buttons: b.mask(),
                ..Default::default()
            },
            _ => PadSample::default(),
        }
    }
}

#[derive(Default)]
pub(in crate::player::inapi) struct Policy {
    connection: Option<Arc<Connection>>,
    last: Option<Snapshot>,
    active: Option<(u64, Arc<Command>)>,
}
impl Policy {
    fn command(&self, owner: &str, state: PadState, action: PadAction) -> Result<Command> {
        // Reject a replaced device before considering its new owner.
        // Book::submit separately checks the caller's delivered revision.
        let target = self.last.ok_or(Error::Stale)?;
        if target.row.device != state.device || target.row.world != state.world {
            return Err(Error::Stale);
        }
        Ok(Command::new(
            state,
            action,
            self.lease(owner, action)?,
            target.window,
        ))
    }
    fn lease(&self, owner: &str, action: PadAction) -> Result<Arc<Connection>> {
        match (
            self.connection
                .as_ref()
                .filter(|c| !c.retired.load(Acquire)),
            action,
        ) {
            (None, PadAction::Connect) => Ok(Arc::new(Connection {
                owner: owner.into(),
                retired: AtomicBool::new(false),
            })),
            (Some(c), _) if c.owner.as_ref() != owner => Err(Error::Busy),
            (Some(_), PadAction::Connect) => Err(Error::Busy),
            (Some(c), _) => Ok(c.clone()),
            _ => Err(Error::Stale),
        }
    }
    fn own(&self, owner: &str, ticket: u64) -> Option<&Command> {
        let (id, command) = self.active.as_ref()?;
        (*id == ticket && command.connection.owner.as_ref() == owner).then_some(command)
    }
}

impl Page for Policy {
    type Target = u8;
    type Snapshot = Snapshot;
    type State = PadState;
    type Action = Arc<Command>;
    type Status = UiDispatch;
    const NEEDS_WORLD: bool = false;
    const PENDING: UiDispatch = UiDispatch::Pending;
    const UNKNOWN: UiDispatch = UiDispatch::Unknown;
    const DISPATCHED: UiDispatch = UiDispatch::Dispatched;
    fn rejected(e: Error) -> UiDispatch {
        UiDispatch::Rejected(e)
    }
    fn sample(ui: &Ui, slot: u8) -> Result<Option<Snapshot>> {
        let Some(window) = sdl::keyboard() else {
            return Ok(None);
        };
        let world = scope()?.world;
        if world == 0 {
            super::action::menu_phase(ui)?;
        } else {
            super::action::gameplay_phase(ui)?;
        }
        let Some((device, epoch)) = public::observe(slot)? else {
            return Ok(None);
        };
        let pages = identity::collection(ui)?;
        let changes = identity::changes();
        let (local, layout) = recipient(ui, world, device.joystick)?;
        if identity::changes() != changes || public::observe(slot)? != Some((device, epoch)) {
            return Ok(None);
        }
        let p = device.sample;
        Ok(Some(Snapshot {
            window,
            pages,
            changes,
            epoch,
            row: PadState {
                session: reaction::session()?,
                world,
                device: device.id,
                revision: 0,
                slot,
                local,
                layout,
                opened: device.opened.into(),
                buttons: p.buttons,
                left_x: p.left_x,
                left_y: p.left_y,
                right_x: p.right_x,
                right_y: p.right_y,
                left_trigger: p.left_trigger,
                right_trigger: p.right_trigger,
            },
        }))
    }
    fn state(s: &Snapshot, world: u64, revision: u64) -> Result<PadState> {
        if s.row.world != world {
            return Err(Error::Stale);
        }
        Ok(PadState { revision, ..s.row })
    }
    fn revision(s: &PadState) -> u64 {
        s.revision
    }
    fn requested(c: &Arc<Command>) -> u64 {
        c.state.revision
    }
    fn check(&self, row: &PadState, c: &Arc<Command>) -> Result<()> {
        if *row != c.state || c.releasing() || c.started.elapsed() >= Duration::from_secs(2) {
            return Err(Error::Stale);
        }
        if self
            .active
            .as_ref()
            .is_some_and(|(_, a)| matches!(a.action, PadAction::Tap(_)) && a.held.load(Acquire))
        {
            return Err(Error::Busy);
        }
        Ok(())
    }
    fn consume(&mut self, _: &PadState, c: &Arc<Command>, _: &str, id: u64) {
        self.connection = Some(c.connection.clone());
        self.active = Some((id, c.clone()));
    }
    fn active(&self) -> bool {
        // Keep sampling even without a reader. The renderer sets held
        // only after the last event has crossed the consuming poll.
        self.active
            .as_ref()
            .is_some_and(|(_, c)| c.sample() != PadSample::default() && !c.releasing())
    }
    fn observed(&mut self, next: Option<&Snapshot>) {
        if let Some((_, c)) = &self.active
            && c.held.load(Acquire)
        {
            let valid = self.last.zip(next.copied()).is_some_and(|(prev, now)| {
                prev.pages == now.pages
                    && prev.changes == now.changes
                    && c.window == now.window
                    && c.state.world == now.row.world
                    && c.state.device == now.row.device
                    && now.row.opened == 1
                    && c.state.local == now.row.local
                    && c.state.layout == now.row.layout
            });
            if !valid
                || matches!(c.action, PadAction::Tap(_))
                    && next.is_some_and(|s| s.row.sample() == c.sample())
            {
                c.cancel();
            }
        }
        self.last = next.copied();
    }
    fn reset(&mut self, _: bool) {
        if let Some((_, c)) = self.active.take() {
            c.cancel()
        }
        self.last = None;
    }
    fn connection_owner(&self) -> Option<&str> {
        self.connection.as_ref().map(|c| c.owner.as_ref())
    }
    fn retire(&mut self, owner: &str) {
        if let Some(c) = &self.connection
            && c.owner.as_ref() == owner
        {
            c.retired.store(true, Release);
            self.reset(true);
        }
    }
    fn input_epochs() -> Option<[u64; 2]> {
        Some([identity::changes(), sdl::input_epoch()])
    }
    fn dispatch(_: &Ui, _: &Snapshot, _: Arc<Command>) -> Result<()> {
        Err(Error::Unavailable)
    }
}

pub(in crate::player::inapi) fn read(owner: &str, slot: u8) -> Result<PadState> {
    source(slot)?.access(owner, |b| {
        b.bind(slot)?;
        b.read(owner)?.as_deref().copied().ok_or(Error::Unavailable)
    })
}
pub(in crate::player::inapi) fn watch(owner: &str, slot: u8) -> Result<PadWatch> {
    source(slot)?.access(owner, |b| {
        b.bind(slot)?;
        PadWatch::from_source(slot, b.watch(owner)?)
    })
}
pub(in crate::player::inapi) fn next(owner: &str, w: PadWatch) -> Result<PadState> {
    source(w.slot)?
        .next(owner, w.source_id().ok_or(Error::Invalid)?)?
        .ok_or(Error::Unavailable)
}
pub(in crate::player::inapi) fn stop(owner: &str, w: PadWatch) -> Result<PadWatch> {
    source(w.slot)?.stop(owner, w.source_id().ok_or(Error::Invalid)?)?;
    Ok(w)
}
pub(in crate::player::inapi) fn submit(owner: &str, r: PadRequest) -> Result<PadTicket> {
    let (state, action) = r.parse().ok_or(Error::Invalid)?;
    source(state.slot)?.access(owner, |b| {
        let command = b.policy.command(owner, state, action)?;
        let id = b.submit(owner, Arc::new(command))?;
        PadTicket::from_source(state.slot, id)
    })
}
pub(in crate::player::inapi) fn cancel(owner: &str, t: PadTicket) -> Result<PadTicket> {
    let id = t.source_id().ok_or(Error::Invalid)?;
    source(t.slot)?.access(owner, |b| {
        if let Some(c) = b.policy.own(owner, id)
            && c.held.load(Acquire)
        {
            c.cancel()
        } else {
            b.cancel(owner, id)?;
        }
        Ok(t)
    })
}
pub(in crate::player::inapi) fn status(owner: &str, t: PadTicket) -> Vec<u8> {
    let result = source(t.slot).and_then(|s| {
        s.access(owner, |b| {
            let id = t.source_id().ok_or(Error::Invalid)?;
            let status = b.status(owner, id)?;
            let held = b
                .policy
                .own(owner, id)
                .is_some_and(|c| matches!(c.action, PadAction::Set(_)) && c.held.load(Acquire));
            Ok((status, held))
        })
    });
    match result {
        Ok((UiDispatch::Pending, true)) => vec![0, 4, 0],
        other => encode_trade_status(other.map(|(v, _)| v)),
    }
}
pub(in crate::player) fn take(
    slot: u8,
    ready: impl FnOnce(&Command) -> Result<()>,
) -> Option<(Arc<Command>, super::focus::Receipt)> {
    let work = source(slot).ok()?.input(|a| ready(a))?;
    Some((work.action, work.receipt))
}
mod recipient;
use recipient::recipient;

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::PadButton;
    const OWNER: &str = "native:one/pad:7";

    fn attached() -> (Policy, Snapshot) {
        let mut policy = Policy::default();
        policy.connection = Some(policy.lease(OWNER, PadAction::Connect).unwrap());
        let snapshot = Snapshot {
            pages: 13,
            changes: 21,
            window: 31,
            epoch: 2,
            row: PadState {
                session: 9,
                world: 12,
                device: 6,
                revision: 7,
                slot: 1,
                local: 37,
                layout: 2,
                opened: 1,
                buttons: 0,
                left_x: 0,
                left_y: 0,
                right_x: 0,
                right_y: 0,
                left_trigger: 0,
                right_trigger: 0,
            },
        };
        policy.observed(Some(&snapshot));
        (policy, snapshot)
    }
    fn command(policy: &mut Policy, s: &Snapshot, a: PadAction) -> Arc<Command> {
        let c = Arc::new(Command::new(
            s.row,
            a,
            policy.lease(OWNER, a).unwrap(),
            s.window,
        ));
        policy.check(&s.row, &c).unwrap();
        policy.consume(&s.row, &c, OWNER, 11);
        c
    }
    #[test]
    fn stale_connection_does_not_identify_the_new_owner() {
        let (p, s) = attached();
        let other = "native:two/pad:4";
        let old = PadState { device: 5, ..s.row };
        assert!(matches!(
            p.command(other, old, PadAction::Disconnect),
            Err(Error::Stale)
        ));
        assert!(matches!(
            p.command(other, s.row, PadAction::Disconnect),
            Err(Error::Busy)
        ));
    }
    #[test]
    fn tap_stays_armed_without_a_reader_until_its_down_sample() {
        let (mut policy, mut s) = attached();
        let c = command(&mut policy, &s, PadAction::Tap(PadButton::RightShoulder));
        assert!(policy.active());
        policy.observed(Some(&s));
        assert!(!c.releasing());
        c.held.store(true, Release);
        s.row.buttons = PadButton::RightShoulder.mask();
        policy.observed(Some(&s));
        assert!(c.releasing());
        assert!(!policy.active());
    }
    #[test]
    fn a_window_tree_mode_or_local_change_releases_only_this_device() {
        let (_, s) = attached();
        for changed in [
            None,
            Some(Snapshot { changes: 22, ..s }),
            Some(Snapshot { window: 32, ..s }),
            Some(Snapshot {
                row: PadState { local: 6, ..s.row },
                ..s
            }),
            Some(Snapshot {
                row: PadState { layout: 1, ..s.row },
                ..s
            }),
            Some(Snapshot {
                row: PadState { opened: 0, ..s.row },
                ..s
            }),
            Some(Snapshot {
                row: PadState { world: 13, ..s.row },
                ..s
            }),
        ] {
            let (mut policy, _) = attached();
            let c = command(
                &mut policy,
                &s,
                PadAction::Set(PadSample {
                    left_x: 16000,
                    ..Default::default()
                }),
            );
            c.held.store(true, Release);
            assert_eq!(
                policy.check(&PadState { local: 1, ..s.row }, &c),
                Err(Error::Stale)
            );
            policy.observed(Some(&s));
            assert!(!c.releasing());
            policy.observed(changed.as_ref());
            assert!(c.releasing());
            assert!(!c.connection.retired.load(Acquire));
        }
    }
    #[test]
    fn retire_the_exact_generation_even_if_the_world_already_changed() {
        let (mut policy, s) = attached();
        let c = command(
            &mut policy,
            &s,
            PadAction::Set(PadSample {
                right_trigger: 30000,
                ..Default::default()
            }),
        );
        let other = "native:one/pad:8";
        assert!(policy.own(other, 11).is_none());
        assert!(policy.own(OWNER, 12).is_none());
        assert!(matches!(
            policy.lease(other, PadAction::Disconnect),
            Err(Error::Busy)
        ));
        policy.retire(other);
        assert!(!c.releasing());
        policy.reset(false);
        assert!(c.releasing());
        assert!(policy.lease(OWNER, PadAction::Disconnect).is_ok());
        policy.retire(OWNER);
        assert!(c.connection.retired.load(Acquire));
        assert!(matches!(
            policy.lease(OWNER, PadAction::Disconnect),
            Err(Error::Stale)
        ));
        assert!(policy.lease(other, PadAction::Connect).is_ok());
    }
}
