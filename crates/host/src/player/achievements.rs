//! BG3 evaluates the module list when determining achievement eligibility.
//! The save loader also relies on this result to decide whether a warning
//! becomes an error. Keep the two decisions consistent. No store APIs run here.
use super::Plan;
use std::{ffi::c_void, io, ptr};
use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    LibraryLoader::GetModuleHandleW,
    Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect},
    Threading::GetCurrentProcess,
};

struct Site {
    rva: usize,
    original: &'static [u8],
    enabled: &'static [u8],
}

// Build 27290467. The save check calls the same ModuleSettings predicate
// whose final module comparison produces DIL. Plan::read verifies the exact
// PE hash before these RVAs are used. Unknown images are never scanned.
fn sites(name: &str) -> Option<[Site; 2]> {
    let (modules, save) = match name {
        "bg3_dx11.exe" => (0x3bc5d46, 0x2a3ab34),
        "bg3.exe" => (0x3bc6236, 0x2a3aa44),
        _ => return None,
    };
    Some([
        Site {
            rva: modules,
            original: &[0x40, 0xb7, 1],
            enabled: &[0x40, 0x32, 0xff],
        },
        Site {
            rva: save,
            original: &[0x74, 3],
            enabled: &[0x66, 0x90],
        },
    ])
}

pub(super) fn configure(plan: &Plan) -> String {
    if std::env::var("GATEKIT_MODDED_ACHIEVEMENTS").as_deref() != Ok("1") {
        return "Use the game's normal achievement rules".into();
    }
    let Some(sites) = plan
        .exe
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(sites)
    else {
        return "Modded achievements are unavailable for this renderer".into();
    };
    // Called only during SDL initialization in the verified renderer.
    let image = unsafe { GetModuleHandleW(ptr::null()) };
    if image.is_null() {
        return "Cannot locate the BG3 renderer".into();
    }
    match unsafe { enable(image.cast(), &sites) } {
        Ok(true) => "GateKit enabled achievement eligibility with mods".into(),
        Ok(false) => "Another extension already enabled eligibility with mods".into(),
        Err(e) => format!("GateKit could not enable modded achievements. {e}"),
    }
}

struct Writable {
    ptr: *mut c_void,
    len: usize,
    previous: u32,
}

impl Drop for Writable {
    fn drop(&mut self) {
        unsafe {
            let mut old = 0;
            VirtualProtect(self.ptr, self.len, self.previous, &mut old);
        }
    }
}

/// Both regions must be mapped in this process and unused until setup ends.
unsafe fn enable(image: *mut u8, sites: &[Site; 2]) -> io::Result<bool> {
    let mut changes = [None, None];
    // Acquire both ranges before changing either. Respect unfamiliar loaders.
    for (slot, site) in changes.iter_mut().zip(sites) {
        let p = unsafe { image.add(site.rva) };
        let len = site.original.len();
        let bytes = unsafe { std::slice::from_raw_parts(p, len) };
        if bytes == site.enabled {
            continue;
        }
        if bytes != site.original || site.enabled.len() != len {
            return Err(io::Error::other(
                "The renderer's module or save check has been modified",
            ));
        }
        let mut previous = 0;
        if unsafe { VirtualProtect(p.cast(), len, PAGE_EXECUTE_READWRITE, &mut previous) } == 0 {
            return Err(io::Error::last_os_error());
        }
        *slot = Some(Writable {
            ptr: p.cast(),
            len,
            previous,
        });
    }
    for (slot, site) in changes.iter().zip(sites) {
        if let Some(range) = slot {
            unsafe {
                ptr::copy_nonoverlapping(site.enabled.as_ptr(), range.ptr.cast(), range.len);
                FlushInstructionCache(GetCurrentProcess(), range.ptr, range.len);
            }
        }
    }
    Ok(changes.iter().any(Option::is_some))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::*;

    #[test]
    fn paired_checks_never_partially_change_a_foreign_configuration() {
        let mut sites = sites("bg3.exe").unwrap();
        sites[0].rva = 32;
        sites[1].rva = 4096;
        unsafe {
            let mem = VirtualAlloc(ptr::null(), 8192, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
                .cast::<u8>();
            assert!(!mem.is_null());
            let first = mem.add(sites[0].rva);
            let second = mem.add(sites[1].rva);
            first.copy_from_nonoverlapping(sites[0].original.as_ptr(), 3);
            assert!(enable(mem, &sites).is_err());
            assert_eq!(std::slice::from_raw_parts(first, 3), sites[0].original);
            second.copy_from_nonoverlapping(sites[1].original.as_ptr(), 2);
            assert!(enable(mem, &sites).unwrap());
            assert_eq!(std::slice::from_raw_parts(first, 3), sites[0].enabled);
            assert_eq!(std::slice::from_raw_parts(second, 2), sites[1].enabled);
            assert!(!enable(mem, &sites).unwrap());
            for address in [first, second] {
                let mut info = MEMORY_BASIC_INFORMATION::default();
                assert_ne!(
                    VirtualQuery(address.cast(), &mut info, size_of_val(&info)),
                    0
                );
                assert_eq!(info.Protect, PAGE_READWRITE);
            }
            assert_ne!(VirtualFree(mem.cast(), 0, MEM_RELEASE), 0);
        }
    }
}
