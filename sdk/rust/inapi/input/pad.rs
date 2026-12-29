use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::{
    INAPI_PAD_CANCEL, INAPI_PAD_NEXT, INAPI_PAD_READ, INAPI_PAD_STATUS, INAPI_PAD_STOP,
    INAPI_PAD_SUBMIT, INAPI_PAD_WATCH,
};

macro_rules! buttons {
    ($($name:ident = $bit:literal),+ $(,)?) => {
        /// Virtual controller positions. Check the current bindings for their game actions.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub enum PadButton { $($name = $bit),+ }

        impl TryFrom<u8> for PadButton {
            type Error = Error;
            fn try_from(bit: u8) -> Result<Self, Error> {
                match bit {
                    $($bit => Ok(Self::$name),)+
                    _ => Err(Error::Invalid),
                }
            }
        }

        impl PadButton {
            const ALL: u32 = 0 $(| Self::$name.mask())+;

            #[doc(hidden)]
            pub fn named(name: &str) -> Option<Self> {
                match name {
                    $(stringify!($name) => Some(Self::$name),)+
                    _ => None,
                }
            }

            /// Combine masks with bitwise OR in [PadSample::buttons].
            pub const fn mask(self) -> u32 {
                1 << self as u8
            }
        }
    }
}

buttons! {
    A = 0, B = 1, X = 2, Y = 3, Back = 4, Guide = 5, Start = 6,
    LeftStick = 7, RightStick = 8, LeftShoulder = 9, RightShoulder = 10,
    DpadUp = 11, DpadDown = 12, DpadLeft = 13, DpadRight = 14, Misc = 15,
    Paddle1 = 16, Paddle2 = 17, Paddle3 = 18, Paddle4 = 19, Touchpad = 20,
}

crate::__gatekit_record! {
    /// Complete virtual input for one controller. Default releases all controls.
    /// Stick axes span −32767 to 32767, positive right and down. Triggers
    /// span 0 (released) to 32767 (fully pressed).
    #[derive(Default, Eq)]
    PadSample {
        /// Union of [PadButton::mask] bits, including the directional pad.
        buttons: u32,
        left_x: i16, left_y: i16, right_x: i16, right_y: i16,
        left_trigger: i16, right_trigger: i16,
    }
}

impl PadSample {
    fn valid(self) -> bool {
        self.buttons & !PadButton::ALL == 0
            && ![self.left_x, self.left_y, self.right_x, self.right_y].contains(&i16::MIN)
            && self.left_trigger >= 0
            && self.right_trigger >= 0
    }
}

crate::__gatekit_record! {
    /// One virtual controller and its observed context. Pass the entire
    /// row back to [Input::send_pad]. No physical input is collected.
    PadState {
        session: u64,
        /// Zero before world entry.
        world: u64,
        /// Opaque connection identity, zero while disconnected.
        device: u64,
        revision: u64,
        /// Virtual slot 0 or 1. A slot does not identify a player.
        slot: u8,
        /// Local player ID, zero if unassigned or unknown.
        local: u32,
        /// Observed layout, 0 unknown, 1 keyboard, 2 controller.
        layout: u8,
        /// 1 when the game has opened the controller. Joining is separate.
        opened: u8,
        buttons: u32,
        left_x: i16, left_y: i16, right_x: i16, right_y: i16,
        left_trigger: i16, right_trigger: i16,
    }
}

impl PadState {
    /// Virtual controls at the observation. Check the UI or world for their effect.
    pub fn sample(self) -> PadSample {
        PadSample {
            buttons: self.buttons,
            left_x: self.left_x,
            left_y: self.left_y,
            right_x: self.right_x,
            right_y: self.right_y,
            left_trigger: self.left_trigger,
            right_trigger: self.right_trigger,
        }
    }

    pub(in crate::inapi) fn for_slot(self, slot: u8) -> Result<Self, Error> {
        (self.slot == slot).then_some(self).ok_or(Error::Stale)
    }
}

impl Reply for PadState {
    fn valid(&self) -> bool {
        self.session != 0
            && self.revision != 0
            && self.slot < 2
            && self.layout <= 2
            && self.opened <= 1
            && (self.world != 0 || self.local == 0)
            && (self.device != 0 || (self.opened == 0 && self.sample() == PadSample::default()))
            && self.sample().valid()
    }
}

