//! Offline game-loop fixture for the package-facing layout policy contract.
use gatekit_host::{DispatchError, input::*};
use serde_json::{Value, json};

const NAME: &str = "layout-lock";
const CARD: &str = "fixture.host.layout-lock";

struct Game {
    arbiter: ModeArbiter,
    ingress: ModeIngress,
    ui: Context,
    drawn: EngineMode,
    frame: u64,
    physical_presses: usize,
    pointer_down: bool,
    clicks: usize,
    scroll_position: i32,
}

impl Game {
    fn checkpoint(&self, event: &str) -> Value {
        let policy = match self.arbiter.policy() {
            ModePolicy::Auto => json!("Auto"),
            ModePolicy::Locked(mode) => json!({ "locked": mode }),
        };
        json!({
            "event": event,
            "frame": self.frame,
            "policy": policy,
            "active": self.arbiter.active(),
            "drawn": self.drawn,
            "generation": self.ui.generation,
            "fixture_presses": self.physical_presses,
            "virtual_clicks": self.clicks,
            "scroll": self.scroll_position,
        })
    }

    fn render_next_frame(&mut self) -> Result<(), String> {
        self.frame += 1;
        self.arbiter.tick(self.frame)?;
        self.drawn = self.arbiter.active();
        self.ui = self.arbiter.context().clone();
        self.ingress = self.arbiter.ingress();
        Ok(())
    }

    fn sample(&self) -> ModeSample {
        ModeSample {
            context: self.ui.clone(),
            frame: self.frame,
            revision: self.arbiter.revision(),
            active: self.arbiter.active(),
            ui_mode: self.drawn,
        }
    }

    fn physical_press(&mut self, button: Button) -> Result<(), String> {
        self.physical_presses += 1;
        self.arbiter
            .activity(&self.ingress, self.frame, &DeviceActivity::Press(button))?;
        Ok(())
    }

    // Each command in this fixture uses a single-frame lease for the currently
    // drawn surface. The lock owner persists separately across layout changes.
    fn input_frame(&mut self, command: Command) -> Result<(), String> {
        let mut router = Router::new(self.ui.clone())?;
        let lease = router.acquire(NAME, 1, self.frame + 1)?;
        let tickets = router.package_input(lease)?.stage(&[command])?;
        let report = router.dispatch(self)?;
        if report.publication.is_ok() && report.tickets == [(tickets[0], Outcome::Applied)] {
            Ok(())
        } else {
            Err("Fixture input publication failed".into())
        }
    }

    fn scroll(&mut self) -> Result<(), String> {
        let before = self.scroll_position;
        self.input_frame(Command::Pulse(Pulse::Wheel(0, 1)))?;
        if self.scroll_position != before + 1 {
            return Err("Fixture viewport did not consume the virtual wheel command".into());
        }
        Ok(())
    }

    fn pointer(&mut self, down: bool) -> Result<(), String> {
        let button = Button::Mouse(1);
        self.input_frame(if down {
            Command::Hold(button)
        } else {
            Command::Release(button)
        })?;
        if self.pointer_down != down {
            return Err("Fixture did not receive virtual pointer state".into());
        }
        Ok(())
    }

    fn expect(&self, policy: ModePolicy, mode: EngineMode) -> Result<(), String> {
        if self.arbiter.policy() != policy || self.arbiter.active() != mode || self.drawn != mode {
            return Err(format!(
                "Unexpected policy or rendered layout at frame {}",
                self.frame
            ));
        }
        Ok(())
    }
}

