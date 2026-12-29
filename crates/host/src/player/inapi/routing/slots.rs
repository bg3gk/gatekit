//! Only verified non-executable import slots are mutable.
//! Forwarding addresses and callback code live until process termination.
use super::super::story::{
    image::Session,
    memory::{Local, Memory},
};
use super::ENGINE;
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
    reset: Slot,
}

impl Slots {
    pub fn owned(&self) -> bool {
        if self.reset.change(sdk::VERIFY) != sdk::OK {
            return false;
        }
        self.mapping.change(sdk::VERIFY) == sdk::OK && self.event.change(sdk::VERIFY) == sdk::OK
    }

    pub fn resolve(session: &Session) -> Option<Self> {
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

    pub fn claims(session: &Session) -> [Binding<'static>; 3] {
        let binding = |key, alias, rva| {
            Binding::module(key, alias, session.digest, rva, 8, "import-slot", adapter).exclusive()
        };
        [
            binding(MAPPINGS, "story.mappings", session.image.mappings.0),
            binding(EVENT, "story.event", session.image.event.0),
            binding(RESET, "story.reset", session.image.reset.0),
        ]
    }
}

unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    let Some(probe) = ENGINE.get() else {
        return sdk::REJECTED;
    };
    if generation != 0 {
        return sdk::REJECTED;
    }
    if action == sdk::DETACH {
        super::reaction::lost();
        super::attack::lost();
        super::cower::lost();
        super::travel::lost();
        super::flag::lost();
        super::status_change::lost();
        super::status_request::lost();
    }
    match key {
        MAPPINGS => probe.slots.mapping.change(action),
        EVENT => probe.slots.event.change(action),
        RESET => probe.slots.reset.change(action),
        _ => sdk::REJECTED,
    }
}

unsafe extern "system" fn mappings(owner: usize, rows: usize, count: usize) {
    let probe = ENGINE.get().expect("published adapter");
    let generation = probe.begin_mapping();
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize, usize)>(
            probe.slots.mapping.original,
        )
    };
    unsafe { original(owner, rows, count) };
    let _ = std::panic::catch_unwind(|| probe.mapping(generation, owner, rows, count));
}

pub(crate) unsafe extern "system" fn event(owner: usize, id: u32, args: usize) -> i32 {
    let probe = ENGINE.get().expect("published adapter");
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize, u32, usize) -> i32>(
            probe.slots.event.original,
        )
    };
    let event = std::panic::catch_unwind(|| probe.event(owner, id, args));
    let code = unsafe { original(owner, id, args) };
    if let Ok(Some(event)) = event {
        let _ = std::panic::catch_unwind(|| probe.finish(owner, event, code));
    }
    code
}

unsafe extern "system" fn reset(owner: usize) {
    let probe = ENGINE.get().expect("published adapter");
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize)>(probe.slots.reset.original)
    };
    unsafe { original(owner) };
    let _ = std::panic::catch_unwind(|| probe.drained(owner));
}
