//! A test-only desktop. This module never makes a desktop visible or handles input.
use std::{
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::{StationsAndDesktops::*, Threading::*},
    UI::WindowsAndMessaging::{
        CWF_CREATE_ONLY, WINSTA_CREATEDESKTOP, WINSTA_ENUMDESKTOPS, WINSTA_READATTRIBUTES,
        WSF_VISIBLE,
    },
};

pub fn run(check: fn(&str) -> io::Result<()>) -> io::Result<()> {
    // A fresh thread has no GUI objects, so it can attach to a separate desktop.
    std::thread::spawn(move || {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let name = format!("GateKit-Fixture-{}-{}", std::process::id(), time.as_nanos());
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // No handle inheritance. Request only the rights to create and inspect
        // fixture windows. No right to switch the input desktop is requested.
        let (original, desktop) = unsafe {
            let original = GetThreadDesktop(GetCurrentThreadId());
            if original.is_null() {
                return Err(io::Error::last_os_error());
            }
            let desktop = CreateDesktopW(
                wide.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS,
                ptr::null(),
            );
            (original, desktop)
        };
        if desktop.is_null() {
            return Err(io::Error::last_os_error());
        }
        struct Restore(HDESK, HDESK);
        impl Drop for Restore {
            fn drop(&mut self) {
                // Original is borrowed, private is owned. This thread's fixture
                // window has been destroyed before returning to the original.
                unsafe {
                    SetThreadDesktop(self.0);
                    CloseDesktop(self.1);
                }
            }
        }
        let _restore = Restore(original, desktop);
        // Bind only this thread. All handles remain live through the check.
        if unsafe { SetThreadDesktop(desktop) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let current = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        let mut receiving_input = 1i32;
        // UOI_IO returns a Win32 BOOL for the calling thread's actual desktop.
        if current.is_null()
            || unsafe {
                GetUserObjectInformationW(
                    current,
                    UOI_IO,
                    (&raw mut receiving_input).cast(),
                    size_of::<i32>() as u32,
                    ptr::null_mut(),
                )
            } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if receiving_input != 0 {
            return Err(io::Error::other(
                "Fixture desktop is receiving interactive input",
            ));
        }
        eprintln!(
            "Private capture fixture on {name}, input=false, start_ms={}",
            time.as_millis()
        );
        let result = check(&name);
        eprintln!(
            "Private capture fixture completed, end_ms={}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis()
        );
        result
    })
    .join()
    .map_err(|_| io::Error::other("Private capture fixture panicked"))?
}

fn current_name(desktop: HDESK) -> io::Result<String> {
    let mut name = [0u16; 256];
    let mut length = 0;
    // Windows writes at most the given size in bytes; name is UTF-16 with a terminating NUL.
    if unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let length = name
        .iter()
        .position(|v| *v == 0)
        .ok_or(io::Error::other("Desktop name too long"))?;
    String::from_utf16(&name[..length]).map_err(io::Error::other)
}

fn launch_fixture(name: &str, test: &str) -> io::Result<()> {
    launch_in_job(name, test, None)
}

fn launch_in_job(name: &str, test: &str, job: Option<&OwnedHandle>) -> io::Result<()> {
    let app: Vec<u16> = std::env::current_exe()?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut desktop: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // argv[0] carries the exact expected private desktop name. lpApplicationName
    // selects this test harness; callers cannot supply an executable or arguments.
    let mut command: Vec<u16> = format!("{name} --exact private_fixture::{test} --ignored")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: desktop.as_mut_ptr(),
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // All UTF-16 buffers stay valid, command is mutable. No inherited handles,
    // extra console or UI access to the user's desktop are requested.
    if unsafe {
        CreateProcessW(
            app.as_ptr(),
            command.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_NO_WINDOW | if job.is_some() { CREATE_SUSPENDED } else { 0 },
            ptr::null(),
            ptr::null(),
            &startup,
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // CreateProcessW returned two independent owned handles.
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
    let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
    let handle = process.as_raw_handle();
    if let Some(job) = job {
        // Configure the inert child's job before any user code runs. On failure,
        // terminate exclusively the suspended child created by this call.
        let assigned = unsafe {
            windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(
                job.as_raw_handle(),
                handle,
            )
        };
        if assigned == 0 || unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            let error = io::Error::last_os_error();
            unsafe {
                TerminateProcess(handle, 1);
                WaitForSingleObject(handle, 5_000);
            }
            return Err(io::Error::other(format!(
                "{}: {error}",
                if assigned == 0 {
                    "Job assignment"
                } else {
                    "Resume"
                }
            )));
        }
    }
    if unsafe { WaitForSingleObject(handle, 15_000) } != WAIT_OBJECT_0 {
        // A timeout affects only the specific fixture process just created.
        unsafe {
            TerminateProcess(handle, 1);
            WaitForSingleObject(handle, 5_000);
        }
        return Err(io::Error::other("Private child fixture did not finish"));
    }
    let mut code = 0;
    if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if code != 0 {
        return Err(io::Error::other(format!(
            "Private child {} ({test}) exit {code}",
            info.dwProcessId
        )));
    }
    eprintln!("Fixture child {} verified desktop {name}", info.dwProcessId);
    Ok(())
}

#[test]
fn spawned_capture() -> io::Result<()> {
    run(|name| launch_fixture(name, "child"))
}

#[test]
#[ignore = "Opt-in inactive-desktop job access fixture"]
fn ui_restricted_job() -> io::Result<()> {
    use windows_sys::Win32::System::JobObjects::*;
    run(|name| {
        // Fresh, unnamed, non-inheritable job; the caller is never a member.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let limits = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                | JOB_OBJECT_UILIMIT_HANDLES
                | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS,
        };
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicUIRestrictions,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        eprintln!(
            "Configured private fixture job UI restrictions {:#x}",
            limits.UIRestrictionsClass
        );
        launch_in_job(name, "ui_restricted_child", Some(&job))
    })
}

#[test]
#[ignore = "Run only by the opt-in private-desktop job fixture"]
fn ui_restricted_child() -> io::Result<()> {
    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::WINSTA_WRITEATTRIBUTES;
    let name = verify_child_desktop()?;
    let mut limits = JOBOBJECT_BASIC_UI_RESTRICTIONS::default();
    // NULL selects the calling process's job. Only request handles and close
    // them immediately. Do not act on the input desktop or station.
    if unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectBasicUIRestrictions,
            (&raw mut limits).cast(),
            size_of_val(&limits) as u32,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mask = JOB_OBJECT_UILIMIT_DESKTOP
        | JOB_OBJECT_UILIMIT_HANDLES
        | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS;
    if limits.UIRestrictionsClass != mask {
        return Err(io::Error::other("Wrong fixture limits"));
    }
    let station_name: Vec<u16> = "WinSta0\0".encode_utf16().collect();
    let desk = unsafe { OpenInputDesktop(0, 0, DESKTOP_WRITEOBJECTS) };
    let desk_error = if desk.is_null() {
        io::Error::last_os_error().raw_os_error()
    } else {
        unsafe {
            CloseDesktop(desk);
        }
        None
    };
    let station =
        unsafe { OpenWindowStationW(station_name.as_ptr(), 0, WINSTA_WRITEATTRIBUTES as u32) };
    let station_error = if station.is_null() {
        io::Error::last_os_error().raw_os_error()
    } else {
        unsafe {
            CloseWindowStation(station);
        }
        None
    };
    use std::io::Write;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(format!("{name}-job.txt"));
    let mut file = std::fs::File::create_new(path)?;
    writeln!(
        file,
        "desktop={name} UOI_IO=false job_mask={mask:#x}\nOpenInputDesktop(DESKTOP_WRITEOBJECTS) error={desk_error:?}\nOpenWindowStationW(WinSta0, WINSTA_WRITEATTRIBUTES) error={station_error:?}"
    )
}

fn verify_station(station: HWINSTA, expected: &str) -> io::Result<()> {
    let mut flags = USEROBJECTFLAGS::default();
    // UOI_FLAGS initializes USEROBJECTFLAGS. Only a station with WSF_VISIBLE
    // clear can be the deliberately noninteractive render station.
    if station.is_null()
        || current_name(station)? != expected
        || unsafe {
            GetUserObjectInformationW(
                station,
                UOI_FLAGS,
                (&raw mut flags).cast(),
                size_of::<USEROBJECTFLAGS>() as u32,
                ptr::null_mut(),
            )
        } == 0
        || flags.dwFlags & WSF_VISIBLE as u32 != 0
    {
        return Err(io::Error::other(
            "Station is visible or identity was not verified",
        ));
    }
    Ok(())
}

fn verify_child_desktop() -> io::Result<String> {
    let expected = std::env::args().next().unwrap_or_default();
    let desktop = if let Some((station, name)) = expected.split_once('\\') {
        verify_station(unsafe { GetProcessWindowStation() }, station)?;
        name
    } else {
        &expected
    };
    let current = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    if !expected.starts_with("GateKit-Fixture-")
        || current.is_null()
        || current_name(current)? != desktop
    {
        return Err(io::Error::other(
            "Child did not start on the requested private desktop",
        ));
    }
    let mut input = 1i32;
    if unsafe {
        GetUserObjectInformationW(
            current,
            UOI_IO,
            (&raw mut input).cast(),
            size_of::<i32>() as u32,
            ptr::null_mut(),
        )
    } == 0
        || input != 0
    {
        return Err(io::Error::other(
            "Child desktop is receiving input or could not be verified",
        ));
    }
    Ok(expected)
}

#[test]
#[ignore = "Run by the private desktop parent with an explicit startup desktop"]
fn child() -> io::Result<()> {
    verify_child_desktop()?;
    crate::profile_shot::tests::check_window_readback()
}

#[test]
#[ignore = "Opt-in probe: some standard users lack permission to create window stations"]
fn station_capture() -> io::Result<()> {
    run(|name| launch_fixture(name, "station_broker"))
}

#[test]
#[ignore = "Dedicated private process required for changing its own window station"]
fn station_broker() -> io::Result<()> {
    let private = verify_child_desktop()?;
    let result = run_station_broker(&private);
    if let Err(error) = &result {
        use std::io::Write;
        let log = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("{private}-error.txt"));
        std::fs::File::create_new(log)?.write_all(error.to_string().as_bytes())?;
    }
    result
}

