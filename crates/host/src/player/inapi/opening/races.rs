//! Exercise the Host book in isolation. Dispatch here is the decision to
//! enter the command, and Story and UI observations are supplied by the test.
use super::{tests::request, *};
use std::{
    mem::size_of_val,
    sync::{Barrier, Mutex},
    thread,
};

const OWNER: &str = "example/first";
const SESSION: u64 = (1 << 60) + 1;
const GENERATION: u64 = 9;

fn reserve(book: &mut Book) -> OpenKey {
    book.reserve(request(2).actor.world, SESSION, OWNER)
        .unwrap()
}

fn deliver(book: &mut Book, key: OpenKey) -> OpenTicket {
    book.admit(request(2), GENERATION, OWNER, Some(key))
        .unwrap()
}

fn entry(book: &mut Book, ticket: OpenTicket) -> &mut Entry {
    book.entries
        .iter_mut()
        .find(|e| e.ticket == ticket)
        .unwrap()
}

fn send(e: &mut Entry) {
    assert_eq!(e.status.state, OPEN_QUEUED);
    e.stage = Stage::Execute;
    e.status.world_now = NO;
    e.status.ui_now = NO;
    assert!(e.dispatch());
}

fn confirm(e: &mut Entry) {
    e.event(e.ticket, 242);
    e.observe(NO, YES, UNKNOWN);
    e.event(e.ticket, 437);
    assert_eq!(e.status.state, OPEN_CONFIRMED);
    assert!(e.status.valid());
}

fn race(
    book: Book,
    calls: [(OpenRequest, Option<OpenKey>); 2],
) -> (Book, [Result<OpenTicket, Error>; 2]) {
    let book = RwLock::new(book);
    let start = Barrier::new(2);
    let claim = |(request, key)| {
        let reader = book.try_read().unwrap();
        start.wait();
        reader.claim(request, GENERATION, OWNER, key)
    };
    let replies = thread::scope(|scope| {
        let a = scope.spawn(|| claim(calls[0]));
        let b = claim(calls[1]);
        [a.join().unwrap(), b]
    });
    {
        let mut writer = book.try_write().unwrap();
        assert!(writer.entries.is_empty());
        writer.collect();
        writer.collect();
        assert_eq!(writer.entries.len(), 1);
    }
    (book.into_inner().unwrap(), replies)
}

#[test]
fn concurrent_deliveries_share_one_dispatch_even_when_the_first_reply_is_lost() {
    let mut book = Book::default();
    let key = reserve(&mut book);
    let (mut book, [first, second]) = race(book, [(request(2), Some(key)); 2]);
    let a = first.unwrap();
    assert_eq!(second, Ok(a));
    assert!(book.keys.is_empty());
    let e = entry(&mut book, a);
    send(e);
    assert!(!e.dispatch());
    confirm(e);
    let result = e.status;
    book.publish();

    // A reconnected caller knows only the original payload and key.
    let caller = OWNER.to_owned();
    let replay = book
        .admit(request(2), GENERATION, &caller, Some(key))
        .unwrap();
    assert_eq!(replay, a);
    assert_eq!(entry(&mut book, replay).status, result);
    assert_eq!(book.entries.len(), 1);
}

#[test]
fn concurrent_payloads_bind_only_the_winning_choice_to_the_key() {
    let mut book = Book::default();
    let key = reserve(&mut book);
    let calls = [(request(2), Some(key)), (request(3), Some(key))];
    let (book, replies) = race(book, calls);
    let winner = usize::from(replies[0].is_err());
    let e = &book.entries[0];
    assert_eq!(replies[winner], Ok(e.ticket));
    assert_eq!(e.request, calls[winner].0);
    assert_eq!(replies[1 - winner], Err(Error::Conflict));
    assert!(book.keys.is_empty());
}

