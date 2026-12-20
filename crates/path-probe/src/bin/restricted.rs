//! Disposable test for Windows write-restricted tokens. Launches only itself.
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::{
    env, fs, io,
    path::Path,
    process::Command,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::PIPE_ACCESS_DUPLEX,
    System::{Pipes::*, Threading::*},
};
use windows_sys::Win32::{System::StationsAndDesktops::*, UI::WindowsAndMessaging::*};

const DESK_RIGHTS: u32 = DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS;

struct PrivateDesktop(HDESK, HDESK);

impl Drop for PrivateDesktop {
    fn drop(&mut self) {
        // The original is borrowed. Only the project-created desktop is closed.
        unsafe {
            SetThreadDesktop(self.0);
            CloseDesktop(self.1);
        }
    }
}

fn inactive(desktop: HDESK) -> io::Result<()> {
    let mut input = 1i32;
    // The result buffer is a live BOOL of the documented size.
    check(unsafe {
        GetUserObjectInformationW(desktop, UOI_IO, (&raw mut input).cast(), 4, null_mut())
    })?;
    if input != 0 {
        return Err(io::Error::other("Desktop is active"));
    }
    Ok(())
}

fn new_desktop(name: &str) -> io::Result<PrivateDesktop> {
    // Two ACEs grant read-control, read/write objects, enumeration and window creation
    // only on this new desktop. Its handle is not inheritable. No station ACL is set.
    let sddl = wide("D:P(A;;0x200c3;;;IU)(A;;0x200c3;;;S-1-5-33)");
    let mut descriptor = null_mut();
    unsafe {
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let original = GetThreadDesktop(GetCurrentThreadId());
        let desktop = CreateDesktopW(
            wide(name).as_ptr(),
            null(),
            null(),
            0,
            DESK_RIGHTS,
            &attributes,
        );
        let error = io::Error::last_os_error();
        LocalFree(descriptor);
        if desktop.is_null() {
            return Err(error);
        }
        let fixture = PrivateDesktop(original, desktop);
        inactive(desktop)?;
        Ok(fixture)
    }
}

fn restricted_access(name: &str) -> io::Result<()> {
    // Request and immediately close handles; no host object is modified.
    unsafe {
        let station =
            OpenWindowStationW(wide("WinSta0").as_ptr(), 0, WINSTA_WRITEATTRIBUTES as u32);
        let denied = io::Error::last_os_error().raw_os_error();
        if !station.is_null() {
            CloseWindowStation(station);
            return Err(io::Error::other("Station write access available"));
        }
        println!("Restricted WinSta0 WINSTA_WRITEATTRIBUTES error {denied:?}");
        if denied != Some(5) {
            return Err(io::Error::other("Station denial inconclusive"));
        }
        let desk = OpenDesktopW(wide(name).as_ptr(), 0, 0, DESK_RIGHTS);
        if desk.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = inactive(desk);
        CloseDesktop(desk);
        result?;
        println!("Restricted private desktop rights {DESK_RIGHTS:#x} opened; UOI_IO false");
        Ok(())
    }
}

fn inert_window(expected: &str) -> io::Result<()> {
    let mut name = [0u16; 256];
    let mut bytes = 0;
    // The desktop handle is borrowed. Never create a window on an input desktop.
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId());
        inactive(desktop)?;
        check(GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut bytes,
        ))?;
        if !expected.starts_with("GateKit-Restricted-")
            || wide(expected) != name[..(bytes as usize / 2)]
        {
            return Err(io::Error::other("Wrong fixture desktop"));
        }
        let window = CreateWindowExW(
            WS_EX_NOACTIVATE,
            wide("STATIC").as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            8,
            8,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        check(DestroyWindow(window))?;
    }
    fs::write(
        "allowed/window.txt",
        format!("Inert window created and destroyed on {expected}\n"),
    )
}

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn gui_access(label: &str) {
    use windows_sys::Win32::System::StationsAndDesktops::*;
    // Request a handle only. No rights, ACLs or window-station contents are changed.
    unsafe {
        for mask in [GENERIC_READ, GENERIC_WRITE, GENERIC_ALL] {
            let station = OpenWindowStationW(wide("WinSta0").as_ptr(), 0, mask);
            let result = if station.is_null() {
                io::Error::last_os_error().raw_os_error()
            } else {
                CloseWindowStation(station);
                None
            };
            println!("{label} WinSta0 {mask:#x} = {result:?}");
            let desktop = OpenDesktopW(wide("Default").as_ptr(), 0, 0, mask);
            let result = if desktop.is_null() {
                io::Error::last_os_error().raw_os_error()
            } else {
                CloseDesktop(desktop);
                None
            };
            println!("{label} Default {mask:#x} = {result:?}");
        }
    }
}

