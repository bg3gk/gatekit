//! GateKit SDK for Baldur's Gate 3.
#![cfg_attr(
    not(target_arch = "wasm32"),
    doc = "

Start with [InAPI](crate::inapi) for live game data, watches and actions.
In a native Windows x64 mod obtain the game context from [`Client::game`].

| Goal | Starting point |
| --- | --- |
| See the running world and mod contributions | [`inapi::Game::summary`], [`inapi::Game::inspect`] |
| Identify the controlled character | [`inapi::Party::controlled`], [`inapi::Character::snapshot`] |
| Explore available requests | [`inapi::Game`], [`inapi::Ui`], [`inapi::Inspection::operations`] |
| Publish an operation or follow mod state | [`extensions`], [`services`] |
| Follow world and save events or persist data | [`Client::subscribe`], [`storage`] |

See `sdk/INAPI.md` for the walkthrough and `sdk/examples` for complete projects.
Build the Wasm reference separately as described in `sdk/README.md`.
At the native ABI boundary Host owns all pointers except caller output buffers."
)]
#![cfg_attr(
    target_arch = "wasm32",
    doc = "Wasm guests can use portable [`services`] contracts. Enable `provider` for stateful InAPI publication or `guest` for asynchronous queries and actions. See `sdk/INAPI.md` for the walkthrough."
)]
#![cfg_attr(
    all(target_arch = "wasm32", feature = "guest"),
    doc = "

Start with [InAPI](crate::inapi). Use [`session_task!`] for input from startup.
[`world_task!`] and Rust Console tasks receive [`inapi::guest::Game`].
After world entry, await [`inapi::guest::Party::controlled`] on the result of
[`inapi::guest::Game::party`] to select the local character. For more context,
read [`inapi::guest::Game::summary`], inspect its hero with [`inapi::guest::Game::inspect`]
or follow changes with [`inapi::guest::Character::watch_health`]."
)]
#![cfg_attr(
    all(target_arch = "wasm32", feature = "provider"),
    doc = "

See [`extensions::provider`] for publishing mod operations and [`extensions::consumer`] for using them."
)]
#![deny(unsafe_op_in_unsafe_fn)]
#![cfg_attr(
    all(
        target_arch = "wasm32",
        not(any(feature = "provider", feature = "guest"))
    ),
    no_std
)]
include!("reference.rs");

/// Reference Steam build for this SDK. Check the running Host separately.
pub const REFERENCE_BUILD: u32 = reference_build!();

#[cfg(not(target_arch = "wasm32"))]
pub mod bindings;
pub mod equipment;
pub mod formatter;
// Import the contract and its Wasm export macro with the same path.
pub use equipment::visibility;
#[cfg(not(target_arch = "wasm32"))]
pub mod exchange;
#[cfg(any(not(target_arch = "wasm32"), feature = "provider", feature = "guest"))]
pub mod extensions;
#[cfg(not(target_arch = "wasm32"))]
pub mod fields;
#[cfg(any(not(target_arch = "wasm32"), feature = "provider", feature = "guest"))]
#[cfg_attr(
    all(target_arch = "wasm32", not(feature = "guest")),
    path = "inapi/shared.rs"
)]
pub mod inapi;
#[cfg(not(target_arch = "wasm32"))]
pub mod resources;
pub mod services;
#[cfg(not(target_arch = "wasm32"))]
pub mod storage;
#[cfg(not(target_arch = "wasm32"))]
pub mod ui;
#[cfg(not(target_arch = "wasm32"))]
use std::{ffi::c_void, path::PathBuf};
#[cfg(not(target_arch = "wasm32"))]
mod i18n;
#[cfg(not(target_arch = "wasm32"))]
pub use i18n::*;

