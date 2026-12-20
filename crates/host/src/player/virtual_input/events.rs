//! SDL 2 event records returned only to the current renderer's PollEvent.
//! Neither the shared keyboard state nor the system pointer is writable here.
use crate::{
    DispatchError,
    input::{Button, Context, InputBoundary, Pulse, VirtualFrame},
};
use std::collections::{BTreeSet, VecDeque};

#[derive(Clone, Debug)]
pub(super) struct Event(pub [u8; 56]);
impl Event {
    fn set(&mut self, offset: usize, value: i32) {
        self.0[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
    }
}

#[derive(Default)]
pub(super) struct Stream {
    pub events: VecDeque<Event>,
    pub delivered: bool,
    buttons: BTreeSet<Button>,
    point: [i32; 2],
}

pub(super) struct Boundary<'a> {
    pub context: &'a Context,
    pub number: u64,
    pub window: u32,
    pub ticks: u32,
    pub size: [i32; 2],
    pub stream: &'a mut Stream,
    pub keycode: &'a dyn Fn(u16) -> i32,
    pub physical: &'a dyn Fn(Button) -> bool,
    pub modifiers: u16,
}

fn modifier(button: Button) -> u16 {
    match button {
        Button::Key(key @ 224..=231) => {
            [64, 1, 256, 1024, 128, 2, 512, 2048][usize::from(key - 224)]
        }
        _ => 0,
    }
}

impl Boundary<'_> {
    fn event(&self, kind: i32) -> Event {
        let mut e = Event([0; 56]);
        e.set(0, kind);
        e.set(4, self.ticks as i32);
        e.set(8, self.window as i32);
        e
    }
    fn transition(&mut self, button: Button, down: bool) {
        if down {
            self.stream.buttons.insert(button);
        } else {
            self.stream.buttons.remove(&button);
        }
        if (self.physical)(button) {
            return;
        }
        let e = match button {
            Button::Key(scan) => {
                let mut e = self.event(if down { 0x300 } else { 0x301 });
                e.0[12] = down.into();
                e.set(16, scan.into());
                e.set(20, (self.keycode)(scan));
                let mods = self
                    .stream
                    .buttons
                    .iter()
                    .fold(self.modifiers, |m, &b| m | modifier(b));
                e.0[24..26].copy_from_slice(&mods.to_ne_bytes());
                e
            }
            Button::Mouse(index) => {
                let mut e = self.event(if down { 0x401 } else { 0x402 });
                e.0[16] = index;
                e.0[17] = down.into();
                e.0[18] = 1;
                e.set(20, self.stream.point[0]);
                e.set(24, self.stream.point[1]);
                e
            }
            Button::Gamepad(_) => return,
        };
        self.stream.events.push_back(e);
    }
    fn pulse(&mut self, pulse: &Pulse) {
        let e = match pulse {
            Pulse::Position(..) | Pulse::Relative(..) => {
                let mut e = self.event(0x400);
                let previous = self.stream.point;
                for axis in 0..2 {
                    let upper = self.size[axis] - 1;
                    let point = if let Pulse::Position(x, y) = pulse {
                        ((i64::from([*x, *y][axis]) * i64::from(upper) + 32767) / 65535) as i32
                    } else if let Pulse::Relative(x, y) = pulse {
                        previous[axis]
                            .saturating_add([*x, *y][axis])
                            .clamp(0, upper)
                    } else {
                        unreachable!()
                    };
                    self.stream.point[axis] = point;
                    e.set(20 + axis * 4, point);
                    e.set(28 + axis * 4, point - previous[axis]);
                }
                let mut mask = 0;
                for b in &self.stream.buttons {
                    if let Button::Mouse(n @ 1..=5) = *b {
                        mask |= 1 << (n - 1);
                    }
                }
                e.set(16, mask);
                e
            }
            Pulse::Wheel(x, y) => {
                let mut e = self.event(0x403);
                e.set(16, (*x).into());
                e.set(20, (*y).into());
                e.set(28, f32::from(*x).to_bits() as i32);
                e.set(32, f32::from(*y).to_bits() as i32);
                e.set(36, self.stream.point[0]);
                e.set(40, self.stream.point[1]);
                e
            }
            Pulse::Text(text) => {
                let mut e = self.event(0x303);
                e.0[12..12 + text.len()].copy_from_slice(text.as_bytes());
                e
            }
        };
        self.stream.events.push_back(e);
    }
}

impl InputBoundary for Boundary<'_> {
    fn context(&self) -> &Context {
        self.context
    }
    fn frame_number(&self) -> u64 {
        self.number
    }
    fn supports_text(&self) -> bool {
        true
    }
    fn publish_virtual(&mut self, input: &VirtualFrame) -> Result<(), DispatchError> {
        if self.size.iter().any(|&n| n <= 0)
            || input
                .pulses
                .iter()
                .any(|p| matches!(p, Pulse::Text(s) if s.len() > 31 || s.contains('\0')))
        {
            return Err(DispatchError::Rejected("Unsupported SDL event".into()));
        }
        super::pad::publish(self.context.player, input)?;
        if self.context.player != 0 {
            return Ok(());
        }
        let mut up: Vec<_> = self
            .stream
            .buttons
            .difference(&input.buttons)
            .copied()
            .collect();
        let mut down: Vec<_> = input
            .buttons
            .difference(&self.stream.buttons)
            .filter(|b| !matches!(b, Button::Gamepad(_)))
            .copied()
            .collect();
        up.sort_by_key(|&b| modifier(b) != 0);
        down.sort_by_key(|&b| modifier(b) == 0);
        for b in up {
            self.transition(b, false);
        }
        for p in &input.pulses {
            self.pulse(p);
        }
        for b in down {
            self.transition(b, true);
        }
        Ok(())
    }
}
