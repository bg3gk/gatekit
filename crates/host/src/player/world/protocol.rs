//! Observe the selected local client's save protocol. No engine pointer or
//! borrowed string crosses the worker boundary. The game owns every message.
use super::{Provider, SAVE, SERVER_SAVE, Sample, bindings, copy, listener, local, pointer, word};
use gatekit_sdk::bindings::{Binding, REJECTED};
use std::{
    io,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
};

const NAME: &str = "gatekit/save";
const KEY: u64 = u64::from_le_bytes(*b"GKSAVES1");
pub(super) const CODE: [u8; 16] = [
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83,
];
const SAVE_MESSAGE: u32 = 0x9d;
const MAX_NAME: usize = 255 * 4;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(in crate::player) struct Slot {
    pub name: String,
    pub time: u64,
    /// Process-local string keys. Never persist these in a snapshot.
    pub keys: [u32; 2],
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::player) enum Notice {
    Created(Option<(u32, String)>),
    Loading(Slot),
    Loaded(Slot),
    Saving(String, u64),
    Serialized(Slot),
    Saved(Slot),
    Cancel,
}

fn slot(bytes: &[u8]) -> Option<Slot> {
    let len = word(bytes, 0x10) as usize;
    let capacity = word(bytes, 0x14) as usize;
    if len == 0 || len > capacity || len > MAX_NAME {
        return None;
    }
    let mut external = [0u8; MAX_NAME + 1];
    let data = if capacity < 16 {
        bytes
    } else {
        let address = pointer(bytes, 0)?;
        if !local(address, &mut external[..=len]) {
            return None;
        }
        &external
    };
    let name = std::str::from_utf8(&data[..len]).ok()?;
    if data[len] != 0 || name.contains(['\0', '/', '\\', ':']) || matches!(name, "." | "..") {
        return None;
    }
    Some(Slot {
        name: name.into(),
        time: u64::from_le_bytes(bytes[0x68..0x70].try_into().ok()?),
        keys: [word(bytes, 0x54), word(bytes, 0x58)],
    })
}

/// The local success path appends one 0x128-byte record. A save does
/// not update the loaded record at 0x100. Check immediately after the
/// original method returns, before another notification can replace it.
fn indexed(global: usize, expected: &Slot) -> bool {
    let read = || {
        let manager = pointer(&copy::<8>(&local, global, 0)?, 0)?;
        let index = copy::<16>(&local, manager, 0x70)?;
        let start = pointer(&index, 0)?;
        let count = word(&index, 12);
        if count == 0 || count > word(&index, 8) || count > i32::MAX as u32 {
            return None;
        }
        let record = copy::<0x121>(&local, start, (count as usize - 1) * 0x128)?;
        if record[0x120] != 1 || &slot(&record)? != expected {
            return None;
        }
        Some((manager, index))
    };
    read().is_some_and(|first| read() == Some(first))
}

fn decode(bytes: &[u8], table: usize) -> Option<Notice> {
    if pointer(bytes, 0)? != table || word(bytes, 8) != SAVE_MESSAGE {
        return None;
    }
    let id = slot(&bytes[0x30..])?;
    let stage = word(bytes, 0x2c);
    match (bytes[0x28], stage, id.time) {
        (0, 0, _) => Some(Notice::Saving(id.name, 0)),
        (_, _, 0) => None,
        (0, 1, _) => Some(Notice::Serialized(id)),
        (0, 3, _) if bytes[0x150] == 1 => Some(Notice::Saved(id)),
        (1, 0, _) => Some(Notice::Loading(id)),
        (1, 3, _) => Some(Notice::Loaded(id)),
        _ => None,
    }
}

struct Protocol {
    dispatch: listener::Dispatch,
    table: usize,
    manager: usize,
    sender: SyncSender<Notice>,
    failed: AtomicBool,
    epoch: AtomicU64,
}

static SOURCE: OnceLock<Protocol> = OnceLock::new();
static PENDING: AtomicBool = AtomicBool::new(false);
type Callback = unsafe extern "system" fn(usize, usize, usize, usize) -> u32;

impl Protocol {
    fn completed(&self, load: bool) -> bool {
        let Some(manager) = copy::<8>(&local, self.manager, 0).and_then(|b| pointer(&b, 0)) else {
            return false;
        };
        copy::<6>(&local, manager, 0xf8)
            .is_some_and(|flags| flags[usize::from(!load)] == 0 && flags[5] == 1)
    }

