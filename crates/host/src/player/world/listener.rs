//! The client worker emits state transitions. The SDL owner consumes the
//! latest state and a sticky invalidation bit. Even an entire quickload
//! between two polls retires the old world.
use super::{Layout, PAUSED, RUNNING, Resume, SAVE, bindings, copy, local, word};
use crate::player::{LAUNCH, message, slot::exchange};
use gatekit_sdk::bindings::{
    ATTACH, Binding, DETACH, OK, REJECTED, UNCERTAIN, VERIFY, VERIFY_GONE,
};
use std::{
    io,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*},
    },
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

const NAME: &str = "gatekit/world";
const KEY: u64 = u64::from_le_bytes(*b"GKWORLD1");
pub(super) const CODE: [u8; 16] = [
    0x83, 0x7a, 0x04, 0x12, 0x0f, 0x94, 0xc0, 0x88, 0x81, 0x30, 0x01, 0x00, 0x00, 0xb0, 0x01, 0xc3,
];
const CHANGED: u64 = 1 << 32;
const INTERRUPTED: u64 = 1 << 33;
const FAILED: u64 = 1 << 34;
const UNPAUSED: u64 = 1 << 35;
const LEFT_SAVE: u64 = 1 << 36;

pub(super) struct Signal {
    pub next: u32,
    pub interrupted: bool,
    pub resumed: Resume,
}

#[derive(Default)]
struct Mailbox {
    owner: AtomicU32,
    pending: AtomicU64,
    epoch: AtomicU64,
}

impl Mailbox {
    fn push(&self, thread: u32, previous: u32, next: u32) -> Option<u64> {
        if let Err(owner) = self.owner.compare_exchange(0, thread, AcqRel, Acquire)
            && owner != thread
        {
            self.pending.store(FAILED, Release);
            return None;
        }
        let playing = |state| matches!(state, RUNNING | PAUSED | SAVE);
        let mut event = CHANGED | u64::from(next);
        if !playing(previous) || !playing(next) {
            event |= INTERRUPTED;
        }
        if previous == PAUSED && next == RUNNING {
            event |= UNPAUSED;
        } else if previous == SAVE && next != SAVE {
            event |= LEFT_SAVE;
        }
        self.pending
            .try_update(AcqRel, Acquire, |pending| {
                (pending != FAILED).then_some(event | (pending & (INTERRUPTED | LEFT_SAVE)))
            })
            .ok()?;
        self.epoch.fetch_add(1, Relaxed).checked_add(1)
    }

    fn take(&self) -> Result<Option<Signal>, u64> {
        let value = self
            .pending
            .try_update(AcqRel, Acquire, |v| (v != FAILED).then_some(0))?;
        Ok((value != 0).then_some(Signal {
            next: value as u32,
            interrupted: value & INTERRUPTED != 0,
            resumed: if value & LEFT_SAVE != 0 {
                Resume::Save
            } else if value & UNPAUSED != 0 {
                Resume::Pause
            } else {
                Resume::None
            },
        }))
    }
}

struct Listener {
    slot: Dispatch,
    mailbox: Mailbox,
}

pub(in crate::player) struct Dispatch {
    pub original: usize,
    pub enabled: AtomicBool,
    address: usize,
    hook: usize,
    code: [u8; 16],
}

// The renderer and Host remain resident. An in-flight notification must
// forward to the pinned original even when detach has already completed.
static LISTENER: OnceLock<Listener> = OnceLock::new();
type Callback = unsafe extern "system" fn(usize, usize) -> u8;

impl Dispatch {
    pub fn qualify(
        address: usize,
        original: usize,
        hook: usize,
        code: [u8; 16],
    ) -> io::Result<Self> {
        if !address.is_multiple_of(8)
            || copy::<8>(&local, address, 0) != Some(original.to_le_bytes())
            || copy(&local, original, 0) != Some(code)
        {
            return Err(io::Error::other(
                "Dispatch differs from the qualified image",
            ));
        }
        Ok(Self {
            address,
            original,
            hook,
            code,
            enabled: AtomicBool::new(false),
        })
    }

