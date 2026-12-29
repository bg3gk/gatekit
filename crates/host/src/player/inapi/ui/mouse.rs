//! Bind a gesture to the same single-player Noesis recipient as keys.
//! A new step needs a fresh UI observation of the preceding pointer state.
use super::{
    super::ui_watch::{Page, Source},
    Error, Result, Ui, identity, keyboard,
};
use crate::player::virtual_input::sdl::{self, mouse::Cursor};
use gatekit_sdk::inapi::{
    MouseAction, MouseRequest, MouseState, MouseTicket, UiDispatch, encode_trade_status,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering::*},
    },
    time::{Duration, Instant},
};

pub(in crate::player::inapi) static SOURCE: Source<Policy> = Source::new();

#[derive(Clone, Copy, PartialEq)]
pub(in crate::player::inapi) struct Snapshot {
    recipient: keyboard::Snapshot,
    cursor: Cursor,
}

const QUEUED: u8 = 0;
const RUNNING: u8 = 1;
const HELD: u8 = 2;
const RELEASE: u8 = 3;
const DONE: u8 = 4;

pub(in crate::player) struct Gesture {
    pub(in crate::player) state: MouseState,
    pub(in crate::player) steps: Vec<MouseAction>,
    stage: AtomicU8,
    observed: AtomicU64,
    started: Instant,
}

impl Gesture {
    fn new(state: MouseState, steps: Vec<MouseAction>) -> Self {
        Self {
            state,
            steps,
            stage: AtomicU8::new(QUEUED),
            observed: AtomicU64::new(0),
            started: Instant::now(),
        }
    }
    pub(in crate::player) fn releasing(&self) -> bool {
        let stage = self.stage.load(Acquire);
        stage >= RELEASE
            || self.started.elapsed() >= Duration::from_secs(if stage == QUEUED { 2 } else { 30 })
    }
    pub(in crate::player) fn start(&self) -> bool {
        self.stage
            .compare_exchange(QUEUED, RUNNING, AcqRel, Acquire)
            .is_ok()
    }
    pub(in crate::player) fn authorized(&self, edge: u64) -> bool {
        self.observed.load(Acquire) == edge
    }
    pub(in crate::player) fn hold(&self) {
        let _ = self.stage.compare_exchange(RUNNING, HELD, AcqRel, Acquire);
    }
    pub(in crate::player) fn finish(&self) {
        self.stage.store(DONE, Release);
    }
    fn cancel(&self) {
        self.stage.fetch_max(RELEASE, AcqRel);
    }
}

#[derive(Default)]
pub(in crate::player::inapi) struct Policy {
    latest: Option<Snapshot>,
    active: Option<(Box<str>, u64, Arc<Gesture>)>,
}
impl Policy {
    fn own(&self, owner: &str, id: u64) -> Option<&Gesture> {
        let (who, ticket, gesture) = self.active.as_ref()?;
        (who.as_ref() == owner && *ticket == id).then_some(gesture)
    }
}

impl Page for Policy {
    type Target = ();
    type Snapshot = Snapshot;
    type State = MouseState;
    type Action = Arc<Gesture>;
    type Status = UiDispatch;
    const NEEDS_WORLD: bool = false;
    const PENDING: UiDispatch = UiDispatch::Pending;
    const UNKNOWN: UiDispatch = UiDispatch::Unknown;
    const DISPATCHED: UiDispatch = UiDispatch::Dispatched;
    fn rejected(error: Error) -> UiDispatch {
        UiDispatch::Rejected(error)
    }

    fn sample(ui: &Ui, (): ()) -> Result<Option<Snapshot>> {
        let recipient = keyboard::sample(ui)?;
        Ok(
            sdl::mouse::cursor(recipient.state.device)?
                .map(|cursor| Snapshot { recipient, cursor }),
        )
    }
    fn state(snapshot: &Snapshot, world: u64, revision: u64) -> Result<MouseState> {
        let r = snapshot.recipient.state;
        if r.world != world {
            return Err(Error::Stale);
        }
        let c = snapshot.cursor;
        Ok(MouseState {
            session: r.session,
            world,
            device: r.device,
            revision,
            local: r.local,
            surface: r.surface,
            focus: r.focus,
            width: c.size[0] as u32,
            height: c.size[1] as u32,
            x: c.point[0] as u32,
            y: c.point[1] as u32,
            buttons: c.buttons,
        })
    }
    fn revision(s: &MouseState) -> u64 {
        s.revision
    }
    fn requested(a: &Arc<Gesture>) -> u64 {
        a.state.revision
    }
    fn check(&self, s: &MouseState, a: &Arc<Gesture>) -> Result<()> {
        if s != &a.state || a.releasing() {
            return Err(Error::Stale);
        }
        if self.active() {
            return Err(Error::Busy);
        }
        Ok(())
    }
    fn active(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|(_, _, g)| g.stage.load(Acquire) != DONE)
    }
    fn consume(&mut self, _: &MouseState, a: &Arc<Gesture>, owner: &str, id: u64) {
        self.active = Some((owner.into(), id, a.clone()));
    }
    fn observed(&mut self, next: Option<&Snapshot>) {
        if let Some((_, _, g)) = &self.active {
            match (self.latest, next) {
                (Some(prev), Some(now)) if prev.recipient == now.recipient => {
                    g.observed.store(now.cursor.edge, Release);
                }
                _ => g.cancel(),
            }
        }
        self.latest = next.copied();
    }
    fn reset(&mut self, _: bool) {
        if let Some((_, _, g)) = self.active.take() {
            g.cancel()
        }
        self.latest = None;
    }
    fn retire(&mut self, owner: &str) {
        if let Some((who, _, g)) = &self.active
            && who.as_ref() == owner
        {
            g.cancel()
        }
    }
    fn input_epochs() -> Option<[u64; 2]> {
        Some([identity::changes(), sdl::input_epoch()])
    }
    fn dispatch(_: &Ui, _: &Snapshot, _: Arc<Gesture>) -> Result<()> {
        Err(Error::Unavailable)
    }
}

