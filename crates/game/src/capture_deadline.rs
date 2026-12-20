//! Bound synchronous Win32 painting in the standalone capture CLI.
use std::{
    io,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

/// Standalone CLI opt-in. A stalled readback ends the calling process with
/// code 124. Call only around reading a single frame, before writing evidence.
/// Embedded callers can use Target::window_frame without a process watchdog.
pub fn with_cli_capture_deadline<T>(operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    run(Duration::from_secs(5), operation)
}

/// Standalone diagnostic watchdog. A timeout terminates only the calling CLI.
/// Keep publication outside the callback so aborted observations leave no receipt.
pub fn with_cli_observation_deadline<T>(
    timeout: Duration,
    operation: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    run(timeout, operation)
}

fn run<T>(timeout: Duration, operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    thread::scope(|scope| {
        let start = Instant::now();
        let (done, receiver) = mpsc::channel::<()>();
        thread::Builder::new()
            .name("window-readback-timeout".into())
            .spawn_scoped(scope, move || {
                if receiver.recv_timeout(timeout.saturating_sub(start.elapsed()))
                    == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    timeout_exit();
                }
            })?;
        let frame = operation();
        if start.elapsed() >= timeout {
            timeout_exit();
        }
        drop(done);
        frame
    })
}

fn timeout_exit() -> ! {
    // PrintWindow has no cancellation API. Only this standalone observer is
    // terminated. It has not started publishing the resulting image.
    unsafe {
        TerminateProcess(GetCurrentProcess(), 124);
    }
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, process::Command, ptr};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    #[test]
    #[ignore = "Subprocess reading the stalled inert window on its private desktop"]
    fn capture_stalled_window() -> io::Result<()> {
        let desktop = env::var("GATEKIT_STALLED_DESKTOP").map_err(io::Error::other)?;
        let hwnd = env::var("GATEKIT_STALLED_HWND")
            .map_err(io::Error::other)?
            .parse::<usize>()
            .map_err(io::Error::other)?;
        crate::inactive_capture::inspect(&desktop, || {
            run(Duration::from_millis(400), || {
                crate::screenshot(hwnd as _, 64, 48)
            })?;
            Err(io::Error::other(
                "Stalled window unexpectedly completed painting",
            ))
        })
    }

    fn check_stall(name: &str) -> io::Result<()> {
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        // Created and destroyed on this same thread, on its private inactive desktop.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                64,
                48,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            let mut child = Command::new(env::current_exe()?)
                .args([
                    "--exact",
                    "capture_deadline::tests::capture_stalled_window",
                    "--ignored",
                    "--nocapture",
                ])
                .env("GATEKIT_STALLED_DESKTOP", name)
                .env("GATEKIT_STALLED_HWND", (hwnd as usize).to_string())
                .spawn()?;
            let start = Instant::now();
            // Withhold this thread's message pump while the observer requests remote painting.
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if start.elapsed() >= Duration::from_secs(4) {
                    child.kill()?;
                    child.wait()?;
                    return Err(io::Error::other(
                        "Observer did not enforce its readback deadline",
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(status.code(), Some(124));
            // The fixture still owns the same window, and can paint it synchronously.
            assert_eq!(
                &with_cli_capture_deadline(|| crate::screenshot(hwnd, 64, 48))?[..2],
                b"BM"
            );
            println!(
                "Stalled observer exited 124 after {:?}; original fixture repainted",
                start.elapsed()
            );
            Ok(())
        })();
        if unsafe { DestroyWindow(hwnd) } == 0 {
            return Err(io::Error::last_os_error());
        }
        assert!(with_cli_capture_deadline(|| crate::screenshot(hwnd, 64, 48)).is_err());
        result
    }

    #[test]
    fn deadline_ends_observer_and_preserves_stalled_window() -> io::Result<()> {
        crate::private_fixture::run(check_stall)
    }
}
