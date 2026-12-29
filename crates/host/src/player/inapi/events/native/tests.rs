use super::super::{Change, Stream};
use super::*;
use sdk::inapi::{HealthEvent, HitPoints};
use std::{sync::Barrier, thread};

const A: &str = "sample/a";
const B: &str = "sample/b";

fn reader(stream: &mut Stream<u32>, owner: &str) -> ReactionCursor {
    ReactionCursor {
        world: 7,
        session: 13,
        id: stream.register(owner, 7, 13).unwrap(),
        position: stream.position,
    }
}

fn register(
    queue: &Delivery,
    stream: &mut Stream<u32>,
    owner: &str,
    cursor: ReactionCursor,
    token: u64,
) -> Result<bool, Error> {
    queue.register(owner, 2, request(cursor, token), |signal| {
        stream.arm(owner, cursor, signal)
    })
}

fn request(cursor: ReactionCursor, token: u64) -> Request {
    Request {
        cursor,
        key: sdk::INAPI_HEALTH_NEXT,
        token,
    }
}

fn same(_: u32, _: u32) -> bool {
    true
}

#[test]
fn publication_between_empty_read_and_arm_is_already_ready() {
    let queue = Delivery::default();
    let mut stream = Stream::default();
    stream.publish(Ok(None), same);
    let cursor = reader(&mut stream, A);
    assert!(matches!(
        stream.read(A, cursor.id, cursor.position),
        Ok(None)
    ));
    stream.publish(Ok(Some(1)), same);
    assert_eq!(register(&queue, &mut stream, A, cursor, 14), Ok(true));
    assert!(!queue.ready());
    assert!(queue.take(Some(7)).is_empty());
    assert!(matches!(
        stream.read(A, cursor.id, 0),
        Ok(Some((1, Change::Appeared(1))))
    ));
}

#[test]
fn two_waiters_receive_one_wake_each_and_can_read_every_buffered_position() {
    let queue = Delivery::default();
    let mut stream = Stream::default();
    stream.publish(Ok(None), same);
    let a = reader(&mut stream, A);
    let b = reader(&mut stream, B);
    assert_eq!(register(&queue, &mut stream, A, a, 1), Ok(false));
    assert_eq!(register(&queue, &mut stream, B, b, 1), Ok(false));
    assert_eq!(register(&queue, &mut stream, A, a, 1), Err(Error::Conflict));
    assert_eq!(register(&queue, &mut stream, A, b, 9), Err(Error::Stale));
    assert_eq!(
        register(
            &queue,
            &mut stream,
            A,
            ReactionCursor { position: 1, ..a },
            9
        ),
        Err(Error::Invalid)
    );
    assert!(!queue.ready());
    assert_eq!(stream.publish(Ok(None), same), 0);
    assert!(!queue.ready());
    for n in 1..=3 {
        assert_eq!(stream.publish(Ok(Some(n)), same), 1);
    }
    assert!(queue.ready());
    let batch = queue.take(None);
    assert_eq!(batch.len(), 2);
    assert!(!queue.ready());
    for (notice, (owner, cursor)) in batch.iter().zip([(A, a), (B, b)]) {
        assert_eq!(
            (
                &*notice.owner,
                notice.request.cursor.world,
                notice.revision,
                notice.request.token
            ),
            (owner, 7, 2, 1)
        );
        assert!(matches!(
            stream.read(owner, cursor.id, 0),
            Ok(Some((1, Change::Appeared(1))))
        ));
        assert!(matches!(
            stream.read(owner, cursor.id, 1),
            Ok(Some((2, Change::Changed(2))))
        ));
        assert!(matches!(
            stream.read(owner, cursor.id, 2),
            Ok(Some((3, Change::Changed(3))))
        ));
    }
    assert!(queue.take(None).is_empty());
}

#[test]
fn disarm_revoke_retire_and_late_cancel_do_not_steal_another_wake() {
    let queue = Delivery::default();
    let mut stream = Stream::default();
    let a = reader(&mut stream, A);
    let b = reader(&mut stream, B);
    assert_eq!(register(&queue, &mut stream, A, a, 1), Ok(false));
    queue.cancel(A, request(a, 1)).unwrap();
    assert!(queue.take(None).is_empty());
    assert_eq!(register(&queue, &mut stream, A, a, 2), Ok(false));
    assert_eq!(register(&queue, &mut stream, B, b, 3), Ok(false));
    queue.cancel(A, request(a, 1)).unwrap();
    queue.cancel(B, request(a, 2)).unwrap();
    queue.cancel(A, request(b, 2)).unwrap();
    stream.disconnect(A);
    let first = queue.take(None);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].request.token, 2);
    assert!(matches!(stream.read(A, a.id, 0), Err(Error::Stale)));
    stream.retire(7);
    let second = queue.take(None);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].request.token, 3);
    assert!(matches!(stream.read(B, b.id, 0), Err(Error::Stale)));
    assert!(queue.take(Some(7)).is_empty());
}

#[test]
fn concurrent_registration_and_publication_never_lose_the_new_value() {
    let queue = Delivery::default();
    let mut journal = Stream::default();
    journal.publish(Ok(None), same);
    let cursor = reader(&mut journal, A);
    let journal = Mutex::new(journal);
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        let publisher = scope.spawn(|| {
            barrier.wait();
            journal.lock().unwrap().publish(Ok(Some(12)), same)
        });
        barrier.wait();
        let ready = register(&queue, &mut journal.lock().unwrap(), A, cursor, 1).unwrap();
        assert_eq!(publisher.join().unwrap(), 1);
        assert_eq!(queue.take(None).len(), usize::from(!ready));
        assert!(matches!(
            journal.lock().unwrap().read(A, cursor.id, 0),
            Ok(Some((1, Change::Appeared(12))))
        ));
    });
}

