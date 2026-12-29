use super::*;
use crate::player::{
    developer::tasks::{
        Command, Record, Status, Step, Tasks,
        tests::{MODULE, compile},
    },
    game::{IMMEDIATE, Source, target},
    inapi,
    inapi::health::fixture::{TABLE, publish, subscribe},
    wasm,
};
use Resume::Inapi as reply;
use gatekit_sdk::inapi::{
    Controlled, Error, HealthCursor, HealthEvent, HealthUpdate, HitPoints, ReactionCursor,
    ReactionSubscription, ReactionUpdate, Target, encode, encode_health_update,
    encode_reaction_update,
};
use std::sync::atomic::Ordering::Release;

mod actions;
mod catalog;
mod cost;
mod nearby;
mod reaction;

const HERO: Target = Target {
    world: u64::MAX - 1,
    uuid: [42; 16],
    instance: (1 << 56) + 1,
};

fn hero() -> [u8; Target::SIZE] {
    let mut bytes = [0; Target::SIZE];
    HERO.encode(&mut bytes).unwrap();
    bytes
}

fn next(tasks: &mut Tasks<'_>, cursor: HealthCursor) -> Result<Option<Resume>, String> {
    let mut bytes = [0; HealthCursor::SIZE];
    cursor.encode(&mut bytes).unwrap();
    tasks.live[0].request(
        sdk::INAPI_HEALTH_NEXT,
        &bytes,
        None,
        tasks.current,
        tasks.wake,
    )
}

// Supply HP in place of the client view only. The book, one-shot wake,
// cursor validation, cancellation and Wasm store all use their live paths.
fn start(tasks: &mut Tasks<'_>, module: Vec<u8>) -> HealthCursor {
    tasks.start(module, None, HERO.world).unwrap();
    assert_eq!(tasks.live.len(), 1);
    tasks.live[0]
        .info
        .game
        .register(&hero(), subscribe)
        .unwrap()
        .cursor
}

#[test]
fn exact_target_and_immediate_quota() {
    assert_eq!(target(&hero(), HERO.world), Ok(HERO));
    assert_eq!(target(&hero(), HERO.world + 1), Err(Error::Stale));
    assert_eq!(target(&hero()[..31], HERO.world), Err(Error::Invalid));
    assert_eq!(target(&[0; 32], HERO.world), Err(Error::Invalid));
    let mut game = Game::console(1, 1, HERO.world);
    game.renew();
    for _ in 0..IMMEDIATE {
        game.clear();
        game.charge().unwrap();
    }
    assert!(game.charge().is_err());
}

