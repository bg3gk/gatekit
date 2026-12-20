use super::*;

struct EngineFixture {
    sample: ModeSample,
    requests: u32,
    releases: u32,
    takeover_during_release: bool,
    keep_generation: bool,
    reject_release: bool,
}

impl ModeBoundary for EngineFixture {
    fn origin(&self) -> ModeOrigin {
        ModeOrigin::Fixture
    }
    fn read(&mut self, _: &Context) -> Result<ModeSample, DispatchError> {
        Ok(self.sample.clone())
    }
    fn compare_request(
        &mut self,
        expected: &ModeSample,
        _: EngineMode,
        _: u64,
    ) -> Result<ModeStamp, DispatchError> {
        assert_eq!(expected, &self.sample);
        self.requests += 1;
        Ok(ModeStamp {
            revision: expected.revision + 1,
            ui_generation: expected.context.generation + u64::from(!self.keep_generation),
        })
    }
    fn compare_release(
        &mut self,
        _: &Context,
        owned: ModeStamp,
        _: EngineMode,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        if self.takeover_during_release {
            self.sample.revision += 1;
        }
        if self.sample.revision != owned.revision {
            return Ok(None);
        }
        self.releases += 1;
        if self.reject_release {
            return Err(DispatchError::Rejected("release declined".into()));
        }
        Ok(Some(ModeStamp {
            revision: owned.revision + 1,
            ui_generation: owned.ui_generation + 1,
        }))
    }
}

fn setup() -> (Router, Lease, EngineFixture) {
    let context = Context {
        profile: "mod-dev".into(),
        session: "test".into(),
        player: 1,
        surface: "inventory".into(),
        generation: 7,
    };
    let mut router = Router::new(context.clone()).unwrap();
    let lease = router.acquire("package", 3, 30).unwrap();
    let sample = ModeSample {
        context,
        frame: 1,
        revision: 20,
        active: EngineMode::KeyboardMouse,
        ui_mode: EngineMode::KeyboardMouse,
    };
    (
        router,
        lease,
        EngineFixture {
            sample,
            requests: 0,
            releases: 0,
            takeover_during_release: false,
            keep_generation: false,
            reject_release: false,
        },
    )
}

#[test]
fn a_rejected_release_is_never_replayed_during_later_updates() {
    let (mut router, lease, mut provider) = setup();
    provider.reject_release = true;
    router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
    router.advance_mode(Some(&mut provider), 1).unwrap();
    provider.sample.revision += 1;
    provider.sample.context.generation += 1;
    provider.sample.active = EngineMode::Gamepad;
    provider.sample.ui_mode = EngineMode::Gamepad;
    router.release_mode(lease).unwrap();
    assert!(router.release_mode(lease).is_err());
    for frame in [2, 3, 29, 30] {
        provider.sample.frame = frame;
        let r = router.advance_mode(Some(&mut provider), frame).unwrap();
        assert_eq!(r.release, ReleaseState::Rejected);
    }
    assert_eq!(provider.releases, 1);
    let next = router.acquire("other", 1, 40).unwrap();
    router
        .request_mode(next, EngineMode::KeyboardMouse, 2)
        .unwrap();
}

#[test]
fn a_new_layout_cannot_keep_the_previous_ui_generation() {
    let (mut router, lease, mut device) = setup();
    device.keep_generation = true;
    router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
    assert_eq!(
        router.advance_mode(Some(&mut device), 1).unwrap().state,
        ModeState::UnknownCompletion
    );
    assert_eq!(device.requests, 1);
    assert!(router.request_mode(lease, EngineMode::Gamepad, 4).is_err());
}

struct PolicyFixture {
    player: ModeArbiter,
    visible: EngineMode,
    generation: u64,
    frame: u64,
    lost_lock: bool,
}

impl PolicyFixture {
    fn next_frame(&mut self) {
        self.frame += 1;
        self.player.tick(self.frame).unwrap();
        self.visible = self.player.active();
        self.generation = self.player.context().generation;
    }
}

