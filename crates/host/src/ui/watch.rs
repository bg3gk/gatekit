use super::{Adapter, Authority, Failure, Snapshot, Surface};
use crate::input::{
    EngineMode, Lease, ModeBoundary, ModeOrigin, ModePolicy, ModeState, ReleaseState, Router,
    Ticket,
};

/// Join a confirmed input-mode receipt to a fresh, independently observed
/// active UI surface. A mismatched source, context or generation cannot
/// authorize an action on the newly selected layout.
pub fn after_mode(
    adapter: &mut (impl Adapter + ModeBoundary),
    router: &Router,
    lease: Lease,
    ticket: Ticket,
) -> Result<Snapshot, Failure> {
    let receipt = router.owned_mode(lease, ticket).ok_or(Failure::Stale)?;
    if receipt.state != ModeState::Observed || receipt.release != ReleaseState::None {
        return Err(Failure::Unsupported(
            "Input mode has no current observation".into(),
        ));
    }
    let sample = receipt.observed.as_ref().ok_or(Failure::Stale)?;
    let origin = receipt.origin.as_ref().ok_or(Failure::Stale)?;
    if origin != &adapter.origin() {
        return Err(Failure::Stale);
    }
    origin
        .current(receipt.locked_request)
        .map_err(|_| Failure::Stale)?;
    let grant = receipt.grant.ok_or(Failure::Stale)?;
    let tree = adapter.active_surface(sample.context.player)?;
    if origin != &adapter.origin() {
        return Err(Failure::Stale);
    }
    let authority_matches = match origin {
        ModeOrigin::Fixture => tree.authority == Authority::Fixture,
        ModeOrigin::ReviewedEngineBinding(proof) => {
            tree.surface.build == proof.executable() && tree.authority == Authority::Engine
        }
    };
    if !authority_matches {
        return Err(Failure::Stale);
    }
    origin
        .current(receipt.locked_request)
        .map_err(|_| Failure::Stale)?;
    let (current, policy) =
        receipt
            .inspect(adapter, &sample.context)
            .map_err(|error| match error {
                crate::DispatchError::Rejected(reason) => Failure::Unsupported(reason),
                crate::DispatchError::UnknownCompletion(reason) => {
                    Failure::UnknownCompletion(reason)
                }
            })?;
    if current.frame >= receipt.expires_before || tree.frame >= receipt.expires_before {
        return Err(Failure::Expired);
    }
    let context = &sample.context;
    let mode = match receipt.requested {
        EngineMode::Gamepad => "gamepad",
        EngineMode::KeyboardMouse => "keyboard_mouse",
    };
    origin
        .current(receipt.locked_request)
        .map_err(|_| Failure::Stale)?;
    if receipt.origin.as_ref() != Some(&adapter.origin())
        || (receipt.locked_request && policy != Some(ModePolicy::Locked(receipt.requested)))
        || current.context != sample.context
        || current.revision != grant.revision
        || current.active != receipt.requested
        || current.ui_mode != receipt.requested
        || current.frame != tree.frame
        || context.profile != receipt.context.profile
        || context.session != receipt.context.session
        || context.surface != receipt.context.surface
        || context.player != receipt.context.player
        || tree.surface.profile != context.profile
        || tree.surface.process_instance != context.session
        || tree.surface.player != context.player
        || tree.surface.surface != context.surface
        || tree.surface.generation != context.generation
        || grant.ui_generation != context.generation
        || grant.revision != sample.revision
        || tree.frame < sample.frame
        || tree.surface.input_mode != mode
        || sample.active != receipt.requested
        || sample.ui_mode != receipt.requested
    {
        return Err(Failure::Stale);
    }
    Ok(tree)
}

#[derive(Clone, Debug)]
pub struct ActiveRequest {
    pub mode: String,
    pub surface: Option<String>,
    /// Optional generation from an independently observed native input-mode receipt.
    pub generation: Option<u64>,
    pub frames: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchState {
    Pending,
    AlreadyActive,
    SurfaceObserved,
    ModeTransitionObserved,
    Failed(Failure),
}

#[derive(Debug)]
pub struct SurfaceWatch {
    pub package: String,
    provider: Option<super::Owner>,
    pub authority: Authority,
    pub baseline: Surface,
    pub start_frame: u64,
    pub deadline: u64,
    pub request: ActiveRequest,
    state: WatchState,
    observation: Option<(u64, Surface)>,
}

impl SurfaceWatch {
    pub fn start(
        adapter: &impl Adapter,
        owner: String,
        scope: &Surface,
        request: ActiveRequest,
    ) -> Result<Self, Failure> {
        let baseline = adapter.active_surface(scope.player)?;
        if !matches!(baseline.authority, Authority::Engine | Authority::Fixture) {
            return Err(Failure::Unsupported(
                "Active game surface observation".into(),
            ));
        }
        if baseline.surface.profile != scope.profile
            || baseline.surface.process_instance != scope.process_instance
            || baseline.surface.build != scope.build
            || baseline.surface.player != scope.player
        {
            return Err(Failure::Stale);
        }
        let deadline = baseline
            .frame
            .checked_add(request.frames.into())
            .filter(|f| *f > baseline.frame)
            .ok_or(Failure::Expired)?;
        let mut watch = Self {
            package: owner,
            provider: baseline.provider.clone(),
            authority: baseline.authority,
            baseline: baseline.surface.clone(),
            start_frame: baseline.frame,
            deadline,
            request,
            state: WatchState::Pending,
            observation: None,
        };
        watch.consider(&baseline, true, &[]);
        Ok(watch)
    }
    pub fn state(&self) -> &WatchState {
        &self.state
    }
    pub fn observation(&self) -> Option<&(u64, Surface)> {
        self.observation.as_ref()
    }
    fn consider(&mut self, s: &Snapshot, initial: bool, retired: &[Surface]) {
        if s.authority != self.authority
            || s.provider != self.provider
            || s.surface.profile != self.baseline.profile
            || s.surface.player != self.baseline.player
            || s.surface.build != self.baseline.build
            || s.surface.process_instance != self.baseline.process_instance
        {
            self.state = WatchState::Failed(Failure::Cancelled);
        } else if s.frame < self.start_frame {
            self.state = WatchState::Failed(Failure::Stale);
        } else if s.frame > self.deadline {
            self.state = WatchState::Failed(Failure::Expired);
        } else if !s.surface.retired_by(retired)
            && s.surface.input_mode == self.request.mode
            && self
                .request
                .surface
                .as_ref()
                .is_none_or(|name| name == &s.surface.surface)
            && self
                .request
                .generation
                .is_none_or(|g| g == s.surface.generation)
        {
            self.state = if initial {
                WatchState::AlreadyActive
            } else if self.baseline.input_mode != s.surface.input_mode {
                WatchState::ModeTransitionObserved
            } else {
                WatchState::SurfaceObserved
            };
            self.observation = Some((s.frame, s.surface.clone()));
        }
    }
    pub fn poll(&mut self, adapter: &impl Adapter) {
        self.poll_excluding(adapter, &[]);
    }
    pub(super) fn poll_excluding(&mut self, adapter: &impl Adapter, retired: &[Surface]) {
        if self.state != WatchState::Pending {
            return;
        }
        match adapter.active_surface(self.baseline.player) {
            Ok(s) => self.consider(&s, false, retired),
            Err(e) => self.state = WatchState::Failed(e),
        }
    }
    pub fn cancel(&mut self) {
        if self.state == WatchState::Pending {
            self.state = WatchState::Failed(Failure::Cancelled);
        }
    }
}
