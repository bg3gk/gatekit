//! Qualification-only HWND pointer probe. Moving the real cursor requires explicit opt-in.
use gatekit_game::Target;
use std::{env, io, path::Path, ptr, thread::sleep, time::Duration};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::WindowsAndMessaging::*,
};

struct Restore(POINT);
impl Drop for Restore {
    fn drop(&mut self) {
        // The saved desktop position is a copied value and needs no handle.
        unsafe {
            SetCursorPos(self.0.x, self.0.y);
        }
    }
}

fn main() -> io::Result<()> {
    // Coordinate inputs come from physical-pixel screenshots. Change only
    // this helper's DPI mode before reading any HWND geometry.
    unsafe { SetProcessDPIAware() };
    let args: Vec<_> = env::args().skip(1).collect();
    let (coords, hover) = match args.as_slice() {
        [coords @ .., mode] if mode == "hover" => (coords, true),
        coords => (coords, false),
    };
    let [profile, pid, x, y, rest @ ..] = coords else {
        return Err(io::Error::other(
            "Expected VIEW PID CLIENT_X CLIENT_Y [--inactive SESSION|--use-desktop-cursor] [hover]",
        ));
    };
    let pid = pid.parse().map_err(io::Error::other)?;
    let x: i32 = x.parse().map_err(io::Error::other)?;
    let y: i32 = y.parse().map_err(io::Error::other)?;
    let target = Target::open(pid, Path::new(profile))?;
    match rest {
        [] => send(&target, x, y, hover, false),
        [flag] if flag == "--use-desktop-cursor" => send(&target, x, y, hover, true),
        [flag, session] if flag == "--inactive" || flag == "private" => {
            target.on_inactive_desktop(session, || send(&target, x, y, hover, false))
        }
        _ => Err(io::Error::other(
            "Expected private SESSION, --use-desktop-cursor, or no additional arguments",
        )),
    }
}

fn send(target: &Target, x: i32, y: i32, hover: bool, use_desktop_cursor: bool) -> io::Result<()> {
    let pid = target.pid();
    // All coordinates and Win32 output buffers remain valid for synchronous
    // calls. Target holds the process identity; HWND ownership is rechecked.
    unsafe {
        let mut window = GetTopWindow(ptr::null_mut());
        while !window.is_null() {
            let mut owner = 0;
            GetWindowThreadProcessId(window, &mut owner);
            if owner == pid && gatekit_game::session_window::renderer(pid)? == window {
                target.check_window(window)?;
                let mut rect = RECT::default();
                if GetClientRect(window, &mut rect) == 0 {
                    return Err(io::Error::last_os_error());
                }
                if x < 0 || y < 0 || x >= rect.right || y >= rect.bottom || x > 32767 || y > 32767 {
                    return Err(io::Error::other("Point outside renderer client"));
                }
                // Only the explicitly interactive qualification path uses
                // the desktop cursor. Private probes post client coordinates.
                let _restore = if !use_desktop_cursor {
                    None
                } else {
                    let mut old = POINT::default();
                    let mut point = POINT { x, y };
                    if ClientToScreen(window, &mut point) == 0 || GetCursorPos(&mut old) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if SetCursorPos(point.x, point.y) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Some(Restore(old))
                };
                let position = ((y << 16) | x) as isize;
                if hover {
                    target.check_window(window)?;
                    if PostMessageW(window, WM_MOUSEMOVE, 0, position) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    sleep(Duration::from_millis(1100));
                    let bmp = target.window_frame()?;
                    println!("Hover capture {}", target.save(&bmp)?.display());
                    return Ok(());
                }
                for (message, buttons, delay) in [
                    (WM_MOUSEMOVE, 0, 220),
                    (WM_LBUTTONDOWN, 1, 110),
                    (WM_LBUTTONUP, 0, 150),
                ] {
                    target.check_window(window)?;
                    if PostMessageW(window, message, buttons, position) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    sleep(Duration::from_millis(delay));
                }
                println!(
                    "Posted test pointer sequence only to verified renderer PID {pid} at {x},{y}"
                );
                return Ok(());
            }
            window = GetWindow(window, GW_HWNDNEXT);
        }
    }
    Err(io::Error::other("No verified game window"))
}
