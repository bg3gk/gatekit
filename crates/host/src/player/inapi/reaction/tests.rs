//! Local model tests. The DX11 fixture projects the interrupt, attack and
//! turn callbacks into Host events. Request and delivery IDs are synthetic.
use super::super::story::Name;
use super::*;
use std::sync::{Barrier, Mutex};

const OWNER: &str = "example/first";
const SESSION: u64 = (1 << 60) + 1;
const HERO: [u8; 16] = 0xc7c13742_bacd_460a_8f65_f864fe41f255u128.to_be_bytes();
const MOVER: [u8; 16] = 0x452b3097_c8b3_10a3_bce6_496d9c04030eu128.to_be_bytes();
const COMBAT: [u8; 16] = 0xa3c722c6_725e_1098_3d3b_d6200b5098adu128.to_be_bytes();

fn definition() -> Name {
    Name::new(b"Interrupt_AttackOfOpportunity").unwrap()
}

#[test]
fn delayed_snapshot_is_pinned_before_arming_and_joins_the_same_history() {
    let mut b = Book::default();
    let q = question();
    let id = b.events.begin(OWNER, 1, SESSION).unwrap();
    let other = b.events.begin("example/second", 1, SESSION).unwrap();
    assert_eq!(b.events.initial(OWNER, other, None), Err(Error::Stale));
    b.events.cancel("example/second", other).unwrap();
    assert_eq!(b.events.count(), 1);
    b.ask = Some(HERO);
    b.replace(Some(Question { shared: 0, ..q }));
    b.error = Some(Error::Unavailable);
    update(&mut b);
    assert_eq!(b.events.initial(OWNER, id, None), Ok(None));
    b.error = None;
    b.replace(Some(q));
    update(&mut b);
    b.replace(None);
    b.ask = None;
    b.empty = Some((1, q.generation));
    update(&mut b);
    let start = b.events.initial(OWNER, id, None).unwrap().unwrap();
    assert_eq!(start.event, ReactionEvent::Snapshot(Some(q.offer)));
    assert_eq!(
        b.events.next(OWNER, start.cursor).unwrap().unwrap().event,
        ReactionEvent::Ended(q.offer)
    );
    assert_eq!(b.events.initial(OWNER, id, None), Ok(Some(start)));
    assert_eq!(
        b.events.initial("example/second", other, None),
        Err(Error::Stale)
    );
}

#[test]
fn failed_enrollment_cannot_be_reinterpreted_as_empty_or_cross_worlds() {
    let mut b = Book::default();
    let id = b.events.begin(OWNER, 1, SESSION).unwrap();
    b.scan = Some((1, 1));
    fail_source(&mut b, Error::Unavailable);
    assert!(b.scan.is_none());
    b.error = None;
    b.empty = Some((1, 1));
    update(&mut b);
    assert_eq!(b.events.initial(OWNER, id, None), Err(Error::Unavailable));
    let late = b.events.begin(OWNER, 1, SESSION).unwrap();
    b.retire(1);
    assert_eq!(b.events.initial(OWNER, late, None), Err(Error::Stale));
    assert!(!b.events.active());
}

#[test]
fn attachment_loss_during_enrollment_survives_until_the_next_lock() {
    let _serial = fixture::TABLE.lock().unwrap();
    let mut held = lock(true).unwrap();
    let offer = fixture::offer();
    let id = held
        .events
        .begin(OWNER, offer.world, offer.session)
        .unwrap();
    // Simulate a detach after checking the adapter but before publishing
    // interest. Neither the callback nor SDL can take BOOK here.
    lost();
    prepare(&mut held, offer.world, 1, true);
    drop(held);
    assert_eq!(initial(OWNER, id, true), Err(Error::Unavailable));
    unsubscribe(OWNER, id, true).unwrap();
}

#[test]
fn dropping_a_native_wait_during_publication_defers_release_to_the_next_lock() {
    let _serial = fixture::TABLE.lock().unwrap();
    let id = fixture::begin(OWNER).unwrap();
    let other = fixture::begin("example/other").unwrap();
    let held = lock(true).unwrap();
    assert_eq!(unsubscribe(OWNER, id, false), Ok(id));
    assert!(held.events.contains(id.id));
    drop(held);
    let mut b = lock(true).unwrap();
    assert!(!b.events.contains(id.id));
    assert!(b.events.contains(other.id));
    b.events.cancel("example/other", other).unwrap();
    update(&mut b);
}

#[test]
fn a_cached_empty_probe_expires_without_starting_a_future_question() {
    let mut b = Book::default();
    b.probe = true;
    b.empty = Some((1, 1));
    assert_eq!(snapshot(&b, 1, 1), Ok(None));
    assert!(invalidate_probe(&mut b));
    assert_eq!(snapshot(&b, 1, 1), Err(Error::Unavailable));
    assert!(!b.probe && b.scan.is_none() && b.ask.is_none());
    b.events.begin(OWNER, 1, SESSION).unwrap();
    assert!(!invalidate_probe(&mut b));
}

