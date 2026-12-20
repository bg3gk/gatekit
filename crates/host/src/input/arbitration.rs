//! Player-scoped policy at the engine's device-class arbitration boundary.
use super::{Axis, Button, Context, DispatchError, EngineMode, ModeSample, ModeStamp};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

fn next_revision() -> Result<u64, &'static str> {
    NEXT_REVISION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |r| r.checked_add(1))
        .map_err(|_| "Policy revisions exhausted")
}

#[derive(Clone, Debug)]
pub struct ModeIngress {
    instance: u64,
    context: Context,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModePolicy {
    Auto,
    Locked(EngineMode),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceActivity {
    Press(Button),
    Release(Button),
    Axis(Axis, i16),
    MouseMotion,
    MouseWheel,
}

/// Owned by an engine adapter, once per player/session. The caller forwards input to
/// gameplay independently. This object only selects the layout, before any UI transition.
pub struct ModeArbiter {
    context: Context,
    instance: u64,
    retired: bool,
    active: EngineMode,
    revision: u64,
    frame: u64,
    lock: Option<(ModeStamp, u64)>,
    pressed: BTreeSet<Button>,
    deflected: BTreeSet<Axis>,
    dead_zone: u16,
}

impl ModeArbiter {
    pub fn new(context: Context, active: EngineMode, dead_zone: u16) -> Result<Self, &'static str> {
        if dead_zone == 0 || dead_zone >= i16::MAX as u16 {
            return Err("Invalid analog activation threshold");
        }
        let instance = next_revision()?;
        Ok(Self {
            context,
            instance,
            retired: false,
            active,
            dead_zone,
            frame: 0,
            revision: instance,
            lock: None,
            pressed: BTreeSet::new(),
            deflected: BTreeSet::new(),
        })
    }
    pub fn context(&self) -> &Context {
        &self.context
    }
    /// Capture at the source of an engine event, before it enters any deferred queue.
    pub fn ingress(&self) -> ModeIngress {
        ModeIngress {
            instance: self.instance,
            context: self.context.clone(),
        }
    }
    /// At world unload detach the adapter and permanently retire its old ingress handles.
    pub fn retire(&mut self) {
        self.retired = true;
        self.lock = None;
        self.pressed.clear();
        self.deflected.clear();
    }
    pub fn active(&self) -> EngineMode {
        self.active
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn policy(&self) -> ModePolicy {
        self.lock
            .map_or(ModePolicy::Auto, |_| ModePolicy::Locked(self.active))
    }
    fn same_player(&self, c: &Context) -> bool {
        c.profile == self.context.profile
            && c.session == self.context.session
            && c.player == self.context.player
    }
    fn transition(&mut self, target: EngineMode) -> Result<ModeStamp, &'static str> {
        let revision = next_revision()?;
        if self.active != target {
            self.context.generation = self
                .context
                .generation
                .checked_add(1)
                .ok_or("Surface generation exhausted")?;
        }
        self.active = target;
        self.revision = revision;
        Ok(ModeStamp {
            revision,
            ui_generation: self.context.generation,
        })
    }
    pub fn tick(&mut self, frame: u64) -> Result<(), &'static str> {
        if self.retired {
            return Err("Retired engine mode boundary");
        }
        if frame < self.frame {
            return Err("Stale engine frame");
        }
        self.frame = frame;
        if self.lock.is_some_and(|(_, end)| frame >= end) {
            self.transition(self.active)?;
            self.lock = None;
        }
        Ok(())
    }
    pub fn activity(
        &mut self,
        source: &ModeIngress,
        frame: u64,
        event: &DeviceActivity,
    ) -> Result<EngineMode, &'static str> {
        if source.instance != self.instance || source.context != self.context {
            return Err("Stale engine activity source");
        }
        self.tick(frame)?;
        let class = match *event {
            DeviceActivity::Press(button) if self.pressed.insert(button) => Some(match button {
                Button::Gamepad(_) => EngineMode::Gamepad,
                Button::Key(_) | Button::Mouse(_) => EngineMode::KeyboardMouse,
            }),
            DeviceActivity::Release(button) => {
                self.pressed.remove(&button);
                None
            }
            DeviceActivity::Axis(axis, value) => {
                if matches!(axis, Axis::LeftTrigger | Axis::RightTrigger) && value < 0 {
                    return Err("Negative trigger value");
                }
                let magnitude = value.unsigned_abs();
                // A deliberate deflection is a single activity edge until neutral.
                if magnitude <= self.dead_zone / 2 {
                    self.deflected.remove(&axis);
                }
                (magnitude > self.dead_zone && self.deflected.insert(axis))
                    .then_some(EngineMode::Gamepad)
            }
            _ => None,
        };
        if let Some(target) = class
            && self.lock.is_none()
            && target != self.active
        {
            self.transition(target)?;
        }
        Ok(self.active)
    }
    pub fn lock(
        &mut self,
        prior: &ModeSample,
        target: EngineMode,
        expires_before: u64,
    ) -> Result<ModeStamp, DispatchError> {
        if !self.same_player(&prior.context) {
            return Err(reject("Foreign player or session"));
        }
        self.tick(prior.frame).map_err(reject)?;
        if prior.context != self.context
            || prior.revision != self.revision
            || prior.active != self.active
            || prior.ui_mode != self.active
            || self.lock.is_some()
            || expires_before <= prior.frame
        {
            return Err(reject("Stale sample, existing lock or expired lease"));
        }
        let stamp = self.transition(target).map_err(reject)?;
        self.lock = Some((stamp, expires_before));
        Ok(stamp)
    }
    pub fn unlock(
        &mut self,
        scope: &Context,
        stamp: ModeStamp,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        if !self.same_player(scope) || scope.surface != self.context.surface {
            return Err(reject("Foreign player or surface"));
        }
        if self.lock.map(|(owned, _)| owned) != Some(stamp) {
            return Ok(None);
        }
        let ack = self.transition(self.active).map_err(reject)?;
        self.lock = None;
        Ok(Some(ack))
    }
    /// An authoritative transfer overrides a lock even if the selected layout stays the same.
    pub fn take_over(
        &mut self,
        source: &ModeIngress,
        frame: u64,
        target: EngineMode,
    ) -> Result<(), &'static str> {
        if source.instance != self.instance || source.context != self.context {
            return Err("Stale engine authority source");
        }
        self.tick(frame)?;
        self.transition(target)?;
        self.lock = None;
        Ok(())
    }
}

fn reject(reason: &str) -> DispatchError {
    DispatchError::Rejected(reason.into())
}
