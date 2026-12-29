//! The retail SDL exposes virtual joystick functions but has no virtual
//! driver. Append private controllers through its public dynamic API.
//! SDL keeps exclusive ownership of native handles, indices and events.
mod dispatch;
pub(in crate::player) mod public;
#[cfg(test)]
mod tests;
use super::events::{Event, Stream};
use crate::{
    DispatchError,
    input::{Axis, Button, VirtualFrame},
};
pub(in crate::player) use dispatch::install;
use serde_json::{Value, json};
use std::sync::{Mutex, MutexGuard};

const BUTTONS: usize = 21;
const AXES: [Axis; 6] = [
    Axis::LeftX,
    Axis::LeftY,
    Axis::RightX,
    Axis::RightY,
    Axis::LeftTrigger,
    Axis::RightTrigger,
];
// Each controller and joystick gets a distinct, aligned opaque address
// in immutable Host storage. An address is never recycled in this process.
// No address received from an application is dereferenced to identify it.
static HANDLES: [[u64; 2]; 4096] = [[0; 2]; 4096];
const FIRST_INSTANCE: i32 = 0x6700_0000;

#[derive(Default, Clone, Copy)]
struct Sample {
    buttons: [u8; BUTTONS],
    axes: [i16; 6],
}
impl Sample {
    fn read(input: &VirtualFrame) -> Result<Self, DispatchError> {
        let mut sample = Self::default();
        for &b in &input.buttons {
            if let Button::Gamepad(key) = b {
                *sample.buttons.get_mut(usize::from(key)).ok_or_else(|| {
                    DispatchError::Rejected("SDL gamepad button outside 0..20".into())
                })? = 1;
            }
        }
        for (i, axis) in AXES.iter().enumerate() {
            let value = input.axes.get(axis).copied().unwrap_or_default();
            if value == i16::MIN || (i >= 4 && value < 0) {
                return Err(DispatchError::Rejected("Invalid SDL axis value".into()));
            }
            sample.axes[i] = value;
        }
        Ok(sample)
    }
    fn joystick_axis(&self, index: i32) -> i16 {
        let Some(&axis) = self.axes.get(index as usize) else {
            return 0;
        };
        if index < 4 {
            return axis;
        }
        // SDL joystick triggers span the full signed range. Controller
        // triggers use 0..32767. Keep both endpoints exact.
        (i32::from(i16::MIN) + (i64::from(axis) * 65535 / 32767) as i32) as i16
    }
}

struct Device {
    player: u32,
    public: bool,
    sdl_player: i32,
    serial: usize,
    announced: bool,
    controllers: u32,
    joysticks: u32,
    current: Sample,
    next: Sample,
}
impl Device {
    fn instance(&self) -> i32 {
        FIRST_INSTANCE + self.serial as i32
    }
    fn status(&self) -> Value {
        json!({"player":self.player,"attached":true,"announced":self.announced,
            "instance":self.instance(),"opened":self.controllers != 0,
            "buttons":self.current.buttons,"axes":self.current.axes})
    }
    fn apply(&mut self, stream: &mut Stream, ticks: u32) {
        let id = self.instance();
        for (i, &axis) in self.next.axes.iter().enumerate() {
            if self.current.axes[i] != axis {
                let mut controller = event(0x650, ticks, id);
                controller.0[12] = i as u8;
                controller.0[16..18].copy_from_slice(&axis.to_ne_bytes());
                stream.events.push_back(controller);
                let mut joystick = event(0x600, ticks, id);
                joystick.0[12] = i as u8;
                joystick.0[16..18]
                    .copy_from_slice(&self.next.joystick_axis(i as i32).to_ne_bytes());
                stream.events.push_back(joystick);
            }
        }
        for (i, &down) in self.next.buttons.iter().enumerate() {
            if self.current.buttons[i] != down {
                for ty in [0x652, 0x604] {
                    let mut button = event(ty - u32::from(down), ticks, id);
                    button.0[12] = i as u8;
                    button.0[13] = down;
                    stream.events.push_back(button);
                }
            }
        }
        self.current = self.next;
    }
}

fn event(ty: u32, ticks: u32, which: i32) -> Event {
    let mut record = Event([0; 56]);
    record.0[..4].copy_from_slice(&ty.to_ne_bytes());
    record.0[4..8].copy_from_slice(&ticks.to_ne_bytes());
    record.0[8..12].copy_from_slice(&which.to_ne_bytes());
    record
}

