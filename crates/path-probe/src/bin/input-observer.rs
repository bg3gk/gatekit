//! Passive sampling on the observer's original desktop, with no console allocation.
#![windows_subsystem = "windows"]

use std::{
    env,
    error::Error,
    fs::File,
    io::{self, Write},
    mem::size_of,
    ptr, thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, POINT, RECT},
    System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
    UI::{
        Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
        WindowsAndMessaging::*,
    },
};

fn object_name(object: HANDLE) -> io::Result<String> {
    if object.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = 0;
    // UOI_NAME reports the required byte count when given an empty buffer.
    unsafe {
        GetUserObjectInformationW(object, UOI_NAME, ptr::null_mut(), 0, &mut bytes);
    }
    if bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut name = vec![0u16; (bytes as usize).div_ceil(2)];
    // The caller retains the object for the call. The buffer spans at least 'bytes' bytes.
    if unsafe {
        GetUserObjectInformationW(
            object,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(&name)
        .trim_end_matches('\0')
        .escape_default()
        .to_string())
}

fn input_name() -> io::Result<String> {
    // Read-only, non-inheritable desktop handle. Closing it releases our reference only.
    let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if desktop.is_null() {
        return Err(io::Error::last_os_error());
    }
    let name = object_name(desktop);
    if unsafe { CloseDesktop(desktop) } == 0 {
        return Err(io::Error::last_os_error());
    }
    name
}

fn record(file: &mut File, phase: &str, start: Instant) -> Result<(), Box<dyn Error>> {
    let tick = start.elapsed().as_micros();
    let utc_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    // These lookups borrow Win32-owned handles belonging to this process/thread.
    let station = object_name(unsafe { GetProcessWindowStation() })?;
    let thread_desktop = object_name(unsafe { GetThreadDesktop(GetCurrentThreadId()) })?;
    let first = input_name()?;
    // No window handle is retained. The owner can exit between the HWND and PID reads.
    let foreground = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    let tid = if foreground.is_null() {
        0
    } else {
        unsafe { GetWindowThreadProcessId(foreground, &mut pid) }
    };
    let mut cursor = POINT::default();
    let mut clip = RECT::default();
    let mut input = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // The three synchronous queries only fill the initialized local output structures.
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if unsafe { GetClipCursor(&mut clip) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if unsafe { GetLastInputInfo(&mut input) } == 0 {
        return Err("GetLastInputInfo failed".into());
    }
    let last = input_name()?;
    writeln!(
        file,
        "{phase}\t{utc_ms}\t{tick}\t{station}\t{thread_desktop}\t{first}\t{last}\t{foreground:p}\t{pid}\t{tid}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        cursor.x, cursor.y, clip.left, clip.top, clip.right, clip.bottom, input.dwTime
    )?;
    file.flush()?;
    if first != thread_desktop || last != first {
        return Err("Observer and input desktop differ".into());
    }
    if foreground.is_null() || tid == 0 {
        return Err("Foreground window identity unavailable".into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [path, duration, interval] = args.as_slice() else {
        return Err("Supply NEW_TSV DURATION_MS INTERVAL_MS".into());
    };
    let duration = Duration::from_millis(duration.parse()?);
    let interval = Duration::from_millis(interval.parse()?);
    if duration.is_zero() || interval.is_zero() || interval > duration {
        return Err("Expected 0 < interval <= duration".into());
    }
    let mut file = File::create_new(path)?;
    writeln!(
        file,
        "phase\tunix_ms\telapsed_us\tstation\tthread_desktop\tinput_before\tinput_after\tforeground_hwnd\tforeground_pid\tforeground_tid\tcursor_x\tcursor_y\tclip_left\tclip_top\tclip_right\tclip_bottom\tlast_input_tick"
    )?;
    let start = Instant::now();
    let mut phase = "start";
    let mut missing = 0usize;
    loop {
        if let Err(error) = record(&mut file, phase, start) {
            // A foreground owner can temporarily disappear when Windows changes
            // windows or desktops. Preserve the rest of the requested interval.
            // A failed evidence write still terminates the observation.
            writeln!(file, "gap\t{}\t{error}", start.elapsed().as_micros())?;
            file.flush()?;
            missing += 1;
        }
        if phase == "end" {
            return if missing == 0 {
                Ok(())
            } else {
                Err(
                    format!("Observation interval completed with {missing} incomplete samples")
                        .into(),
                )
            };
        }
        thread::sleep(interval.min(duration.saturating_sub(start.elapsed())));
        phase = if start.elapsed() >= duration {
            "end"
        } else {
            "sample"
        };
    }
}
