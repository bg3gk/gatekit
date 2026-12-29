//! Existing client Health field notifications on Steam 27290467.
//! Add records the old field before replication writes it. FireEvents drains
//! the resulting entity map after the writes. Copy its keys only, never the
//! old field values, component pointers or a server-side percentage.
use super::{DX11, Error, Layout, VULKAN, health, observe, world};
use crate::player::bindings::Hub;
use gatekit_sdk::bindings::{Binding, REJECTED};
use gatekit_session::client::{self, Source, World};
use std::{
    io,
    sync::{OnceLock, atomic::Ordering::Acquire},
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
struct Fields {
    index: usize,
    current_offset: usize,
    deserializer: usize,
    trackers: [usize; 2],
    fire: usize,
    remove: usize,
}

fn fields(image: Layout) -> Option<Fields> {
    match image {
        VULKAN => Some(Fields {
            index: 0x62dc41c,
            current_offset: 0x6281240,
            deserializer: 0x551d938,
            trackers: [0x5621b88, 0x5621b68],
            fire: 0x782360,
            remove: 0x782450,
        }),
        DX11 => Some(Fields {
            index: 0x6052c6c,
            current_offset: 0x5ff78c0,
            deserializer: 0x5508d50,
            trackers: [0x560ced8, 0x560ceb8],
            fire: 0x7812c0,
            remove: 0x7813b0,
        }),
        _ => None,
    }
}

const FIRE_CODE: [u8; 16] = [
    0x41, 0x57, 0x48, 0x83, 0xec, 0x30, 0x48, 0x63, 0x41, 0x4c, 0x4c, 0x8b, 0xf9, 0x85, 0xc0, 0x0f,
];
const REMOVE_CODE: [u8; 16] = [
    0x48, 0x89, 0x74, 0x24, 0x20, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xec, 0x20, 0x48, 0x63,
];
const CURRENT: u64 = 1;
const MAXIMUM: u64 = 2;
const REMOVE: u64 = 3;
static SLOTS: OnceLock<[world::Dispatch; 3]> = OnceLock::new();

pub(in crate::player) fn install(hub: &Hub) -> io::Result<()> {
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let image = world::party(hub.image)
        .and_then(fields)
        .filter(|_| base != 0)
        .ok_or_else(|| io::Error::other("Unsupported Health image"))?;
    let [a, b] = image.trackers.map(|rva| rva + 0x10);
    // Component removal visits every registered tracker. Listen once.
    let removal = image.trackers[0] + 0x18;
    let qualify = |slot| {
        world::Dispatch::qualify(
            base + slot,
            base + image.fire,
            fire as *const () as usize,
            FIRE_CODE,
        )
    };
    SLOTS
        .set([
            qualify(a)?,
            qualify(b)?,
            world::Dispatch::qualify(
                base + removal,
                base + image.remove,
                remove as *const () as usize,
                REMOVE_CODE,
            )?,
        ])
        .map_err(|_| io::Error::other("Duplicate Health source"))?;
    let claim = |key, alias, slot: usize| {
        Binding::module(
            key,
            alias,
            hub.image,
            slot as u32,
            8,
            "vtable-slot",
            adapter,
        )
        .exclusive()
    };
    hub.register(
        "gatekit/inapi-health",
        &[
            claim(CURRENT, "health.current", a),
            claim(MAXIMUM, "health.maximum", b),
            claim(REMOVE, "health.remove", removal),
        ],
    )
}

unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    match (SLOTS.get(), key, generation) {
        (Some(slots), CURRENT, 0) => slots[0].change(action, false),
        (Some(slots), MAXIMUM, 0) => slots[1].change(action, false),
        (Some(slots), REMOVE, 0) => slots[2].change(action, false),
        _ => REJECTED,
    }
}

pub(super) fn available() -> bool {
    SLOTS
        .get()
        .is_some_and(|slots| slots.iter().all(|s| s.enabled.load(Acquire) && s.owns()))
}