#[derive(Default)]
struct Devices {
    next_serial: usize,
    live: Vec<Device>,
    retiring: Vec<Device>,
}
impl Devices {
    fn attach(&mut self, player: u32) -> Result<Value, String> {
        if player > 1 || self.live.iter().any(|d| d.player == player) {
            return Err("Invalid or occupied SDL controller slot".into());
        }
        if self.next_serial == HANDLES.len() {
            return Err("SDL session controller identity space exhausted".into());
        }
        let device = Device {
            player,
            public: false,
            sdl_player: -1,
            serial: self.next_serial,
            announced: false,
            controllers: 0,
            joysticks: 0,
            current: Sample::default(),
            next: Sample::default(),
        };
        let state = device.status();
        self.next_serial += 1;
        self.live.push(device);
        Ok(state)
    }
    fn detach(&mut self, player: u32) -> Result<Value, String> {
        let index = self
            .live
            .iter()
            .position(|p| p.player == player)
            .ok_or("No SDL controller attached for this player")?;
        let mut old = self.live.remove(index);
        let reply = json!({"player":player, "attached":false,"instance":old.instance()});
        if old.announced {
            old.next = Sample::default();
            self.retiring.push(old);
        }
        Ok(reply)
    }
    fn disconnect(&mut self) {
        for player in [0, 1] {
            if self.live.iter().any(|d| !d.public && d.player == player) {
                let _ = self.detach(player);
            }
        }
    }
    fn drain(&mut self, stream: &mut Stream, ticks: u32) {
        for mut old in self.retiring.drain(..) {
            old.apply(stream, ticks);
            for kind in [0x654, 0x606] {
                stream.events.push_back(event(kind, ticks, old.instance()));
            }
        }
        for device in &mut self.live {
            if !device.announced {
                device.announced = true;
                // Keep the instance until pop. The native list can change
                // between the controller and joystick add notifications.
                for kind in [0x653, 0x605] {
                    stream
                        .events
                        .push_back(event(kind, ticks, device.instance()));
                }
            }
            device.apply(stream, ticks);
        }
    }
}

fn devices() -> MutexGuard<'static, Devices> {
    static DEVICES: Mutex<Devices> = Mutex::new(Devices {
        next_serial: 0,
        live: Vec::new(),
        retiring: Vec::new(),
    });
    DEVICES.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub(super) fn status(player: u32) -> Value {
    let mut state = devices()
        .live
        .iter()
        .find(|d| !d.public && d.player == player)
        .map_or_else(
            || json!({"attached":false,"opened":false,"player":player}),
            Device::status,
        );
    state["source"] = json!("GateKit SDL virtual controller");
    if let Err(error) = dispatch::available() {
        state["unavailable"] = json!(error);
    }
    state
}
pub(super) fn attach(player: u32) -> Result<Value, String> {
    attach_as(player, false)
}
fn attach_public(player: u32) -> Result<Value, String> {
    attach_as(player, true)
}
fn attach_as(player: u32, public: bool) -> Result<Value, String> {
    dispatch::available()?;
    let native = dispatch::native()?;
    let mut state = devices();
    while state.next_serial < HANDLES.len()
        && native
            .ids
            .contains(&(FIRST_INSTANCE + state.next_serial as i32))
    {
        state.next_serial += 1;
    }
    let reply = state.attach(player)?;
    state.live.last_mut().unwrap().public = public;
    Ok(reply)
}
pub(super) fn detach(player: u32) -> Result<Value, String> {
    let mut state = devices();
    if state.live.iter().any(|d| d.public && d.player == player) {
        return Err("Controller belongs to an InAPI client".into());
    }
    state.detach(player)
}
pub(super) fn disconnect() {
    devices().disconnect();
}
pub(super) fn publish(player: u32, frame: &VirtualFrame) -> Result<(), DispatchError> {
    let sample = Sample::read(frame)?;
    let mut state = devices();
    if let Some(device) = state
        .live
        .iter_mut()
        .find(|p| !p.public && p.player == player && p.controllers > 0)
    {
        device.next = sample;
    } else if !frame.axes.is_empty() || sample.buttons.contains(&1) {
        return Err(DispatchError::Rejected("SDL controller not open".into()));
    }
    Ok(())
}
pub(super) fn drain(stream: &mut Stream, ticks: u32) {
    let active = !devices().live.is_empty();
    if active
        && dispatch::available()
            .and_then(|()| dispatch::native())
            .is_err()
    {
        let mut state = devices();
        for player in [0, 1] {
            let _ = state.detach(player);
        }
    }
    devices().drain(stream, ticks);
}
pub(super) fn pop(stream: &mut Stream) -> Option<Event> {
    pop_checked(stream, |_| {})
}
fn pop_checked(stream: &mut Stream, mut missed: impl FnMut(i32)) -> Option<Event> {
    while let Some(mut event) = stream.events.pop_front() {
        let kind = u32::from_ne_bytes(event.0[..4].try_into().unwrap());
        if !matches!(kind, 0x600..=0x606 | 0x650..=0x654) {
            return Some(event);
        }
        let id = i32::from_ne_bytes(event.0[8..12].try_into().unwrap());
        let Ok(native) = dispatch::native() else {
            missed(id);
            continue;
        };
        if native.ids.contains(&id) {
            missed(id);
            continue;
        }
        if matches!(kind, 0x653 | 0x605) {
            let Some(position) = devices()
                .live
                .iter()
                .filter(|d| d.announced)
                .position(|d| d.instance() == id)
            else {
                missed(id);
                continue;
            };
            let Some(index) = native.count.checked_add(position as i32) else {
                missed(id);
                continue;
            };
            event.0[8..12].copy_from_slice(&index.to_ne_bytes());
        }
        return Some(event);
    }
    None
}