/// A stable publication key. The two components also become profile directories.
pub fn valid_package_id(id: &str) -> bool {
    let segment = |s: &str| {
        let mut bytes = s.bytes();
        if !bytes.next().is_some_and(|b| b.is_ascii_lowercase()) {
            return false;
        }
        // One pass even for a full proposal set with many short words.
        let mut separator = false;
        for byte in bytes {
            separator = match byte {
                b'a'..=b'z' | b'0'..=b'9' => false,
                b'-' if !separator => true,
                _ => return false,
            };
        }
        !separator
            && !matches!(s, "con" | "aux" | "prn" | "nul")
            && !matches!(
                s.as_bytes(),
                [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
            )
    };
    id.len() <= 128
        && id
            .split_once('/')
            .is_some_and(|(a, b)| segment(a) && segment(b))
}

/// A packaging suggestion only. It is deliberately not reversible.
#[cfg(not(target_arch = "wasm32"))]
pub fn package_name(id: &str) -> Option<String> {
    if !valid_package_id(id) {
        return None;
    }
    let mut name = String::with_capacity(id.len());
    let mut capital = true;
    for c in id.chars() {
        match c {
            '/' => {
                name.push('_');
                capital = true;
            }
            '-' => capital = true,
            _ => {
                name.push(if capital { c.to_ascii_uppercase() } else { c });
                capital = false;
            }
        }
    }
    Some(name)
}

pub const ABI: u32 = 2;
pub const WASM_SCRATCH_BYTES: usize = 64 << 10;
pub const MAX_PARAMETERS: usize = 64;

#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Gender {
    #[default]
    Male = 0,
    Female = 1,
    Neutral = 2,
}

