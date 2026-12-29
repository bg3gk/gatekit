use super::*;
use gatekit_sdk::inapi::{Target, UiKey};

mod move_item;

fn request() -> ActivationRequest {
    ActivationRequest {
        move_item: None,
        reveal: None,
        button: UiKey {
            generation: u64::MAX,
            id: 9_007_199_254_740_993,
            player: 0,
        },
        actor: Target {
            world: 7,
            uuid: [1; 16],
            instance: (1 << 60) + 4,
        },
        player: 1,
    }
}

fn queued() -> (Book, ActivationKey, ActivationTicket) {
    let mut b = Book::default();
    let k = b.reserve(7, 9, "").unwrap();
    let t = b.submit(request(), k, "").unwrap();
    (b, k, t)
}

#[test]
fn controls_and_reservations_are_independent_of_a_shared_visual() {
    assert_eq!(package(""), Ok(None));
    assert_eq!(package("native:example/ui:5"), Ok(Some(("example/ui", 5))));
    assert_eq!(package("wasm:example/ui:6"), Ok(Some(("example/ui", 6))));
    assert_eq!(package("example/ui"), Err(Error::Stale));
    let r = request();
    let hero = Controlled {
        world: 7,
        uuid: r.actor.uuid,
        instance: r.actor.instance,
        player: 1,
        revision: 4,
        age_micros: 0,
    };
    assert_eq!(authority(r, hero), Ok(()));
    assert_eq!(
        authority(r, Controlled { world: 8, ..hero }),
        Err(Error::Stale)
    );
    for changed in [
        Controlled { player: 2, ..hero },
        Controlled {
            uuid: [2; 16],
            ..hero
        },
        Controlled {
            instance: r.actor.instance + (1 << 32),
            ..hero
        },
    ] {
        assert_eq!(authority(r, changed), Err(Error::NotControlled));
    }
    let mut b = Book::default();
    let owner = "native:example/ui:5";
    let k = b.reserve(7, 9, owner).unwrap();
    let mut changed = r;
    changed.button.player = 1;
    assert_eq!(b.submit(changed, k, owner), Err(Error::Unavailable));
    for other in ["", "native:example/ui:6", "wasm:example/ui:5"] {
        assert_eq!(b.submit(r, k, other), Err(Error::Stale));
    }
    let ticket = b.submit(r, k, owner).unwrap();
    assert!(matches!(b.watch(ticket, "", None), Err(Error::Stale)));
    assert_eq!(b.submit(changed, k, owner), Err(Error::Conflict));
    changed = r;
    changed.actor.uuid = [2; 16];
    assert_eq!(b.submit(changed, k, owner), Err(Error::Conflict));
    changed = r;
    changed.button.generation -= 1;
    assert_eq!(b.submit(changed, k, owner), Err(Error::Conflict));
    assert_eq!(b.submit(r, k, owner), Ok(ticket));
}

