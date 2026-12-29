use super::*;
mod input;
use gatekit_sdk::{
    INAPI_CHARACTER_HEALTH, INAPI_CHARACTER_POSITION, INAPI_CHARACTER_SNAPSHOT, INAPI_HEALTH_NEXT,
    INAPI_HEALTH_SUBSCRIBE, INAPI_PARTY_CONTROLLED,
    inapi::{Controlled, Health, HealthCursor, Position, Snapshot, encode, encode_health_update},
    services::Record,
};

fn resume(row: Value) -> Value {
    drive(row, |_| async { panic!("replayed initializer") })
}

const HERO: Controlled = Controlled {
    world: (1 << 53) + 1,
    player: 1,
    uuid: [0x81; 16],
    instance: u64::MAX,
    revision: 1,
    age_micros: 0,
};

fn bytes<R: Record>(record: R) -> Vec<u8> {
    let mut bytes = vec![0; R::LAYOUT.size];
    record.encode(&mut bytes).unwrap();
    bytes
}

fn reply(key: u32, bytes: Vec<u8>) -> Value {
    let mut frame = vec![0];
    frame.extend(key.to_le_bytes());
    frame.extend(bytes);
    drive(Delivery::try_from(frame.as_slice()).unwrap(), |_| async {
        panic!("replayed initializer")
    })
}

fn request(key: u32, bytes: Vec<u8>) -> Value {
    json!({"wait":"inapi","args":[key,bytes],"output":""})
}

#[test]
fn selection_is_live_and_subsequent_reads_keep_all_identity_bits() {
    let begin = drive(json!({"event":"Start","controlled":null}), |_| async {
        let a = game().party().controlled().await?;
        let b = game().party().controlled().await?;
        assert!(!a.same_instance(&b));
        let hp = a.health().await?;
        let position = a.position().await?;
        let both = a.snapshot().await?;
        assert_eq!((hp.current, hp.maximum), (both.current, both.maximum));
        assert_eq!(
            [position.x, position.y, position.z],
            [both.x, both.y, both.z]
        );
        assert_eq!(b.health().await, Err(InApiError::Stale));
        emit(format!("{} {}", hp.current, position.y));
        Ok(())
    });
    assert_eq!(begin, request(INAPI_PARTY_CONTROLLED, vec![]));
    assert_eq!(reply(INAPI_PARTY_CONTROLLED, encode(Ok(HERO))), begin);
    let other = Controlled {
        instance: HERO.instance - 1,
        ..HERO
    };
    assert_eq!(
        reply(INAPI_PARTY_CONTROLLED, encode(Ok(other))),
        request(INAPI_CHARACTER_HEALTH, bytes(HERO.target()))
    );
    let hp = Health {
        current: 7,
        maximum: 10,
        revision: 2,
        age_micros: 3,
    };
    assert_eq!(
        reply(INAPI_CHARACTER_HEALTH, encode(Ok(hp))),
        request(INAPI_CHARACTER_POSITION, bytes(HERO.target()))
    );
    let position = Position {
        x: 0.5,
        y: -37.5,
        z: 10.25,
        revision: 3,
        age_micros: 4,
    };
    assert_eq!(
        reply(INAPI_CHARACTER_POSITION, encode(Ok(position))),
        request(INAPI_CHARACTER_SNAPSHOT, bytes(HERO.target()))
    );
    let both = Snapshot {
        current: 7,
        maximum: 10,
        x: 0.5,
        y: -37.5,
        z: 10.25,
        revision: 4,
        age_micros: 5,
    };
    assert_eq!(
        reply(INAPI_CHARACTER_SNAPSHOT, encode(Ok(both))),
        request(INAPI_CHARACTER_HEALTH, bytes(other.target()))
    );
    assert_eq!(
        reply(
            INAPI_CHARACTER_HEALTH,
            encode::<Health>(Err(InApiError::Stale))
        ),
        json!({"wait":"done","output":"7 -37.5"})
    );
    assert!(FUTURE.take().is_none());
}

