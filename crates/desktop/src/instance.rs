//! The named mutex belongs to the main UI thread. A manual-reset event lets
//! simultaneous starts wait for the native window before trying to activate it.
use super::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    fs::File,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, SetLastError, WAIT_ABANDONED,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    },
    System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, ResetEvent, SetEvent, WaitForMultipleObjects,
    },
    UI::WindowsAndMessaging::*,
};

pub struct Instance {
    mutex: OwnedHandle,
    ready: OwnedHandle,
    tag: Vec<u16>,
    window: std::cell::Cell<HWND>,
}

fn handle(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }
}
impl Instance {
    pub fn acquire() -> io::Result<Option<Self>> {
        let (sid, home) = gatekit_manager::desktop::identity()?;
        Self::claim(&Self::name(&sid, &home)?)
    }

    fn name(sid: &str, home: &std::path::Path) -> io::Result<String> {
        let dir = File::options()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(home)?;
        let mut id = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(dir.as_raw_handle(), &mut id) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let folder = format!(
            "{:08x}.{:08x}{:08x}",
            id.dwVolumeSerialNumber, id.nFileIndexHigh, id.nFileIndexLow
        );
        Ok(format!("GateKit.Manager.{sid}.{folder}"))
    }

    fn claim(name: &str) -> io::Result<Option<Self>> {
        let wide = |s: String| s.encode_utf16().chain([0]).collect::<Vec<_>>();
        let tag = wide(name.to_owned());
        let lock = wide(format!("Local\\{name}"));
        let event = wide(format!("Local\\{name}.ready"));
        unsafe {
            SetLastError(0);
            let raw = CreateMutexW(null_mut(), 1, lock.as_ptr());
            let existing = GetLastError() == ERROR_ALREADY_EXISTS;
            let mutex = handle(raw)?;
            let ready = handle(CreateEventW(null_mut(), 1, 0, event.as_ptr()))?;
            if existing {
                let waits = [mutex.as_raw_handle(), ready.as_raw_handle()];
                match WaitForMultipleObjects(2, waits.as_ptr(), 0, 15000) {
                    WAIT_OBJECT_0 | WAIT_ABANDONED => {}
                    n if n == WAIT_OBJECT_0 + 1 => {
                        activate(&tag)?;
                        return Ok(None);
                    }
                    WAIT_TIMEOUT => {
                        return Err(io::Error::other("GateKit Manager is still starting"));
                    }
                    _ => return Err(io::Error::last_os_error()),
                }
            }
            let instance = Self {
                mutex,
                ready,
                tag,
                window: std::cell::Cell::new(null_mut()),
            };
            if ResetEvent(instance.ready.as_raw_handle()) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(instance))
        }
    }

    pub fn announce(&self, window: &Window) -> io::Result<()> {
        let RawWindowHandle::Win32(native) = HasWindowHandle::window_handle(window)
            .map_err(|e| io::Error::other(e.to_string()))?
            .as_raw()
        else {
            return Err(io::Error::other("Expected a Windows desktop window"));
        };
        self.publish(native.hwnd.get() as HWND)
    }

    fn publish(&self, hwnd: HWND) -> io::Result<()> {
        unsafe {
            if SetPropW(hwnd, self.tag.as_ptr(), hwnd) == 0 {
                return Err(io::Error::last_os_error());
            }
            self.window.set(hwnd);
            if SetEvent(self.ready.as_raw_handle()) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub fn withdraw(&self) {
        let hwnd = self.window.replace(null_mut());
        if !hwnd.is_null() {
            unsafe {
                ResetEvent(self.ready.as_raw_handle());
                RemovePropW(hwnd, self.tag.as_ptr());
            }
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.withdraw();
        unsafe {
            ReleaseMutex(self.mutex.as_raw_handle());
        }
    }
}

fn activate(tag: &[u16]) -> io::Result<()> {
    struct Target {
        tag: *const u16,
        window: HWND,
    }
    unsafe extern "system" fn visit(window: HWND, data: isize) -> i32 {
        let target = unsafe { &mut *(data as *mut Target) };
        if unsafe { GetPropW(window, target.tag) } == window {
            target.window = window;
            return 0;
        }
        1
    }
    let mut target = Target {
        tag: tag.as_ptr(),
        window: null_mut(),
    };
    unsafe {
        EnumWindows(Some(visit), (&raw mut target) as isize);
        let window = target.window;
        if window.is_null() {
            return Err(io::Error::other("Manager window is no longer available"));
        }
        if IsWindowVisible(window) == 0 {
            // The first launch activates its own window once GPUI presents it.
            return Ok(());
        }
        if IsIconic(window) != 0 {
            ShowWindowAsync(window, SW_RESTORE);
        }
        // The new launch often has Windows' foreground grant. If focus has
        // moved elsewhere meanwhile, respect the user's choice.
        if SetForegroundWindow(window) == 0 {
            let info = FLASHWINFO {
                cbSize: size_of::<FLASHWINFO>() as u32,
                hwnd: window,
                dwFlags: FLASHW_TRAY,
                uCount: 2,
                dwTimeout: 0,
            };
            FlashWindowEx(&info);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn a_waiting_instance_takes_ownership_if_startup_fails() {
        let name = format!("GateKit.Manager.Test.{}", std::process::id());
        let first = Instance::claim(&name).unwrap().unwrap();
        let second = std::thread::spawn(move || Instance::claim(&name).unwrap().is_some());
        drop(first);
        assert!(second.join().unwrap());
    }

    #[::core::prelude::v1::test]
    fn abandoned_startup_lock_can_be_reclaimed() {
        let name = format!("GateKit.Manager.Crash.{}", std::process::id());
        let key = format!("Local\\{name}")
            .encode_utf16()
            .chain([0])
            .collect::<Vec<_>>();
        // Keep the object alive after the owner exits without ReleaseMutex.
        let stale = std::thread::spawn(move || {
            handle(unsafe { CreateMutexW(null_mut(), 1, key.as_ptr()) }).unwrap()
        })
        .join()
        .unwrap();
        let next = Instance::claim(&name).unwrap().unwrap();
        drop(stale);
        drop(next);
    }

    #[::core::prelude::v1::test]
    fn concurrent_claims_route_to_one_hidden_window() {
        use std::{env, path::Path, process::Command};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let pid = env::var("GATEKIT_INSTANCE_PROBE")
            .ok()
            .and_then(|v| v.parse::<u32>().ok());
        let test_sid = format!("Test.{}", pid.unwrap_or_else(std::process::id));
        let name = Instance::name(&test_sid, dir).unwrap();
        if pid.is_some() {
            assert!(Instance::claim(&name).unwrap().is_none());
            let other = Instance::name(&test_sid, dir.parent().unwrap()).unwrap();
            assert_ne!(name, other);
            let _other = Instance::claim(&other).unwrap().unwrap();
            return;
        }
        let owner = Instance::claim(&name).unwrap().unwrap();
        let children = (0..4)
            .map(|_| {
                Command::new(env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "instance::tests::concurrent_claims_route_to_one_hidden_window",
                    ])
                    .env("GATEKIT_INSTANCE_PROBE", std::process::id().to_string())
                    .spawn()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                windows_sys::core::w!("STATIC"),
                null_mut(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(!hwnd.is_null());
        owner.publish(hwnd).unwrap();
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        drop(owner);
        unsafe {
            assert_ne!(DestroyWindow(hwnd), 0);
        }
        assert!(Instance::claim(&name).unwrap().is_some());
    }
}
