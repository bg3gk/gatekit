//! Authorize at the current Noesis recipient, then hand a single request
//! to the renderer. No UI pointer is dereferenced outside the UI callback.
use super::{
    super::{
        reaction,
        ui_watch::{Page, Source},
    },
    Error, Result, Ui, action, identity, scope,
};
use crate::player::virtual_input::sdl;
use gatekit_sdk::inapi::{
    Key, KeyTicket, KeyboardRequest, KeyboardState, UiDispatch, encode_trade_status,
};
use std::{
    mem::transmute,
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering::*},
    },
    time::{Duration, Instant},
};

pub(in crate::player::inapi) static SOURCE: Source<Policy> = Source::new();
static EDGES: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(in crate::player::inapi) fn publish_fixture(world: u64, edges: u64) {
    let mut state = Press::fixture(&[], false).state;
    state.world = world;
    state.local = 1;
    state.surface = [0; 64];
    state.surface[..6].copy_from_slice(b"HotBar");
    state.page = KeyboardState::page_for(world, "HotBar");
    SOURCE
        .access("native:scale/driver:1", |book| {
            book.publish(&Ok(Some(Snapshot {
                state,
                visual: 1,
                pages: 1,
                keyboard: 1,
                instance: 1,
                actor: 1,
                edges,
            })));
            Ok(())
        })
        .unwrap();
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::player::inapi) struct Snapshot {
    pub(super) state: KeyboardState,
    visual: u64,
    pages: u64,
    keyboard: usize,
    instance: usize,
    actor: u64,
    edges: u64,
}

// Only one independent page can receive keyboard input. A HUD behind
// a panel is a fallback, never a competing target or a focus override.
#[derive(Default)]
struct Recipient {
    hud: Option<usize>,
    page: Option<usize>,
}
impl Recipient {
    fn observe(
        &mut self,
        node: usize,
        name: &str,
        world: bool,
        modal: bool,
        focused: bool,
    ) -> Result<()> {
        let slot = if world && name == "HotBar" {
            &mut self.hud
        } else if matches!(
            name,
            "NotificationWidget"
                | "ScreenFade"
                | "CrossplayOverlay"
                | "AlwaysOnTopOverlay"
                | "ModDownloadingWidget"
        ) || world && action::tabs::hud(name)
        {
            return if modal || focused {
                Err(Error::Ambiguous)
            } else {
                Ok(())
            };
        } else {
            &mut self.page
        };
        if slot.replace(node).is_some() {
            return Err(Error::Ambiguous);
        }
        Ok(())
    }
}

