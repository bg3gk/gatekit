//! The mod owns the waker. Only a numeric one-shot token crosses the ABI.
use super::{Client, Error, ReactionCursor, request};
use crate::{Event, INAPI_ARM, INAPI_DISARM, INAPI_WAKE};
use std::{
    future::poll_fn,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
    },
    task::{Poll, Waker},
};

// Host admits at most this many native waits in the whole process.
const LIMIT: usize = 256;
static SERIAL: AtomicU64 = AtomicU64::new(1);
static SLOTS: [Slot; LIMIT] = [const {
    Slot {
        token: AtomicU64::new(0),
        entry: Mutex::new(Weak::new()),
    }
}; LIMIT];

struct Slot {
    token: AtomicU64,
    entry: Mutex<Weak<Notice>>,
}

struct Notice {
    world: u64,
    token: u64,
    slot: &'static Slot,
    fired: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Notice {
    fn subscribe(world: u64) -> Result<Arc<Self>, Error> {
        let token = SERIAL
            .try_update(Relaxed, Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::Capacity)?;
        for slot in &SLOTS {
            if slot
                .token
                .compare_exchange(0, token, AcqRel, Relaxed)
                .is_err()
            {
                continue;
            }
            // A late callback may still be looking up the old token.
            let Ok(mut entry) = slot.entry.try_lock() else {
                slot.token.store(0, Release);
                continue;
            };
            let notice = Arc::new(Self {
                world,
                token,
                slot,
                fired: AtomicBool::new(false),
                waker: Mutex::new(None),
            });
            *entry = Arc::downgrade(&notice);
            return Ok(notice);
        }
        Err(Error::Capacity)
    }

    fn poll(&self, waker: &Waker) -> Poll<()> {
        let replacement = waker.clone();
        if let Ok(mut slot) = self.waker.try_lock() {
            let previous = slot.replace(replacement);
            drop(slot);
            drop(previous);
        }
        // If notify raced with replacement, either it took the new waker
        // or the poll in progress observes completion here.
        if self.fired.load(SeqCst) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }

    fn notify(&self) {
        self.fired.store(true, SeqCst);
        let waker = self.waker.try_lock().ok().and_then(|mut w| w.take());
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn release(&self) -> bool {
        self.slot
            .token
            .compare_exchange(self.token, 0, AcqRel, Relaxed)
            .is_ok()
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        self.release();
    }
}

unsafe extern "C" fn wake(event: *const Event) {
    let _ = std::panic::catch_unwind(|| {
        let Some(event) = (unsafe { event.as_ref() }) else {
            return;
        };
        if event.size < size_of::<Event>() as u32 || event.kind != INAPI_WAKE || event.value == 0 {
            return;
        }
        let Some(slot) = SLOTS
            .iter()
            .find(|slot| slot.token.load(Acquire) == event.value)
        else {
            return;
        };
        let notice = slot.entry.try_lock().ok().and_then(|entry| entry.upgrade());
        if let Some(notice) = notice
            && notice.token == event.value
            && notice.world == event.generation
            // The callback can synchronously arm another wait, even when
            // all slots were in use. A late drop cannot clear that new slot.
            && notice.release()
        {
            notice.notify();
        }
    });
}

struct Registration<F: Fn(u32, &[u8]) -> Result<[u8; 2], Error>> {
    send: F,
    armed: bool,
    input: [u8; 12 + ReactionCursor::SIZE],
}

impl<F: Fn(u32, &[u8]) -> Result<[u8; 2], Error>> Drop for Registration<F> {
    fn drop(&mut self) {
        if self.armed {
            let _ = (self.send)(INAPI_DISARM, &self.input);
        }
    }
}

pub(super) async fn next<T>(
    client: Client,
    key: u32,
    cursor: ReactionCursor,
    read: impl FnOnce() -> Result<Option<T>, Error>,
) -> Result<T, Error> {
    ready(client, key, cursor).await?;
    read()?.ok_or(Error::Unavailable)
}

pub(crate) async fn ready(client: Client, key: u32, cursor: ReactionCursor) -> Result<(), Error> {
    if !client.subscribe(INAPI_WAKE, wake) {
        return Err(Error::Unavailable);
    }
    receive(key, cursor, |op, input| {
        request(client, op, input, &mut [0; 2])?
            .try_into()
            .map_err(|_| Error::Unavailable)
    })
    .await
}

async fn receive(
    key: u32,
    cursor: ReactionCursor,
    send: impl Fn(u32, &[u8]) -> Result<[u8; 2], Error>,
) -> Result<(), Error> {
    let notice = Notice::subscribe(cursor.world)?;
    let mut input = [0; 12 + ReactionCursor::SIZE];
    input[..4].copy_from_slice(&key.to_le_bytes());
    input[4..12].copy_from_slice(&notice.token.to_le_bytes());
    cursor.encode(&mut input[12..]).ok_or(Error::Invalid)?;
    let mut registration = Registration {
        send,
        input,
        armed: true,
    };
    match (registration.send)(INAPI_ARM, &registration.input)? {
        [0, 0] => poll_fn(|cx| notice.poll(cx.waker())).await,
        [0, 1] => (),
        [status, 0] => {
            let error = Error::from_status(status).ok_or(Error::Unavailable)?;
            registration.armed = false;
            return Err(error);
        }
        _ => return Err(Error::Unavailable),
    }
    // Host consumes a one-shot wait before dispatch. Only a cancelled
    // future (or an uncertain ARM response) needs an explicit disarm.
    registration.armed = false;
    Ok(())
}

#[cfg(test)]
mod tests;
