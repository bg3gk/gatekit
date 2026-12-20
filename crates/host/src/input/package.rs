use super::{
    ClaimStamp, Command, Context, EngineMode, Lease, ModeOrigin, ModePolicy, ModeSample, ModeState,
    Pending, Pulse, ReleaseState, Router, Ticket,
};

/// A package can inspect the evidence for its receipt. Only the host
/// holds the registration and can give its adapter a matching origin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageModeOrigin<'a> {
    Fixture,
    Reviewed {
        card: &'a str,
        renderer: &'a str,
        executable: &'a str,
        module: &'a str,
        read: &'a ClaimStamp,
        action: &'a ClaimStamp,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct PackageModeReceipt<'a> {
    pub ticket: Ticket,
    pub context: &'a Context,
    pub expires_before: u64,
    pub requested: EngineMode,
    pub state: ModeState,
    pub release: ReleaseState,
    pub origin: Option<PackageModeOrigin<'a>>,
    pub observed: Option<&'a ModeSample>,
    pub restored: Option<&'a ModeSample>,
    pub locked_request: bool,
    pub observed_policy: Option<ModePolicy>,
    pub restored_policy: Option<ModePolicy>,
}

/// One activation can inspect its own receipt and submit one intent.
/// Consuming the activation keeps mode changes and cancellation exclusive.
///
/// ```compile_fail,E0382
/// use gatekit_host::input::{EngineMode, PackageInput};
/// fn mixed(input: PackageInput<'_>) {
///     input.request_mode(EngineMode::Gamepad, 5).unwrap();
///     input.cancel();
/// }
/// ```
pub struct PackageInput<'a> {
    router: &'a mut Router,
    lease: Lease,
}

impl Router {
    pub fn package_input(&mut self, lease: Lease) -> Result<PackageInput<'_>, &'static str> {
        if !self.leases.contains_key(&lease) {
            return Err("Foreign or inactive input lease");
        }
        Ok(PackageInput {
            router: self,
            lease,
        })
    }
}

impl PackageInput<'_> {
    pub fn mode_receipt(&self) -> Option<PackageModeReceipt<'_>> {
        let r = self
            .router
            .mode_receipt()
            .filter(|r| r.lease == self.lease)?;
        let origin = r.origin.as_ref().map(|origin| match origin {
            ModeOrigin::Fixture => PackageModeOrigin::Fixture,
            ModeOrigin::ReviewedEngineBinding(proof) => PackageModeOrigin::Reviewed {
                card: proof.card(),
                renderer: proof.renderer(),
                executable: proof.executable(),
                module: proof.module(),
                read: proof.read(),
                action: proof.action(),
            },
        });
        Some(PackageModeReceipt {
            ticket: Ticket(r.ticket),
            context: &r.context,
            expires_before: r.expires_before,
            requested: r.requested,
            state: r.state,
            release: r.release,
            origin,
            observed: r.observed.as_ref(),
            restored: r.restored.as_ref(),
            locked_request: r.locked_request,
            observed_policy: r.observed_policy,
            restored_policy: r.restored_policy,
        })
    }

    pub fn request_mode(self, mode: EngineMode, frames: u32) -> Result<Ticket, &'static str> {
        self.router.request_mode(self.lease, mode, frames)
    }

    pub fn lock_mode(self, mode: EngineMode, frames: u32) -> Result<Ticket, &'static str> {
        self.router.lock_mode(self.lease, mode, frames)
    }

    pub fn release_mode(self) -> Result<(), &'static str> {
        self.router.release_mode(self.lease)
    }

    pub fn cancel(self) {
        self.router.cancel(self.lease);
    }

    /// Validate every command and reserve the entire ticket range before
    /// publishing anything. The input boundary acknowledges each ticket.
    pub fn stage(self, commands: &[Command]) -> Result<Vec<Ticket>, &'static str> {
        if commands.len() > 128 {
            return Err("Input batch exceeds 128 commands");
        }
        let mut remaining = 8192usize;
        for command in commands {
            command.validate()?;
            if let Command::Pulse(Pulse::Text(text)) = command {
                remaining = remaining
                    .checked_sub(text.len())
                    .ok_or("Input batch exceeds 8192 UTF-8 bytes")?;
            }
        }
        let end = self
            .router
            .sequence
            .checked_add(commands.len() as u64)
            .ok_or("Input ticket IDs exhausted")?;
        let tickets: Vec<_> = (self.router.sequence..end).map(|n| Ticket(n + 1)).collect();
        self.router
            .pending
            .extend(
                tickets
                    .iter()
                    .zip(commands)
                    .map(|(&ticket, command)| Pending {
                        ticket,
                        lease: self.lease,
                        command: command.clone(),
                    }),
            );
        self.router.sequence = end;
        Ok(tickets)
    }
}
