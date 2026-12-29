//! Local keyboard, mouse and controller input, text box focus and control frames.
#[cfg(all(doc, target_arch = "wasm32"))]
use super::guest::Input;
use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::{
    INAPI_FOCUS_NEXT, INAPI_FOCUS_READ, INAPI_FOCUS_STOP, INAPI_FOCUS_WATCH, INAPI_FRAME_CANCEL,
    INAPI_FRAME_READ, INAPI_FRAME_REQUEST, INAPI_INPUT_CANCEL, INAPI_INPUT_STATUS,
    INAPI_INPUT_SUBMIT,
};

/// One observation of a text box on the active keyboard widget.
/// Compare the full row, including the revision, before acting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiFocus {
    /// Shared visual identity of the observed text box.
    pub key: UiKey,
    pub world: u64,
    /// Local client user ID, distinct from the shared visual's player zero.
    pub player: u32,
    /// Controlled character UUID in canonical byte order.
    pub actor: [u8; 16],
    /// Opaque input session and device identity. Discard on replacement.
    pub session: u64,
    pub device: u64,
    pub revision: u64,
    /// False applies only to this field. It grants no other input authority.
    pub focused: bool,
}

crate::__gatekit_record! {
    #[doc(hidden)]
    FocusRow {
        generation: u64, id: u64, owner: u32, world: u64, player: u32, actor: [u8;16],
        session: u64, device: u64, revision: u64, focused: u8
    }
}

impl From<UiFocus> for FocusRow {
    fn from(row: UiFocus) -> Self {
        Self {
            generation: row.key.generation,
            id: row.key.id,
            owner: row.key.player,
            world: row.world,
            player: row.player,
            actor: row.actor,
            session: row.session,
            device: row.device,
            revision: row.revision,
            focused: u8::from(row.focused),
        }
    }
}

impl Reply for FocusRow {
    fn valid(&self) -> bool {
        self.generation != 0
            && self.id != 0
            && self.owner == 0
            && self.world != 0
            && self.player != 0
            && self.actor != [0; 16]
            && self.session != 0
            && self.device != 0
            && self.revision != 0
            && self.focused <= 1
    }
}

impl FocusRow {
    pub fn focus(self) -> Option<UiFocus> {
        self.valid().then_some(UiFocus {
            key: UiKey {
                generation: self.generation,
                id: self.id,
                player: self.owner,
            },
            world: self.world,
            player: self.player,
            actor: self.actor,
            session: self.session,
            device: self.device,
            revision: self.revision,
            focused: self.focused == 1,
        })
    }

    fn expected(row: UiFocus) -> Result<[u8; Self::SIZE], Error> {
        let row = Self::from(row);
        if !row.valid() {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; Self::SIZE];
        row.encode(&mut bytes).ok_or(Error::Invalid)?;
        Ok(bytes)
    }
}

#[doc(hidden)]
pub fn encode_focus(result: Result<UiFocus, Error>) -> Vec<u8> {
    encode(result.map(FocusRow::from))
}

/// A single virtual action. Host owns both edges of the key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiInput {
    /// Press Escape once on the selected text box.
    Escape,
}

crate::__gatekit_record! {
    #[doc(hidden)]
    UiInputRequest { expected:[u8;FocusRow::SIZE], device:u8, action:u8 }
}

impl UiInputRequest {
    pub fn input(self) -> Option<(UiFocus, UiInput)> {
        let row = FocusRow::decode(&self.expected)?.focus()?;
        (row.focused && (self.device, self.action) == (1, 1)).then_some((row, UiInput::Escape))
    }

    pub(super) fn new(row: UiFocus, action: UiInput) -> Result<Self, Error> {
        let expected = FocusRow::expected(row)?;
        if !row.focused {
            return Err(Error::Unavailable);
        }
        let (device, action) = match action {
            UiInput::Escape => (1, 1),
        };
        Ok(Self {
            expected,
            device,
            action,
        })
    }
}

/// A rectangle in full-resolution swapchain pixels with a top-left origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

const RGB_LIMIT: usize = 32 * 1024;

impl UiRegion {
    fn bytes(self) -> Option<usize> {
        self.x.checked_add(self.width)?;
        self.y.checked_add(self.height)?;
        let bytes = self.width.checked_mul(self.height)?.checked_mul(3)? as usize;
        (1..=RGB_LIMIT).contains(&bytes).then_some(bytes)
    }
}

crate::__gatekit_record! {
    #[doc(hidden)]
    UiFrameRequest {expected:[u8;FocusRow::SIZE],x:u32,y:u32,width:u32,height:u32}
}