fn child() -> io::Result<()> {
    let cwd = env::current_dir()?;
    let private = cwd.join("allowed");
    fs::write(private.join("marker.txt"), b"private")?;
    let result = fs::File::options()
        .write(true)
        .open(cwd.join("protected.txt"));
    let denied = result.err().and_then(|e| e.raw_os_error());
    let name = wide(format!(r"\\.\pipe\GateKit-Canary-{}", std::process::id()));
    // The UTF-16 name outlives the call. Default pipe security uses the child token.
    let pipe = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            0,
            1,
            4096,
            4096,
            0,
            null(),
        )
    };
    let error = if pipe == INVALID_HANDLE_VALUE {
        Some(io::Error::last_os_error())
    } else {
        drop(unsafe { OwnedHandle::from_raw_handle(pipe) });
        None
    };
    fs::write(
        private.join("result.txt"),
        format!("protected write-open: {denied:?}\ncreate named pipe: {error:?}\n"),
    )?;
    if denied == Some(5) && error.is_none() {
        Ok(())
    } else {
        Err(io::Error::other("A control failed"))
    }
}

fn main() -> io::Result<()> {
    let arg = env::args().nth(1);
    if arg.as_deref() == Some("child") {
        if let Some(name) = env::args().nth(2) {
            inert_window(&name)?;
        }
        return child();
    }
    if arg
        .as_deref()
        .is_some_and(|value| value != "--private-desktop")
    {
        return Err(io::Error::other("Expected --private-desktop"));
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros();
    let root = env::current_dir()?
        .join("target")
        .join(format!("restricted-{stamp}"));
    fs::create_dir(&root)?;
    fs::create_dir(root.join("allowed"))?;
    fs::write(root.join("protected.txt"), b"retained")?;
    let sid = "S-1-5-33";
    let acl = Command::new("icacls.exe")
        .arg(root.join("allowed"))
        .arg("/grant")
        .arg(format!("*{sid}:(OI)(CI)M"))
        .status()?;
    if !acl.success() {
        return Err(io::Error::other("Workspace ACL preparation failed"));
    }
    let exe = env::current_exe()?;
    let name = arg.map(|_| format!("GateKit-Restricted-{}-{stamp}", std::process::id()));
    println!("Evidence {}", root.display());
    let _desk = name.as_deref().map(new_desktop).transpose()?;
    let result = launch(&exe, sid, &root, name.as_deref())?;
    println!("Child exit {result:#010x}. Evidence {}", root.display());
    if let Ok(report) = fs::read_to_string(root.join("allowed/result.txt")) {
        print!("{report}");
    }
    if result != 0 {
        return Err(io::Error::other("Child controls failed"));
    }
    Ok(())
}

fn launch(exe: &Path, sid: &str, cwd: &Path, name: Option<&str>) -> io::Result<u32> {
    let mut startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    let mut desktop = name.map(|n| wide(format!(r"WinSta0\{n}")));
    if let Some(desktop) = desktop.as_mut() {
        startup.lpDesktop = desktop.as_mut_ptr();
    }
    let mut line = wide(format!(
        "\"{}\" child {}",
        exe.display(),
        name.unwrap_or_default()
    ));
    // Windows returns owned token/process/thread handles. The SID and attribute table
    // stay live until CreateRestrictedToken has copied their contents.
    unsafe {
        let mut base = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
            &mut base,
        ))?;
        let base = OwnedHandle::from_raw_handle(base);
        let mut raw_sid = null_mut();
        check(ConvertStringSidToSidW(wide(sid).as_ptr(), &mut raw_sid))?;
        let restrict = SID_AND_ATTRIBUTES {
            Sid: raw_sid,
            Attributes: 0,
        };
        let mut restricted = null_mut();
        let created = check(CreateRestrictedToken(
            base.as_raw_handle(),
            WRITE_RESTRICTED | DISABLE_MAX_PRIVILEGE,
            0,
            null(),
            0,
            null(),
            1,
            &restrict,
            &mut restricted,
        ));
        LocalFree(raw_sid.cast());
        created?;
        let token = OwnedHandle::from_raw_handle(restricted);
        if name.is_none() {
            gui_access("caller");
        }
        check(ImpersonateLoggedOnUser(token.as_raw_handle()))?;
        let access = if let Some(name) = name {
            restricted_access(name)
        } else {
            gui_access("restricted");
            Ok(())
        };
        check(RevertToSelf())?;
        access?;
        check(CreateProcessAsUserW(
            token.as_raw_handle(),
            wide(exe).as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            wide(cwd).as_ptr(),
            &startup,
            &mut info,
        ))?;
        let process = OwnedHandle::from_raw_handle(info.hProcess);
        drop(OwnedHandle::from_raw_handle(info.hThread));
        if WaitForSingleObject(process.as_raw_handle(), 30000) != WAIT_OBJECT_0 {
            return Err(io::Error::other("Child wait failed"));
        }
        let mut code = 0;
        check(GetExitCodeProcess(process.as_raw_handle(), &mut code))?;
        Ok(code)
    }
}