/// One operation on the observed slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadAction {
    /// Claim the slot. Observe the new device and wait for the game to open it.
    Connect,
    /// Release this package's controls and retire the connection.
    Disconnect,
    /// Replace the complete sample, including all held controls. Use
    /// `Set(PadSample::default())` to return to neutral. Holds expire
    /// after 30 seconds or on loss of the recipient.
    Set(PadSample),
    /// Starting from neutral, press and release one button in order.
    Tap(PadButton),
}

crate::__gatekit_record! {
    #[doc(hidden)]
    PadRequest { expected: [u8; PadState::SIZE], action: u8, data: [u8; PadSample::SIZE] }
}

impl PadRequest {
    #[doc(hidden)]
    pub fn new(state: PadState, action: PadAction) -> Result<Self, Error> {
        if matches!(action, PadAction::Tap(_))
            && state.valid()
            && state.sample() != PadSample::default()
        {
            return Err(Error::Busy);
        }
        let mut expected = [0; PadState::SIZE];
        state.encode(&mut expected).ok_or(Error::Invalid)?;
        let mut data = [0; PadSample::SIZE];
        let action = match action {
            PadAction::Connect => 1,
            PadAction::Disconnect => 2,
            PadAction::Set(sample) => {
                sample.encode(&mut data).ok_or(Error::Invalid)?;
                3
            }
            PadAction::Tap(button) => {
                data[0] = button as u8;
                4
            }
        };
        let request = Self {
            expected,
            action,
            data,
        };
        request.parse().ok_or(Error::Invalid)?;
        Ok(request)
    }

    #[doc(hidden)]
    pub fn parse(self) -> Option<(PadState, PadAction)> {
        let state = PadState::decode(&self.expected).filter(Reply::valid)?;
        let action = match self.action {
            1 if state.device == 0 && self.data == [0; PadSample::SIZE] => PadAction::Connect,
            2 if state.device != 0 && self.data == [0; PadSample::SIZE] => PadAction::Disconnect,
            3 if state.opened == 1 => {
                let sample = PadSample::decode(&self.data)?;
                sample.valid().then_some(PadAction::Set(sample))?
            }
            4 if state.opened == 1
                && state.sample() == PadSample::default()
                && self.data[1..].iter().all(|&b| b == 0) =>
            {
                PadAction::Tap(PadButton::try_from(self.data[0]).ok()?)
            }
            _ => return None,
        };
        Some((state, action))
    }
}

handle!(
    PadWatch,
    "One virtual slot subscription in this package generation.",
    slot
);
handle!(
    PadTicket,
    "Delivery receipt for one virtual controller request.",
    slot
);

pub(in crate::inapi) fn checked_slot(slot: u8) -> Result<[u8; 1], Error> {
    (slot < 2).then_some([slot]).ok_or(Error::Invalid)
}

#[cfg(not(target_arch = "wasm32"))]
impl Input {
    /// Read slot 0 or 1 independently of any subscription. The game can
    /// run in the background, with `--hidden` or on the `--inactive` desktop.
    pub fn pad(self, slot: u8) -> Result<PadState, Error> {
        read::<PadState>(self.0, INAPI_PAD_READ, &checked_slot(slot)?)?.for_slot(slot)
    }

    /// Subscribe before connecting or sending input. Keep one watch per slot.
    pub fn watch_pad(self, slot: u8) -> Result<PadWatch, Error> {
        let watch: PadWatch = read(self.0, INAPI_PAD_WATCH, &checked_slot(slot)?)?;
        (watch.slot == slot).then_some(watch).ok_or(Error::Stale)
    }

    /// Take the baseline or a change. Yield on Busy. On Changed, stop
    /// the watch and establish a new baseline. Samples can merge transitions.
    pub fn next_pad(self, watch: PadWatch) -> Result<PadState, Error> {
        read::<PadState>(self.0, INAPI_PAD_NEXT, &watch.bytes()?)?.for_slot(watch.slot)
    }

    /// Drop this slot's unread observations. Disconnect separately.
    pub fn stop_pad(self, watch: PadWatch) -> Result<(), Error> {
        watch.release(self.0, INAPI_PAD_STOP)
    }

