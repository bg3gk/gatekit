use super::*;
use crate::player::{inapi::reaction::fixture as source, wasm};
use inapi::health::fixture::{TABLE, publish, subscribe};
use sdk::inapi::{DECLINE, INAPI_COMBAT_WAIT, ReactionRequest, ReactionTicket};
use sdk::{
    INAPI_HEALTH_NEXT as NEXT, INAPI_HEALTH_SUBSCRIBE as START, INAPI_HEALTH_UNSUBSCRIBE as STOP,
    INAPI_PARTY_CONTROLLED as SELECT,
};

const HERO: Controlled = Controlled {
    world: u64::MAX - 1,
    player: 1,
    instance: (1 << 56) + 1,
    uuid: [42; 16],
    revision: 1,
    age_micros: 0,
};

pub(in crate::player) fn module(source: &str) -> wasm::TaskFactory {
    let bytes = wasm::world_guest(source);
    let requirements = gatekit_packages::wasm(&bytes).unwrap();
    wasm::Guest::load(&bytes, &requirements)
        .unwrap()
        .world()
        .unwrap()
}

#[test]
fn activation_requests_cannot_cross_guest_world_or_ticket_boundaries() {
    use sdk::inapi::{
        ActivationKey, ActivationRequest, ActivationStatus, ActivationTicket, INAPI_UI_WAIT, UiKey,
    };
    let current = AtomicU64::new(HERO.world);
    let wake = Wake::new().unwrap();
    let mut game = Game::package("test/buttons", 3, HERO.world);
    game.renew();
    let stale = ActivationTicket {
        world: 7,
        session: 13,
        id: 2,
    };
    let mut bytes = [0; ActivationTicket::SIZE];
    stale.encode(&mut bytes).unwrap();
    for op in [INAPI_UI_WAIT, sdk::INAPI_UI_STATUS, sdk::INAPI_UI_CANCEL] {
        assert_eq!(
            game.request(op, &bytes, None, &current, &wake).unwrap(),
            Some(reply(op, encode::<ActivationStatus>(Err(Error::Stale))))
        );
    }
    let mut bytes = [0; ActivationRequest::SIZE + ActivationKey::SIZE];
    let request = ActivationRequest {
        reveal: None,
        move_item: None,
        button: UiKey {
            generation: 32,
            id: 4,
            player: 0,
        },
        actor: sdk::inapi::Target {
            world: 7,
            ..HERO.target()
        },
        player: 1,
    };
    request
        .encode_with(
            ActivationKey {
                world: 7,
                session: 13,
                id: 1,
            },
            &mut bytes,
        )
        .unwrap();
    let op = sdk::INAPI_UI_ACTIVATE;
    assert_eq!(
        game.request(op, &bytes, None, &current, &wake).unwrap(),
        Some(reply(op, encode::<ActivationTicket>(Err(Error::Stale))))
    );
    assert!(
        game.request(op, &bytes[1..], None, &current, &wake)
            .is_err()
    );
    assert_eq!(
        game.request(INAPI_UI_WAIT, &bytes, None, &current, &wake)
            .unwrap(),
        Some(reply(
            INAPI_UI_WAIT,
            encode::<ActivationStatus>(Err(Error::Invalid))
        ))
    );
    assert_eq!((game.cost.waits, game.cost.submissions), (0, 0));
    assert!(!game.watching());
}

