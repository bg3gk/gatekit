//! Only verified non-executable import slots are mutable.
//! Forwarding addresses and callback code live until process termination.
use crate::{
    PROBE,
    identity::Session,
    observations::{Local, Memory},
};
use gatekit_sdk::bindings::{self as sdk, Binding};
use std::{
    ffi::CStr,
    sync::atomic::{AtomicUsize, Ordering},
};
use windows_sys::Win32::System::{
    LibraryLoader::GetProcAddress,
    Memory::{
        MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualProtect, VirtualQuery,
    },
};

pub const MAPPINGS: u64 = 1;
pub const EVENT: u64 = 2;
#[cfg(any(
    feature = "equipment",
    feature = "guide-check",
    feature = "volo-arrival",
    feature = "actor-experiment"
))]
const RESET: u64 = 3;

pub struct Slot {
    address: usize,
    original: usize,
    handler: usize,
    protection: u32,
}

fn region(address: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    if unsafe { VirtualQuery(address as _, &mut info, size_of_val(&info)) } != size_of_val(&info) {
        return None;
    }
    Some(info)
}

#[cfg(any(
    feature = "guide-check",
    feature = "volo-check",
    all(feature = "actor-experiment", not(feature = "equipment"))
))]
pub(crate) fn image_method(base: usize, table: usize, method: usize) -> bool {
    use windows_sys::Win32::System::Memory::PAGE_EXECUTE_READ;
    region(table).is_some_and(|p| p.AllocationBase as usize == base && p.Protect == PAGE_READONLY)
        && region(method)
            .is_some_and(|p| p.AllocationBase as usize == base && p.Protect == PAGE_EXECUTE_READ)
}
fn references(code: [u8; 6], call: u32, slot: u32) -> bool {
    code[..2] == [0xff, 0x15]
        && i64::from(call) + 6 + i64::from(i32::from_le_bytes(code[2..].try_into().unwrap()))
            == i64::from(slot)
}

impl Slot {
    fn resolve(
        session: &Session,
        (rva, call): (u32, u32),
        exported: &CStr,
        offset: usize,
        handler: usize,
    ) -> Option<Self> {
        let address = session.base.checked_add(rva as usize)?;
        let info = region(address)?;
        let original =
            unsafe { GetProcAddress(session.osiris as _, exported.as_ptr().cast())? } as usize;
        if info.AllocationBase as usize != session.base
            || !matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
            || !address.is_multiple_of(align_of::<AtomicUsize>())
            || !references(
                Local.read(session.base.checked_add(call as usize)?)?,
                call,
                rva,
            )
            || original != session.osiris.checked_add(offset)?
            || usize::from_le_bytes(Local.read(address)?) != original
        {
            return None;
        }
        Some(Self {
            address,
            original,
            handler,
            protection: info.Protect,
        })
    }

    fn change(&self, action: u32) -> i32 {
        // Slot::resolve admitted a naturally aligned pointer into the
        // process-lifetime image. All writes use compare-exchange.
        let atom = unsafe { &*(self.address as *const AtomicUsize) };
        let protection = region(self.address).map(|i| i.Protect);
        if protection != Some(self.protection) {
            return sdk::UNCERTAIN;
        }
        let (from, to) = match action {
            sdk::VERIFY if atom.load(Ordering::Acquire) == self.handler => return sdk::OK,
            sdk::VERIFY_GONE if atom.load(Ordering::Acquire) == self.original => return sdk::OK,
            sdk::ATTACH => (self.original, self.handler),
            sdk::DETACH => (self.handler, self.original),
            _ => return sdk::UNCERTAIN,
        };
        let unchanged = if action == sdk::ATTACH {
            sdk::REJECTED
        } else {
            sdk::UNCERTAIN
        };
        if atom.load(Ordering::Acquire) != from {
            return unchanged;
        }
        let protect = |mode, old: &mut u32| unsafe {
            VirtualProtect(self.address as _, size_of::<usize>(), mode, old) != 0
        };
        let mut old = 0;
        if self.protection == PAGE_READONLY {
            if !protect(PAGE_READWRITE, &mut old) {
                return unchanged;
            }
            if old != PAGE_READONLY {
                protect(old, &mut 0);
                return sdk::UNCERTAIN;
            }
        }
        let replaced = atom
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if self.protection == PAGE_READONLY && !protect(PAGE_READONLY, &mut old) {
            if replaced {
                let _ = atom.compare_exchange(to, from, Ordering::AcqRel, Ordering::Acquire);
            }
            // Undo our partial change before returning uncertainty to Host.
            protect(PAGE_READONLY, &mut old);
            return sdk::UNCERTAIN;
        }
        if replaced { sdk::OK } else { unchanged }
    }
}