impl ModeBoundary for PolicyFixture {
    fn origin(&self) -> ModeOrigin {
        ModeOrigin::Fixture
    }
    fn read(&mut self, _: &Context) -> Result<ModeSample, DispatchError> {
        let mut context = self.player.context().clone();
        context.generation = self.generation;
        Ok(ModeSample {
            context,
            frame: self.frame,
            revision: self.player.revision(),
            active: self.player.active(),
            ui_mode: self.visible,
        })
    }
    fn read_policy(&mut self, c: &Context) -> Result<(ModeSample, ModePolicy), DispatchError> {
        Ok((
            self.read(c)?,
            if self.lost_lock {
                ModePolicy::Auto
            } else {
                self.player.policy()
            },
        ))
    }
    fn compare_request(
        &mut self,
        _: &ModeSample,
        _: EngineMode,
        _: u64,
    ) -> Result<ModeStamp, DispatchError> {
        Err(DispatchError::Rejected(
            "Unsupported one-shot selection in policy fixture".into(),
        ))
    }
    fn compare_release(
        &mut self,
        _: &Context,
        _: ModeStamp,
        _: EngineMode,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        Err(DispatchError::Rejected(
            "Unsupported one-shot selection in policy fixture".into(),
        ))
    }
    fn compare_lock(
        &mut self,
        s: &ModeSample,
        m: EngineMode,
        end: u64,
    ) -> Result<ModeStamp, DispatchError> {
        self.player.lock(s, m, end)
    }
    fn compare_unlock(
        &mut self,
        c: &Context,
        stamp: ModeStamp,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        self.player.unlock(c, stamp)
    }
}

impl crate::ui::Adapter for PolicyFixture {
    fn snapshot(&self) -> Result<crate::ui::Snapshot, crate::ui::Failure> {
        let c = self.player.context();
        let surface = crate::ui::Surface {
            profile: c.profile.clone(),
            process_instance: c.session.clone(),
            player: c.player,
            build: "fixture".into(),
            surface: c.surface.clone(),
            input_mode: "gamepad".into(),
            generation: self.generation,
        };
        crate::ui::Snapshot::new(
            surface,
            1,
            self.frame,
            crate::ui::Authority::Fixture,
            None,
            vec![],
        )
    }
    fn active_surface(&self, _: u32) -> Result<crate::ui::Snapshot, crate::ui::Failure> {
        self.snapshot()
    }
    fn apply_checked(&mut self, _: &crate::ui::Handle, _: &str) -> Result<(), crate::ui::Failure> {
        unreachable!()
    }
}

#[test]
fn automatic_mode_uses_deliberate_edges_and_keeps_players_independent() {
    use DeviceActivity::*;
    use EngineMode::*;
    let c = setup().2.sample.context;
    let other = Context {
        player: c.player + 1,
        ..c.clone()
    };
    let mut a = ModeArbiter::new(c.clone(), KeyboardMouse, 8000).unwrap();
    let b = ModeArbiter::new(other.clone(), KeyboardMouse, 8000).unwrap();
    let key = Button::Key(4);
    let pad = Button::Gamepad(1);
    let click = Button::Mouse(1);
    let other_revision = b.revision();
    assert_eq!(a.activity(&a.ingress(), 1, &Press(pad)).unwrap(), Gamepad);
    for event in [Release(pad), MouseMotion, MouseWheel] {
        assert_eq!(a.activity(&a.ingress(), 1, &event).unwrap(), Gamepad);
    }
    assert_eq!(
        a.activity(&a.ingress(), 1, &Press(key)).unwrap(),
        KeyboardMouse
    );
    assert_eq!(
        a.activity(&a.ingress(), 1, &Axis(super::Axis::LeftX, 7999))
            .unwrap(),
        KeyboardMouse
    );
    assert_eq!(
        a.activity(&a.ingress(), 1, &Axis(super::Axis::LeftX, -9000))
            .unwrap(),
        Gamepad
    );
    assert_eq!(a.activity(&a.ingress(), 1, &Press(key)).unwrap(), Gamepad);
    assert_eq!(
        a.activity(&a.ingress(), 1, &Press(click)).unwrap(),
        KeyboardMouse
    );
    for v in [-7500, -8100, -10000, -4000] {
        assert_eq!(
            a.activity(&a.ingress(), 1, &Axis(super::Axis::LeftX, v))
                .unwrap(),
            KeyboardMouse
        );
    }
    assert_eq!(
        a.activity(&a.ingress(), 1, &Axis(super::Axis::LeftX, 9000))
            .unwrap(),
        Gamepad
    );
    assert_eq!(b.active(), KeyboardMouse);
    assert!(a.activity(&b.ingress(), 2, &Press(key)).is_err());
    assert_eq!(b.revision(), other_revision);
}

