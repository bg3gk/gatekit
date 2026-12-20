//! Reserve a still at one producer boundary. The Host and renderer exchange
//! one atomic state word. Neither waits for the observer or takes its mutex.
use super::*;

const MAX_MS: u32 = 30_000;
const INACTIVE: u64 = u64::MAX;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Deserialize)]
#[repr(u64)]
pub enum Trigger {
    #[serde(rename = "world.leave")]
    WorldLeave = 1,
}

impl Trigger {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::WorldLeave => "world.leave",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Spec {
    kind: Trigger,
    deadline_ms: u32,
}

impl Spec {
    pub(super) fn parse(
        kind: Option<Trigger>,
        limit: Option<u32>,
        request: &Request,
        presented: Option<bool>,
    ) -> io::Result<Option<Self>> {
        match (kind, limit) {
            (None, None) => Ok(None),
            (Some(kind), deadline)
                if matches!(request, Request::Shot(_))
                    && presented != Some(false)
                    && deadline.is_none_or(|ms| (1..=MAX_MS).contains(&ms)) =>
            {
                Ok(Some(Self {
                    kind,
                    deadline_ms: deadline.unwrap_or(MAX_MS),
                }))
            }
            _ => Err(io::Error::other(
                "Events require a presented shot and a deadline of 1 to 30000 ms",
            )),
        }
    }
}

#[repr(C)]
pub(super) struct Edge {
    epoch: AtomicU64,
    world: AtomicU64,
    kind: AtomicU64,
    generation: AtomicU64,
    pub(super) submitted: AtomicU64,
    armed: AtomicU64,
    deadline: AtomicU64,
}

fn stale() -> io::Error {
    io::Error::other("Capture event source, client or surface expired")
}

fn inactive() -> io::Error {
    io::Error::other("Capture event requires the active Host world")
}

impl Edge {
    pub(super) fn prepare(
        &self,
        controls: &Controls,
        spec: Option<Spec>,
        generation: Option<u64>,
        world: u64,
    ) -> io::Result<()> {
        self.armed.store(0, Relaxed);
        self.kind.store(0, Relaxed);
        let Some(spec) = spec else { return Ok(()) };
        let page = controls.page();
        let epoch = page.epoch.load(Acquire);
        if world == 0 || world == INACTIVE || world != page.world.load(Acquire) {
            return Err(inactive());
        }
        let current = controls.0.header().generation.load(Acquire);
        if current == 0 || generation.is_some_and(|g| g != current) || epoch == u64::MAX {
            return Err(stale());
        }
        self.epoch.store(epoch, Relaxed);
        self.world.store(world, Relaxed);
        self.kind.store(spec.kind as u64, Relaxed);
        self.generation.store(current, Relaxed);
        Ok(())
    }

    pub(super) fn status(&self, controls: &Controls, serial: u64, data: &mut Value) {
        let armed = self.armed.load(Acquire);
        if armed == 0 {
            return;
        }
        let slot = controls.0.slot(1);
        let state = slot.state.load(Acquire);
        let deadline = self.deadline.load(Acquire);
        let current = self.world.load(Acquire) == controls.page().world.load(Acquire)
            && self.epoch.load(Acquire) == controls.page().epoch.load(Acquire)
            && self.generation.load(Acquire) == controls.0.header().generation.load(Acquire);
        data["state"] = json!(if state & !MASK == ARMED | serial
            && current
            && (armed..deadline).contains(&timing::stamp())
        {
            "armed"
        } else {
            "resolving"
        });
        data["world"] = json!(self.world.load(Acquire));
        data["surface_generation"] = json!(self.generation.load(Acquire));
        data["submitted_qpc_100ns"] = json!(self.submitted.load(Acquire));
        data["armed_qpc_100ns"] = json!(armed);
        data["deadline_qpc_100ns"] = json!(deadline);
    }
}

impl Controls {
    /// Connect lazily without overwriting a transition that raced attachment.
    pub fn initialize_world(&self, current: u64) {
        let _ = self.page().world.compare_exchange(
            0,
            if current == 0 { INACTIVE } else { current },
            AcqRel,
            Acquire,
        );
    }