pub(in crate::player) fn maximum_summary() -> Resume {
    use sdk::inapi::{
        CONTAINER, Found, Health, Position, SUMMARY_LIMIT, SUMMARY_SCHEMA, SUMMARY_SECTIONS,
        SUMMARY_SIZE, SUMMARY_VALUE, Summary, SummaryNearby, SummarySection, encode_summary,
    };
    sdk::summary_section! {
        pub mod counts {
            operation: "sample/shop/stock", generation: 1, policy: Fair,
            description: "Units held in each bin.", response Counts {
                one: [u8;32], two: [u8;32], three: [u8;32], four: [u8;32]
            },
        }
    }
    let mut schema = counts::SECTION.schema();
    let extra = SUMMARY_SCHEMA - schema.encode().unwrap().len();
    schema.description.push_str(&"é".repeat(extra / 2));
    if !extra.is_multiple_of(2) {
        schema.description.push('x');
    }
    let rows = (0..SUMMARY_LIMIT)
        .map(|i| Found {
            instance: i as u64 + 1,
            uuid: [i as u8 + 1; 16],
            kind: CONTAINER,
            x: i as f32,
            y: 0.,
            z: 0.,
        })
        .collect();
    let sections = (1..=SUMMARY_SECTIONS)
        .map(|i| {
            schema.generation = i as u32;
            SummarySection {
                schema: schema.clone(),
                token: u64::MAX - i as u64,
                revision: u64::MAX,
                age_micros: 17,
                value: Ok(vec![i as u8; SUMMARY_VALUE]),
            }
        })
        .collect();
    let payload = encode_summary(Ok(Summary {
        world: HERO.world,
        hero: Ok(HERO),
        health: Ok(Health {
            current: 4,
            maximum: 10,
            revision: HERO.revision,
            age_micros: 0,
        }),
        position: Ok(Position {
            x: 0.,
            y: 0.,
            z: 0.,
            revision: HERO.revision,
            age_micros: 0,
        }),
        nearby: Ok(SummaryNearby {
            revision: 2,
            age_micros: 1,
            total: SUMMARY_LIMIT as u32,
            rows,
        }),
        sections,
        sections_error: None,
    }));
    assert_eq!(payload.len(), SUMMARY_SIZE);
    reply(sdk::INAPI_SUMMARY, payload)
}

#[test]
#[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
fn summary_at_the_wire_limit_fits_one_guest_turn() {
    let world = module(
        r#"
        use gatekit_sdk::inapi::{guest::{WorldGame, emit}, SUMMARY_SECTIONS, SUMMARY_VALUE};
        gatekit_sdk::world_task!(run);
        async fn run(game: WorldGame) -> Result<(), String> {
            let summary = game.summary().await?;
            assert!(summary.sections_error.is_none());
            assert_eq!(summary.sections.len(), SUMMARY_SECTIONS);
            assert!(summary.to_string().contains("sample/shop/stock one=1,1,1…"));
            for row in summary.sections {
                assert_eq!(row.revision, u64::MAX);
                assert_eq!(row.value?, vec![row.schema.generation as u8; SUMMARY_VALUE]);
            }
            emit(summary.hero?.instance);
            Ok(())
        }
    "#,
    );
    let mut task = world.start().unwrap();
    assert!(expect(&mut task, &[], sdk::INAPI_SUMMARY).is_empty());
    let frame = maximum_summary().bytes();
    assert!(frame.len() <= wasm::SCRATCH);
    let before = wasm::metrics();
    let turn = task.poll_installed(&frame).unwrap();
    eprintln!(
        "{} bytes, {} fuel",
        frame.len(),
        wasm::metrics().fuel - before.fuel
    );
    assert_eq!(turn.wait, wasm::Wait::Done);
    assert_eq!(turn.output, HERO.instance.to_string());
}

#[test]
fn inspection_checks_guest_world_and_cursor_before_dispatch() {
    use sdk::inapi::{InspectRequest, SectionCursor};
    let wake = Wake::new().unwrap();
    let world = AtomicU64::new(HERO.world);
    let mut game = Game::package("test/reader", 1, HERO.world);
    game.renew();
    let mut input = InspectRequest::new(HERO.target(), None);
    input.world -= 1;
    let bad = Some(SectionCursor {
        selection: 1,
        offset: 1,
    });
    for (request, error) in [
        (input, Error::Stale),
        (InspectRequest::new(HERO.target(), bad), Error::Invalid),
    ] {
        let mut bytes = [0; InspectRequest::SIZE];
        request.encode(&mut bytes).unwrap();
        let result = game.request(sdk::INAPI_INSPECT, &bytes, None, &world, &wake);
        assert_eq!(
            result,
            Ok(Some(reply(sdk::INAPI_INSPECT, vec![error as u8])))
        );
    }
    assert_eq!(game.cost.reads, 0);
    assert_eq!(game.remaining, IMMEDIATE - 2);
}