pub(in crate::player::inapi) fn submit(owner: &str, request: MouseRequest) -> Result<MouseTicket> {
    let (state, steps) = request.parse().ok_or(Error::Invalid)?;
    SOURCE
        .submit(owner, Arc::new(Gesture::new(state, steps)))
        .map(|id| MouseTicket { id })
}
pub(in crate::player::inapi) fn cancel(owner: &str, id: u64) -> Result<u64> {
    SOURCE.access(owner, |book| {
        if let Some(g) = book.policy.own(owner, id)
            && g.stage.load(Acquire) < RELEASE
        {
            g.cancel();
            return Ok(id);
        }
        book.cancel(owner, id)
    })
}
pub(in crate::player::inapi) fn status(owner: &str, id: u64) -> Vec<u8> {
    let result = SOURCE.access(owner, |book| {
        let status = book.status(owner, id)?;
        let held = book
            .policy
            .own(owner, id)
            .is_some_and(|g| g.stage.load(Acquire) == HELD);
        Ok((status, held))
    });
    match result {
        Ok((UiDispatch::Pending, true)) => vec![0, 4, 0],
        other => encode_trade_status(other.map(|(v, _)| v)),
    }
}
pub(in crate::player) fn requested() -> bool {
    SOURCE.requested()
}
pub(in crate::player) fn take(
    ready: impl FnOnce(&MouseState) -> Result<()>,
) -> Option<(Arc<Gesture>, super::focus::Receipt)> {
    let work = SOURCE.input(|g| ready(&g.state))?;
    Some((work.action, work.receipt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::MouseButton;

    fn state() -> MouseState {
        let mut surface = [0; 64];
        surface[..8].copy_from_slice(b"MainMenu");
        MouseState {
            session: 7,
            world: 0,
            device: 8,
            revision: 9,
            local: 0,
            surface,
            focus: 0,
            width: 1920,
            height: 1080,
            x: 120,
            y: 25,
            buttons: 0,
        }
    }
    fn press() -> Arc<Gesture> {
        Arc::new(Gesture::new(
            state(),
            vec![MouseAction::Down(MouseButton::Left)],
        ))
    }

    #[test]
    fn same_revision_does_not_authorize_a_changed_target_or_extent() {
        let current = state();
        let policy = Policy::default();
        let action = press();
        assert_eq!(policy.check(&current, &action), Ok(()));
        for changed in [
            MouseState {
                session: 6,
                ..current
            },
            MouseState {
                world: 1,
                local: 1,
                ..current
            },
            MouseState {
                device: 10,
                ..current
            },
            MouseState {
                focus: 1,
                ..current
            },
            MouseState {
                width: 1919,
                ..current
            },
            MouseState {
                height: 900,
                ..current
            },
            MouseState { x: 119, ..current },
            MouseState {
                buttons: 1,
                ..current
            },
        ] {
            assert_eq!(policy.check(&changed, &action), Err(Error::Stale));
        }
    }

    #[test]
    fn retirement_cancels_only_the_original_package_generation() {
        let mut policy = Policy::default();
        let gesture = press();
        policy.consume(&state(), &gesture, "native:mod/test:1", 4);
        assert!(gesture.start());
        gesture.hold();
        assert!(policy.own("native:mod/test:2", 4).is_none());
        assert!(policy.own("native:mod/test:1", 3).is_none());
        assert_eq!(policy.check(&state(), &press()), Err(Error::Busy));
        policy.retire("native:mod/test:2");
        assert!(!gesture.releasing());
        policy.retire("native:mod/test:1");
        assert!(gesture.releasing());
        assert!(policy.active());
        gesture.finish();
        assert!(!policy.active());
    }

    #[test]
    fn context_loss_before_or_during_dispatch_never_rearms_a_late_edge() {
        let mut policy = Policy::default();
        for running in [false, true] {
            let gesture = press();
            policy.consume(&state(), &gesture, "owner", 7);
            if running {
                assert!(gesture.start())
            }
            policy.observed(None);
            assert!(!gesture.start());
            gesture.hold();
            assert!(gesture.releasing());
            gesture.finish();
        }
        let gesture = press();
        policy.consume(&state(), &gesture, "owner", 8);
        assert!(gesture.start());
        gesture.hold();
        policy.reset(false);
        assert!(gesture.releasing());
        assert!(policy.own("owner", 8).is_none());
    }

    #[test]
    fn stale_queue_and_orphaned_hold_expire_without_confirming_delivery() {
        let mut g = press();
        Arc::get_mut(&mut g).unwrap().started -= Duration::from_secs(3);
        assert_eq!(Policy::default().check(&state(), &g), Err(Error::Stale));
        let mut held = press();
        assert!(held.start());
        held.hold();
        Arc::get_mut(&mut held).unwrap().started -= Duration::from_secs(31);
        assert!(held.releasing());
        assert_ne!(held.stage.load(Acquire), DONE);
    }
}