pub struct Slots {
    mapping: Slot,
    event: Slot,
    #[cfg(any(
        feature = "equipment",
        feature = "guide-check",
        feature = "volo-arrival",
        feature = "actor-experiment"
    ))]
    reset: Slot,
}

impl Slots {
    pub fn owned(&self) -> bool {
        #[cfg(any(
            feature = "equipment",
            feature = "guide-check",
            feature = "volo-arrival",
            feature = "actor-experiment"
        ))]
        if self.reset.change(sdk::VERIFY) != sdk::OK {
            return false;
        }
        self.mapping.change(sdk::VERIFY) == sdk::OK && self.event.change(sdk::VERIFY) == sdk::OK
    }

    pub fn resolve(session: &Session) -> Option<Self> {
        #[cfg(any(
            feature = "equipment",
            feature = "guide-check",
            feature = "volo-arrival",
            feature = "actor-experiment"
        ))]
        let reset = {
            let (slot, call, tail) = session.image.reset;
            let bytes = Local.read::<7>(session.base + tail as usize)?;
            if bytes[..3] != [0x48, 0xff, 0x25]
                || i64::from(tail)
                    + 7
                    + i64::from(i32::from_le_bytes(bytes[3..].try_into().unwrap()))
                    != i64::from(slot)
            {
                return None;
            }
            Slot::resolve(
                session,
                (slot, call),
                c"?ResetEventParaScratch@COsiris@@QEAAXXZ",
                0x47fb0,
                reset as *const () as usize,
            )?
        };
        Some(Self {
            #[cfg(any(
                feature = "equipment",
                feature = "guide-check",
                feature = "volo-arrival",
                feature = "actor-experiment"
            ))]
            reset,
            mapping: Slot::resolve(
                session,
                session.image.mappings,
                c"?GetFunctionMappings@COsiris@@QEAAXPEAPEAUMappingInfo@@PEAI@Z",
                0x3e590,
                mappings as *const () as usize,
            )?,
            event: Slot::resolve(
                session,
                session.image.event,
                c"?Event@COsiris@@QEAA?AW4ReturnCode@osi@@IPEAVCOsiArgumentDesc@@@Z",
                0x3f130,
                event as *const () as usize,
            )?,
        })
    }

    pub fn claims(
        session: &Session,
    ) -> [Binding<'static>;
        2 + cfg!(any(
            feature = "equipment",
            feature = "guide-check",
            feature = "volo-arrival",
            feature = "actor-experiment"
        )) as usize] {
        let binding = |key, alias, rva| {
            Binding::module(key, alias, session.digest, rva, 8, "import-slot", adapter)
                .exclusive()
                .observe(crate::drain)
        };
        [
            binding(MAPPINGS, "story.mappings", session.image.mappings.0),
            binding(EVENT, "story.event", session.image.event.0),
            #[cfg(any(
                feature = "equipment",
                feature = "guide-check",
                feature = "volo-arrival",
                feature = "actor-experiment"
            ))]
            binding(RESET, "story.reset", session.image.reset.0),
        ]
    }
}

unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    let Some(probe) = PROBE.get() else {
        return sdk::REJECTED;
    };
    if generation != 0 {
        return sdk::REJECTED;
    }
    match key {
        MAPPINGS => probe.slots.mapping.change(action),
        EVENT => probe.slots.event.change(action),
        #[cfg(any(
            feature = "equipment",
            feature = "guide-check",
            feature = "volo-arrival",
            feature = "actor-experiment"
        ))]
        RESET => probe.slots.reset.change(action),
        _ => sdk::REJECTED,
    }
}

unsafe extern "system" fn mappings(owner: usize, rows: usize, count: usize) {
    let probe = PROBE.get().expect("published adapter");
    let generation = probe.begin_mapping();
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize, usize)>(
            probe.slots.mapping.original,
        )
    };
    unsafe { original(owner, rows, count) };
    let _ = std::panic::catch_unwind(|| probe.mapping(generation, owner, rows, count));
}