#[test]
fn installed_owners_do_not_share_reservations_or_subscriptions() {
    let a = Game::package("first", 1, 7);
    let b = Game::package("second", 1, 7);
    let later = Game::package("first", 2, 7);
    let console = Game::console(1, 1, 7);
    assert_eq!(a.action_owner, a.reader_owner);
    for other in [b, later, console] {
        assert_ne!(a.action_owner, other.action_owner);
        assert_ne!(a.reader_owner, other.reader_owner);
    }
}

pub(in crate::player) fn expect(task: &mut wasm::Task, input: &[u8], expected: u32) -> Vec<u8> {
    let turn = task.poll_installed(input).unwrap();
    let wasm::Wait::Inapi(key, data) = turn.wait else {
        panic!("expected {expected}, got {turn:?}")
    };
    assert_eq!(key, expected);
    data
}

// Replace only the engine's selection and initial HP. Use real guest
// requests, journal, cursors and wake signals from that point on.
fn arm(task: &mut wasm::Task, game: &mut Game, world: &AtomicU64, wake: &Wake) -> HealthUpdate {
    game.renew();
    assert!(expect(task, &[], SELECT).is_empty());
    let selection = game
        .request(SELECT, &[], Some(Ok(HERO)), world, wake)
        .unwrap()
        .unwrap();
    let input = expect(task, &selection.bytes(), START);
    assert_eq!(Target::decode(&input), Some(HERO.target()));
    let first = game.register(&input, subscribe).unwrap();
    let snapshot = reply(START, encode_health_update(Ok(Some(first))));
    let cursor = expect(task, &snapshot.bytes(), NEXT);
    assert_eq!(
        game.request(NEXT, &cursor, None, world, wake).unwrap(),
        None
    );
    first
}

#[test]
#[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
fn installed_health_release_is_bound_to_one_reader() {
    let module = module(
        r#"
        use gatekit_sdk::inapi::{guest::{WorldGame, emit}, Error};
        gatekit_sdk::world_task!(run);
        async fn run(game: WorldGame) -> Result<(), String> {
            let mut watch = game.party().controlled().await?.watch_health().await?;
            let hp = watch.next().await?.event.current()?.ok_or("lost target")?;
            let id = watch.unsubscribe().await?;
            assert_eq!(watch.unsubscribe().await?, id);
            assert_eq!(watch.next().await, Err(Error::Stale));
            emit(hp.current);
            Ok(())
        }
    "#,
    );
    let mut task = module.start().unwrap();
    let _table = TABLE.lock().unwrap();
    let wake = Wake::new().unwrap();
    let world = AtomicU64::new(HERO.world);
    let mut game = Game::package("test/first", 1, HERO.world);
    let mut peer = Game::package("test/second", 1, HERO.world);
    let first = arm(&mut task, &mut game, &world, &wake);
    peer.renew();
    let mut input = [0; Target::SIZE];
    HERO.target().encode(&mut input).unwrap();
    let second = peer.register(&input, subscribe).unwrap();
    assert_eq!(publish(first.cursor, Some(7)), Ok(1));
    let change = game.notification().unwrap();
    game.renew();
    let id = expect(&mut task, &change.bytes(), STOP);
    assert_eq!(peer.unsubscribe(STOP, &id), Err(Error::Stale));
    assert_eq!(
        game.unsubscribe(sdk::INAPI_COMBAT_UNSUBSCRIBE, &id),
        Err(Error::Stale)
    );
    let receipt = game
        .request(STOP, &id, None, &world, &wake)
        .unwrap()
        .unwrap();
    let turn = task.poll_installed(&receipt.bytes()).unwrap();
    assert_eq!(turn.wait, wasm::Wait::Done);
    assert_eq!(turn.output, "7");
    game.finish_delivery();
    assert_eq!(game.cost.wakes, 1);
    assert!(!game.watching());
    assert_eq!(publish(first.cursor, Some(6)), Err(Error::Stale));
    // The other reader still owns the buffered change. Only its next
    // request arms a signal for a later publication.
    let mut cursor = [0; ReactionCursor::SIZE];
    second.cursor.encode(&mut cursor).unwrap();
    assert!(
        peer.request(NEXT, &cursor, None, &world, &wake)
            .unwrap()
            .is_some()
    );
    assert_eq!(peer.cost.updates, 1);
    assert_eq!(peer.notification(), None);
    let after = ReactionCursor {
        position: second.cursor.position + 1,
        ..second.cursor
    };
    after.encode(&mut cursor).unwrap();
    assert_eq!(
        peer.request(NEXT, &cursor, None, &world, &wake).unwrap(),
        None
    );
    assert_eq!(publish(second.cursor, Some(6)), Ok(1));
    assert_eq!(game.notification(), None);
    assert!(peer.notification().is_some());
    assert_eq!(peer.cost.updates, 2);
    drop(peer);
    assert_eq!(publish(second.cursor, Some(5)), Err(Error::Stale));
}

