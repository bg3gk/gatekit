//! File-use checks for isolation tests. Start with [`FileUsers`] to hold
//! a Restart Manager registration for a single path.
use std::{io, os::windows::ffi::OsStrExt, path::Path, ptr::null};
use windows_sys::Win32::{Foundation::ERROR_MORE_DATA, System::RestartManager::*};

pub struct FileUsers(u32);
impl Drop for FileUsers {
    fn drop(&mut self) {
        // This query owns its Restart Manager registration for one explicit file.
        unsafe { RmEndSession(self.0) };
    }
}

pub struct Holder {
    pub pid: u32,
    pub started_filetime: u64,
    pub name: String,
}

impl FileUsers {
    pub fn register(path: &Path) -> io::Result<Self> {
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut session = 0;
        let mut key = [0u16; 33];
        // The 32-character session key has a final NUL slot. No external service is started.
        check(unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) })?;
        let query = Self(session);
        // The full NUL-terminated filename is borrowed only for this registration.
        check(unsafe { RmRegisterResources(query.0, 1, &wide.as_ptr(), 0, null(), 0, null()) })?;
        Ok(query)
    }
    pub fn holders(&self) -> io::Result<Vec<Holder>> {
        let mut apps = vec![RM_PROCESS_INFO::default(); 16];
        for _ in 0..8 {
            let mut count = apps.len() as u32;
            let (mut needed, mut reasons) = (0, 0);
            // count is the number of writable records in the provided array.
            let status = unsafe {
                RmGetList(
                    self.0,
                    &mut needed,
                    &mut count,
                    apps.as_mut_ptr(),
                    &mut reasons,
                )
            };
            if status == ERROR_MORE_DATA {
                if needed > 65536 {
                    return Err(io::Error::other("File user list exceeds limit"));
                }
                apps.resize(needed as usize, RM_PROCESS_INFO::default());
                continue;
            }
            check(status)?;
            return Ok(apps[..count as usize]
                .iter()
                .map(|app| {
                    let start = app.Process.ProcessStartTime;
                    let end = app
                        .strAppName
                        .iter()
                        .position(|c| *c == 0)
                        .unwrap_or(app.strAppName.len());
                    Holder {
                        pid: app.Process.dwProcessId,
                        started_filetime: (u64::from(start.dwHighDateTime) << 32)
                            | u64::from(start.dwLowDateTime),
                        name: String::from_utf16_lossy(&app.strAppName[..end]),
                    }
                })
                .collect());
        }
        Err(io::Error::other("File user list kept changing"))
    }
}
fn check(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}