unsafe extern "system" fn event(owner: usize, id: u32, args: usize) -> i32 {
    let probe = PROBE.get().expect("published adapter");
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize, u32, usize) -> i32>(
            probe.slots.event.original,
        )
    };
    let start = std::panic::catch_unwind(|| probe.event(owner, id, args));
    #[cfg(feature = "guide-entry")]
    let guide = std::panic::catch_unwind(|| probe.guide.entry.capture(probe, owner, id, args));
    #[cfg(feature = "volo-arrival")]
    let arrival = std::panic::catch_unwind(|| probe.arrival.capture(probe, owner, id, args));
    #[cfg(feature = "volo-interaction")]
    let dialog = std::panic::catch_unwind(|| probe.arrival.dialog(probe, owner, id, args));
    #[cfg(any(feature = "equipment", feature = "actor-experiment"))]
    let signal = std::panic::catch_unwind(|| probe.experiment.capture(probe, owner, id, args));
    let code = unsafe { original(owner, id, args) };
    #[cfg(feature = "volo-interaction")]
    if let Ok(Some(row)) = dialog {
        let _ = std::panic::catch_unwind(|| probe.arrival.record(probe, row, code));
    }
    #[cfg(feature = "volo-arrival")]
    if let Ok(Some(signal)) = arrival {
        let _ = std::panic::catch_unwind(|| probe.arrival.observe(probe, signal, code));
    }
    #[cfg(feature = "guide-entry")]
    if let Ok(Some(event)) = guide {
        let _ = std::panic::catch_unwind(|| probe.guide.entry.observe(probe, event, code));
    }
    #[cfg(any(feature = "equipment", feature = "actor-experiment"))]
    if let Ok(Some(signal)) = signal {
        let _ = std::panic::catch_unwind(|| probe.experiment.observe(probe, signal, code));
    }
    if let Ok(Some(sample)) = start {
        let _ = std::panic::catch_unwind(|| sample.finish(probe, code));
    }
    code
}

#[cfg(any(
    feature = "equipment",
    feature = "guide-check",
    feature = "volo-arrival",
    feature = "actor-experiment"
))]
unsafe extern "system" fn reset(owner: usize) {
    let probe = PROBE.get().expect("published adapter");
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize)>(probe.slots.reset.original)
    };
    unsafe { original(owner) };
    #[cfg(any(feature = "equipment", feature = "actor-experiment"))]
    let _ = std::panic::catch_unwind(|| probe.experiment.drained(probe, owner));
    #[cfg(feature = "guide-check")]
    let _ = std::panic::catch_unwind(|| probe.guide.drained(probe, owner));
    #[cfg(feature = "volo-arrival")]
    let _ = std::panic::catch_unwind(|| probe.arrival.drained(probe, owner));
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, VirtualAlloc, VirtualFree,
    };

    #[test]
    fn checked_references_require_the_exact_slot_and_opcode() {
        for (slot, call) in [(0x524b9c0u32, 0x3820d44u32), (0x52629b8, 0x3820c74)] {
            let mut code = [0xff, 0x15, 0, 0, 0, 0];
            code[2..].copy_from_slice(&(slot - call - 6).to_le_bytes());
            assert!(references(code, call, slot));
            assert!(!references(code, call, slot + 8));
            code[0] = 0x90;
            assert!(!references(code, call, slot));
        }
    }

    #[test]
    fn restore_exact_owner_and_protection_without_touching_successor() {
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        };
        assert!(!page.is_null());
        let slot = Slot {
            address: page as usize,
            original: 100,
            handler: 200,
            protection: PAGE_READONLY,
        };
        let atom = unsafe { &*page.cast::<AtomicUsize>() };
        atom.store(100, Ordering::Release);
        assert_ne!(
            unsafe { VirtualProtect(page, 4096, PAGE_READONLY, &mut 0) },
            0
        );
        assert_eq!(slot.change(sdk::ATTACH), sdk::OK);
        assert_eq!(slot.change(sdk::VERIFY), sdk::OK);
        assert_eq!(slot.change(sdk::DETACH), sdk::OK);
        assert_eq!(slot.change(sdk::VERIFY_GONE), sdk::OK);
        assert_eq!(slot.change(sdk::ATTACH), sdk::OK);
        assert_ne!(
            unsafe { VirtualProtect(page, 4096, PAGE_READWRITE, &mut 0) },
            0
        );
        atom.store(300, Ordering::Release);
        assert_ne!(
            unsafe { VirtualProtect(page, 4096, PAGE_READONLY, &mut 0) },
            0
        );
        assert_eq!(slot.change(sdk::DETACH), sdk::UNCERTAIN);
        assert_eq!(atom.load(Ordering::Acquire), 300);
        assert_eq!(region(page as usize).unwrap().Protect, PAGE_READONLY);
        assert_ne!(unsafe { VirtualFree(page, 0, MEM_RELEASE) }, 0);
    }
}