#[test]
fn health_keeps_the_cursor_across_gap_and_rejects_another_reader() {
    drive(json!({"event":"Start"}), |_| async {
        let mut watch = game().party().controlled().await?.watch_health().await?;
        assert_eq!(watch.initial().event.current()?.unwrap().current, 10);
        assert!(matches!(
            watch.next().await?.event,
            HealthEvent::Gap(Err(InApiError::Unavailable))
        ));
        assert_eq!(watch.next().await?.event.current()?.unwrap().current, 7);
        let before = watch.cursor();
        assert_eq!(watch.next().await, Err(InApiError::Unavailable));
        assert_eq!(watch.cursor(), before);
        assert_eq!(watch.next().await?.event, HealthEvent::Ended);
        assert_eq!(watch.next().await, Err(InApiError::Stale));
        Ok(())
    });
    assert_eq!(
        reply(INAPI_PARTY_CONTROLLED, encode(Ok(HERO))),
        request(INAPI_HEALTH_SUBSCRIBE, bytes(HERO.target()))
    );
    let mut cursor = HealthCursor {
        world: HERO.world,
        session: u64::MAX,
        id: (1 << 53) + 1,
        position: 0,
    };
    let deliver = |key, cursor, event| {
        reply(
            key,
            encode_health_update(Ok(Some(HealthUpdate { cursor, event }))),
        )
    };
    let hp = HitPoints {
        current: 10,
        maximum: 10,
    };
    assert_eq!(
        deliver(INAPI_HEALTH_SUBSCRIBE, cursor, HealthEvent::Snapshot(hp)),
        request(INAPI_HEALTH_NEXT, bytes(cursor))
    );
    cursor.position = 64;
    assert_eq!(
        deliver(
            INAPI_HEALTH_NEXT,
            cursor,
            HealthEvent::Gap(Err(InApiError::Unavailable))
        ),
        request(INAPI_HEALTH_NEXT, bytes(cursor))
    );
    cursor.position += 1;
    assert_eq!(
        deliver(
            INAPI_HEALTH_NEXT,
            cursor,
            HealthEvent::Gap(Ok(Some(HitPoints { current: 7, ..hp })))
        ),
        request(INAPI_HEALTH_NEXT, bytes(cursor))
    );
    let alien = HealthCursor {
        id: cursor.id - 1,
        position: cursor.position + 1,
        ..cursor
    };
    assert_eq!(
        deliver(INAPI_HEALTH_NEXT, alien, HealthEvent::Ended),
        request(INAPI_HEALTH_NEXT, bytes(cursor))
    );
    cursor.position += 1;
    assert_eq!(
        deliver(INAPI_HEALTH_NEXT, cursor, HealthEvent::Ended)["wait"],
        "done"
    );
    assert!(FUTURE.take().is_none());
}

#[test]
fn world_reentry_requires_a_fresh_character_and_matching_baseline() {
    let select = drive(json!({"event":"Start"}), |_| async {
        let old = game().party().controlled().await?;
        assert!(matches!(old.watch_health().await, Err(InApiError::NoWorld)));
        world().await?;
        let new = game().party().controlled().await?;
        assert!(!new.same_instance(&old));
        let _watch = new.watch_health().await?;
        Ok(())
    });
    let register = |hero: Controlled| {
        assert_eq!(
            reply(INAPI_PARTY_CONTROLLED, encode(Ok(hero))),
            request(INAPI_HEALTH_SUBSCRIBE, bytes(hero.target()))
        );
    };
    register(HERO);
    assert_eq!(resume(json!({"event":"WorldLeft"}))["wait"], "world");
    assert_eq!(resume(json!({"event":"WorldEntered"})), select);
    register(Controlled {
        world: HERO.world + 1,
        ..HERO
    });
    let stale = HealthUpdate {
        cursor: HealthCursor {
            world: HERO.world,
            session: 1,
            id: 1,
            position: 0,
        },
        event: HealthEvent::Snapshot(HitPoints {
            current: 3,
            maximum: 9,
        }),
    };
    assert_eq!(
        reply(
            INAPI_HEALTH_SUBSCRIBE,
            encode_health_update(Ok(Some(stale)))
        ),
        failure("Stale")
    );
    assert!(FUTURE.take().is_none());
}

