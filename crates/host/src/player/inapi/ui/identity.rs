//! A Noesis member delegate copies its receiver word without retaining it.
//! We use an integer cookie, never an object address. Checking the actual
//! member on the current visual distinguishes two allocations at one address.
//! The delegate dies with its owner. No callback borrows the query or a mod.
use super::super::container_ui::copy;
use super::{Error, Result, Ui};
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering::*},
};
use windows_sys::Win32::System::{
    LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    },
    Memory::PAGE_READWRITE,
    ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION},
    Threading::GetCurrentProcess,
};

static PIN: OnceLock<bool> = OnceLock::new();
static CHANGES: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(1);

pub(super) fn prepare() -> bool {
    // SDL owner, before registration and outside the predicate lock. Even a
    // detached visual can outlive the final query or the Host binding.
    *PIN.get_or_init(|| {
        let mut module = std::ptr::null_mut();
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                changed as *const () as *const u16,
                &mut module,
            ) != 0
        }
    })
}
pub(in crate::player::inapi) fn ready() -> bool {
    PIN.get() == Some(&true)
}
pub(super) fn changes() -> u64 {
    CHANGES.load(Acquire)
}

type Callback = unsafe extern "system" fn(usize, usize, usize);
unsafe extern "system" fn marker(_: usize, _: usize, _: usize) {}
unsafe extern "system" fn changed(_: usize, _: usize, _: usize) {
    // Insertion can also permute existing visual indices. Invalidate even
    // when a remove/reinsert leaves an identical tree between observations.
    CHANGES.fetch_add(1, Release);
}

#[repr(C, align(16))]
struct Member([usize; 4]);

// Stock Trade with four party inventories can exceed 1,024 listeners
// after the initial layout. Keep a finite scan in 32-member blocks.
const MAX_LISTENERS: usize = 4096;

fn listener_count(n: u32, capacity: u32) -> Result<usize> {
    if n > capacity || n as usize > MAX_LISTENERS {
        return Err(Error::Capacity);
    }
    Ok(n as usize)
}

#[test]
fn large_panel_lists_are_bounded_by_storage_and_work() {
    assert_eq!(listener_count(621, 1024), Ok(621));
    assert_eq!(listener_count(750, 1024), Ok(750));
    assert_eq!(listener_count(750, 749), Err(Error::Capacity));
    assert_eq!(listener_count(1560, 2048), Ok(1560));
    assert_eq!(listener_count(4097, 8192), Err(Error::Capacity));
}

fn find(ui: &Ui, d: usize, callback: Callback) -> Result<(Option<u64>, usize)> {
    let table = ui.word(d, 0)?;
    let member = ui.peer(0x5329fc0, 0x5315220);
    let (base, n, add) = if table == ui.peer(0x556bb40, 0x55569a0) {
        (0, 0, ui.peer(0x12431a0, 0x1242140))
    } else if table == member {
        (d, 1, ui.peer(0x12432d0, 0x1242270))
    } else if table == ui.peer(0x556b4d8, 0x5556a30) {
        let list = ui.word(d, 8)?;
        let header = copy::<24>(list, 0x10)?;
        if u16::from_le_bytes(header[..2].try_into().unwrap()) != 0 {
            return Err(Error::Busy);
        }
        let n = u32::from_le_bytes(header[16..20].try_into().unwrap());
        let capacity = u32::from_le_bytes(header[20..24].try_into().unwrap()) & 0xffffff;
        let n = listener_count(n, capacity)?;
        (
            usize::from_le_bytes(header[8..16].try_into().unwrap()),
            n,
            ui.peer(0x1244c50, 0x1243bf0),
        )
    } else {
        return Err(Error::Unavailable);
    };
    if ui.word(table, 0x38)? != add {
        return Err(Error::Unavailable);
    }
    let mut found = None;
    // Keep the number of checked memory copies bounded even for a crowded
    // multicast list. No pointer to an entry survives this read.
    let mut block = [0; 32 * 32];
    for i in (0..n).step_by(32) {
        let start = base.checked_add(i * 32).ok_or(Error::Unavailable)?;
        let rows = &mut block[..(n - i).min(32) * 32];
        if start < 65536 || !super::super::world::local(start, rows) {
            return Err(Error::Unavailable);
        }
        for row in rows.as_chunks::<32>().0 {
            let word = |at| usize::from_le_bytes(row[at..at + 8].try_into().unwrap());
            if word(0) == member
                && word(16) == callback as usize
                && found.replace(word(8) as u64).is_some()
            {
                return Err(Error::Ambiguous);
            }
        }
    }
    if found.is_none() && n == MAX_LISTENERS {
        return Err(Error::Capacity);
    }
    Ok((found, add))
}