#[test]
fn reveal_checks_identity_at_commit_and_never_repeats_an_uncertain_scroll() {
    use gatekit_sdk::inapi::UiItemKey;
    let mut target = request();
    target.reveal = Some(UiItemKey {
        owner: target.button,
        generation: 8,
        index: 4,
        uuid: [9; 16],
    });
    let mut other = target;
    other.reveal.as_mut().unwrap().index = 0;
    for already_visible in [true, false] {
        let mut b = Book::default();
        let key = b.reserve(7, 9, "").unwrap();
        let next = b.reserve(7, 9, "").unwrap();
        let t = b.submit(target, key, "").unwrap();
        assert_eq!(b.submit(other, key, ""), Err(Error::Conflict));
        assert_eq!(b.submit(other, next, ""), Err(Error::Conflict));
        b.current(t).unwrap().commit(already_visible).unwrap();
        assert_eq!(b.submit(target, key, ""), Ok(t));
        assert_eq!(b.current(t).unwrap().commit(false), Err(Error::Stale));
        if already_visible {
            let receipt = b.current(t).unwrap().status;
            assert!(receipt.valid());
            assert_eq!(
                (receipt.state, receipt.dispatched),
                (ACTIVATION_CONFIRMED, 0)
            );
            assert_eq!(receipt.dispatch_micros, 0);
            assert!(b.submit(other, next, "").is_ok());
        } else {
            b.current(t).unwrap().finish(Ok(false));
            assert_eq!(b.current(t).unwrap().status.state, ACTIVATION_PENDING);
            b.current(t).unwrap().finish(Err(Error::Stale));
            let receipt = b.current(t).unwrap().status;
            assert_eq!(receipt.state, ACTIVATION_UNKNOWN_COMPLETION);
            assert_eq!(b.submit(other, next, ""), Err(Error::Conflict));
            b.current(t).unwrap().finish(Ok(true));
            assert_eq!(b.current(t).unwrap().status, receipt);
            assert_eq!(b.submit(target, key, ""), Ok(t));
        }
    }
}

#[test]
fn reveal_cancelled_before_commit_cannot_be_acknowledged_or_dispatched() {
    for inside in [true, false] {
        let mut b = Book::default();
        let k = b.reserve(7, 9, "").unwrap();
        let mut r = request();
        r.reveal = Some(gatekit_sdk::inapi::UiItemKey {
            owner: r.button,
            generation: 9,
            index: 1,
            uuid: [1; 16],
        });
        let ticket = b.submit(r, k, "").unwrap();
        let entry = b.current(ticket).unwrap();
        entry.cancel();
        assert_eq!(entry.commit(inside), Err(Error::Stale));
        assert_eq!(
            (entry.status.state, entry.status.dispatched),
            (ACTIVATION_CANCELLED, 0)
        );
    }
}

#[test]
fn reentrant_redelivery_and_destruction_during_the_command() {
    let (mut b, k, t) = queued();
    let mut watch = b.watch(t, "", None).unwrap();
    let mut visual = Some(request().button);
    let mut commands = 0;
    for _ in 0..2 {
        if b.current(t).unwrap().commit(false).is_ok() {
            commands += 1;
            assert_eq!(visual.take(), Some(request().button));
            assert_eq!(b.submit(request(), k, ""), Ok(t));
            b.publish();
            assert_eq!(watch.take(), None);
        }
    }
    assert_eq!(commands, 1);
    b.current(t).unwrap().finish(Ok(false));
    b.publish();
    assert_eq!(watch.take(), None);
    b.current(t).unwrap().finish(Ok(true));
    b.publish();
    let status = watch.take().unwrap().unwrap();
    assert!(status.valid());
    assert_eq!((status.state, status.dispatched), (ACTIVATION_CONFIRMED, 1));
    assert_eq!(b.submit(request(), k, ""), Ok(t));
    assert_eq!(b.watch(t, "", None).unwrap().take(), Some(Ok(status)));
    assert_eq!(watch.take(), None);
    assert!(!b.needs_ui());
}

#[test]
fn cancellation_or_loss_at_either_side_of_commit_and_late_confirmation() {
    for sent in [false, true] {
        for cancel in [false, true] {
            let (mut b, k, t) = queued();
            let mut detached = b.watch(t, "", None).unwrap();
            assert_eq!(detached.take(), None);
            drop(detached);
            let mut watch = b.watch(t, "", None).unwrap();
            let entry = b.current(t).unwrap();
            if sent {
                entry.commit(false).unwrap();
            }
            if cancel {
                entry.cancel();
            } else {
                entry.finish(Err(Error::Changed));
            }
            entry.cancel();
            assert!(entry.commit(false).is_err());
            b.publish();
            let result = watch.take().unwrap().unwrap();
            assert!(result.valid());
            assert_eq!(result.dispatched, u8::from(sent));
            assert_eq!(
                result.state,
                if cancel {
                    ACTIVATION_CANCELLED
                } else if sent {
                    ACTIVATION_UNKNOWN_COMPLETION
                } else {
                    ACTIVATION_REJECTED
                }
            );
            assert_eq!(b.submit(request(), k, ""), Ok(t));
            let other = b.reserve(7, 9, "").unwrap();
            let mut rotated = request();
            rotated.button.generation -= 2;
            if sent {
                assert_eq!(b.submit(rotated, other, ""), Err(Error::Conflict));
                assert!(b.needs_ui());
            }
            b.current(t).unwrap().finish(Ok(true));
            assert_eq!(b.current(t).unwrap().status, result);
            assert!(!b.needs_ui());
            assert!(b.submit(rotated, other, "").is_ok());
            assert!(b.current(t).is_err());
            assert_eq!(b.find(t, "").unwrap().status, result);
        }
    }
}