#[test]
fn competing_intents_do_not_share_a_ticket_or_consume_the_losing_key() {
    for keyed in [true, false] {
        let mut book = Book::default();
        let calls = [0, 1].map(|_| (request(2), keyed.then(|| reserve(&mut book))));
        let (mut book, replies) = race(book, calls);
        let winner = usize::from(replies[0].is_err());
        let first = book.entries[0].ticket;
        assert_eq!(replies[winner], Ok(first));
        assert_eq!(replies[1 - winner], Err(Error::Busy));
        assert_eq!(book.keys.len(), usize::from(keyed));
        entry(&mut book, first).cancel();
        let (request, key) = calls[1 - winner];
        let retry = book.admit(request, GENERATION, OWNER, key).unwrap();
        assert_ne!(first, retry);
        assert!(book.keys.is_empty());
    }
}

#[test]
fn reservation_and_accepted_payload_remain_bound_to_their_caller() {
    let mut book = Book::default();
    let key = reserve(&mut book);
    let foreign = "example/second";
    let other = book.reserve(key.world, SESSION, foreign).unwrap();
    assert_ne!(key, other);
    let reject_foreign = |book: &mut Book| {
        assert_eq!(
            book.admit(request(2), GENERATION, foreign, Some(key)),
            Err(Error::Stale)
        );
        for stale in [
            OpenKey {
                session: SESSION + 1,
                ..key
            },
            OpenKey {
                world: key.world + 1,
                ..key
            },
        ] {
            assert_eq!(
                book.admit(request(2), GENERATION, OWNER, Some(stale)),
                Err(Error::Stale)
            );
        }
    };
    reject_foreign(&mut book);
    let first = deliver(&mut book, key);
    entry(&mut book, first).cancel();
    reject_foreign(&mut book);
    let r = request(2);
    let mut reused = r;
    reused.container.instance += 1 << 32;
    for changed in [
        request(3),
        OpenRequest {
            actor: request(4).container,
            ..r
        },
        OpenRequest { player: 2, ..r },
        reused,
    ] {
        assert_eq!(
            book.admit(changed, GENERATION, OWNER, Some(key)),
            Err(Error::Conflict)
        );
    }
    assert_eq!(deliver(&mut book, key), first);
    let second = book.admit(r, GENERATION, foreign, Some(other)).unwrap();
    assert_ne!(first, second);
}

#[test]
fn cancellation_and_changed_preflight_leave_the_same_pair_retryable_with_a_new_key() {
    for cancel in [true, false] {
        let mut book = Book::default();
        let first = reserve(&mut book);
        let old = deliver(&mut book, first);
        let e = entry(&mut book, old);
        e.stage = Stage::Execute;
        if cancel {
            e.cancel();
            assert_eq!(e.status.state, OPEN_CANCELLED);
        } else {
            e.event(old, 437);
            assert_eq!(e.status.reason(), Some(Error::Changed));
            assert_eq!(e.status.state, OPEN_REJECTED);
        }
        assert!(!e.dispatch());
        assert_eq!((e.status.dispatched, e.status.dispatch_micros), (0, 0));
        let key = reserve(&mut book);
        let retry = deliver(&mut book, key);
        assert_ne!(retry, old);
        assert_eq!(deliver(&mut book, first), old);
        let e = entry(&mut book, retry);
        send(e);
        confirm(e);
    }
}

#[test]
fn old_story_and_resample_work_cannot_confirm_a_new_intent() {
    let mut book = Book::default();
    let fresh = |book: &mut Book| book.admit(request(2), GENERATION, OWNER, None).unwrap();
    let first = fresh(&mut book);
    let e = entry(&mut book, first);
    send(e);
    confirm(e);
    e.sample(WORLD_SAMPLE, NO);
    e.sample(UI_SAMPLE, NO);
    let second = fresh(&mut book);
    assert_ne!(first, second);
    send(entry(&mut book, second));
    let e = entry(&mut book, first);
    e.sample(WORLD_SAMPLE, YES);
    e.sample(UI_SAMPLE, YES);
    let e = entry(&mut book, second);
    let pending = e.status;
    for ord in [242, 437, 443] {
        e.event(first, ord);
    }
    assert_eq!(e.status, pending);
    confirm(e);
}

