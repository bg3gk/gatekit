//! Read the MSAA client object from a pinned renderer window.
use gatekit_game::{Target, with_cli_observation_deadline};
use std::{env, ffi::c_void, io, path::Path, ptr, time::Duration};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM},
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{Accessibility::AccessibleObjectFromWindow, WindowsAndMessaging::*},
    },
    core::GUID,
};

const IACCESSIBLE: GUID = GUID::from_u128(0x618736e0_3c3d_11cf_810c_00aa00389b71);

#[repr(C)]
struct AccessibleVtable {
    dispatch_prefix: [*const c_void; 2],
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    dispatch_and_parent: [*const c_void; 5],
    child_count: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // This guard is created and dropped on the same initialized thread.
        unsafe { CoUninitialize() }
    }
}

struct Accessible(*mut c_void);
impl Accessible {
    fn vtable(&self) -> &AccessibleVtable {
        // Oleacc supplied this interface for IID_IAccessible with one live reference.
        unsafe { &**self.0.cast::<*const AccessibleVtable>() }
    }
}
impl Drop for Accessible {
    fn drop(&mut self) {
        // Release exactly the reference returned by Oleacc.
        unsafe { (self.vtable().release)(self.0) };
    }
}

impl Apartment {
    fn initialize() -> io::Result<Self> {
        // Initialize COM on this thread before attaching to the private desktop.
        let status = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED as u32) };
        if status < 0 {
            return Err(com_error("CoInitializeEx", status));
        }
        Ok(Self)
    }
}

fn client_children(window: HWND) -> io::Result<i32> {
    let mut raw = ptr::null_mut();
    // The object identifier is fixed, and the output slot is initialized.
    let status =
        unsafe { AccessibleObjectFromWindow(window, OBJID_CLIENT as u32, &IACCESSIBLE, &mut raw) };
    if status != 0 || raw.is_null() {
        return Err(com_error("AccessibleObjectFromWindow", status));
    }
    let accessible = Accessible(raw);
    let mut count = -1;
    // get_accChildCount is a read-only property and writes to our local LONG.
    let status = unsafe { (accessible.vtable().child_count)(accessible.0, &mut count) };
    if status != 0 || count < 0 {
        return Err(com_error("IAccessible::get_accChildCount", status));
    }
    Ok(count)
}

fn com_error(operation: &str, status: i32) -> io::Error {
    io::Error::other(format!(
        "{operation} did not return a usable result (HRESULT {:#010x})",
        status as u32
    ))
}

fn renderer_window(pid: u32) -> io::Result<HWND> {
    struct Search {
        pid: u32,
        first: HWND,
        ambiguous: bool,
    }
    unsafe extern "system" fn window(hwnd: HWND, data: LPARAM) -> i32 {
        // EnumWindows invokes this callback synchronously with the caller's live search.
        let state = unsafe { &mut *(data as *mut Search) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
        if owner != state.pid || unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut class = [0u16; 64];
        let length = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        if length <= 0
            || !String::from_utf16_lossy(&class[..length as usize]).eq_ignore_ascii_case("SDL_app")
        {
            return 1;
        }
        if state.first.is_null() {
            state.first = hwnd;
        } else {
            state.ambiguous = true;
        }
        1
    }
    let mut search = Search {
        pid,
        first: ptr::null_mut(),
        ambiguous: false,
    };
    if unsafe { EnumWindows(Some(window), (&mut search as *mut Search) as LPARAM) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if search.ambiguous || search.first.is_null() {
        return Err(io::Error::other(
            "Expected one visible SDL renderer window on the private desktop",
        ));
    }
    Ok(search.first)
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let [pid, profile, session] = args.as_slice() else {
        return Err(io::Error::other("Expected PID PROFILE SESSION"));
    };
    let pid = pid.parse().map_err(io::Error::other)?;
    let target = Target::open(pid, Path::new(profile))?;
    let created = target.verify_loader_session(session)?;
    let count = with_cli_observation_deadline(Duration::from_secs(5), || {
        let _apartment = Apartment::initialize()?;
        target.on_inactive_desktop(session, || {
            let window = renderer_window(pid)?;
            target.check_window(window)?;
            let count = client_children(window)?;
            target.check_window(window)?;
            Ok(count)
        })
    })?;
    println!(
        "session={session}\npid={pid}\ncreation_filetime={created}\nexecutable_sha256={}\nobject=OBJID_CLIENT\nprovider_origin=undetermined\nchild_count={count}",
        target.image_sha256()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            // The test owns this window on the creating thread.
            unsafe { DestroyWindow(self.0) };
        }
    }

    fn fixture_window(class: &str, parent: HWND, style: u32) -> io::Result<Window> {
        let class: Vec<u16> = class.encode_utf16().chain([0]).collect();
        // Both fixtures use predefined Win32 classes and are never activated.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                ptr::null(),
                style,
                0,
                0,
                64,
                64,
                parent,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Window(hwnd))
    }

    #[test]
    fn reads_win32_client_children() -> io::Result<()> {
        let _apartment = Apartment::initialize()?;
        let parent = fixture_window("STATIC", ptr::null_mut(), WS_POPUP)?;
        let _child = fixture_window("BUTTON", parent.0, WS_CHILD | WS_VISIBLE)?;
        assert!(client_children(parent.0)? > 0);
        Ok(())
    }
}
