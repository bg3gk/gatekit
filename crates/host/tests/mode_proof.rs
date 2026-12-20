use gatekit_host::{DispatchError, input::*, ui};

const BUILD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MODULE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn target() -> ModeTarget {
    ModeTarget {
        capability: ModeCapability::SelectLayout,
        renderer: "dx11".into(),
        executable: BUILD.into(),
        module: MODULE.into(),
    }
}

fn selection() -> ModeDescriptor {
    ModeDescriptor {
        target: target(),
        read: ClaimStamp {
            revision: 9_007_199_254_740_992,
            evidence: "read".into(),
            digest: BUILD.into(),
        },
        action: ClaimStamp {
            revision: 1,
            evidence: "action".into(),
            digest: MODULE.into(),
        },
    }
}

fn register() -> (Router, ModeRegistration) {
    Router::new_reviewed(context(), &target(), selection()).unwrap()
}

fn context() -> Context {
    Context {
        profile: "unit".into(),
        session: "fixture".into(),
        surface: "menu".into(),
        player: 0,
        generation: 1,
    }
}

struct Boundary {
    origin: ModeOrigin,
    registration: Option<ModeRegistration>,
    revoke_on: &'static str,
    sample: ModeSample,
    calls: [u32; 3],
    ui_build: &'static str,
}
impl Boundary {
    fn revoke(&mut self, phase: &str) {
        if self.revoke_on == phase {
            self.registration.take();
        }
    }
}
impl ModeBoundary for Boundary {
    fn origin(&self) -> ModeOrigin {
        self.origin.clone()
    }
    fn read(&mut self, _: &Context) -> Result<ModeSample, DispatchError> {
        self.calls[0] += 1;
        self.revoke("read");
        Ok(self.sample.clone())
    }
    fn compare_request(
        &mut self,
        _: &ModeSample,
        _: EngineMode,
        _: u64,
    ) -> Result<ModeStamp, DispatchError> {
        self.calls[1] += 1;
        self.revoke("submit");
        Ok(ModeStamp {
            revision: 2,
            ui_generation: 2,
        })
    }
    fn compare_release(
        &mut self,
        _: &Context,
        _: ModeStamp,
        _: EngineMode,
    ) -> Result<Option<ModeStamp>, DispatchError> {
        self.calls[2] += 1;
        self.revoke("release");
        Ok(Some(ModeStamp {
            revision: 3,
            ui_generation: 3,
        }))
    }
}
impl ui::Adapter for Boundary {
    fn snapshot(&self) -> Result<ui::Snapshot, ui::Failure> {
        let c = &self.sample.context;
        let surface = ui::Surface {
            profile: c.profile.clone(),
            process_instance: c.session.clone(),
            build: self.ui_build.into(),
            surface: c.surface.clone(),
            player: c.player,
            input_mode: "gamepad".into(),
            generation: c.generation,
        };
        ui::Snapshot::new(
            surface,
            self.sample.revision,
            self.sample.frame,
            ui::Authority::Engine,
            None,
            vec![],
        )
    }
    fn active_surface(&self, _: u32) -> Result<ui::Snapshot, ui::Failure> {
        self.snapshot()
    }
    fn apply_checked(&mut self, _: &ui::Handle, _: &str) -> Result<(), ui::Failure> {
        panic!("Unexpected UI dispatch")
    }
}
fn boundary(registration: ModeRegistration, revoke_on: &'static str) -> Boundary {
    Boundary {
        origin: registration.origin(),
        registration: Some(registration),
        revoke_on,
        calls: [0; 3],
        ui_build: BUILD,
        sample: ModeSample {
            context: context(),
            frame: 1,
            revision: 1,
            active: EngineMode::KeyboardMouse,
            ui_mode: EngineMode::KeyboardMouse,
        },
    }
}

#[test]
fn registration_requires_the_selected_target_and_complete_evidence() {
    let other_targets: [fn(&mut ModeTarget); 4] = [
        |t| t.capability = ModeCapability::LockLayout,
        |t| t.renderer = "vulkan".into(),
        |t| t.executable = MODULE.into(),
        |t| t.module = BUILD.into(),
    ];
    for change in other_targets {
        let mut descriptor = selection();
        change(&mut descriptor.target);
        assert!(Router::new_reviewed(context(), &target(), descriptor.clone()).is_err());
        let live = descriptor.target.clone();
        assert!(Router::new_reviewed(context(), &live, descriptor).is_ok());
    }
    let malformed: [fn(&mut ModeDescriptor); 7] = [
        |s| s.target.renderer = "unknown".into(),
        |s| s.read.evidence.clear(),
        |s| s.action.digest = "g".repeat(64),
        |s| s.action.revision = 0,
        |s| s.read.digest.clear(),
        |s| s.target.module.clear(),
        |s| s.target.executable.clear(),
    ];
    for change in malformed {
        let mut descriptor = selection();
        change(&mut descriptor);
        assert!(Router::new_reviewed(context(), &descriptor.target, descriptor.clone()).is_err());
    }
}

#[test]
fn identical_context_and_evidence_cannot_transfer_a_registration() {
    let (mut authorized, registration) = register();
    let mut b = boundary(registration, "none");
    let (other, other_owner) = register();
    assert_ne!(b.origin, other_owner.origin());
    for mut router in [Router::new(context()).unwrap(), other] {
        let lease = router.acquire("probe", 1, 20).unwrap();
        router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
        assert!(router.advance_mode(Some(&mut b), 1).is_err());
    }
    let lease = authorized.acquire("probe", 1, 20).unwrap();
    authorized.lock_mode(lease, EngineMode::Gamepad, 4).unwrap();
    assert_eq!(
        authorized.advance_mode(Some(&mut b), 1).unwrap().state,
        ModeState::Unavailable
    );
    assert_eq!(b.calls, [0, 0, 0]);
}

