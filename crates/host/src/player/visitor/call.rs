//! Campaign and save use aligned displacements. A server attack call
//! straddles two words inside one aligned 16-byte instruction window.
//! Keep the verified forwarding leaf alive for any dispatch already in flight.
use super::{HOOK, campaign, save};
use crate::player::world::local;
use gatekit_sdk::bindings::{ATTACH, DETACH, OK, REJECTED, UNCERTAIN, VERIFY, VERIFY_GONE};
use sha2::{Digest, Sha256};
use std::sync::{
    LazyLock,
    atomic::{AtomicI32, Ordering},
};
use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache, Memory::*, Threading::GetCurrentProcess,
};
const FORWARD: &[u8; 7] = include_bytes!(concat!(env!("OUT_DIR"), "/save_forward.bin"));
static LEAF: LazyLock<bool> = LazyLock::new(|| {
    format!("{:x}", Sha256::digest(FORWARD))
        == "40199fb609cb7c02dd1d1201359102f40f14cb34222903453fbf49194a0b5f74"
});
pub(super) const KEY: u64 = u64::from_le_bytes(*b"GKGLOBAL");

pub(super) unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    let Some(h) = HOOK.get() else { return REJECTED };
    if generation != 0 {
        return REJECTED;
    }
    let (call, target, callback, relay, suffix) = match key {
        KEY => (
            h.image.call,
            h.image.original,
            save as *const () as usize,
            &h.relay,
            [0x84, 0xc0],
        ),
        campaign::KEY => {
            let probe = &h.campaign;
            (
                probe.call,
                probe.original,
                campaign::observe as *const () as usize,
                &probe.relay,
                [0x90, 0x8b],
            )
        }
        _ => return REJECTED,
    };
    let site = h.base + call as usize;
    exchange(site, h.base + target, callback, relay, suffix, action)
}

pub(in crate::player) fn exchange(
    site: usize,
    target: usize,
    callback: usize,
    relay: &std::sync::OnceLock<Option<usize>>,
    suffix: [u8; 2],
    action: u32,
) -> i32 {
    let mut bytes = [0; 7];
    let wide = !(site + 1).is_multiple_of(4);
    if (wide && (site % 16 > 11 || !std::is_x86_feature_detected!("cmpxchg16b")))
        || !local(site, &mut bytes)
        || bytes[0] != 0xe8
        || bytes[5..] != suffix
    {
        return REJECTED;
    }
    let from = i32::from_le_bytes(bytes[1..5].try_into().unwrap());
    let to_target = |addr: usize| i32::try_from(addr as i64 - (site + 5) as i64).ok();
    let Some(original) = to_target(target) else {
        return REJECTED;
    };
    let Some(relay) = *relay.get_or_init(|| allocate(site, callback)) else {
        return REJECTED;
    };
    let Some(ours) = to_target(relay) else {
        return REJECTED;
    };
    let mut body = [0; 15];
    if !local(relay, &mut body) || body[..7] != *FORWARD || body[7..] != callback.to_le_bytes() {
        return UNCERTAIN;
    }
    let to = match action {
        ATTACH if from == original => ours,
        VERIFY if from == ours => return OK,
        DETACH if from == ours => original,
        VERIFY_GONE if from != ours => return OK,
        _ => return REJECTED,
    };
    // Preserve adjacent instructions and reject any concurrent replacement.
    unsafe {
        let (address, length) = if wide {
            (site & !15, 16)
        } else {
            (site + 1, 4)
        };
        let word = address as *mut AtomicI32;
        let mut previous = 0;
        if VirtualProtect(word.cast(), length, PAGE_EXECUTE_READWRITE, &mut previous) == 0 {
            return REJECTED;
        }
        let installed = if wide {
            exchange_wide(word.cast(), site % 16, from, to)
        } else {
            (*word)
                .compare_exchange(from, to, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
        };
        let mut ignored = 0;
        let restored = VirtualProtect(word.cast(), length, previous, &mut ignored) != 0;
        let flushed = !installed || FlushInstructionCache(GetCurrentProcess(), site as _, 5) != 0;
        if !restored || !flushed {
            UNCERTAIN
        } else if installed {
            OK
        } else {
            REJECTED
        }
    }
}

/// The caller verifies CPU support and writable access to the aligned window.
#[target_feature(enable = "cmpxchg16b")]
unsafe fn exchange_wide(window: *mut u128, offset: usize, from: i32, to: i32) -> bool {
    use std::arch::x86_64::cmpxchg16b;
    if offset > 11 || !window.is_aligned() {
        return false;
    }
    let old = unsafe { cmpxchg16b(window, 0, 0, Ordering::SeqCst, Ordering::Acquire) };
    let shift = (offset + 1) * 8;
    if (old >> (shift - 8)) as u8 != 0xe8 || (old >> shift) as i32 != from {
        return false;
    }
    let next = (old & !((u32::MAX as u128) << shift)) | ((to as u32 as u128) << shift);
    unsafe { cmpxchg16b(window, old, next, Ordering::SeqCst, Ordering::Acquire) == old }
}

#[test]
fn wide_exchange_retains_neighbors_and_rejects_changed_calls() {
    if !std::is_x86_feature_detected!("cmpxchg16b") {
        return;
    }
    let mut bytes = [0x90; 16];
    bytes[6] = 0xe8;
    bytes[7..11].copy_from_slice(&(-71307i32).to_le_bytes());
    let mut window = u128::from_le_bytes(bytes);
    unsafe {
        assert!(!exchange_wide(&mut window, 12, -71307, 2));
        assert!(!exchange_wide(&mut window, 5, -71307, 2));
        assert!(exchange_wide(&mut window, 6, -71307, 2));
        assert!(!exchange_wide(&mut window, 6, -71307, 3));
        assert!(exchange_wide(&mut window, 6, 2, -71307));
    }
    assert_eq!(window.to_le_bytes(), bytes);
}

fn allocate(site: usize, callback: usize) -> Option<usize> {
    if !*LEAF {
        return None;
    }
    let length = 4096;
    unsafe {
        let mut start = site.saturating_sub(0x7ffe0000).max(65536);
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let allocation = loop {
            if start >= site + 0x7ffe0000
                || VirtualQuery(start as _, &mut info, size_of_val(&info)) == 0
            {
                return None;
            }
            let end = info.BaseAddress as usize + info.RegionSize;
            if end <= start {
                return None;
            }
            let block = (start + 65535) & !65535;
            if info.State == MEM_FREE && block + length <= end && block < site + 0x7fff0000 {
                let page =
                    VirtualAlloc(block as _, length, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
                if !page.is_null() {
                    break page;
                }
            }
            start = end;
        };
        let relay = allocation;
        std::ptr::copy_nonoverlapping(FORWARD.as_ptr(), relay.cast(), FORWARD.len());
        relay
            .byte_add(FORWARD.len())
            .cast::<usize>()
            .write_unaligned(callback);
        let mut previous = 0;

        if VirtualProtect(allocation, length, PAGE_EXECUTE_READ, &mut previous) == 0
            || FlushInstructionCache(
                GetCurrentProcess(),
                relay,
                FORWARD.len() + size_of::<usize>(),
            ) == 0
        {
            VirtualFree(allocation, 0, MEM_RELEASE);
            return None;
        }
        Some(relay as usize)
    }
}
