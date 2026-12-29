//! The UI producer reads a copy of the virtual device. SDL remains the
//! sole writer of the delivered sample and controller handles.
use super::{Event, Sample, Stream, devices, dispatch};
use crate::player::{
    LIVE,
    inapi::ui::{
        focus::Receipt,
        pad::{self, Command, Connection},
    },
};
use gatekit_sdk::inapi::{Error, PadAction, PadSample, UiDispatch};
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::*},
    },
};

#[derive(Clone, Copy, PartialEq)]
pub(in crate::player) struct DeviceState {
    pub joystick: usize,
    pub id: u64,
    pub opened: bool,
    pub sample: PadSample,
}

impl From<Sample> for PadSample {
    fn from(value: Sample) -> Self {
        let [
            left_x,
            left_y,
            right_x,
            right_y,
            left_trigger,
            right_trigger,
        ] = value.axes;
        Self {
            buttons: value
                .buttons
                .iter()
                .enumerate()
                .fold(0, |bits, (i, b)| bits | (u32::from(*b) << i)),
            left_x,
            left_y,
            right_x,
            right_y,
            left_trigger,
            right_trigger,
        }
    }
}
impl From<PadSample> for Sample {
    fn from(p: PadSample) -> Self {
        Self {
            buttons: std::array::from_fn(|i| ((p.buttons >> i) & 1) as u8),
            axes: [
                p.left_x,
                p.left_y,
                p.right_x,
                p.right_y,
                p.left_trigger,
                p.right_trigger,
            ],
        }
    }
}

pub(in crate::player) fn snapshot(slot: u8) -> Result<DeviceState, Error> {
    if !dispatch::installed() {
        return Err(Error::Unavailable);
    }
    let state = devices();
    match state.live.iter().find(|d| d.player == u32::from(slot)) {
        Some(d) if d.public => Ok(DeviceState {
            joystick: d.opened(false) as usize,
            id: d.instance() as u64,
            opened: d.controllers != 0,
            sample: d.current.into(),
        }),
        Some(_) => Err(Error::Busy),
        None => Ok(DeviceState {
            joystick: 0,
            id: 0,
            opened: false,
            sample: PadSample::default(),
        }),
    }
}
// Odd throughout the batch, including the interval between controller and
// joystick events. Each completed batch gets a new observation identity.
static EPOCH: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

pub(in crate::player) fn observe(slot: u8) -> Result<Option<(DeviceState, u64)>, Error> {
    let counter = EPOCH.get(slot as usize).ok_or(Error::Invalid)?;
    let before = counter.load(Acquire);
    if before & 1 != 0 {
        return Ok(None);
    }
    let state = snapshot(slot)?;
    Ok((before == counter.load(Acquire)).then_some((state, before)))
}
#[derive(Default)]
struct Port {
    device: u64,
    connection: Option<Arc<Connection>>,
    hold: Option<(Arc<Command>, Receipt)>,
}
impl Port {
    fn stage(&mut self, slot: u8, sample: Option<PadSample>) -> Result<(), Error> {
        let mut devices = devices();
        let d = devices
            .live
            .iter_mut()
            .find(|d| d.public && d.player == u32::from(slot) && d.instance() as u64 == self.device)
            .ok_or(Error::Stale)?;
        if let Some(p) = sample {
            if d.controllers == 0 && p != PadSample::default() {
                return Err(Error::Unavailable);
            }
            d.next = p.into();
        } else {
            devices.detach(u32::from(slot)).map_err(|_| Error::Stale)?;
            self.retire();
        }
        Ok(())
    }
    fn retire(&mut self) {
        self.device = 0;
        if let Some(lease) = self.connection.take() {
            lease.retired.store(true, Release)
        }
    }
    fn ready(&self, slot: u8, c: &Command, window: Option<u64>) -> Result<(), Error> {
        if window != Some(c.window) || c.state.device != self.device {
            return Err(Error::Stale);
        }
        let d = snapshot(slot)?;
        if d.id != self.device || d.opened != (c.state.opened == 1) || d.sample != c.state.sample()
        {
            return Err(Error::Stale);
        }
        if self.device != 0
            && !self
                .connection
                .as_ref()
                .is_some_and(|l| Arc::ptr_eq(l, &c.connection))
        {
            return Err(Error::Stale);
        }
        Ok(())
    }
    fn apply(&mut self, slot: u8, c: &Command) -> Result<(), Error> {
        match c.action {
            PadAction::Connect => {
                super::attach_public(u32::from(slot)).map_err(|_| Error::Unavailable)?;
                self.device = snapshot(slot)?.id;
                self.connection = Some(c.connection.clone());
                Ok(())
            }
            PadAction::Disconnect => self.stage(slot, None),
            _ => self.stage(slot, Some(c.sample())),
        }
    }
}

