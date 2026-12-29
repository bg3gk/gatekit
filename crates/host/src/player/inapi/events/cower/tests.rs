use super::*;

const SEEN: CowerState = CowerState {
    cowering: 1,
    no_cower: 0,
    status: 1,
    request: 0,
};
const ID: ReactionSubscription = ReactionSubscription {
    world: 3,
    session: 12,
    id: 1,
};
const CURSOR: ReactionCursor = ReactionCursor {
    world: 3,
    session: 12,
    id: 1,
    position: 1,
};
const SUPPRESS: CowerCommand = CowerCommand {
    cursor: CURSOR,
    operation: 1,
    request: 1,
};

fn reader() -> Watch {
    let mut stream = Stream::default();
    assert_eq!(stream.register("test", 3, 12), Ok(1));
    let mut watch = Watch {
        target: Target {
            world: 3,
            uuid: [1; 16],
            instance: 9,
        },
        source: 4,
        package: "test".into(),
        generation: 2,
        handle: Some(9),
        running: None,
        subscription: ID,
        stream,
        state: None,
        pending: None,
        last: 0,
        suppressed: false,
        closing: false,
    };
    watch.publish(Ok(SEEN), 0);
    watch
}

#[test]
fn decision_can_precede_status_and_a_request_is_not_a_passive_change() {
    let mut w = reader();
    assert_eq!(w.next("test", CURSOR), Ok(None));
    w.publish(Ok(SEEN), 0);
    assert_eq!(w.next("test", CURSOR), Ok(None));
    w.queue("test", SUPPRESS).unwrap();
    assert_eq!(w.pending.take(), Some(SUPPRESS));
    let admitted = CowerState {
        no_cower: 1,
        ..SEEN
    };
    assert!(!w.finish(Completion {
        result: Ok((9, admitted)),
        operation: 1,
        request: 1
    }));
    w.publish(Ok(admitted), 0);
    let first = w.next("test", CURSOR).unwrap().unwrap();
    assert_eq!(
        first.state,
        CowerState {
            request: 1,
            ..admitted
        }
    );
    assert_eq!(w.next("test", first.cursor), Ok(None));
    w.publish(
        Ok(CowerState {
            cowering: 0,
            ..admitted
        }),
        0,
    );
    w.publish(
        Ok(CowerState {
            cowering: 0,
            status: 0,
            ..admitted
        }),
        0,
    );
    let exit = w.next("test", first.cursor).unwrap().unwrap();
    let removed = w.next("test", exit.cursor).unwrap().unwrap();
    assert_eq!(
        (exit.state.cowering, exit.state.status, exit.state.request),
        (0, 1, 0)
    );
    assert_eq!(
        (
            removed.state.cowering,
            removed.state.status,
            removed.state.request
        ),
        (0, 0, 0)
    );
    assert_eq!(
        w.queue(
            "test",
            CowerCommand {
                operation: 2,
                cursor: removed.cursor,
                ..SUPPRESS
            }
        ),
        Err(Error::Stale)
    );
    assert!(
        w.queue(
            "test",
            CowerCommand {
                operation: 2,
                request: 2,
                cursor: removed.cursor
            }
        )
        .is_ok()
    );
}

#[test]
fn reject_wrong_owner_outdated_cursor_and_preexisting_flag() {
    let mut w = reader();
    assert_eq!(w.queue("other", SUPPRESS), Err(Error::Stale));
    for cursor in [
        ReactionCursor { id: 2, ..CURSOR },
        ReactionCursor {
            session: 13,
            ..CURSOR
        },
        ReactionCursor { world: 4, ..CURSOR },
    ] {
        assert_eq!(
            w.queue("test", CowerCommand { cursor, ..SUPPRESS }),
            Err(Error::Stale)
        );
    }
    w.publish(
        Ok(CowerState {
            no_cower: 1,
            ..SEEN
        }),
        0,
    );
    assert_eq!(w.queue("test", SUPPRESS), Err(Error::Stale));
    let cursor = w.next("test", CURSOR).unwrap().unwrap().cursor;
    for operation in [1, 2] {
        assert_eq!(
            w.queue(
                "test",
                CowerCommand {
                    cursor,
                    operation,
                    ..SUPPRESS
                }
            ),
            Err(Error::Changed)
        );
    }
    assert!(w.pending.is_none())
}

#[test]
fn no_command_replay_and_no_delivery_after_close() {
    let mut w = reader();
    w.queue("test", SUPPRESS).unwrap();
    assert_eq!(w.queue("test", SUPPRESS), Err(Error::Busy));
    w.pending.take();
    w.running = Some(Arc::new(Exchange::default()));
    w.closing = true;
    assert!(!w.finish(Completion {
        result: Ok((
            9,
            CowerState {
                no_cower: 1,
                ..SEEN
            }
        )),
        request: 1,
        operation: 1
    }));
    assert!(w.suppressed);
    assert_eq!(w.next("test", CURSOR), Err(Error::Stale));
    assert!(w.finish(Completion {
        result: Ok((9, SEEN)),
        request: 0,
        operation: 2
    }));
    assert!(!w.suppressed);
}

#[test]
fn failure_and_overflow_do_not_look_like_a_valid_decision() {
    let mut w = reader();
    w.publish(Err(Error::OutcomeUnknown), 1);
    assert_eq!(w.next("test", CURSOR), Err(Error::OutcomeUnknown));
    for i in 2..=HISTORY + 2 {
        w.publish(Ok(SEEN), i as u64)
    }
    assert_eq!(w.next("test", CURSOR), Err(Error::Changed));
}

#[test]
fn server_completion_is_available_before_journal_publication() {
    // Keep a reader lock through the entire server handoff. The server
    // must be able to return its result without entering the journal.
    let journal = Mutex::new(reader());
    let mut w = journal.try_lock().unwrap();
    let exchange = Arc::new(Exchange::default());
    w.running = Some(exchange.clone());
    let job = exchange.clone();
    std::thread::spawn(move || {
        assert!(
            job.result
                .set(Completion {
                    result: Ok((
                        9,
                        CowerState {
                            no_cower: 1,
                            ..SEEN
                        }
                    )),
                    request: 1,
                    operation: 1,
                })
                .is_ok()
        );
    })
    .join()
    .unwrap();
    assert_eq!(w.next("test", CURSOR), Ok(None));
    assert!(!w.finish(*exchange.result.get().unwrap()));
    let update = w.next("test", CURSOR).unwrap().unwrap();
    assert_eq!(update.state.request, 1);
    assert_eq!(update.state.no_cower, 1);
    assert!(w.running.is_none());
    assert_eq!(w.next("test", update.cursor), Ok(None));
}
