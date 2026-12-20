use super::{Context, ModeOrigin, Router};
use std::{cell::Cell, rc::Rc};

/// Selection and pre-switch locking require different engine operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeCapability {
    SelectLayout,
    LockLayout,
}

impl ModeCapability {
    pub fn card(self) -> &'static str {
        match self {
            Self::SelectLayout => "engine.input.select-layout",
            Self::LockLayout => "engine.input.lock-layout",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeTarget {
    pub capability: ModeCapability,
    pub renderer: String,
    pub executable: String,
    pub module: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimStamp {
    pub revision: i64,
    pub evidence: String,
    pub digest: String,
}

/// One immutable selection. The action covers the owned mutation and
/// conditional release. A layout observation alone cannot authorize either.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeDescriptor {
    pub target: ModeTarget,
    pub read: ClaimStamp,
    pub action: ClaimStamp,
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl ClaimStamp {
    fn valid(&self) -> bool {
        self.revision > 0 && !self.evidence.trim().is_empty() && digest(&self.digest)
    }
}

#[derive(Debug)]
struct Registration {
    descriptor: ModeDescriptor,
    active: Cell<bool>,
}

/// Owned by the session. Dropping this guard retires the adapter even
/// when receipts and deferred work still reference its evidence.
#[must_use]
pub struct ModeRegistration(Rc<Registration>);

impl Router {
    /// Host activation compares the selected pair to the live target before
    /// granting leases. Every router has a distinct registration, including
    /// a reload of an identical descriptor in the same player context.
    pub fn new_reviewed(
        context: Context,
        live: &ModeTarget,
        descriptor: ModeDescriptor,
    ) -> Result<(Self, ModeRegistration), &'static str> {
        if live != &descriptor.target
            || !matches!(live.renderer.as_str(), "dx11" | "vulkan")
            || !digest(&live.executable)
            || !digest(&live.module)
        {
            return Err("Mode binding does not match a supported target");
        }
        if !descriptor.read.valid() || !descriptor.action.valid() {
            return Err("Incomplete mode read or action evidence");
        }
        let mut router = Self::new(context)?;
        let registration = ModeRegistration(Rc::new(Registration {
            descriptor,
            active: Cell::new(true),
        }));
        router.mode_origin = registration.origin();
        Ok((router, registration))
    }
}

impl ModeRegistration {
    /// Give this origin only to the adapter attached to this router.
    pub fn origin(&self) -> ModeOrigin {
        ModeOrigin::ReviewedEngineBinding(ReviewedModeBinding(self.0.clone()))
    }

    /// Compare an updated selection atomically at the binding change event.
    /// Replacing either operation requires a fresh registration. Replaying
    /// the old selection cannot reactivate a retired generation.
    pub fn reconcile(&self, selected: Option<&ModeDescriptor>) -> bool {
        if selected != Some(&self.0.descriptor) {
            self.0.active.set(false);
        }
        self.0.active.get()
    }
}

impl Drop for ModeRegistration {
    fn drop(&mut self) {
        self.0.active.set(false);
    }
}

#[derive(Clone, Debug)]
pub struct ReviewedModeBinding(Rc<Registration>);

impl PartialEq for ReviewedModeBinding {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ReviewedModeBinding {}

impl ReviewedModeBinding {
    pub fn card(&self) -> &'static str {
        self.0.descriptor.target.capability.card()
    }
    pub fn renderer(&self) -> &str {
        &self.0.descriptor.target.renderer
    }
    pub fn executable(&self) -> &str {
        &self.0.descriptor.target.executable
    }
    pub fn module(&self) -> &str {
        &self.0.descriptor.target.module
    }
    pub fn read(&self) -> &ClaimStamp {
        &self.0.descriptor.read
    }
    pub fn action(&self) -> &ClaimStamp {
        &self.0.descriptor.action
    }
    pub(super) fn supports(&self, lock: bool) -> bool {
        lock == (self.0.descriptor.target.capability == ModeCapability::LockLayout)
    }
    pub(super) fn current(&self) -> Result<(), &'static str> {
        self.0
            .active
            .get()
            .then_some(())
            .ok_or("Mode registration retired")
    }
}