#[test]
fn a_late_start_cannot_turn_new_samples_into_historical_events() {
    let mut e = tests::queued();
    assert!(e.dispatch());
    e.cancel();
    e.sample(WORLD_SAMPLE, YES);
    e.sample(UI_SAMPLE, YES);
    e.event(e.ticket, 242);
    e.event(e.ticket, 443);
    assert_eq!(
        (e.status.answer, e.status.world_seen, e.status.ui_seen),
        (YES, 0, 0)
    );
    assert!(e.hazardous());
    assert!(e.status.valid());
}

#[test]
fn history_turnover_cannot_revive_an_old_key_or_orphan_a_waiter() {
    let mut book = Book::default();
    let old_key = reserve(&mut book);
    let old = deliver(&mut book, old_key);
    let mut waiter = book.watch(old).unwrap();
    let e = entry(&mut book, old);
    send(e);
    confirm(e);
    let outcome = e.status;
    book.publish();
    let unused = reserve(&mut book);
    for _ in 0..LIMIT {
        let _ = reserve(&mut book);
    }
    assert_eq!(book.keys.len(), LIMIT);
    assert_eq!(
        book.admit(request(2), GENERATION, OWNER, Some(unused)),
        Err(Error::Stale)
    );
    assert_eq!(deliver(&mut book, old_key), old);
    for _ in 0..2 * LIMIT {
        let key = reserve(&mut book);
        let ticket = deliver(&mut book, key);
        assert_ne!(ticket, old);
        let e = entry(&mut book, ticket);
        send(e);
        confirm(e);
        book.publish();
        assert_eq!(deliver(&mut book, key), ticket);
        assert!(book.entries.len() <= LIMIT && book.keys.len() <= LIMIT);
    }
    assert_eq!(book.entries.len(), LIMIT);
    assert!(matches!(book.watch(old), Err(Error::Stale)));
    assert_eq!(
        book.admit(request(2), GENERATION, OWNER, Some(old_key)),
        Err(Error::Stale)
    );
    assert_eq!(waiter.take(), Some(Ok(outcome)));
    assert_eq!(waiter.take(), None);
    assert!(book.watchers.is_empty());
    let key = reserve(&mut book);
    let ticket = deliver(&mut book, key);
    assert_eq!(entry(&mut book, ticket).status.state, OPEN_QUEUED);
    assert!(book.entries.capacity() <= LIMIT && book.keys.capacity() <= LIMIT);
    println!(
        "completed={} entries={}x{} reservations={}x{} book={} bytes (inline sizes)",
        2 * LIMIT + 1,
        book.entries.capacity(),
        size_of::<Entry>(),
        book.keys.capacity(),
        size_of_val(&book.keys[0]),
        size_of::<Book>()
    );
}

