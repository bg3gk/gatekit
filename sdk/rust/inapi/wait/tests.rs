use super::*;
use crate::{
    INAPI_COMBAT_INITIAL, INAPI_COMBAT_NEXT, INAPI_EXTENSION_NEXT, INAPI_HEALTH_NEXT,
    INAPI_SPATIAL_NEXT,
};
use std::{
    cell::Cell,
    pin::{Pin, pin},
    task::{Context, Wake},
};

const CURSOR: ReactionCursor = ReactionCursor {
    world: 41,
    session: 1 << 60,
    id: u64::MAX,
    position: 93,
};

fn cursor(key: u32) -> ReactionCursor {
    if matches!(key, INAPI_COMBAT_INITIAL | crate::INAPI_STATUS_REPLY) {
        ReactionCursor {
            position: 0,
            ..CURSOR
        }
    } else {
        CURSOR
    }
}

#[derive(Default)]
struct Counter(AtomicU64);
impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Relaxed);
    }
}

fn poll<F: Future>(future: Pin<&mut F>, counter: &Arc<Counter>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(&Waker::from(counter.clone())))
}

fn signal(world: u64, token: u64) {
    let event = Event {
        size: size_of::<Event>() as u32,
        kind: INAPI_WAKE,
        generation: world,
        value: token,
    };
    unsafe { wake(&event) }
}

#[derive(Default)]
struct Driver {
    token: Cell<u64>,
    arms: Cell<usize>,
    disarms: Cell<usize>,
}

impl Driver {
    fn wait(&self, key: u32) -> impl Future<Output = Result<(), Error>> + '_ {
        receive(key, cursor(key), move |op, bytes| {
            assert_eq!(bytes.len(), 44);
            assert_eq!(&bytes[..4], key.to_le_bytes());
            assert_eq!(ReactionCursor::decode(&bytes[12..]), Some(cursor(key)));
            let token = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
            assert_ne!(token, 0);
            match op {
                INAPI_ARM => {
                    self.arms.set(self.arms.get() + 1);
                    self.token.set(token);
                }
                INAPI_DISARM => {
                    assert_eq!(token, self.token.get());
                    self.disarms.set(self.disarms.get() + 1);
                }
                _ => panic!("unexpected operation"),
            }
            Ok([0, 0])
        })
    }
}

#[test]
fn replacing_the_waker_does_not_poll_host_or_reregister() {
    let a = Driver::default();
    let b = Driver::default();
    let mut fa = pin!(a.wait(INAPI_HEALTH_NEXT));
    let mut fb = pin!(b.wait(INAPI_COMBAT_NEXT));
    let old = Arc::<Counter>::default();
    let latest = Arc::<Counter>::default();
    assert!(poll(fa.as_mut(), &old).is_pending());
    assert!(poll(fb.as_mut(), &old).is_pending());
    assert!(poll(fa.as_mut(), &latest).is_pending());
    assert_eq!((a.arms.get(), b.arms.get()), (1, 1));
    assert_ne!(a.token.get(), b.token.get());
    signal(CURSOR.world + 1, a.token.get());
    assert_eq!(latest.0.load(Relaxed), 0);
    signal(CURSOR.world, a.token.get());
    assert_eq!(latest.0.load(Relaxed), 1);
    assert_eq!(old.0.load(Relaxed), 0);
    assert_eq!(poll(fa.as_mut(), &latest), Poll::Ready(Ok(())));
    signal(CURSOR.world, b.token.get());
    assert_eq!(old.0.load(Relaxed), 1);
    assert_eq!(poll(fb.as_mut(), &old), Poll::Ready(Ok(())));
    assert_eq!((a.disarms.get(), b.disarms.get()), (0, 0));
}

#[test]
fn a_cancelled_future_cannot_wake_its_successor() {
    for key in [
        INAPI_HEALTH_NEXT,
        INAPI_SPATIAL_NEXT,
        crate::INAPI_COWER_NEXT,
        crate::INAPI_STORY_FLAG_NEXT,
        crate::INAPI_ATTACK_NEXT,
        crate::INAPI_PARTY_NEXT,
        crate::INAPI_ZONE_NEXT,
        crate::INAPI_STATUS_CHANGE_NEXT,
        crate::INAPI_STATUS_REPLY,
        INAPI_EXTENSION_NEXT,
        INAPI_COMBAT_INITIAL,
    ] {
        check_cancellation(key);
    }
}