#[test]
fn input_owner_retires_on_archive_or_world_change_while_awaiting_a_sample() {
    use crate::player::{input_register, input_retire};
    use sdk::inapi::KeyboardState;
    let current = AtomicU64::new(0);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("input", &current, &wake);
    for change_world in [false, true] {
        let key = tasks.reserve(None).unwrap();
        let mut task = Task {
            info: Record::new(key, 0, 0),
            issued: key.generation,
            guest: None,
            stream: None,
        };
        task.info.status = Status::Pending;
        task.info.game.renew();
        // A structurally valid call registers this task. An invalid slot
        // cannot reach the game in this fixture.
        task.request(sdk::INAPI_PAD_READ, &[2], None, &current, &wake)
            .unwrap();
        let owner = format!("console:task:{}:{}:0", key.id, key.generation);
        assert_eq!(input_register(&owner), Err(Error::Busy));
        let (publish, sample) = inapi::notice::fixture::<KeyboardState>(&wake);
        assert!(
            task.info
                .game
                .wait(sdk::INAPI_KEYBOARD_NEXT, Ok(sample))
                .is_none()
        );
        tasks.admit(task, None).unwrap();
        assert!(tasks.live[0].receive(&current, &wake).is_none());
        if change_world {
            current.store(1, Release);
            assert_eq!(
                tasks.live[0].receive(&current, &wake).unwrap().event(),
                Some("WorldLeft")
            );
        } else {
            tasks.command(Command::Cancel(key), 0).unwrap();
            assert_eq!(tasks.history.back().unwrap().status, Status::Cancelled);
        }
        // Both the live task waiting for the next world and its archived
        // transcript may outlive the reader. Neither retains the lease.
        assert!(!publish(Err(Error::Stale)));
        input_register(&owner).unwrap();
        input_retire(&owner);
    }
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn stale_or_illegal_requests_do_not_cross_generation_or_replenish_fuel() {
    let current = AtomicU64::new(HERO.world - 1);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let world = current.load(Acquire);
    tasks.start(MODULE.clone(), None, world).unwrap();
    let task = &mut tasks.live[0];
    let key = task.info.key;
    for (op, input) in [
        (sdk::INAPI_COMBAT_KEY, &[0][..]),
        (sdk::INAPI_COMBAT_SUBSCRIBE, &[0]),
        (sdk::INAPI_COMBAT_BEGIN, &[]),
        (sdk::INAPI_COMBAT_INITIAL, &[0; ReactionSubscription::SIZE]),
        (sdk::INAPI_COMBAT_ANSWER, &hero()[..]),
        (sdk::INAPI_COMBAT_REACTIONS, &[0]),
        (sdk::INAPI_ARM, &[]),
        (sdk::INAPI_OPEN_KEY, &[0]),
        (sdk::INAPI_CHARACTER_OPEN_WITH, &hero()[..]),
        (sdk::INAPI_PARTY_CONTROLLED, &[0]),
        (sdk::INAPI_CHARACTER_HEALTH, &hero()[..31]),
    ] {
        assert!(task.request(op, input, None, &current, &wake).is_err());
    }
    let data = task
        .request(sdk::INAPI_CHARACTER_HEALTH, &hero(), None, &current, &wake)
        .unwrap()
        .unwrap();
    assert_eq!(
        data,
        reply(
            sdk::INAPI_CHARACTER_HEALTH,
            encode::<sdk::inapi::Health>(Err(Error::Stale))
        )
    );
    assert_eq!(task.info.game.cost.reads, 1);
    let error = tasks
        .start(compile("bad_read"), Some(key), world)
        .unwrap_err();
    assert_eq!(error, "Unavailable");
    let error = tasks
        .start(compile("fast_loop"), Some(key), world)
        .unwrap_err();
    assert!(error.contains("request limit"));
    let failed = tasks.history.back().unwrap();
    assert_eq!(failed.polls, IMMEDIATE as u64 + 1);
    assert_eq!(failed.game.cost.reads, IMMEDIATE as u64);
    assert_eq!(tasks.live.len(), 1);
    assert_eq!(tasks.live[0].info.key, key);
    current.store(HERO.world, Release);
    assert_eq!(
        tasks.live[0]
            .request(sdk::INAPI_PARTY_CONTROLLED, &[], None, &current, &wake)
            .unwrap()
            .unwrap()
            .event(),
        Some("WorldLeft")
    );
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn buffered_change_idle_then_wake_and_release() {
    let _table = TABLE.lock().unwrap();
    let current = AtomicU64::new(HERO.world);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let cursor = start(&mut tasks, MODULE.clone());
    let task = &tasks.live[0];
    let newer = HealthCursor {
        position: 1,
        ..cursor
    };
    assert_eq!(task.info.game.position.as_deref(), Some("0"));
    assert_eq!(publish(cursor, Some(7)), Ok(1));
    let expected = HealthUpdate {
        event: HealthEvent::Changed(HitPoints {
            current: 7,
            maximum: 10,
        }),
        cursor: newer,
    };
    assert_eq!(
        next(&mut tasks, cursor).unwrap(),
        Some(reply(
            sdk::INAPI_HEALTH_NEXT,
            encode_health_update(Ok(Some(expected)))
        ))
    );
    for stale in [
        cursor,
        HealthCursor {
            id: newer.id + 1,
            ..newer
        },
        HealthCursor {
            session: 1,
            ..newer
        },
        HealthCursor { world: 1, ..newer },
    ] {
        assert_eq!(
            next(&mut tasks, stale).unwrap(),
            Some(reply(sdk::INAPI_HEALTH_NEXT, vec![Error::Stale as u8]))
        );
    }
    assert!(next(&mut tasks, newer).unwrap().is_none());
    assert_eq!(publish(cursor, Some(7)), Ok(0));
    let before = wasm::metrics();
    for _ in 0..1000 {
        tasks.pump(|_| panic!("empty wake"));
    }
    assert_eq!(wasm::metrics(), before);
    assert_eq!(tasks.live[0].info.game.cost.reads, 1);
    assert_eq!(publish(cursor, Some(10)), Ok(1));
    tasks.pump(|_| {});
    assert!(tasks.live.is_empty());
    let done = tasks.history.back().unwrap();
    assert_eq!(done.status, Status::Completed);
    assert_eq!(done.output, "observed");
    assert_eq!(done.game.position.as_deref(), Some("2"));
    assert_eq!(done.game.cost.updates, 2);
    assert_eq!(done.game.cost.wakes, 1);
    assert_eq!(publish(cursor, Some(7)), Err(Error::Stale));
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn cancellation_replacement_world_exit_and_resumption_limits_drop_readers() {
    let _table = TABLE.lock().unwrap();
    let current = AtomicU64::new(HERO.world);
    let wake = Wake::new().unwrap();
    for case in [
        "cancel",
        "exit",
        "replace",
        "world",
        "gap",
        "end",
        "exhaust",
        "resume_loop",
    ] {
        current.store(HERO.world, Release);
        let mut tasks = Tasks::new("fixture", &current, &wake);
        let module = match case {
            "exhaust" | "resume_loop" => compile(case),
            _ => MODULE.clone(),
        };
        let cursor = start(&mut tasks, module);
        let key = tasks.live[0].info.key;
        assert!(next(&mut tasks, cursor).unwrap().is_none());
        if case == "gap" {
            for i in 0..65 {
                assert_eq!(publish(cursor, Some(i % 10)), Ok(1));
            }
        } else {
            assert_eq!(publish(cursor, (case != "end").then_some(5)), Ok(1));
        }
        match case {
            "exit" => {
                // A wake has already been sent. Dropping the worker's tasks
                // must release the armed reader without another guest poll.
                let before = wasm::metrics();
                assert_eq!(tasks.active(), 1);
                drop(tasks);
                assert_eq!(publish(cursor, Some(7)), Err(Error::Stale));
                assert_eq!(wasm::metrics(), before);
                continue;
            }
            "cancel" => {
                tasks.command(Command::Cancel(key), HERO.world).unwrap();
            }
            "replace" => {
                tasks.start(MODULE.clone(), Some(key), HERO.world).unwrap();
            }
            "world" => current.store(u64::MAX, Release),
            _ => {}
        }
        tasks.pump(|_| {});
        assert_eq!(publish(cursor, Some(7)), Err(Error::Stale), "{case}");
        if case == "world" {
            assert_eq!(tasks.live[0].info.output, "left");
            tasks.pump(|_| {});
            assert_eq!(tasks.live[0].info.output, "left\nentered");
        } else {
            let record = tasks.history.back().unwrap();
            match case {
                "cancel" => assert_eq!(record.status, Status::Cancelled),
                "replace" => assert_eq!(record.status, Status::Replaced),
                "gap" => {
                    assert_eq!(record.game.gaps, 1);
                    assert_eq!(record.game.position.as_deref(), Some("65"));
                }
                "end" => assert_eq!(record.game.event, "Ended"),
                "exhaust" => assert!(record.error.as_ref().unwrap().contains("fuel")),
                "resume_loop" => assert!(record.error.as_ref().unwrap().contains("request limit")),
                _ => unreachable!(),
            }
        }
        tasks.pump(|_| panic!("late wake: {case}"));
    }
}
