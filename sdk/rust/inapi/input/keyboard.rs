use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::{
    INAPI_KEYBOARD_CANCEL, INAPI_KEYBOARD_NEXT, INAPI_KEYBOARD_STATUS, INAPI_KEYBOARD_STOP,
    INAPI_KEYBOARD_SUBMIT, INAPI_KEYBOARD_WATCH,
};

macro_rules! positions {
    ($($name:ident = $usage:literal),+ $(,)?) => {
        /// Physical keyboard positions (USB usage page 7, US key names).
        /// Includes letters, digits, punctuation, navigation, F1 through F24,
        /// keypad positions and left and right modifiers. Lock keys, system
        /// controls and consumer controls are outside this set.
        /// The game resolves the current layout and bindings. For printable
        /// text use [Input::text] instead of synthesizing a sequence of keys.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u16)]
        pub enum Key { $($name = $usage),+ }

        impl Key {
            #[doc(hidden)]
            pub fn named(name: &str) -> Option<Self> {
                match name {
                    $(stringify!($name) => Some(Self::$name),)+
                    _ => None,
                }
            }

            /// Resolve a supported keyboard usage. The game's current
            /// keyboard map must also supply a code for this position.
            pub const fn from_position(position: u16) -> Option<Self> {
                match position {
                    $($usage => Some(Self::$name),)+
                    _ => None,
                }
            }
        }
    }
}

positions! {
    A = 4, B = 5, C = 6, D = 7, E = 8, F = 9, G = 10, H = 11, I = 12,
    J = 13, K = 14, L = 15, M = 16, N = 17, O = 18, P = 19, Q = 20,
    R = 21, S = 22, T = 23, U = 24, V = 25, W = 26, X = 27, Y = 28, Z = 29,
    Digit1 = 30, Digit2 = 31, Digit3 = 32, Digit4 = 33, Digit5 = 34,
    Digit6 = 35, Digit7 = 36, Digit8 = 37, Digit9 = 38, Digit0 = 39,
    Return = 40, Escape = 41, Backspace = 42, Tab = 43, Space = 44,
    Minus = 45, Equals = 46, LeftBracket = 47, RightBracket = 48,
    Backslash = 49, Semicolon = 51, Apostrophe = 52,
    Grave = 53, Comma = 54, Period = 55, Slash = 56,
    F1 = 58, F2 = 59, F3 = 60, F4 = 61, F5 = 62, F6 = 63,
    F7 = 64, F8 = 65, F9 = 66, F10 = 67, F11 = 68, F12 = 69,
    Pause = 72, Insert = 73, Home = 74, PageUp = 75, Delete = 76,
    End = 77, PageDown = 78, Right = 79, Left = 80, Down = 81, Up = 82,
    KeypadDivide = 84, KeypadMultiply = 85, KeypadMinus = 86,
    KeypadPlus = 87, KeypadEnter = 88, Keypad1 = 89, Keypad2 = 90,
    Keypad3 = 91, Keypad4 = 92, Keypad5 = 93, Keypad6 = 94, Keypad7 = 95,
    Keypad8 = 96, Keypad9 = 97, Keypad0 = 98, KeypadPeriod = 99,
    F13 = 104, F14 = 105, F15 = 106, F16 = 107, F17 = 108, F18 = 109,
    F19 = 110, F20 = 111, F21 = 112, F22 = 113, F23 = 114, F24 = 115,
    LeftCtrl = 224, LeftShift = 225, LeftAlt = 226, LeftGui = 227,
    RightCtrl = 228, RightShift = 229, RightAlt = 230, RightGui = 231,
}
impl Key {
    /// Left and right Ctrl, Shift, Alt and GUI are independent modifiers.
    pub const fn is_modifier(self) -> bool {
        matches!(self as u16, 224..=231)
    }
}

crate::__gatekit_record! {
    #[doc(hidden)]
    KeyboardRequest { expected:[u8;KeyboardState::SIZE], scan:u8, hold:u8, modifiers:[u8;8] }
}
impl KeyboardRequest {
    #[doc(hidden)]
    pub fn new(
        state: KeyboardState,
        modifiers: &[Key],
        key: Key,
        hold: bool,
    ) -> Result<Self, Error> {
        state.recipient()?;
        let mut expected = [0; KeyboardState::SIZE];
        state.encode(&mut expected).ok_or(Error::Invalid)?;
        let mut request = Self {
            expected,
            scan: key as u8,
            hold: hold.into(),
            modifiers: [0; 8],
        };
        if modifiers.len() > request.modifiers.len() {
            return Err(Error::Invalid);
        }
        for (slot, &modifier) in request.modifiers.iter_mut().zip(modifiers) {
            *slot = modifier as u8;
        }
        request.parse().ok_or(Error::Invalid)?;
        Ok(request)
    }

