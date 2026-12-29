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
const INITIAL: *const u16 = windows_sys::core::w!("GateKit.InitialPlacement");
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
    unsafe { RemovePropW(hwnd, INITIAL) };
    for key in SAVED {
        unsafe { RemovePropW(hwnd, key) };
    }
}

fn remember(hwnd: HWND, geometry: [i32; 5]) -> io::Result<()> {
    for (key, value) in SAVED.into_iter().zip(geometry) {
        if unsafe { SetPropW(hwnd, key, (value as u32 as usize + 1) as HANDLE) } == 0 {
            let error = io::Error::last_os_error();
            forget(hwnd);
            return Err(error);
        }
    }
    Ok(())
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

pub(super) fn parked_top() -> i32 {
    bottom() + 128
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

pub(super) fn message() -> u32 {
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe {
        RegisterWindowMessageW(windows_sys::core::w!("GateKit.ApplyWindowVisibility"))
    })
}

#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "USER32 checks the opaque HWND."
)]
pub fn change(hwnd: HWND, pid: u32, hidden: bool) -> io::Result<()> {
    if !controllable(hwnd, pid) {
        return Err(fail("Game window changed"));
    }
    if unsafe {
        GetWindowThreadProcessId(hwnd, null_mut())
            == windows_sys::Win32::System::Threading::GetCurrentThreadId()
    } {
        return apply(hwnd, hidden);
    }
    // Complete the shell transition on the window thread. An asynchronous
    // hide followed by a style change from another process races Explorer.
    let mut applied = 0;
    let msg = message();
    if msg == 0
        || unsafe {
            SendMessageTimeoutW(
                hwnd,
                msg,
                hidden as usize,
                0,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                2000,
                &mut applied,
            )
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if applied != 1 {
        return Err(fail("Game window did not accept the visibility change"));
    }
    Ok(())
}

pub(super) fn apply(hwnd: HWND, hidden: bool) -> io::Result<()> {
    place(hwnd, hidden, SWP_SHOWWINDOW)
}

/// Called synchronously on the owner thread, while SDL still owns a hidden
/// surface. Showing here would bypass SDL's own window state and events.
pub(super) fn before_show(hwnd: HWND) -> io::Result<()> {
    place(hwnd, true, 0)?;
    if unsafe { SetPropW(hwnd, INITIAL, HIDDEN as HANDLE) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// BG3 creates a decorated window before choosing the presentation mode.
// Until the first reveal, preserve the game's requested geometry before
// clamping it. A later Hide saves the actual placement chosen by the user.
pub(super) fn initial_position(hwnd: HWND, pos: &WINDOWPOS) {
    if unsafe { GetPropW(hwnd, INITIAL) }.is_null() {
        return;
    }
    let Some(mut saved) = placement(hwnd) else {
        return;
    };
    if pos.flags & SWP_NOMOVE == 0 && pos.y != parked_top() {
        saved[0] = pos.x;
        saved[1] = pos.y;
    }
    if pos.flags & SWP_NOSIZE == 0 && pos.cx > 0 && pos.cy > 0 {
        saved[2] = pos.cx;
        saved[3] = pos.cy;
    }
    if let Err(error) = remember(hwnd, saved) {
        eprintln!("Cannot store the initial renderer placement: {error}");
    }
}

/// A dialog may first receive its final geometry in the show operation.
/// Capture that geometry before clamping it, while the HWND is still hidden.
pub(super) fn prepare_dialog(hwnd: HWND, pos: &WINDOWPOS) -> io::Result<()> {
    if placement(hwnd).is_some() {
        return Ok(());
    }
    let r = bounds(hwnd)?;
    let current = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    let (x, y) = if pos.flags & SWP_NOMOVE != 0 {
        (r.left, r.top)
    } else {
        (pos.x, pos.y)
    };
    let (w, h) = if pos.flags & SWP_NOSIZE != 0 {
        (r.right - r.left, r.bottom - r.top)
    } else {
        (pos.cx, pos.cy)
    };
    remember(hwnd, [x, y, w, h, current])?;
    style(hwnd, concealed_style(current as u32) as i32)
}

pub(super) fn concealed_style(style: u32) -> u32 {
    (style & !WS_EX_APPWINDOW) | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
}

fn place(hwnd: HWND, hidden: bool, mode: u32) -> io::Result<()> {
    // Match WM_WINDOWPOSCHANGING, including dialogs created before SDL
    // establishes its own DPI mode.
    let _context =
        Pixels(unsafe { SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd)) });
    let mut flags = SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | mode;
    let r = bounds(hwnd)?;
    let current = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    let saved = placement(hwnd);
    let mask = (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_APPWINDOW) as i32;
    let [left, top, w, h, original] =
        saved.unwrap_or([r.left, r.top, r.right - r.left, r.bottom - r.top, current]);
    let (x, y, new) = if hidden {
        if saved.is_none() {
            remember(hwnd, [left, top, w, h, original])?;
        }
        flags |= SWP_NOSIZE;
        (left, parked_top(), concealed_style(current as u32) as i32)
    } else {
        (left, top, (current & !mask) | (original & mask))
    };
    // Explorer registers taskbar buttons on show. Change the window type
    // between hide and show so neither direction leaves a stale button.
    let was_visible = new != current && unsafe { IsWindowVisible(hwnd) } != 0;
    let toggle = |visibility| unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE
                | SWP_NOZORDER
                | SWP_NOOWNERZORDER
                | SWP_NOMOVE
                | SWP_NOSIZE
                | visibility,
        )
    };
    let result = (|| {
        if was_visible {
            if hidden && unsafe { GetForegroundWindow() } == hwnd {
                // SWP_NOACTIVATE can leave a parked foreground window owning
                // the input queue. Let Windows choose the next application
                // exactly as when the foreground window closes.
                unsafe { ShowWindow(hwnd, SW_HIDE) };
                if unsafe { IsWindowVisible(hwnd) } != 0 {
                    return Err(fail("Foreground window did not hide"));
                }
            } else if toggle(SWP_HIDEWINDOW) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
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
    if result.is_err() && was_visible {
        toggle(SWP_SHOWWINDOW);
    }
    if (result.is_ok() && !hidden) || (result.is_err() && saved.is_none()) {
        forget(hwnd);
    }
    result
}