    /// Submit once against a live observation. Check the ticket and
    /// observe the intended effect independently. Never replay an uncertain action.
    ///
    /// Deflect the left stick on an already open controller that you own.
    /// Use the latest watch observation for the intended device and player.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Error, Input, PadAction, PadSample, PadState, PadTicket};
    /// fn move_right(input: Input, state: PadState) -> Result<PadTicket, Error> {
    ///     if state.opened != 1 || input.pad(state.slot)? != state {
    ///         return Err(Error::Stale);
    ///     }
    ///     input.send_pad(state, PadAction::Set(PadSample {
    ///         left_x: 16384,
    ///         ..PadSample::default()
    ///     }))
    /// }
    /// ```
    pub fn send_pad(self, state: PadState, action: PadAction) -> Result<PadTicket, Error> {
        let mut bytes = [0; PadRequest::SIZE];
        PadRequest::new(state, action)?
            .encode(&mut bytes)
            .ok_or(Error::Invalid)?;
        let ticket: PadTicket = submit(self.0, INAPI_PAD_SUBMIT, &bytes)?;
        (ticket.slot == state.slot)
            .then_some(ticket)
            .ok_or(Error::OutcomeUnknown)
    }

    /// Query delivery of your request. Released does not establish a game effect.
    pub fn pad_status(self, ticket: PadTicket) -> Result<PadStatus, Error> {
        input_status(self.0, INAPI_PAD_STATUS, ticket.bytes()?)
    }

    /// Request cancellation or release of your own held controls. Use
    /// the latest active ticket for the slot, then observe neutral.
    pub fn cancel_pad(self, ticket: PadTicket) -> Result<(), Error> {
        ticket.release(self.0, INAPI_PAD_CANCEL)
    }
}

#[cfg(test)]
mod tests {
    use super::{PadAction::*, *};

    const OPEN: PadState = PadState {
        session: u64::MAX,
        world: 1 << 53,
        device: (1 << 53) + 1,
        revision: (1 << 53) + 2,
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
    };

    #[test]
    fn analog_endpoints_and_chord_preserve_identity_and_wire_order() {
        let state = PadState {
            buttons: PadButton::A.mask() | PadButton::DpadLeft.mask() | PadButton::Touchpad.mask(),
            left_x: -32767,
            left_y: 32767,
            right_x: -1,
            right_y: 1,
            left_trigger: 0,
            right_trigger: 32767,
            ..OPEN
        };
        assert_eq!(decode::<PadState>(&encode(Ok(state))), Ok(state));
        assert_eq!(PadState::SIZE, 55);
        let action = Set(state.sample());
        let request = PadRequest::new(OPEN, action).unwrap();
        let mut bytes = [0; PadRequest::SIZE];
        request.encode(&mut bytes).unwrap();
        assert_eq!(bytes.len(), 72);
        assert_eq!(
            &bytes[55..],
            &[
                3, 1, 32, 16, 0, 1, 128, 255, 127, 255, 255, 1, 0, 0, 0, 255, 127
            ]
        );
        assert_eq!(
            PadRequest::decode(&bytes).unwrap().parse(),
            Some((OPEN, action))
        );
        assert!(PadRequest::decode(&bytes[..71]).is_none());
        let neutral = Set(PadSample::default());
        assert_eq!(PadRequest::new(state, Tap(PadButton::A)), Err(Error::Busy));
        let mut tap = PadRequest::new(OPEN, Tap(PadButton::A)).unwrap();
        state.encode(&mut tap.expected).unwrap();
        assert!(tap.parse().is_none());
        assert_eq!(
            PadRequest::new(state, neutral).unwrap().parse(),
            Some((state, neutral))
        );
    }

    #[test]
    fn invalid_axes_and_button_bits_are_rejected_in_both_directions() {
        for state in [
            PadState {
                left_x: i16::MIN,
                ..OPEN
            },
            PadState {
                left_y: i16::MIN,
                ..OPEN
            },
            PadState {
                right_x: i16::MIN,
                ..OPEN
            },
            PadState {
                right_y: i16::MIN,
                ..OPEN
            },
            PadState {
                left_trigger: -1,
                ..OPEN
            },
            PadState {
                right_trigger: -1,
                ..OPEN
            },
            PadState {
                buttons: 1 << 21,
                ..OPEN
            },
        ] {
            assert!(decode::<PadState>(&encode(Ok(state))).is_err());
            assert_eq!(
                PadRequest::new(OPEN, Set(state.sample())),
                Err(Error::Invalid)
            );
            let mut forged = PadRequest::new(OPEN, Set(PadSample::default())).unwrap();
            state.sample().encode(&mut forged.data).unwrap();
            assert!(forged.parse().is_none());
        }
    }