fn run_station_broker(private: &str) -> io::Result<()> {
    let original = unsafe { GetProcessWindowStation() };
    let name = format!("{private}-Station");
    let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let access = (WINSTA_CREATEDESKTOP | WINSTA_ENUMDESKTOPS | WINSTA_READATTRIBUTES) as u32;
    // The OS owns the process's original station. CREATE_ONLY refuses an existing
    // name. No caller-supplied permissions or shared/inheritable handles.
    let station =
        unsafe { CreateWindowStationW(name_w.as_ptr(), CWF_CREATE_ONLY, access, ptr::null()) };
    if station.is_null() {
        return Err(io::Error::other(format!(
            "CreateWindowStationW: {}",
            io::Error::last_os_error()
        )));
    }
    let result = (|| {
        verify_station(station, &name)?;
        if unsafe { SetProcessWindowStation(station) } == 0 {
            return Err(io::Error::other(format!(
                "SetProcessWindowStation: {}",
                io::Error::last_os_error()
            )));
        }
        let desktop_name: Vec<u16> = "Research\0".encode_utf16().collect();
        let desktop = unsafe {
            CreateDesktopW(
                desktop_name.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS,
                ptr::null(),
            )
        };
        if desktop.is_null() {
            return Err(io::Error::other(format!(
                "CreateDesktopW: {}",
                io::Error::last_os_error()
            )));
        }
        let result = launch_fixture(&format!("{name}\\Research"), "child");
        unsafe {
            CloseDesktop(desktop);
        }
        result
    })();
    // This dedicated broker has no user-facing window. The child has finished.
    unsafe {
        SetProcessWindowStation(original);
        CloseWindowStation(station);
    }
    result
}