#[test]
fn capacity_and_forced_world_exit_do_not_depend_on_an_available_source_lock() {
    let queue = Delivery::default();
    let cursor = reader(&mut Stream::default(), A);
    for i in 1..=LIMIT {
        assert_eq!(
            queue.register(A, 2, request(cursor, i as u64), |_| Ok(false)),
            Ok(false)
        );
    }
    assert_eq!(
        queue.register(A, 2, request(cursor, 991), |_| panic!()),
        Err(Error::Capacity)
    );
    assert!(queue.take(Some(6)).is_empty());
    assert_eq!(queue.take(Some(7)).len(), LIMIT);
    assert_eq!(
        queue.register(
            A,
            2,
            request(ReactionCursor { world: 8, ..cursor }, 1),
            |_| Ok(false)
        ),
        Ok(false)
    );
}

#[test]
fn invalid_binary_wait_requests_fail_before_access_to_a_world() {
    let mut input = [0; 44];
    for n in 0..=44 {
        assert_eq!(arm(A, &input[..n]), Some(vec![Error::Invalid as u8, 0]));
    }
    input[4..12].copy_from_slice(&1_u64.to_le_bytes());
    let mut stream = Stream::default();
    reader(&mut stream, A).encode(&mut input[12..]).unwrap();
    assert_eq!(disarm(A, &input), Some(vec![Error::Invalid as u8, 0]));
    input[..4].copy_from_slice(&sdk::INAPI_COMBAT_NEXT.to_le_bytes());
    input[4..12].fill(0);
    assert_eq!(arm(A, &input), Some(vec![Error::Invalid as u8, 0]));
}

#[test]
fn a_concurrent_health_snapshot_includes_or_precedes_damage_exactly_once() {
    let initial = HitPoints {
        current: 15,
        maximum: 20,
    };
    let damaged = HitPoints {
        current: 10,
        ..initial
    };
    let mut stream = Stream::default();
    stream.sample(Ok(Some(initial)));
    let mut serial = 0;
    let a = stream.watch(A, 7, 13, &mut serial).unwrap();
    let journal = Mutex::new(stream);
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        let publisher = scope.spawn(|| {
            barrier.wait();
            journal.lock().unwrap().sample(Ok(Some(damaged)))
        });
        barrier.wait();
        let b = journal
            .lock()
            .unwrap()
            .watch(B, 7, 13, &mut serial)
            .unwrap();
        assert_eq!(publisher.join().unwrap(), 1);
        let stream = journal.lock().unwrap();
        let damage = stream.change(A, a.cursor).unwrap().unwrap();
        assert_eq!(damage.event, HealthEvent::Changed(damaged));
        let next = stream.change(B, b.cursor).unwrap();
        if b.cursor.position == a.cursor.position {
            assert_eq!(b.event, HealthEvent::Snapshot(initial));
            assert_eq!(next.unwrap().event, damage.event);
        } else {
            assert_eq!(b.cursor.position, damage.cursor.position);
            assert_eq!(b.event, HealthEvent::Snapshot(damaged));
            assert_eq!(next, None);
        }
    });
}

#[test]
fn health_overflow_wakes_once_then_reports_the_gap_and_new_baseline() {
    let queue = Delivery::default();
    let mut stream = Stream::default();
    let hp = HitPoints {
        current: 100,
        maximum: 100,
    };
    stream.sample(Ok(Some(hp)));
    let mut serial = 0;
    let a = stream.watch(A, 7, 13, &mut serial).unwrap().cursor;
    let b = stream.watch(B, 7, 13, &mut serial).unwrap().cursor;
    let inspector = Arc::<AtomicBool>::default();
    let wake = gatekit_session::inspector::Wake::new().unwrap();
    assert_eq!(
        stream.arm(B, b, Signal::Inspector(wake, inspector.clone())),
        Ok(false)
    );
    assert_eq!(
        queue.register(A, 2, request(a, 16), |signal| stream.arm(A, a, signal)),
        Ok(false)
    );
    for current in 1..=super::super::HISTORY {
        stream.sample(Ok(Some(HitPoints {
            current: current as i32,
            ..hp
        })));
    }
    stream.sample(Err(Error::Unavailable));
    assert!(inspector.load(Acquire));
    assert_eq!(queue.take(None).len(), 1);
    let gap = stream.change(A, a).unwrap().unwrap();
    assert_eq!(gap.event, HealthEvent::Gap(Err(Error::Unavailable)));
    assert_eq!(stream.change(B, b).unwrap().unwrap().event, gap.event);
    assert_eq!(
        queue.register(A, 2, request(gap.cursor, 17), |signal| stream
            .arm(A, gap.cursor, signal)),
        Ok(false)
    );
    stream.sample(Ok(Some(hp)));
    assert_eq!(queue.take(None)[0].request.token, 17);
    let restored = stream.change(A, gap.cursor).unwrap().unwrap();
    assert_eq!(restored.event, HealthEvent::Gap(Ok(Some(hp))));
    assert_eq!(stream.change(A, restored.cursor), Ok(None));
}

#[test]
fn a_worker_can_cancel_even_when_the_owner_is_still_registering() {
    let queue = Delivery::default();
    let mut stream = Stream::default();
    let a = reader(&mut stream, A);
    let key = request(a, 7);
    assert_eq!(
        queue.register(A, 2, key, |signal| {
            thread::scope(|scope| scope.spawn(|| queue.cancel(A, key)).join().unwrap()).unwrap();
            stream.arm(A, a, signal)
        }),
        Ok(false)
    );
    assert!(queue.take(None).is_empty());
    stream.publish(Ok(Some(11)), same);
    assert!(!queue.ready());
    assert!(stream.read(A, a.id, 0).unwrap().is_some());
}