pub const PACKAGE_ROOT: u32 = 1;
pub const PROFILE_ROOT: u32 = 2;
pub const RESOURCE: u32 = 3;
pub const CAMPAIGN: u32 = 4;
pub const STORAGE_READ: u32 = 7;
pub const STORAGE_WRITE: u32 = 8;
pub const RESOLVED_RESOURCES: u32 = 9;
pub const RESOURCE_ACK: u32 = 10;
pub const INAPI_PARTY_CONTROLLED: u32 = 11;
pub const INAPI_CHARACTER_HEALTH: u32 = 12;
pub const INAPI_CHARACTER_POSITION: u32 = 13;
pub const INAPI_CHARACTER_SNAPSHOT: u32 = 14;
pub const INAPI_WORLD_NEARBY: u32 = 15;
pub const INAPI_CHARACTER_SNAPSHOTS: u32 = 16;
pub const INAPI_CHARACTER_OPEN: u32 = 17;
pub const INAPI_OPEN_STATUS: u32 = 18;
pub const INAPI_OPEN_CANCEL: u32 = 19;
pub const INAPI_OPEN_KEY: u32 = 20;
pub const INAPI_CHARACTER_OPEN_WITH: u32 = 21;
pub const INAPI_COMBAT_REACTIONS: u32 = 22;
pub const INAPI_COMBAT_KEY: u32 = 23;
pub const INAPI_COMBAT_ANSWER: u32 = 24;
pub const INAPI_COMBAT_STATUS: u32 = 25;
pub const INAPI_COMBAT_CANCEL: u32 = 26;
pub const INAPI_COMBAT_SUBSCRIBE: u32 = 27;
pub const INAPI_COMBAT_NEXT: u32 = 28;
pub const INAPI_COMBAT_UNSUBSCRIBE: u32 = 29;
pub const INAPI_HEALTH_SUBSCRIBE: u32 = 30;
pub const INAPI_HEALTH_NEXT: u32 = 31;
pub const INAPI_HEALTH_UNSUBSCRIBE: u32 = 32;
pub const INAPI_ARM: u32 = 33;
pub const INAPI_DISARM: u32 = 34;
pub const INAPI_SPATIAL_SUBSCRIBE: u32 = 35;
pub const INAPI_SPATIAL_NEXT: u32 = 36;
pub const INAPI_SPATIAL_UNSUBSCRIBE: u32 = 37;
/// Wake key for a native extension stream. Reads use the exchange.
pub const INAPI_EXTENSION_NEXT: u32 = 38;
/// Reserve one native reaction reader before its snapshot is available.
pub const INAPI_COMBAT_BEGIN: u32 = 41;
/// Read or arm the first snapshot of a reserved reaction reader.
pub const INAPI_COMBAT_INITIAL: u32 = 42;
/// Read the local character and a bounded set of nearby targets.
pub const INAPI_SUMMARY: u32 = 43;
/// Inspect a saved character and one page of published sections.
pub const INAPI_INSPECT: u32 = 44;
/// Read the reaction controls presented to one local player.
pub const INAPI_VIEW: u32 = 45;
/// Discover shared Noesis surfaces and read their visual children by key.
pub const INAPI_UI: u32 = 46;
/// Reserve a single UI activation.
pub const INAPI_UI_KEY: u32 = 47;
/// Request a Fair activation or row reveal with a UI target, actor, player and reservation.
pub const INAPI_UI_ACTIVATE: u32 = 48;
/// Read the current evidence for an activation ticket.
pub const INAPI_UI_STATUS: u32 = 49;
/// Cancel an activation before dispatch or stop awaiting its result.
pub const INAPI_UI_CANCEL: u32 = 50;
// 51 is the guest-only UI wait.
pub const INAPI_COWER_BEGIN: u32 = 52;
pub const INAPI_COWER_NEXT: u32 = 53;
pub const INAPI_COWER_COMMAND: u32 = 54;
pub const INAPI_COWER_UNSUBSCRIBE: u32 = 55;
pub const INAPI_DIALOGUE_READ: u32 = 56;
pub const INAPI_DIALOGUE_WATCH: u32 = 57;
pub const INAPI_DIALOGUE_NEXT: u32 = 58;
pub const INAPI_DIALOGUE_STOP: u32 = 59;
pub const INAPI_DIALOGUE_SUBMIT: u32 = 60;
pub const INAPI_DIALOGUE_STATUS: u32 = 61;
pub const INAPI_STORY_FLAG_BEGIN: u32 = 62;
pub const INAPI_STORY_FLAG_NEXT: u32 = 63;
pub const INAPI_STORY_FLAG_COMMAND: u32 = 64;
pub const INAPI_STORY_FLAG_UNSUBSCRIBE: u32 = 65;
pub const INAPI_ATTACK_BEGIN: u32 = 66;
pub const INAPI_ATTACK_NEXT: u32 = 67;
pub const INAPI_ATTACK_COMMAND: u32 = 68;
pub const INAPI_ATTACK_UNSUBSCRIBE: u32 = 69;
pub const INAPI_PARTY_BEGIN: u32 = 70;
pub const INAPI_PARTY_NEXT: u32 = 71;
pub const INAPI_PARTY_COMMAND: u32 = 72;
pub const INAPI_PARTY_UNSUBSCRIBE: u32 = 73;
pub const INAPI_ZONE_BEGIN: u32 = 74;
pub const INAPI_ZONE_NEXT: u32 = 75;
pub const INAPI_ZONE_COMMAND: u32 = 76;
pub const INAPI_ZONE_UNSUBSCRIBE: u32 = 77;
pub const INAPI_STATUS_CHANGE_BEGIN: u32 = 78;
pub const INAPI_STATUS_CHANGE_NEXT: u32 = 79;
pub const INAPI_STATUS_CHANGE_UNSUBSCRIBE: u32 = 80;
pub const INAPI_STATUS_REQUEST: u32 = 81;
pub const INAPI_STATUS_REPLY: u32 = 82;
pub const INAPI_STATUS_CANCEL: u32 = 83;
pub const INAPI_CREATION_READ: u32 = 84;
pub const INAPI_CREATION_WATCH: u32 = 85;
pub const INAPI_CREATION_NEXT: u32 = 86;
pub const INAPI_CREATION_STOP: u32 = 87;
pub const INAPI_CREATION_SUBMIT: u32 = 88;
pub const INAPI_CREATION_STATUS: u32 = 89;
pub const INAPI_TRADE_READ: u32 = 90;
pub const INAPI_TRADE_WATCH: u32 = 91;
pub const INAPI_TRADE_NEXT: u32 = 92;
pub const INAPI_TRADE_STOP: u32 = 93;
pub const INAPI_TRADE_SUBMIT: u32 = 94;
pub const INAPI_TRADE_STATUS: u32 = 95;
pub const INAPI_CHECK_READ: u32 = 96;
pub const INAPI_CHECK_WATCH: u32 = 97;
pub const INAPI_CHECK_NEXT: u32 = 98;
pub const INAPI_CHECK_STOP: u32 = 99;
pub const INAPI_CHECK_TOGGLE: u32 = 100;
pub const INAPI_CHECK_STATUS: u32 = 101;
pub const INAPI_PROPERTY_READ: u32 = 102;
pub const INAPI_PROPERTY_WATCH: u32 = 103;
pub const INAPI_PROPERTY_NEXT: u32 = 104;
pub const INAPI_PROPERTY_STOP: u32 = 105;
pub const INAPI_PROPERTY_EDIT: u32 = 106;
pub const INAPI_PROPERTY_STATUS: u32 = 107;
pub const INAPI_FOCUS_READ: u32 = 108;
pub const INAPI_FOCUS_WATCH: u32 = 109;
pub const INAPI_FOCUS_NEXT: u32 = 110;
pub const INAPI_FOCUS_STOP: u32 = 111;
pub const INAPI_INPUT_SUBMIT: u32 = 112;
pub const INAPI_INPUT_STATUS: u32 = 113;
pub const INAPI_INPUT_CANCEL: u32 = 114;
pub const INAPI_FRAME_REQUEST: u32 = 115;
pub const INAPI_FRAME_READ: u32 = 116;
pub const INAPI_FRAME_CANCEL: u32 = 117;
pub const INAPI_SPLIT_READ: u32 = 118;
pub const INAPI_SPLIT_WATCH: u32 = 119;
pub const INAPI_SPLIT_NEXT: u32 = 120;
pub const INAPI_SPLIT_STOP: u32 = 121;
pub const INAPI_SPLIT_SUBMIT: u32 = 122;
pub const INAPI_SPLIT_STATUS: u32 = 123;
pub const INAPI_KEYBOARD_READ: u32 = 124;
pub const INAPI_KEYBOARD_WATCH: u32 = 125;
pub const INAPI_KEYBOARD_NEXT: u32 = 126;
pub const INAPI_KEYBOARD_STOP: u32 = 127;
pub const INAPI_KEYBOARD_SUBMIT: u32 = 128;
pub const INAPI_KEYBOARD_STATUS: u32 = 129;
pub const INAPI_KEYBOARD_CANCEL: u32 = 130;
pub const INAPI_KEYBOARD_TEXT: u32 = 131;
pub const INAPI_MOUSE_READ: u32 = 132;
pub const INAPI_MOUSE_WATCH: u32 = 133;
pub const INAPI_MOUSE_NEXT: u32 = 134;
pub const INAPI_MOUSE_STOP: u32 = 135;
pub const INAPI_MOUSE_SUBMIT: u32 = 136;
pub const INAPI_MOUSE_STATUS: u32 = 137;
pub const INAPI_MOUSE_CANCEL: u32 = 138;
pub const INAPI_PAD_READ: u32 = 139;
pub const INAPI_PAD_WATCH: u32 = 140;
pub const INAPI_PAD_NEXT: u32 = 141;
pub const INAPI_PAD_STOP: u32 = 142;
pub const INAPI_PAD_SUBMIT: u32 = 143;
pub const INAPI_PAD_STATUS: u32 = 144;
pub const INAPI_PAD_CANCEL: u32 = 145;
pub const RESOURCE_PREPARE: u64 = 1;
pub const RESOURCE_COMMIT: u64 = 2;
pub const RESOURCE_ABORT: u64 = 3;
pub const READY: u32 = 1;
pub const WORLD_ENTER: u32 = 2;
pub const WORLD_LEAVE: u32 = 3;
pub const BEFORE_SAVE: u32 = 4;
pub const AFTER_SAVE: u32 = 5;
/// Subscribe during initialization to release unreachable resources on shutdown.
/// Keep dependencies of retained native bindings alive. Shutdown can precede
/// READY if activation fails after initialization.
/// On a nonzero return the initializer must clean up before returning.
pub const SHUTDOWN: u32 = 6;
pub const KEY_DOWN: u32 = 7;
pub const CATALOG_CHANGED: u32 = 8;
pub const RESOLVED: u32 = 9;
/// Developer console request for one subscribed native package in this world.
/// The package assigns its own positive u32 selectors in Event::value.
pub const RESEARCH: u32 = RESOLVED + 1;
pub const RESOURCES_CHANGED: u32 = 11;
/// Reserved by native InAPI futures. Event::value is a one-shot wake token.
/// Do not replace or remove this handler while waiting on a stream.
pub const INAPI_WAKE: u32 = 12;
pub const CAN_SAVE: u64 = 1;
pub const CAN_INPUT: u64 = 4;
pub const CAN_WORLD: u64 = 8;
pub const CAN_LOCALIZE: u64 = 16;
pub const CAN_RESEARCH: u64 = CAN_LOCALIZE << 1;
pub const UNAVAILABLE: usize = usize::MAX;
pub const MAX_VALUE: usize = 2 * 1024 * 1024;
/// Maximum encoded owner payload in a single Storage record, in bytes.
pub const STORAGE_SECTION_LIMIT: usize = 256 << 10;