#[test]
fn detached_ticket_keeps_sampling_only_until_its_terminal_result() {
    let (mut b, _, ticket) = queued(DECLINE);
    let q = question();
    b.ask = Some(q.offer.reactor);
    let reader = b.events.begin(OWNER, ticket.world, ticket.session).unwrap();
    b.events.cancel(OWNER, reader).unwrap();
    update(&mut b);
    assert_eq!(b.current, Some(q));
    assert!(b.entries[0].dispatch());
    b.entries[0].sample(true, q.offer.points);
    b.empty = Some((ticket.world, q.generation));
    b.ask = None;
    b.replace(None);
    b.entries[0].signal(Event::TurnEnd(q.offer.provoker));
    update(&mut b);
    assert_eq!(b.entries[0].status.state, REACTION_CONFIRMED);
    assert!(b.empty.is_none() && b.current.is_none() && b.scan.is_none() && b.ask.is_none());
    assert!(!b.probe && !b.events.active());
}

#[test]
fn only_the_current_server_view_can_establish_an_empty_list() {
    let mut b = Book::default();
    assert_eq!(snapshot(&b, 1, 1), Err(Error::Unavailable));
    b.empty = Some((1, 1));
    assert_eq!(snapshot(&b, 1, 1), Ok(None));
    assert_eq!(snapshot(&b, 1, 2), Err(Error::Unavailable));
    assert_eq!(snapshot(&b, 2, 1), Err(Error::Unavailable));
}

fn action() -> Name {
    Name::new(b"Target_MainHandAttack").unwrap()
}

pub(super) fn question() -> Question {
    Question {
        offer: ReactionOffer {
            world: 1,
            session: SESSION,
            question: 11,
            option: 12,
            player: 1,
            combat: COMBAT,
            event: 0xfa3a162d_f037_f9a5_b30a_a40a880fa6d6u128.to_be_bytes(),
            reactor: HERO,
            provoker: MOVER,
            available: 1,
            cost: 1,
            points: 1,
            definition: definition().into_array(),
            action: action().into_array(),
            cost_state: COST_REACTION,
            accept_reason: ANSWER_ALLOWED,
            decline_reason: ANSWER_ALLOWED,
        },
        binding: None,
        generation: 1,
        actors: [0x02000001000007e5, 0x0200000100002e1c],
        member: 0x0200000100002952,
        interrupt: 921700129,
        shared: 0x01c0000100001f1f,
        choice: 0x01c0000100001bbc,
        controlled: 0x01c0000100000230,
    }
}

fn request(q: Question, decision: u8) -> ReactionRequest {
    let o = q.offer;
    ReactionRequest {
        world: o.world,
        session: o.session,
        question: o.question,
        option: o.option,
        decision,
    }
}

fn key(b: &mut Book) -> ReactionKey {
    b.reserve(1, SESSION, OWNER).unwrap()
}

fn queued(decision: u8) -> (Book, ReactionKey, ReactionTicket) {
    queued_for(question(), decision)
}

fn queued_for(q: Question, decision: u8) -> (Book, ReactionKey, ReactionTicket) {
    let mut b = Book::default();
    assert!(q.offer.valid());
    b.replace(Some(q));
    let k = key(&mut b);
    let t = b.submit(request(q, decision), k, OWNER).unwrap();
    assert_eq!(b.entries[0].status.state, REACTION_QUEUED);
    assert!(b.entries[0].status.valid());
    (b, k, t)
}

// Attack ID 1 joins the target, miss and zero-damage report. The two HP
// readings were both 13, as they were in the separate decline control.
fn miss(e: &mut book::Entry) {
    e.signal(Event::Use(HERO, definition(), 0)); // 71, manual
    e.signal(Event::Attack(HERO, MOVER, action(), 1)); // 75
    e.signal(Event::Miss(MOVER, HERO, 1)); // 78
    e.signal(Event::Result(MOVER, HERO, 1, 0)); // 80
}

#[test]
fn manual_miss_confirms_after_resolution_cost_and_continuation_in_either_order() {
    for sample_first in [true, false] {
        let (mut b, k, t) = queued(ACCEPT);
        let mut watch = b.subscribe(t, None).unwrap();
        let e = &mut b.entries[0];
        miss(e);
        e.sample(true, 0);
        e.signal(Event::Round(COMBAT));
        assert_eq!(e.status.state, REACTION_QUEUED);
        assert!(e.dispatch());
        assert!(!e.dispatch());
        assert_eq!(
            (e.status.manual, e.status.resumed, e.status.resolved),
            (UNKNOWN, UNKNOWN, UNKNOWN)
        );
        miss(e);
        e.sample(false, 0);
        e.signal(Event::Round([7; 16]));
        e.signal(Event::TurnEnd(HERO));
        if sample_first {
            e.sample(true, 0)
        } else {
            e.signal(Event::Round(COMBAT))
        }
        b.publish();
        assert_eq!(watch.take(), None);
        assert_eq!(b.entries[0].status.state, REACTION_PENDING);
        let e = &mut b.entries[0];
        if sample_first {
            e.signal(Event::Round(COMBAT))
        } else {
            e.sample(true, 0)
        }
        let s = e.status;
        assert_eq!(
            (
                s.state,
                s.dispatched,
                s.manual,
                s.attack,
                s.attack_id,
                s.hit
            ),
            (REACTION_CONFIRMED, 1, YES, YES, 1, NO)
        );
        assert_eq!(
            (s.resolved, s.resumed, s.cost_known, s.before, s.after),
            (YES, YES, 1, 1, 0)
        );
        assert!(s.valid());
        e.signal(Event::TurnEnd(MOVER)); // 85, after the round began
        e.sample(true, 1);
        assert_eq!(e.status, s);
        b.publish();
        let late = b.subscribe(t, None).unwrap();
        for mut w in [watch, late] {
            assert_eq!(w.take(), Some(Ok(s)));
            assert_eq!(w.take(), None);
        }
        assert!(b.watchers.is_empty());
        assert_eq!(b.submit(request(question(), ACCEPT), k, OWNER), Ok(t));
        assert_eq!(b.entries.len(), 1);
        assert!(!b.entries[0].dispatch());
    }
}