#[test]
fn revision_or_evidence_change_expires_only_that_registration() {
    let (mut current, retained) = register();
    let revisions: [fn(&mut ModeDescriptor); 5] = [
        |s| s.read.revision += 1,
        |s| s.action.revision += 1,
        |s| s.read.evidence = "other".into(),
        |s| s.action.digest = BUILD.into(),
        |s| s.target.module = BUILD.into(),
    ];
    for change in revisions {
        let (mut router, owner) = register();
        let mut changed = selection();
        assert!(owner.reconcile(Some(&changed)));
        change(&mut changed);
        assert!(!owner.reconcile(Some(&changed)));
        assert!(!owner.reconcile(Some(&selection())));
        let mut b = boundary(owner, "none");
        let lease = router.acquire("probe", 1, 20).unwrap();
        router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
        assert_eq!(
            router.advance_mode(Some(&mut b), 1).unwrap().state,
            ModeState::Unavailable
        );
        assert_eq!(b.calls, [0, 0, 0]);
    }
    let lease = current.acquire("probe", 1, 20).unwrap();
    current.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
    let mut b = boundary(retained, "none");
    assert_eq!(
        current.advance_mode(Some(&mut b), 1).unwrap().state,
        ModeState::Pending
    );
}

#[test]
fn withdrawal_in_callback_prevents_submission_or_quarantines_unknown_mutations() {
    for phase in ["read", "submit", "release", "observe"] {
        let (mut router, owner) = register();
        let lease = router.acquire("probe", 1, 20).unwrap();
        let mut b = boundary(owner, phase);
        router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
        let first = router.advance_mode(Some(&mut b), 1).unwrap();
        if phase == "read" {
            assert_eq!(first.state, ModeState::Unavailable);
            assert_eq!(b.calls, [1, 0, 0]);
            continue;
        }
        if phase == "submit" {
            assert_eq!(first.state, ModeState::UnknownCompletion);
            assert!(router.request_mode(lease, EngineMode::Gamepad, 4).is_err());
            assert_eq!(b.calls, [1, 1, 0]);
            continue;
        }
        assert_eq!(first.state, ModeState::Pending);
        b.sample = ModeSample {
            context: Context {
                generation: 2,
                ..context()
            },
            frame: 2,
            revision: 2,
            active: EngineMode::Gamepad,
            ui_mode: EngineMode::Gamepad,
        };
        if phase == "observe" {
            b.revoke_on = "read";
        }
        let next = router.advance_mode(Some(&mut b), 2).unwrap();
        if phase == "observe" {
            assert_eq!(next.state, ModeState::Unavailable);
            assert!(next.observed.is_none());
            continue;
        }
        assert_eq!(next.state, ModeState::Observed);
        let input = router.package_input(lease).unwrap();
        let receipt = input.mode_receipt().unwrap();
        let Some(PackageModeOrigin::Reviewed {
            card,
            renderer,
            executable,
            module,
            read,
            action,
        }) = receipt.origin
        else {
            panic!("missing binding evidence");
        };
        assert_eq!(card, target().capability.card());
        assert_eq!(renderer, "dx11");
        assert_eq!(executable, BUILD);
        assert_eq!(module, MODULE);
        assert_eq!(read, &selection().read);
        assert_eq!(action, &selection().action);
        input.release_mode().unwrap();
        b.sample.frame = 3;
        assert_eq!(
            router.advance_mode(Some(&mut b), 3).unwrap().release,
            ReleaseState::UnknownCompletion
        );
        assert!(
            router
                .request_mode(lease, EngineMode::KeyboardMouse, 4)
                .is_err()
        );
        b.sample.frame = 4;
        router.advance_mode(Some(&mut b), 4).unwrap();
        assert_eq!(b.calls, [3, 1, 1]);
    }
}

#[test]
fn withdrawn_selection_rejects_queued_work_before_the_adapter_runs() {
    let (mut router, owner) = register();
    let lease = router.acquire("probe", 1, 20).unwrap();
    router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
    assert!(!owner.reconcile(None));
    let mut b = boundary(owner, "none");
    assert_eq!(
        router.advance_mode(Some(&mut b), 1).unwrap().state,
        ModeState::Unavailable
    );
    assert_eq!(b.calls, [0, 0, 0]);
}

#[test]
fn cached_ui_join_rechecks_image_and_withdrawal_after_sample() {
    let (mut router, owner) = register();
    let mut b = boundary(owner, "none");
    let lease = router.acquire("probe", 1, 20).unwrap();
    router.request_mode(lease, EngineMode::Gamepad, 4).unwrap();
    router.advance_mode(Some(&mut b), 1).unwrap();
    b.sample = ModeSample {
        context: Context {
            generation: 2,
            ..context()
        },
        frame: 2,
        revision: 2,
        active: EngineMode::Gamepad,
        ui_mode: EngineMode::Gamepad,
    };
    let receipt = router.advance_mode(Some(&mut b), 2).unwrap().clone();
    let ticket = Ticket(receipt.ticket);
    ui::after_mode(&mut b, &router, lease, ticket).unwrap();
    b.ui_build = MODULE;
    assert!(matches!(
        ui::after_mode(&mut b, &router, lease, ticket),
        Err(ui::Failure::Stale)
    ));
    assert_eq!(b.calls, [3, 1, 0]);
    b.ui_build = BUILD;
    b.revoke_on = "read";
    assert!(matches!(
        ui::after_mode(&mut b, &router, lease, ticket),
        Err(ui::Failure::Stale)
    ));
    assert_eq!(b.calls, [4, 1, 0]);
}
