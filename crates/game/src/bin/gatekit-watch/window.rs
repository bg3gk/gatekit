//! A bounded notification window. All roots are armed before the start receipt.
use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::{FindCloseChangeNotification, FindFirstChangeNotificationW},
    System::Threading::{WaitForMultipleObjects, WaitForSingleObject},
};

struct Root {
    path: PathBuf,
    handle: HANDLE,
}

impl Root {
    fn open(path: PathBuf) -> io::Result<Self> {
        let encoded: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // The canonical, NUL-terminated directory path lives through this
        // synchronous registration. The returned handle is retained until Drop.
        let handle = unsafe { FindFirstChangeNotificationW(encoded.as_ptr(), 1, 0x15f) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { path, handle })
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // This handle has a single owner and is no longer in an active wait.
        unsafe {
            FindCloseChangeNotification(self.handle);
        }
    }
}

fn now_ms() -> io::Result<u128> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis())
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let output = PathBuf::from(
        args.next()
            .ok_or_else(|| io::Error::other("Supply NEW_LOG DURATION_MS ROOT..."))?,
    );
    let ms = args
        .next()
        .and_then(|s| s.to_str()?.parse::<u32>().ok())
        .filter(|n| (1..u32::MAX).contains(n))
        .ok_or_else(|| io::Error::other("Expected a finite positive duration"))?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let mut roots = Vec::new();
    for arg in args {
        let path = fs::canonicalize(arg)?;
        if parent.starts_with(&path) || roots.iter().any(|r: &Root| r.path == path) {
            return Err(io::Error::other(
                "Use distinct roots and keep the log outside them",
            ));
        }
        roots.push(Root::open(path)?);
    }
    if roots.is_empty() || roots.len() > 64 {
        return Err(io::Error::other("Supply one to 64 directories"));
    }
    let mut log = fs::File::create_new(output)?;
    let mut pending: Vec<usize> = (0..roots.len()).collect();
    for root in &roots {
        writeln!(log, "WATCH\t{}", root.path.display())?;
    }
    let start = Instant::now();
    let duration = Duration::from_millis(u64::from(ms));
    writeln!(log, "ARMED\t{}\t{} ms", now_ms()?, ms)?;
    log.flush()?;
    while start.elapsed() < duration && !pending.is_empty() {
        let handles: Vec<_> = pending.iter().map(|&i| roots[i].handle).collect();
        let remaining = duration.saturating_sub(start.elapsed()).as_millis().max(1) as u32;
        // All handles are live, distinct change-notification objects. No other
        // thread closes or rearms them while this bounded wait is in progress.
        let event =
            unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, remaining) };
        if event == WAIT_TIMEOUT {
            continue;
        }
        if event == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        let i = event.wrapping_sub(WAIT_OBJECT_0) as usize;
        if i >= handles.len() {
            return Err(io::Error::other(
                "Unexpected change notification wait result",
            ));
        }
        let root = &roots[pending.remove(i)];
        writeln!(log, "CHANGED\t{}\t{}", now_ms()?, root.path.display())?;
        log.flush()?;
    }
    // Anything already signalled remains signalled, including a final event
    // arriving as the deadline is reached. A change has no PID attribution.
    for i in pending {
        let root = &roots[i];
        let state = match unsafe { WaitForSingleObject(root.handle, 0) } {
            WAIT_OBJECT_0 => "CHANGED",
            WAIT_TIMEOUT => "QUIET",
            _ => return Err(io::Error::last_os_error()),
        };
        writeln!(log, "{state}\t{}\t{}", now_ms()?, root.path.display())?;
    }
    writeln!(
        log,
        "END\t{}\t{} us",
        now_ms()?,
        start.elapsed().as_micros()
    )?;
    log.sync_all()
}