#[test]
fn delayed_manual_attack_needs_its_own_result_even_after_combat_resumes() {
    for (damage, hit) in [(0, NO), (4, YES)] {
        let (mut b, _, t) = queued(ACCEPT);
        let mut w = b.subscribe(t, None).unwrap();
        let e = &mut b.entries[0];
        assert!(e.dispatch());
        e.sample(true, 0);
        e.signal(Event::TurnEnd(MOVER));
        e.signal(Event::Use(HERO, definition(), 0));
        e.signal(Event::Attack(HERO, MOVER, action(), 1));
        assert_eq!(e.status.state, REACTION_PENDING);
        b.publish();
        assert_eq!(w.take(), None);
        let e = &mut b.entries[0];
        e.signal(Event::Result(MOVER, HERO, 1, damage));
        if damage == 0 {
            assert_eq!((e.status.state, e.status.hit), (REACTION_PENDING, UNKNOWN));
            e.signal(Event::Miss(MOVER, HERO, 1));
        }
        let s = e.status;
        assert_eq!((s.state, s.hit), (REACTION_CONFIRMED, hit));
        assert!(s.valid());
        b.publish();
        assert_eq!(w.take(), Some(Ok(s)));
        assert!(b.watchers.is_empty());
    }
}

#[test]
fn closing_or_replacing_a_queued_question_prevents_dispatch() {
    let original = question();
    let mut next = original;
    next.offer.event[0] ^= 1;
    next.offer.question += 1;
    next.offer.option += 1;
    // Reuse both participants and all UI handles.
    for replacement in [None, Some(next)] {
        let (mut b, k, t) = queued(DECLINE);
        b.replace(replacement);
        let e = &mut b.entries[0];
        assert!(!e.dispatch());
        assert_eq!(
            (e.status.state, e.status.dispatched, e.status.reason()),
            (REACTION_REJECTED, 0, Some(Error::Stale))
        );
        assert_eq!(b.submit(request(original, DECLINE), k, OWNER), Ok(t));
        let fresh = key(&mut b);
        assert_eq!(
            b.submit(request(original, DECLINE), fresh, OWNER),
            Err(Error::Stale)
        );
        assert_eq!(b.current, replacement);
        assert_eq!(b.entries.len(), 1);
        if replacement.is_some() {
            let _ = b.submit(request(next, ACCEPT), fresh, OWNER).unwrap();
            assert!(b.entries[1].dispatch());
        }
    }
}

#[test]
fn changing_the_definition_invalidates_cached_and_queued_answers() {
    for change in 0..3 {
        let old = question();
        let mut next = old;
        // No second Ask. The participants, event and UI handles remain identical.
        match change {
            0 => next.offer.action = Name::new(b"Target_AnotherAction").unwrap().into_array(),
            1 => next.offer.cost = 0,
            _ => next.offer.definition = Name::new(b"Interrupt_Another").unwrap().into_array(),
        }
        let (mut b, k, ticket) = queued(ACCEPT);
        b.serial = old.offer.option;
        b.replace(Some(next));
        let refreshed = b.current.unwrap();
        assert_ne!(refreshed.offer.option, old.offer.option);
        assert_eq!(refreshed.offer.event, old.offer.event);
        assert_eq!(refreshed.offer.action, next.offer.action);
        assert_eq!(refreshed.offer.cost, next.offer.cost);
        assert_eq!(refreshed.offer.definition, next.offer.definition);
        assert!(!b.entries[0].dispatch());
        assert_eq!(b.entries[0].status.reason(), Some(Error::Stale));
        assert_eq!(b.submit(request(old, ACCEPT), k, OWNER), Ok(ticket));
        let fresh = key(&mut b);
        assert_eq!(
            b.submit(request(old, ACCEPT), fresh, OWNER),
            Err(Error::Stale)
        );
        assert!(b.submit(request(refreshed, ACCEPT), fresh, OWNER).is_ok());
    }
}

