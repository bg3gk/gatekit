//! A frame-scoped game input layer. The host never sends window messages or OS input.
use super::DispatchError;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicU64, Ordering},
};
mod package;
pub use package::{PackageInput, PackageModeOrigin, PackageModeReceipt};
mod mode;
mod review;
pub use review::{
    ClaimStamp, ModeCapability, ModeDescriptor, ModeRegistration, ModeTarget, ReviewedModeBinding,
};
mod arbitration;
pub use arbitration::{DeviceActivity, ModeArbiter, ModeIngress, ModePolicy};
#[cfg(test)]
mod mode_tests;
pub use mode::{
    EngineMode, ModeBoundary, ModeOrigin, ModeReceipt, ModeSample, ModeStamp, ModeState,
    ReleaseState,
};

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Context {
    pub profile: String,
    pub session: String,
    pub player: u32,
    pub surface: String,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    /// Keyboard HID usage on page 0x07, independent of the Windows keyboard layout.
    Key(u16),
    Mouse(u8),
    Gamepad(u16),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    LeftX,
    LeftY,
    RightX,
    RightY,
    LeftTrigger,
    RightTrigger,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pulse {
    /// Signed displacement in game-viewport pixels.
    Relative(i32, i32),
    /// Viewport-local point, 0..=65535 spanning each axis.
    Position(u16, u16),
    /// Horizontal and vertical wheel detents.
    Wheel(i16, i16),
    Text(String),
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Hold(Button),
    Release(Button),
    /// Signed sticks and unsigned triggers, normalized to a magnitude <= 32767.
    Axis(Axis, i16),
    Pulse(Pulse),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VirtualFrame {
    pub buttons: BTreeSet<Button>,
    pub axes: BTreeMap<Axis, i16>,
    pub pulses: Vec<Pulse>,
}

/// Implement only for an input boundary owned by the current game context or a test fixture.
/// The engine combines virtual buttons with independent physical holds. A published frame
/// expires at its boundary. Dropping an old context must discard its layer in the adapter.
pub trait InputBoundary {
    fn context(&self) -> &Context;
    fn frame_number(&self) -> u64;
    fn supports_text(&self) -> bool;
    fn publish_virtual(&mut self, input: &VirtualFrame) -> Result<(), DispatchError>;
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
pub struct Lease(u64);

static NEXT_LEASE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default)]
struct Held {
    buttons: BTreeSet<Button>,
    axes: BTreeMap<Axis, i16>,
}

#[derive(Clone)]
struct Contribution {
    package: String,
    generation: u64,
    expires_before: u64,
    held: Held,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Outcome {
    Applied,
    Cancelled,
    Expired,
    Unsupported,
    Rejected,
    UnknownCompletion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket(pub u64);

struct Pending {
    ticket: Ticket,
    lease: Lease,
    command: Command,
}

pub struct Report {
    pub tickets: Vec<(Ticket, Outcome)>,
    pub publication: Result<(), DispatchError>,
}

pub struct Router {
    context: Context,
    frame: Option<u64>,
    closed: bool,
    sequence: u64,
    leases: BTreeMap<Lease, Contribution>,
    pending: Vec<Pending>,
    mode: Option<mode::Request>,
    mode_origin: ModeOrigin,
}

impl Router {
    pub fn new(context: Context) -> Result<Self, &'static str> {
        if context.profile.is_empty() || context.session.is_empty() || context.surface.is_empty() {
            return Err("Invalid input context");
        }
        Ok(Self {
            context,
            frame: None,
            closed: false,
            sequence: 0,
            leases: BTreeMap::new(),
            pending: Vec::new(),
            mode: None,
            mode_origin: ModeOrigin::Fixture,
        })
    }

    pub fn acquire(
        &mut self,
        package: &str,
        generation: u64,
        expires_before: u64,
    ) -> Result<Lease, &'static str> {
        if self.closed || package.is_empty() || expires_before <= self.frame.unwrap_or(0) {
            return Err("Inactive context, package or lease deadline");
        }
        // Only uniqueness matters. No shared payload is published through this counter.
        let lease = Lease(
            NEXT_LEASE
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .map_err(|_| "Input lease IDs exhausted")?,
        );
        self.leases.insert(
            lease,
            Contribution {
                package: package.into(),
                generation,
                expires_before,
                held: Held::default(),
            },
        );
        Ok(lease)
    }

    pub fn queue(&mut self, lease: Lease, command: Command) -> Result<Ticket, &'static str> {
        if !self.leases.contains_key(&lease) {
            return Err("Foreign or inactive input lease");
        }
        command.validate()?;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or("Input ticket IDs exhausted")?;
        self.pending.push(Pending {
            ticket: Ticket(self.sequence),
            lease,
            command,
        });
        Ok(Ticket(self.sequence))
    }

    pub fn cancel(&mut self, lease: Lease) {
        self.leases.remove(&lease);
    }

    pub fn cancel_package(&mut self, package: &str, generation: u64) {
        self.leases
            .retain(|_, value| value.package != package || value.generation != generation);
    }

    /// Invalidate on modal replacement, focus loss, world unload or controller reassignment.
    /// A new surface generation gets a new Router. The next valid old boundary publishes neutral.
    pub fn invalidate(&mut self) {
        self.closed = true;
        self.leases.clear();
    }

    pub fn dispatch(&mut self, boundary: &mut impl InputBoundary) -> Result<Report, &'static str> {
        let frame = boundary.frame_number();
        if boundary.context() != &self.context {
            return Err("Wrong input context");
        }
        if self.frame.is_some_and(|previous| frame <= previous) {
            return Err("Input boundary already passed");
        }
        self.frame = Some(frame);
        let expired: BTreeSet<_> = self
            .leases
            .iter()
            .filter(|(_, value)| frame >= value.expires_before)
            .map(|(&id, _)| id)
            .collect();
        self.leases.retain(|id, _| !expired.contains(id));
        let mut proposed = self.leases.clone();
        let mut layer = VirtualFrame::default();
        let mut tickets = Vec::new();
        for Pending {
            ticket,
            lease,
            command,
        } in self.pending.drain(..)
        {
            let Some(owner) = proposed.get_mut(&lease) else {
                tickets.push((
                    ticket,
                    if expired.contains(&lease) {
                        Outcome::Expired
                    } else {
                        Outcome::Cancelled
                    },
                ));
                continue;
            };
            match command {
                Command::Hold(button) => {
                    owner.held.buttons.insert(button);
                }
                Command::Release(button) => {
                    owner.held.buttons.remove(&button);
                }
                Command::Axis(axis, 0) => {
                    owner.held.axes.remove(&axis);
                }
                Command::Axis(axis, value) => {
                    owner.held.axes.insert(axis, value);
                }
                Command::Pulse(Pulse::Text(_)) if !boundary.supports_text() => {
                    tickets.push((ticket, Outcome::Unsupported));
                    continue;
                }
                Command::Pulse(pulse) => layer.pulses.push(pulse),
            }
            tickets.push((ticket, Outcome::Applied));
        }
        for owner in proposed.values() {
            layer.buttons.extend(owner.held.buttons.iter().copied());
            // Later-acquired leases override earlier virtual axes. The adapter composes
            // real player input separately without changing the package's virtual frame.
            layer
                .axes
                .extend(owner.held.axes.iter().map(|(&axis, &value)| (axis, value)));
        }
        let publication = boundary.publish_virtual(&layer);
        match &publication {
            Ok(()) => self.leases = proposed,
            Err(error) => {
                for (_, outcome) in &mut tickets {
                    if *outcome == Outcome::Applied {
                        *outcome = match error {
                            DispatchError::Rejected(_) => Outcome::Rejected,
                            DispatchError::UnknownCompletion(_) => Outcome::UnknownCompletion,
                        };
                    }
                }
                if matches!(error, DispatchError::UnknownCompletion(_)) {
                    self.invalidate();
                }
            }
        }
        Ok(Report {
            tickets,
            publication,
        })
    }
}

