//! The renderer owns a single ordered gesture. The UI samples only the
//! last committed position. No synthetic event enters SDL's shared queue.
use super::{
    super::events::{Event, PointerStep},
    Sdl,
    keyboard::Route,
    pointer,
};
use crate::player::inapi::ui::{
    focus::Receipt,
    keyboard as recipient,
    mouse::{self as source, Gesture},
};
use gatekit_sdk::inapi::{Error, MouseAction, MouseState, UiDispatch};
use std::{
    cell::Cell,
    collections::VecDeque,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::player) struct Cursor {
    device: u64,
    pub(in crate::player) size: [i32; 2],
    pub(in crate::player) point: [i32; 2],
    pub(in crate::player) buttons: u8,
    pub(in crate::player) edge: u64,
    positioned: bool,
}
static CURSOR: Mutex<Cursor> = Mutex::new(Cursor {
    device: 0,
    size: [0; 2],
    point: [0; 2],
    buttons: 0,
    edge: 0,
    positioned: false,
});

pub(in crate::player) fn cursor(device: u64) -> Result<Option<Cursor>, Error> {
    if !pointer::ready() {
        return Err(Error::Unavailable);
    }
    sample(&CURSOR, device)
}
fn sample(slot: &Mutex<Cursor>, device: u64) -> Result<Option<Cursor>, Error> {
    // Collision with an edge commit is not evidence of recipient loss.
    let c = match slot.try_lock() {
        Ok(c) => *c,
        Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
        Err(_) => return Err(Error::Unavailable),
    };
    (c.device == device && device != 0)
        .then_some(Some(c))
        .ok_or(Error::Busy)
}
thread_local! {
    static ACTIVE:Cell<Option<Delivery>>=const {Cell::new(None)};
    static RESET:Cell<bool>=const {Cell::new(false)};
}
pub(super) fn requested() -> bool {
    source::requested() || occupied()
}
pub(super) fn occupied() -> bool {
    let old = ACTIVE.take();
    let busy = old.is_some();
    ACTIVE.set(old);
    busy
}

pub(in crate::player) fn shutdown() {
    // No consuming poll is guaranteed after Quit. Withdraw the projection
    // and leave any unfinished receipt unknown instead of inventing an up.
    pointer::clear();
    drop(ACTIVE.take());
}

