use super::*;
use std::ptr::null_mut;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
fn text(path: &Path) -> io::Result<&str> {
    let s = path
        .to_str()
        .ok_or_else(|| err("Expected a Unicode installation directory"))?;
    Ok(s.strip_prefix(r"\\?\").unwrap_or(s))
}
pub(super) fn available(root: &Path) -> io::Result<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let folder = root
        .ancestors()
        .find(|p| p.is_dir())
        .ok_or_else(|| err("Missing destination volume"))?;
    let path = wide(text(folder)?);
    let mut available = 0;
    // Query space available to this user, including any volume quota.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, null_mut(), null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

/// A transaction can move this particular file, but another writer
/// must not be able to modify it between verification and rollback.
pub(super) fn transaction_file(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
    };
    let file = File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    crate::validate_private_handle(&file, path)?;
    Ok(file)
}

/// An unclean shutdown can leave the name behind. Only an exclusive,
/// verified handle denotes a live installer. Never request deletion before
/// checking the handle, including when the existing file appears empty.
pub(super) fn publication_lock(root: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    };
    let path = root.join(".gatekit-install.lock");
    let created = File::options()
        .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path);
    let (file, ours) = match created {
        Ok(file) => (file, true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (
            File::options()
                .read(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&path)?,
            false,
        ),
        Err(e) => return Err(e),
    };
    crate::validate_private_handle(&file, &path)?;
    if file.metadata()?.len() != 0 {
        return Err(err("Unexpected data in the installation lock"));
    }
    // An empty pre-existing file cannot prove ownership. Only arrange
    // deletion for a name created by this installer, on its final close.
    if ours {
        crate::profiles::remove_artifact(file.try_clone()?)?;
    }
    Ok(file)
}

/// Pass the process birth time across the update handoff. Reused PIDs
/// cannot keep a previous owner's temporary files alive.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateOwner {
    pid: u32,
    created: u64,
}

impl std::fmt::Display for UpdateOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.pid, self.created)
    }
}

impl std::str::FromStr for UpdateOwner {
    type Err = io::Error;
    fn from_str(text: &str) -> io::Result<Self> {
        let invalid = || err("Invalid update process identity");
        let (pid, created) = text.split_once(':').ok_or_else(invalid)?;
        let value = Self {
            pid: pid.parse().map_err(|_| invalid())?,
            created: created.parse().map_err(|_| invalid())?,
        };
        if value.pid == 0 || value.created == 0 || value.to_string() != text {
            return Err(invalid());
        }
        Ok(value)
    }
}

impl UpdateOwner {
    pub fn child(process: &std::process::Child) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        Ok(Self {
            pid: process.id(),
            created: crate::launch::creation_time(process.as_raw_handle())?,
        })
    }

    pub fn current() -> io::Result<Self> {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        Ok(Self {
            pid: std::process::id(),
            created: crate::launch::creation_time(unsafe { GetCurrentProcess() })?,
        })
    }

    fn running(self, wait: bool) -> io::Result<bool> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::{
            Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{
                INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                WaitForSingleObject,
            },
        };
        if self.pid == 0 || self.created == 0 || (wait && self == Self::current()?) {
            return Err(err("Invalid update process identity"));
        }
        let raw = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                self.pid,
            )
        };
        if raw.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                return Ok(false);
            }
            return Err(error);
        }
        let owner = unsafe { OwnedHandle::from_raw_handle(raw) };
        if crate::launch::creation_time(owner.as_raw_handle())? != self.created {
            return Ok(false);
        }
        match unsafe { WaitForSingleObject(owner.as_raw_handle(), if wait { INFINITE } else { 0 }) }
        {
            WAIT_OBJECT_0 => Ok(false),
            WAIT_TIMEOUT if !wait => Ok(true),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn active(self) -> io::Result<bool> {
        self.running(false)
    }

    /// Only a detached installer or cleanup helper may wait for its parent.
    pub fn wait(self) -> io::Result<()> {
        self.running(true).map(drop)
    }

    pub(super) fn pid(self) -> u32 {
        self.pid
    }
}