#[test]
fn scoped_lock_blocks_only_auto_selection_and_returns_to_auto_on_unload() {
    use EngineMode::*;
    let (mut router, lease, fixture) = setup();
    let c = fixture.sample.context;
    let mut p = PolicyFixture {
        player: ModeArbiter::new(c.clone(), KeyboardMouse, 5000).unwrap(),
        generation: c.generation,
        visible: KeyboardMouse,
        frame: 1,
        lost_lock: false,
    };
    router
        .package_input(lease)
        .unwrap()
        .lock_mode(EngineMode::Gamepad, 4)
        .unwrap();
    assert_eq!(
        router.advance_mode(Some(&mut p), 1).unwrap().state,
        ModeState::Pending
    );
    p.next_frame();
    let r = router.advance_mode(Some(&mut p), 2).unwrap();
    assert_eq!(r.observed_policy, Some(ModePolicy::Locked(Gamepad)));
    assert_eq!(r.state, ModeState::Observed);
    let id = Ticket(r.ticket);
    crate::ui::after_mode(&mut p, &router, lease, id).unwrap();
    // Even a matching context, mode and ownership revision cannot stand
    // in for an independent policy observation.
    p.lost_lock = true;
    assert!(matches!(
        crate::ui::after_mode(&mut p, &router, lease, id),
        Err(crate::ui::Failure::Stale)
    ));
    p.lost_lock = false;
    // Another package on a different router sees the engine-owned lock as well.
    let mut other = Router::new(p.player.context().clone()).unwrap();
    let foreign = other.acquire("two", 1, 25).unwrap();
    other.lock_mode(foreign, KeyboardMouse, 4).unwrap();
    assert_eq!(
        other.advance_mode(Some(&mut p), 2).unwrap().state,
        ModeState::Rejected
    );
    assert!(router.release_mode(foreign).is_err());
    let stamp = p.player.revision();
    let opposite = DeviceActivity::Press(Button::Mouse(1));
    assert_eq!(
        p.player
            .activity(&p.player.ingress(), 2, &opposite)
            .unwrap(),
        Gamepad
    );
    assert_eq!(p.player.revision(), stamp);
    assert_eq!(opposite, DeviceActivity::Press(Button::Mouse(1)));
    router.cancel_package("package", 3);
    p.next_frame();
    assert_eq!(
        router.advance_mode(Some(&mut p), 3).unwrap().release,
        ReleaseState::Pending
    );
    assert_eq!(p.player.active(), Gamepad);
    p.next_frame();
    let receipt = router.advance_mode(Some(&mut p), 4).unwrap();
    assert_eq!(receipt.restored_policy, Some(ModePolicy::Auto));
    assert_eq!(receipt.release, ReleaseState::Observed);
    assert_eq!(
        p.player
            .activity(&p.player.ingress(), 4, &opposite)
            .unwrap(),
        Gamepad
    );
    p.player
        .activity(
            &p.player.ingress(),
            4,
            &DeviceActivity::Release(Button::Mouse(1)),
        )
        .unwrap();
    assert_eq!(
        p.player
            .activity(&p.player.ingress(), 4, &opposite)
            .unwrap(),
        KeyboardMouse
    );
}