#[test]
#[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
fn installed_reaction_rejection_uncertainty_and_replacement() {
    let module = module(
        r#"
        use gatekit_sdk::inapi::guest::{WorldGame, emit};
        gatekit_sdk::world_task!(run);
        async fn run(game: WorldGame) -> Result<(), String> {
            let combat = game.combat();
            let stream = combat.subscribe().await?;
            let choice = stream.current()?.ok_or("no offer")?;
            let key = combat.key().await?;
            let ticket = choice.decline_with(key).await?;
            let status = combat.wait(ticket).await?;
            emit(format_args!("{} {} {:?}", status.state_name(), status.dispatched, status.reason()));
            Ok(())
        }
    "#,
    );
    let _table = source::TABLE.lock().unwrap();
    let wake = Wake::new().unwrap();
    let offer = source::offer();
    for (sent, replaced) in [(false, false), (true, false), (true, true)] {
        let mut task = module.start().unwrap();
        let mut game = Game::package("test/answer", 1, offer.world);
        let mut next = Game::package("test/answer", 2, offer.world);
        let subscribe = sdk::INAPI_COMBAT_SUBSCRIBE;
        assert!(expect(&mut task, &[], subscribe).is_empty());
        assert_eq!(game.begin_combat(&wake, source::begin), None);
        source::publish(Ok(Some(offer)));
        let first = game.notification().unwrap();
        let reserve = sdk::INAPI_COMBAT_KEY;
        assert!(expect(&mut task, &first.bytes(), reserve).is_empty());
        game.finish_delivery();
        let owner = &game.action_owner;
        let (mut book, key) = source::Answers::reserve(owner);
        let answer = sdk::INAPI_COMBAT_ANSWER;
        let input = expect(&mut task, &reply(reserve, encode(Ok(key))).bytes(), answer);
        let (request, received) = ReactionRequest::decode_with(&input).unwrap();
        assert_eq!(received, key);
        assert_eq!(request.decision, DECLINE);
        assert_eq!(
            book.submit(request, key, &next.action_owner),
            Err(Error::Stale)
        );
        let ticket = book.submit(request, key, owner).unwrap();
        let wait = expect(
            &mut task,
            &reply(answer, encode(Ok(ticket))).bytes(),
            INAPI_COMBAT_WAIT,
        );
        assert_eq!(ReactionTicket::decode(&wait), Some(ticket));
        assert!(matches!(
            book.watch(ticket, &wake, &next.action_owner),
            Err(Error::Stale)
        ));
        let watch = book.watch(ticket, &wake, owner);
        assert_eq!(game.wait(INAPI_COMBAT_WAIT, watch), None);
        assert_eq!(game.notification(), None);
        if replaced {
            game.clear();
        }
        book.lose_observation(sent);
        assert_eq!(book.submit(request, key, &game.action_owner), Ok(ticket));
        assert_eq!(
            book.submit(request, key, &next.action_owner),
            Err(Error::Stale)
        );
        assert_eq!(next.notification(), None);
        if !replaced {
            let result = game.notification().unwrap();
            let turn = task.poll_installed(&result.bytes()).unwrap();
            assert_eq!(turn.wait, wasm::Wait::Done);
            assert_eq!(
                turn.output,
                if sent {
                    "UnknownCompletion 1 Some(Changed)"
                } else {
                    "Rejected 0 Some(Changed)"
                }
            );
            game.finish_delivery();
            assert_eq!(game.cost.wakes, 2);
        }
        assert_eq!(game.notification(), None);
    }
}

