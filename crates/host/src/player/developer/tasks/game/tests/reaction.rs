use super::*;
use crate::player::inapi::reaction::{fixture as source, tool_next};
use gatekit_session::inspector::tasks::Key;
use sdk::{
    INAPI_COMBAT_NEXT as NEXT, INAPI_COMBAT_SUBSCRIBE as SUBSCRIBE,
    INAPI_COMBAT_UNSUBSCRIBE as UNSUBSCRIBE,
    inapi::{
        ANSWER_UNKNOWN_COST, COST_UNKNOWN, INAPI_COMBAT_WAIT as WAIT, ReactionEvent::*,
        ReactionOffer, ReactionStatus, ReactionTicket,
    },
    services::Record as Wire,
};

fn task(generation: u64) -> Task {
    let key = Key { id: 42, generation };
    let mut info = Record::new(key, HERO.world, 0);
    info.game.renew();
    Task {
        info,
        issued: generation,
        guest: None,
        stream: None,
    }
}

fn bytes<T: Wire>(value: T) -> Vec<u8> {
    let mut bytes = vec![0; T::LAYOUT.size];
    value.encode(&mut bytes).unwrap();
    bytes
}

fn request(t: &mut Task, wake: &Wake, op: u32, input: impl Wire) -> Option<Resume> {
    t.request(op, &bytes(input), None, &AtomicU64::new(HERO.world), wake)
        .unwrap()
}

fn event(cursor: ReactionCursor, event: sdk::inapi::ReactionEvent) -> Option<Resume> {
    Some(reply(
        NEXT,
        encode_reaction_update(Ok(Some(ReactionUpdate { cursor, event }))),
    ))
}

pub(super) fn snapshot(t: &mut Task, wake: &Wake, offer: Option<ReactionOffer>) -> ReactionCursor {
    let bytes = t.info.game.begin_combat(wake, |owner| {
        let id = source::begin(owner)?;
        source::publish(Ok(offer));
        Ok(id)
    });
    let Source::Combat(cursor) = t.info.game.reader.as_ref().unwrap().source else {
        panic!("expected an active reader")
    };
    let update = ReactionUpdate {
        cursor,
        event: Snapshot(offer),
    };
    assert_eq!(bytes, Some(encode_reaction_update(Ok(Some(update)))));
    cursor
}

fn pending(t: &mut Task, wake: &Wake) -> (String, ReactionSubscription) {
    assert_eq!(t.info.game.begin_combat(wake, source::begin), None);
    assert_eq!(t.info.game.event, "AwaitSnapshot");
    assert_eq!(t.info.game.position, None);
    assert_eq!(t.info.game.cost.registrations, 1);
    assert_eq!(t.info.game.notification(), None);
    let reader = t.info.game.reader.as_ref().unwrap();
    let Source::AwaitSnapshot(id) = reader.source else {
        panic!("Expected a pending reader")
    };
    (reader.owner.clone(), id)
}

fn released((owner, id): (String, ReactionSubscription)) {
    assert_eq!(
        inapi::reaction::initial(&owner, id, true),
        Err(Error::Stale)
    );
}

#[test]
fn first_publication_is_retained_before_arming_and_before_delivery() {
    let _table = source::TABLE.lock().unwrap();
    let wake = Wake::new().unwrap();
    for immediate in [false, true] {
        let mut t = task(1);
        let offer = source::offer();
        let first = if immediate {
            t.info
                .game
                .begin_combat(&wake, |owner| {
                    let id = source::begin(owner)?;
                    source::publish(Ok(Some(offer)));
                    source::publish(Ok(None));
                    Ok(id)
                })
                .expect("first snapshot already published")
        } else {
            pending(&mut t, &wake);
            source::publish(Ok(Some(offer)));
            source::publish(Ok(None));
            let Some(Resume::Inapi(SUBSCRIBE, bytes)) = t.info.game.notification() else {
                panic!("expected one subscription wake")
            };
            bytes
        };
        let Source::Combat(cursor) = t.info.game.reader.as_ref().unwrap().source else {
            panic!("expected the snapshot cursor")
        };
        assert_eq!(
            first,
            encode_reaction_update(Ok(Some(ReactionUpdate {
                cursor,
                event: Snapshot(Some(offer))
            })))
        );
        assert_eq!(t.info.game.cost.registrations, 1);
        assert_eq!(t.info.game.cost.updates, 0);
        assert_eq!(t.info.game.notification(), None);
        assert_eq!(
            request(&mut t, &wake, NEXT, cursor),
            event(
                ReactionCursor {
                    position: cursor.position + 1,
                    ..cursor
                },
                Ended(offer)
            )
        );
        t.info.game.finish_delivery();
        assert_eq!(t.info.game.cost.wakes, u64::from(!immediate));
    }
}