    fn send(&self, mut event: Notice) {
        crate::player::visitor::notice(&mut event);
        let phase = match event {
            Notice::Created(_) => 0,
            Notice::Loading(_) => 1,
            Notice::Loaded(_) => 2,
            Notice::Saving(..) => 3,
            Notice::Serialized(_) => 4,
            Notice::Saved(_) => 5,
            Notice::Cancel => 6,
        };
        if self.sender.try_send(event).is_err() {
            self.failed.store(true, Release);
        } else if phase != 0 {
            let epoch = self.epoch.fetch_add(1, Relaxed) + 1;
            bindings::notify_module(NAME, KEY, phase, epoch);
        }
        wake();
    }
}

/// Share the load queue so a later load always supersedes this observation.
/// Only the protocol events themselves go to client.save.message observers.
pub(in crate::player) fn created(identity: Option<(u32, String)>) {
    if let Some(source) = SOURCE.get()
        && source.dispatch.enabled.load(Acquire)
        && !source.failed.load(Acquire)
    {
        source.send(Notice::Created(identity));
    }
}

unsafe extern "system" fn observe(
    receiver: usize,
    peer: usize,
    channel: usize,
    message: usize,
) -> u32 {
    let Some(source) = SOURCE.get() else {
        return 0;
    };
    let original: Callback = unsafe { std::mem::transmute(source.dispatch.original) };
    // This slot is called for all protocol traffic. Only message 0x9d has
    // this layout. Copy it before forwarding, check the result afterwards.
    let event = if source.dispatch.enabled.load(Acquire)
        && !source.failed.load(Acquire)
        && copy::<4>(&local, message, 8) == Some(SAVE_MESSAGE.to_le_bytes())
    {
        Some(
            if source.dispatch.receiver(receiver) && listener::on_worker() {
                copy::<0x151>(&local, message, 0).and_then(|b| decode(&b, source.table))
            } else {
                None
            },
        )
    } else {
        None
    };
    let result = unsafe { original(receiver, peer, channel, message) };
    if let Some(candidate) = event {
        let event = candidate.filter(|e| {
            result == 1
                && match e {
                    Notice::Loaded(_) => source.completed(true),
                    Notice::Saved(slot) => source.completed(false) && indexed(source.manager, slot),
                    _ => true,
                }
        });
        source.send(event.unwrap_or(Notice::Cancel));
    }
    result
}

unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    if key != KEY || generation != 0 {
        return REJECTED;
    }
    SOURCE.get().map_or(REJECTED, |s| {
        s.dispatch.change(action, s.failed.load(Acquire))
    })
}

pub(in crate::player) fn wake() {
    PENDING.store(true, Release);
}

pub(super) fn pending() -> bool {
    PENDING.load(Acquire)
        || SOURCE
            .get()
            .is_some_and(|s| s.dispatch.enabled.load(Acquire) && !s.dispatch.owns())
}

pub(in crate::player) fn consume() -> bool {
    PENDING.store(false, Release);
    SOURCE.get().is_some_and(|s| {
        if !s.dispatch.owns() || s.failed.load(Acquire) {
            s.failed.store(true, Release);
            s.dispatch.enabled.store(false, Release);
            return false;
        }
        s.dispatch.enabled.load(Acquire)
    })
}

impl Provider {
    pub(in crate::player) fn save_protocol(
        &self,
        hub: &bindings::Hub,
    ) -> io::Result<Receiver<Notice>> {
        let image = self.image;
        let (sender, receiver) = sync_channel(16);
        let dispatch = listener::Dispatch::qualify(
            self.base + image.save_slot as usize,
            self.base + image.save_method,
            observe as *const () as usize,
            CODE,
        )?;
        SOURCE
            .set(Protocol {
                dispatch,
                table: self.base + image.message_table,
                manager: self.base + image.manager,
                sender,
                failed: AtomicBool::new(false),
                epoch: AtomicU64::new(0),
            })
            .map_err(|_| io::Error::other("Duplicate save listener"))?;
        hub.register(
            NAME,
            &[Binding::module(
                KEY,
                "client.save.message",
                hub.image,
                image.save_slot,
                8,
                "client-save-x64-v1",
                adapter,
            )],
        )?;
        Ok(receiver)
    }

    /// Reacquire both worlds and the game's local server check at the
    /// point of use. A second player can share the same local server.
    pub(in crate::player) fn qualified(&self, sample: Sample, saving: bool) -> bool {
        let phase = if saving {
            sample.client_phase == SAVE && sample.server_phase == SERVER_SAVE
        } else {
            sample.running()
        };
        phase && self.current() == Some(sample) && !listener::pending()
    }