#[test]
fn malformed_mismatched_and_source_failures_reach_the_script() {
    for bad in [b"".as_slice(), &[0], &[0, 1, 2, 3], b"broken"] {
        assert!(Delivery::try_from(bad).is_err());
    }
    let start = || {
        drive(json!({"event":"Start"}), |_| async {
            game().party().controlled().await?;
            Ok(())
        })
    };
    start();
    assert_eq!(
        reply(INAPI_CHARACTER_HEALTH, encode(Ok(HERO))),
        failure("Stale")
    );
    for row in [
        json!({"event":"Fact"}),
        json!({"event":"InAPI","args":[INAPI_PARTY_CONTROLLED, encode(Ok(HERO))]}),
        json!({"event":"InAPI","args":[INAPI_PARTY_CONTROLLED, [256]]}),
        json!({"event":"InAPI","args":[INAPI_PARTY_CONTROLLED, encode(Ok(HERO))],"extra":0}),
        json!({"event":"InAPI","args":[INAPI_PARTY_CONTROLLED, [0]]}),
    ] {
        start();
        assert_eq!(resume(row), failure("Unavailable"));
    }
    start();
    assert_eq!(
        reply(
            INAPI_PARTY_CONTROLLED,
            encode::<Controlled>(Err(InApiError::Ambiguous))
        ),
        failure("Ambiguous")
    );
    start();
    assert_eq!(resume(json!({"event":"WorldLeft"})), failure("NoWorld"));
    assert!(FUTURE.take().is_none());
}

#[test]
fn world_exit_requires_explicit_new_subscription_and_gap_is_reported() {
    let request = drive(
        json!({"event":"Start","controlled":{"instance":"9007199254740993"}}),
        |start| async move {
            let mut key = start["controlled"].clone();
            let mut n = 0;
            loop {
                let ready = event("example/ledger/written", 3, key).await?;
                assert_eq!(ready["event"], "Ready");
                loop {
                    match next().await {
                        Ok(row) => {
                            n += 1;
                            emit(format!("{n} {}", row["fact"]["value"]));
                        }
                        Err(reason) if reason == "WorldLeft" => break,
                        Err(reason) => return Err(reason),
                    }
                }
                key = world().await?["controlled"].take();
            }
        },
    );
    assert_eq!(request["wait"], "event");
    assert_eq!(request["args"][2]["instance"], "9007199254740993");
    assert_eq!(resume(json!({"event":"Ready"}))["wait"], "next");
    let fact = json!({"event":"Fact","fact":{"value":17}});
    assert_eq!(resume(fact.clone())["output"], "1 17");
    assert_eq!(resume(json!({"event":"WorldLeft"}))["wait"], "world");
    let request = resume(json!({"event":"WorldEntered","controlled":{"instance":"42"}}));
    assert_eq!(request["args"][2]["instance"], "42");
    assert_eq!(resume(json!({"event":"Ready"}))["wait"], "next");
    assert_eq!(resume(fact)["output"], "2 17");
    assert_eq!(
        resume(json!({"event":"Gap","reason":"lost facts"})),
        failure("Gap: lost facts")
    );
    assert!(FUTURE.take().is_none());
}