pub(super) fn sample(ui: &Ui) -> Result<Snapshot> {
    if !identity::ready() {
        return Err(Error::Unavailable);
    }
    let start = scope()?;
    let world = start.world;
    let device = sdl::keyboard().ok_or(Error::Busy)?;
    let pages = identity::collection(ui)?;
    let changes = identity::changes();
    if world != 0 {
        action::gameplay_phase(ui)?;
    }
    // SAFETY: current locked ContentRoot. Use ck:395-398 only on
    // verified framework elements. Never follow an unvalidated focus pointer.
    unsafe {
        let within: unsafe extern "C" fn(usize) -> u8 = transmute(ui.peer(0x45f6240, 0x45dbe20));
        let get: unsafe extern "C" fn(usize) -> usize = transmute(ui.peer(0x45f7170, 0x45dcd50));
        let focused: unsafe extern "C" fn(usize) -> usize =
            transmute(ui.peer(0x46bc120, 0x46a1d00));
        let own: unsafe extern "C" fn(usize) -> u8 = transmute(ui.peer(0x45f61e0, 0x45dbdc0));
        let mut route = Recipient::default();
        let children = ui.children(ui.root())?;
        if children.len() > 80 {
            return Err(Error::Capacity);
        }
        for child in children {
            let node = ui.framework(child)?.ok_or(Error::Unavailable)?;
            if !ui.visible(node) {
                continue;
            }
            if ui.class_name(node)? != "ls.UIWidget"
                || ui.flag(ui.prop(node, ui.peer(0x62274a8, 0x5f9e218), 1)?, 0)?
            {
                return Err(Error::Unavailable);
            }
            let modal = ui.flag(ui.prop(node, ui.peer(0x62274a0, 0x5f9e210), 1)?, 0)?;
            route.observe(node, &ui.name(node)?, world != 0, modal, within(node) != 0)?;
        }
        let node = route.page.or(route.hud).ok_or(Error::Unavailable)?;
        let name = ui.name(node)?;
        if name.is_empty() || name == "root" || !ui.enabled(node) {
            return Err(Error::Unavailable);
        }
        let mut surface = [0; 64];
        surface
            .get_mut(..name.len())
            .ok_or(Error::Capacity)?
            .copy_from_slice(name.as_bytes());
        let (local, actor, instance) = if world == 0 {
            if name == "MainMenu" && ui.class_name(ui.data_context(node)?)? != "gui::DCMainMenu" {
                return Err(Error::Unavailable);
            }
            (0, 0, action::resume::stack::recipient(ui, node, None)?)
        } else {
            action::resume::keyboard_owner(ui, node, route.page.is_none())?
        };
        let keyboard = get(node);
        if keyboard == 0 {
            return Err(Error::Unavailable);
        }
        let target = focused(keyboard);
        if (within(node) != 0) != (target != 0) {
            return Err(Error::Ambiguous);
        }
        let focus = if target == 0 {
            0
        } else {
            if target != node {
                action::tabs::member(ui, node, target)?;
            }
            if ui.framework(target)? != Some(target)
                || !ui.visible(target)
                || !ui.enabled(target)
                || get(target) != keyboard
                || own(target) == 0
            {
                return Err(Error::Unavailable);
            }
            identity::visual(ui, target, true)?
        };
        let visual = identity::visual(ui, node, true)?;
        if focused(keyboard) != target
            || scope()? != start
            || identity::changes() != changes
            || sdl::keyboard() != Some(device)
        {
            return Err(Error::Changed);
        }
        Ok(Snapshot {
            state: KeyboardState {
                session: reaction::session()?,
                world,
                device,
                local: local.into(),
                page: KeyboardState::page_for(world, &name),
                surface,
                focus,
                revision: 0,
            },
            pages,
            visual,
            keyboard,
            instance,
            actor,
            edges: EDGES.load(Acquire),
        })
    }
}

// The field watch binds to the same state instance as key delivery.
// Check both visual cookies under the lock, including the absence of focus.
pub(super) fn text_target(
    ui: &Ui,
    panel: usize,
    field: usize,
    focused: bool,
    keyboard: usize,
    actor: u64,
) -> Result<usize> {
    let route = sample(ui)?;
    // SAFETY: both elements belong to the current validated action path.
    let (surface, target) = unsafe {
        (
            identity::visual(ui, panel, false)?,
            if focused {
                identity::visual(ui, field, false)?
            } else {
                0
            },
        )
    };
    if route.visual != surface
        || route.state.focus != target
        || route.keyboard != keyboard
        || route.actor != actor
    {
        return Err(Error::Changed);
    }
    Ok(route.instance)
}

