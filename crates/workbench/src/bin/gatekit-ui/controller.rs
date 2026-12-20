//! One package exercises both services against an explicitly offline engine.
use gatekit_host::{
    DispatchError,
    input::*,
    ui::{self, Adapter},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const NAME: &str = "controller-navigator";
const CARD: &str = "fixture.host.controller-navigation";

struct Fixture {
    sample: ModeSample,
    target: Option<(ModeStamp, EngineMode)>,
    tree_revision: u64,
    opening: bool,
    opened: bool,
}

impl Fixture {
    fn advance(&mut self) {
        self.sample.frame += 1;
        if let Some((stamp, mode)) = self.target.take() {
            self.sample.revision = stamp.revision;
            self.sample.context.generation = stamp.ui_generation;
            self.sample.active = mode;
            self.sample.ui_mode = mode;
            self.tree_revision += 1;
        }
        if self.opening {
            self.opening = false;
            self.opened = true;
            self.tree_revision += 1;
        }
    }
    fn schedule(&mut self, mode: EngineMode) -> ModeStamp {
        let stamp = ModeStamp {
            revision: self.sample.revision + 1,
            ui_generation: self.sample.context.generation + 1,
        };
        self.target = Some((stamp, mode));
        stamp
    }
}
impl ModeBoundary for Fixture {
    fn origin(&self) -> ModeOrigin {
        ModeOrigin::Fixture
    }
    fn read(&mut self, _: &Context) -> Result<ModeSample, DispatchError> {
        Ok(self.sample.clone())
    }
    fn compare_request(
        &mut self,
        prior: &ModeSample,
        mode: EngineMode,
        _: u64,
    ) -> Result<ModeStamp, DispatchError> {
        if prior != &self.sample || self.target.is_some() {
            return Err(DispatchError::Rejected("Fixture revision changed".into()));
        }
        Ok(self.schedule(mode))
    }
    fn compare_release(
        &mut self,
        _: &Context,
        owned: ModeStamp,
        mode: EngineMode,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        if self.sample.revision != owned.revision
            || self.sample.context.generation != owned.ui_generation
        {
            return Ok(None);
        }
        Ok(Some(self.schedule(mode)))
    }
}
impl Adapter for Fixture {
    fn snapshot(&self) -> Result<ui::Snapshot, ui::Failure> {
        let c = &self.sample.context;
        let gamepad = self.sample.ui_mode == EngineMode::Gamepad;
        let scope = ui::Surface {
            profile: c.profile.clone(),
            process_instance: c.session.clone(),
            build: "offline-controller-fixture".into(),
            surface: c.surface.clone(),
            player: c.player,
            generation: c.generation,
            input_mode: if gamepad { "gamepad" } else { "keyboard_mouse" }.into(),
        };
        let button = ui::Node {
            id: 1,
            parent: None,
            role: "LSButton".into(),
            key: Some(
                if gamepad {
                    "LoadButton"
                } else {
                    "LoadGameButton"
                }
                .into(),
            ),
            text: None,
            visible: Some(true),
            enabled: Some(true),
            selected: None,
            bounds: None,
            actions: BTreeSet::from(["activate".into()]),
            command: Some("{Binding CustomEvent}".into()),
            command_parameter: Some("LoadGameOpen".into()),
            parameter_binding: None,
        };
        let mut nodes = vec![button];
        if self.opened {
            nodes.push(ui::Node {
                id: 2,
                parent: None,
                role: "Panel".into(),
                key: Some("load-game".into()),
                text: None,
                visible: Some(true),
                enabled: Some(true),
                selected: None,
                bounds: None,
                actions: BTreeSet::new(),
                command: None,
                command_parameter: None,
                parameter_binding: None,
            });
        }
        ui::Snapshot::new(
            scope,
            self.tree_revision,
            self.sample.frame,
            ui::Authority::Fixture,
            None,
            nodes,
        )
    }
    fn active_surface(&self, player: u32) -> Result<ui::Snapshot, ui::Failure> {
        if self.sample.context.player != player {
            return Err(ui::Failure::Stale);
        }
        self.snapshot()
    }
    fn apply_checked(&mut self, target: &ui::Handle, action: &str) -> Result<(), ui::Failure> {
        let tree = self.snapshot()?;
        let node = tree.inspect(target)?;
        if !node.actions.contains(action) {
            return Err(ui::Failure::Unsupported(action.into()));
        }
        self.opening = true;
        Ok(())
    }
}

fn load_button(tree: &ui::Snapshot, actionable: bool) -> Result<ui::Handle, ui::Failure> {
    tree.query(&ui::Selector {
        role: Some("LSButton".into()),
        command: Some("{Binding CustomEvent}".into()),
        command_parameter: Some("LoadGameOpen".into()),
        visible: actionable.then_some(true),
        enabled: actionable.then_some(true),
        ..Default::default()
    })
}

fn identify(tree: &ui::Snapshot) -> Result<&str, ui::Failure> {
    let button = load_button(tree, false)?;
    tree.inspect(&button)?
        .key
        .as_deref()
        .ok_or(ui::Failure::Missing)
}

fn request_controller(input: &mut Router, lease: Lease) -> Result<Ticket, &'static str> {
    input
        .package_input(lease)?
        .request_mode(EngineMode::Gamepad, 8)
}

