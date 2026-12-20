//! Hiding the HWND stops composition of the DX11 client. Keep its surface
//! off screen and outside the task switcher until the next show command.
use super::*;
use windows_sys::Win32::UI::HiDpi::*;

// The shell, game and manager can each run with a different DPI mode.
pub struct Pixels(DPI_AWARENESS_CONTEXT);
impl Pixels {
    pub fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}
impl Drop for Pixels {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

// Original dimensions and style live on this HWND, so another invocation
// can restore them even after the GUI or launch worker exits.
const SAVED: [*const u16; 5] = [
    windows_sys::core::w!("GateKit.Left"),
    windows_sys::core::w!("GateKit.Top"),
    windows_sys::core::w!("GateKit.Width"),
    windows_sys::core::w!("GateKit.Height"),
    windows_sys::core::w!("GateKit.ExStyle"),
];

fn placement(hwnd: HWND) -> Option<[i32; 5]> {
    let parts = SAVED.map(|key| unsafe { GetPropW(hwnd, key) } as usize);
    if parts.contains(&0) {
        return None;
    }
    Some(parts.map(|part| (part - 1) as i32))
}

fn forget(hwnd: HWND) {
    for key in SAVED {
        unsafe { RemovePropW(hwnd, key) };
    }
}

fn bounds(hwnd: HWND) -> io::Result<RECT> {
    let mut r = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(r)
}

pub(super) fn bottom() -> i32 {
    unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
}

#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "USER32 checks the opaque HWND."
)]
pub fn hidden(hwnd: HWND) -> bool {
    let _pixels = Pixels::enter();
    (unsafe { IsWindowVisible(hwnd) } == 0)
        || (placement(hwnd).is_some() && bounds(hwnd).is_ok_and(|r| r.top >= bottom()))
}

#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "USER32 checks the opaque HWND."
)]
pub fn visible_as(hwnd: HWND, wanted_hidden: bool) -> bool {
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return false;
    }
    let _pixels = Pixels::enter();
    if wanted_hidden {
        hidden(hwnd)
    } else {
        placement(hwnd).is_none() && bounds(hwnd).is_ok_and(|r| r.top < bottom())
    }
}

fn style(hwnd: HWND, new: i32) -> io::Result<()> {
    unsafe {
        windows_sys::Win32::Foundation::SetLastError(0);
        if SetWindowLongW(hwnd, GWL_EXSTYLE, new) == 0
            && windows_sys::Win32::Foundation::GetLastError() != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn change(hwnd: HWND, pid: u32, hidden: bool) -> io::Result<()> {
    place(hwnd, pid, hidden, SWP_ASYNCWINDOWPOS | SWP_SHOWWINDOW)
}

/// Called synchronously on the owner thread, while SDL still owns a hidden
/// surface. Showing here would bypass SDL's own window state and events.
pub(super) fn before_show(hwnd: HWND) -> io::Result<()> {
    place(hwnd, std::process::id(), true, 0)
}

pub(super) fn concealed_style(style: u32) -> u32 {
    (style & !WS_EX_APPWINDOW) | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
}

fn place(hwnd: HWND, pid: u32, hidden: bool, mode: u32) -> io::Result<()> {
    if !matches_renderer(hwnd, pid) {
        return Err(fail("Renderer window changed"));
    }
    let _pixels = Pixels::enter();
    let mut flags = SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | mode;
    let r = bounds(hwnd)?;
    let current = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    let saved = placement(hwnd);
    let mask = (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_APPWINDOW) as i32;
    let [left, top, w, h, original] =
        saved.unwrap_or([r.left, r.top, r.right - r.left, r.bottom - r.top, current]);
    let (x, y, new) = if hidden {
        if saved.is_none() {
            for (key, value) in SAVED.into_iter().zip([left, top, w, h, original]) {
                if unsafe { SetPropW(hwnd, key, (value as u32 as usize + 1) as HANDLE) } == 0 {
                    let error = io::Error::last_os_error();
                    forget(hwnd);
                    return Err(error);
                }
            }
        }
        flags |= SWP_NOSIZE;
        (left, bottom() + 128, concealed_style(current as u32) as i32)
    } else {
        (left, top, (current & !mask) | (original & mask))
    };
    let result = (|| {
        if new != current {
            style(hwnd, new)?;
            flags |= SWP_FRAMECHANGED;
        }
        if unsafe { SetWindowPos(hwnd, null_mut(), x, y, w, h, flags) } == 0 {
            let error = io::Error::last_os_error();
            if new != current {
                let _ = style(hwnd, current);
            }
            return Err(error);
        }
        Ok(())
    })();
    if (result.is_ok() && !hidden) || (result.is_err() && saved.is_none()) {
        forget(hwnd);
    }
    result
}