const QUEUED: u8 = 0;
const HELD: u8 = 1;
const RELEASE: u8 = 2;
const DONE: u8 = 3;
pub(in crate::player) struct Press {
    pub(in crate::player) keys: Vec<Key>,
    pub(in crate::player) state: KeyboardState,
    hold: bool,
    stage: AtomicU8,
    submitted: Instant,
}
impl Press {
    #[cfg(test)]
    pub(in crate::player) fn fixture(keys: &[Key], hold: bool) -> Arc<Self> {
        let mut surface = [0; 64];
        surface[..8].copy_from_slice(b"MainMenu");
        Arc::new(Self {
            keys: keys.to_vec(),
            state: KeyboardState {
                session: 81,
                world: 0,
                device: 6,
                revision: 4,
                local: 0,
                page: 1,
                surface,
                focus: 0,
            },
            hold,
            stage: AtomicU8::new(QUEUED),
            submitted: Instant::now(),
        })
    }
    pub(in crate::player) fn pending(&self) -> bool {
        self.stage.load(Acquire) == QUEUED && self.submitted.elapsed() < Duration::from_secs(2)
    }
    pub(in crate::player) fn down(&self) -> bool {
        if self
            .stage
            .compare_exchange(
                QUEUED,
                if self.hold { HELD } else { RELEASE },
                AcqRel,
                Acquire,
            )
            .is_err()
        {
            return false;
        }
        EDGES.fetch_add(1, Release);
        true
    }
    pub(in crate::player) fn release(&self) -> bool {
        self.stage.load(Acquire) != HELD || self.submitted.elapsed() >= Duration::from_secs(30)
    }
    pub(in crate::player) fn finish(&self) {
        self.stage.store(DONE, Release);
        EDGES.fetch_add(1, Release);
    }
    fn cancel(&self) {
        let _ = self
            .stage
            .try_update(AcqRel, Acquire, |s| (s < RELEASE).then_some(RELEASE));
    }
}