#[test]
fn timeout_is_never_confirmation_and_retirement_revokes_reservations() {
    for sent in [false, true] {
        let (mut b, k, t) = queued();
        let other = b.reserve(7, 9, "").unwrap();
        let mut watch = b.watch(t, "", None).unwrap();
        let entry = b.current(t).unwrap();
        if sent {
            entry.commit(false).unwrap();
        }
        entry.accepted -= Duration::from_secs(61);
        entry.finish(Ok(true));
        assert_eq!(
            entry.status.state,
            if sent {
                ACTIVATION_UNKNOWN_COMPLETION
            } else {
                ACTIVATION_REJECTED
            }
        );
        assert_eq!(entry.status.confirmed_micros, 0);
        assert!(entry.status.valid());
        assert!(!b.needs_ui());
        if sent {
            assert_eq!(b.submit(request(), other, ""), Err(Error::Conflict));
        }
        b.retire(7);
        assert_eq!(b.reserve(7, 9, ""), Err(Error::Stale));
        assert!(b.reserve(8, 9, "").is_ok());
        assert_eq!(watch.take().unwrap().unwrap().dispatched, u8::from(sent));
        for stale in [k, other] {
            assert_eq!(b.submit(request(), stale, ""), Err(Error::Stale));
        }
        assert!(b.current(t).is_err());
    }
}

#[test]
fn late_world_or_binding_loss_does_not_retry_an_inflight_command() {
    for sent in [false, true] {
        for world in [false, true] {
            let (mut b, k, t) = queued();
            let mut watch = b.watch(t, "", None).unwrap();
            if sent {
                b.current(t).unwrap().commit(false).unwrap();
            }
            if world {
                b.retire(7);
                assert_eq!(b.submit(request(), k, ""), Err(Error::Stale));
            } else {
                b.current(t).unwrap().detach(Error::Unavailable);
                b.publish();
                assert_eq!(b.submit(request(), k, ""), Ok(t));
                let e = b.current(t).unwrap();
                e.finish(Ok(true));
                assert!(e.commit(false).is_err());
                assert_eq!(e.blocks(), sent);
            }
            let status = watch.take().unwrap().unwrap();
            assert!(status.valid());
            assert_eq!(
                status.reason(),
                Some(if world {
                    Error::Stale
                } else {
                    Error::Unavailable
                })
            );
            assert_eq!(
                status.state,
                if sent {
                    ACTIVATION_UNKNOWN_COMPLETION
                } else {
                    ACTIVATION_REJECTED
                }
            );
            assert!(!b.needs_ui());
        }
    }
}

#[test]
fn eviction_cannot_make_a_consumed_key_executable_again() {
    let (mut b, k, t) = queued();
    b.current(t).unwrap().commit(false).unwrap();
    b.current(t).unwrap().finish(Ok(true));
    for _ in 0..LIMIT {
        let key = b.reserve(7, 9, "").unwrap();
        let ticket = b.submit(request(), key, "").unwrap();
        b.current(ticket).unwrap().cancel();
    }
    assert_eq!(b.submit(request(), k, ""), Err(Error::Stale));
}

