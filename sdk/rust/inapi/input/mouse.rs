use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::{
    INAPI_MOUSE_CANCEL, INAPI_MOUSE_NEXT, INAPI_MOUSE_READ, INAPI_MOUSE_STATUS, INAPI_MOUSE_STOP,
    INAPI_MOUSE_SUBMIT, INAPI_MOUSE_WATCH,
};

crate::__gatekit_record! {
    /// The virtual pointer and its current recipient. Keep the whole row for
    /// [Input::send_mouse]. World and local player are zero in the menu.
    /// A new window, a resize or a physical takeover resets the virtual
    /// position to (0, 0). No system pointer coordinates are reported.
    MouseState {
        session: u64, world: u64, device: u64, revision: u64, local: u32,
        /// Zero-padded UTF-8 widget name. See [MouseState::surface_name].
        surface: [u8; 64],
        /// Opaque visual focus identity, or zero if no element has focus.
        focus: u64,
        /// Game window size in logical units, independent of render scale.
        width: u32, height: u32,
        /// Virtual position from the upper left, increasing right and down.
        x: u32, y: u32,
        /// Union of virtual [MouseButton::mask] bits. Use [Input::mouse_status]
        /// with your ticket to determine ownership.
        buttons: u8
    }
}

impl MouseState {
    /// Read the observed widget name. Names alone never authorize input.
    pub fn surface_name(&self) -> Result<&str, Error> {
        crate::inapi::keyboard::surface_name(&self.surface)
    }
}

impl Reply for MouseState {
    fn valid(&self) -> bool {
        self.session != 0
            && self.device != 0
            && self.revision != 0
            && (self.world != 0 || self.local == 0)
            && self.surface_name().is_ok()
            && self.width <= i32::MAX as u32
            && self.height <= i32::MAX as u32
            && self.x < self.width
            && self.y < self.height
            && self.buttons & !0x1f == 0
    }
}

/// Buttons of the in-game virtual pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseButton {
    Left = 1,
    Middle = 2,
    Right = 3,
    X1 = 4,
    X2 = 5,
}
impl MouseButton {
    /// Return this button's bit in [MouseState::buttons].
    pub const fn mask(self) -> u8 {
        1 << (self as u8 - 1)
    }

    fn decode(value: i32) -> Option<Self> {
        match value {
            1 => Some(Self::Left),
            2 => Some(Self::Middle),
            3 => Some(Self::Right),
            4 => Some(Self::X1),
            5 => Some(Self::X2),
            _ => None,
        }
    }
}

/// One step in an ordered [Input::send_mouse] request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    /// Absolute window coordinates. The last point is (width - 1, height - 1).
    Move(u32, u32),
    /// Add a signed delta to the preceding position in the same units.
    Relative(i32, i32),
    /// Press at the current position. End the request here to hold.
    Down(MouseButton),
    /// Release a button pressed earlier in this request.
    Up(MouseButton),
    /// Horizontal and vertical steps, each from -120 to 120. Positive is
    /// right and up respectively. At least one axis must be nonzero.
    Wheel(i32, i32),
    /// Two successive presses and releases at the current position.
    DoubleClick(MouseButton),
}

const MAX_ACTIONS: usize = 16;
const STEP: usize = 9;

impl MouseAction {
    fn write(self, dest: &mut [u8; STEP]) {
        let (kind, a, b) = match self {
            Self::Move(x, y) => (1, x as i32, y as i32),
            Self::Relative(x, y) => (2, x, y),
            Self::Down(button) => (3, button as i32, 0),
            Self::Up(button) => (4, button as i32, 0),
            Self::Wheel(x, y) => (5, x, y),
            Self::DoubleClick(button) => (6, button as i32, 0),
        };
        dest[0] = kind;
        dest[1..5].copy_from_slice(&a.to_le_bytes());
        dest[5..].copy_from_slice(&b.to_le_bytes());
    }

