//! Real Wasmi listeners in the in-memory shop session.
use super::*;
use wasm::{compile, supply};

use crate::player::{reload::staged_guest, wasm::Guest};
use guest::metrics;
mod contract;
mod scripts;
use contract::*;
declare!("sample/a/follow");
use follow::Status;

// Compile once even when libtest runs cases concurrently.
static READER: LazyLock<Vec<u8>> = LazyLock::new(|| compile("reader").unwrap());
static PEER: LazyLock<Vec<u8>> = LazyLock::new(|| compile("reader_peer").unwrap());
pub(super) static OWNER: LazyLock<Vec<u8>> = LazyLock::new(|| compile("stream_owner").unwrap());

fn model(wasm: bool, peer: bool) -> Fixture {
    let f = Fixture::consumers(
        wasm.then(|| OWNER.as_slice()),
        Some(&READER),
        peer.then(|| PEER.as_slice()),
        false,
    );
    EVENT.set(f.handle("event").token);
    f
}

impl Fixture {
    fn operation(&self, name: &str) -> Extension {
        catalog(self.session)
            .unwrap()
            .into_iter()
            .find(|e| e.schema.operation == name)
            .unwrap()
    }

    fn command(&self, op: &Extension, mode: u8) -> Result<Status> {
        let bytes = self
            .session
            .extension_call(|| Ok(invoke(self.session, "console", None, op, &[mode])))
            .unwrap()?;
        Ok(Status::decode(&bytes).unwrap())
    }

    fn follow(&self, mode: u8) -> Status {
        self.command(&self.operation(follow::OPERATION), mode)
            .unwrap()
    }

    fn peer(&self, mode: u8) -> Status {
        self.command(&self.operation("sample/b/follow"), mode)
            .unwrap()
    }

    fn write(&self, amount: i32) -> i32 {
        supply(self, &self.operation(supply::OPERATION), amount).unwrap()
    }

    fn dispatch(&self) {
        assert!(self.session.waits.ready());
        self.session.refresh_world(false);
    }