#[test]
fn activation_keeps_the_exact_target_and_waits_only_for_a_terminal_status() {
    use gatekit_sdk::{
        INAPI_UI_ACTIVATE, INAPI_UI_CANCEL, INAPI_UI_KEY, INAPI_UI_STATUS,
        inapi::{ACTIVATION_CANCELLED, ACTIVATION_PENDING, INAPI_UI_WAIT, UiKey},
    };
    let button = UiKey {
        generation: u64::MAX,
        id: (1 << 53) + 1,
        player: 0,
    };
    let key = ActivationKey {
        world: HERO.world,
        session: u64::MAX,
        id: button.id + 2,
    };
    let ticket = ActivationTicket {
        world: key.world,
        session: key.session,
        id: key.id + 1,
    };
    let sent = ActivationStatus {
        state: ACTIVATION_PENDING,
        reason: 0,
        dispatched: 1,
        queue_micros: 3,
        ui_micros: 2,
        client_micros: 0,
        dispatch_micros: 5,
        confirmed_micros: 0,
    };
    let cancelled = ActivationStatus {
        state: ACTIVATION_CANCELLED,
        ..sent
    };
    let row = UiItemKey {
        owner: button,
        generation: button.id + 1,
        index: 4,
        uuid: [0x74; 16],
    };
    for (kind, status) in [
        (0, sent),
        (0, cancelled),
        (1, sent),
        (1, cancelled),
        (2, sent),
        (2, cancelled),
    ] {
        let mut payload = bytes(button);
        payload.extend(bytes(HERO.target()));
        payload.extend(HERO.player.to_le_bytes());
        if kind != 0 {
            payload.push(kind);
            payload.extend(row.generation.to_le_bytes());
            payload.extend(row.index.to_le_bytes());
            payload.extend(row.uuid);
        } else {
            payload.extend([0; 29]);
        }
        if kind == 2 {
            payload.extend(7u32.to_le_bytes());
            payload.extend(16u32.to_le_bytes());
            payload.extend(1u32.to_le_bytes());
        } else {
            payload.extend([0; 12]);
        }
        payload.extend(bytes(key));
        let begin = drive(json!({"event":"Start"}), |_| async move {
            let ui = game().ui();
            let key = ui.key().await?;
            let ticket = match kind {
                0 => ui.activate(button, HERO, key).await?,
                1 => ui.reveal(row, HERO, key).await?,
                _ => ui.move_item(row, 7, 16, 1, HERO, key).await?,
            };
            assert_eq!(ui.status(ticket).await?, sent);
            assert_eq!(ui.cancel(ticket).await?, cancelled);
            emit(ui.wait(ticket).await?.state_name());
            Ok(())
        });
        assert_eq!(begin, request(INAPI_UI_KEY, vec![]));
        assert_eq!(
            reply(INAPI_UI_KEY, encode(Ok(key))),
            request(INAPI_UI_ACTIVATE, payload)
        );
        assert_eq!(
            reply(INAPI_UI_ACTIVATE, encode(Ok(ticket))),
            request(INAPI_UI_STATUS, bytes(ticket))
        );
        assert_eq!(
            reply(INAPI_UI_STATUS, encode(Ok(sent))),
            request(INAPI_UI_CANCEL, bytes(ticket))
        );
        assert_eq!(
            reply(INAPI_UI_CANCEL, encode(Ok(cancelled))),
            request(INAPI_UI_WAIT, bytes(ticket))
        );
        let result = reply(INAPI_UI_WAIT, encode(Ok(status)));
        if status == sent {
            assert_eq!(result, failure("Unavailable"));
        } else {
            assert_eq!(result, json!({"wait":"done","output":"Cancelled"}));
        }
        assert!(FUTURE.take().is_none());
    }
}

#[test]
fn recovery_uses_the_original_choice_without_a_reader_or_a_new_key() {
    use gatekit_sdk::{INAPI_COMBAT_ANSWER, inapi::INAPI_COMBAT_WAIT};
    let key = ReactionKey {
        world: HERO.world,
        session: u64::MAX,
        id: 1 << 53,
    };
    let saved = ReactionRequest {
        world: key.world,
        session: key.session,
        question: key.id + 1,
        option: key.id + 2,
        decision: ACCEPT,
    };
    let ticket = ReactionTicket {
        world: key.world,
        session: key.session,
        id: key.id + 3,
    };
    let begin = || {
        drive(json!({"event":"Start"}), |_| async move {
            let combat = game().combat();
            let recovered = combat.answer(saved, key).await?;
            assert_eq!(recovered, ticket);
            let result = combat.wait(recovered).await?;
            emit(result.state_name());
            Ok(())
        })
    };
    let mut input = bytes(saved);
    input.extend(bytes(key));
    let answer = request(INAPI_COMBAT_ANSWER, input);
    for error in [InApiError::Stale, InApiError::Conflict] {
        assert_eq!(begin(), answer);
        assert_eq!(
            reply(INAPI_COMBAT_ANSWER, encode::<ReactionTicket>(Err(error))),
            failure(error.as_str())
        );
    }
    assert_eq!(begin(), answer);
    assert_eq!(
        reply(
            INAPI_COMBAT_ANSWER,
            encode(Ok(ReactionTicket {
                session: 1,
                ..ticket
            }))
        ),
        failure("Unavailable")
    );
    assert_eq!(begin(), answer);
    assert_eq!(
        reply(INAPI_COMBAT_ANSWER, encode(Ok(ticket))),
        request(INAPI_COMBAT_WAIT, bytes(ticket))
    );
    assert_eq!(
        reply(
            INAPI_COMBAT_WAIT,
            encode::<ReactionStatus>(Err(InApiError::Stale))
        ),
        failure("Stale")
    );
    assert!(FUTURE.take().is_none());
}

