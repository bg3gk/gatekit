//! BOOST persistence on Steam 27290467. Only the verified StatusManager
//! save branch may skip a matching salted entity (ck:1386–1390).
use super::Session;
use crate::player::{slot::exchange, world::local};
use gatekit_sdk::bindings::{self as abi, OK};
use std::{
    ops::Range,
    ptr::{null, null_mut},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*},
    },
};
use windows_sys::Win32::System::{
    Diagnostics::Debug::{RtlCaptureStackBackTrace, RtlLookupFunctionEntry},
    LibraryLoader::GetModuleHandleW,
    Memory::{MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_READONLY, VirtualQuery},
};

type Check = Result<(), &'static str>;
type Original = unsafe extern "system" fn(usize) -> u8;
const SAVE_SITE: [u8; 23] = [
    0x48, 0x8b, 0x37, 0x48, 0x8b, 0x06, 0x48, 0x8b, 0xce, 0xff, 0x90, 0xd0, 0, 0, 0, 0x84, 0xc0,
    0x0f, 0x84, 0x8a, 1, 0, 0,
];

const KEY: u64 = u64::from_le_bytes(*b"GKSTSAVE");
static IMAGE: OnceLock<(usize, bool)> = OnceLock::new();
pub(super) fn ensure(session: &Session) -> Check {
    let dx = match session.image.name {
        "bg3.exe" => false,
        "bg3_dx11.exe" => true,
        _ => return Err("unsupported image"),
    };
    if *IMAGE.get_or_init(|| (session.base, dx)) != (session.base, dx) {
        return Err("different image");
    }
    if HOOK.get().is_none() {
        let offset = table_rva(dx) as u32 + 0xd0;
        let claim = abi::Binding::module(
            KEY,
            "inapi.status-save",
            session.digest,
            offset,
            8,
            "vtable-slot",
            adapter,
        )
        .exclusive();
        crate::player::inapi::routing::binding_hub()
            .ok_or("no bindings")?
            .register("gatekit/inapi-status-save", &[claim])
            .map_err(|_| "dispatch conflict")?;
    }
    if !healthy() {
        return Err("uncertain save exclusion");
    }
    Ok(())
}
fn table_rva(dx: bool) -> usize {
    if dx { 0x586d730 } else { 0x58822b0 }
}
pub(super) fn healthy() -> bool {
    HOOK.get().is_some_and(Hook::owns) && uncovered() == 0 && unknown() == 0
}
unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    let Some(&(base, dx)) = IMAGE.get() else {
        return abi::REJECTED;
    };
    if key != KEY || generation != 0 {
        return abi::REJECTED;
    }
    match action {
        abi::ATTACH => {
            // The renderer and digest came from the pinned Story session.
            if unsafe { install(base, dx) }.is_ok() {
                OK
            } else if HOOK.get().is_some() {
                abi::UNCERTAIN
            } else {
                abi::REJECTED
            }
        }
        abi::VERIFY if HOOK.get().is_some_and(Hook::owns) => OK,
        abi::DETACH if uninstall().is_ok() => OK,
        abi::VERIFY_GONE
            if HOOK
                .get()
                .is_some_and(|h| h.slot().load(Acquire) == h.original as usize) =>
        {
            OK
        }
        _ => abi::UNCERTAIN,
    }
}

struct Hook {
    table: usize,
    original: Original,
    return_pc: usize,
    callback_range: Range<usize>,
}
static HOOK: OnceLock<Hook> = OnceLock::new();
static REGISTERED: OnceLock<(u32, u64)> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);
static INSTANCE: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static ENTRIES: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static EXACT: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static EXCLUDED: AtomicU64 = AtomicU64::new(0);
static UNCOVERED: AtomicU64 = AtomicU64::new(0);
static UNKNOWN: AtomicU64 = AtomicU64::new(0);

fn reads<const N: usize>(address: usize, expected: [u8; N]) -> bool {
    let mut bytes = [0; N];
    local(address, &mut bytes) && bytes == expected
}
impl Hook {
    fn slot(&self) -> &AtomicUsize {
        // The image remains mapped after retirement, including for late entries.
        unsafe { &*((self.table + 0xd0) as *const AtomicUsize) }
    }
    fn owns(&self) -> bool {
        ACTIVE.load(Acquire) && self.slot().load(Acquire) == predicate as *const () as usize
    }
}
fn callback_range() -> Result<Range<usize>, &'static str> {
    let pc = predicate as *const () as usize;
    let mut image = 0;
    let entry = unsafe { RtlLookupFunctionEntry(pc as u64, &mut image, null_mut()) };
    if entry.is_null() {
        return Err("missing callback unwind metadata");
    }
    let range = unsafe {
        (image as usize + (*entry).BeginAddress as usize)
            ..(image as usize + (*entry).EndAddress as usize)
    };
    if !range.contains(&pc) {
        return Err("unexpected callback range");
    }
    Ok(range)
}