    #[test]
    fn slots_and_replies_cannot_be_exchanged() {
        let id = u64::MAX;
        for slot in 0..=1 {
            let watch = PadWatch::from_source(slot, id >> 1).unwrap();
            let ticket = PadTicket::from_source(slot, id >> 1).unwrap();
            assert_eq!(watch.source_id(), Some(id >> 1));
            assert_eq!(ticket.source_id(), Some(id >> 1));
            let wire = watch.bytes().unwrap();
            assert_eq!(wire, ticket.bytes().unwrap());
            assert_eq!(wire, [slot, 254 + slot, 255, 255, 255, 255, 255, 255, 255]);
            let swapped = PadTicket {
                slot: slot ^ 1,
                ..ticket
            };
            assert!(swapped.source_id().is_none());
            assert!(decode::<PadTicket>(&encode(Ok(swapped))).is_err());
            assert!(
                PadWatch {
                    slot: slot ^ 1,
                    ..watch
                }
                .bytes()
                .is_err()
            );
            assert_eq!(decode::<PadTicket>(&encode(Ok(ticket))), Ok(ticket));
            assert_eq!(decode::<PadWatch>(&encode(Ok(watch))), Ok(watch));
            let state = PadState { slot, ..OPEN };
            assert_eq!(state.for_slot(slot ^ 1), Err(Error::Stale));
        }
        assert_eq!(checked_slot(2), Err(Error::Invalid));
        assert_eq!(PadTicket::from_source(0, id), Err(Error::Capacity));
        assert_eq!(PadWatch::from_source(1, 0), Err(Error::Invalid));
        assert_eq!(PadWatch::from_source(2, 1), Err(Error::Invalid));
        assert!(PadWatch { slot: 2, id }.bytes().is_err());
        assert!(PadTicket { slot: 1, id: 0 }.bytes().is_err());
        assert_eq!(UiInputTicket { id }.bytes().unwrap(), id.to_le_bytes());
    }

    #[test]
    fn invalid_recipient_cannot_authorize_a_request() {
        for bad in [
            PadState { session: 0, ..OPEN },
            PadState {
                revision: 0,
                ..OPEN
            },
            PadState { world: 0, ..OPEN },
            PadState { device: 0, ..OPEN },
            PadState { slot: 2, ..OPEN },
            PadState { layout: 3, ..OPEN },
            PadState { opened: 2, ..OPEN },
            PadState {
                opened: 0,
                device: 0,
                buttons: 1,
                ..OPEN
            },
        ] {
            assert!(decode::<PadState>(&encode(Ok(bad))).is_err());
            let mut request = PadRequest::new(OPEN, Disconnect).unwrap();
            bad.encode(&mut request.expected).unwrap();
            assert!(request.parse().is_none());
        }
    }

    #[test]
    fn only_open_devices_accept_input_and_unused_data_must_be_zero() {
        let empty = PadState {
            world: 0,
            device: 0,
            local: 0,
            layout: 1,
            opened: 0,
            ..OPEN
        };
        let pending = PadState {
            device: 42,
            ..empty
        };
        for (state, action) in [(empty, Connect), (pending, Disconnect), (OPEN, Disconnect)] {
            let mut request = PadRequest::new(state, action).unwrap();
            assert_eq!(request.parse(), Some((state, action)));
            request.data[0] = 1;
            assert!(request.parse().is_none());
        }
        for (state, action) in [
            (empty, Disconnect),
            (pending, Connect),
            (OPEN, Connect),
            (pending, Tap(PadButton::A)),
            (empty, Set(PadSample::default())),
        ] {
            assert_eq!(PadRequest::new(state, action), Err(Error::Invalid));
        }
        for bit in 0..=20 {
            let button = PadButton::try_from(bit).unwrap();
            assert_eq!(button.mask(), 1 << bit);
            let mut request = PadRequest::new(OPEN, Tap(button)).unwrap();
            assert_eq!(request.parse(), Some((OPEN, Tap(button))));
            request.data[1] = 1;
            assert!(request.parse().is_none());
        }
        let mut request = PadRequest::new(OPEN, Tap(PadButton::A)).unwrap();
        request.data[0] = 21;
        assert!(request.parse().is_none());
        request.action = 5;
        assert!(request.parse().is_none());
    }
}