    fn slot(&self) -> &AtomicUsize {
        // This aligned address belongs to the exact module bound by Player.
        unsafe { &*(self.address as *const AtomicUsize) }
    }

    fn code_matches(&self) -> bool {
        copy(&local, self.original, 0) == Some(self.code)
    }

    pub fn owns(&self) -> bool {
        self.slot().load(Acquire) == self.hook
    }

    pub fn receiver(&self, object: usize) -> bool {
        self.owns() && copy::<8>(&local, object, 0) == Some((self.address - 8).to_le_bytes())
    }

    pub fn change(&self, action: u32, failed: bool) -> i32 {
        let hook = self.hook;
        match action {
            ATTACH if self.code_matches() => unsafe { exchange(self.slot(), self.original, hook) },
            VERIFY if self.owns() && self.code_matches() => {
                // The shared slot remains owned after a delivery error.
                // Unrelated registrations must never re-enable a failed source.
                if !failed {
                    self.enabled.store(true, Release);
                }
                OK
            }
            DETACH => {
                self.enabled.store(false, Release);
                if !self.owns() || !self.code_matches() {
                    return UNCERTAIN;
                }
                unsafe { exchange(self.slot(), hook, self.original) }
            }
            VERIFY_GONE
                if !self.enabled.load(Acquire)
                    && self.slot().load(Acquire) == self.original
                    && self.code_matches() =>
            {
                OK
            }
            _ => REJECTED,
        }
    }
}

impl Listener {
    fn change(&self, action: u32) -> i32 {
        self.slot
            .change(action, self.mailbox.pending.load(Acquire) == FAILED)
    }

    fn capture(&self, object: usize, transition: usize) -> Option<u64> {
        if !self.slot.receiver(object) {
            return None;
        }
        let pair = copy::<8>(&local, transition, 0)?;
        self.mailbox.push(
            unsafe { GetCurrentThreadId() },
            word(&pair, 0),
            word(&pair, 4),
        )
    }
}

unsafe extern "system" fn observe(object: usize, transition: usize) -> u8 {
    let Some(listener) = LISTENER.get() else {
        return 0;
    };
    let original: Callback = unsafe { std::mem::transmute(listener.slot.original) };
    let result = unsafe { original(object, transition) };
    if listener.slot.enabled.load(Acquire) {
        if let Some(epoch) = listener.capture(object, transition) {
            bindings::notify_module(NAME, KEY, 1, epoch);
        } else {
            listener.mailbox.pending.store(FAILED, Release);
        }
    }
    result
}

unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    if key != KEY || generation != 0 {
        return REJECTED;
    }
    LISTENER
        .get()
        .map_or(REJECTED, |listener| listener.change(action))
}

pub(super) fn install(hub: &bindings::Hub, base: usize, image: Layout) -> io::Result<()> {
    let slot = base + image.listener_slot as usize;
    let original = base + image.listener;
    LISTENER
        .set(Listener {
            slot: Dispatch::qualify(slot, original, observe as *const () as usize, CODE)?,
            mailbox: Mailbox::default(),
        })
        .map_err(|_| io::Error::other("Duplicate client listener"))?;
    hub.register(
        NAME,
        &[Binding::module(
            KEY,
            "client.state.changed",
            hub.image,
            image.listener_slot,
            8,
            "client-state-x64-v1",
            adapter,
        )],
    )
}

pub(super) fn pending() -> bool {
    LISTENER.get().is_some_and(|listener| {
        listener.slot.enabled.load(Acquire)
            && (!listener.slot.owns() || listener.mailbox.pending.load(Acquire) != 0)
    })
}

pub(super) fn on_worker() -> bool {
    LISTENER.get().is_some_and(|listener| {
        listener.slot.enabled.load(Acquire)
            && listener.slot.owns()
            && listener.mailbox.owner.load(Acquire) == unsafe { GetCurrentThreadId() }
    })
}

