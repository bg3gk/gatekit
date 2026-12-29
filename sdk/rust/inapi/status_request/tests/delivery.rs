//! Exercise the native future through its actual read and wake callbacks.
use super::*;
use crate::{Api, Callback, Event, INAPI_ARM, INAPI_DISARM, INAPI_WAKE, UNAVAILABLE};
use std::{
    cell::RefCell,
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    task::{Context, Poll, Wake, Waker},
};

#[derive(Default)]
struct Host {
    arm: [u8; 2],
    reply: Vec<u8>,
    callback: Option<Callback>,
    token: u64,
    calls: Vec<u32>,
}

// Each test drives all callbacks synchronously on its own thread.
thread_local! {
    static HOST: RefCell<Host> = RefCell::default();
}

impl Host {
    fn read(&mut self, key: u32, input: &[u8]) -> Option<Vec<u8>> {
        self.calls.push(key);
        match key {
            INAPI_STATUS_REQUEST => Some(encode(Ok(TICKET))),
            INAPI_ARM | INAPI_DISARM => {
                let cursor = ReactionCursor::decode(input.get(12..)?)?;
                if input[..4] != INAPI_STATUS_REPLY.to_le_bytes()
                    || cursor.subscription() != TICKET
                    || cursor.position != 0
                {
                    return None;
                }
                self.token = u64::from_le_bytes(input[4..12].try_into().ok()?);
                Some(self.arm.to_vec())
            }
            INAPI_STATUS_REPLY if ReactionSubscription::decode(input) == Some(TICKET) => {
                Some(self.reply.clone())
            }
            INAPI_STATUS_CANCEL if ReactionSubscription::decode(input) == Some(TICKET) => {
                Some(encode(Ok(TICKET)))
            }
            _ => None,
        }
    }
}

unsafe extern "C" fn read(
    _: *mut c_void,
    key: u32,
    input: *const u8,
    len: usize,
    _: u32,
    out: *mut u8,
    capacity: usize,
) -> usize {
    let bytes = unsafe { std::slice::from_raw_parts(input, len) };
    let Some(reply) = HOST.with_borrow_mut(|host| host.read(key, bytes)) else {
        return UNAVAILABLE;
    };
    if key == INAPI_STATUS_REPLY && reply.is_empty() {
        return UNAVAILABLE;
    }
    if reply.len() <= capacity {
        unsafe { out.copy_from_nonoverlapping(reply.as_ptr(), reply.len()) };
    }
    reply.len()
}

unsafe extern "C" fn subscribe(_: *mut c_void, key: u32, callback: Option<Callback>) -> i32 {
    if key != INAPI_WAKE {
        return -1;
    }
    HOST.with_borrow_mut(|host| host.callback = callback);
    0
}

extern "C" fn log(_: *mut c_void, _: *const u8, _: usize) {}
extern "C" fn write(_: *mut c_void, _: u32, _: u64, _: *const u8, _: usize) -> i32 {
    -1
}
extern "C" fn localize(
    _: *mut c_void,
    _: u32,
    _: *const u8,
    _: usize,
    _: *const crate::Parameter,
    _: usize,
    _: *mut u8,
    _: usize,
) -> usize {
    UNAVAILABLE
}
extern "C" fn exchange(
    _: *mut c_void,
    _: u32,
    _: *const crate::exchange::Operation,
    _: Option<crate::exchange::Handler>,
    _: u64,
    _: *const u8,
    _: usize,
    _: *mut u8,
    _: usize,
) -> usize {
    UNAVAILABLE
}
extern "C" fn replace(
    _: *mut c_void,
    _: u64,
    _: *const crate::bindings::Declaration,
    _: usize,
) -> u64 {
    0
}
extern "C" fn notify(_: *mut c_void, _: u64, _: u64, _: u32, _: u64) -> i32 {
    -1
}
extern "C" fn fields(_: *mut c_void, _: u32, _: u64, _: *const crate::fields::FieldRequest) -> u64 {
    0
}

const API: &Api = &Api {
    size: size_of::<Api>() as u32,
    abi: crate::ABI,
    build: 0,
    reserved: 0,
    capabilities: crate::CAN_WORLD,
    context: std::ptr::null_mut(),
    log,
    read,
    write,
    subscribe,
    localize,
    exchange,
    replace_bindings: replace,
    notify,
    fields,
};