pub(super) fn observe(kind: u32, button: u8) {
    if matches!(kind, 0x300..=0x303 | 0x600..=0x606 | 0x650..=0x656)
        && let Some(mut d) = ACTIVE.take()
    {
        d.abort();
        ACTIVE.set(Some(d));
    }
    if pointer::ready()
        && (matches!(kind, 0x200 | 0x400..=0x403) || kind == 0x300 && pointer::isolated())
    {
        pointer::clear();
        RESET.set(true);
        if let Some(mut d) = ACTIVE.take() {
            if matches!(kind, 0x401 | 0x402) && (1..=5).contains(&button) {
                d.taken |= 1 << (button - 1);
            }
            d.abort();
            ACTIVE.set(Some(d));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Move([i32; 2]),
    Button(u8, bool, u8),
    Wheel(i32, i32),
}
impl Cursor {
    fn matches(&self, s: &MouseState) -> bool {
        self.device == s.device
            && self.size == [s.width as i32, s.height as i32]
            && self.point == [s.x as i32, s.y as i32]
            && self.buttons == s.buttons
    }
    fn steps(self, actions: &[MouseAction]) -> VecDeque<Step> {
        use MouseAction::*;
        let mut steps = VecDeque::new();
        let mut point = self.point;
        // ck:1399 consumes button numbers independently of their XY fields.
        if !self.positioned && !matches!(actions.first(), Some(Move(..) | Relative(..))) {
            steps.push_back(Step::Move(point))
        }
        for &action in actions {
            match action {
                Move(x, y) => point = [x as i32, y as i32],
                // The SDK decoder has checked the full path against this size.
                Relative(x, y) => point = [point[0] + x, point[1] + y],
                Down(b) | Up(b) => {
                    steps.push_back(Step::Button(b as u8, matches!(action, Down(_)), 1));
                    continue;
                }
                DoubleClick(b) => {
                    for n in 1..=2 {
                        for down in [true, false] {
                            steps.push_back(Step::Button(b as u8, down, n))
                        }
                    }
                    continue;
                }
                Wheel(x, y) => {
                    // BG3 selects Y instead of X when both are nonzero.
                    if x != 0 {
                        steps.push_back(Step::Wheel(x, 0))
                    }
                    if y != 0 {
                        steps.push_back(Step::Wheel(0, y))
                    }
                    continue;
                }
            }
            steps.push_back(Step::Move(point));
        }
        steps
    }

    fn apply(&mut self, step: Step) -> PointerStep {
        self.edge = self.edge.wrapping_add(1);
        match step {
            Step::Move(point) => {
                self.positioned = true;
                PointerStep::Motion {
                    previous: std::mem::replace(&mut self.point, point),
                    buttons: self.buttons,
                }
            }
            Step::Button(index, down, clicks) => {
                let mask = 1 << (index - 1);
                if down {
                    self.buttons |= mask
                } else {
                    self.buttons &= !mask
                }
                PointerStep::Button {
                    index,
                    down,
                    clicks,
                }
            }
            Step::Wheel(x, y) => PointerStep::Wheel(x, y),
        }
    }
}

struct Delivery {
    target: Route,
    gesture: Arc<Gesture>,
    receipt: Receipt,
    steps: VecDeque<Step>,
    changes: u64,
    taken: u8,
    aborted: bool,
}
impl Drop for Delivery {
    fn drop(&mut self) {
        self.gesture.finish();
        let _ = self.receipt.set(UiDispatch::Unknown);
    }
}
impl Delivery {
    fn abort(&mut self) {
        if !self.steps.is_empty() {
            let _ = self.receipt.set(UiDispatch::Unknown);
        }
        self.steps.clear();
        self.aborted = true;
    }
}

fn release(c: &mut Cursor, taken: u8, receipt: &Receipt) -> Option<Step> {
    if c.buttons & taken != 0 {
        // A real down transfers the matching release to the user, even
        // when the original SDL event hasn't reached the poll loop yet.
        c.buttons &= !taken;
        pointer::clear();
        RESET.set(true);
        let _ = receipt.set(UiDispatch::Unknown);
    }
    (c.buttons != 0).then(|| Step::Button(8 - c.buttons.leading_zeros() as u8, false, 1))
}

fn same_window(api: &Sdl, target: Route) -> bool {
    unsafe {
        let ptr = (api.window)(target.id);
        ptr as usize == target.window
            && gatekit_session::window::sdl_renderer(ptr).map(|h| h as usize) == Some(target.hwnd)
    }
}

pub(super) fn lost(api: Option<&Sdl>) -> Option<Event> {
    observe(0x200, 0);
    let delivery = ACTIVE.take()?;
    if let Some(api) = api
        && same_window(api, delivery.target)
    {
        let Ok(mut c) = CURSOR.try_lock() else {
            ACTIVE.set(Some(delivery));
            return None;
        };
        return advance(api, &mut c, delivery, false);
    }
    let _ = delivery.receipt.set(UiDispatch::Unknown);
    None
}

pub(super) fn drain(
    api: &Sdl,
    target: Route,
    device: Option<u64>,
    available: impl FnOnce() -> bool,
) -> Option<Event> {
    if !pointer::ready() {
        return None;
    }
    let mut c = CURSOR.try_lock().ok()?;
    if let Some(mut d) = ACTIVE.take() {
        if !same_window(api, d.target) {
            pointer::clear();
            RESET.set(true);
            return None;
        }
        let current = d.target == target
            && device == Some(d.gesture.state.device)
            && recipient::changes() == d.changes
            && crate::player::LIVE.get().is_some_and(|live| {
                live.owns_world(d.gesture.state.world)
                    && live.extension_world() == d.gesture.state.world
            });
        if !current || !available() {
            d.abort()
        }
        return advance(api, &mut c, d, false);
    }
    let device = device?;
    if RESET.replace(false) || c.device != device || c.size != target.size {
        pointer::clear();
        *c = Cursor {
            device,
            size: target.size,
            edge: c.edge.wrapping_add(1),
            ..Cursor::default()
        };
        // Invalidate even a move back to the same coordinates. A queued
        // request can still carry the old UI authorization at this point.
        let _ = source::take(|_| Err(Error::Stale));
        return None;
    }
    let changes = recipient::changes();
    let (gesture, receipt) = source::take(|state| {
        if !c.matches(state) {
            return Err(Error::Stale);
        }
        if !available() {
            return Err(Error::Busy);
        }
        Ok(())
    })?;
    let steps = c.steps(&gesture.steps);
    let d = Delivery {
        target,
        gesture,
        receipt,
        steps,
        changes,
        aborted: false,
        taken: 0,
    };
    advance(api, &mut c, d, true)
}

fn advance(api: &Sdl, c: &mut Cursor, mut d: Delivery, first: bool) -> Option<Event> {
    if d.gesture.releasing() || first && !d.gesture.start() {
        if first {
            let _ = d.receipt.set(UiDispatch::Rejected(Error::Stale));
            c.edge = c.edge.wrapping_add(1);
            return None;
        }
        d.abort()
    }
    let step = if d.aborted {
        release(c, d.taken | api.physical_buttons() as u8, &d.receipt)?
    } else if d.steps.is_empty() || !first && (!pointer::sampled() || !d.gesture.authorized(c.edge))
    {
        ACTIVE.set(Some(d));
        return None;
    } else {
        d.steps.pop_front()?
    };
    let mut next = *c;
    let action = next.apply(step);
    if RESET.get() || !pointer::publish(d.target.window, next.point, next.buttons.into()) {
        pointer::clear();
        RESET.set(true);
        let _ = d.receipt.set(if first {
            UiDispatch::Rejected(Error::Unavailable)
        } else {
            UiDispatch::Unknown
        });
        if !d.aborted {
            d.abort();
            if c.buttons != 0 {
                ACTIVE.set(Some(d))
            }
            return None;
        }
    }
    *c = next;
    let event = Event::pointer(d.target.id, unsafe { (api.ticks)() }, next.point, action);
    if d.steps.is_empty() && next.buttons == 0 {
        let _ = d.receipt.set(UiDispatch::Dispatched);
    } else {
        if !d.aborted && d.steps.is_empty() {
            d.gesture.hold()
        }
        ACTIVE.set(Some(d))
    }
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::{MouseAction::*, MouseButton::*};

    #[test]
    fn physical_takeover_transfers_only_its_own_release() {
        let receipt = Receipt::default();
        let mut cursor = Cursor {
            buttons: Left.mask() | Right.mask() | X2.mask(),
            ..Cursor::default()
        };
        let step = release(&mut cursor, Left.mask() | X2.mask(), &receipt).unwrap();
        assert_eq!(step, Step::Button(3, false, 1));
        assert_eq!(cursor.buttons, Right.mask());
        cursor.apply(step);
        assert_eq!(release(&mut cursor, 0, &receipt), None);
        assert_eq!(receipt.get(), Some(&UiDispatch::Unknown));
        assert!(RESET.replace(false));
    }

    #[test]
    fn cursor_contention_defers_the_sample_without_revoking_a_hold() {
        let value = Cursor {
            device: 4,
            buttons: 1,
            ..Cursor::default()
        };
        let slot = Mutex::new(value);
        let writer = slot.try_lock().unwrap();
        assert_eq!(sample(&slot, 4), Ok(None));
        drop(writer);
        assert_eq!(sample(&slot, 4), Ok(Some(value)));
        assert_eq!(sample(&slot, 5), Err(Error::Busy));
    }

    #[test]
    fn one_gesture_preserves_every_button_mask_delta_and_wheel_axis() {
        let mut c = Cursor::default();
        let mut rows = vec![];
        for step in c.steps(&[
            Move(44, 17),
            Down(Left),
            Down(X2),
            Relative(-44, 9),
            Up(X2),
            Up(Left),
            Wheel(-120, 120),
        ]) {
            let data = c.apply(step);
            let e = Event::pointer(7, 23, c.point, data);
            let word =
                |offset: usize| i32::from_ne_bytes(e.0[offset..offset + 4].try_into().unwrap());
            assert_eq!((word(4), word(8)), (23, 7));
            rows.push((
                word(0),
                c.buttons,
                word(16),
                word(20),
                word(24),
                word(28),
                word(32),
            ));
        }
        assert_eq!(
            rows,
            [
                (0x400, 0, 0, 44, 17, 44, 17),
                (0x401, 1, 0x10101, 44, 17, 0, 0),
                (0x401, 17, 0x10105, 44, 17, 0, 0),
                (0x400, 17, 17, 0, 26, -44, 9),
                (0x402, 1, 0x10005, 0, 26, 0, 0),
                (0x402, 0, 0x10001, 0, 26, 0, 0),
                (0x403, 0, -120, 0, 0, (-120f32).to_bits() as i32, 0),
                (0x403, 0, 0, 120, 0, 0, 120f32.to_bits() as i32),
            ]
        );
    }

    #[test]
    fn initialize_position_before_the_first_button_and_keep_both_clicks() {
        let steps = Cursor::default().steps(&[DoubleClick(Right)]);
        assert_eq!(
            steps,
            [
                Step::Move([0, 0]),
                Step::Button(3, true, 1),
                Step::Button(3, false, 1),
                Step::Button(3, true, 2),
                Step::Button(3, false, 2),
            ]
        );
    }
}
