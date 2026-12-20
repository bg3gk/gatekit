//! Checks for quiescent, locally owned Windows workspace directories.
use std::{
    fs, io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_STANDARD_INFO,
    FileStandardInfo, GetFileInformationByHandleEx,
};

pub fn checked(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !(metadata.is_dir() || metadata.is_file())
    {
        return Err(io::Error::other(format!(
            "Unsupported link or special file: {}",
            path.display()
        )));
    }
    Ok(metadata)
}

/// Check the opened file itself. The caller must control its parent path while
/// subsequently opening the file for mutation.
pub fn validate_writable_file(path: &Path) -> io::Result<()> {
    private_allocation(path).map(drop)
}

pub fn private_allocation(path: &Path) -> io::Result<u64> {
    let file = fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    handle_allocation(&file, path)
}

/// Verify the exact opened object, including when the caller holds a profile lock.
pub fn validate_private_handle(file: &fs::File, path: &Path) -> io::Result<()> {
    handle_allocation(file, path).map(drop)
}

pub fn handle_allocation(file: &fs::File, path: &Path) -> io::Result<u64> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(format!(
            "Expected a regular private file: {}",
            path.display()
        )));
    }
    let mut info = FILE_STANDARD_INFO::default();
    // The handle and output structure stay valid for this synchronous call.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.NumberOfLinks != 1 {
        return Err(io::Error::other(format!(
            "Writable mapping contains a hard-linked file: {}",
            path.display()
        )));
    }
    info.AllocationSize.try_into().map_err(io::Error::other)
}

/// Reject aliases before treating the tree as private. The caller manages
/// concurrent writers and must keep external programs from replacing paths.
pub fn validate_tree(root: &Path, writable: bool) -> io::Result<()> {
    for parent in root.ancestors() {
        if !restricted_parent(root, parent)? {
            checked(parent)?;
        }
    }
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if checked(&path)?.is_dir() {
                pending.push(path);
            } else if writable {
                validate_writable_file(&path)?;
            }
        }
    }
    Ok(())
}
use crate::fail;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::Write,
    os::windows::ffi::OsStringExt,
    path::{Component, PathBuf, Prefix},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};

pub fn digest(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

// Only the controller can read all ancestors. It pins the complete route
// before spawning BG3. The child independently checks the SID boundary and
// still opens and validates the container root itself and every descendant.
pub fn restricted_parent(target: &Path, path: &Path) -> io::Result<bool> {
    use std::path::{Component, Prefix};
    if !path.is_absolute() || !target.starts_with(path) {
        return Ok(false);
    }
    if path.parent().is_none() {
        return Ok(
            matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
                && crate::current_sid()?.is_some(),
        );
    }
    crate::controller_parent(target, path)
}

/// Check the supplied route before canonicalization can hide a profile alias.
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    for part in absolute.ancestors() {
        if !restricted_parent(&absolute, part)? {
            checked(part)?;
        }
    }
    fs::canonicalize(absolute)
}
// Open the route from the drive root down. Keep each directory alive without
// delete sharing while still allowing atomic publication of its children.
pub fn hold_route(path: &Path) -> io::Result<Vec<fs::File>> {
    if !path.is_absolute()
        || path
            .components()
            .any(|p| p == std::path::Component::ParentDir)
    {
        return Err(fail(
            "Expected an absolute Player directory without traversal",
        ));
    }
    let mut held = Vec::new();
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if restricted_parent(path, part)? {
            continue;
        }
        let handle = fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(part)?;
        let meta = handle.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(fail(&format!(
                "Expected a private directory at {}",
                part.display()
            )));
        }
        held.push(handle);
    }
    Ok(held)
}
// Hold the selected component without write or delete sharing.
pub fn pin(path: &Path, directory: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    if directory {
        opts.access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || directory != meta.is_dir() {
        return Err(io::Error::other(format!(
            "Unexpected file type or reparse point: {}",
            path.display()
        )));
    }
    Ok(file)
}

/// A canonical Windows path can carry a verbatim prefix. The process image
/// returned by QueryFullProcessImageNameW normally uses a drive letter.
pub fn drive_path(path: &Path) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    let path = std::path::absolute(path)?;
    match path.components().next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => Ok(path),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_)) => {
            let plain =
                OsString::from_wide(&path.as_os_str().encode_wide().skip(4).collect::<Vec<_>>());
            std::path::absolute(plain)
        }
        _ => Err(io::Error::other("Expected a local drive profile path")),
    }
}

pub fn pin_profile(path: &Path) -> io::Result<(PathBuf, Vec<File>)> {
    let path = drive_path(path)?;
    // NTFS needs write sharing on the common parent to rename a sibling
    // directory. Hold ancestors against replacement, reserving the stricter
    // read-only pin for this endpoint and the files verified beneath it.
    let mut held = path
        .parent()
        .map(hold_route)
        .transpose()?
        .unwrap_or_default();
    held.push(pin(&path, true)?);
    Ok((path, held))
}
// Mark incomplete writes for deletion by the OS, including process failure.
// Only a synchronized complete file becomes durable in the staging folder.
pub fn write_new(target: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_GENERIC_WRITE, FileDispositionInfo,
        SetFileInformationByHandle,
    };
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .access_mode(FILE_GENERIC_WRITE | DELETE)
        .open(target)?;
    let handle = file.as_raw_handle();
    let mark = |delete| {
        let info = FILE_DISPOSITION_INFO { DeleteFile: delete };
        // The exclusively owned file and disposition buffer outlive this call.
        let sent = unsafe {
            SetFileInformationByHandle(
                handle,
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if sent == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    mark(true)?;
    write(&mut file)?;
    file.flush()?;
    file.sync_all()?;
    mark(false)
}