#[test]
#[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
fn world_guest_receives_one_terminal_status_and_replays_the_same_request() {
    use crate::player::{
        game::{
            Game,
            Resume::Inapi,
            tests::{expect, module},
        },
        wasm,
    };
    use gatekit_sdk::{
        INAPI_PARTY_CONTROLLED, INAPI_UI_ACTIVATE, INAPI_UI_KEY,
        inapi::{INAPI_UI_WAIT, encode},
    };
    // Supply one already-discovered visual and model the engine. The guest,
    // exact request codec, receipt book and wake path run as in a package.
    let guest = module(
        r#"
        use gatekit_sdk::inapi::{UiKey, guest::{WorldGame,emit}};
        gatekit_sdk::world_task!(run);
        async fn run(game: WorldGame) -> Result<(),String> {
            let actor = *game.party().controlled().await?;
            let ui = game.ui();
            let button = UiKey { generation:u64::MAX, id:9_007_199_254_740_993, player:0 };
            let key = ui.key().await?;
            let ticket = ui.activate(button,actor,key).await?;
            let result = ui.wait(ticket).await?;
            assert_eq!(ui.activate(button,actor,key).await?, ticket);
            emit(result.state_name());
            Ok(())
        }
    "#,
    );
    let wake = Wake::new().unwrap();
    let r = request();
    let hero = Controlled {
        world: r.actor.world,
        player: r.player,
        uuid: r.actor.uuid,
        instance: r.actor.instance,
        revision: 1,
        age_micros: 0,
    };
    for observed in [true, false] {
        let owner = "wasm:test/buttons:1";
        let mut game = Game::package("test/buttons", 1, hero.world);
        game.renew();
        let mut task = guest.start().unwrap();
        let mut b = Book::default();
        let select = expect(&mut task, &[], INAPI_PARTY_CONTROLLED);
        let actor = game
            .request(
                INAPI_PARTY_CONTROLLED,
                &select,
                Some(Ok(hero)),
                &AtomicU64::new(hero.world),
                &wake,
            )
            .unwrap()
            .unwrap();
        assert!(expect(&mut task, &actor.bytes(), INAPI_UI_KEY).is_empty());
        let key = b.reserve(hero.world, 9, owner).unwrap();
        let input = expect(
            &mut task,
            &Inapi(INAPI_UI_KEY, encode(Ok(key))).bytes(),
            INAPI_UI_ACTIVATE,
        );
        assert_eq!(ActivationRequest::decode_with(&input), Some((r, key)));
        let ticket = b.submit(r, key, owner).unwrap();
        let accepted = Inapi(INAPI_UI_ACTIVATE, encode(Ok(ticket))).bytes();
        let wait = expect(&mut task, &accepted, INAPI_UI_WAIT);
        assert_eq!(ActivationTicket::decode(&wait), Some(ticket));
        assert_eq!(
            game.wait(INAPI_UI_WAIT, b.watch(ticket, owner, Some(wake.clone()))),
            None
        );
        b.current(ticket).unwrap().commit(false).unwrap();
        b.publish();
        assert_eq!(game.notification(), None);
        b.current(ticket).unwrap().finish(if observed {
            Ok(true)
        } else {
            Err(Error::Changed)
        });
        b.publish();
        let status = game.notification().unwrap();
        assert_eq!(expect(&mut task, &status.bytes(), INAPI_UI_ACTIVATE), input);
        assert_eq!(b.submit(r, key, owner), Ok(ticket));
        assert!(b.current(ticket).unwrap().commit(false).is_err());
        let end = task.poll_installed(&accepted).unwrap();
        assert_eq!(end.wait, wasm::Wait::Done);
        assert_eq!(
            end.output,
            if observed {
                "Confirmed"
            } else {
                "UnknownCompletion"
            }
        );
        assert_eq!(game.notification(), None);
    }
}
