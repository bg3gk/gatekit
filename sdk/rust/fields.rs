//! Exclusive fields resolved inside a managed component callback.
//! Only identities and byte ranges cross the ABI. The provider verifies the
//! engine instance separately before each access, including restoration.
use crate::{Client, bindings::Instance};
use std::{ffi::c_void, marker::PhantomData, num::NonZeroU64, ptr};

pub const FIELD_ENTER: u32 = 1;
pub const FIELD_LEAVE: u32 = 2;
pub const FIELD_STORAGE: u32 = 3;
pub const FIELD_CLAIM: u32 = 4;
pub const FIELD_CURRENT: u32 = 5;
pub const FIELD_RELEASE: u32 = 6;
pub const FIELD_LIMIT: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FieldRange {
    pub offset: u32,
    pub length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BindingPhase {
    pub key: u64,
    pub phase: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct FieldRequest {
    pub size: u32,
    pub phase: u32,
    pub key: u64,
    pub revision: u64,
    pub epoch: u64,
    pub instance: Instance,
    pub subkey: u64,
    pub family: *const u8,
    pub family_len: usize,
    pub representation: *const u8,
    pub representation_len: usize,
    pub ranges: *const FieldRange,
    pub range_count: usize,
    pub phases: *const BindingPhase,
    pub phase_count: usize,
}

pub type Fields = unsafe extern "C" fn(*mut c_void, u32, u64, *const FieldRequest) -> u64;

/// Family, instance.entity and subkey identify the physical storage across
/// packages. Model, skeleton and generation qualify its current occupant.
/// The entire set must be writable together in each listed phase.
#[derive(Clone, Copy, Debug)]
pub struct FieldSet<'a> {
    pub family: &'a str,
    pub subkey: u64,
    pub instance: Instance,
    pub representation: &'a str,
    pub ranges: &'a [FieldRange],
    pub phases: &'a [BindingPhase],
}

/// Drop on the entering thread even if shutdown interrupted the callback.
/// Leaving a revoked scope only clears bookkeeping on this thread.
#[must_use = "keep the guard on the stack through the validated callback"]
pub struct PhaseGuard(Client, NonZeroU64, PhantomData<*mut ()>);

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        self.0.finish_field(FIELD_LEAVE, self.1);
    }
}

/// A token can be copied into work queues. Check it in the consuming phase.
/// A copy never keeps a reservation alive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FieldToken(NonZeroU64);

/// Dropping this lease only releases the reservation. Restore any owned
/// state first, while still in a permitted callback on the original object.
/// An outstanding lease can be dropped after shutdown revoked it.
#[must_use = "the reservation ends on drop"]
pub struct FieldLease(Client, FieldToken);

impl std::fmt::Debug for FieldLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("FieldLease").field(&self.1).finish()
    }
}

impl FieldLease {
    pub fn token(&self) -> FieldToken {
        self.1
    }
}

impl Drop for FieldLease {
    fn drop(&mut self) {
        self.0.finish_field(FIELD_RELEASE, self.1.0);
    }
}

impl Client {
    fn field(self, action: u32, token: u64, mut request: FieldRequest) -> Option<NonZeroU64> {
        request.size = size_of::<FieldRequest>() as u32;
        NonZeroU64::new(unsafe { (self.0.fields)(self.0.context, action, token, &request) })
    }

    fn finish_field(self, action: u32, token: NonZeroU64) {
        unsafe { (self.0.fields)(self.0.context, action, token.get(), ptr::null()) };
    }

    /// Enter only after the selected adapter has verified the live callback.
    /// No nested entry. Drop on this thread before returning to the engine.
    pub fn enter_binding(
        self,
        key: u64,
        revision: u64,
        phase: u32,
        epoch: u64,
    ) -> Option<PhaseGuard> {
        let request = FieldRequest {
            key,
            revision,
            phase,
            epoch,
            ..Default::default()
        };
        Some(PhaseGuard(
            self,
            self.field(FIELD_ENTER, 0, request)?,
            PhantomData,
        ))
    }

    /// Resolve the storage argument for Binding::component when a registered
    /// adapter and a field set refer to the same resource. Valid in this session.
    pub fn field_storage(self, family: &str, entity: u64, subkey: u64) -> Option<u64> {
        let request = FieldRequest {
            family: family.as_ptr(),
            family_len: family.len(),
            instance: Instance {
                entity,
                ..Default::default()
            },
            subkey,
            ..Default::default()
        };
        self.field(FIELD_STORAGE, 0, request).map(NonZeroU64::get)
    }

    pub fn claim_fields(self, set: FieldSet<'_>) -> Option<FieldLease> {
        let request = FieldRequest {
            family: set.family.as_ptr(),
            family_len: set.family.len(),
            instance: set.instance,
            subkey: set.subkey,
            representation: set.representation.as_ptr(),
            representation_len: set.representation.len(),
            ranges: set.ranges.as_ptr(),
            range_count: set.ranges.len(),
            phases: set.phases.as_ptr(),
            phase_count: set.phases.len(),
            ..Default::default()
        };
        Some(FieldLease(
            self,
            FieldToken(self.field(FIELD_CLAIM, 0, request)?),
        ))
    }

    pub fn fields_current(self, token: FieldToken, instance: Instance) -> bool {
        let request = FieldRequest {
            instance,
            ..Default::default()
        };
        self.field(FIELD_CURRENT, token.0.get(), request).is_some()
    }
}