    fn read(src: &[u8; STEP]) -> Option<Self> {
        let a = i32::from_le_bytes(src[1..5].try_into().ok()?);
        let b = i32::from_le_bytes(src[5..].try_into().ok()?);
        Some(match src[0] {
            1 => Self::Move(a.try_into().ok()?, b.try_into().ok()?),
            2 => Self::Relative(a, b),
            3 if b == 0 => Self::Down(MouseButton::decode(a)?),
            4 if b == 0 => Self::Up(MouseButton::decode(a)?),
            5 if a.unsigned_abs() <= 120 && b.unsigned_abs() <= 120 && (a, b) != (0, 0) => {
                Self::Wheel(a, b)
            }
            6 if b == 0 => Self::DoubleClick(MouseButton::decode(a)?),
            _ => return None,
        })
    }
}

crate::__gatekit_record! {
    #[doc(hidden)]
    MouseRequest {
        expected: [u8; MouseState::SIZE], count: u8, steps: [u8; MAX_ACTIONS * STEP]
    }
}

impl MouseRequest {
    #[doc(hidden)]
    pub fn new(state: MouseState, actions: &[MouseAction]) -> Result<Self, Error> {
        if !state.valid() || actions.is_empty() {
            return Err(Error::Invalid);
        }
        if state.buttons != 0 {
            return Err(Error::Busy);
        }
        if actions.len() > MAX_ACTIONS {
            return Err(Error::Capacity);
        }
        let mut request = Self {
            expected: [0; MouseState::SIZE],
            count: actions.len() as u8,
            steps: [0; MAX_ACTIONS * STEP],
        };
        state.encode(&mut request.expected).ok_or(Error::Invalid)?;
        for (action, dest) in actions.iter().zip(request.steps.as_chunks_mut::<STEP>().0) {
            action.write(dest);
        }
        request.parse().ok_or(Error::Invalid)?;
        Ok(request)
    }

    #[doc(hidden)]
    pub fn parse(self) -> Option<(MouseState, Vec<MouseAction>)> {
        let state = MouseState::decode(&self.expected)?;
        let (used, padding) = self
            .steps
            .split_at_checked(usize::from(self.count) * STEP)?;
        if used.is_empty()
            || padding.iter().any(|&b| b != 0)
            || !state.valid()
            || state.buttons != 0
        {
            return None;
        }
        let (mut x, mut y, mut held) = (state.x, state.y, 0u8);
        let mut actions = Vec::with_capacity(usize::from(self.count));
        for step in used.as_chunks::<STEP>().0 {
            let action = MouseAction::read(step)?;
            match action {
                MouseAction::Move(a, b) => (x, y) = (a, b),
                MouseAction::Relative(dx, dy) => {
                    x = x.checked_add_signed(dx)?;
                    y = y.checked_add_signed(dy)?;
                }
                MouseAction::Down(b) if held & b.mask() == 0 => held |= b.mask(),
                MouseAction::Up(b) if held & b.mask() != 0 => held &= !b.mask(),
                MouseAction::DoubleClick(b) if held & b.mask() == 0 => {}
                MouseAction::Wheel(..) => {}
                _ => return None,
            }
            if x >= state.width || y >= state.height {
                return None;
            }
            actions.push(action);
        }
        Some((state, actions))
    }
}

handle!(
    MouseWatch,
    "A virtual mouse subscription for the current menu or world."
);
handle!(
    MouseTicket,
    "One mouse request owned by this package generation."
);

#[cfg(not(target_arch = "wasm32"))]
impl Input {
    /// Read the in-game logical pointer and recipient independently of any
    /// watch. Use one offline keyboard player or the shared menu. The
    /// window can be in the background or parked by Manager. Recheck
    /// its logical size after showing it. Avoid minimizing it.
    pub fn mouse(self) -> Result<MouseState, Error> {
        read(self.0, INAPI_MOUSE_READ, &[])
    }

    /// Subscribe before sending input. UI samples can merge multiple steps.
    pub fn watch_mouse(self) -> Result<MouseWatch, Error> {
        read(self.0, INAPI_MOUSE_WATCH, &[])
    }

    /// Take the initial state or a change. On Busy, yield to the game.
    /// On Changed, stop this watch and obtain a new baseline.
    pub fn next_mouse(self, watch: MouseWatch) -> Result<MouseState, Error> {
        read(self.0, INAPI_MOUSE_NEXT, &watch.bytes()?)
    }