#[test]
fn retained_ticket_and_new_key_differ_while_successor_is_visible() {
    let (mut b, k, t) = queued(DECLINE);
    let old = question();
    let e = &mut b.entries[0];
    assert!(e.dispatch());
    e.sample(true, 1);
    assert_eq!(e.status.state, REACTION_PENDING);
    e.signal(Event::TurnEnd(MOVER));
    let s = e.status;
    assert!(s.valid());
    assert_eq!(
        (s.state, s.before, s.after, s.manual, s.attack, s.hit),
        (REACTION_CONFIRMED, 1, 1, NO, NO, UNKNOWN)
    );
    let mut next = old;
    next.offer.event = 0x1a54a9c5_efcb_8414_f8ae_db7a8a9156bdu128.to_be_bytes();
    next.shared = 0x01c0000100001ea6;
    next.offer.question += 1;
    next.offer.option += 1;
    b.replace(Some(next));
    let fresh = key(&mut b);
    assert_eq!(b.submit(request(old, DECLINE), k, OWNER), Ok(t));
    assert_eq!(
        b.submit(request(old, ACCEPT), k, OWNER),
        Err(Error::Conflict)
    );
    assert_eq!(
        b.submit(request(old, DECLINE), fresh, OWNER),
        Err(Error::Stale)
    );
    let mut other = request(next, ACCEPT);
    other.option = old.offer.option;
    assert_eq!(b.submit(other, fresh, OWNER), Err(Error::Stale));
    assert_eq!(b.current, Some(next));
    assert_eq!(b.entries.len(), 1);
    assert_eq!(b.entries[0].status, s);
    assert_ne!(b.submit(request(next, ACCEPT), fresh, OWNER).unwrap(), t);
}

#[test]
fn concurrent_opposite_decisions_admit_only_one_submission() {
    let mut b = Book::default();
    b.replace(Some(question()));
    let keys = [key(&mut b), key(&mut b)];
    let b = Mutex::new(b);
    let gate = Barrier::new(2);
    let send = |i: usize| {
        gate.wait();
        b.lock()
            .unwrap()
            .submit(request(question(), [ACCEPT, DECLINE][i]), keys[i], OWNER)
    };
    let replies = std::thread::scope(|s| {
        let a = s.spawn(|| send(0));
        let d = send(1);
        [a.join().unwrap(), d]
    });
    let mut b = b.into_inner().unwrap();
    let winner = usize::from(replies[0].is_err());
    assert_eq!(replies[winner], Ok(b.entries[0].ticket));
    assert_eq!(replies[1 - winner], Err(Error::Conflict));
    assert_eq!(b.entries.len(), 1);
    let e = &mut b.entries[0];
    assert_eq!(e.status.decision, [ACCEPT, DECLINE][winner]);
    assert!(e.dispatch());
    assert!(!e.dispatch());
}

#[test]
fn world_exit_rejects_old_deliveries_and_releases_observers() {
    let (mut b, key, t) = queued(ACCEPT);
    let mut watch = b.subscribe(t, None).unwrap();
    let other = b.subscribe(t, None).unwrap();
    drop(other);
    b.publish();
    assert_eq!(b.watchers.len(), 1);
    assert!(b.entries[0].dispatch());
    b.retire(t.world);
    assert!(b.watchers.is_empty() && b.entries.is_empty() && b.current.is_none());
    assert_eq!(watch.take(), Some(Err(Error::Stale)));
    assert_eq!(watch.take(), None);
    let mut next = question();
    next.offer.world += 1;
    b.replace(Some(next));
    assert_eq!(
        b.submit(request(question(), ACCEPT), key, OWNER),
        Err(Error::Stale)
    );
    assert!(matches!(b.subscribe(t, None), Err(Error::Stale)));
}

#[test]
fn failed_or_cancelled_wait_cannot_replay_a_sent_choice() {
    for cancelled in [false, true] {
        let (mut b, k, t) = queued(ACCEPT);
        let mut w = b.subscribe(t, None).unwrap();
        let e = &mut b.entries[0];
        assert!(e.dispatch());
        if cancelled {
            e.cancel()
        } else {
            e.fail(Error::Unavailable)
        }
        let s = e.status;
        assert_eq!(
            s.state,
            if cancelled {
                REACTION_CANCELLED
            } else {
                REACTION_UNKNOWN_COMPLETION
            }
        );
        assert_eq!((s.decision, s.dispatched, s.manual), (ACCEPT, 1, UNKNOWN));
        assert!(s.valid());
        miss(e);
        e.sample(true, 0);
        e.signal(Event::Round(COMBAT));
        assert_eq!(e.status, s);
        b.publish();
        assert_eq!(w.take(), Some(Ok(s)));
        assert!(b.watchers.is_empty());
        assert_eq!(b.submit(request(question(), ACCEPT), k, OWNER), Ok(t));
        let another = key(&mut b);
        assert_eq!(
            b.submit(request(question(), DECLINE), another, OWNER),
            Err(Error::Conflict)
        );
        assert_eq!(b.entries.len(), 1);
    }
}

