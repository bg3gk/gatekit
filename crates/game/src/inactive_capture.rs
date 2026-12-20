use crate::Target;
use std::{io, ptr, thread};
use windows_sys::Win32::System::{StationsAndDesktops::*, Threading::GetCurrentThreadId};

pub(super) fn require_inactive(desktop: HDESK) -> io::Result<()> {
    let mut active = 1i32;
    // UOI_IO writes a BOOL. The caller holds the desktop handle throughout this query.
    if unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_IO,
            (&raw mut active).cast(),
            size_of::<i32>() as u32,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if active != 0 {
        return Err(io::Error::other(
            "Requested desktop is receiving user input",
        ));
    }
    Ok(())
}

pub(super) fn inspect<T>(
    name: &str,
    operation: impl FnOnce() -> io::Result<T> + Send,
) -> io::Result<T>
where
    T: Send,
{
    inspect_window(name, false, operation)
}

pub(super) fn inspect_window<T>(
    name: &str,
    winrt: bool,
    operation: impl FnOnce() -> io::Result<T> + Send,
) -> io::Result<T>
where
    T: Send,
{
    thread::scope(|scope| {
        scope
            .spawn(|| {
                let wide: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
                // This fresh worker has no windows or hooks. Only its own thread
                // desktop changes. No switch-desktop access is requested.
                let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
                if original.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let private = unsafe {
                    OpenDesktopW(
                        wide.as_ptr(),
                        0,
                        0,
                        DESKTOP_READOBJECTS
                            | DESKTOP_ENUMERATE
                            | if winrt { DESKTOP_CREATEWINDOW } else { 0 },
                    )
                };
                if private.is_null() {
                    return Err(io::Error::last_os_error());
                }
                // Return to the borrowed original before closing our private handle.
                struct Guard(HDESK, HDESK);
                impl Drop for Guard {
                    fn drop(&mut self) {
                        unsafe {
                            SetThreadDesktop(self.0);
                            CloseDesktop(self.1);
                        }
                    }
                }
                let _guard = Guard(original, private);
                require_inactive(private)?;
                if unsafe { SetThreadDesktop(private) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                let current = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
                if current.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let mut actual = [0u16; 256];
                // The name query writes a NUL-terminated wide string into our local buffer.
                if unsafe {
                    GetUserObjectInformationW(
                        current,
                        UOI_NAME,
                        actual.as_mut_ptr().cast(),
                        size_of_val(&actual) as u32,
                        ptr::null_mut(),
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let len = actual
                    .iter()
                    .position(|ch| *ch == 0)
                    .ok_or_else(|| io::Error::other("Unterminated desktop name"))?;
                if !actual[..len].iter().copied().eq(name.encode_utf16()) {
                    return Err(io::Error::other("Capture worker desktop identity mismatch"));
                }
                require_inactive(current)?;
                let result = operation()?;
                require_inactive(current)?;
                Ok(result)
            })
            .join()
            .map_err(|_| io::Error::other("Inactive capture worker panicked"))?
    })
}

impl Target {
    pub fn close_trace_window(&self, session: &str) -> io::Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let name = self.trace_desktop(session)?;
        inspect(&name, || {
            // The worker desktop has been verified inactive. Window handles
            // are borrowed and the held target process is checked before posting.
            let window = crate::session_window::renderer(self.pid())?;
            self.check_window(window)?;
            if unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })?;
        println!(
            "Posted close request to verified trace renderer PID {} on {name}",
            self.pid()
        );
        Ok(())
    }

    /// Run on a fresh worker assigned to the pinned session's inactive desktop.
    /// The object's input state and the worker's desktop identity are checked.
    pub fn on_inactive_desktop<T: Send>(
        &self,
        session: &str,
        operation: impl FnOnce() -> io::Result<T> + Send,
    ) -> io::Result<T> {
        let name = self.session_desktop(session)?;
        let result = inspect_window(&name, true, operation)?;
        println!(
            "Inactive operation session={session} desktop={name} input_before=false input_after=false"
        );
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn private_observer_attaches_to_the_named_inactive_fixture() -> std::io::Result<()> {
        crate::private_fixture::run(|name| super::inspect(name, || Ok(())))
    }
}