// A matching dispatch table alone does not establish that this world
// registered both trackers. Check the peer and its sparse array on admission.
pub(super) fn prepare() -> Result<(), Error> {
    if !available() {
        return Err(Error::Unavailable);
    }
    observe(None, |source, proof, _| {
        let roots = World::anchor(source, proof.base, proof.client, proof.running)?;
        if !proof.matches(roots) {
            return Err(Error::Stale.into());
        }
        let image = fields(proof.party).ok_or(Error::Unavailable)?;
        validate(source, proof.base, roots[0], roots[3], image)
    })
    .map(|_| ())
}

fn validate(
    source: &impl Source,
    base: u64,
    client: u64,
    world: u64,
    image: Fields,
) -> client::Result<()> {
    let index = 91usize;
    let peer = source.ptr(client, 0x98)?;
    if source.ptr(peer, 0x480)? != world
        || source.ptr(peer, 0x490)? != peer
        || source.at(base, image.index, 4)? != (index as u32).to_le_bytes()
        || source.at(base, image.current_offset, 4)? != [0; 4]
    {
        return Err(Error::Unavailable.into());
    }
    let mask = source.ptr(peer, 0x518)?;
    if source.at(mask, index / 8, 1)?[0] & (1 << (index % 8)) == 0 {
        return Err(Error::Unavailable.into());
    }
    let (entries, count) = client::array(&source.at(peer, 0x528, 16)?, 0, 4096)?;
    if index >= count {
        return Err(Error::Unavailable.into());
    }
    let reader = source.ptr(entries, index * 8)?;
    if source.ptr(reader, 0)? != base + image.deserializer as u64
        || source.at(reader, 8, 1)?[0] & 3 != 3
    {
        return Err(Error::Unavailable.into());
    }
    let trackers = source.ptr(reader, 0x18)?;
    for (i, table) in image.trackers.into_iter().enumerate() {
        let tracker = source.ptr(trackers, i * 8)?;
        if source.ptr(tracker, 0)? != base + table as u64 {
            return Err(Error::Unavailable.into());
        }
    }
    Ok(())
}

// The engine owns this batch until the original call clears it. Bound
// copying even when a whole region replicates in one update.
fn capture(
    receiver: usize,
    read: impl Fn(usize, &mut [u8]) -> bool,
    mut mark: impl FnMut(u64),
) -> Option<usize> {
    let mut header = [0; 16];
    if !read(receiver.checked_add(0x40)?, &mut header) {
        return None;
    }
    let (keys, count) = client::array(&header, 0, 4096).ok()?;
    let mut buffer = [0; 8 * 64];
    for first in (0..count).step_by(64) {
        let part = &mut buffer[..8 * (count - first).min(64)];
        if !read((keys as usize).checked_add(first * 8)?, part) {
            return None;
        }
        for &key in part.as_chunks::<8>().0 {
            mark(u64::from_le_bytes(key));
        }
    }
    Some(count)
}

unsafe extern "system" fn fire(receiver: usize) {
    // Both qualified vtables use this same resident original.
    let slots = SLOTS.get().expect("published Health slots");
    let original: unsafe extern "system" fn(usize) =
        unsafe { std::mem::transmute(slots[0].original) };
    if health::listens() && available() {
        let result = std::panic::catch_unwind(|| capture(receiver, world::local, health::dirty));
        if !matches!(result, Ok(Some(_))) {
            let _ = std::panic::catch_unwind(|| health::dirty(0));
        }
    }
    unsafe { original(receiver) };
}

// The argument is a borrowed pointer to the full handle. Remove runs before
// the ECS change is committed. The owner must still verify the generation.
unsafe extern "system" fn remove(receiver: usize, entity: usize) {
    let slots = SLOTS.get().expect("published Health slots");
    let original: unsafe extern "system" fn(usize, usize) =
        unsafe { std::mem::transmute(slots[2].original) };
    if health::listens() && available() {
        let result = std::panic::catch_unwind(|| {
            let mut data = [0; 8];
            let handle = world::local(entity, &mut data).then(|| u64::from_le_bytes(data))?;
            if handle == 0 {
                return None;
            }
            health::removing(handle);
            Some(())
        });
        if !matches!(result, Ok(Some(()))) {
            let _ = std::panic::catch_unwind(|| health::dirty(0));
        }
    }
    unsafe { original(receiver, entity) };
}