fn start(
    action: u8,
    arm: [u8; 2],
    reply: Vec<u8>,
) -> impl Future<Output = Result<StatusReply, Error>> {
    HOST.set(Host {
        arm,
        reply,
        ..Default::default()
    });
    let target = Target {
        world: TICKET.world,
        uuid: [1; 16],
        instance: 7,
    };
    let op = StatusRequest::new(action, "GK_TEMP_INT", 0, 0).unwrap();
    async move { Client(API).game().status_request(target, op).await }
}

#[derive(Default)]
struct Counter(AtomicUsize);
impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Relaxed);
    }
}

fn signal(world: u64) {
    let (callback, value) = HOST.with_borrow(|h| (h.callback.unwrap(), h.token));
    assert_ne!(value, 0);
    unsafe {
        callback(&Event {
            size: size_of::<Event>() as u32,
            kind: INAPI_WAKE,
            generation: world,
            value,
        })
    }
}

fn calls(expected: &[u32]) {
    HOST.with_borrow(|host| assert_eq!(host.calls, expected));
}

#[test]
fn one_submission_and_one_reply_for_immediate_and_delayed_wakes() {
    for ready in [0, 1] {
        for (action, result) in [
            (2, Err(Error::OutcomeUnknown)),
            (2, Err(Error::Stale)),
            (2, Err(Error::Busy)),
            (2, Err(Error::Conflict)),
            (0, Err(Error::Stale)),
            (2, Ok(full())),
        ] {
            let reply = encode_status_reply(TICKET, result);
            let mut future = std::pin::pin!(start(action, [0, ready], reply));
            let counter = Arc::<Counter>::default();
            let waker = Waker::from(counter.clone());
            let mut cx = Context::from_waker(&waker);
            if ready == 0 {
                assert!(future.as_mut().poll(&mut cx).is_pending());
                signal(TICKET.world + 1);
                assert_eq!(counter.0.load(Relaxed), 0);
                assert!(future.as_mut().poll(&mut cx).is_pending());
                calls(&[INAPI_STATUS_REQUEST, INAPI_ARM]);
                signal(TICKET.world);
                signal(TICKET.world);
                assert_eq!(counter.0.load(Relaxed), 1);
            }
            assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(result));
            calls(&[
                INAPI_STATUS_REQUEST,
                INAPI_ARM,
                INAPI_STATUS_REPLY,
                INAPI_STATUS_CANCEL,
            ]);
            assert_eq!(Arc::strong_count(&counter), 2);
        }
    }
}

#[test]
fn rejected_arm_and_dropped_wait_release_the_ticket_without_reading() {
    let mut cx = Context::from_waker(Waker::noop());
    let mut refused = std::pin::pin!(start(2, [Error::Stale as u8, 0], vec![]));
    assert_eq!(
        refused.as_mut().poll(&mut cx),
        Poll::Ready(Err(Error::Stale))
    );
    calls(&[INAPI_STATUS_REQUEST, INAPI_ARM, INAPI_STATUS_CANCEL]);

    let mut waiting = Box::pin(start(2, [0, 0], vec![]));
    assert!(waiting.as_mut().poll(&mut cx).is_pending());
    drop(waiting);
    signal(TICKET.world);
    calls(&[
        INAPI_STATUS_REQUEST,
        INAPI_ARM,
        INAPI_DISARM,
        INAPI_STATUS_CANCEL,
    ]);
}

#[test]
fn missing_or_mismatched_reply_cannot_confirm_a_change() {
    let other = ReactionSubscription {
        world: TICKET.world + 1,
        ..TICKET
    };
    for (action, error) in [(0, Error::Unavailable), (2, Error::OutcomeUnknown)] {
        for reply in [vec![], encode_status_reply(other, Ok(full()))] {
            let mut future = std::pin::pin!(start(action, [0, 1], reply));
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(Err(error)));
            calls(&[
                INAPI_STATUS_REQUEST,
                INAPI_ARM,
                INAPI_STATUS_REPLY,
                INAPI_STATUS_CANCEL,
            ]);
        }
    }
}