#[test]
fn automatic_duplicate_or_unrelated_attack_is_not_a_confirmed_acceptance() {
    for variant in 0..6 {
        let (mut b, _, _) = queued(ACCEPT);
        let e = &mut b.entries[0];
        assert!(e.dispatch());
        e.signal(Event::Use(HERO, definition(), i32::from(variant == 0)));
        if variant == 1 {
            e.signal(Event::Use(HERO, definition(), 0))
        }
        e.signal(Event::Attack(
            HERO,
            if variant == 2 { HERO } else { MOVER },
            action(),
            1,
        ));
        e.signal(Event::Result(
            MOVER,
            HERO,
            if variant == 3 { 2 } else { 1 },
            4,
        ));
        if variant == 4 {
            e.signal(Event::Ask(HERO))
        }
        e.sample(true, u32::from(variant == 5));
        e.signal(Event::Round(COMBAT));
        assert_eq!(
            e.status.state, REACTION_UNKNOWN_COMPLETION,
            "variant {variant}"
        );
        assert!(e.status.valid());
        assert!(!e.dispatch());
    }
}

#[test]
fn cancellation_before_dispatch_leaves_the_choice_open_for_a_new_key() {
    let (mut b, k, t) = queued(ACCEPT);
    let mut watch = b.subscribe(t, None).unwrap();
    let e = &mut b.entries[0];
    e.checked = true;
    e.cancel();
    assert!(!e.dispatch());
    let s = e.status;
    assert!(s.valid());
    assert_eq!(
        (s.state, s.decision, s.dispatched, s.manual),
        (REACTION_CANCELLED, ACCEPT, 0, UNKNOWN)
    );
    b.publish();
    assert_eq!(watch.take(), Some(Ok(s)));
    assert!(b.watchers.is_empty());
    assert_eq!(b.current, Some(question()));
    assert_eq!(b.submit(request(question(), ACCEPT), k, OWNER), Ok(t));
    let next = key(&mut b);
    assert_ne!(
        b.submit(request(question(), DECLINE), next, OWNER).unwrap(),
        t
    );
    assert!(b.entries[1].dispatch());
}

#[test]
fn reservation_is_scoped_to_session_world_owner_and_exact_choice() {
    let q = question();
    let mut b = Book::default();
    b.replace(Some(q));
    let k = key(&mut b);
    let r = request(q, ACCEPT);
    for (k, owner) in [
        (k, "example/second"),
        (
            ReactionKey {
                session: SESSION + 1,
                ..k
            },
            OWNER,
        ),
        (ReactionKey { world: 2, ..k }, OWNER),
    ] {
        assert_eq!(b.submit(r, k, owner), Err(Error::Stale));
    }
    let t = b.submit(r, k, OWNER).unwrap();
    assert_eq!(b.submit(r, k, "example/second"), Err(Error::Stale));
    for changed in [
        ReactionRequest {
            option: r.option + 1,
            ..r
        },
        ReactionRequest {
            question: r.question + 1,
            ..r
        },
        ReactionRequest {
            decision: DECLINE,
            ..r
        },
    ] {
        assert_eq!(b.submit(changed, k, OWNER), Err(Error::Conflict));
    }
    assert_eq!(b.submit(r, k, OWNER), Ok(t));
    assert_eq!(b.entries.len(), 1);
}

#[test]
fn debit_before_the_next_turn_disproves_a_decline() {
    let (mut b, _, _) = queued(DECLINE);
    let e = &mut b.entries[0];
    assert!(e.dispatch());
    e.sample(true, 1);
    e.sample(true, 0);
    e.sample(true, 1);
    e.signal(Event::TurnEnd(MOVER));
    assert_eq!(e.status.state, REACTION_UNKNOWN_COMPLETION);
    assert!(e.status.valid());
}

#[test]
fn overcharging_a_reaction_cannot_confirm_it() {
    let mut q = question();
    q.offer.points = 2;
    let mut b = Book::default();
    b.replace(Some(q));
    let k = key(&mut b);
    let _ = b.submit(request(q, ACCEPT), k, OWNER).unwrap();
    let e = &mut b.entries[0];
    assert!(e.dispatch());
    miss(e);
    e.sample(true, 1);
    e.sample(true, 0);
    e.signal(Event::Round(COMBAT));
    assert_eq!(e.status.state, REACTION_UNKNOWN_COMPLETION);
    assert!(e.status.valid());
}

