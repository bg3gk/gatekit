//! Window identity and placement shared by the pinned SDL renderer and its controller.
use crate::fail;
use std::{io, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HANDLE, HWND, RECT},
    UI::WindowsAndMessaging::*,
};
mod placement;
mod sdl;
pub use placement::{Pixels, change, hidden, visible_as};
#[cfg(feature = "private-sdl-pointer")]
pub(crate) use sdl::inactive_pointer;
pub use sdl::{conceal, sdl_renderer};

#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "USER32 checks the opaque HWND and supplies its owner."
)]
pub fn matches_renderer(hwnd: HWND, pid: u32) -> bool {
    let mut owner = 0;
    let mut class = [0u16; 64];
    // The window belongs to SDL. Exclude error dialogs, IME popups, launchers
    // and child controls, including those owned by the same renderer.
    unsafe {
        if GetWindowThreadProcessId(hwnd, &mut owner) == 0
            || owner != pid
            || !GetWindow(hwnd, GW_OWNER).is_null()
        {
            return false;
        }
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        let class = &class[..n as usize];
        class.iter().copied().eq("SDL_app".encode_utf16())
    }
}

/// Standard top-level Win32 dialogs can precede the SDL window or disable
/// their owner. Keep them out of capture and input target selection.
#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "USER32 checks the opaque HWND and supplies its owner."
)]
pub fn matches_dialog(hwnd: HWND, pid: u32) -> bool {
    let mut owner = 0;
    let mut class = [0u16; 16];
    unsafe {
        if GetWindowThreadProcessId(hwnd, &mut owner) == 0
            || owner != pid
            || GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CHILD != 0
        {
            return false;
        }
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        class[..n as usize]
            .iter()
            .copied()
            .eq("#32770".encode_utf16())
    }
}

fn controllable(hwnd: HWND, pid: u32) -> bool {
    matches_renderer(hwnd, pid) || matches_dialog(hwnd, pid)
}

const VISIBILITY: *const u16 = windows_sys::core::w!("GateKit.WindowVisibility");
const HIDDEN: usize = 1;
const SHOWN: usize = 2;

/// A missing property means the launch preference still applies.
#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "GetPropW treats HWND as an opaque identifier."
)]
pub fn requested(hwnd: HWND) -> Option<bool> {
    match unsafe { GetPropW(hwnd, VISIBILITY) } as usize {
        HIDDEN => Some(true),
        SHOWN => Some(false),
        _ => None,
    }
}

/// Persist the controller's intent across SDL window replacement.
#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "USER32 checks the opaque HWND and stores only integer flags."
)]
pub fn request(hwnd: HWND, pid: u32, hidden: Option<bool>) -> io::Result<()> {
    if !controllable(hwnd, pid) {
        return Err(fail("Game window changed"));
    }
    match hidden {
        Some(hide) => {
            let value = if hide { HIDDEN } else { SHOWN };
            if unsafe { SetPropW(hwnd, VISIBILITY, value as HANDLE) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        None => {
            unsafe { RemovePropW(hwnd, VISIBILITY) };
        }
    }
    Ok(())
}
