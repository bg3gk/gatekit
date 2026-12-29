use super::*;
use crate::player::inapi::reaction::{fixture as source, tool_next};
use sdk::inapi::{INAPI_COMBAT_WAIT, INAPI_OPEN_WAIT, OpenStatus, OpenTicket};

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn deferred_effects_release_each_generation_between_guest_calls() {
    let _table = source::TABLE.lock().unwrap();
    let current = AtomicU64::new(HERO.world);
    let wake = Wake::new().unwrap();
    for case in ["cancel", "replace", "world", "trap", "exit"] {
        let mut tasks = Tasks::new("actions", &current, &wake);
        let guest = if case == "trap" {
            compile("exhaust_action")
        } else {
            MODULE.clone()
        };
        tasks.start(guest, None, HERO.world).unwrap();
        tasks.start(MODULE.clone(), None, HERO.world).unwrap();
        let key = tasks.live[0].info.key;
        let cursor = reaction::snapshot(&mut tasks.live[0], &wake, Some(source::offer()));
        let owner = tasks.live[0]
            .info
            .game
            .reader
            .as_ref()
            .unwrap()
            .owner
            .clone();
        let (first, confirm) = source::decline(&wake);
        let (b, second) = inapi::notice::fixture::<OpenStatus>(&wake);
        assert!(
            tasks.live[0]
                .info
                .game
                .wait(INAPI_COMBAT_WAIT, Ok(first))
                .is_none()
        );
        assert!(
            tasks.live[1]
                .info
                .game
                .wait(INAPI_OPEN_WAIT, Ok(second))
                .is_none()
        );
        for _ in 0..10 {
            tasks.pump(|_| panic!("idle tasks must stay asleep"));
        }
        assert!(tasks.live.iter().all(|t| t.info.polls == 1));
        assert_eq!(source::publish(Ok(None)), 1);
        tasks.pump(|_| panic!("question end cannot wake an answer wait"));
        if case == "exit" {
            drop(tasks);
            assert_eq!(tool_next(&owner, cursor), Err(Error::Stale));
            assert!(!b(Err(Error::Stale)));
            // The accepted decision still owns its receipt. A late Story
            // confirmation cannot revive the guest or dispatch it again.
            confirm();
            continue;
        }
        if case == "cancel" {
            tasks.command(Command::Cancel(key), HERO.world).unwrap();
        }
        // After cancellation or just before replacement, exit and a trap.
        // The book must retain exactly one receipt in either order.
        confirm();
        match case {
            "replace" => {
                tasks.start(MODULE.clone(), Some(key), HERO.world).unwrap();
            }
            "world" => current.store(u64::MAX, Release),
            _ => {}
        }
        assert!(b(Err(Error::Unavailable)));
        tasks.pump(|_| {});
        assert_eq!(tool_next(&owner, cursor), Err(Error::Stale));
        assert!(!b(Err(Error::Stale)));
        if case == "world" {
            assert!(tasks.live.iter().all(|t| t.info.output == "left"));
            current.store(HERO.world, Release);
        } else {
            let other = tasks.history.iter().find(|r| r.key != key).unwrap();
            assert_eq!(other.status, Status::Completed);
            assert_eq!(other.game.cost.wakes, 1);
            let retired = tasks.history.iter().find(|r| r.key == key).unwrap();
            assert_eq!(
                retired.status,
                match case {
                    "cancel" => Status::Cancelled,
                    "replace" => Status::Replaced,
                    _ => Status::Failed,
                }
            );
            if case == "replace" {
                assert_eq!(tasks.live[0].info.polls, 1);
                assert_eq!(tasks.live[0].info.key.generation, 2);
            }
        }
        tasks.pump(|_| panic!("duplicate delivery"));
    }
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn early_action_results_and_failures_never_park_or_restore_quota() {
    let current = AtomicU64::new(HERO.world);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("actions", &current, &wake);
    tasks.start(MODULE.clone(), None, HERO.world).unwrap();
    let task = &mut tasks.live[0];
    let (send, watch) = inapi::notice::fixture::<OpenStatus>(&wake);
    assert!(send(Err(Error::Stale)));
    assert_eq!(
        task.info.game.wait(INAPI_OPEN_WAIT, Ok(watch)),
        Some(encode::<OpenStatus>(Err(Error::Stale)))
    );
    assert!(!send(Err(Error::Stale)));
    assert_eq!(
        task.info
            .game
            .wait::<OpenStatus>(INAPI_OPEN_WAIT, Err(Error::Capacity)),
        Some(encode::<OpenStatus>(Err(Error::Capacity)))
    );
    let mut stale = [0; OpenTicket::SIZE];
    OpenTicket { world: 1, id: 1 }.encode(&mut stale).unwrap();
    for key in [
        INAPI_OPEN_WAIT,
        sdk::INAPI_OPEN_STATUS,
        sdk::INAPI_OPEN_CANCEL,
    ] {
        assert_eq!(
            task.request(key, &stale, None, &current, &wake).unwrap(),
            Some(reply(key, encode::<OpenStatus>(Err(Error::Stale))))
        );
    }
    assert_eq!(task.info.game.remaining, IMMEDIATE - 3);
    assert!(!task.info.game.watching());
    tasks.pump(|_| panic!("already consumed"));
}
