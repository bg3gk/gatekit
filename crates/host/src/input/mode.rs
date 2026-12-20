//! Explicit per-player engine mode ownership. A published virtual button never requests a mode.
use super::{Context, DispatchError, Lease, ModePolicy, ReviewedModeBinding, Router, Ticket};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub enum EngineMode {
    Gamepad,
    KeyboardMouse,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModeOrigin {
    Fixture,
    ReviewedEngineBinding(ReviewedModeBinding),
}
impl ModeOrigin {
    pub(crate) fn current(&self, lock: bool) -> Result<(), &'static str> {
        match self {
            Self::Fixture => Ok(()),
            Self::ReviewedEngineBinding(proof) if proof.supports(lock) => proof.current(),
            _ => Err("The registered binding covers a different mode operation"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ModeSample {
    pub context: Context,
    pub frame: u64,
    pub revision: u64,
    pub active: EngineMode,
    pub ui_mode: EngineMode,
}

/// Engine receipt naming the state revision and UI generation assigned to this transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ModeStamp {
    pub revision: u64,
    pub ui_generation: u64,
}

impl ModeStamp {
    /// A layout change retires all handles into the previous tree. Taking
    /// ownership of the same layout can keep the current generation.
    fn follows(self, before: &ModeSample, target: EngineMode) -> bool {
        self.revision > before.revision
            && (self.ui_generation > before.context.generation
                || (self.ui_generation == before.context.generation && before.ui_mode == target))
    }
}

/// Only an authoritative engine input/UI boundary or a labelled fixture can implement this.
/// Revisions change on ALL ownership changes, including same-value takeover. Both mutations
/// must compare and act atomically inside the provider. Authority expires no later than
/// expires_before even if the package or host disappears.
pub trait ModeBoundary {
    /// Optional atomic pre-switch policy contract. An adapter must refuse other requests
    /// that would replace an owned lock, including ordinary compare_request calls.
    fn read_policy(&mut self, _: &Context) -> Result<(ModeSample, ModePolicy), DispatchError> {
        Err(DispatchError::Rejected(
            "Mode policy observation unavailable".into(),
        ))
    }
    fn compare_lock(
        &mut self,
        _: &ModeSample,
        _: EngineMode,
        _: u64,
    ) -> Result<ModeStamp, DispatchError> {
        Err(DispatchError::Rejected("Mode lock unavailable".into()))
    }
    fn compare_unlock(
        &mut self,
        _: &Context,
        _: ModeStamp,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        Err(DispatchError::Rejected("Mode lock unavailable".into()))
    }
    fn origin(&self) -> ModeOrigin;
    fn read(&mut self, scope: &Context) -> Result<ModeSample, DispatchError>;
    fn compare_request(
        &mut self,
        expected: &ModeSample,
        mode: EngineMode,
        expires_before: u64,
    ) -> Result<ModeStamp, DispatchError>;
    /// None means superseded. Only restore the recorded baseline if ownership still matches.
    fn compare_release(
        &mut self,
        scope: &Context,
        owned: ModeStamp,
        baseline: EngineMode,
    ) -> Result<Option<ModeStamp>, DispatchError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub enum ModeState {
    Queued,
    Pending,
    Observed,
    Unavailable,
    Rejected,
    UnknownCompletion,
    Cancelled,
    TimedOut,
    Superseded,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub enum ReleaseState {
    None,
    Pending,
    Observed,
    Superseded,
    Unavailable,
    Rejected,
    UnknownCompletion,
    TimedOut,
}

#[derive(Clone, Debug)]
pub struct ModeReceipt {
    pub expires_before: u64,
    pub locked_request: bool,
    pub observed_policy: Option<ModePolicy>,
    pub restored_policy: Option<ModePolicy>,
    pub ticket: u64,
    pub context: Context,
    pub lease: Lease,
    pub requested: EngineMode,
    pub origin: Option<ModeOrigin>,
    pub state: ModeState,
    pub release: ReleaseState,
    pub before: Option<ModeSample>,
    pub grant: Option<ModeStamp>,
    pub release_stamp: Option<ModeStamp>,
    pub observed: Option<ModeSample>,
    pub restored: Option<ModeSample>,
    pub detail: Option<String>,
}

impl ModeReceipt {
    pub(crate) fn inspect(
        &self,
        boundary: &mut dyn ModeBoundary,
        scope: &Context,
    ) -> Result<(ModeSample, Option<ModePolicy>), DispatchError> {
        if self.locked_request {
            boundary
                .read_policy(scope)
                .map(|(sample, policy)| (sample, Some(policy)))
        } else {
            boundary.read(scope).map(|sample| (sample, None))
        }
    }
}

pub(super) struct Request {
    receipt: ModeReceipt,
    frames: u32,
    expires_before: u64,
    last_frame: Option<u64>,
    deadline: u64,
    owned: Option<ModeStamp>,
    restoring: Option<ModeStamp>,
    release_requested: bool,
}

impl Router {
    pub fn request_mode(
        &mut self,
        lease: Lease,
        target: EngineMode,
        frames: u32,
    ) -> Result<Ticket, &'static str> {
        self.stage_mode(lease, target, frames, false)
    }
    pub fn lock_mode(
        &mut self,
        lease: Lease,
        target: EngineMode,
        frames: u32,
    ) -> Result<Ticket, &'static str> {
        self.stage_mode(lease, target, frames, true)
    }
    fn stage_mode(
        &mut self,
        lease: Lease,
        target: EngineMode,
        frames: u32,
        locked_request: bool,
    ) -> Result<Ticket, &'static str> {
        let owner = self
            .leases
            .get(&lease)
            .ok_or("Foreign or inactive input lease")?;
        if frames == 0 {
            return Err("Mode observation requires a later frame");
        }
        if self.mode.as_ref().is_some_and(|r| r.busy()) {
            return Err("Mode transition or ownership is still active");
        }
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or("Input ticket IDs exhausted")?;
        self.mode = Some(Request {
            receipt: ModeReceipt {
                ticket: self.sequence,
                context: self.context.clone(),
                lease,
                requested: target,
                origin: None,
                state: ModeState::Queued,
                release: ReleaseState::None,
                expires_before: owner.expires_before,
                locked_request,
                observed_policy: None,
                restored_policy: None,
                before: None,
                grant: None,
                release_stamp: None,
                observed: None,
                restored: None,
                detail: None,
            },
            frames,
            expires_before: owner.expires_before,
            last_frame: None,
            deadline: 0,
            owned: None,
            restoring: None,
            release_requested: false,
        });
        Ok(Ticket(self.sequence))
    }

    pub fn release_mode(&mut self, lease: Lease) -> Result<(), &'static str> {
        let request = self.mode.as_mut().ok_or("No mode request")?;
        if request.receipt.lease != lease {
            return Err("Foreign mode lease");
        }
        if request.release_requested || request.receipt.release != ReleaseState::None {
            return Err("Mode release already requested");
        }
        request.release_requested = true;
        Ok(())
    }

    pub fn mode_receipt(&self) -> Option<&ModeReceipt> {
        self.mode.as_ref().map(|r| &r.receipt)
    }

    /// An archived receipt remains useful for diagnostics after its lease
    /// ends. Only the currently owned transition can qualify an active UI.
    pub(crate) fn owned_mode(&self, lease: Lease, ticket: Ticket) -> Option<&ModeReceipt> {
        let request = self.mode.as_ref()?;
        let receipt = &request.receipt;
        (!self.closed
            && self.leases.contains_key(&lease)
            && receipt.lease == lease
            && receipt.ticket == ticket.0
            && request.owned.is_some()
            && request.owned == receipt.grant
            && !request.release_requested)
            .then_some(receipt)
    }

    pub fn advance_mode(
        &mut self,
        boundary: Option<&mut dyn ModeBoundary>,
        frame: u64,
    ) -> Result<&ModeReceipt, &'static str> {
        let request = self.mode.as_mut().ok_or("No mode request")?;
        if request.last_frame.is_some_and(|last| frame <= last) {
            return Err("Mode boundary already passed");
        }
        if request.last_frame.is_none() {
            request.deadline = frame.saturating_add(u64::from(request.frames));
        }
        request.last_frame = Some(frame);
        let alive =
            self.leases.contains_key(&request.receipt.lease) && frame < request.expires_before;
        request.step(boundary, frame, alive, &self.mode_origin)?;
        Ok(&request.receipt)
    }
}