#[derive(Default)]
struct Batch {
    ports: [Port; 2],
    stream: Stream,
    // A receipt becomes final only when the consumer has drained the
    // batch. Each slot can replace at most one earlier hold in a batch.
    receipts: Vec<(u64, Receipt, UiDispatch)>,
    dirty: [bool; 2],
}
impl Batch {
    fn begin(&mut self, slot: u8) {
        self.dirty[slot as usize] = true;
        EPOCH[slot as usize].fetch_add(1, AcqRel);
    }
    fn finish(&mut self) {
        for (_, r, status) in self.receipts.drain(..) {
            let _ = r.set(status);
        }
        for (i, p) in self.ports.iter().enumerate() {
            if std::mem::take(&mut self.dirty[i]) {
                if let Some((c, _)) = &p.hold {
                    c.held.store(true, Release)
                }
                EPOCH[i].fetch_add(1, Release);
            }
        }
    }
    fn release(&mut self, i: usize, status: UiDispatch) {
        if let Some((old, r)) = self.ports[i].hold.take() {
            old.cancel();
            old.held.store(false, Release);
            self.receipts.push((old.state.device, r, status));
        }
    }
    fn update(&mut self, slot: u8, window: Option<u64>) {
        let i = slot as usize;
        let p = &self.ports[i];
        let lost = p.connection.as_ref().is_some_and(|l| {
            l.retired.load(Acquire) || !snapshot(slot).is_ok_and(|d| d.id == p.device)
        });
        let release = p.hold.as_ref().is_some_and(|(c, _)| {
            c.releasing()
                || !snapshot(slot).is_ok_and(|d| d.opened)
                || window != Some(c.window)
                || !LIVE.get().is_some_and(|live| {
                    live.owns_world(c.state.world) && live.extension_world() == c.state.world
                })
        });
        if lost || release {
            self.begin(slot);
            let p = &mut self.ports[i];
            let result = p.stage(slot, (!lost).then_some(PadSample::default()));
            if lost {
                p.retire()
            }
            self.release(
                i,
                if result.is_ok() {
                    UiDispatch::Dispatched
                } else {
                    UiDispatch::Unknown
                },
            );
            return;
        }
        let Some((c, r)) = pad::take(slot, |c| p.ready(slot, c, window)) else {
            return;
        };
        self.begin(slot);
        match self.ports[i].apply(slot, &c) {
            Err(e) => {
                c.cancel();
                if matches!(c.action, PadAction::Connect) {
                    c.connection.retired.store(true, Release)
                }
                self.receipts
                    .push((c.state.device, r, UiDispatch::Rejected(e)));
            }
            Ok(()) => {
                self.release(i, UiDispatch::Dispatched);
                if c.sample() == PadSample::default() {
                    let device = if matches!(c.action, PadAction::Connect) {
                        self.ports[i].device
                    } else {
                        c.state.device
                    };
                    self.receipts.push((device, r, UiDispatch::Dispatched))
                } else {
                    self.ports[i].hold = Some((c, r))
                }
            }
        }
    }
    fn poll(&mut self, window: Option<u64>, ticks: u32) -> Option<Event> {
        if self.stream.events.is_empty() {
            self.finish();
            if std::mem::take(&mut self.stream.delivered) {
                return None;
            }
            for slot in [0, 1] {
                self.update(slot, window)
            }
            if self.dirty.contains(&true) {
                super::drain(&mut self.stream, ticks)
            }
        }
        if let Some(event) = super::pop_checked(&mut self.stream, |id| {
            // An ID taken by a physical device must never receive our
            // remaining edges. Preserve independent receipts for its peer.
            for (device, _, status) in &mut self.receipts {
                if *device == id as u64 {
                    *status = UiDispatch::Unknown
                }
            }
            for port in &self.ports {
                if port.device == id as u64
                    && let Some((c, r)) = &port.hold
                {
                    c.cancel();
                    let _ = r.set(UiDispatch::Unknown);
                }
            }
        }) {
            self.stream.delivered = true;
            Some(event)
        } else {
            self.finish();
            None
        }
    }
}
thread_local! {static BATCH:RefCell<Batch>=RefCell::default();}
pub(in crate::player::virtual_input) fn requested() -> bool {
    pad::requested()
        || BATCH.with_borrow(|b| {
            b.dirty.contains(&true) || b.ports.iter().any(|p| p.connection.is_some())
        })
}
pub(in crate::player::virtual_input) fn poll(window: Option<u64>, ticks: u32) -> Option<Event> {
    BATCH.with_borrow_mut(|b| b.poll(window, ticks))
}
