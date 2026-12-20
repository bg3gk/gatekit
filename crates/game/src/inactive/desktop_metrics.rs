//! Measure the actual Manager executable without switching the user's desktop.
use super::*;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, HWND, LPARAM},
    System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
    UI::WindowsAndMessaging::*,
};

struct Search {
    pid: u32,
    hwnd: HWND,
}

#[test]
#[ignore = "requires Manager built with visual-tests and a test home"]
fn private_gallery() -> io::Result<()> {
    let path =
        PathBuf::from(env::var_os("GATEKIT_TEST_MANAGER").expect("Set GATEKIT_TEST_MANAGER"))
            .canonicalize()?;
    let home = PathBuf::from(env::var_os("GATEKIT_HOME").expect("Specify a test catalog"))
        .canonicalize()?;
    let _ = env::var("GATEKIT_PREVIEW").expect("Specify a gallery");
    let mut private = Desktop::create()?;
    private.diagnostic_stdio = true;
    let report = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(private.name());
    let mut command = Command::new(&path);
    command.current_dir(&home);
    let mut child = Renderer::spawn(&mut command, Some(&private), &report)?;
    let result = unsafe { WaitForSingleObject(child.as_raw_handle(), 120000) };
    for ext in ["stdout", "stderr"] {
        let path = report.with_extension(ext);
        println!("{}", std::fs::read_to_string(&path)?);
        if result == WAIT_OBJECT_0 {
            std::fs::remove_file(path)?;
        }
    }
    assert_eq!(
        result,
        WAIT_OBJECT_0,
        "Manager PID {} did not finish",
        child.id()
    );
    assert!(child.wait()?.success());
    private.verify()
}
unsafe extern "system" fn visible(hwnd: HWND, param: LPARAM) -> i32 {
    let state = unsafe { &mut *(param as *mut Search) };
    let mut owner = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut owner);
    }
    if owner == state.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
        let mut name = [0; 64];
        let n = unsafe { GetWindowTextW(hwnd, name.as_mut_ptr(), 64) };
        if String::from_utf16_lossy(&name[..n as usize]).contains("GateKit") {
            state.hwnd = hwnd;
            return 0;
        }
    }
    1
}
fn counters(child: &Renderer) -> io::Result<(u64, u64, u64)> {
    let mut io = IO_COUNTERS::default();
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    let handle = child.as_raw_handle();
    if unsafe { GetProcessTimes(handle, &mut start, &mut end, &mut kernel, &mut user) } == 0
        || unsafe { GetProcessIoCounters(handle, &mut io) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Ok((
        ticks(kernel) + ticks(user),
        io.ReadTransferCount,
        io.WriteTransferCount,
    ))
}

mod shell;

fn responsive_window(private: &Desktop, pid: u32, start: Instant) -> io::Result<usize> {
    private.on_thread(move || {
        let mut state = Search {
            pid,
            hwnd: ptr::null_mut(),
        };
        while start.elapsed() < Duration::from_secs(20) {
            unsafe {
                EnumWindows(Some(visible), (&mut state as *mut Search) as LPARAM);
            }
            if !state.hwnd.is_null()
                && unsafe {
                    SendMessageTimeoutW(
                        state.hwnd,
                        WM_NULL,
                        0,
                        0,
                        SMTO_ABORTIFHUNG,
                        500,
                        ptr::null_mut(),
                    )
                } != 0
            {
                return Ok(state.hwnd as usize);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("No responsive window for PID {pid}"),
        ))
    })
}

#[test]
#[ignore = "requires a Manager executable and a dedicated test catalog"]
fn responsive_manager() -> io::Result<()> {
    let path =
        PathBuf::from(env::var_os("GATEKIT_TEST_MANAGER").expect("Set GATEKIT_TEST_MANAGER"))
            .canonicalize()?;
    let home = PathBuf::from(env::var_os("GATEKIT_HOME").expect("Specify a test catalog"))
        .canonicalize()?;
    let private = Desktop::create()?;
    let mut command = Command::new(&path);
    command.current_dir(&home).env_remove("GATEKIT_PREVIEW");
    let start = Instant::now();
    let mut child = Renderer::spawn(&mut command, Some(&private), &home)?;
    let pid = child.id();
    let raw = responsive_window(&private, pid, start)?;
    let responsive = start.elapsed();
    std::thread::sleep(Duration::from_secs(4));
    let initial = counters(&child)?;
    let idle = Instant::now();
    std::thread::sleep(Duration::from_secs(5));
    let final_counts = counters(&child)?;
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // Compare resident and private committed bytes at the same idle boundary.
    if unsafe {
        K32GetProcessMemoryInfo(child.as_raw_handle(), (&raw mut memory).cast(), memory.cb)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    println!(
        "working_set={} private_bytes={} peak_working_set={}",
        memory.WorkingSetSize, memory.PrivateUsage, memory.PeakWorkingSetSize
    );
    println!(
        "process_to_responsive_hwnd_ms={:.2} idle_ms={} cpu_ms={:.3} read_bytes={} write_bytes={}",
        responsive.as_secs_f64() * 1000.,
        idle.elapsed().as_millis(),
        (final_counts.0 - initial.0) as f64 / 10000.,
        final_counts.1 - initial.1,
        final_counts.2 - initial.2
    );
    private.on_thread(move || {
        let mut owner = 0;
        unsafe {
            GetWindowThreadProcessId(raw as HWND, &mut owner);
        }
        assert_eq!(owner, pid);
        assert_ne!(unsafe { PostMessageW(raw as HWND, WM_CLOSE, 0, 0) }, 0);
        Ok(())
    })?;
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 10000) },
        WAIT_OBJECT_0
    );
    assert!(child.wait()?.success());
    private.verify()
}
