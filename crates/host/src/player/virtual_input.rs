//! Session-local input. Only the SDL thread publishes or clears a virtual frame.
mod events;
pub(super) mod pad;
pub(super) mod sdl;
#[cfg(test)]
mod tests;
use super::{
    LAUNCH,
    developer::input::{Action, Request},
};
use crate::input::{Axis, Button, Command, Context, Lease, Pulse, Router};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
};

thread_local! {
    static SURFACE: RefCell<Option<[Surface; 2]>> = const { RefCell::new(None) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

fn next_generation() -> Result<u64, &'static str> {
    let generation = GENERATION
        .get()
        .checked_add(1)
        .ok_or("Surface generation exhausted")?;
    GENERATION.set(generation);
    Ok(generation)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Control {
    Button(Button),
    Axis(Axis),
}

struct Surface {
    context: Context,
    router: Router,
    frame: u64,
    held: BTreeMap<Control, (Lease, u64)>,
    pulses: Vec<Lease>,
    pixels: [i32; 2],
    stream: events::Stream,
    window: u32,
    identity: usize,
    active: bool,
}

impl Surface {
    fn renew(&mut self) -> Result<(), &'static str> {
        self.release();
        self.context.generation = next_generation()?;
        self.router = Router::new(self.context.clone())?;
        Ok(())
    }

    fn release(&mut self) {
        self.router
            .cancel_package("gatekit/inspector", self.context.generation);
        self.held.clear();
        self.pulses.clear();
    }

    fn submit(&mut self, commands: Vec<Command>, frames: u16) -> Result<Value, String> {
        let controller = pad::status(self.context.player)["opened"] == true;
        for command in &commands {
            command.validate()?;
            match command {
                Command::Hold(b) | Command::Release(b) => match b {
                    Button::Key(4..=231) | Button::Mouse(1..=5) if self.context.player == 0 => {}
                    Button::Gamepad(0..=20) if controller => {}
                    _ => return Err("Unsupported button on this SDL surface".into()),
                },
                Command::Axis(..) if controller => {}
                Command::Axis(..) => return Err("No open controller for this player".into()),
                Command::Pulse(_) if self.context.player != 0 => {
                    return Err("Only player zero owns the window pointer and keyboard".into());
                }
                Command::Pulse(Pulse::Text(s)) if s.contains('\0') || s.len() > 31 => {
                    return Err("An SDL text event accepts at most 31 UTF-8 bytes".into());
                }
                Command::Pulse(_) => {}
            }
        }
        let frame = self.frame.checked_add(1).ok_or("Frame counter exhausted")?;
        let deadline = frame
            .checked_add(u64::from(frames))
            .ok_or("Lease overflow")?;
        for command in commands {
            let key = match command {
                Command::Hold(button) | Command::Release(button) => Some(Control::Button(button)),
                Command::Axis(axis, _) => Some(Control::Axis(axis)),
                Command::Pulse(_) => None,
            };
            if let Some(control) = key
                && let Some((old, _)) = self.held.remove(&control)
            {
                self.router.cancel(old);
            }
            if matches!(command, Command::Release(_) | Command::Axis(_, 0)) {
                continue;
            }
            let lease =
                self.router
                    .acquire("gatekit/inspector", self.context.generation, deadline)?;
            self.router.queue(lease, command)?;
            if let Some(button) = key {
                self.held.insert(button, (lease, deadline));
            } else {
                self.pulses.push(lease);
            }
        }
        Ok(json!({"queued_for":frame,"expires_before":deadline}))
    }
}

pub(super) fn apply(request: Request) -> Result<Value, String> {
    let plan = LAUNCH
        .get()
        .and_then(Option::as_ref)
        .ok_or("No live session")?;
    if !plan.startup.developer || request.player > 1 {
        return Err("No developer input surface for this local player".into());
    }
    SURFACE.with(|slot| {
        let mut guard = slot.try_borrow_mut().map_err(|_| "Reentrant input call")?;
        let surface = &mut guard.as_mut().ok_or("No active SDL surface")?[request.player as usize];
        let ctx = &surface.context;
        if matches!(request.action, Action::State) {
            let controller = pad::status(ctx.player);
            let mut capabilities = if ctx.player == 0 {
                vec!["key", "mouse", "wheel", "text"]
            } else {
                vec![]
            };
            if controller["opened"] == true {
                capabilities.extend(["gamepad", "axis"]);
            }
            return Ok(json!({
                "player":ctx.player,"surface":ctx.surface,"generation":ctx.generation,
                "frame":surface.frame,"size":surface.pixels,"held":surface.held.len(),
                "source":"SDL events","background":plan.startup.inactive,"active":surface.active,
                "controller":controller,"capabilities":capabilities
            }));
        }
        if request.surface != ctx.surface || request.generation != ctx.generation {
            return Err("Expired SDL surface".into());
        }
        if !matches!(request.action, Action::Release | Action::Detach) {
            if super::developer::panel::is_open() || super::equipment::panel_open() {
                return Err("Close the Host panel before sending game input".into());
            }
            if sdl::occupied() {
                return Err("InAPI is using the keyboard or mouse".into());
            }
        }
        match request.action {
            Action::Attach | Action::Detach => {
                let mut result = if matches!(request.action, Action::Attach) {
                    if !surface.active {
                        return Err("Input surface lost focus".into());
                    }
                    pad::attach(request.player)?
                } else {
                    pad::detach(request.player)?
                };
                surface.renew()?;
                result["generation"] = json!(surface.context.generation);
                Ok(result)
            }
            Action::Submit { commands, frames } if surface.active => {
                surface.submit(commands, frames)
            }
            Action::Submit { .. } => Err("Input surface lost focus".into()),
            Action::Release => {
                surface.release();
                Ok(json!({"release_queued":true}))
            }
            Action::Mode { gamepad } => {
                Err(format!("No verified engine mode provider for {gamepad:?}"))
            }
            Action::State => unreachable!(),
        }
    })
}

pub(super) fn disconnect() {
    pad::disconnect();
    SURFACE.with(|slot| {
        if let Ok(mut state) = slot.try_borrow_mut()
            && let Some(players) = state.as_mut()
        {
            for surface in players {
                surface.stream.abandon();
                let _ = surface.renew();
            }
        }
    });
}