    /// Drop the watch and unread updates. Holds have a separate lifetime.
    pub fn stop_mouse(self, watch: MouseWatch) -> Result<(), Error> {
        watch.release(self.0, INAPI_MOUSE_STOP)
    }

    /// Send 1 to 16 ordered actions to the exact observed recipient.
    /// Start with no buttons down. An unmatched Down holds its button
    /// until cancellation, context loss, retirement or the 30 second limit.
    /// An out-of-window point anywhere in the sequence invalidates it.
    /// After a resize read a fresh state and recompute coordinates.
    /// Never resubmit an action whose outcome is unknown.
    ///
    /// Move to the centre of the observed window once. Pass the latest
    /// sample from [Input::next_mouse] for the intended recipient.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Error, Input, MouseAction, MouseState, MouseTicket};
    /// fn centre(input: Input, state: MouseState) -> Result<MouseTicket, Error> {
    ///     if input.mouse()? != state {
    ///         return Err(Error::Stale);
    ///     }
    ///     input.send_mouse(state, &[MouseAction::Move(state.width / 2, state.height / 2)])
    /// }
    /// ```
    pub fn send_mouse(
        self,
        state: MouseState,
        actions: &[MouseAction],
    ) -> Result<MouseTicket, Error> {
        let mut bytes = [0; MouseRequest::SIZE];
        MouseRequest::new(state, actions)?
            .encode(&mut bytes)
            .ok_or(Error::Invalid)?;
        submit(self.0, INAPI_MOUSE_SUBMIT, &bytes)
    }

    /// Request cancellation or release of your own buttons. Confirm delivery
    /// with [Input::mouse_status] and check the game result separately.
    pub fn cancel_mouse(self, ticket: MouseTicket) -> Result<(), Error> {
        ticket.release(self.0, INAPI_MOUSE_CANCEL)
    }

    /// Check this package's delivery ticket. Released alone cannot confirm
    /// that a widget accepted a click or moved an item.
    pub fn mouse_status(self, ticket: MouseTicket) -> Result<MouseStatus, Error> {
        input_status(self.0, INAPI_MOUSE_STATUS, ticket.bytes()?)
    }
}

#[cfg(test)]
mod tests {
    use super::{MouseAction::*, MouseButton::*, *};

    fn menu() -> MouseState {
        let mut surface = [0; 64];
        surface[..8].copy_from_slice(b"MainMenu");
        MouseState {
            session: u64::MAX,
            world: 0,
            device: 1 << 53,
            revision: (1 << 53) + 1,
            local: 0,
            surface,
            focus: 0,
            width: 3840,
            height: 2160,
            x: 720,
            y: 310,
            buttons: 0,
        }
    }

    #[test]
    fn gesture_keeps_order_window_and_exact_generation() {
        let state = menu();
        let actions = [
            Move(3839, 2159),
            Down(Left),
            Relative(-3839, -2159),
            Up(Left),
            Wheel(-120, 120),
            Wheel(1, 0),
            Wheel(0, -1),
            DoubleClick(Right),
            Down(X2),
        ];
        let request = MouseRequest::new(state, &actions).unwrap();
        let mut bytes = [0; MouseRequest::SIZE];
        request.encode(&mut bytes).unwrap();
        assert_eq!(MouseState::SIZE, 125);
        assert_eq!(bytes.len(), 270);
        assert_eq!(bytes[125], actions.len() as u8);
        assert_eq!(&bytes[162..171], &[5, 136, 255, 255, 255, 120, 0, 0, 0]);
        assert_eq!(
            MouseRequest::decode(&bytes).unwrap().parse(),
            Some((state, actions.to_vec()))
        );
        assert!(MouseRequest::decode(&bytes[..269]).is_none());
        for other in [
            MouseState {
                device: state.device + 1,
                ..state
            },
            MouseState {
                revision: state.revision - 1,
                ..state
            },
            MouseState {
                width: 3841,
                ..state
            },
            MouseState {
                world: 1,
                local: 1,
                focus: u64::MAX,
                ..state
            },
        ] {
            let wire = MouseRequest::new(other, &actions).unwrap();
            assert_ne!(wire.expected, request.expected);
            assert_eq!(wire.parse().unwrap().0, other);
        }
    }

