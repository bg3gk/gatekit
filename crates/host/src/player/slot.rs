//! Ownership-preserving changes to a single verified dispatch slot.
use gatekit_sdk::bindings::{OK, REJECTED, UNCERTAIN};
use std::sync::atomic::{AtomicUsize, Ordering::*};
use windows_sys::Win32::System::Memory::*;

/// # Safety
/// The slot must be aligned and live in a pinned, non-executable data page.
/// The caller verifies the module, slot and both callable targets before
/// activation and keeps forwarding code resident through retirement.
pub unsafe fn exchange(slot: &AtomicUsize, old: usize, new: usize) -> i32 {
    let address = std::ptr::from_ref(slot).cast();
    let mut info = MEMORY_BASIC_INFORMATION::default();
    let mut protection = 0;
    unsafe {
        if VirtualQuery(address, &mut info, size_of_val(&info)) != size_of_val(&info)
            || info.State != MEM_COMMIT
            || !matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
            || slot.load(Acquire) != old
            || VirtualProtect(address, size_of::<usize>(), PAGE_READWRITE, &mut protection) == 0
        {
            return REJECTED;
        }
        let changed =
            protection == info.Protect && slot.compare_exchange(old, new, AcqRel, Acquire).is_ok();
        let mut previous = 0;
        if VirtualProtect(address, size_of::<usize>(), protection, &mut previous) == 0
            || previous != PAGE_READWRITE
        {
            return UNCERTAIN;
        }
        if changed { OK } else { REJECTED }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_preserves_owner_and_page_protection() {
        // Allocate a private, non-executable data page. No game memory or
        // live dispatch table participates in this regression.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            );
            assert!(!page.is_null());
            page.cast::<AtomicUsize>().write(AtomicUsize::new(1));
            let mut old = 0;
            assert_ne!(VirtualProtect(page, 4096, PAGE_READONLY, &mut old), 0);
            let slot = &*page.cast::<AtomicUsize>();
            assert_eq!(exchange(slot, 1, 2), OK);
            assert_eq!(exchange(slot, 1, 9), REJECTED);
            assert_eq!(slot.load(Acquire), 2);
            assert_eq!(exchange(slot, 2, 1), OK);
            let mut info = MEMORY_BASIC_INFORMATION::default();
            assert_ne!(VirtualQuery(page, &mut info, size_of_val(&info)), 0);
            assert_eq!(info.Protect, PAGE_READONLY);
            assert_ne!(VirtualFree(page, 0, MEM_RELEASE), 0);
        }
    }
}