#[test]
fn modified_action_requires_exact_debit_including_free_use() {
    let modified = Name::new(b"Target_ModifiedOpportunity").unwrap();
    for (points, cost, after, state) in [
        (0, 0, 0, REACTION_CONFIRMED),
        (2, 0, 2, REACTION_CONFIRMED),
        (2, 0, 1, REACTION_UNKNOWN_COMPLETION),
        (2, 2, 0, REACTION_CONFIRMED),
        (4, 3, 1, REACTION_CONFIRMED),
        (4, 3, 2, REACTION_UNKNOWN_COMPLETION),
        (4, 3, 0, REACTION_UNKNOWN_COMPLETION),
    ] {
        let mut q = question();
        q.offer.points = points;
        q.offer.cost = cost;
        q.offer.action = modified.into_array();
        popup::availability(&mut q.offer, true, true, true);
        assert_eq!(q.offer.accept_reason, ANSWER_ALLOWED);
        let (mut b, _, _) = queued_for(q, ACCEPT);
        let e = &mut b.entries[0];
        assert!(e.dispatch());
        e.signal(Event::Use(HERO, definition(), 0));
        e.signal(Event::Attack(HERO, MOVER, modified, 2));
        e.signal(Event::Result(MOVER, HERO, 2, 5));
        e.sample(true, after);
        e.signal(Event::Round(COMBAT));
        let s = e.status;
        assert!(s.valid());
        assert_eq!(s.state, state, "balance {points} -> {after}, cost {cost}");
        assert_eq!((s.before, s.expected_cost, s.after), (points, cost, after));
        assert_eq!((s.actual_action, s.hit), (q.offer.action, YES));
        assert_eq!(s.attack_id, 2);
    }
}

#[test]
fn unavailable_accept_keeps_the_offer_and_independent_decline() {
    for reason in [
        ANSWER_UNKNOWN_COST,
        ANSWER_UNSUPPORTED_RESOURCE,
        ANSWER_UNKNOWN_ACTION,
        ANSWER_INSUFFICIENT,
        ANSWER_UNAVAILABLE,
    ] {
        let mut q = question();
        let o = &mut q.offer;
        match reason {
            ANSWER_UNKNOWN_COST | ANSWER_UNSUPPORTED_RESOURCE => {
                o.cost = 0;
                o.cost_state = if reason == ANSWER_UNKNOWN_COST {
                    COST_UNKNOWN
                } else {
                    COST_UNSUPPORTED
                };
                assert_eq!(o.reaction_cost(), None);
            }
            ANSWER_UNKNOWN_ACTION => o.action = [0; 128],
            ANSWER_INSUFFICIENT => o.cost = 2,
            _ => {}
        }
        let available = reason != ANSWER_UNAVAILABLE;
        popup::availability(o, available, available, true);
        assert_eq!(o.available, u8::from(available));
        assert_eq!(o.accept_reason, reason);
        assert_eq!(o.decline_reason, ANSWER_ALLOWED);
        assert!(o.valid());
        let mut b = Book::default();
        b.replace(Some(q));
        let k = key(&mut b);
        assert_eq!(
            b.submit(request(q, ACCEPT), k, OWNER),
            Err(Error::Unavailable)
        );
        assert!(b.entries.is_empty());
        assert_eq!(b.current, Some(q));
        let ticket = b.submit(request(q, DECLINE), k, OWNER).unwrap();
        let e = &mut b.entries[0];
        assert!(e.dispatch());
        e.sample(true, q.offer.points);
        e.signal(Event::Round(COMBAT));
        assert_eq!(e.status.state, REACTION_CONFIRMED);
        assert_eq!(e.status.expected_cost, 0);
        assert!(e.status.valid());
        assert_eq!(b.submit(request(q, DECLINE), k, OWNER), Ok(ticket));
        assert!(!b.entries[0].dispatch());
    }
}

#[test]
fn declined_answer_requires_its_own_permission() {
    let mut q = question();
    popup::availability(&mut q.offer, true, true, false);
    assert_eq!(q.offer.decline_reason, ANSWER_UNAVAILABLE);
    assert!(q.offer.valid());
    let mut b = Book::default();
    b.replace(Some(q));
    let k = key(&mut b);
    assert_eq!(
        b.submit(request(q, DECLINE), k, OWNER),
        Err(Error::Unavailable)
    );
    assert!(b.entries.is_empty());
    assert!(b.submit(request(q, ACCEPT), k, OWNER).is_ok());
}

#[test]
fn a_visible_enabled_choice_is_readable_without_a_verified_button() {
    let mut q = question();
    popup::availability(&mut q.offer, true, false, false);
    assert!(q.offer.valid());
    assert_eq!(q.offer.available, 1);
    assert_eq!(q.offer.reaction_cost(), Some(1));
    assert_eq!(q.offer.action, action().into_array());
    let mut b = Book::default();
    b.replace(Some(q));
    let k = key(&mut b);
    for decision in [ACCEPT, DECLINE] {
        assert_eq!(
            b.submit(request(q, decision), k, OWNER),
            Err(Error::Unavailable)
        );
    }
    assert!(b.entries.is_empty());
    assert_eq!(b.current, Some(q));
}

#[test]
fn a_foreign_attack_with_the_expected_name_and_id_proves_nothing() {
    let (mut b, _, _) = queued(ACCEPT);
    let e = &mut b.entries[0];
    assert!(e.dispatch());
    let other = [5; 16];
    e.signal(Event::Use(other, definition(), 0));
    e.signal(Event::Attack(other, MOVER, action(), 1));
    e.signal(Event::Miss(MOVER, other, 1));
    e.signal(Event::Result(MOVER, other, 1, 0));
    e.sample(true, 0);
    e.signal(Event::Round(COMBAT));
    assert_eq!((e.status.manual, e.status.attack), (UNKNOWN, UNKNOWN));
    assert_eq!(e.status.state, REACTION_PENDING);
    miss(e);
    assert_eq!(e.status.state, REACTION_CONFIRMED);
}