    #[test]
    fn every_point_and_wheel_axis_must_fit_even_if_the_last_step_is_valid() {
        let state = menu();
        for bad in [
            Move(3840, 0),
            Move(0, 2160),
            Move(u32::MAX, 1),
            Relative(3120, 0),
            Relative(0, 1850),
            Relative(-721, 0),
            Relative(0, -311),
            Relative(i32::MAX, i32::MIN),
            Wheel(0, 0),
            Wheel(-121, 1),
            Wheel(1, 121),
            Wheel(i32::MIN, 0),
            Wheel(0, i32::MIN),
        ] {
            assert_eq!(
                MouseRequest::new(state, &[Down(Left), bad, Move(0, 0)]),
                Err(Error::Invalid)
            );
        }
        let resized = MouseState {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            ..state
        };
        assert!(MouseRequest::new(resized, &[Move(0, 0)]).is_ok());
        assert_eq!(
            MouseRequest::new(resized, &[Move(1, 0)]),
            Err(Error::Invalid)
        );
    }

    #[test]
    fn only_release_buttons_pressed_in_this_request() {
        let state = menu();
        for (bit, b) in [Left, Middle, Right, X1, X2].into_iter().enumerate() {
            assert_eq!(b.mask(), 1 << bit);
            let held = MouseState {
                buttons: b.mask(),
                ..state
            };
            assert_eq!(decode::<MouseState>(&encode(Ok(held))), Ok(held));
            assert_eq!(MouseRequest::new(held, &[Up(b)]), Err(Error::Busy));
            let mut request = MouseRequest::new(state, &[Down(b), Up(b)]).unwrap();
            held.encode(&mut request.expected).unwrap();
            assert!(request.parse().is_none());
            for invalid in [
                &[Up(b)][..],
                &[Down(b), Down(b)],
                &[Down(b), DoubleClick(b)],
                &[Down(b), Up(b), Up(b)],
            ] {
                assert_eq!(MouseRequest::new(state, invalid), Err(Error::Invalid));
            }
        }
        assert!(MouseRequest::new(state, &[Down(X1), Down(Middle), Up(X1)]).is_ok());
    }

    #[test]
    fn bounded_wire_rejects_invalid_counts_padding_and_codes() {
        let state = menu();
        assert_eq!(MouseRequest::new(state, &[]), Err(Error::Invalid));
        assert!(MouseRequest::new(state, &[Move(10, 10); 16]).is_ok());
        assert_eq!(
            MouseRequest::new(state, &[Move(10, 10); 17]),
            Err(Error::Capacity)
        );
        let wire = MouseRequest::new(state, &[Down(Left)]).unwrap();
        for count in [0, 2, 17, 255] {
            assert!(MouseRequest { count, ..wire }.parse().is_none());
        }
        for (index, value) in [
            (0, 0),
            (0, 7),
            (1, 0),
            (1, 6),
            (2, 1),
            (5, 1),
            (9, 1),
            (143, 1),
        ] {
            let mut bad = wire;
            bad.steps[index] = value;
            assert!(bad.parse().is_none());
        }
    }

    #[test]
    fn malformed_observations_cannot_authorize_a_gesture() {
        let s = menu();
        let mut padded = s.surface;
        padded[63] = b'X';
        for bad in [
            MouseState { session: 0, ..s },
            MouseState { local: 1, ..s },
            MouseState { device: 0, ..s },
            MouseState { revision: 0, ..s },
            MouseState {
                surface: padded,
                ..s
            },
            MouseState {
                surface: [255; 64],
                ..s
            },
            MouseState {
                surface: [0; 64],
                ..s
            },
            MouseState { buttons: 32, ..s },
            MouseState { width: 0, ..s },
            MouseState {
                height: u32::MAX,
                ..s
            },
            MouseState { x: s.width, ..s },
            MouseState { y: s.height, ..s },
        ] {
            assert!(decode::<MouseState>(&encode(Ok(bad))).is_err());
            let mut wire = MouseRequest::new(s, &[Down(Left)]).unwrap();
            bad.encode(&mut wire.expected).unwrap();
            assert!(wire.parse().is_none());
        }
    }
}
