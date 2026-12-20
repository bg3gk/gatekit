//! Evidence for the last successful color-space declaration on a qualified
//! swapchain. See the ten-bit control in gatekit-lab dxgi and CAPTURE.md.
use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
use windows::{Win32::Graphics::Dxgi::IDXGISwapChain, core::Interface};
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory,
    LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW},
    Threading::GetCurrentProcess,
};

const IMAGE: &str = "a094cbad0f30802eff05fca7299e704d7dc7b54b1696eb0a504b9312598a1cd3";
const TABLE: usize = 0xd32a0;
const SET_COLOR: usize = 0x48180;
const PAIR: usize = 0x1f4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Declaration {
    Unknown,
    Inconsistent,
    Space(u32),
}

pub(super) struct Dxgi(usize);
impl Drop for Dxgi {
    fn drop(&mut self) {
        // GetModuleHandleExW acquired this reference outside presentation.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0 as _) };
    }
}

impl Dxgi {
    pub(super) fn identify() -> Option<Self> {
        let mut handle = std::ptr::null_mut();
        if unsafe { GetModuleHandleExW(0, windows_sys::core::w!("dxgi.dll"), &mut handle) } == 0 {
            return None;
        }
        let module = Self(handle as usize);
        let mut path = vec![0; 32768];
        let n =
            unsafe { GetModuleFileNameW(handle, path.as_mut_ptr(), path.len() as u32) } as usize;
        if !(1..path.len()).contains(&n) {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide(&path[..n]));
        (gatekit_session::digest(&path).ok()? == IMAGE).then_some(module)
    }
}

fn classify(words: Option<[u32; 2]>) -> Declaration {
    match words {
        Some([a, b]) if a == b => Declaration::Space(a),
        _ => Declaration::Inconsistent,
    }
}

pub(super) fn observe(dxgi: Option<&Dxgi>, chain: &IDXGISwapChain) -> Declaration {
    let Some(module) = dxgi else {
        return Declaration::Unknown;
    };
    let table = chain.vtable() as *const _ as usize;
    if table != module.0 + TABLE {
        return Declaration::Unknown;
    }
    // This exact interface table is in the retained image. Reject a changed
    // entry, unreadable sample or disagreement during a mode transition.
    if unsafe { ((table + 0x130) as *const usize).read_volatile() } != module.0 + SET_COLOR {
        return Declaration::Inconsistent;
    }
    let mut pair = [0u32; 2];
    let mut bytes = 0;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            chain.as_raw().wrapping_byte_add(PAIR),
            pair.as_mut_ptr().cast(),
            size_of_val(&pair),
            &mut bytes,
        )
    };
    classify((ok != 0 && bytes == size_of_val(&pair)).then_some(pair))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transfer_cannot_survive_an_incomplete_or_split_sample() {
        assert_eq!(classify(None), Declaration::Inconsistent);
        assert_eq!(classify(Some([12, 0])), Declaration::Inconsistent);
        assert_eq!(classify(Some([0, 0])), Declaration::Space(0));
        assert_eq!(classify(Some([12, 12])), Declaration::Space(12));
    }
}
