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
    pub(super) fn pointer(window: u32, ticks: u32, point: [i32; 2], step: PointerStep) -> Self {
        let mut e = Self([0; 56]);
        e.set(4, ticks as i32);
        e.set(8, window as i32);
        match step {
            PointerStep::Motion { previous, buttons } => {
                e.set(0, 0x400);
                e.set(16, buttons as i32);
                for i in 0..2 {
                    e.set(20 + i * 4, point[i]);
                    e.set(28 + i * 4, point[i] - previous[i]);
                }
            }
            PointerStep::Button {
                index,
                down,
                clicks,
            } => {
                e.set(0, if down { 0x401 } else { 0x402 });
                e.0[16..19].copy_from_slice(&[index, down.into(), clicks]);
                e.set(20, point[0]);
                e.set(24, point[1]);
            }
            PointerStep::Wheel(x, y) => {
                e.set(0, 0x403);
                for (i, value) in [x, y].into_iter().enumerate() {
                    e.set(16 + i * 4, value);
                    e.set(28 + i * 4, (value as f32).to_bits() as i32);
                    e.set(36 + i * 4, point[i]);
                }
            }
        }
        e
    }
    pub(super) fn text(window: u32, ticks: u32, text: &str) -> Option<Self> {
        if text.is_empty() || text.len() > 31 || text.contains('\0') {
            return None;
        }
        let mut e = Self([0; 56]);
        e.set(0, 0x303);
        e.set(4, ticks as i32);
        e.set(8, window as i32);
        e.0[12..12 + text.len()].copy_from_slice(text.as_bytes());
        Some(e)
    }
    fn set(&mut self, offset: usize, value: i32) {
        self.0[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
    }

    pub(super) fn key(
        window: u32,
        ticks: u32,
        scan: u16,
        code: i32,
        mods: u16,
        down: bool,
    ) -> Self {
        let mut e = Self([0; 56]);
        e.set(0, if down { 0x300 } else { 0x301 });
        e.set(4, ticks as i32);
        e.set(8, window as i32);
        e.0[12] = down.into();
        e.set(16, scan.into());
        e.set(20, code);
        e.0[24..26].copy_from_slice(&mods.to_ne_bytes());
        e
    }
}

pub(super) enum PointerStep {
    Motion { previous: [i32; 2], buttons: u8 },
    Button { index: u8, down: bool, clicks: u8 },
    Wheel(i32, i32),
}

#[derive(Default)]
pub(super) struct Stream {
    pub events: VecDeque<Event>,
    pub delivered: bool,
    buttons: BTreeSet<Button>,
    // A physical takeover lasts until the corresponding virtual hold ends.
    // Never restart that hold just because the user released first.
    taken: BTreeSet<Button>,
    point: [i32; 2],
}

impl Stream {
    /// A native edge can arrive after a raw batch was prepared but before
    /// its matching edge was returned by PollEvent.
    pub(super) fn takeover(&mut self, button: Button, down: bool) {
        if self.buttons.remove(&button) {
            self.taken.insert(button);
        }
        self.events.retain_mut(|event| {
            let kind = u32::from_ne_bytes(event.0[..4].try_into().unwrap());
            match (button, kind) {
                (Button::Key(scan), 0x300 | 0x301) => {
                    if u16::from_ne_bytes([event.0[16], event.0[17]]) == scan {
                        return false;
                    }
                    let mods = u16::from_ne_bytes([event.0[24], event.0[25]]);
                    let bit = modifier(button);
                    let active = if down { mods | bit } else { mods & !bit };
                    event.0[24..26].copy_from_slice(&active.to_ne_bytes());
                }
                (Button::Mouse(index), 0x401 | 0x402) => return event.0[16] != index,
                (Button::Mouse(index @ 1..=5), 0x400) => event.0[16] &= !(1 << (index - 1)),
                _ => {}
            }
            true
        });
    }

    /// A raw batch can span several polls. Forget undelivered downs so the
    /// next neutral frame releases only the prefix that reached the game.
    /// Keep queued ups and removal events for already published controls.
    pub(super) fn abandon(&mut self) {
        self.events.retain(|event| {
            let kind = u32::from_ne_bytes(event.0[..4].try_into().unwrap());
            match kind {
                0x300 => {
                    let scan = u16::from_ne_bytes(event.0[16..18].try_into().unwrap());
                    self.buttons.remove(&Button::Key(scan));
                    false
                }
                0x401 => {
                    self.buttons.remove(&Button::Mouse(event.0[16]));
                    false
                }
                // Disconnect stages controller neutral and removal. A
                // delayed add or press belongs to the retired connection.
                0x301 | 0x402 | 0x604 | 0x606 | 0x652 | 0x654 => true,
                _ => false,
            }
        });
    }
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

pub(super) fn modifier(button: Button) -> u16 {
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
        let e = match button {
            Button::Key(scan) => {
                let mods = self
                    .stream
                    .buttons
                    .iter()
                    .fold(self.modifiers, |m, &b| m | modifier(b));
                Event::key(
                    self.window,
                    self.ticks,
                    scan,
                    (self.keycode)(scan),
                    mods,
                    down,
                )
            }
            Button::Mouse(index) => Event::pointer(
                self.window,
                self.ticks,
                self.stream.point,
                PointerStep::Button {
                    index,
                    down,
                    clicks: 1,
                },
            ),
            Button::Gamepad(_) => return,
        };
        self.stream.events.push_back(e);
    }
    fn pulse(&mut self, pulse: &Pulse) {
        let e = match pulse {
            Pulse::Position(..) | Pulse::Relative(..) => {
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
                }
                let mut mask = 0;
                for b in &self.stream.buttons {
                    if let Button::Mouse(n @ 1..=5) = *b {
                        mask |= 1 << (n - 1);
                    }
                }
                Event::pointer(
                    self.window,
                    self.ticks,
                    self.stream.point,
                    PointerStep::Motion {
                        previous,
                        buttons: mask,
                    },
                )
            }
            Pulse::Wheel(x, y) => Event::pointer(
                self.window,
                self.ticks,
                self.stream.point,
                PointerStep::Wheel((*x).into(), (*y).into()),
            ),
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
        self.stream.taken.retain(|b| input.buttons.contains(b));
        self.stream.buttons.retain(|&b| !(self.physical)(b));
        for &button in &input.buttons {
            if (self.physical)(button) {
                self.stream.taken.insert(button);
            }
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
            .filter(|&b| !matches!(b, Button::Gamepad(_)) && !self.stream.taken.contains(b))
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