#[test]
#[ignore = "manual cost, requires GATEKIT_WORLD_SDK"]
fn installed_health_cost() {
    use std::hint::black_box;

    let module = module(
        r#"
        use gatekit_sdk::inapi::guest::WorldGame;
        gatekit_sdk::world_task!(run);
        async fn run(game: WorldGame) -> Result<(), String> {
            let mut watch = game.party().controlled().await?.watch_health().await?;
            loop {
                std::hint::black_box(watch.next().await?);
            }
        }
    "#,
    );
    let mut task = module.start().unwrap();
    let _table = TABLE.lock().unwrap();
    let wake = Wake::new().unwrap();
    let world = AtomicU64::new(HERO.world);
    let mut game = Game::package("test/cost", 1, HERO.world);
    let first = arm(&mut task, &mut game, &world, &wake);
    let initial = wasm::metrics();
    let mut idle = Vec::with_capacity(100);
    let mut publication = Vec::with_capacity(1_000);
    let mut delivery = Vec::with_capacity(1_000);
    let mut guest = Vec::with_capacity(1_000);
    // A single empty check can fall below timer resolution. Report the
    // mean cost per check in each batch of one hundred.
    for _ in 0..100 {
        let start = Instant::now();
        for _ in 0..100 {
            assert_eq!(black_box(&mut game).notification(), None);
        }
        idle.push(start.elapsed().as_nanos() as u64 / 100);
    }
    assert_eq!(wasm::metrics(), initial);
    assert_eq!(game.cost.wakes, 0);
    // Exclude scheduling and log I/O. Include the entire reply, poll and
    // rearm in delivery. Publish measures a synthetic journal write.
    for i in 0..1_050 {
        let before = wasm::metrics();
        let start = Instant::now();
        assert_eq!(
            publish(first.cursor, Some(if i % 2 == 0 { 7 } else { 10 })),
            Ok(1)
        );
        let published = Instant::now();
        let change = game.notification().unwrap();
        game.renew();
        let cursor = expect(&mut task, &change.bytes(), NEXT);
        assert_eq!(
            game.request(NEXT, &cursor, None, &world, &wake).unwrap(),
            None
        );
        game.finish_delivery();
        let elapsed = published.elapsed();
        if i >= 50 {
            publication.push(published.duration_since(start).as_nanos() as u64);
            delivery.push(elapsed.as_nanos() as u64);
            guest.push(wasm::metrics().guest_ns - before.guest_ns);
        }
    }
    assert_eq!(game.cost.wakes, 1_050);
    assert_eq!(game.cost.updates, game.cost.wakes);
    let after = wasm::metrics();
    println!(
        "idle checks=10000 polls=0 event wakes={} memory={} mean fuel={}",
        game.cost.wakes,
        after.memory,
        (after.fuel - initial.fuel) / game.cost.wakes
    );
    for (name, mut ns) in [
        ("idle_per_check_batch_100", idle),
        ("publish", publication),
        ("delivery", delivery),
        ("wasmi_call", guest),
    ] {
        ns.sort_unstable();
        let n = ns.len();
        println!(
            "{name} n={n} ns p50={} p95={} p99={} max={}",
            ns[n / 2 - 1],
            ns[n * 95 / 100 - 1],
            ns[n * 99 / 100 - 1],
            ns[n - 1]
        );
    }
}
