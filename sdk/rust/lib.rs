//! Windows x64 plugin API. The host owns all pointers except caller output buffers.
#![deny(unsafe_op_in_unsafe_fn)]
#![cfg_attr(target_arch = "wasm32", no_std)]
#[cfg(not(target_arch = "wasm32"))]
pub mod bindings;
pub mod equipment;
pub mod formatter;
// Import the contract and its Wasm export macro with the same path.
pub use equipment::visibility;
#[cfg(not(target_arch = "wasm32"))]
pub mod exchange;
#[cfg(not(target_arch = "wasm32"))]
pub mod fields;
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
        s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && s.split('-').all(|word| {
                !word.is_empty()
                    && word
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            })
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
pub const RESOURCE_PREPARE: u64 = 1;
pub const RESOURCE_COMMIT: u64 = 2;
pub const RESOURCE_ABORT: u64 = 3;
pub const READY: u32 = 1;
pub const WORLD_ENTER: u32 = 2;
pub const WORLD_LEAVE: u32 = 3;
pub const BEFORE_SAVE: u32 = 4;
pub const AFTER_SAVE: u32 = 5;
/// Subscribe during initialization to release resources on shutdown. This can
/// precede READY if activation fails after a successful native initializer.
/// On a nonzero return the initializer must clean up before returning.
pub const SHUTDOWN: u32 = 6;
pub const KEY_DOWN: u32 = 7;
pub const CATALOG_CHANGED: u32 = 8;
pub const RESOLVED: u32 = 9;
/// Developer console request for one subscribed native package in this world.
/// The package assigns its own positive u32 selectors in Event::value.
pub const RESEARCH: u32 = RESOLVED + 1;
pub const RESOURCES_CHANGED: u32 = 11;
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
    }
}