/// # Safety
/// The caller has verified the exact renderer hash and process-lifetime Host.
/// Serialize setup and teardown on the owning boundary, outside a save.
/// A failure after publication requires checking uninstall and ending this run.
unsafe fn install(base: usize, dx11: bool) -> Check {
    let (visitor, original, site, getter) = if dx11 {
        (0x370edb0, 0x5d68b0, 0x2f74b10, 0x189c930)
    } else {
        (0x370ece0, 0x5d7820, 0x2f74970, 0x189dd60)
    };
    if base == 0 || unsafe { GetModuleHandleW(null()) } as usize != base {
        return Err("wrong executable");
    }
    let table = base + table_rva(dx11);
    let original = base + original;
    let site = base + site;
    let mut page = MEMORY_BASIC_INFORMATION::default();
    if unsafe { VirtualQuery((table + 0xd0) as _, &mut page, size_of_val(&page)) }
        != size_of_val(&page)
        || page.AllocationBase as usize != base
        || page.State != MEM_COMMIT
        || page.Type != MEM_IMAGE
        || page.Protect != PAGE_READONLY
        || !(table + 0xd0).is_multiple_of(align_of::<AtomicUsize>())
        || !reads(table + 0x10, (base + getter).to_le_bytes())
        || !reads(table + 0xc8, (base + visitor).to_le_bytes())
        || !reads(table + 0xd0, original.to_le_bytes())
        || !reads(original, [0xb0, 1, 0xc3])
        || !reads(site, SAVE_SITE)
    {
        return Err("unverified BOOST dispatch");
    }
    let hook = Hook {
        table,
        original: unsafe { std::mem::transmute::<usize, Original>(original) },
        return_pc: site + 15,
        callback_range: callback_range()?,
    };
    HOOK.set(hook).map_err(|_| "already installed or retired")?;
    let hook = HOOK.get().ok_or("missing hook")?;
    let target = predicate as *const () as usize;
    if unsafe { exchange(hook.slot(), original, target) } != OK
        || hook.slot().load(Acquire) != target
    {
        return Err("uncertain attach");
    }
    ACTIVE.store(true, Release);
    Ok(())
}

fn valid_entity(h: u64) -> bool {
    h != u64::MAX && (h & 0x003f_ffff_0000_0000) != 0
}

/// Register the verified private name and actor before requesting application.
/// Until arm(), the original still runs and a matching save counts as uncovered.
pub fn prepare(id: u32, owner: u64) -> Check {
    if id == u32::MAX || !valid_entity(owner) || !HOOK.get().is_some_and(Hook::owns) {
        return Err("invalid registration");
    }
    if REGISTERED.set((id, owner)).is_err() && REGISTERED.get() != Some(&(id, owner)) {
        return Err("registration conflict");
    }
    Ok(())
}

/// Use the complete salted entity in ECS 1710+0, not its StatusHandle at +8.
pub fn arm(id: u32, owner: u64, instance: u64) -> Check {
    if !valid_entity(instance) || owner == instance {
        return Err("invalid status entity");
    }
    prepare(id, owner)?;
    INSTANCE
        .compare_exchange(0, instance, AcqRel, Acquire)
        .map(|_| ())
        .map_err(|_| "already armed")
}
pub fn disarm() {
    INSTANCE.store(0, Release)
}
#[cfg(test)]
pub fn counts() -> (u64, u64, u64) {
    (
        ENTRIES.load(Acquire),
        EXACT.load(Acquire),
        EXCLUDED.load(Acquire),
    )
}
pub fn uncovered() -> u64 {
    UNCOVERED.load(Acquire)
}
pub fn unknown() -> u64 {
    UNKNOWN.load(Acquire)
}

/// Stop accepting work even if another owner has replaced the dispatch.
/// Never unload the module or clear the original pointer after detaching.
fn uninstall() -> Check {
    ACTIVE.store(false, Release);
    disarm();
    let hook = HOOK.get().ok_or("not installed")?;
    let original = hook.original as usize;
    if unsafe { exchange(hook.slot(), predicate as *const () as usize, original) } != OK
        || hook.slot().load(Acquire) != original
    {
        return Err("uncertain detach");
    }
    Ok(())
}

#[inline(never)]
unsafe extern "system" fn predicate(object: usize) -> u8 {
    // The slot cannot point here until the resident forwarding target is set.
    let Some(hook) = HOOK.get() else { return 1 };
    let answer = unsafe { (hook.original)(object) };
    #[cfg(test)]
    ENTRIES.fetch_add(1, Relaxed);
    let Some(&(id, owner)) = REGISTERED.get() else {
        return answer;
    };
    if !hook.owns() {
        return answer;
    }
    let armed = INSTANCE.load(Acquire);
    let mut row = [0u8; 0x98];
    if !local(object, &mut row) {
        UNKNOWN.fetch_add(1, Relaxed);
        return answer;
    }
    if row[..8] != hook.table.to_le_bytes()
        || row[0x50..0x54] != id.to_le_bytes()
        || row[0x90..] != owner.to_le_bytes()
    {
        return answer;
    }
    let exact = armed != 0 && row[0x88..0x90] == armed.to_le_bytes();
    if exact {
        #[cfg(test)]
        EXACT.fetch_add(1, Relaxed);
    }
    // Require two consecutive frames: this exact routine and the return PC
    // of the single verified call inside the save branch. No stack search.
    let mut frames = [null_mut(); 2];
    let n = unsafe { RtlCaptureStackBackTrace(0, 2, frames.as_mut_ptr(), null_mut()) };
    if n != 2 || !hook.callback_range.contains(&(frames[0] as usize)) {
        UNKNOWN.fetch_add(1, Relaxed);
        return answer;
    }
    if frames[1] as usize != hook.return_pc {
        return answer;
    }
    if !exact || !hook.owns() || INSTANCE.load(Acquire) != armed {
        UNCOVERED.fetch_add(1, Relaxed);
        return answer;
    }
    #[cfg(test)]
    EXCLUDED.fetch_add(1, Relaxed);
    0
}

#[cfg(test)]
mod tests;
