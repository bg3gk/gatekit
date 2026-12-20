//! Publish one private document through a verified sibling file.
use crate::{fail, hold_route, validate_writable_file};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// Windows may return the same clock tick to several workers. Reserve each
// value once per process, even if the system clock moves backwards.
pub fn unique_stamp(elapsed: Duration) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = elapsed.as_nanos() as u64;
    NEXT.update(Ordering::Relaxed, Ordering::Relaxed, |n| n.max(now) + 1)
        .max(now)
}

/// A process-local, monotonic staging suffix. Still require exclusive
/// creation. The suffix alone can never establish ownership.
pub fn unique() -> io::Result<String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let stamp = unique_stamp(elapsed);
    Ok(format!("{stamp:x}-{:x}", std::process::id()))
}

#[test]
fn concurrent_workers_get_distinct_names_on_one_clock_tick() {
    let stamps = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| unique_stamp(Duration::from_secs(1))))
            .collect();
        workers
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
    });
    assert_eq!(stamps.len(), 8);
    assert!(unique_stamp(Duration::ZERO) > *stamps.last().unwrap());
}

pub fn move_new(staged: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(fail("Invalid artifact path containing NUL"));
        }
        units.push(0);
        Ok(units)
    }
    let from = wide(staged)?;
    let to = wide(destination)?;
    // Both NUL-terminated paths live through the call. The stage is a sibling,
    // so no copy or replacement flag is needed. One rename publishes the file.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn write_json(file: &Path, value: &impl Serialize) -> io::Result<()> {
    write_private(file, &serde_json::to_vec_pretty(value)?)
}

/// Replace mutable settings in a directory owned by the caller. A new
/// document must never overwrite a file created during publication.
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    publish_private(path, None, data, path.try_exists()?, || Ok(()))
}

/// Hold the newly created object through any rename and cleanup. No other
/// process may write it while the publisher owns this handle.
pub fn new_artifact(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_DELETE, FILE_SHARE_READ,
    };
    let file = File::options()
        .create_new(true)
        .write(true)
        .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_DELETE | FILE_SHARE_READ)
        .open(path)?;
    crate::validate_private_handle(&file, path)?;
    Ok(file)
}

pub fn confirm_artifact(file: &File, path: &Path) -> io::Result<()> {
    crate::validate_private_handle(file, path)?;
    if same_file::Handle::from_file(file.try_clone()?)? != same_file::Handle::from_path(path)? {
        return Err(fail(&format!("Staged file changed: {}", path.display())));
    }
    Ok(())
}

/// Flush a sibling file, confirm the active transaction and publish one
/// name. The caller holds the writer lease for mutable destinations.
/// Immutable snapshots use a non-replacing move even on duplicate events.
pub fn publish_private(
    path: &Path,
    stage_name: Option<&str>,
    data: &[u8],
    replace: bool,
    confirm: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    publish_private_with(path, stage_name, replace, confirm, |file| {
        file.write_all(data)
    })
}

/// Stream output directly into the sibling staging file. The callback
/// must finish the format and flush any private buffers before returning.
pub fn publish_private_with(
    path: &Path,
    stage_name: Option<&str>,
    replace: bool,
    confirm: impl FnOnce() -> io::Result<()>,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    let dir = path
        .parent()
        .ok_or_else(|| fail("Missing publication directory"))?;
    let _route = hold_route(dir)?;
    let stage = match stage_name {
        Some(name) => {
            // Staging names are internal ASCII temporary files. Require a
            // stem longer than four ASCII characters so it cannot designate a DOS device.
            if !name.strip_suffix(".tmp").is_some_and(|stem| {
                (5..=251).contains(&stem.len())
                    && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }) {
                return Err(fail("Invalid staging name"));
            }
            dir.join(name)
        }
        None => dir.join(format!(".gatekit-{}.tmp", unique()?)),
    };
    if path.as_os_str().eq_ignore_ascii_case(stage.as_os_str()) {
        return Err(fail("Publication requires a separate staging file"));
    }
    let mut file = new_artifact(&stage)?;
    let result = (|| {
        write(&mut file)?;
        file.sync_all()?;
        if replace {
            validate_writable_file(&path)?;
        }
        confirm()?;
        confirm_artifact(&file, &stage)?;
        if replace {
            // The Manager can hold a read snapshot with delete sharing.
            // Rust's NTFS replacement preserves that reader's old bytes.
            fs::rename(&stage, &path)
        } else {
            move_new(&stage, &path)
        }
    })();
    if result.is_err() {
        remove_artifact(file)?;
    }
    result
}

/// Open a private file exclusively for inspection and possible removal.
pub fn closed_artifact(path: &Path) -> Option<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    };
    let file = File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    crate::validate_private_handle(&file, path).ok()?;
    Some(file)
}

/// Mark a verified private file for deletion through its open handle.
/// The caller must establish ownership and exclude writers before calling.
pub fn remove_artifact(file: File) -> io::Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };
    let bytes = file.metadata()?.len();
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // Only this verified private handle is marked for deletion on close.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(bytes)
}