impl UiFrameRequest {
    pub fn frame(self) -> Option<(UiFocus, UiRegion)> {
        let row = FocusRow::decode(&self.expected)?.focus()?;
        let region = UiRegion {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        };
        region.bytes()?;
        Some((row, region))
    }
}

crate::__gatekit_record! {
    /// Source and acquisition measurements for one control frame.
    UiFrameInfo {
        /// Matches the request ticket.
        ticket:u64,
        /// Renderer session ID, most significant byte first.
        session:[u8;16],
        /// Swapchain generation and source frame number.
        generation:u64, frame:u64,
        /// Full source dimensions in pixels.
        width:u32, height:u32,
        /// Native source format. Returned pixels always use RGB8.
        format:u32,
        /// 1 for Vulkan, 0 for DX11.
        vulkan:u8,
        /// Performance counter time in 100 ns units.
        qpc_100ns:u64,
        /// Elapsed microseconds for each capture stage.
        submit_us:u64,readback_us:u64,copy_us:u64,
        /// Sampled rectangle in source pixels.
        x:u32,y:u32,region_width:u32,region_height:u32,
    }
}

/// Packed RGB8 in sRGB order, top row first, with no padding.
#[derive(Debug, PartialEq)]
pub struct UiFrame {
    pub info: UiFrameInfo,
    pub pixels: Vec<u8>,
}

impl UiFrame {
    fn valid(&self) -> bool {
        let info = self.info;
        let region = UiRegion {
            x: info.x,
            y: info.y,
            width: info.region_width,
            height: info.region_height,
        };
        info.ticket != 0
            && info.session != [0; 16]
            && info.generation != 0
            && info.frame != 0
            && matches!((info.vulkan, info.format), (1, 44) | (0, 24))
            && info.qpc_100ns != 0
            && region.bytes() == Some(self.pixels.len())
            && region.x + region.width <= info.width
            && region.y + region.height <= info.height
    }
}

/// Maximum wire size for a frame with up to 32 KiB of pixels.
pub const UI_FRAME_MAX_BYTES: usize = 1 + UiFrameInfo::SIZE + RGB_LIMIT;