#[repr(C)]
pub struct Event {
    pub size: u32,
    pub kind: u32,
    pub generation: u64,
    pub value: u64,
}
pub type Callback = unsafe extern "C" fn(*const Event);
#[cfg(not(target_arch = "wasm32"))]
pub type Init = unsafe extern "C" fn(*const Api) -> i32;
#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
pub struct Api {
    pub size: u32,
    pub abi: u32,
    pub build: u32,
    pub reserved: u32,
    pub capabilities: u64,
    pub context: *mut c_void,
    pub log: unsafe extern "C" fn(*mut c_void, *const u8, usize),
    pub read:
        unsafe extern "C" fn(*mut c_void, u32, *const u8, usize, u32, *mut u8, usize) -> usize,
    pub write: unsafe extern "C" fn(*mut c_void, u32, u64, *const u8, usize) -> i32,
    pub subscribe: unsafe extern "C" fn(*mut c_void, u32, Option<Callback>) -> i32,
    pub localize: Localize,
    pub exchange: exchange::Exchange,
    pub replace_bindings: bindings::Replace,
    pub notify: bindings::Notify,
    pub fields: fields::Fields,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Client(&'static Api);
// The ABI requires the host to serialize access to the opaque per-plugin context.
#[cfg(not(target_arch = "wasm32"))]
unsafe impl Send for Client {}
#[cfg(not(target_arch = "wasm32"))]
unsafe impl Sync for Client {}
#[cfg(not(target_arch = "wasm32"))]
impl Client {
    /// # Safety
    /// Pass the immutable process-lifetime table received from GateKitPluginInit.
    /// Stop starting operations when shutdown completes or initialization
    /// fails. In-flight calls may return and field guards may still drop.
    /// Discard late results without accessing the engine.
    pub unsafe fn new(api: *const Api) -> Option<Self> {
        if api.is_null()
            || unsafe { (*api).size } < size_of::<Api>() as u32
            || unsafe { (*api).abi } != ABI
        {
            return None;
        }
        Some(Self(unsafe { &*api }))
    }
    pub fn build(self) -> u32 {
        self.0.build
    }
    pub fn supports(self, mask: u64) -> bool {
        self.0.capabilities & mask == mask
    }
    pub fn log(self, text: &str) {
        unsafe { (self.0.log)(self.0.context, text.as_ptr(), text.len()) }
    }
    pub fn read(self, key: u32, name: &str, index: u32) -> Option<Vec<u8>> {
        let read = |out: &mut [u8]| unsafe {
            (self.0.read)(
                self.0.context,
                key,
                name.as_ptr(),
                name.len(),
                index,
                out.as_mut_ptr(),
                out.len(),
            )
        };
        let len = read(&mut []);
        if len > MAX_VALUE {
            return None;
        }
        let mut out = vec![0; len];
        (read(&mut out) == len).then_some(out)
    }
    /// Read the current resolved records for this resource schema.
    pub fn resolved(self, schema: &str) -> Result<Vec<u8>, storage::Error> {
        self.read(RESOLVED_RESOURCES, schema, 0)
            .ok_or(storage::Error::Unavailable)
    }

    pub fn path(self, key: u32) -> Option<PathBuf> {
        Some(String::from_utf8(self.read(key, "", 0)?).ok()?.into())
    }
    pub fn resource(self, key: &str, index: u32) -> Option<PathBuf> {
        Some(
            String::from_utf8(self.read(RESOURCE, key, index)?)
                .ok()?
                .into(),
        )
    }
    pub fn subscribe(self, event: u32, callback: Callback) -> bool {
        unsafe { (self.0.subscribe)(self.0.context, event, Some(callback)) == 0 }
    }
    pub fn unsubscribe(self, event: u32) -> bool {
        unsafe { (self.0.subscribe)(self.0.context, event, None) == 0 }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    #[test]
    fn x64_contract() {
        assert_eq!(size_of::<Api>(), 104);
        assert_eq!(size_of::<fields::FieldRequest>(), 144);
        assert_eq!(std::mem::offset_of!(Api, fields), 96);
        assert_eq!(size_of::<bindings::Declaration>(), 184);
        assert_eq!(size_of::<bindings::Observation>(), 72);
        assert_eq!(std::mem::offset_of!(Api, replace_bindings), 80);
        assert_eq!(std::mem::offset_of!(Api, notify), 88);
        assert_eq!(size_of::<exchange::Operation>(), 48);
        assert_eq!(std::mem::offset_of!(Api, exchange), 72);
        assert_eq!(size_of::<Parameter>(), 48);
        assert_eq!(std::mem::offset_of!(Api, localize), 64);
        assert_eq!(size_of::<Event>(), 24);
        assert_eq!(std::mem::offset_of!(Api, context), 24);
        let short = [8u64];
        assert!(unsafe { Client::new(short.as_ptr().cast()) }.is_none());
        let foreign = [size_of::<Api>() as u64 | (u64::from(ABI + 1) << 32)];
        assert!(unsafe { Client::new(foreign.as_ptr().cast()) }.is_none());
    }
}