#[test]
fn cold_readers_release_independently_on_cancel_world_change_and_failure() {
    let _table = source::TABLE.lock().unwrap();
    let wake = Wake::new().unwrap();
    let mut a = task(1);
    let mut b = task(2);
    let cancelled = pending(&mut a, &wake);
    let peer = pending(&mut b, &wake);
    drop(a);
    released(cancelled);
    source::fail(Error::Unavailable);
    assert_eq!(
        b.info.game.notification(),
        Some(reply(SUBSCRIBE, vec![Error::Unavailable as u8]))
    );
    assert_eq!(b.info.game.notification(), None);
    assert!(!b.info.game.watching());
    released(peer);
    for published in [false, true] {
        let mut t = task(3);
        let id = pending(&mut t, &wake);
        if published {
            source::publish(Ok(None));
        }
        let left = t.receive(&AtomicU64::new(HERO.world + 1), &wake).unwrap();
        assert_eq!(left.event(), Some("WorldLeft"));
        released(id);
        source::publish(Ok(None));
        assert_eq!(t.info.game.notification(), None);
        assert!(!t.info.game.watching());
    }
    let mut t = task(4);
    assert_eq!(
        t.info.game.begin_combat(&wake, |_| Err(Error::Capacity)),
        Some(vec![Error::Capacity as u8])
    );
    assert!(!t.info.game.watching());
    let mut early = None;
    assert_eq!(
        t.info.game.begin_combat(&wake, |owner| {
            let id = source::begin(owner)?;
            early = Some((owner.to_owned(), id));
            source::fail(Error::Changed);
            Ok(id)
        }),
        Some(vec![Error::Changed as u8])
    );
    released(early.unwrap());
    assert_eq!(t.info.game.notification(), None);
}

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn catalog_script_waits_once_and_drains_the_first_change_after_a_cold_snapshot() {
    let code = super::catalog::compile_example(sdk::inapi::REACTION_NEXT);
    let _table = source::TABLE.lock().unwrap();
    let wake = Wake::new().unwrap();
    for case in ["success", "adapter", "world"] {
        let current = AtomicU64::new(HERO.world);
        let mut tasks = Tasks::new("cold", &current, &wake);
        let mut ids = Vec::new();
        for _ in 0..2 {
            let mut t = task(1);
            t.info = Record::new(tasks.reserve(None).unwrap(), HERO.world, 0);
            t.info.game.renew();
            let mut guest = wasm::Task::load(&code).unwrap();
            let start = guest.poll(br#"{"event":"Start"}"#).unwrap();
            assert!(matches!(
                serde_json::from_slice(&start).unwrap(),
                Step::Inapi { args: (SUBSCRIBE, bytes), .. } if bytes.is_empty()
            ));
            t.guest = Some(guest);
            t.info.polls = 1;
            t.info.status = Status::Pending;
            // Supply only the enrollment in place of the running world's source.
            ids.push(pending(&mut t, &wake));
            tasks.admit(t, None).unwrap();
        }
        let cancelled = tasks.live[0].info.key;
        tasks
            .command(Command::Cancel(cancelled), HERO.world)
            .unwrap();
        released(ids.remove(0));
        for _ in 0..1_000 {
            tasks.pump(|_| panic!("unexpected resume while waiting for the source"));
        }
        assert_eq!(tasks.live[0].info.polls, 1);
        match case {
            "adapter" => source::fail(Error::Unavailable),
            "world" => current.store(0, Release),
            _ => {
                source::publish(Ok(None));
                source::publish(Ok(Some(source::offer())));
            }
        }
        tasks.pump(|_| {});
        assert!(tasks.live.is_empty());
        released(ids.pop().unwrap());
        let record = tasks.history.back().unwrap();
        assert_eq!(record.game.cost.registrations, 1);
        assert_eq!(record.game.cost.reads, 0);
        assert_eq!(record.game.cost.submissions, 0);
        if case == "success" {
            assert_eq!(record.status, Status::Completed);
            assert_eq!(record.game.cost.wakes, 1);
            assert_eq!(record.game.cost.updates, 1);
            assert_eq!(record.polls, 3);
            assert_eq!(record.dropped_bytes, 0);
            assert!(record.output.contains("Snapshot"));
            assert!(record.output.contains("None"));
            assert!(record.output.contains("Appeared"));
        } else {
            assert_eq!(record.status, Status::Failed);
            assert_eq!(record.polls, 2);
            let expected = if case == "world" {
                Error::NoWorld
            } else {
                Error::Unavailable
            };
            assert_eq!(record.error.as_deref(), Some(expected.as_str()));
        }
        tasks.pump(|_| panic!("duplicate resume"));
    }
}

#[test]
fn script_and_peer_share_publications_but_cannot_take_each_others_waits() {
    let _table = source::TABLE.lock().unwrap();
    let wake = Wake::new().unwrap();
    let mut a = task(1);
    let c = snapshot(&mut a, &wake, None);
    assert_eq!(
        request(&mut a, &wake, sdk::INAPI_HEALTH_NEXT, c),
        Some(reply(sdk::INAPI_HEALTH_NEXT, vec![Error::Stale as u8]))
    );
    assert_eq!(request(&mut a, &wake, NEXT, c), None);
    let incomplete = ReactionOffer {
        cost_state: COST_UNKNOWN,
        cost: 0,
        accept_reason: ANSWER_UNKNOWN_COST,
        ..source::offer()
    };
    assert_eq!(source::publish(Ok(Some(incomplete))), 1);
    let first = ReactionCursor {
        position: c.position + 1,
        ..c
    };
    assert_eq!(
        a.info.game.notification(),
        event(first, Appeared(incomplete))
    );
    let mut b = task(2);
    let peer = snapshot(&mut b, &wake, Some(incomplete));
    assert_eq!(peer.position, first.position);
    assert_ne!(peer.id, first.id);
    assert_eq!(
        request(&mut b, &wake, NEXT, first),
        Some(reply(NEXT, vec![Error::Stale as u8]))
    );
    assert_eq!(
        request(&mut b, &wake, UNSUBSCRIBE, first.subscription()),
        Some(reply(
            UNSUBSCRIBE,
            encode::<ReactionSubscription>(Err(Error::Stale))
        ))
    );
    assert_eq!(request(&mut a, &wake, NEXT, first), None);
    assert_eq!(source::publish(Ok(Some(incomplete))), 0);
    for _ in 0..1000 {
        assert_eq!(a.info.game.notification(), None);
    }
    let full = ReactionOffer {
        option: incomplete.option + 2,
        ..source::offer()
    };
    assert_eq!(source::publish(Ok(Some(full))), 1);
    let position = first.position + 1;
    assert_eq!(
        a.info.game.notification(),
        event(ReactionCursor { position, ..first }, Changed(full))
    );
    assert_eq!(
        request(&mut b, &wake, NEXT, peer),
        event(ReactionCursor { position, ..peer }, Changed(full))
    );
    assert_eq!(a.info.game.cost.updates, 2);
    assert_eq!(a.info.game.cost.reads, 0);
    let owner = a.info.game.reader.as_ref().unwrap().owner.clone();
    drop(a);
    assert_eq!(tool_next(&owner, first), Err(Error::Stale));
    let current = ReactionCursor { position, ..peer };
    assert_eq!(request(&mut b, &wake, NEXT, current), None);
    assert_eq!(source::publish(Err(Error::Unavailable)), 1);
    let gap = ReactionCursor {
        position: position + 1,
        ..current
    };
    assert_eq!(
        b.info.game.notification(),
        event(gap, Gap(Err(Error::Unavailable)))
    );
    assert_eq!(b.info.game.gaps, 1);
    assert_eq!(source::publish(Ok(None)), 1);
    assert_eq!(
        request(&mut b, &wake, NEXT, gap),
        event(
            ReactionCursor {
                position: position + 2,
                ..gap
            },
            Gap(Ok(None))
        )
    );
    let id = gap.subscription();
    assert_eq!(
        request(&mut b, &wake, UNSUBSCRIBE, id),
        Some(reply(UNSUBSCRIBE, encode(Ok(id))))
    );
    assert!(!b.info.game.watching());
    assert_eq!(source::publish(Ok(Some(full))), 0);
}

#[test]
fn action_receipt_and_question_end_are_independent_in_both_orders() {
    let _table = source::TABLE.lock().unwrap();
    let wake = Wake::new().unwrap();
    for case in [
        "ended",
        "receipt",
        "synchronous",
        "unsubscribe",
        "disconnect",
    ] {
        let mut t = task(1);
        let offer = source::offer();
        let c = snapshot(&mut t, &wake, Some(offer));
        let (watch, confirm) = source::decline(&wake);
        if case == "synchronous" {
            let status = confirm();
            assert_eq!(t.info.game.wait(WAIT, Ok(watch)), Some(encode(Ok(status))));
            assert_eq!(t.info.game.notification(), None);
            continue;
        }
        if case == "unsubscribe" {
            let id = c.subscription();
            assert_eq!(
                request(&mut t, &wake, UNSUBSCRIBE, id),
                Some(reply(UNSUBSCRIBE, encode(Ok(id))))
            );
        }
        assert_eq!(t.info.game.wait(WAIT, Ok(watch)), None);
        if case == "disconnect" {
            drop(t);
            confirm(); // Retained and recoverable after the receiver is gone.
            continue;
        }
        if case == "ended" {
            assert_eq!(source::publish(Ok(None)), 1);
            assert_eq!(t.info.game.notification(), None);
        }
        let status = confirm();
        assert_eq!(
            t.info.game.notification(),
            Some(reply(WAIT, encode(Ok(status))))
        );
        assert_eq!(t.info.game.notification(), None);
        if case == "unsubscribe" {
            assert!(!t.info.game.watching());
            continue;
        }
        let end = event(
            ReactionCursor {
                position: c.position + 1,
                ..c
            },
            Ended(offer),
        );
        let next = request(&mut t, &wake, NEXT, c);
        if case == "ended" {
            assert_eq!(next, end);
        } else {
            assert_eq!(next, None);
            assert_eq!(source::publish(Ok(None)), 1);
            assert_eq!(t.info.game.notification(), end);
        }
        assert!(t.info.game.watching());
        assert_eq!(t.info.game.cost.waits, 1);
        assert_eq!(t.info.game.cost.updates, 1);
    }
}

#[test]
fn foreign_world_and_other_ticket_codecs_never_create_a_wait() {
    use sdk::inapi::{ACCEPT, ReactionKey, ReactionRequest};
    let wake = Wake::new().unwrap();
    let mut t = task(1);
    let stale = ReactionTicket {
        world: 1,
        session: 2,
        id: 3,
    };
    for op in [WAIT, sdk::INAPI_COMBAT_STATUS, sdk::INAPI_COMBAT_CANCEL] {
        assert_eq!(
            request(&mut t, &wake, op, stale),
            Some(reply(op, encode::<ReactionStatus>(Err(Error::Stale))))
        );
    }
    let answer = ReactionRequest {
        world: stale.world,
        session: stale.session,
        question: 1,
        option: 2,
        decision: ACCEPT,
    };
    let key = ReactionKey {
        world: stale.world,
        session: stale.session,
        id: 1,
    };
    let mut input = [0; ReactionRequest::SIZE + ReactionKey::SIZE];
    answer.encode_with(key, &mut input).unwrap();
    let op = sdk::INAPI_COMBAT_ANSWER;
    assert_eq!(
        t.request(op, &input, None, &AtomicU64::new(HERO.world), &wake)
            .unwrap(),
        Some(reply(op, encode::<ReactionTicket>(Err(Error::Stale))))
    );
    let open = sdk::inapi::OpenTicket {
        world: HERO.world,
        id: 1,
    };
    assert_eq!(
        request(&mut t, &wake, WAIT, open),
        Some(reply(WAIT, encode::<ReactionStatus>(Err(Error::Invalid))))
    );
    let op = sdk::inapi::INAPI_OPEN_WAIT;
    assert_eq!(
        request(&mut t, &wake, op, stale),
        Some(reply(
            op,
            encode::<sdk::inapi::OpenStatus>(Err(Error::Invalid))
        ))
    );
    assert_eq!(t.info.game.cost.waits, 0);
    assert_eq!(t.info.game.cost.submissions, 0);
    assert!(!t.info.game.watching());
}