    #[doc(hidden)]
    pub fn parse(self) -> Option<(KeyboardState, Vec<Key>, bool)> {
        let state = KeyboardState::decode(&self.expected)?;
        let key = Key::from_position(self.scan.into())?;
        if !state.valid() || self.hold > 1 || key.is_modifier() && self.modifiers[0] != 0 {
            return None;
        }
        let mut keys = Vec::with_capacity(self.modifiers.len() + 1);
        for (index, scan) in self.modifiers.into_iter().enumerate() {
            if scan == 0 {
                continue;
            }
            let modifier = Key::from_position(scan.into())?;
            if index != keys.len() || !modifier.is_modifier() || keys.contains(&modifier) {
                return None;
            }
            keys.push(modifier);
        }
        keys.push(key);
        Some((state, keys, self.hold == 1))
    }
}
crate::__gatekit_record! {
    #[doc(hidden)]
    KeyboardText { expected:[u8;FocusRow::SIZE], length:u8, bytes:[u8;128] }
}
impl KeyboardText {
    #[doc(hidden)]
    pub fn new(row: UiFocus, text: &str) -> Result<Self, Error> {
        if !row.focused {
            return Err(Error::Unavailable);
        }
        if text.is_empty() || text.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; 128];
        bytes
            .get_mut(..text.len())
            .ok_or(Error::Capacity)?
            .copy_from_slice(text.as_bytes());
        Ok(Self {
            expected: FocusRow::expected(row)?,
            length: text.len() as u8,
            bytes,
        })
    }
    #[doc(hidden)]
    pub fn parse(&self) -> Option<(UiFocus, &str)> {
        let row = FocusRow::decode(&self.expected)?.focus()?;
        let text = std::str::from_utf8(self.bytes.get(..self.length as usize)?).ok()?;
        (Self::new(row, text).ok()? == *self).then_some((row, text))
    }
}
handle!(
    KeyboardWatch,
    "One keyboard observation stream in the current world or menu."
);
handle!(KeyTicket, "An owner-scoped ticket for one keyboard action.");
#[cfg(not(target_arch = "wasm32"))]
impl Input {
    /// Commit up to 128 UTF-8 bytes of printable text to the exact world
    /// text box observed by [Ui::focus]. Use [Ui::input_status] and
    /// [Ui::cancel_input] for this ticket. Verify the resulting field with
    /// [Ui::read]. A partial write is unknown and must never be replayed.
    pub fn text(self, focus: UiFocus, text: &str) -> Result<UiInputTicket, Error> {
        let mut bytes = [0; KeyboardText::SIZE];
        KeyboardText::new(focus, text)?
            .encode(&mut bytes)
            .ok_or(Error::Invalid)?;
        submit(self.0, crate::INAPI_KEYBOARD_TEXT, &bytes)
    }
    /// Observe the initial recipient and changes, including virtual key edges.
    /// Intermediate changes between UI samples can merge.
    pub fn watch(self) -> Result<KeyboardWatch, Error> {
        read(self.0, INAPI_KEYBOARD_WATCH, &[])
    }
    /// Busy means no sample yet. On Changed stop and obtain a new baseline.
    pub fn next(self, watch: KeyboardWatch) -> Result<KeyboardState, Error> {
        read(self.0, INAPI_KEYBOARD_NEXT, &watch.bytes()?)
    }
    /// Release the subscription. Active keys have their own lifetime.
    pub fn stop(self, watch: KeyboardWatch) -> Result<(), Error> {
        watch.release(self.0, INAPI_KEYBOARD_STOP)
    }
    /// Press distinct modifiers in caller order, then the main key.
    /// Release in reverse order. With `hold`, keep the whole chord down
    /// under the same lifetime as [Input::hold]. A modifier can be the
    /// main key only with an empty modifier list.
    /// The host rejects clipboard shortcuts (Ctrl or GUI with C, V, X or
    /// Insert, and Shift with Insert or Delete), including translated keys.
    pub fn chord(
        self,
        state: KeyboardState,
        modifiers: &[Key],
        key: Key,
        hold: bool,
    ) -> Result<KeyTicket, Error> {
        let mut bytes = [0; KeyboardRequest::SIZE];
        KeyboardRequest::new(state, modifiers, key, hold)?
            .encode(&mut bytes)
            .ok_or(Error::Invalid)?;
        submit(self.0, INAPI_KEYBOARD_SUBMIT, &bytes)
    }
    /// Deliver one ordered press and release to the observed recipient.
    pub fn tap(self, state: KeyboardState, key: Key) -> Result<KeyTicket, Error> {
        self.chord(state, &[], key, false)
    }
    /// Press Left Shift and a non-modifier key, releasing in reverse order.
    /// Set hold to keep both down until cancellation or context loss.
    pub fn shifted(self, state: KeyboardState, key: Key, hold: bool) -> Result<KeyTicket, Error> {
        self.chord(state, &[Key::LeftShift], key, hold)
    }
    /// Hold one key until cancellation, loss of authority or the 30 second
    /// safety limit. Expiry cannot establish the gameplay result.
    pub fn hold(self, state: KeyboardState, key: Key) -> Result<KeyTicket, Error> {
        self.chord(state, &[], key, true)
    }
    /// Withdraw a pending press or request release of your held key.
    /// Check status separately. Acknowledgement covers the request only.
    pub fn cancel(self, ticket: KeyTicket) -> Result<(), Error> {
        ticket.release(self.0, INAPI_KEYBOARD_CANCEL)
    }
    /// Observe this package's virtual contribution without reading physical keys.
    pub fn status(self, ticket: KeyTicket) -> Result<KeyStatus, Error> {
        input_status(self.0, INAPI_KEYBOARD_STATUS, ticket.bytes()?)
    }
}
