//! Managed native engine observations. A provider keeps all addresses and
//! engine calls private. Other observers receive only owned phase identities.
use crate::Client;
use std::ffi::c_void;

pub const ATTACH: u32 = 1;
pub const VERIFY: u32 = 2;
pub const DETACH: u32 = 3;
pub const VERIFY_GONE: u32 = 4;
/// Final shutdown only. See [Binding::retain_on_exit].
pub const CLOSE_ON_EXIT: u32 = 5;
pub const OK: i32 = 0;
/// No change was made. The previous configuration is still valid.
pub const REJECTED: i32 = 1;
/// The state cannot be established. Further changes require a restart.
pub const UNCERTAIN: i32 = 2;
/// Only for [CLOSE_ON_EXIT]. Admission is closed and dependencies remain
/// available through process exit. Host still checks [VERIFY].
pub const RETAINED: i32 = 3;
/// Exclusive module claim with an explicit final shutdown action.
pub const EXCLUSIVE_RETAIN_ON_EXIT: u32 = 3;
pub const LIMIT: usize = 256;

/// Opaque identities. Zero is reserved for an inapplicable field. A dynamic
/// claim requires a world and a generation that increases on replacement.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Instance {
    pub world: u64,
    pub entity: u64,
    pub model: u64,
    pub skeleton: u64,
    pub generation: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Observation {
    pub size: u32,
    pub phase: u32,
    pub key: u64,
    pub revision: u64,
    pub epoch: u64,
    pub instance: Instance,
}

/// Adapter(key, generation, action). Generation is zero for a module claim.
/// Check the instance and ownership at each change, including rollback.
/// DETACH must never restore an old value to a successor. VERIFY_GONE may
/// confirm expiry instead of restoration when the original no longer exists.
pub type Adapter = unsafe extern "C" fn(u64, u64, u32) -> i32;
pub type Observer = unsafe extern "C" fn(*const Observation);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Declaration {
    pub size: u32,
    /// 0 for shared observation, 1 for exclusive access or [EXCLUSIVE_RETAIN_ON_EXIT].
    pub exclusive: u32,
    pub key: u64,
    pub image: [u8; 32],
    pub module: [u8; 32],
    pub storage: u64,
    pub instance: Instance,
    pub offset: u32,
    pub length: u32,
    pub alias: *const u8,
    pub alias_len: usize,
    pub representation: *const u8,
    pub representation_len: usize,
    pub adapter: Option<Adapter>,
    pub observer: Option<Observer>,
}

pub type Replace = unsafe extern "C" fn(*mut c_void, u64, *const Declaration, usize) -> u64;
pub type Notify = unsafe extern "C" fn(*mut c_void, u64, u64, u32, u64) -> i32;

/// Use stable, nonzero keys within the provider. Aliases are diagnostic.
/// Use the same representation and storage identity for the same observation.
#[derive(Clone, Copy)]
pub struct Binding<'a> {
    raw: Declaration,
    lifetime: std::marker::PhantomData<&'a str>,
}

impl<'a> Binding<'a> {
    pub fn module(
        key: u64,
        alias: &'a str,
        image: [u8; 32],
        offset: u32,
        length: u32,
        representation: &'a str,
        adapter: Adapter,
    ) -> Self {
        Self {
            raw: Declaration {
                size: size_of::<Declaration>() as u32,
                exclusive: 0,
                key,
                image,
                module: image,
                storage: 0,
                instance: Instance::default(),
                offset,
                length,
                alias: alias.as_ptr(),
                alias_len: alias.len(),
                representation: representation.as_ptr(),
                representation_len: representation.len(),
                adapter: Some(adapter),
                observer: None,
            },
            lifetime: std::marker::PhantomData,
        }
    }

    /// Use for a separately verified module within the selected renderer.
    pub fn in_module(mut self, module: [u8; 32]) -> Self {
        self.raw.module = module;
        self
    }

    /// Storage is a canonical slot identity, independent of an address.
    #[allow(clippy::too_many_arguments)]
    pub fn component(
        key: u64,
        alias: &'a str,
        storage: u64,
        instance: Instance,
        offset: u32,
        length: u32,
        representation: &'a str,
        adapter: Adapter,
    ) -> Self {
        let mut claim = Self::module(key, alias, [0; 32], offset, length, representation, adapter);
        claim.raw.storage = storage;
        claim.raw.instance = instance;
        claim
    }

    pub fn exclusive(mut self) -> Self {
        self.raw.exclusive |= 1;
        self
    }

    /// Reserve an exclusive module entry that must survive final shutdown.
    /// Hosts without this option reject the declaration. Startup rollback
    /// and live replacement still require [DETACH] and [VERIFY_GONE].
    ///
    /// On the first [CLOSE_ON_EXIT] close admission across the whole group.
    /// Return [RETAINED] for each entry only after confirming ownership and
    /// preserving every route, state and resource needed by accepted work
    /// through process exit. Late callbacks must work without Host services
    /// or resources released by other bindings or [crate::SHUTDOWN].
    /// Host requires [VERIFY] to return [OK] for the installed entry.
    /// If shutdown wins the race with [crate::READY], prevent activation
    /// and remove the entry. Return [OK] only for physical removal, which
    /// Host checks with [VERIFY_GONE].
    /// Return [UNCERTAIN] if the guarantee cannot be established.
    ///
    /// Declare a synthetic UI reply entry without attaching it.
    ///
    /// ```
    /// use gatekit_sdk::bindings::*;
    /// unsafe extern "C" fn decline(_: u64, _: u64, _: u32) -> i32 { REJECTED }
    /// let reply = Binding::module(7, "ui.reply", [1; 32], 16, 8, "reply", decline);
    /// assert_eq!(reply.declaration().exclusive, 0);
    /// assert_eq!(reply.exclusive().declaration().exclusive, 1);
    /// let entry = reply.retain_on_exit().exclusive();
    /// assert_eq!(entry.declaration().exclusive, EXCLUSIVE_RETAIN_ON_EXIT);
    /// ```
    pub fn retain_on_exit(mut self) -> Self {
        self.raw.exclusive = EXCLUSIVE_RETAIN_ON_EXIT;
        self
    }

    pub fn observe(mut self, observer: Observer) -> Self {
        self.raw.observer = Some(observer);
        self
    }

    pub fn declaration(&self) -> &Declaration {
        &self.raw
    }
}

impl Client {
    /// Submit the full set at a quiescent provider boundary. Zero stages
    /// initial claims during initialization. Subsequent replacements require
    /// the returned revision. Keep the old adapter state until this returns.
    pub fn replace_bindings(self, expected: u64, claims: &[Binding<'_>]) -> Option<u64> {
        if claims.len() > LIMIT {
            return None;
        }
        let raw: Vec<_> = claims.iter().map(|claim| claim.raw).collect();
        let next =
            unsafe { (self.0.replace_bindings)(self.0.context, expected, raw.as_ptr(), raw.len()) };
        (next != 0).then_some(next)
    }

    /// Only the active adapter can publish. The host delivers observations
    /// on its next drain, after the provider returns. A retired claim cancels
    /// queued observations. Never use this to defer access to a game pointer.
    pub fn notify(self, key: u64, revision: u64, phase: u32, epoch: u64) -> bool {
        unsafe { (self.0.notify)(self.0.context, key, revision, phase, epoch) == OK }
    }
}