    pub fn enter_world(&self, generation: u64) {
        self.revoke();
        self.page().world.store(
            if generation == 0 {
                INACTIVE
            } else {
                generation
            },
            Release,
        );
    }

    pub fn revoke(&self) {
        let _ = self
            .page()
            .epoch
            .try_update(AcqRel, Acquire, |n| n.checked_add(1));
        self.0.revoke_event();
    }

    /// Called by the event owner before any inspector queue. The timestamp
    /// identifies this observation, even if the inspector later drops it.
    pub fn signal(&self, kind: Trigger, world: u64, stamp: u64) {
        let page = self.page();
        match kind {
            Trigger::WorldLeave => {
                // The first connection can overlap the producer. Seal an
                // uninitialized page before it can publish an old world.
                if page
                    .world
                    .compare_exchange(0, INACTIVE, AcqRel, Acquire)
                    .is_ok()
                {
                    return;
                }
                if page
                    .world
                    .compare_exchange(world, INACTIVE, AcqRel, Acquire)
                    .is_err()
                {
                    return;
                }
            }
        }
        let slot = self.0.slot(1);
        let state = slot.state.load(Acquire);
        if state < ARMED {
            return;
        }
        let Some(command) = page.commands.get((state & MASK) as usize) else {
            return;
        };
        let edge = &command.edge;
        let active = ((state - ARMED) & !MASK) | ACTIVE;
        let valid = command.tag.load(Acquire) == active
            && edge.kind.load(Acquire) == kind as u64
            && edge.world.load(Acquire) == world
            && edge.epoch.load(Acquire) == page.epoch.load(Acquire)
            && edge.generation.load(Acquire) == self.0.header().generation.load(Acquire)
            && stamp > edge.armed.load(Acquire)
            && stamp < edge.deadline.load(Acquire)
            && stamp < page.observer_until.load(Acquire)
            && stamp < FIRED;
        if slot.transition(state, if valid { FIRED | stamp } else { FAILED }) {
            self.0.wake(1);
        }
    }
}

pub struct Event {
    controls: Controls,
    index: usize,
    serial: u64,
    spec: Spec,
}

impl Event {
    pub(super) fn new(
        controls: &Controls,
        index: usize,
        serial: u64,
        spec: Spec,
    ) -> io::Result<Self> {
        if index >= 2 {
            return Err(stale());
        }
        let event = Self {
            controls: controls.clone(),
            index,
            serial,
            spec,
        };
        event.verify(true)?;
        Ok(event)
    }

    fn edge(&self) -> &Edge {
        &self.controls.page().commands[self.index].edge
    }

    fn verify(&self, active: bool) -> io::Result<()> {
        self.controls.online()?;
        let page = self.controls.page();
        let edge = self.edge();
        if page.commands[self.index].tag.load(Acquire) != self.serial | ACTIVE
            || edge.epoch.load(Acquire) != page.epoch.load(Acquire)
            || edge.kind.load(Acquire) != self.spec.kind as u64
            || edge.generation.load(Acquire) != self.controls.0.header().generation.load(Acquire)
            || edge.generation.load(Acquire) == 0
            || active && edge.world.load(Acquire) != page.world.load(Acquire)
        {
            return Err(stale());
        }
        Ok(())
    }

    pub fn receiver(&self) -> Receiver {
        Receiver(self.controls.0.clone(), Default::default())
    }