#[test]
fn engine_expires_or_transfers_ownership_without_waiting_for_packages() {
    use EngineMode::*;
    let c = setup().2.sample.context;
    let mut p = PolicyFixture {
        player: ModeArbiter::new(c.clone(), Gamepad, 5000).unwrap(),
        generation: c.generation,
        visible: Gamepad,
        frame: 1,
        lost_lock: false,
    };
    let s = p.read(&c).unwrap();
    let expired = p.player.lock(&s, KeyboardMouse, 3).unwrap();
    assert_eq!(
        p.player
            .activity(
                &p.player.ingress(),
                2,
                &DeviceActivity::Press(Button::Gamepad(1))
            )
            .unwrap(),
        KeyboardMouse
    );
    p.player.tick(3).unwrap();
    assert_eq!(p.player.policy(), ModePolicy::Auto);
    assert_eq!(p.player.active(), KeyboardMouse);
    assert_eq!(p.player.unlock(&c, expired).unwrap(), None);
    p.frame = 4;
    p.visible = p.player.active();
    p.generation = p.player.context().generation;
    let s = p.read(&c).unwrap();
    let owned = p.player.lock(&s, Gamepad, 20).unwrap();
    p.player.take_over(&p.player.ingress(), 5, Gamepad).unwrap();
    assert_eq!(p.player.policy(), ModePolicy::Auto);
    assert_eq!(p.player.unlock(&c, owned).unwrap(), None);
    assert_eq!(p.player.active(), Gamepad);
}

#[test]
fn prior_surface_events_and_replaced_world_ownership_cannot_be_reused() {
    let c = setup().2.sample.context;
    let mut p = ModeArbiter::new(c.clone(), EngineMode::KeyboardMouse, 5000).unwrap();
    let old = p.ingress();
    let sample = ModeSample {
        context: c.clone(),
        frame: 1,
        revision: p.revision(),
        active: p.active(),
        ui_mode: p.active(),
    };
    let first = p.lock(&sample, EngineMode::Gamepad, 20).unwrap();
    assert!(
        p.activity(&old, 2, &DeviceActivity::Press(Button::Mouse(1)))
            .is_err()
    );
    assert!(p.take_over(&old, 2, EngineMode::KeyboardMouse).is_err());
    let before_unload = p.ingress();
    p.retire();
    assert!(p.tick(3).is_err());
    let mut next = ModeArbiter::new(c.clone(), EngineMode::KeyboardMouse, 5000).unwrap();
    assert!(next.lock(&sample, EngineMode::Gamepad, 20).is_err());
    let fresh = ModeSample {
        revision: next.revision(),
        ..sample
    };
    let second = next.lock(&fresh, EngineMode::Gamepad, 20).unwrap();
    assert_ne!(first.revision, second.revision);
    assert!(
        next.take_over(&before_unload, 3, EngineMode::KeyboardMouse)
            .is_err()
    );
    assert_eq!(next.unlock(&c, first).unwrap(), None);
    assert_eq!(next.policy(), ModePolicy::Locked(EngineMode::Gamepad));
}