    pub(in crate::player) fn loaded(&self, expected: &Slot) -> bool {
        let read = || {
            let manager = pointer(&copy::<8>(&local, self.base, self.image.manager)?, 0)?;
            let data = copy::<0x78>(&local, manager, 0xf8)?;
            if data[0] != 0 || data[5] != 1 {
                return None;
            }
            slot(&data[8..])
        };
        read().as_ref() == Some(expected) && read().as_ref() == Some(expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_new_local_index_entry_confirms_a_save() {
        let mut records = [0u64; 0x128 * 2 / 8];
        let mut manager = [0usize; 0x100 / 8];
        let slots = records.as_mut_ptr() as usize;
        manager[0x70 / 8] = slots;
        manager[0x78 / 8] = 2 | (2 << 32);
        let address = manager.as_ptr() as usize;
        let global = std::ptr::addr_of!(address) as usize;
        let expected = Slot {
            name: "Branch".into(),
            time: 42,
            keys: [12, 13],
        };
        let write = |entry: &mut [u64]| {
            entry[0] = u64::from_le_bytes(*b"Branch\0\0");
            entry[0x10 / 8] = 6 | (15 << 32);
            entry[0x50 / 8] = 12 << 32;
            entry[0x58 / 8] = 13;
            entry[0x68 / 8] = 42;
            entry[0x120 / 8] = 1;
        };
        write(&mut records);
        assert!(!indexed(global, &expected));
        let last = &mut records[0x128 / 8..];
        write(last);
        assert!(indexed(global, &expected));
        for offset in [0, 0x58, 0x68, 0x120] {
            last[offset / 8] ^= 1;
            assert!(!indexed(global, &expected));
            last[offset / 8] ^= 1;
        }
        for bad in [0, 1 | (2 << 32)] {
            manager[0x78 / 8] = bad;
            assert!(!indexed(global, &expected));
        }
        std::hint::black_box((records, manager));
    }

    #[test]
    fn decode_rejects_unknown_phases_failed_receipts_and_ambiguous_strings() {
        let mut bytes = [0u8; 0x151];
        let table = 0x10000usize;
        bytes[..8].copy_from_slice(&table.to_le_bytes());
        bytes[8] = 0x9d;
        bytes[0x30..0x34].copy_from_slice(b"Test");
        bytes[0x40] = 4;
        bytes[0x44] = 15;
        assert_eq!(
            decode(&bytes, table),
            Some(Notice::Saving("Test".into(), 0))
        );
        bytes[0x2c] = 1;
        assert!(decode(&bytes, table).is_none());
        bytes[0x98] = 42;
        let id = Slot {
            name: "Test".into(),
            time: 42,
            keys: [0; 2],
        };
        assert_eq!(decode(&bytes, table), Some(Notice::Serialized(id.clone())));
        bytes[0x2c] = 3;
        assert!(decode(&bytes, table).is_none());
        bytes[0x150] = 1;
        assert_eq!(decode(&bytes, table), Some(Notice::Saved(id.clone())));
        bytes[0x2c] = 2;
        assert!(decode(&bytes, table).is_none());
        bytes[0x2c] = 3;
        bytes[0x30] = b'/';
        assert!(decode(&bytes, table).is_none());
        bytes[0x30] = b'T';
        bytes[0x28] = 2;
        assert!(decode(&bytes, table).is_none());
        // The load branch never consumes the save result byte. A loaded
        // notice still needs the current record and a fresh Running world.
        bytes[0x28] = 1;
        bytes[0x150] = 0;
        bytes[0x2c] = 0;
        assert_eq!(decode(&bytes, table), Some(Notice::Loading(id.clone())));
        for stage in [1, 2, 4] {
            bytes[0x2c] = stage;
            assert!(decode(&bytes, table).is_none());
        }
        bytes[0x2c] = 3;
        assert_eq!(decode(&bytes, table), Some(Notice::Loaded(id)));
        let name = "Тест__QuickSave_5";
        let mut text: Vec<u8> = name.bytes().chain([0]).collect();
        bytes[0x30..0x38].copy_from_slice(&(text.as_ptr() as usize).to_le_bytes());
        bytes[0x40] = name.len() as u8;
        bytes[0x44] = 31;
        assert_eq!(
            decode(&bytes, table),
            Some(Notice::Loaded(Slot {
                name: name.into(),
                time: 42,
                keys: [0; 2],
            }))
        );
        text[name.len()] = 1;
        assert!(decode(&bytes, table).is_none());
    }
}