impl Command {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if let Self::Axis(axis, value) = self
            && (*value == i16::MIN
                || (matches!(axis, Axis::LeftTrigger | Axis::RightTrigger) && *value < 0))
        {
            return Err("Axis outside its normalized range");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        context: Context,
        frame: u64,
        physical_buttons: BTreeSet<Button>,
        physical_axes: BTreeMap<Axis, i16>,
        layer: VirtualFrame,
        error: Option<DispatchError>,
        accepts_text: bool,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                context: Context {
                    profile: "research".into(),
                    session: "session-a".into(),
                    player: 0,
                    surface: "gameplay".into(),
                    generation: 1,
                },
                frame: 1,
                physical_buttons: BTreeSet::new(),
                physical_axes: BTreeMap::new(),
                layer: VirtualFrame::default(),
                error: None,
                accepts_text: false,
            }
        }
        fn down(&self, button: Button) -> bool {
            self.physical_buttons.contains(&button) || self.layer.buttons.contains(&button)
        }
        fn effective_axis(&self, axis: Axis) -> i16 {
            let physical = self.physical_axes.get(&axis).copied().unwrap_or(0);
            if physical.unsigned_abs() > 3000 {
                physical
            } else {
                self.layer.axes.get(&axis).copied().unwrap_or(0)
            }
        }
    }

    impl InputBoundary for Fixture {
        fn context(&self) -> &Context {
            &self.context
        }
        fn frame_number(&self) -> u64 {
            self.frame
        }
        fn supports_text(&self) -> bool {
            self.accepts_text
        }
        fn publish_virtual(&mut self, input: &VirtualFrame) -> Result<(), DispatchError> {
            if let Some(error) = self.error.take() {
                return Err(error);
            }
            self.layer = input.clone();
            Ok(())
        }
    }

    #[test]
    fn keyboard_mouse_and_gamepad_are_lease_scoped_at_each_boundary() {
        let mut fixture = Fixture::new();
        let mut router = Router::new(fixture.context.clone()).unwrap();
        let a = router.acquire("one", 1, 5).unwrap();
        let b = router.acquire("two", 1, 7).unwrap();
        let buttons = [Button::Key(4), Button::Mouse(1), Button::Gamepad(2)];
        for button in buttons {
            router.queue(a, Command::Hold(button)).unwrap();
            router.queue(b, Command::Hold(button)).unwrap();
        }
        router.queue(a, Command::Axis(Axis::LeftX, -14000)).unwrap();
        router.queue(b, Command::Axis(Axis::LeftX, 27000)).unwrap();
        router
            .queue(a, Command::Axis(Axis::RightTrigger, 10000))
            .unwrap();
        assert!(
            router
                .queue(a, Command::Axis(Axis::LeftTrigger, -1))
                .is_err()
        );
        let pulses = vec![
            Pulse::Position(32000, 65535),
            Pulse::Relative(-3, 4),
            Pulse::Wheel(1, -2),
        ];
        for pulse in &pulses {
            router.queue(a, Command::Pulse(pulse.clone())).unwrap();
        }
        let text = router
            .queue(a, Command::Pulse(Pulse::Text("hello".into())))
            .unwrap();
        let report = router.dispatch(&mut fixture).unwrap();
        assert!(report.publication.is_ok());
        assert!(report.tickets.contains(&(text, Outcome::Unsupported)));
        assert_eq!(fixture.layer.pulses, pulses);
        assert!(buttons.into_iter().all(|button| fixture.down(button)));
        assert_eq!(fixture.layer.axes[&Axis::LeftX], 27000);
        assert_eq!(fixture.layer.axes[&Axis::RightTrigger], 10000);

        fixture.frame = 2;
        fixture.physical_buttons.insert(buttons[0]);
        fixture.physical_axes.insert(Axis::LeftX, 3001);
        router.cancel(b);
        router.queue(a, Command::Release(buttons[1])).unwrap();
        router.dispatch(&mut fixture).unwrap();
        assert!(fixture.down(buttons[0]) && fixture.down(buttons[2]));
        assert!(!fixture.down(buttons[1]));
        assert_eq!(fixture.layer.axes[&Axis::LeftX], -14000);
        assert_eq!(fixture.effective_axis(Axis::LeftX), 3001);
        assert!(fixture.layer.pulses.is_empty());

        fixture.frame = 3;
        fixture.physical_axes.insert(Axis::LeftX, 0);
        router.dispatch(&mut fixture).unwrap();
        assert_eq!(fixture.layer.axes[&Axis::LeftX], -14000);
        assert_eq!(fixture.effective_axis(Axis::LeftX), -14000);
        let late = router.queue(a, Command::Pulse(Pulse::Wheel(0, 1))).unwrap();
        fixture.frame = 5;
        assert_eq!(
            router.dispatch(&mut fixture).unwrap().tickets,
            [(late, Outcome::Expired)]
        );
        assert_eq!(fixture.layer, VirtualFrame::default());
        assert!(fixture.down(buttons[0]));
    }

    #[test]
    fn package_stages_all_devices_atomically_without_physical_state() {
        struct VirtualOnly {
            context: Context,
            frame: u64,
            output: VirtualFrame,
        }
        impl InputBoundary for VirtualOnly {
            fn context(&self) -> &Context {
                &self.context
            }
            fn frame_number(&self) -> u64 {
                self.frame
            }
            fn supports_text(&self) -> bool {
                true
            }
            fn publish_virtual(&mut self, layer: &VirtualFrame) -> Result<(), DispatchError> {
                self.output = layer.clone();
                Ok(())
            }
        }
        let mut boundary = VirtualOnly {
            context: Fixture::new().context,
            frame: 1,
            output: VirtualFrame::default(),
        };
        let mut router = Router::new(boundary.context.clone()).unwrap();
        let lease = router.acquire("test", 7, 11).unwrap();
        let batch = [
            Command::Hold(Button::Key(4)),
            Command::Hold(Button::Mouse(1)),
            Command::Hold(Button::Gamepad(2)),
            Command::Axis(Axis::LeftX, -9000),
            Command::Axis(Axis::RightTrigger, 22000),
            Command::Pulse(Pulse::Position(0, u16::MAX)),
            Command::Pulse(Pulse::Relative(-3, 4)),
            Command::Pulse(Pulse::Wheel(1, -2)),
            Command::Pulse(Pulse::Text("tab:\t nul:\0".into())),
        ];
        let tickets = router.package_input(lease).unwrap().stage(&batch).unwrap();
        assert_eq!(tickets.len(), 9);
        for invalid in [
            Command::Axis(Axis::LeftTrigger, -1),
            Command::Axis(Axis::LeftX, i16::MIN),
            Command::Pulse(Pulse::Text("x".repeat(8193))),
        ] {
            let invalid = [Command::Hold(Button::Key(77)), invalid];
            assert!(
                router
                    .package_input(lease)
                    .unwrap()
                    .stage(&invalid)
                    .is_err()
            );
        }
        for malformed in [
            serde_json::json!({"pulse":{"position":[65536,0]}}),
            serde_json::json!({"axis":["typo",20]}),
            serde_json::json!({"hold":{"mouse":256}}),
            serde_json::json!({"hold":{"mouse":true}}),
        ] {
            assert!(serde_json::from_value::<Command>(malformed).is_err());
        }
        let report = router.dispatch(&mut boundary).unwrap();
        assert_eq!(report.tickets.len(), 9);
        assert!(
            report
                .tickets
                .iter()
                .all(|(_, outcome)| *outcome == Outcome::Applied)
        );
        assert_eq!(
            boundary.output.buttons,
            BTreeSet::from([Button::Key(4), Button::Mouse(1), Button::Gamepad(2)])
        );
        assert_eq!(
            boundary.output.axes,
            BTreeMap::from([(Axis::LeftX, -9000), (Axis::RightTrigger, 22000)])
        );
        assert_eq!(
            boundary.output.pulses,
            [
                Pulse::Position(0, 65535),
                Pulse::Relative(-3, 4),
                Pulse::Wheel(1, -2),
                Pulse::Text("tab:\t nul:\0".into())
            ]
        );
        let again = router.package_input(lease).unwrap().stage(&batch).unwrap();
        assert_eq!(again[0], Ticket(10));
        router.package_input(lease).unwrap().cancel();
        boundary.frame += 1;
        assert!(
            router
                .dispatch(&mut boundary)
                .unwrap()
                .tickets
                .iter()
                .all(|(_, outcome)| *outcome == Outcome::Cancelled)
        );
        assert_eq!(boundary.output, VirtualFrame::default());
        assert!(router.package_input(lease).is_err());
    }

    #[test]
    fn package_limits_and_ticket_exhaustion_leave_prior_batches_intact() {
        let mut router = Router::new(Fixture::new().context).unwrap();
        let lease = router.acquire("test", 1, 10).unwrap();
        let text = Command::Pulse(Pulse::Text("é".repeat(2048)));
        let batch = vec![Command::Hold(Button::Gamepad(2)); 129];
        assert!(router.package_input(lease).unwrap().stage(&batch).is_err());
        assert!(
            router
                .package_input(lease)
                .unwrap()
                .stage(&vec![text.clone(); 3])
                .is_err()
        );
        assert!(router.pending.is_empty());
        router.sequence = u64::MAX - 130;
        let tickets = router
            .package_input(lease)
            .unwrap()
            .stage(&batch[..128])
            .unwrap();
        assert_eq!(tickets.len(), 128);
        assert!(
            router
                .package_input(lease)
                .unwrap()
                .stage(&batch[..3])
                .is_err()
        );
        assert_eq!(router.pending.len(), 128);
        let last = router
            .package_input(lease)
            .unwrap()
            .stage(&[text.clone(), text])
            .unwrap();
        assert_eq!(last, [Ticket(u64::MAX - 1), Ticket(u64::MAX)]);
        assert!(
            router
                .package_input(lease)
                .unwrap()
                .stage(&batch[..1])
                .is_err()
        );
        assert_eq!(router.pending.len(), 130);
    }

    #[test]
    fn cancellation_reassignment_and_uncertain_publication_do_not_replay() {
        let mut fixture = Fixture::new();
        let mut router = Router::new(fixture.context.clone()).unwrap();
        let a = router.acquire("one", 1, 10).unwrap();
        let b = router.acquire("one", 2, 10).unwrap();
        let cancelled = router.queue(a, Command::Hold(Button::Gamepad(1))).unwrap();
        let applied = router.queue(b, Command::Hold(Button::Mouse(2))).unwrap();
        router.cancel_package("one", 1);
        for context in [
            Context {
                profile: "other".into(),
                ..fixture.context.clone()
            },
            Context {
                session: "other".into(),
                ..fixture.context.clone()
            },
            Context {
                player: 1,
                ..fixture.context.clone()
            },
            Context {
                generation: 2,
                ..fixture.context.clone()
            },
        ] {
            let mut other = Fixture {
                context,
                ..Fixture::new()
            };
            assert!(
                Router::new(other.context.clone())
                    .unwrap()
                    .queue(b, Command::Hold(Button::Key(4)))
                    .is_err()
            );
            assert!(router.dispatch(&mut other).is_err());
            assert_eq!(other.layer, VirtualFrame::default());
        }
        assert_eq!(
            router.dispatch(&mut fixture).unwrap().tickets,
            [(cancelled, Outcome::Cancelled), (applied, Outcome::Applied)]
        );
        assert!(router.dispatch(&mut fixture).is_err());
        fixture.frame = 2;
        let rejected = router
            .queue(b, Command::Pulse(Pulse::Relative(8, 2)))
            .unwrap();
        fixture.error = Some(DispatchError::Rejected("fixture refused".into()));
        assert_eq!(
            router.dispatch(&mut fixture).unwrap().tickets,
            [(rejected, Outcome::Rejected)]
        );
        fixture.frame = 3;
        let unknown = router
            .queue(b, Command::Pulse(Pulse::Relative(2, 0)))
            .unwrap();
        fixture.error = Some(DispatchError::UnknownCompletion("fixture uncertain".into()));
        assert_eq!(
            router.dispatch(&mut fixture).unwrap().tickets,
            [(unknown, Outcome::UnknownCompletion)]
        );
        assert!(router.queue(b, Command::Hold(Button::Key(3))).is_err());
        fixture.frame = 4;
        router.dispatch(&mut fixture).unwrap();
        assert_eq!(fixture.layer, VirtualFrame::default());
        assert!(router.acquire("new", 3, 10).is_err());
    }
}