#[test]
fn losing_the_notification_does_not_repeat_a_modified_answer() {
    let mut q = question();
    q.offer.cost = 0;
    let (mut b, k, ticket) = queued_for(q, ACCEPT);
    let lost = b.subscribe(ticket, None).unwrap();
    let e = &mut b.entries[0];
    assert!(e.dispatch());
    miss(e);
    e.sample(true, q.offer.points);
    e.signal(Event::Round(COMBAT));
    let s = e.status;
    assert_eq!(s.state, REACTION_CONFIRMED);
    b.publish();
    drop(lost);
    assert_eq!(b.submit(request(q, ACCEPT), k, OWNER), Ok(ticket));
    assert_eq!(b.entries.len(), 1);
    assert!(!b.entries[0].dispatch());
    let mut reconnected = b.subscribe(ticket, None).unwrap();
    assert_eq!(reconnected.take(), Some(Ok(s)));
    assert_eq!(reconnected.take(), None);
}

#[test]
fn wrong_definition_action_and_conflicting_outcomes_cannot_confirm() {
    let other = Name::new(b"Different").unwrap();
    for variant in 0..4 {
        let (mut b, _, _) = queued(ACCEPT);
        let e = &mut b.entries[0];
        assert!(e.dispatch());
        e.signal(Event::Use(
            HERO,
            if variant == 0 { other } else { definition() },
            0,
        ));
        e.signal(Event::Attack(
            HERO,
            MOVER,
            if variant == 1 { other } else { action() },
            1,
        ));
        if variant == 2 {
            e.signal(Event::Miss(MOVER, HERO, 1));
        }
        e.signal(Event::Result(MOVER, HERO, 1, 5));
        if variant == 3 {
            e.signal(Event::Miss(MOVER, HERO, 1));
        }
        e.sample(true, 0);
        e.signal(Event::Round(COMBAT));
        assert_eq!(e.status.state, REACTION_UNKNOWN_COMPLETION);
        assert!(e.status.valid());
    }
}

fn observe_offer(book: &mut Book, state: Result<Option<ReactionOffer>, Error>) -> usize {
    book.events.observe(state, same_question)
}

#[test]
fn an_offer_at_registration_is_either_a_snapshot_or_one_appearance() {
    let mut b = Book::default();
    let q = question();
    assert_eq!(
        b.events.subscribe(OWNER, 1, SESSION),
        Err(Error::Unavailable)
    );
    assert!(!b.events.active());
    b.probe = true;
    b.empty = Some((1, q.generation));
    update(&mut b);
    let a = b.events.subscribe(OWNER, 1, SESSION).unwrap();
    assert_eq!(a.event, ReactionEvent::Snapshot(None));
    b.ask = Some(HERO);
    update(&mut b);
    assert!(b.empty.is_none());
    assert_eq!(snapshot(&b, 1, q.generation), Err(Error::Unavailable));
    b.replace(Some(Question { shared: 0, ..q }));
    update(&mut b);
    for reason in [Error::Stale, Error::Unavailable] {
        b.error = Some(reason);
        update(&mut b);
        assert_eq!(snapshot(&b, 1, q.generation), Err(reason));
        assert_eq!(b.events.next(OWNER, a.cursor), Ok(None));
    }
    b.error = None;
    assert_eq!(b.events.next(OWNER, a.cursor), Ok(None));
    assert_eq!(snapshot(&b, 1, q.generation), Err(Error::Unavailable));
    b.replace(Some(q));
    assert_eq!(snapshot(&b, 1, q.generation + 1), Err(Error::Stale));
    update(&mut b);
    let other = "example/other";
    let late = b.events.subscribe(other, 1, SESSION).unwrap();
    let appeared = b.events.next(OWNER, a.cursor).unwrap().unwrap();
    assert!(appeared.follows(Some(a.cursor)));
    assert_eq!(appeared.event, ReactionEvent::Appeared(q.offer));
    assert_eq!(late.event, ReactionEvent::Snapshot(Some(q.offer)));
    assert_eq!(appeared.cursor.position, late.cursor.position);
    assert_eq!(b.events.next(OWNER, a.cursor), Ok(Some(appeared)));
    update(&mut b);
    assert_eq!(b.events.next(OWNER, appeared.cursor), Ok(None));
    let mut revised = q;
    revised.offer.points = 0;
    revised.offer.accept_reason = ANSWER_INSUFFICIENT;
    b.replace(Some(revised));
    let current = b.current.unwrap();
    assert_eq!(current.offer.question, q.offer.question);
    assert_ne!(current.offer.option, q.offer.option);
    let stale = key(&mut b);
    assert_eq!(
        b.submit(request(q, ACCEPT), stale, OWNER),
        Err(Error::Stale)
    );
    update(&mut b);
    b.replace(None);
    b.ask = None;
    b.empty = Some((1, q.generation));
    update(&mut b);
    update(&mut b);
    for (owner, previous) in [(OWNER, appeared), (other, late)] {
        let changed = b.events.next(owner, previous.cursor).unwrap().unwrap();
        assert!(changed.follows(Some(previous.cursor)));
        assert_eq!(changed.event, ReactionEvent::Changed(current.offer));
        let end = b.events.next(owner, changed.cursor).unwrap().unwrap();
        assert!(end.follows(Some(changed.cursor)));
        assert_eq!(end.event, ReactionEvent::Ended(current.offer));
        assert_eq!(b.events.next(owner, end.cursor), Ok(None));
    }
    assert!(b.entries.is_empty());
}