fn setup(profile: &str) -> Result<(Router, Lease, Fixture), String> {
    let context = Context {
        profile: profile.into(),
        session: "controller-qualification".into(),
        player: 1,
        surface: "menu".into(),
        generation: 7,
    };
    let mut input = Router::new(context.clone())?;
    let lease = input.acquire(NAME, 1, 30)?;
    let engine = Fixture {
        sample: ModeSample {
            context,
            frame: 1,
            revision: 1,
            active: EngineMode::KeyboardMouse,
            ui_mode: EngineMode::KeyboardMouse,
        },
        target: None,
        tree_revision: 1,
        opening: false,
        opened: false,
    };
    Ok((input, lease, engine))
}

pub fn run() -> Result<Value, String> {
    use ui::{Outcome, WatchState};
    let (mut input, lease, mut engine) = setup("controller-fixture")?;
    let owner = format!("{NAME}@1");
    let explain = |error: ui::Failure| format!("{error:?}");
    let keyboard = engine.snapshot().map_err(explain)?;
    let keyboard_key = identify(&keyboard).map_err(explain)?;
    let mut watch = ui::SurfaceWatch::start(
        &engine,
        owner.clone(),
        &keyboard.surface,
        ui::ActiveRequest {
            mode: "gamepad".into(),
            surface: Some("menu".into()),
            generation: None,
            frames: 8,
        },
    )
    .map_err(explain)?;
    let requested = request_controller(&mut input, lease)?;
    let advance = |router: &mut Router, engine: &mut Fixture| {
        let frame = engine.sample.frame;
        router
            .advance_mode(Some(engine), frame)
            .cloned()
            .map_err(str::to_owned)
    };
    let pending = advance(&mut input, &mut engine)?;
    if pending.ticket != requested.0
        || pending.state != ModeState::Pending
        || pending.observed.is_some()
    {
        return Err("Expected unobserved mode request".into());
    }
    engine.advance();
    let mode = advance(&mut input, &mut engine)?;
    let active = ui::after_mode(&mut engine, &input, lease, requested).map_err(explain)?;
    watch.poll(&engine);
    if watch.state() != &WatchState::ModeTransitionObserved
        || !watch
            .observation()
            .is_some_and(|(frame, surface)| *frame == active.frame && surface == &active.surface)
    {
        return Err("Input and UI observations did not agree".into());
    }
    let key = identify(&active).map_err(explain)?;
    let target = load_button(&active, true).map_err(explain)?;
    let expected = ui::Expected {
        selector: ui::Selector {
            role: Some("Panel".into()),
            key: Some("load-game".into()),
            ..Default::default()
        },
        state: ui::State::Present,
    };
    let mut ticket = ui::invoke(
        &mut engine,
        &owner,
        target,
        "activate",
        expected,
        &BTreeSet::from(["activate".into()]),
        4,
    )
    .map_err(explain)?;
    engine.advance();
    ticket.observe(&engine.snapshot().map_err(explain)?);
    if !matches!(ticket.events().last(), Some((_, Outcome::Observed))) {
        return Err(format!("Unobserved UI action: {ticket:?}"));
    }
    input.package_input(lease)?.release_mode()?;
    let releasing = advance(&mut input, &mut engine)?;
    if releasing.release != ReleaseState::Pending {
        return Err("Mode release failed".into());
    }
    engine.advance();
    let released = advance(&mut input, &mut engine)?;
    input.cancel_package(NAME, 1);
    if released.release != ReleaseState::Observed {
        return Err("Mode restoration unobserved".into());
    }
    let node = active.inspect(ticket.target()).map_err(explain)?;
    let expected = ticket.expected();
    Ok(json!({
        "version": 1,
        "fixture": CARD,
        "authority": ticket.authority(),
        "renderer": null,
        "package": owner,
        "mode": {
            "lease": mode.lease,
            "ticket": mode.ticket,
            "requested": mode.requested,
            "before": mode.before,
            "submission": pending.state,
            "grant": mode.grant,
            "state": mode.state,
            "observed": mode.observed,
        },
        "ui": {
            "watch": format!("{:?}", watch.state()),
            "frame": active.frame,
            "generation": active.surface.generation,
            "mode": active.surface.input_mode,
            "build": active.surface.build,
            "keyboard_key": keyboard_key,
            "controller_key": key,
            "role": node.role,
            "command": node.command,
            "parameter": node.command_parameter,
            "id": ticket.target().id(),
            "revision": ticket.target().revision(),
            "action": ticket.action(),
            "expected": {
                "role": expected.selector.role,
                "key": expected.selector.key,
                "state": format!("{:?}", expected.state),
            },
            "events": ticket.events(),
        },
        "release": {
            "submission": releasing.release,
            "stamp": released.release_stamp,
            "state": released.release,
            "restored": released.restored,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn package_runs_entire_controller_workflow() {
        let receipt = run().unwrap();
        assert_eq!(receipt["fixture"], CARD);
        assert_eq!(receipt["authority"], "Fixture");
        assert!(receipt["renderer"].is_null());
        let mode = &receipt["mode"];
        assert_eq!(mode["submission"], "Pending");
        assert_eq!(mode["state"], "Observed");
        assert_eq!(mode["before"]["ui_mode"], "KeyboardMouse");
        assert_eq!(mode["observed"]["ui_mode"], "Gamepad");
        assert_eq!(mode["grant"]["revision"], mode["observed"]["revision"]);
        let ui = &receipt["ui"];
        assert_eq!(ui["generation"], mode["observed"]["context"]["generation"]);
        assert_eq!(ui["frame"], mode["observed"]["frame"]);
        assert_eq!(ui["keyboard_key"], "LoadGameButton");
        assert_eq!(ui["controller_key"], "LoadButton");
        assert_eq!(ui["parameter"], "LoadGameOpen");
        assert_eq!(
            ui["events"].as_array().unwrap().last().unwrap()[1]["state"],
            "Observed"
        );
        assert_eq!(receipt["release"]["state"], "Observed");
        assert_eq!(receipt["release"]["restored"]["ui_mode"], "KeyboardMouse");
    }
    #[test]
    fn navigation_requires_one_visible_enabled_load_game_command() {
        let (_, _, mut engine) = setup("fixture").unwrap();
        let keyboard = engine.snapshot().unwrap();
        assert_eq!(identify(&keyboard), Ok("LoadGameButton"));
        engine.schedule(EngineMode::Gamepad);
        engine.advance();
        let controller = engine.snapshot().unwrap();
        assert_eq!(identify(&controller), Ok("LoadButton"));
        let button = controller
            .inspect(&load_button(&controller, true).unwrap())
            .unwrap();
        let select = |nodes| {
            let tree = ui::Snapshot::new(
                controller.surface.clone(),
                controller.revision,
                controller.frame,
                ui::Authority::Fixture,
                None,
                nodes,
            )
            .unwrap();
            load_button(&tree, true)
        };
        for candidate in [
            ui::Node {
                enabled: Some(false),
                ..button.clone()
            },
            ui::Node {
                visible: Some(false),
                ..button.clone()
            },
            ui::Node {
                command_parameter: Some("NewGame".into()),
                ..button.clone()
            },
        ] {
            assert_eq!(select(vec![candidate]), Err(ui::Failure::Missing));
        }
        assert_eq!(
            select(vec![ui::Node {
                enabled: None,
                ..button.clone()
            }]),
            Err(ui::Failure::UnknownProperty("enabled"))
        );
        assert_eq!(
            select(vec![
                button.clone(),
                ui::Node {
                    id: 2,
                    ..button.clone()
                }
            ]),
            Err(ui::Failure::Ambiguous)
        );
    }
    #[test]
    fn active_publication_retires_keyboard_handles_and_requires_a_live_mode_owner() {
        use gatekit_host::contracts::Owner;
        use ui::{
            Authority, Failure,
            registry::{Capability, Registry},
        };
        let (mut router, lease, mut engine) = setup("disposable-fixture").unwrap();
        let keyboard = engine.snapshot().unwrap();
        let s = &keyboard.surface;
        let owner = Owner {
            package: "fixture/menu".into(),
            generation: 1,
        };
        let mut ui = Registry::new(
            s.profile.clone(),
            s.process_instance.clone(),
            s.build.clone(),
        )
        .unwrap();
        ui.register(Capability {
            owner: owner.clone(),
            surface: s.surface.clone(),
            player: s.player,
            authority: Authority::Fixture,
            modes: ["gamepad".into(), "keyboard_mouse".into()].into(),
            actions: ["activate".into()].into(),
        })
        .unwrap();
        ui.publish_active(&owner, keyboard).unwrap();
        let previous = ui.active(1, Authority::Fixture).unwrap().handle(1).unwrap();
        let ticket = router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
        router.advance_mode(Some(&mut engine), 1).unwrap();
        engine.advance();
        router.advance_mode(Some(&mut engine), 2).unwrap();
        let gamepad = ui::after_mode(&mut engine, &router, lease, ticket).unwrap();
        ui.publish_active(&owner, gamepad).unwrap();
        let current = ui.active(1, Authority::Fixture).unwrap();
        assert_eq!(current.surface.input_mode, "gamepad");
        assert_eq!(current.inspect(&previous), Err(Failure::Stale));
        let other = router.acquire("other", 1, 30).unwrap();
        assert!(ui::after_mode(&mut engine, &router, other, ticket).is_err());
        assert!(ui::after_mode(&mut engine, &router, lease, Ticket(ticket.0 + 1)).is_err());
        router.release_mode(lease).unwrap();
        assert!(ui::after_mode(&mut engine, &router, lease, ticket).is_err());
    }

    #[test]
    fn unloading_a_package_revokes_mode_access_before_the_next_frame() {
        let (mut router, lease, mut engine) = setup("disposable-fixture").unwrap();
        let ticket = router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
        router.advance_mode(Some(&mut engine), 1).unwrap();
        engine.advance();
        router.advance_mode(Some(&mut engine), 2).unwrap();
        router.cancel_package(NAME, 1);
        assert!(ui::after_mode(&mut engine, &router, lease, ticket).is_err());
    }
    #[test]
    fn cached_observed_receipt_expires_even_when_the_same_controller_surface_remains() {
        let (mut router, lease, mut engine) = setup("disposable-fixture").unwrap();
        request_controller(&mut router, lease).unwrap();
        router.advance_mode(Some(&mut engine), 1).unwrap();
        engine.advance();
        let cached = router.advance_mode(Some(&mut engine), 2).unwrap().clone();
        assert_eq!(cached.state, ModeState::Observed);
        engine.sample.frame = cached.expires_before - 1;
        let ticket = Ticket(cached.ticket);
        ui::after_mode(&mut engine, &router, lease, ticket).unwrap();
        for frame in [cached.expires_before, cached.expires_before + 1] {
            engine.sample.frame = frame;
            assert!(matches!(
                ui::after_mode(&mut engine, &router, lease, ticket),
                Err(ui::Failure::Expired)
            ));
        }
    }
    #[test]
    fn mode_receipt_refuses_other_profile_and_generation() {
        let (mut router, lease, mut engine) = setup("disposable-fixture").unwrap();
        request_controller(&mut router, lease).unwrap();
        let pending = router.advance_mode(Some(&mut engine), 1).unwrap().clone();
        let ticket = Ticket(pending.ticket);
        assert!(ui::after_mode(&mut engine, &router, lease, ticket).is_err());
        engine.advance();
        let actual = router.advance_mode(Some(&mut engine), 2).unwrap().clone();
        ui::after_mode(&mut engine, &router, lease, ticket).unwrap();
        engine.sample.revision += 1;
        assert!(matches!(
            ui::after_mode(&mut engine, &router, lease, ticket),
            Err(ui::Failure::Stale)
        ));
        engine.sample.revision -= 1;
        engine.sample.context.profile = "foreign".into();
        assert!(matches!(
            ui::after_mode(&mut engine, &router, lease, ticket),
            Err(ui::Failure::Stale)
        ));
        engine.sample.context.profile = actual.context.profile.clone();
        engine.sample.context.generation += 1;
        assert!(matches!(
            ui::after_mode(&mut engine, &router, lease, ticket),
            Err(ui::Failure::Stale)
        ));
    }
}