fn writable(flags: usize) -> bool {
    // PSAPI_WORKING_SET_EX_BLOCK: Valid, Win32Protection, Bad.
    flags & 1 != 0 && (flags >> 4) & 0x7ff == PAGE_READWRITE as usize && flags & (1 << 31) == 0
}

pub(super) fn writable_member(start: usize) -> bool {
    // VirtualQuery scans to the end of the region, potentially across
    // gigabytes of game heap. Only the pages touching this delegate matter.
    // On Windows x64 a 32-byte member spans at most two pages.
    let Some(last) = start.checked_add(size_of::<Member>() - 1) else {
        return false;
    };
    let mut pages = [start, last].map(|address| PSAPI_WORKING_SET_EX_INFORMATION {
        VirtualAddress: address as _,
        ..Default::default()
    });
    // SAFETY: the array is valid for the entire synchronous call. Demand
    // resident, writable pages at both endpoints on this exact observation.
    unsafe {
        K32QueryWorkingSetEx(
            GetCurrentProcess(),
            pages.as_mut_ptr().cast(),
            size_of_val(&pages) as u32,
        ) != 0
            && pages.iter().all(|p| writable(p.VirtualAttributes.Flags))
    }
}

fn observe(ui: &Ui, owner: usize, callback: Callback, install: bool) -> Result<u64> {
    let d = owner.checked_add(0x58).ok_or(Error::Unavailable)?;
    let (current, add) = find(ui, d, callback)?;
    if let Some(cookie) = current {
        return Ok(cookie);
    }
    if !install {
        return Err(Error::Stale);
    }
    if !writable_member(d) {
        return Err(Error::Unavailable);
    }
    let cookie = NEXT
        .try_update(Relaxed, Relaxed, |n| n.checked_add(1))
        .map_err(|_| Error::Capacity)?;
    let listener = Member([
        ui.peer(0x5329fc0, 0x5315220),
        cookie as usize,
        callback as usize,
        0,
    ]);
    // SAFETY: the locked traversal owns this live delegate. find checked the
    // exact add slot and the multicast dispatch depth. Add copies the member.
    let invoke: unsafe extern "system" fn(usize, *const Member) =
        unsafe { std::mem::transmute(add) };
    unsafe { invoke(d, &listener) };
    if find(ui, d, callback)?.0 != Some(cookie) {
        return Err(Error::Changed);
    }
    Ok(cookie)
}

/// # Safety
/// The visual must be a live DependencyObject from this UI traversal.
pub(in crate::player::inapi) unsafe fn visual(
    ui: &Ui,
    visual: usize,
    install: bool,
) -> Result<u64> {
    observe(ui, visual, marker, install)
}

pub(super) fn collection(ui: &Ui) -> Result<u64> {
    let root = ui.root();
    // SAFETY: ContentRoot was resolved from the live screen in this callback.
    if unsafe { ui.framework(root)? } != Some(root)
        || unsafe { ui.class_name(root)? } != "Grid"
        || ui.word(ui.word(root, 0)?, 0x70)? != ui.peer(0x46817a0, 0x4667380)
    {
        return Err(Error::Unavailable);
    }
    let list = ui.word(root, 0x270)?;
    if ui.word(ui.word(list, 0x38)?, 0x30)? != ui.peer(0x464b680, 0x4631260) {
        return Err(Error::Unavailable);
    }
    observe(ui, list, changed, true)
}