impl Request {
    fn busy(&self) -> bool {
        self.owned.is_some()
            || self.restoring.is_some()
            || matches!(
                self.receipt.state,
                ModeState::Queued | ModeState::Pending | ModeState::UnknownCompletion
            )
            || self.receipt.release == ReleaseState::UnknownCompletion
    }

    fn step(
        &mut self,
        provider: Option<&mut dyn ModeBoundary>,
        frame: u64,
        alive: bool,
        registered: &ModeOrigin,
    ) -> Result<(), &'static str> {
        let r = &mut self.receipt;
        if r.release == ReleaseState::Rejected {
            // An explicit rejection concludes this action. The boundary
            // guarantees expiry even if we cannot release the grant early.
            if frame >= self.expires_before {
                self.owned = None;
            }
            return Ok(());
        }
        if r.state == ModeState::Queued && (!alive || self.release_requested) {
            r.state = ModeState::Cancelled;
            return Ok(());
        }
        if r.state == ModeState::Pending {
            if !alive || self.release_requested {
                r.state = ModeState::Cancelled;
            } else if frame > self.deadline {
                r.state = ModeState::TimedOut;
                self.release_requested = true;
            }
        }
        if self.restoring.is_some() && frame > self.deadline {
            self.restoring = None;
            r.release = ReleaseState::TimedOut;
            return Ok(());
        }
        if r.state != ModeState::Queued && self.owned.is_none() && self.restoring.is_none() {
            return Ok(());
        }
        let Some(provider) = provider else {
            if r.state == ModeState::Queued {
                r.state = ModeState::Unavailable;
            } else {
                r.detail = Some("Mode boundary unavailable".into());
            }
            if self.release_requested || !alive {
                r.release = ReleaseState::Unavailable;
            }
            return Ok(());
        };
        let origin = provider.origin();
        if &origin != registered {
            return Err("Mode provider does not match the host's registered origin");
        }
        if r.origin
            .as_ref()
            .is_some_and(|previous| previous != &origin)
        {
            return Err("Mode provider changed");
        }
        r.origin = Some(origin);
        let validate = |provider: &dyn ModeBoundary| {
            if &provider.origin() != registered {
                return Err("Mode provider origin changed");
            }
            registered.current(r.locked_request)
        };
        if let Err(reason) = validate(provider) {
            r.state = ModeState::Unavailable;
            if self.owned.is_some() || self.restoring.is_some() {
                r.release = ReleaseState::Unavailable;
            }
            r.detail = Some(reason.into());
            return Ok(());
        }
        let reading = r.inspect(provider, &r.context);
        let (sample, policy) = match reading {
            Ok(sample) => sample,
            Err(error) => {
                if r.state == ModeState::Queued {
                    r.state = ModeState::Unavailable;
                }
                if self.release_requested || !alive {
                    r.release = ReleaseState::Unavailable;
                }
                r.detail = Some(error.to_string());
                return Ok(());
            }
        };
        if let Err(reason) = validate(provider) {
            r.state = ModeState::Unavailable;
            if self.owned.is_some() || self.restoring.is_some() {
                r.release = ReleaseState::Unavailable;
            }
            r.detail = Some(reason.into());
            return Ok(());
        }
        let scope = &sample.context;
        if sample.frame != frame
            || scope.profile != r.context.profile
            || scope.session != r.context.session
            || scope.player != r.context.player
            || scope.surface != r.context.surface
        {
            return Err("Wrong player, surface, session or observation frame");
        }
        if r.state == ModeState::Queued {
            if scope.generation != r.context.generation {
                r.state = ModeState::Rejected;
                return Ok(());
            }
            if r.locked_request && policy != Some(ModePolicy::Auto) {
                r.state = ModeState::Rejected;
                r.detail = Some("Player already has an active mode lock".into());
                return Ok(());
            }
            let submission = if r.locked_request {
                provider.compare_lock(&sample, r.requested, self.expires_before)
            } else {
                provider.compare_request(&sample, r.requested, self.expires_before)
            };
            if let Err(reason) = validate(provider) {
                r.before = Some(sample);
                r.state = ModeState::UnknownCompletion;
                r.detail = Some(format!(
                    "Qualification lost across mode submission: {reason}"
                ));
                return Ok(());
            }
            match submission {
                Ok(stamp) if stamp.follows(&sample, r.requested) => {
                    self.owned = Some(stamp);
                    r.grant = Some(stamp);
                    r.state = ModeState::Pending;
                }
                Ok(_) => {
                    r.state = ModeState::UnknownCompletion;
                    r.detail = Some(
                        "Mode acknowledgement reused an ownership or layout generation".into(),
                    );
                }
                Err(error) => {
                    r.state = match error {
                        DispatchError::Rejected(_) => ModeState::Rejected,
                        DispatchError::UnknownCompletion(_) => ModeState::UnknownCompletion,
                    };
                    r.detail = Some(error.to_string());
                }
            }
            r.before = Some(sample);
            return Ok(());
        }
        let baseline = r.before.as_ref().ok_or("Missing mode baseline")?.active;
        if let Some(stamp) = self.restoring {
            if sample.revision > stamp.revision {
                r.release = ReleaseState::Superseded;
            } else if if r.locked_request {
                policy == Some(ModePolicy::Auto) && matches_mode(&sample, stamp, sample.active)
            } else {
                matches_mode(&sample, stamp, baseline)
            } {
                r.release = ReleaseState::Observed;
                r.restored_policy = policy;
                r.restored = Some(sample);
            } else {
                return Ok(());
            }
            self.restoring = None;
            return Ok(());
        }
        let owned = self.owned.ok_or("Missing mode ownership")?;
        if sample.revision > owned.revision {
            if r.state == ModeState::Pending {
                r.state = ModeState::Superseded;
            }
            r.release = ReleaseState::Superseded;
            self.owned = None;
            return Ok(());
        }
        if r.state == ModeState::Pending
            && matches_mode(&sample, owned, r.requested)
            && (!r.locked_request || policy == Some(ModePolicy::Locked(r.requested)))
        {
            r.state = ModeState::Observed;
            r.observed_policy = policy;
            r.observed = Some(sample);
        }
        if !alive || self.release_requested {
            self.owned = None;
            let release = if r.locked_request {
                provider.compare_unlock(&r.context, owned)
            } else {
                provider.compare_release(&r.context, owned, baseline)
            };
            if let Err(reason) = validate(provider) {
                r.release = ReleaseState::UnknownCompletion;
                r.detail = Some(format!("Qualification lost across mode release: {reason}"));
                return Ok(());
            }
            match release {
                Ok(Some(stamp)) if stamp.revision > owned.revision => {
                    self.restoring = Some(stamp);
                    r.release_stamp = Some(stamp);
                    self.deadline = frame.saturating_add(u64::from(self.frames));
                    r.release = ReleaseState::Pending;
                }
                Ok(Some(_)) => {
                    r.release = ReleaseState::UnknownCompletion;
                    r.detail = Some("Release acknowledged without a new ownership revision".into());
                }
                Ok(None) => r.release = ReleaseState::Superseded,
                Err(error) => {
                    r.release = match error {
                        DispatchError::Rejected(_) => {
                            self.owned = Some(owned);
                            ReleaseState::Rejected
                        }
                        DispatchError::UnknownCompletion(_) => ReleaseState::UnknownCompletion,
                    };
                    r.detail = Some(error.to_string());
                }
            }
        }
        Ok(())
    }
}

fn matches_mode(sample: &ModeSample, stamp: ModeStamp, requested: EngineMode) -> bool {
    sample.revision == stamp.revision
        && sample.context.generation == stamp.ui_generation
        && sample.active == requested
        && sample.ui_mode == requested
}