#[doc(hidden)]
pub fn encode_frame(result: Result<UiFrame, Error>) -> Vec<u8> {
    match result {
        Ok(frame) if frame.valid() => {
            let mut bytes = encode(Ok(frame.info));
            bytes.extend_from_slice(&frame.pixels);
            bytes
        }
        Ok(_) => vec![Error::Unavailable as u8],
        Err(e) => vec![e as u8],
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_frame(ticket: UiFrameTicket, bytes: &[u8]) -> Result<UiFrame, Error> {
    let (header, pixels) = payload(bytes)?
        .split_at_checked(UiFrameInfo::SIZE)
        .ok_or(Error::Unavailable)?;
    let info = UiFrameInfo::decode(header).ok_or(Error::Unavailable)?;
    if info.ticket != ticket.id {
        return Err(Error::Stale);
    }
    let frame = UiFrame {
        info,
        pixels: pixels.to_vec(),
    };
    frame.valid().then_some(frame).ok_or(Error::Unavailable)
}

macro_rules! handle {
    ($name:ident,$description:literal $(,$slot:ident)?) => {
        crate::__gatekit_record! {
            #[doc=$description]
            #[must_use]
            $name{$($slot:u8,)? id:u64}
        }
        impl Reply for $name {
            fn valid(&self) -> bool {
                self.id != 0 $(&& self.id > 1 && self.id & 1 == u64::from(self.$slot))?
            }
        }
        impl $name {
            $(
                // The two independent sources can issue the same serial.
                // Keep the originating slot in the opaque ID as well.
                #[doc(hidden)]
                pub fn from_source($slot: u8, id: u64) -> Result<Self, Error> {
                    let id = id.checked_mul(2).ok_or(Error::Capacity)? | u64::from($slot);
                    let handle = Self { $slot, id };
                    handle.valid().then_some(handle).ok_or(Error::Invalid)
                }
                #[doc(hidden)]
                pub fn source_id(self) -> Option<u64> {
                    self.valid().then_some(self.id >> 1)
                }
            )?
            pub(in crate::inapi) fn bytes(self) -> Result<[u8; Self::SIZE], Error> {
                let mut bytes = [0; Self::SIZE];
                self.encode(&mut bytes).ok_or(Error::Invalid)?;
                self.valid().then_some(bytes).ok_or(Error::Invalid)
            }
            #[cfg(not(target_arch = "wasm32"))]
            fn release(self, client: Client, key: u32) -> Result<(), Error> {
                let echo: Self = read(client, key, &self.bytes()?)?;
                (echo == self).then_some(()).ok_or(Error::Stale)
            }
        }
    };
}
handle!(
    UiFocusWatch,
    "One subscription to a text box in this package generation."
);
handle!(UiInputTicket, "Dispatch receipt for one virtual key press.");
mod keyboard;
pub use keyboard::*;
mod mouse;
pub use mouse::*;
pub(super) mod pad;
pub use pad::*;
#[cfg(not(target_arch = "wasm32"))]
handle!(
    UiFrameTicket,
    "One pending or unread frame. Read or cancel it before requesting another."
);

#[cfg(not(target_arch = "wasm32"))]
fn submit<T: Reply>(client: Client, key: u32, input: &[u8]) -> Result<T, Error> {
    const { assert!(T::LAYOUT.size <= PadTicket::SIZE) }
    let mut bytes = [0; 1 + PadTicket::SIZE];
    let reply = request(client, key, input, &mut bytes[..1 + T::LAYOUT.size])
        .map_err(|_| Error::OutcomeUnknown)?;
    decode_fixed(reply).ok_or(Error::OutcomeUnknown)?
}

/// Delivery of one input request. Verify the effect independently in the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputStatus {
    Pending,
    /// The virtual source is holding keys, buttons or analog controls.
    Held,
    /// Delivery finished with no remaining hold. The game may ignore input.
    Released,
    Rejected(Error),
    /// Some input may have been delivered. Never replay automatically.
    Unknown,
}
pub use self::InputStatus as KeyStatus;
pub use self::InputStatus as MouseStatus;
pub use self::InputStatus as PadStatus;

#[cfg(not(target_arch = "wasm32"))]
fn input_status<const N: usize>(
    client: Client,
    key: u32,
    ticket: [u8; N],
) -> Result<InputStatus, Error> {
    let mut bytes = [0; 3];
    let data = request(client, key, &ticket, &mut bytes)?;
    decode_input_status(data)
}

#[doc(hidden)]
pub fn decode_input_status(data: &[u8]) -> Result<InputStatus, Error> {
    if payload(data)? == [4, 0] {
        return Ok(InputStatus::Held);
    }
    Ok(match UiDispatch::decode(data)? {
        UiDispatch::Pending => InputStatus::Pending,
        UiDispatch::Dispatched => InputStatus::Released,
        UiDispatch::Rejected(e) => InputStatus::Rejected(e),
        UiDispatch::Unknown => InputStatus::Unknown,
    })
}

/// Local keyboard, mouse and controllers. Calls are nonblocking.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Input(pub(in crate::inapi) Client);
#[cfg(not(target_arch = "wasm32"))]
impl Game {
    /// Read and operate local input before or after loading a world.
    pub fn input(self) -> Input {
        Input(self.0)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Ui {
    /// Read focus on a live TextBox or ls.LSTextBox of the active widget.
    /// Requires one offline user in a loaded world. On Busy, collect again
    /// with the same key. Never substitute another key after a Stale reply.
    pub fn focus(&self, key: UiKey) -> Result<UiFocus, Error> {
        let row: FocusRow = read(self.0, INAPI_FOCUS_READ, &ui::input_key(key)?)?;
        row.focus().filter(|row| row.key == key).ok_or(Error::Stale)
    }

    /// Receive an initial sample and changes observed on the UI thread.
    /// Keep one watch per field per package generation. Independent
    /// observations do not change which field receives keyboard input.
    /// Changes between samples can merge. Keep this watch through capture.
    pub fn watch_focus(&self, key: UiKey) -> Result<UiFocusWatch, Error> {
        read(self.0, INAPI_FOCUS_WATCH, &ui::input_key(key)?)
    }

    /// Drain one queued observation. Busy means pending or contention.
    /// On Changed, release the watch and obtain a fresh baseline.
    pub fn next_focus(&self, watch: UiFocusWatch) -> Result<UiFocus, Error> {
        let row: FocusRow = read(self.0, INAPI_FOCUS_NEXT, &watch.bytes()?)?;
        row.focus().ok_or(Error::Unavailable)
    }

    /// Drop the subscription and any unread updates.
    pub fn stop_focus(&self, watch: UiFocusWatch) -> Result<(), Error> {
        watch.release(self.0, INAPI_FOCUS_STOP)
    }

    /// Submit one key press to this game's text box using the complete
    /// observed focus. Never retry an uncertain submission. Confirm the
    /// transition with [Self::next_focus] and an independent [Self::focus].
    pub fn input(&self, expected: UiFocus, action: UiInput) -> Result<UiInputTicket, Error> {
        let input = UiInputRequest::new(expected, action)?;
        let mut bytes = [0; UiInputRequest::SIZE];
        input.encode(&mut bytes).ok_or(Error::Invalid)?;
        submit(self.0, INAPI_INPUT_SUBMIT, &bytes)
    }

    /// Dispatched covers both SDL edges. Verify the UI result separately.
    pub fn input_status(&self, ticket: UiInputTicket) -> Result<UiDispatch, Error> {
        let mut bytes = [0; 3];
        UiDispatch::decode(request(
            self.0,
            INAPI_INPUT_STATUS,
            &ticket.bytes()?,
            &mut bytes,
        )?)
    }

    /// Withdraw pending input. If dispatch has begun, observe the outcome
    /// and do not send the key again.
    pub fn cancel_input(&self, ticket: UiInputTicket) -> Result<(), Error> {
        ticket.release(self.0, INAPI_INPUT_CANCEL)
    }

    /// Request a control frame under an active focus watch. Pass the exact
    /// row last received from the watch or read. Only one request can be
    /// outstanding in the session. The RGB8 region must fit in 32 KiB.
    /// Supported SDR sources are Vulkan format 44 and DXGI format 24.
    /// A missing renderer publisher makes capture unavailable.
    pub fn frame(&self, expected: UiFocus, region: UiRegion) -> Result<UiFrameTicket, Error> {
        region.bytes().ok_or(Error::Invalid)?;
        let input = UiFrameRequest {
            expected: FocusRow::expected(expected)?,
            x: region.x,
            y: region.y,
            width: region.width,
            height: region.height,
        };
        let mut bytes = [0; UiFrameRequest::SIZE];
        input.encode(&mut bytes).ok_or(Error::Invalid)?;
        submit(self.0, INAPI_FRAME_REQUEST, &bytes)
    }

    /// Consume a completed frame. On Busy, collect again with the same
    /// ticket. Collect within 1700 ms of submission, keeping focus revision
    /// and swapchain generation stable. Even an unread result expires.
    /// Compare pixels independently because the game can present
    /// an earlier drawing after the programmatic focus has changed.
    pub fn read_frame(&self, ticket: UiFrameTicket) -> Result<UiFrame, Error> {
        let mut bytes = vec![0; UI_FRAME_MAX_BYTES];
        decode_frame(
            ticket,
            request(self.0, INAPI_FRAME_READ, &ticket.bytes()?, &mut bytes)?,
        )
    }

    /// Release a pending or unread frame.
    pub fn cancel_frame(&self, ticket: UiFrameTicket) -> Result<(), Error> {
        ticket.release(self.0, INAPI_FRAME_CANCEL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELD: UiFocus = UiFocus {
        key: UiKey {
            generation: 1 << 53,
            id: (1 << 53) + 1,
            player: 0,
        },
        world: 9,
        player: 1,
        actor: [0x55; 16],
        session: u64::MAX,
        device: 2,
        revision: (1 << 53) + 3,
        focused: true,
    };

    #[test]
    fn keyboard_positions_match_the_mapped_keyboard_subset() {
        for position in 0..512 {
            let mapped = matches!(position, 4..=49 | 51..=56 | 58..=69 | 72..=82 | 84..=99 | 104..=115 | 224..=231);
            assert_eq!(
                Key::from_position(position).map(|k| k as u16),
                mapped.then_some(position)
            );
        }
    }

    #[test]
    fn keyboard_chords_reject_unknown_keys_and_noncanonical_flags() {
        let mut surface = [0; 64];
        surface[..8].copy_from_slice(b"MainMenu");
        let state = KeyboardState {
            session: 5,
            world: 0,
            device: 7,
            revision: 1,
            local: 0,
            page: 1,
            surface,
            focus: 0,
        };
        let mut expected = [0; KeyboardState::SIZE];
        state.encode(&mut expected).unwrap();
        let request = KeyboardRequest {
            expected,
            scan: Key::Space as u8,
            hold: 1,
            modifiers: [229, 224, 0, 0, 0, 0, 0, 0],
        };
        let mut bytes = [0; KeyboardRequest::SIZE];
        request.encode(&mut bytes).unwrap();
        assert_eq!(
            &bytes[KeyboardState::SIZE..],
            &[44, 1, 229, 224, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            KeyboardRequest::decode(&bytes).unwrap().parse(),
            Some((
                state,
                vec![Key::RightShift, Key::LeftCtrl, Key::Space],
                true
            ))
        );
        for (scan, hold, first, second) in [
            (0, 0, 0, 0),
            (255, 0, 0, 0),
            (225, 0, 224, 0),
            (44, 2, 0, 0),
            (44, 0, 224, 224),
            (44, 0, 0, 225),
            (44, 0, 4, 0),
            (44, 0, 232, 0),
        ] {
            assert!(
                KeyboardRequest {
                    expected,
                    scan,
                    hold,
                    modifiers: [first, second, 0, 0, 0, 0, 0, 0],
                }
                .parse()
                .is_none()
            );
        }
        let all = KeyboardRequest {
            scan: Key::F24 as u8,
            modifiers: [224, 225, 226, 227, 228, 229, 230, 231],
            ..request
        };
        let (_, chord, _) = all.parse().unwrap();
        assert_eq!(chord.len(), 9);
        assert!(chord[..8].iter().all(|key| key.is_modifier()));
        assert_eq!(chord[8], Key::F24);
        for page in [0, 3, 5] {
            assert_eq!(
                KeyboardState { page, ..state }.recipient(),
                Err(Error::Invalid)
            );
        }
    }

    #[test]
    fn text_requires_live_focus_printable_utf8_and_canonical_padding() {
        let text = "Яркая звезда над крепостью";
        let mut wire = KeyboardText::new(FIELD, text).unwrap();
        assert_eq!(wire.parse(), Some((FIELD, text)));
        wire.bytes[127] = 1;
        assert!(wire.parse().is_none());
        wire.bytes[127] = 0;
        wire.length = 1;
        assert!(wire.parse().is_none());
        wire.length = 255;
        assert!(wire.parse().is_none());
        for invalid in ["", "a\0b", "\n", "\u{7f}"] {
            assert_eq!(KeyboardText::new(FIELD, invalid), Err(Error::Invalid));
        }
        assert_eq!(
            KeyboardText::new(FIELD, &"a".repeat(129)),
            Err(Error::Capacity)
        );
        assert_eq!(
            KeyboardText::new(
                UiFocus {
                    focused: false,
                    ..FIELD
                },
                text
            ),
            Err(Error::Unavailable)
        );
    }

    #[test]
    fn keyboard_press_binds_the_exact_focus_and_device() {
        let mut request = UiInputRequest::new(FIELD, UiInput::Escape).unwrap();
        let mut bytes = [0; UiInputRequest::SIZE];
        request.encode(&mut bytes).unwrap();
        assert_eq!(bytes.len(), 75);
        assert_eq!(bytes[..20], ui::input_key(FIELD.key).unwrap());
        assert_eq!(bytes[20..28], FIELD.world.to_le_bytes());
        assert_eq!(bytes[28..32], FIELD.player.to_le_bytes());
        assert_eq!(bytes[32..48], FIELD.actor);
        assert_eq!(bytes[48..56], FIELD.session.to_le_bytes());
        assert_eq!(bytes[56..64], FIELD.device.to_le_bytes());
        assert_eq!(bytes[64..72], FIELD.revision.to_le_bytes());
        assert_eq!(bytes[72..], [1, 1, 1]);
        assert_eq!(
            UiInputRequest::decode(&bytes).unwrap().input(),
            Some((FIELD, UiInput::Escape))
        );
        assert!(UiInputRequest::decode(&bytes[..74]).is_none());
        request.device = 2;
        assert!(request.input().is_none());
        request.device = 1;
        request.action = 0;
        assert!(request.input().is_none());
    }

    #[test]
    fn malformed_or_lost_focus_never_authorizes_input() {
        let idle = UiFocus {
            focused: false,
            ..FIELD
        };
        assert_eq!(
            decode::<FocusRow>(&encode_focus(Ok(idle))).unwrap().focus(),
            Some(idle)
        );
        assert_eq!(
            UiInputRequest::new(idle, UiInput::Escape),
            Err(Error::Unavailable)
        );
        for row in [
            UiFocus {
                session: 0,
                ..FIELD
            },
            UiFocus { device: 0, ..FIELD },
            UiFocus { world: 0, ..FIELD },
            UiFocus { player: 0, ..FIELD },
            UiFocus {
                actor: [0; 16],
                ..FIELD
            },
            UiFocus {
                key: UiKey {
                    player: 1,
                    ..FIELD.key
                },
                ..FIELD
            },
            UiFocus {
                revision: 0,
                ..FIELD
            },
        ] {
            assert_eq!(
                UiInputRequest::new(row, UiInput::Escape),
                Err(Error::Invalid)
            );
            assert!(decode::<FocusRow>(&encode_focus(Ok(row))).is_err());
        }
        let mut request = UiInputRequest::new(FIELD, UiInput::Escape).unwrap();
        for state in [0, 2, u8::MAX] {
            request.expected[72] = state;
            assert_eq!(request.input(), None);
        }
    }

    fn sample() -> UiFrame {
        UiFrame {
            info: UiFrameInfo {
                ticket: u64::MAX,
                session: [1; 16],
                generation: 2,
                frame: (1 << 53) + 5,
                width: 1920,
                height: 1080,
                format: 44,
                vulkan: 1,
                qpc_100ns: u64::MAX,
                submit_us: 1,
                readback_us: 2,
                copy_us: 3,
                x: 1918,
                y: 1079,
                region_width: 2,
                region_height: 1,
            },
            pixels: vec![0, 1, 2, 3, 4, 5],
        }
    }

    #[test]
    fn frame_caps_and_coordinates_prevent_wraparound() {
        let input = UiFrameRequest {
            expected: FocusRow::expected(FIELD).unwrap(),
            x: 0,
            y: 1,
            width: 10922,
            height: 1,
        };
        assert_eq!(UiFrameRequest::SIZE, 89);
        assert_eq!(input.frame().unwrap().1.bytes(), Some(32766));
        for bad in [
            UiFrameRequest {
                width: 10923,
                ..input
            },
            UiFrameRequest { height: 0, ..input },
            UiFrameRequest {
                x: u32::MAX,
                ..input
            },
            UiFrameRequest {
                y: u32::MAX,
                ..input
            },
            UiFrameRequest {
                width: 1 << 31,
                height: 2,
                ..input
            },
            UiFrameRequest {
                width: 1 << 31,
                ..input
            },
        ] {
            assert!(bad.frame().is_none());
        }
    }

    #[test]
    fn frame_delivery_validates_identity_layout_format_and_exact_payload() {
        assert_eq!(UI_FRAME_MAX_BYTES, 32870);
        let ticket = UiFrameTicket { id: u64::MAX };
        let mut frame = sample();
        for (vulkan, format) in [(1, 44), (0, 24)] {
            frame.info.vulkan = vulkan;
            frame.info.format = format;
            let bytes = encode_frame(Ok(sample_with(frame.info)));
            assert_eq!(bytes.len(), 108);
            assert_eq!(bytes[102..], frame.pixels);
            assert_eq!(decode_frame(ticket, &bytes).unwrap(), frame);
            assert_eq!(
                decode_frame(UiFrameTicket { id: 1 }, &bytes),
                Err(Error::Stale)
            );
            for n in 0..bytes.len() {
                assert!(decode_frame(ticket, &bytes[..n]).is_err());
            }
            assert!(decode_frame(ticket, &[&bytes[..], &[1]].concat()).is_err());
        }
        let i = frame.info;
        for bad in [
            UiFrameInfo {
                session: [0; 16],
                ..i
            },
            UiFrameInfo { generation: 0, ..i },
            UiFrameInfo { frame: 0, ..i },
            UiFrameInfo { qpc_100ns: 0, ..i },
            UiFrameInfo { format: 44, ..i },
            UiFrameInfo { vulkan: 2, ..i },
            UiFrameInfo { x: 1919, ..i },
            UiFrameInfo { y: 1080, ..i },
            UiFrameInfo {
                region_width: 0,
                ..i
            },
            UiFrameInfo { x: u32::MAX, ..i },
        ] {
            assert_eq!(
                encode_frame(Ok(sample_with(bad))),
                [Error::Unavailable as u8]
            );
            let mut forged = encode(Ok(bad));
            forged.extend_from_slice(&frame.pixels);
            assert_eq!(decode_frame(ticket, &forged), Err(Error::Unavailable));
        }
        assert_eq!(
            decode_frame(ticket, &encode_frame(Err(Error::Busy))),
            Err(Error::Busy)
        );
        assert_eq!(
            decode_frame(ticket, &[Error::Busy as u8, 0]),
            Err(Error::Unavailable)
        );
    }

    fn sample_with(info: UiFrameInfo) -> UiFrame {
        UiFrame { info, ..sample() }
    }
}