#[test]
fn unresolved_command_pins_risk_until_late_evidence_identifies_its_effect() {
    let other = OpenRequest {
        actor: request(4).container,
        ..request(3)
    };
    let admit = |book: &mut Book, r| book.admit(r, GENERATION, OWNER, None);
    for state in [OPEN_UNKNOWN_COMPLETION, OPEN_CANCELLED] {
        let mut book = Book::default();
        let key = reserve(&mut book);
        let ticket = deliver(&mut book, key);
        let mut waiter = book.watch(ticket).unwrap();
        let e = entry(&mut book, ticket);
        send(e);
        if state == OPEN_CANCELLED {
            e.cancel();
        } else {
            e.accepted -= Duration::from_secs(61);
            e.expire();
        }
        assert_eq!(e.status.state, state);
        let terminal = e.status;
        book.publish();
        assert_eq!(waiter.take(), Some(Ok(terminal)));

        // Neither an absent window nor a closed world sample settles a command in flight.
        let e = entry(&mut book, ticket);
        e.sample(UI_SAMPLE, NO);
        e.sample(WORLD_SAMPLE, NO);
        assert_eq!(admit(&mut book, other), Err(Error::Busy));
        entry(&mut book, ticket).event(ticket, 242);
        assert_eq!(admit(&mut book, other), Err(Error::Busy));
        entry(&mut book, ticket).event(ticket, 437);
        for r in [
            request(2),
            request(3),
            OpenRequest {
                actor: other.actor,
                ..request(2)
            },
        ] {
            assert_eq!(admit(&mut book, r), Err(Error::Busy));
        }
        // The new actor and container can now reach the separate HUD preflight.
        for _ in 0..=LIMIT {
            let independent = admit(&mut book, other).unwrap();
            entry(&mut book, independent).cancel();
            book.publish();
        }
        assert_eq!(deliver(&mut book, key), ticket);
        assert_eq!(admit(&mut book, request(2)), Err(Error::Busy));
        let e = entry(&mut book, ticket);
        assert_eq!(
            (e.status.state, e.status.answer, e.status.world_seen),
            (state, YES, 1)
        );
        assert!(e.status.valid());
        e.event(ticket, 443);
        book.publish();
        assert_eq!(waiter.take(), None);
        assert_ne!(admit(&mut book, request(2)).unwrap(), ticket);
    }
}

#[test]
fn registering_before_during_or_after_completion_yields_exactly_one_copy() {
    let mut book = Book::default();
    let key = reserve(&mut book);
    let ticket = deliver(&mut book, key);
    send(entry(&mut book, ticket));
    let mut before = book.watch(ticket).unwrap();
    assert_eq!(before.take(), None);
    let book = Mutex::new(book);
    let start = Barrier::new(2);
    let during = thread::scope(|scope| {
        let complete = scope.spawn(|| {
            start.wait();
            let mut book = book.lock().unwrap();
            confirm(entry(&mut book, ticket));
            book.publish();
        });
        start.wait();
        let watch = book.lock().unwrap().watch(ticket).unwrap();
        complete.join().unwrap();
        watch
    });
    let mut book = book.into_inner().unwrap();
    let after = book.watch(ticket).unwrap();
    let expected = entry(&mut book, ticket).status;
    for mut watch in [before, during, after] {
        assert_eq!(watch.take(), Some(Ok(expected)));
        assert_eq!(watch.take(), None);
    }
    assert!(book.watchers.is_empty());
}

#[test]
fn dropping_waits_preserves_the_action_and_world_exit_releases_the_rest() {
    let mut book = Book::default();
    let key = reserve(&mut book);
    let ticket = deliver(&mut book, key);
    let unused = reserve(&mut book);
    let mut watches: Vec<_> = (0..LIMIT).map(|_| book.watch(ticket).unwrap()).collect();
    assert!(matches!(book.watch(ticket), Err(Error::Capacity)));
    assert_eq!(book.watchers.len(), LIMIT);
    println!(
        "observers={}x{} bytes (inline slots)",
        book.watchers.capacity(),
        size_of_val(&book.watchers[0])
    );
    watches.clear();
    book.publish();
    assert!(book.watchers.is_empty());
    let mut last = book.watch(ticket).unwrap();
    send(entry(&mut book, ticket));
    assert_eq!(last.take(), None);
    book.retire(ticket.world);
    assert_eq!(last.take(), Some(Err(Error::Stale)));
    assert_eq!(last.take(), None);
    assert!(book.watchers.is_empty() && book.entries.is_empty() && book.keys.is_empty());
    assert!(matches!(book.watch(ticket), Err(Error::Stale)));
    for stale in [key, unused] {
        assert_eq!(
            book.admit(request(2), GENERATION, OWNER, Some(stale)),
            Err(Error::Stale)
        );
    }
}