#[test]
fn cancelling_in_a_handler_and_losing_history_cannot_cancel_or_confirm_an_answer() {
    let (mut b, key, ticket) = queued(ACCEPT);
    let q = question();
    let other = "example/other";
    let mut watch = b.subscribe(ticket, None).unwrap();
    observe_offer(&mut b, Ok(None));
    let a = b.events.subscribe(OWNER, 1, SESSION).unwrap();
    let slow = b.events.subscribe(other, 1, SESSION).unwrap();
    observe_offer(&mut b, Ok(Some(q.offer)));
    assert!(b.entries[0].dispatch());
    let delivered = b.events.next(OWNER, a.cursor).unwrap().unwrap();
    let handle = |book: &mut Book, event: ReactionUpdate| {
        let id = event.cursor.subscription();
        assert_eq!(book.events.cancel(other, id), Err(Error::Stale));
        assert_eq!(book.events.cancel(OWNER, id), Ok(()));
        assert_eq!(book.events.cancel(OWNER, id), Ok(()));
        assert_eq!(book.events.next(OWNER, event.cursor), Err(Error::Stale));
        event.event
    };
    assert_eq!(handle(&mut b, delivered), ReactionEvent::Appeared(q.offer));
    // Flood only the observation stream. No evidence has reached the ticket.
    for _ in 0..64 {
        observe_offer(&mut b, Ok(None));
        observe_offer(&mut b, Ok(Some(q.offer)));
    }
    let reset = b.events.next(other, slow.cursor).unwrap().unwrap();
    assert!(reset.follows(Some(slow.cursor)));
    assert_eq!(reset.event, ReactionEvent::Gap(Ok(Some(q.offer))));
    b.replace(None);
    observe_offer(&mut b, Ok(None));
    let end = b.events.next(other, reset.cursor).unwrap().unwrap();
    assert_eq!(end.event, ReactionEvent::Ended(q.offer));
    b.publish();
    assert_eq!(watch.take(), None);
    assert_eq!(b.entries[0].status.state, REACTION_PENDING);
    // The dispatch may synchronously produce all its independent evidence.
    miss(&mut b.entries[0]);
    b.entries[0].sample(true, 0);
    b.entries[0].signal(Event::TurnEnd(MOVER));
    b.publish();
    let status = watch.take().unwrap().unwrap();
    assert_eq!((status.state, status.dispatched), (REACTION_CONFIRMED, 1));
    assert_eq!(b.submit(request(q, ACCEPT), key, OWNER), Ok(ticket));
    assert_eq!(b.entries.len(), 1);
    assert!(!b.entries[0].dispatch());
}

#[test]
fn reloading_the_same_world_never_reuses_a_subscription_or_its_events() {
    let mut b = Book::default();
    observe_offer(&mut b, Ok(None));
    let old = b.events.subscribe(OWNER, 1, SESSION).unwrap().cursor;
    observe_offer(&mut b, Ok(Some(question().offer)));
    b.retire(1);
    assert!(!b.events.active());
    assert_eq!(b.events.next(OWNER, old), Err(Error::Stale));
    observe_offer(&mut b, Ok(None));
    assert_eq!(b.events.subscribe(OWNER, 1, SESSION), Err(Error::Stale));
    let new = b.events.subscribe(OWNER, 2, SESSION).unwrap().cursor;
    assert_ne!(old.id, new.id);
    b.retire(1);
    for forged in [
        ReactionCursor { world: 1, ..new },
        ReactionCursor {
            session: SESSION + 1,
            ..new
        },
        ReactionCursor { id: old.id, ..new },
    ] {
        assert_eq!(b.events.next(OWNER, forged), Err(Error::Stale));
    }
    assert_eq!(b.events.next(OWNER, new), Ok(None));
    let mut invalid = question().offer;
    invalid.world = 2;
    invalid.option = 0;
    observe_offer(&mut b, Ok(Some(invalid)));
    let gap = b.events.next(OWNER, new).unwrap().unwrap();
    assert_eq!(gap.event, ReactionEvent::Gap(Err(Error::Unavailable)));
    assert_eq!(
        b.events.subscribe(OWNER, 2, SESSION),
        Err(Error::Unavailable)
    );
    observe_offer(&mut b, Ok(Some(question().offer)));
    let stale = b.events.next(OWNER, gap.cursor).unwrap().unwrap();
    assert_eq!(stale.event, ReactionEvent::Gap(Err(Error::Stale)));
}