impl InputBoundary for Game {
    fn context(&self) -> &Context {
        &self.ui
    }
    fn frame_number(&self) -> u64 {
        self.frame
    }
    fn supports_text(&self) -> bool {
        false
    }
    fn publish_virtual(&mut self, frame: &VirtualFrame) -> Result<(), DispatchError> {
        let button = Button::Mouse(1);
        let down = frame.buttons.contains(&button);
        if down != self.pointer_down {
            self.pointer_down = down;
            let event = if down {
                self.clicks += 1;
                DeviceActivity::Press(button)
            } else {
                DeviceActivity::Release(button)
            };
            self.arbiter
                .activity(&self.ingress, self.frame, &event)
                .map_err(|e| DispatchError::Rejected(e.into()))?;
        }
        for pulse in &frame.pulses {
            if let Pulse::Wheel(_, y) = pulse {
                self.scroll_position += i32::from(*y);
                self.arbiter
                    .activity(&self.ingress, self.frame, &DeviceActivity::MouseWheel)
                    .map_err(|e| DispatchError::Rejected(e.into()))?;
            }
        }
        Ok(())
    }
}

impl ModeBoundary for Game {
    fn origin(&self) -> ModeOrigin {
        ModeOrigin::Fixture
    }
    fn read(&mut self, _: &Context) -> Result<ModeSample, DispatchError> {
        Ok(self.sample())
    }
    fn read_policy(&mut self, _: &Context) -> Result<(ModeSample, ModePolicy), DispatchError> {
        Ok((self.sample(), self.arbiter.policy()))
    }
    fn compare_request(
        &mut self,
        _: &ModeSample,
        _: EngineMode,
        _: u64,
    ) -> Result<ModeStamp, DispatchError> {
        Err(DispatchError::Rejected(
            "This fixture exercises layout locking".into(),
        ))
    }
    fn compare_release(
        &mut self,
        _: &Context,
        _: ModeStamp,
        _: EngineMode,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        Err(DispatchError::Rejected(
            "This fixture exercises layout unlocking".into(),
        ))
    }
    fn compare_lock(
        &mut self,
        prior: &ModeSample,
        mode: EngineMode,
        expiry: u64,
    ) -> Result<ModeStamp, DispatchError> {
        self.arbiter.lock(prior, mode, expiry)
    }
    fn compare_unlock(
        &mut self,
        scope: &Context,
        stamp: ModeStamp,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        self.arbiter.unlock(scope, stamp)
    }
}