#[test]
fn package_mode_waits_for_later_coherent_ui_and_restoration() {
    let (mut router, lease, mut fixture) = setup();
    assert!(
        router
            .package_input(lease)
            .unwrap()
            .request_mode(EngineMode::Gamepad, 0)
            .is_err()
    );
    assert!(router.mode_receipt().is_none() && router.pending.is_empty());
    router.sequence = 1 << 53;
    let ticket = router
        .package_input(lease)
        .unwrap()
        .request_mode(EngineMode::Gamepad, 5)
        .unwrap();
    assert_eq!(ticket, Ticket((1 << 53) + 1));
    assert!(router.pending.is_empty());
    let receipt = router.advance_mode(Some(&mut fixture), 1).unwrap();
    assert_eq!(receipt.ticket, ticket.0);
    assert_eq!(receipt.origin, Some(ModeOrigin::Fixture));
    assert_eq!(receipt.state, ModeState::Pending);
    assert!(receipt.observed.is_none());

    fixture.sample.frame = 2;
    fixture.sample.active = EngineMode::Gamepad;
    fixture.sample.revision = 21;
    assert_eq!(
        router.advance_mode(Some(&mut fixture), 2).unwrap().state,
        ModeState::Pending
    );
    fixture.sample.ui_mode = EngineMode::Gamepad;
    fixture.sample.frame = 3;
    assert_eq!(
        router.advance_mode(Some(&mut fixture), 3).unwrap().state,
        ModeState::Pending
    );
    fixture.sample.context.generation = 8;
    fixture.sample.frame = 4;
    let receipt = router.advance_mode(Some(&mut fixture), 4).unwrap();
    assert_eq!(receipt.state, ModeState::Observed);
    assert_eq!(receipt.observed.as_ref(), Some(&fixture.sample));
    let input = router.package_input(lease).unwrap();
    let receipt = input.mode_receipt().unwrap();
    assert_eq!(receipt.state, ModeState::Observed);
    assert_eq!(receipt.ticket, ticket);
    assert_eq!(receipt.origin, Some(PackageModeOrigin::Fixture));
    assert_eq!(receipt.expires_before, 30);
    let observed = receipt.observed.unwrap();
    assert_eq!(observed.context.generation, 8);
    assert_eq!(observed.ui_mode, EngineMode::Gamepad);
    let other = router.acquire("another-package", 1, 19).unwrap();
    let outsider = router.package_input(other).unwrap();
    assert!(outsider.mode_receipt().is_none());
    assert!(outsider.release_mode().is_err());
    router.package_input(lease).unwrap().release_mode().unwrap();
    fixture.sample.frame = 5;
    assert_eq!(
        router.advance_mode(Some(&mut fixture), 5).unwrap().release,
        ReleaseState::Pending
    );
    fixture.sample.frame = 6;
    fixture.sample.context.generation = 9;
    fixture.sample.revision = 22;
    fixture.sample.active = EngineMode::KeyboardMouse;
    fixture.sample.ui_mode = EngineMode::KeyboardMouse;
    let receipt = router.advance_mode(Some(&mut fixture), 6).unwrap();
    assert_eq!(receipt.release, ReleaseState::Observed);
    assert_eq!(receipt.restored.as_ref(), Some(&fixture.sample));
    let input = router.package_input(lease).unwrap();
    let released = input.mode_receipt().unwrap();
    assert_eq!(released.ticket, ticket);
    assert_eq!(released.release, ReleaseState::Observed);
    assert_eq!(released.restored, Some(&fixture.sample));
    assert_eq!((fixture.requests, fixture.releases), (1, 1));
}

#[test]
fn timeout_unavailable_and_intervening_player_mode_are_distinct() {
    let (mut router, lease, mut fixture) = setup();
    router.request_mode(lease, EngineMode::Gamepad, 1).unwrap();
    assert_eq!(
        router.advance_mode(None, 1).unwrap().state,
        ModeState::Unavailable
    );
    router.request_mode(lease, EngineMode::Gamepad, 1).unwrap();
    assert_eq!(
        router.advance_mode(Some(&mut fixture), 1).unwrap().state,
        ModeState::Pending
    );
    fixture.sample.frame = 2;
    fixture.sample.context.player = 2;
    assert!(router.advance_mode(Some(&mut fixture), 2).is_err());
    let receipt = router.advance_mode(None, 3).unwrap();
    assert_eq!(
        (receipt.state, receipt.release),
        (ModeState::TimedOut, ReleaseState::Unavailable)
    );
    fixture.sample.frame = 4;
    fixture.sample.context.player = 1;
    fixture.sample.revision = 21;
    fixture.takeover_during_release = true;
    assert_eq!(
        router.advance_mode(Some(&mut fixture), 4).unwrap().release,
        ReleaseState::Superseded
    );
    assert_eq!(fixture.releases, 0);
    assert_eq!(fixture.sample.revision, 22);

    let (mut second, lease2, mut fixture2) = setup();
    second
        .package_input(lease2)
        .unwrap()
        .request_mode(EngineMode::KeyboardMouse, 4)
        .unwrap();
    second.advance_mode(Some(&mut fixture2), 1).unwrap();
    fixture2.sample.frame = 2;
    fixture2.sample.revision = 22; // Player selected the same mode again after our acknowledgement.
    assert_eq!(
        second.advance_mode(Some(&mut fixture2), 2).unwrap().state,
        ModeState::Superseded
    );
    assert!(second.mode_receipt().unwrap().observed.is_none());
    assert_eq!(fixture2.releases, 0);
}