    fn arm(&self, lease: &Lease, extent: u64) -> io::Result<u64> {
        let edge = self.edge();
        let submitted = edge.submitted.load(Acquire);
        let deadline = submitted
            .checked_add(u64::from(self.spec.deadline_ms) * 10_000)
            .filter(|&n| submitted > 0 && n < FIRED)
            .ok_or_else(stale)?;
        let slot = lease.slot();
        let channel = &self.controls.0;
        self.verify(true)?;
        if !Arc::ptr_eq(channel, &lease.channel) || lease.index != 1 {
            return Err(stale());
        }
        let armed = clock()?;
        if armed < submitted || armed >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Capture deadline expired before arming",
            ));
        }
        channel.header().extent.store(extent, Release);
        slot.serial.store(self.serial, Relaxed);
        slot.length.store(0, Relaxed);
        slot.size.store(extent, Relaxed);
        slot.observed.store(armed, Release);
        slot.trigger.store(0, Relaxed);
        edge.deadline.store(deadline, Relaxed);
        edge.armed.store(armed, Release);
        let pending = ARMED | self.serial | self.index as u64;
        slot.state.store(pending, Release);
        // Close the gap between the initial checks and publishing the slot.
        // A valid transition can already have won the signal CAS.
        self.verify(false)?;
        if edge.world.load(Acquire) != self.controls.page().world.load(Acquire)
            && slot.transition(pending, FAILED)
        {
            return Err(stale());
        }
        Ok(deadline)
    }

    fn wait(&self, lease: &Lease, deadline: u64) -> io::Result<u64> {
        let slot = lease.slot();
        loop {
            self.verify(false)?;
            let state = slot.state.load(Acquire);
            let source = if (FIRED..ARMED).contains(&state) {
                state - FIRED
            } else {
                slot.trigger.load(Acquire)
            };
            match state {
                COMPLETE if source > self.edge().armed.load(Acquire) && source < deadline => {
                    return Ok(source);
                }
                FAILED => {
                    return Err(io::Error::other(
                        "First eligible presentation unavailable or ordering uncertain",
                    ));
                }
                READING | FIRED..=u64::MAX => (),
                _ => return Err(stale()),
            }
            let until = if source != 0 {
                source + lifetime(RESPONSE_LIMIT)
            } else {
                deadline
            };
            let until = until.min(self.controls.page().observer_until.load(Acquire));
            let remaining = until.saturating_sub(clock()?);
            if remaining == 0 {
                let reason = if source == 0 {
                    "Capture event expired"
                } else {
                    "First eligible renderer sample expired"
                };
                return Err(io::Error::new(io::ErrorKind::TimedOut, reason));
            }
            let ms = remaining.div_ceil(10_000).min(u64::from(MAX_MS)) as u32;
            let wait = unsafe { WaitForSingleObject(lease.signals().event.as_raw_handle(), ms) };
            if !matches!(wait, WAIT_OBJECT_0 | WAIT_TIMEOUT) {
                return Err(io::Error::last_os_error());
            }
        }
    }

    pub(in crate::capture::transport) fn pixels<T>(
        &self,
        reader: &Receiver,
        w: u32,
        h: u32,
        convert: impl FnOnce(&[u8], Value) -> io::Result<T>,
    ) -> io::Result<T> {
        let start = Instant::now();
        let lease = Lease::acquire(&reader.0, 1, 0)?;
        let deadline = self.arm(&lease, (u64::from(w) << 32) | u64::from(h))?;
        let queued = start.elapsed();
        let source = self.wait(&lease, deadline)?;
        let edge = self.edge();
        let generation = edge.generation.load(Acquire);
        let (mut info, pixels) = lease.sample(
            self.serial,
            source as i64,
            counter_time()?,
            generation,
            [w, h],
        )?;
        let observed = lease.slot().observed.load(Acquire);
        let presentation = info["source_qpc_100ns"].as_u64().ok_or_else(stale)?;
        if observed >= source
            || source >= presentation
            || presentation - source >= lifetime(RESPONSE_LIMIT)
        {
            return Err(io::Error::other(
                "Event and presentation ordering unavailable",
            ));
        }
        info["trigger"] = json!({
            "event":self.spec.kind.name(),"world":edge.world.load(Acquire),
            "submitted_qpc_100ns":edge.submitted.load(Acquire),"armed_qpc_100ns":edge.armed.load(Acquire),
            "deadline_qpc_100ns":deadline,"armed_through_qpc_100ns":observed,
            "event_qpc_100ns":source,"presentation_qpc_100ns":presentation,
            "phase":"first_qualified_capture_scan"
        });
        info["transport_slot"] = json!(lease.index);
        info["eligible_qpc_100ns"] = json!(source);
        info["wait_present_us"] = json!((presentation - source) / 10);
        info["transport_queue_us"] = json!(queued.as_micros());
        info["transport_us"] = json!(start.elapsed().as_micros());
        info["consumer_copy_us"] = json!(0);
        convert(pixels, info)
    }
}