pub fn run() -> Result<Value, String> {
    use EngineMode::{Gamepad, KeyboardMouse};
    use ModePolicy::{Auto, Locked};
    let ui = Context {
        profile: "layout-fixture".into(),
        session: "offline".into(),
        player: 1,
        surface: "menu".into(),
        generation: 1,
    };
    let arbiter = ModeArbiter::new(ui.clone(), KeyboardMouse, 3000)?;
    let ingress = arbiter.ingress();
    let mut game = Game {
        arbiter,
        ingress,
        ui,
        drawn: KeyboardMouse,
        frame: 1,
        physical_presses: 0,
        pointer_down: false,
        clicks: 0,
        scroll_position: 0,
    };
    game.expect(Auto, KeyboardMouse)?;
    let mut timeline = vec![game.checkpoint("baseline")];
    game.physical_press(Button::Gamepad(1))?;
    game.render_next_frame()?;
    game.expect(Auto, Gamepad)?;
    timeline.push(game.checkpoint("automatic after fixture gamepad press"));
    game.pointer(true)?;
    game.render_next_frame()?;
    game.expect(Auto, KeyboardMouse)?;
    timeline.push(game.checkpoint("automatic after virtual mouse press"));
    game.pointer(false)?;

    let mut owner = Router::new(game.ui.clone())?;
    let lease = owner.acquire(NAME, 1, 24)?;
    let ticket = owner.package_input(lease)?.lock_mode(Gamepad, 8)?;
    let advance = |owner: &mut Router, game: &mut Game| {
        let frame = game.frame;
        owner
            .advance_mode(Some(game), frame)
            .cloned()
            .map_err(str::to_owned)
    };
    if advance(&mut owner, &mut game)?.state != ModeState::Pending {
        return Err("Missing pending layout lock".into());
    }
    game.render_next_frame()?;
    let locked = advance(&mut owner, &mut game)?;
    game.expect(Locked(Gamepad), Gamepad)?;
    if locked.state != ModeState::Observed || locked.ticket != ticket.0 {
        return Err("Layout lock unobserved".into());
    }
    timeline.push(game.checkpoint("package lock observed"));
    game.physical_press(Button::Key(4))?;
    game.pointer(true)?;
    game.render_next_frame()?;
    game.expect(Locked(Gamepad), Gamepad)?;
    timeline
        .push(game.checkpoint("opposing fixture keyboard press and virtual mouse click delivered"));
    game.pointer(false)?;
    game.render_next_frame()?;
    game.scroll()?;
    game.render_next_frame()?;
    game.expect(Locked(Gamepad), Gamepad)?;
    timeline.push(game.checkpoint("virtual wheel delivered under lock"));
    let input = owner.package_input(lease)?;
    let receipt = input.mode_receipt().ok_or("Missing package lock receipt")?;
    if !receipt.locked_request
        || receipt.ticket != ticket
        || receipt.observed_policy != Some(Locked(Gamepad))
    {
        return Err("Package did not observe the requested layout lock".into());
    }
    input.release_mode()?;
    if advance(&mut owner, &mut game)?.release != ReleaseState::Pending {
        return Err("Missing pending unlock".into());
    }
    game.render_next_frame()?;
    let unlocked = advance(&mut owner, &mut game)?;
    game.expect(Auto, Gamepad)?;
    if unlocked.release != ReleaseState::Observed {
        return Err("Automatic policy unobserved".into());
    }
    timeline.push(game.checkpoint("package unlock observed"));
    game.pointer(true)?;
    game.render_next_frame()?;
    game.expect(Auto, KeyboardMouse)?;
    timeline.push(game.checkpoint("next virtual mouse press switched layout"));
    game.pointer(false)?;
    if game.physical_presses != 2 || game.clicks != 3 || game.scroll_position != 1 {
        return Err("Unexpected delivery totals".into());
    }
    Ok(json!({
        "version": 1,
        "fixture": CARD,
        "authority": "Fixture",
        "renderer": null,
        "package": format!("{NAME}@1"),
        "context": locked.context,
        "ticket": locked.ticket,
        "lock": locked.state,
        "release": unlocked.release,
        "timeline": timeline,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opposite_inputs_reach_locked_layout_and_unlock_restores_arbitration() {
        let report = run().unwrap();
        assert_eq!(report["fixture"], CARD);
        assert_eq!(report["authority"], "Fixture");
        assert!(report["renderer"].is_null());
        assert_eq!(report["lock"], "Observed");
        assert_eq!(report["release"], "Observed");
        let timeline = report["timeline"].as_array().unwrap();
        assert_eq!(timeline.len(), 8);
        let expected = [
            ("baseline", "KeyboardMouse", false),
            ("automatic after fixture gamepad press", "Gamepad", false),
            (
                "automatic after virtual mouse press",
                "KeyboardMouse",
                false,
            ),
            ("package lock observed", "Gamepad", true),
            (
                "opposing fixture keyboard press and virtual mouse click delivered",
                "Gamepad",
                true,
            ),
            ("virtual wheel delivered under lock", "Gamepad", true),
            ("package unlock observed", "Gamepad", false),
            (
                "next virtual mouse press switched layout",
                "KeyboardMouse",
                false,
            ),
        ];
        for (row, (event, mode, locked)) in timeline.iter().zip(expected) {
            assert_eq!(row["event"], event);
            assert_eq!(row["active"], mode);
            assert_eq!(row["drawn"], mode);
            if locked {
                assert_eq!(row["policy"]["locked"], mode);
            } else {
                assert_eq!(row["policy"], "Auto");
            }
        }
        assert_eq!(timeline[4]["fixture_presses"], 2);
        assert_eq!(timeline[4]["virtual_clicks"], 2);
        assert_eq!(timeline[5]["scroll"], 1);
        assert_eq!(timeline[7]["virtual_clicks"], 3);
    }

    #[test]
    fn replay_preserves_every_transition() {
        assert_eq!(run().unwrap(), run().unwrap());
    }
}