pub(super) fn take() -> Option<Signal> {
    let listener = LISTENER.get()?;
    if listener.slot.owns()
        && let Ok(signal) = listener.mailbox.take()
    {
        return signal;
    }
    listener.mailbox.pending.store(FAILED, Release);
    listener.slot.enabled.store(false, Release);
    if let Some(Some(plan)) = LAUNCH.get() {
        message(
            &plan.state,
            "World events stopped. Client listener ownership, thread or event data changed. Restart required.",
        );
    }
    Some(Signal {
        next: 0,
        interrupted: true,
        resumed: Resume::None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_reload_is_not_lost_and_a_changed_worker_cannot_publish() {
        let events = Mailbox::default();
        assert!(events.take().unwrap().is_none());
        assert_eq!(events.push(8, RUNNING, PAUSED), Some(1));
        assert_eq!(events.push(8, PAUSED, RUNNING), Some(2));
        let resume = events.take().unwrap().unwrap();
        assert!(!resume.interrupted && resume.resumed == Resume::Pause);
        for (old, next) in [(18, 22), (22, 12), (12, 17), (17, 18)] {
            assert!(events.push(8, old, next).is_some());
        }
        let event = events.take().unwrap().unwrap();
        assert!(event.interrupted);
        assert_eq!(event.next, RUNNING);
        assert!(events.take().unwrap().is_none());
        assert_eq!(events.push(8, 18, u32::MAX), Some(7));
        assert_eq!(events.take().unwrap().unwrap().next, u32::MAX);
        assert_eq!(events.push(9, 7, 18), None);
        assert!(events.take().is_err());
        assert_eq!(events.push(8, 7, 18), None);
        assert!(events.take().is_err());
    }

    #[test]
    fn coalescing_saves_never_hides_a_load() {
        let events = Mailbox::default();
        for (old, new) in [(18, 21), (21, 18), (18, 16), (16, 18)] {
            events.push(8, old, new).unwrap();
        }
        let event = events.take().unwrap().unwrap();
        assert!(!event.interrupted && event.resumed == Resume::Save);
        for (old, new) in [(18, 21), (21, 18), (18, 22), (22, 18)] {
            events.push(8, old, new).unwrap();
        }
        assert!(events.take().unwrap().unwrap().interrupted);
    }

    #[test]
    fn forward_slot_and_receiver_must_still_belong_to_the_same_listener() {
        // Non-executable data stands in for the original body. This test
        // changes a private slot and never calls the simulated target.
        let body = Box::new(CODE);
        let original = body.as_ptr() as usize;
        let slots = [AtomicUsize::new(0), AtomicUsize::new(original)];
        let table = slots.as_ptr() as usize;
        let instance = std::ptr::from_ref(&table) as usize;
        let pair = [18_u32, 22_u32];
        let transition = pair.as_ptr() as usize;
        let listener = Listener {
            slot: Dispatch::qualify(table + 8, original, observe as *const () as usize, CODE)
                .unwrap(),
            mailbox: Mailbox::default(),
        };
        assert_eq!(listener.change(ATTACH), OK);
        assert_eq!(listener.change(VERIFY), OK);
        assert_eq!(listener.capture(instance, transition), Some(1));
        assert_eq!(listener.mailbox.take().unwrap().unwrap().next, 22);
        assert_eq!(listener.capture(table, transition), None);
        assert_eq!(listener.change(DETACH), OK);
        assert_eq!(listener.change(VERIFY_GONE), OK);
        assert_eq!(slots[1].load(Acquire), original);
        assert_eq!(listener.change(ATTACH), OK);
        assert_eq!(listener.change(VERIFY), OK);
        slots[1].store(1, Release);
        assert_ne!(listener.change(VERIFY), OK);
        assert_eq!(listener.change(DETACH), UNCERTAIN);
        assert_eq!(slots[1].load(Acquire), 1);
    }
}