fn check_cancellation(key: u32) {
    let driver = Driver::default();
    let count = Arc::<Counter>::default();
    let mut old = Box::pin(driver.wait(key));
    assert!(poll(old.as_mut(), &count).is_pending());
    let cancelled = driver.token.get();
    drop(old);
    assert_eq!(driver.disarms.get(), 1);
    assert_eq!(Arc::strong_count(&count), 1);
    let mut next = pin!(driver.wait(key));
    assert!(poll(next.as_mut(), &count).is_pending());
    assert_ne!(driver.token.get(), cancelled);
    signal(CURSOR.world, cancelled);
    assert_eq!(count.0.load(Relaxed), 0);
    signal(CURSOR.world, driver.token.get());
    assert_eq!(count.0.load(Relaxed), 1);
    assert_eq!(poll(next.as_mut(), &count), Poll::Ready(Ok(())));
}

#[test]
fn immediate_readiness_and_early_notifications_need_no_second_poll() {
    for key in [
        INAPI_HEALTH_NEXT,
        INAPI_SPATIAL_NEXT,
        crate::INAPI_COWER_NEXT,
        crate::INAPI_STORY_FLAG_NEXT,
        crate::INAPI_ATTACK_NEXT,
        crate::INAPI_PARTY_NEXT,
        crate::INAPI_ZONE_NEXT,
        crate::INAPI_STATUS_CHANGE_NEXT,
        crate::INAPI_STATUS_REPLY,
        INAPI_EXTENSION_NEXT,
        INAPI_COMBAT_INITIAL,
    ] {
        check_early_notification(key);
    }
}

fn check_early_notification(key: u32) {
    for ready in [false, true] {
        let mut wait = pin!(receive(key, cursor(key), |op, bytes| {
            assert_eq!(op, INAPI_ARM);
            assert_eq!(&bytes[..4], key.to_le_bytes());
            if !ready {
                signal(
                    CURSOR.world,
                    u64::from_le_bytes(bytes[4..12].try_into().unwrap()),
                );
            }
            Ok([0, u8::from(ready)])
        }));
        assert_eq!(poll(wait.as_mut(), &Arc::default()), Poll::Ready(Ok(())));
    }
}

#[test]
fn errors_and_unknown_arm_results_are_never_readiness() {
    for (response, error) in [
        ([0, 2], Error::Unavailable),
        ([255, 0], Error::Unavailable),
        ([Error::Stale as u8, 0], Error::Stale),
        ([Error::Busy as u8, 1], Error::Unavailable),
    ] {
        let disarmed = Cell::new(false);
        let mut wait = pin!(receive(INAPI_COMBAT_NEXT, CURSOR, |op, _| {
            disarmed.set(op == INAPI_DISARM);
            Ok(response)
        }));
        assert_eq!(
            poll(wait.as_mut(), &Arc::default()),
            Poll::Ready(Err(error))
        );
        assert_eq!(disarmed.get(), response != [Error::Stale as u8, 0]);
    }
}

#[test]
fn slot_is_reusable_before_dispatching_the_waker() {
    struct Reentrant {
        token: u64,
        released: AtomicBool,
    }
    impl Wake for Reentrant {
        fn wake(self: Arc<Self>) {
            self.released.store(
                !SLOTS
                    .iter()
                    .any(|slot| slot.token.load(Acquire) == self.token),
                Release,
            );
        }
    }
    let first = Notice::subscribe(CURSOR.world).unwrap();
    let check = Arc::new(Reentrant {
        token: first.token,
        released: false.into(),
    });
    assert!(first.poll(&Waker::from(check.clone())).is_pending());
    signal(CURSOR.world, first.token);
    assert!(check.released.load(Acquire));
    let second = Notice::subscribe(CURSOR.world).unwrap();
    drop(first);
    assert_eq!(second.slot.token.load(Acquire), second.token);
    signal(CURSOR.world, second.token);
    assert!(second.fired.load(Acquire));
}
