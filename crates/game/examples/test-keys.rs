//! Developer qualification for a verified game window.
#[path = "test-keys/saves.rs"]
mod saves;

use gatekit_game::Target;

use std::{
    env, io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::*,
    System::Threading::WaitForSingleObject,
};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [profile, pid, key, scope @ ..] = args.as_slice() else {
        return Err(io::Error::other(
            "Expected VIEW GAME_PID KEY [--session SESSION | --inactive SESSION] [--new-slot PROFILE [--from SLOT]] or VIEW GAME_PID close --trace TRACE_SESSION",
        ));
    };
    let pid = pid.parse().map_err(io::Error::other)?;
    let target = Target::open(pid, Path::new(profile))?;
    match scope {
        [flag, session]
            if flag == "--inactive"
                && (key == "localhost"
                    || key.starts_with("port-")
                    || key.starts_with("local-")) =>
        {
            let input = if let Some(address) = key.strip_prefix("local-") {
                let ip = address
                    .parse::<std::net::Ipv4Addr>()
                    .map_err(io::Error::other)?;
                if !ip.is_private() {
                    return Err(io::Error::other("LAN only"));
                }
                let _owned = std::net::UdpSocket::bind((ip, 0))?;
                ip.to_string()
            } else if let Some(port) = key.strip_prefix("port-") {
                format!(":{}", port.parse::<u16>().map_err(io::Error::other)?)
            } else {
                String::from("127.0.0.1")
            };
            target.on_inactive_desktop(session, || {
                let window = gatekit_game::session_window::renderer(pid)?;
                for ch in input.as_bytes() {
                    target.check_window(window)?;
                    if unsafe { PostMessageW(window, WM_CHAR, *ch as usize, 1) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            })
        }
        [flag, session, check, root, extra @ ..]
            if matches!(key.as_str(), "f5" | "save-check")
                && matches!(flag.as_str(), "--inactive" | "--session")
                && check == "--new-slot" =>
        {
            let source = match extra {
                [] => None,
                [from, slot] if from == "--from" => Some(slot.as_str()),
                _ => return Err(io::Error::other("Expected --from SLOT")),
            };
            let context = saves::Session {
                target: &target,
                view: Path::new(profile),
                id: session,
                root: Path::new(root),
                source,
            };
            context.run(flag == "--inactive", key == "save-check")
        }
        _ if key == "f5" => Err(io::Error::other("Quicksave requires --new-slot PROFILE")),
        [] => send(&target, pid, key),
        [flag, session] if flag == "--session" => {
            let (active, owner) = gatekit_game::launch::current(Path::new(profile))?;
            if active != *session || owner != pid {
                return Err(io::Error::other("The session or renderer changed"));
            }
            send(&target, pid, key)
        }
        [flag, session] if flag == "--inactive" => {
            target.on_inactive_desktop(session, || send(&target, pid, key))
        }
        [session] => target.on_inactive_desktop(session, || send(&target, pid, key)),
        [flag, session] if flag == "--trace" && key == "close" => {
            target.close_trace_window(session)
        }
        _ => Err(io::Error::other("Expected at most one inactive session ID")),
    }
}

struct Notification(HANDLE);
impl Notification {
    fn watch(dir: &Path, tree: bool) -> io::Result<Self> {
        let name: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mask = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_SIZE;
        let handle = unsafe { FindFirstChangeNotificationW(name.as_ptr(), i32::from(tree), mask) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn wait(&self, deadline: Instant, missing: &'static str) -> io::Result<()> {
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u32;
        if ms == 0 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, missing));
        }
        // Sharing can be released just after the last write notification.
        match unsafe { WaitForSingleObject(self.0, ms.min(1000)) } {
            WAIT_OBJECT_0 if unsafe { FindNextChangeNotification(self.0) } != 0 => Ok(()),
            WAIT_TIMEOUT => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

fn send(target: &Target, pid: u32, key: &str) -> io::Result<()> {
    send_key(target, pid, key, &mut false)
}

fn key_pair(pressed: &mut bool, mut post: impl FnMut(u32) -> io::Result<()>) -> io::Result<()> {
    post(WM_KEYDOWN)?;
    // The game may start a save even if release or the desktop check fails.
    *pressed = true;
    thread::sleep(Duration::from_millis(90));
    post(WM_KEYUP)
}

fn send_key(target: &Target, pid: u32, key: &str, pressed: &mut bool) -> io::Result<()> {
    // Win32 virtual key, set-1 scan code, extended flag for the navigation cluster.
    let (vk, scan, extended): (usize, u32, bool) = match key {
        "close" => (0, 0, false),
        "inspect-error" | "close-error" => (0, 0, false),
        "tab" => (9, 0x0f, false),
        "left" => (0x25, 0x4b, true),
        "up" => (0x26, 0x48, true),
        "right" => (0x27, 0x4d, true),
        "down" => (0x28, 0x50, true),
        "enter" => (13, 0x1c, false),
        "escape" => (27, 1, false),
        "space" => (32, 0x39, false),
        "1" => (0x31, 0x02, false),
        "c" => (0x43, 0x2e, false),
        "i" => (0x49, 0x17, false),
        "q" => (0x51, 0x10, false),
        "e" => (0x45, 0x12, false),
        "u" => (0x55, 0x16, false),
        "v" => (0x56, 0x2f, false),
        "w" => (0x57, 0x11, false),
        "f" => (0x46, 0x21, false),
        "x" => (0x58, 0x2d, false),
        "f1" => (0x70, 0x3b, false),
        "f2" => (0x71, 0x3c, false),
        "f5" => (0x74, 0x3f, false),
        "f6" => (0x75, 0x40, false),
        "f8" => (0x77, 0x42, false),
        "f9" => (0x78, 0x43, false),
        _ => return Err(io::Error::other("Unknown test navigation key")),
    };
    // Window handles are borrowed. The verified process handle in Target
    // stays open; check the window again before each posted transition.
    unsafe {
        let mut window = GetTopWindow(ptr::null_mut());
        while !window.is_null() {
            let mut owner = 0;
            GetWindowThreadProcessId(window, &mut owner);
            if owner == pid {
                let mut title = [0u16; 256];
                let n = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32);
                let title = String::from_utf16_lossy(&title[..n as usize]);
                if matches!(key, "inspect-error" | "close-error") {
                    target.check_window(window)?;
                    println!("BG3 window: {title}");
                    if matches!(title.as_str(), "FileSystem error" | "DirectX Error") {
                        let mut item = GetWindow(window, GW_CHILD);
                        while !item.is_null() {
                            target.check_window(item)?;
                            let mut text = [0u16; 2048];
                            let mut n = 0;
                            if SendMessageTimeoutW(
                                item,
                                WM_GETTEXT,
                                text.len(),
                                text.as_mut_ptr() as isize,
                                SMTO_ABORTIFHUNG,
                                500,
                                &mut n,
                            ) != 0
                                && n < text.len()
                            {
                                println!("{}", String::from_utf16_lossy(&text[..n]));
                            }
                            item = GetWindow(item, GW_HWNDNEXT);
                        }
                        if key == "close-error" {
                            target.check_window(window)?;
                            if PostMessageW(window, WM_CLOSE, 0, 0) == 0 {
                                return Err(io::Error::last_os_error());
                            }
                        }
                        return Ok(());
                    }
                } else if gatekit_game::session_window::renderer(pid)? == window {
                    if key == "close" {
                        target.check_window(window)?;
                        if PostMessageW(window, WM_CLOSE, 0, 0) == 0 {
                            return Err(io::Error::last_os_error());
                        }
                        println!("Posted close request to verified BG3 PID {pid}");
                        return Ok(());
                    }
                    let bits = 1 | (scan << 16) | (u32::from(extended) << 24);
                    key_pair(pressed, |message| {
                        let flags = if message == WM_KEYUP {
                            bits | 0xc0000000
                        } else {
                            bits
                        };
                        target.check_window(window)?;
                        if PostMessageW(window, message, vk, flags as isize) == 0 {
                            return Err(io::Error::last_os_error());
                        }
                        Ok(())
                    })?;
                    println!(
                        "Posted test key {key} to BG3 PID {pid}. Game consumption requires independent observation."
                    );
                    return Ok(());
                }
            }
            window = GetWindow(window, GW_HWNDNEXT);
        }
    }
    if key == "inspect-error" {
        println!("No file system or DirectX error dialog for verified renderer");
        return Ok(());
    }
    Err(io::Error::other("No matching window for verified renderer"))
}