#[test]
fn closing_a_reaction_reader_never_cancels_the_answer() {
    use gatekit_sdk::{
        INAPI_COMBAT_SUBSCRIBE, INAPI_COMBAT_UNSUBSCRIBE,
        inapi::{
            INAPI_COMBAT_WAIT, REACTION_CANCELLED, REACTION_QUEUED, ReactionCursor,
            encode_reaction_update,
        },
    };
    let cursor = ReactionCursor {
        world: HERO.world,
        session: u64::MAX,
        id: 1 << 53,
        position: 1,
    };
    let ticket = ReactionTicket {
        world: cursor.world,
        session: cursor.session,
        id: cursor.id + 1,
    };
    let update = ReactionUpdate {
        cursor,
        event: ReactionEvent::Snapshot(None),
    };
    let mut status = ReactionStatus {
        state: REACTION_QUEUED,
        dispatched: 0,
        decision: DECLINE,
        manual: UNKNOWN,
        resolved: UNKNOWN,
        resumed: UNKNOWN,
        attack: UNKNOWN,
        hit: UNKNOWN,
        reason: 0,
        cost_known: 0,
        before: 0,
        after: 0,
        attack_id: 0,
        dispatch_micros: 0,
        completion_micros: 0,
        expected_cost: 0,
        actual_action: [0; 128],
    };
    for state in [REACTION_QUEUED, REACTION_CANCELLED] {
        status.state = state;
        let first = drive(json!({"event":"Start"}), |_| async move {
            let combat = game().combat();
            let mut stream = combat.subscribe().await?;
            assert!(stream.current()?.is_none());
            let closed = stream.unsubscribe().await?;
            assert_eq!(stream.unsubscribe().await?, closed);
            assert_eq!(stream.next().await, Err(InApiError::Stale));
            emit(combat.wait(ticket).await?.state_name());
            Ok(())
        });
        assert_eq!(first, request(INAPI_COMBAT_SUBSCRIBE, vec![]));
        assert_eq!(
            reply(
                INAPI_COMBAT_SUBSCRIBE,
                encode_reaction_update(Ok(Some(update)))
            ),
            request(INAPI_COMBAT_UNSUBSCRIBE, bytes(cursor.subscription()))
        );
        assert_eq!(
            reply(INAPI_COMBAT_UNSUBSCRIBE, encode(Ok(cursor.subscription()))),
            request(INAPI_COMBAT_WAIT, bytes(ticket))
        );
        let result = reply(INAPI_COMBAT_WAIT, encode(Ok(status)));
        if state == REACTION_QUEUED {
            assert_eq!(result, failure("Unavailable"));
        } else {
            assert_eq!(result, json!({"wait":"done", "output":"Cancelled"}));
        }
        assert!(FUTURE.take().is_none());
    }
}

#[test]
fn one_poll_has_one_bounded_result() {
    let start = json!({"event":"Start"});
    let output = drive(start.clone(), |_| async {
        emit(1);
        emit("é".repeat(1023));
        Ok(())
    });
    assert_eq!(output["wait"], "done");
    assert_eq!(output["output"].as_str().unwrap().len(), OUTPUT);
    let overflow = drive(start.clone(), |_| async {
        emit("é".repeat(1024));
        emit(2);
        Ok(())
    });
    assert_eq!(overflow, failure("Task output exceeds 2048 bytes"));
    let stalled = drive(start, |_| std::future::pending());
    assert_eq!(stalled, failure("Expected one sequential InAPI wait"));
    assert!(FUTURE.take().is_none());
}