#[derive(Default)]
pub(in crate::player::inapi) struct Policy {
    latest: Option<Snapshot>,
    active: Option<(Box<str>, u64, Arc<Press>)>,
}
impl Policy {
    fn own(&self, owner: &str, id: u64) -> Option<&Press> {
        let (who, ticket, key) = self.active.as_ref()?;
        (who.as_ref() == owner && *ticket == id).then_some(key)
    }
}
impl Page for Policy {
    type Target = ();
    type Snapshot = Snapshot;
    type State = KeyboardState;
    type Action = Arc<Press>;
    type Status = UiDispatch;
    const NEEDS_WORLD: bool = false;
    const PENDING: UiDispatch = UiDispatch::Pending;
    const UNKNOWN: UiDispatch = UiDispatch::Unknown;
    const DISPATCHED: UiDispatch = UiDispatch::Dispatched;
    fn rejected(error: Error) -> UiDispatch {
        UiDispatch::Rejected(error)
    }
    fn sample(ui: &Ui, (): ()) -> Result<Option<Snapshot>> {
        sample(ui).map(Some)
    }
    fn state(snapshot: &Snapshot, world: u64, revision: u64) -> Result<KeyboardState> {
        if snapshot.state.world != world {
            return Err(Error::Stale);
        }
        Ok(KeyboardState {
            revision,
            ..snapshot.state
        })
    }
    fn revision(s: &KeyboardState) -> u64 {
        s.revision
    }
    fn requested(a: &Arc<Press>) -> u64 {
        a.state.revision
    }
    fn check(&self, s: &KeyboardState, a: &Arc<Press>) -> Result<()> {
        if s != &a.state || a.submitted.elapsed() >= Duration::from_secs(2) {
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
            .is_some_and(|(_, _, p)| p.stage.load(Acquire) != DONE)
    }
    fn consume(&mut self, _: &KeyboardState, a: &Arc<Press>, owner: &str, id: u64) {
        self.active = Some((owner.into(), id, a.clone()));
    }
    fn observed(&mut self, next: Option<&Snapshot>) {
        if let Some((_, _, key)) = &self.active
            && !matches!((self.latest,next),(Some(prev),Some(now)) if (Snapshot {edges:now.edges,..prev})==*now)
        {
            key.cancel()
        }
        self.latest = next.copied();
    }
    fn reset(&mut self, _: bool) {
        if let Some((_, _, p)) = self.active.take() {
            p.cancel()
        }
        self.latest = None;
    }
    fn retire(&mut self, owner: &str) {
        if let Some((who, _, p)) = &self.active
            && who.as_ref() == owner
        {
            p.cancel()
        }
    }
    fn input_epochs() -> Option<[u64; 2]> {
        Some([identity::changes(), sdl::input_epoch()])
    }
    fn dispatch(_: &Ui, _: &Snapshot, _: Arc<Press>) -> Result<()> {
        Err(Error::Unavailable)
    }
}

pub(in crate::player::inapi) fn submit(owner: &str, request: KeyboardRequest) -> Result<KeyTicket> {
    let (state, keys, hold) = request.parse().ok_or(Error::Invalid)?;
    SOURCE
        .submit(
            owner,
            Arc::new(Press {
                state,
                keys,
                hold,
                stage: AtomicU8::new(QUEUED),
                submitted: Instant::now(),
            }),
        )
        .map(|id| KeyTicket { id })
}
pub(in crate::player::inapi) fn cancel(owner: &str, id: u64) -> Result<u64> {
    SOURCE.access(owner, |book| {
        if let Some(p) = book.policy.own(owner, id)
            && p.stage.load(Acquire) < RELEASE
        {
            p.cancel();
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
            .is_some_and(|p| p.stage.load(Acquire) == HELD);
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

pub(in crate::player) fn changes() -> u64 {
    identity::changes()
}

pub(in crate::player) fn take(
    device: Option<u64>,
    ready: impl FnOnce(&[Key]) -> Result<()>,
) -> Option<(Arc<Press>, super::focus::Receipt)> {
    let work = SOURCE.input(|key| {
        if device != Some(key.state.device) {
            return Err(Error::Stale);
        }
        ready(&key.keys)
    })?;
    Some((work.action, work.receipt))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinct_widgets_compete_even_with_identical_names() {
        let mut route = Recipient::default();
        route.observe(1, "HotBar", true, false, false).unwrap();
        route.observe(2, "CustomPanel", true, false, true).unwrap();
        assert_eq!(route.page.or(route.hud), Some(2));
        assert_eq!(
            route.observe(3, "CustomPanel", true, false, false),
            Err(Error::Ambiguous)
        );
        for (modal, focused) in [(true, false), (false, true)] {
            assert_eq!(
                Recipient::default().observe(1, "ScreenFade", false, modal, focused),
                Err(Error::Ambiguous)
            );
        }
    }

    #[test]
    fn focus_and_state_replacement_cancel_a_hold_but_its_own_edges_do_not() {
        for focus_change in [false, true] {
            let key = Press::fixture(&[Key::LeftAlt], true);
            let mut policy = Policy::default();
            let mut snapshot = Snapshot {
                state: key.state,
                visual: 2,
                pages: 3,
                keyboard: 4,
                instance: 5,
                actor: 0,
                edges: 0,
            };
            policy.observed(Some(&snapshot));
            policy.consume(&key.state, &key, "owner", 1);
            assert!(key.down());
            snapshot.edges += 1;
            policy.observed(Some(&snapshot));
            assert!(!key.release());
            if focus_change {
                snapshot.state.focus = 6;
            } else {
                snapshot.instance += 1;
            }
            policy.observed(Some(&snapshot));
            assert!(key.release());
        }
    }

    #[test]
    fn retirement_context_loss_and_expiration_release_only_our_contribution() {
        let mut policy = Policy::default();
        let mut key = Press::fixture(&[Key::Space], true);
        let state = key.state;
        key.down();
        policy.consume(&state, &key, "first", 7);
        assert!(policy.own("second", 7).is_none());
        assert!(policy.own("first", 8).is_none());
        assert_eq!(
            policy.check(&state, &Press::fixture(&[Key::Space], true)),
            Err(Error::Busy)
        );
        policy.retire("second");
        assert!(!key.release());
        policy.retire("first");
        assert!(key.release());
        key.finish();
        assert!(!policy.active());
        key = Press::fixture(&[Key::Space], true);
        key.down();
        policy.consume(&state, &key, "first", 8);
        policy.observed(None);
        assert!(key.release());
        let mut stale = Press::fixture(&[Key::Space], true);
        Arc::get_mut(&mut stale).unwrap().submitted -= Duration::from_secs(31);
        assert_eq!(policy.check(&state, &stale), Err(Error::Stale));
        stale.down();
        assert!(stale.release());
    }

    #[test]
    fn cancellation_before_main_press_survives_late_down_notification() {
        let key = Press::fixture(&[Key::LeftShift, Key::Space], true);
        key.cancel();
        assert!(!key.pending());
        assert!(!key.down());
        assert!(key.release());
    }
}