    fn quiet(&self) {
        let before = metrics();
        for _ in 0..128 {
            assert!(!self.session.waits.ready());
            self.session.refresh_world(false);
        }
        let after = metrics();
        assert_eq!(before.wakes, after.wakes);
        assert_eq!(before.continuations, after.continuations);
        assert_eq!(before.fuel, after.fuel);
        assert_eq!(before.empty, after.empty);
    }
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn retained_rows_preserve_identity_and_snapshot_while_a_new_query_sees_the_tail() {
    for wasm in [false, true] {
        let f = model(wasm, false);
        INTERRUPT.set(Interruption::CheckLocks);
        let event = f.handle("event");
        let start = f.follow(QUERY);
        assert_eq!((start.token, start.position), (event.token, 0));
        assert_eq!(f.follow(WATCH).initial, 0);
        f.quiet();
        assert_eq!(f.write(12), 12);
        assert_eq!(f.write(12), 24);
        assert_eq!(f.write(12), 36);
        assert_eq!(f.write(-21), 15);
        let before = metrics();
        for (after, total, entries, exits, transition) in [
            (0, 12, 0, 0, 0),
            (1, 24, 1, 0, 24),
            (2, 36, 1, 0, 24),
            (3, 15, 1, 1, 15),
        ] {
            let fact = stream::read(
                f.session,
                "console",
                None,
                &event,
                &1u32.to_le_bytes(),
                true,
                after,
            )
            .unwrap();
            f.dispatch();
            let s = f.follow(STATUS);
            assert_eq!((s.position, s.call), (after + 1, fact.call_id));
            assert_ne!(s.call, 0);
            assert_eq!((s.facts as u64, s.total, s.fresh), (after + 1, total, 15));
            assert_eq!(
                (s.entries, s.exits, s.transition),
                (entries, exits, transition)
            );
        }
        assert_eq!(metrics().wakes - before.wakes, 8);
        assert_eq!(metrics().empty, before.empty);
        f.quiet();
        assert_eq!(f.follow(STOP_EVENTS).drops, 1);
        assert_eq!(f.write(9), 24);
        f.dispatch();
        let s = f.follow(STOP_WATCH);
        assert_eq!((s.facts, s.entries, s.drops), (4, 2, 2));
        let late = f.follow(WATCH);
        assert_eq!((late.initial, late.position, late.entries), (24, 5, 2));
        f.write(1);
        f.dispatch();
        assert_eq!(f.follow(STOP_WATCH).entries, 2);
        f.follow(OTHER_BIN);
        f.write(1);
        f.quiet();
        assert_eq!(f.follow(STOP_EVENTS).facts, 4);
        f.write(1);
        f.quiet();
    }
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn cancellation_removes_a_wait_even_inside_the_ready_batch() {
    let f = model(true, false);
    f.follow(CANCEL_IN_FLIGHT);
    f.follow(WATCH);
    f.write(24);
    let before = metrics();
    f.dispatch();
    let s = f.follow(STATUS);
    assert_eq!((s.facts, s.entries, s.drops), (1, 0, 1));
    assert_eq!(metrics().wakes - before.wakes, 1);
    assert_eq!(metrics().local_reentries - before.local_reentries, 1);
    f.write(10);
    // One queued notification predates cancellation and a new subscription.
    assert_eq!(f.follow(STOP_EVENTS).drops, 2);
    assert_eq!(f.follow(EVENTS).position, 2);
    let before = metrics();
    f.session.refresh_world(false);
    assert_eq!(metrics().continuations, before.continuations);
    assert_eq!(f.follow(STATUS).facts, 1);
    f.write(5);
    f.dispatch();
    let s = f.follow(STOP_EVENTS);
    assert_eq!((s.facts, s.total, s.position), (2, 29, 3));
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn event_only_import_allows_facts_but_cannot_invoke_the_linked_query() {
    let f = model(true, true);
    let peer = f.operation("sample/b/follow");
    assert_eq!(f.command(&peer, WATCH), Err(Error::Unavailable));
    f.peer(EVENTS);
    f.follow(WATCH);
    f.write(20);
    f.dispatch();
    assert_eq!(f.peer(STOP_EVENTS).facts, 1);
    assert_eq!(f.follow(STOP_WATCH).entries, 1);
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn other_keys_share_history_but_only_a_matching_write_crosses_the_inclusive_threshold() {
    let f = model(true, true);
    f.peer(OTHER_BIN);
    f.follow(WATCH);
    f.write(20);
    f.dispatch();
    assert_eq!(f.follow(STATUS).entries, 1);
    f.write(-5);
    f.dispatch();
    assert_eq!(f.follow(STATUS).exits, 1);
    for _ in 2..64 {
        f.write(1);
        f.dispatch();
    }
    let s = f.peer(STATUS);
    assert_eq!((s.facts, s.error, s.drops), (0, 0, 0));
    f.write(1);
    f.dispatch();
    let s = f.peer(STATUS);
    assert_eq!((s.facts, s.error, s.drops), (0, Error::Changed as u8, 1));
    assert_eq!(f.follow(STOP_WATCH).entries, 2);
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn overflow_ends_both_waits_and_reopening_starts_from_a_new_snapshot() {
    let f = model(true, false);
    f.follow(EVENTS);
    f.follow(WATCH);
    for _ in 0..65 {
        f.write(1);
    }
    f.dispatch();
    let s = f.follow(STATUS);
    assert_eq!(
        (s.error, s.drops, s.facts, s.entries),
        (Error::Changed as u8, 2, 0, 0)
    );
    f.quiet();
    let s = f.follow(WATCH);
    assert_eq!((s.initial, s.position, s.entries), (65, 65, 0));
    f.write(-60);
    f.dispatch();
    let s = f.follow(STOP_WATCH);
    assert_eq!((s.exits, s.transition), (1, 5));
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn world_retirement_and_shutdown_discard_pending_work() -> io::Result<()> {
    let f = model(true, false);
    let old = f.operation(follow::OPERATION);
    f.follow(EVENTS);
    f.write(12);
    let before = metrics();
    f.session.leave(1)?;
    f.session.enter(2, Role::Host, None, vec![])?;
    f.session.refresh_world(false);
    assert_eq!(metrics().continuations, before.continuations);
    assert_eq!(f.command(&old, STATUS), Err(Error::Stale));
    let s = f.follow(WATCH);
    assert_eq!((s.facts, s.initial, s.position), (0, 0, 0));
    f.write(24);
    f.dispatch();
    let s = f.follow(STATUS);
    assert_eq!((s.entries, s.facts), (1, 0));
    f.write(1);
    let before = metrics();
    f.session.shutdown();
    f.session.refresh_world(false);
    assert_eq!(metrics().continuations, before.continuations);
    assert!(!f.first.active.load(Ordering::Acquire));
    assert!(!f.session.waits.ready());
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn replacement_validates_before_commit_and_never_adopts_old_notifications() -> io::Result<()> {
    let f = model(true, false);
    // This session has only entered its first world (publication epoch 1).
    let candidate = |ctx: &'static Context, bytes: &[u8]| {
        staged_guest(ctx, Guest::load(bytes, &ctx.contracts).unwrap(), 1)
    };
    let old = f.operation(follow::OPERATION);
    f.follow(EVENTS);
    f.write(12);
    let active = f.first.guest.lock().unwrap();
    assert!(f.session.reload(candidate(f.first, &READER)).is_err());
    drop(active);
    f.dispatch();
    assert_eq!(f.follow(STATUS).facts, 1);
    f.write(12);
    f.session.reload(candidate(f.first, &READER))?;
    let before = metrics();
    f.session.refresh_world(false);
    assert_eq!(metrics().continuations, before.continuations);
    assert_eq!(f.command(&old, STATUS), Err(Error::Stale));
    let s = f.follow(WATCH);
    assert_eq!((s.facts, s.initial, s.position), (0, 24, 2));
    // A row is ready, but the store is busy. The old source disappears
    // before entry. Never turn the saved notification into a late exit.
    let busy = f.first.guest.lock().unwrap();
    f.write(-5);
    f.dispatch();
    drop(busy);
    f.session.reload(candidate(f.provider, &OWNER))?;
    f.dispatch();
    let terminal = f.follow(STATUS);
    assert_eq!((terminal.error, terminal.drops), (Error::Stale as u8, 1));
    assert_eq!(terminal.exits, 0);
    let fresh = f.follow(WATCH);
    assert_ne!(fresh.token, s.token);
    assert_eq!((fresh.initial, fresh.position), (0, 0));
    f.write(24);
    f.dispatch();
    assert_eq!(f.follow(STOP_WATCH).entries, 1);
    f.quiet();
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn faults_during_delivery_retire_only_the_faulty_consumer() {
    use wasmi::TrapCode::*;
    for (mode, expected) in [
        (TRAP, UnreachableCodeReached),
        (FUEL, OutOfFuel),
        (MEMORY, GrowthOperationLimited),
        (WRITE_THEN_TRAP, UnreachableCodeReached),
    ] {
        let f = model(true, true);
        let old = f.operation(follow::OPERATION);
        f.follow(mode);
        f.follow(WATCH);
        f.peer(EVENTS);
        assert_eq!(f.write(12), 12);
        let before = metrics();
        f.dispatch();
        assert_eq!(
            metrics().unknown - before.unknown,
            u64::from(mode == WRITE_THEN_TRAP)
        );
        assert_eq!(metrics().last_trap, Some(expected));
        assert_eq!(f.command(&old, STATUS), Err(Error::Stale));
        assert_eq!(f.peer(STATUS).facts, 1);
        let quantity = if mode == WRITE_THEN_TRAP {
            // The committed peer action survives, with exactly one new row.
            f.dispatch();
            assert_eq!(f.peer(STATUS).facts, 2);
            19
        } else {
            12
        };
        assert_eq!(supply(&f, &f.operation(stock::OPERATION), 1), Ok(quantity));
        assert_eq!(f.write(12), quantity + 12);
        f.dispatch();
        assert_eq!(f.peer(STOP_EVENTS).total, quantity + 12);
        f.quiet();
    }
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn saturated_consumer_leaves_capacity_for_a_second_package() {
    let f = model(true, true);
    let op = f.operation(follow::OPERATION);
    for _ in 0..32 {
        f.command(&op, EVENTS).unwrap();
    }
    assert_eq!(f.command(&op, EVENTS), Err(Error::Capacity));
    f.peer(EVENTS);
    f.write(12);
    f.dispatch();
    assert_eq!(f.follow(STATUS).facts, 32);
    assert_eq!(f.peer(STATUS).facts, 1);
    // Rearming uses each wait's own slot even at the package limit.
    f.write(12);
    f.dispatch();
    assert_eq!(f.follow(STATUS).facts, 64);
    assert_eq!(f.peer(STOP_EVENTS).facts, 2);
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn a_save_or_busy_guest_defers_the_notification_without_replaying_it() -> io::Result<()> {
    let f = model(true, false);
    f.follow(EVENTS);
    f.write(12);
    f.session.prepare_save(1, 1)?;
    let before = metrics();
    f.dispatch();
    assert!(f.session.waits.ready());
    f.session.finish_save(1, 1, true)?;
    assert_eq!(metrics().continuations, before.continuations);
    f.dispatch();
    assert_eq!(f.follow(STATUS).facts, 1);
    f.write(12);
    let busy = f.first.guest.lock().unwrap();
    let before = metrics();
    f.dispatch();
    assert_eq!(metrics().continuations, before.continuations);
    drop(busy);
    f.dispatch();
    assert_eq!(f.follow(STOP_EVENTS).facts, 2);
    f.quiet();
    Ok(())
}

thread_local! {
    static HELD: RefCell<Option<std::sync::MutexGuard<'static, Option<Guest>>>> =
        const { RefCell::new(None) };
}

pub(super) fn hold_caller(ctx: &'static Context) {
    assert!(HELD.replace(Some(ctx.guest.try_lock().unwrap())).is_none());
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn interrupted_start_drops_the_unparked_future_on_the_next_call() {
    let f = model(false, false);
    let op = f.operation(follow::OPERATION);
    // Interrupt more starts than the package could park. Each write
    // commits, but no start receipt reaches the caller and no wait exists.
    for i in 1..=33 {
        INTERRUPT.set(Interruption::HoldCaller);
        let result = f.command(&op, BEFORE_PARK);
        drop(HELD.take().unwrap());
        INTERRUPT.set(Interruption::None);
        assert_eq!(result, Err(Error::OutcomeUnknown));
        assert_eq!(STOCKED.get(), 7 * i);
        f.quiet();
        let s = f.follow(STATUS);
        assert_eq!((s.drops, s.facts), (i as u32, 0));
    }
    // The next real listener starts at the committed tail and stays
    // parked across other calls until explicitly cancelled.
    assert_eq!(f.follow(EVENTS).position, 33);
    assert_eq!(f.follow(STATUS).drops, 33);
    assert_eq!(f.write(1), 232);
    f.dispatch();
    let s = f.follow(STOP_EVENTS);
    assert_eq!((s.drops, s.facts, s.total), (34, 1, 1));
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn interrupted_recovery_after_a_rejected_first_wait_has_no_parked_task() {
    let f = model(false, false);
    for _ in 0..32 {
        f.follow(EVENTS);
    }
    // The 33rd listener handles Capacity with a peer call. A busy store
    // loses that reply. Only the original 32 listeners own Host slots.
    INTERRUPT.set(Interruption::HoldCaller);
    let before = metrics();
    let result = f.command(&f.operation(follow::OPERATION), AFTER_REJECTION);
    drop(HELD.take().unwrap());
    INTERRUPT.set(Interruption::None);
    assert_eq!(result, Err(Error::OutcomeUnknown));
    assert_eq!(metrics().local_reentries - before.local_reentries, 1);
    assert_eq!(STOCKED.get(), 7);
    assert_eq!(f.follow(STATUS).drops, 1);
    f.dispatch();
    let s = f.follow(STATUS);
    assert_eq!((s.drops, s.facts, s.total), (1, 32, 224));
    assert_eq!(metrics().wakes - before.wakes, 32);
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn blocked_reentry_keeps_the_peer_receipt_without_resubmitting_the_write() {
    let f = model(false, false);
    f.follow(WRITE_ONCE);
    f.write(12);
    INTERRUPT.set(Interruption::HoldCaller);
    let before = metrics();
    f.dispatch();
    assert_eq!(STOCKED.get(), 19);
    assert_eq!(metrics().wakes - before.wakes, 1);
    let paused = metrics();
    f.dispatch();
    assert_eq!(metrics(), paused);
    drop(HELD.take().unwrap());
    INTERRUPT.set(Interruption::None);
    // Unlike an interrupted start, this task already belongs to a Host
    // wait. An unrelated valid call must not discard its pending reply.
    let pending = f.follow(STATUS);
    assert_eq!((pending.facts, pending.fresh, pending.drops), (1, 0, 0));
    f.dispatch();
    let resumed = f.follow(STATUS);
    assert_eq!((resumed.facts, resumed.fresh), (1, 19));
    f.dispatch();
    let s = f.follow(STOP_EVENTS);
    assert_eq!((s.facts, s.total, s.position), (2, 19, 2));
    assert_eq!(STOCKED.get(), 19);
    assert_eq!(metrics().unknown, before.unknown);
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn a_write_between_open_and_park_is_ready_but_a_superseded_cursor_is_rejected() {
    let f = model(true, false);
    let op = f.operation(follow::OPERATION);
    assert_eq!(f.command(&op, ANOTHER_KEY), Err(Error::Invalid));
    f.quiet();
    // The newer cursor supersedes the original position. The intervening
    // write is committed, even though the command failed before parking.
    assert_eq!(f.command(&op, OLD_POSITION), Err(Error::OutcomeUnknown));
    f.quiet();
    assert_eq!(supply(&f, &f.operation(stock::OPERATION), 1), Ok(7));
    let start = f.follow(BEFORE_PARK);
    assert_eq!((start.position, start.facts), (1, 0));
    f.dispatch();
    let s = f.follow(STOP_EVENTS);
    assert_eq!((s.facts, s.total, s.position), (1, 7, 2));
    f.quiet();
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn a_transform_decision_cannot_suspend_for_a_stream() {
    let f = model(true, false);
    f.follow(EVENTS);
    let before = metrics();
    assert_eq!(
        supply(&f, &f.operation(supply::OPERATION), -4),
        Err(Error::Invalid)
    );
    assert_eq!(metrics().continuations, before.continuations);
    f.dispatch();
    let s = f.follow(STATUS);
    assert_eq!((s.error, s.drops, s.facts), (Error::Stale as u8, 1, 0));
    f.quiet();
}

#[test]
#[ignore = "release timing, requires rustc with wasm32-unknown-unknown"]
fn stream_cost() {
    use std::{hint::black_box, time::Instant};

    const WARM: usize = 64;
    const WRITES: usize = 1024;
    const GAPS: usize = 100;
    const CHANGES: usize = WRITES + WARM;

    // Arrange and inspect outside each timed interval. Keep only scalar
    // samples until a whole series has finished.
    fn series(
        label: &str,
        n: usize,
        (wakes, calls): (u64, u64),
        prepare: impl Fn(usize),
        run: impl Fn(),
    ) {
        let mut samples = Vec::with_capacity(n);
        let mut totals = crate::player::wasm::Metrics::default();
        for i in 0..WARM + n {
            prepare(i);
            let before = metrics();
            let start = Instant::now();
            run();
            let ns = start.elapsed().as_nanos();
            let after = metrics();
            assert_eq!(after.wakes - before.wakes, wakes);
            assert_eq!(after.continuations - before.continuations, calls);
            assert_eq!(after.empty, before.empty);
            assert!(after.memory <= gatekit_packages::WASM_MEMORY_BYTES);
            if i >= WARM {
                samples.push(ns);
                totals.wakes += after.wakes - before.wakes;
                totals.continuations += after.continuations - before.continuations;
                totals.empty += after.empty - before.empty;
                totals.fuel += after.fuel - before.fuel;
                totals.memory = after.memory;
            }
        }
        samples.sort_unstable();
        println!(
            "{label} n={n} p50_ns={} p95_ns={} max_ns={} wakes={} continuations={} empty={} fuel={} peak_linear_bytes={}",
            samples[n / 2 - 1],
            samples[(95 * n).div_ceil(100) - 1],
            samples[n - 1],
            totals.wakes,
            totals.continuations,
            totals.empty,
            totals.fuel,
            totals.memory
        );
    }

    let f = model(true, false);
    let op = f.operation(supply::OPERATION);
    let boundary = || black_box(f.session).refresh_world(false);
    // A single idle boundary can be shorter than the clock resolution.
    let idle = || {
        for _ in 0..100 {
            boundary();
        }
    };
    let append = |i: usize| {
        let delta = if i.is_multiple_of(2) { 24 } else { -24 };
        black_box(supply(&f, &op, delta)).unwrap();
    };
    let write = || {
        black_box(supply(&f, &op, 1)).unwrap();
        boundary();
    };
    series("idle100_none", 1000, (0, 0), |_| (), idle);
    series("write_none", WRITES, (0, 0), |_| (), write);
    assert_eq!(f.write(-(CHANGES as i32)), 0);
    f.follow(EVENTS);
    f.follow(WATCH);
    series("idle100_pair", 1000, (0, 0), |_| (), idle);
    series("deliver_pair", WRITES, (2, 2), append, boundary);
    series(
        "backlog64_pair",
        WRITES,
        (2, 2),
        |i| {
            if i.is_multiple_of(64) {
                for j in 0..64 {
                    append(j);
                }
            }
        },
        boundary,
    );
    let s = f.follow(STATUS);
    let expected = CHANGES as u32;
    assert_eq!(
        (s.facts, s.entries, s.exits),
        (2 * expected, expected, expected)
    );
    series("write_pair", WRITES, (2, 2), |_| (), write);
    f.follow(STOP_EVENTS);
    f.follow(QUERY);
    // The event listener also resolves and invokes a fresh peer Query.
    series("deliver_pair_query", WRITES, (2, 4), append, boundary);
    assert_eq!(f.follow(STOP_EVENTS).fresh, CHANGES as i32);
    f.follow(STOP_WATCH);
    series("idle100_cancelled", 1000, (0, 0), |_| (), idle);
    series("write_cancelled", WRITES, (0, 0), |_| (), write);
    series(
        "gap65_pair",
        GAPS,
        (2, 2),
        |_| {
            f.follow(EVENTS);
            f.follow(WATCH);
            for i in 0..65 {
                append(i);
            }
        },
        boundary,
    );
    let s = f.follow(STATUS);
    assert_eq!(s.error, Error::Changed as u8);
    assert_eq!(s.drops as usize, 3 + 2 * (GAPS + WARM));
    f.quiet();
}
