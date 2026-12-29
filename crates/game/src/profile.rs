use super::{checked, digest, fail};
use std::fs::{self, File};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

pub const INSTALL_MARKER: &str = "gatekit-shared-install";
const EXECUTABLES: [&str; 2] = ["bin/bg3_dx11.exe", "bin/bg3.exe"];
const WORKSPACE_DIRS: &[&str] = &["AC", "GateKit", "Sessions"];
const VIEW_DIRS: &[&str] = &["GateKit", "Sessions"];
const PRIVATE_DIRS: [&str; 5] = [
    "Home/AppData/Local/Larian Studios/Baldur's Gate 3/Mods",
    "Home/AppData/Local/Larian Studios/Baldur's Gate 3/PlayerProfiles/Public/Savegames/Story",
    "GateKit",
    "Temp",
    "Sessions",
];

pub use gatekit_session::publication::{unique, unique_stamp};
pub use gatekit_session::{resolve, restricted_parent};

pub(crate) fn manifest(source: &Path) -> io::Result<String> {
    let mut result = format!(
        "{INSTALL_MARKER}\n{}\n",
        source
            .to_str()
            .ok_or_else(|| fail("Non-Unicode install path"))?
    );
    checked(&source.join("bin"))?;
    for relative in EXECUTABLES {
        let executable = source.join(relative);
        checked(&executable)?;
        result.push_str(&digest(&executable)?);
        result.push('\n');
    }
    Ok(result)
}

pub fn create(source: &Path, destination: &Path) -> io::Result<()> {
    create_layout(source, destination, &PRIVATE_DIRS)
}

/// BG3 owns its home under the protected root. The controller needs only
/// package state and launch receipts before the first game process exists.
pub(crate) fn create_workspace(source: &Path, destination: &Path) -> io::Result<()> {
    create_layout(source, destination, WORKSPACE_DIRS)
}

pub(crate) fn player_workspace(game: &Path, root: &Path) -> bool {
    root.parent()
        .is_some_and(|p| p == game.join("GateKit/Profiles"))
}

// A game-local view must belong to a verified profile under GateKit/Profiles.
pub(crate) fn player_view(game: &Path, root: &Path) -> io::Result<bool> {
    let Some(owner) = root
        .ancestors()
        .nth(4)
        .filter(|p| player_workspace(game, p))
    else {
        return Ok(false);
    };
    crate::appcontainer::owns_view(owner, root, game)
}

fn create_layout(source: &Path, destination: &Path, dirs: &[&str]) -> io::Result<()> {
    let source = fs::canonicalize(source)?;
    let name = destination
        .file_name()
        .ok_or_else(|| fail("Missing profile name"))?;
    let parent = destination
        .parent()
        .ok_or_else(|| fail("Missing profile parent"))?;
    let parent = resolve(if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    })?;
    let destination = parent.join(name);
    let mut layout = dirs;
    for ancestor in parent.ancestors() {
        if same_file::is_same_file(ancestor, &source)? {
            let reserved = if dirs == WORKSPACE_DIRS {
                player_workspace(&source, &destination)
            } else {
                player_view(&source, &destination)?
            };
            if !reserved {
                return Err(fail("Profile overlaps the game installation"));
            }
        }
        if ancestor.join(".gatekit-profile-pending").try_exists()? {
            return Err(fail("Profile overlaps an unfinished workspace"));
        }
        if ancestor.join("shared-install.txt").try_exists()? {
            if dirs != PRIVATE_DIRS
                || !crate::appcontainer::owns_view(ancestor, &destination, &source)?
            {
                return Err(fail("Profile overlaps another profile"));
            }
            layout = VIEW_DIRS;
        }
    }
    if destination.try_exists()? {
        return Err(fail("Profile destination already occupied"));
    }
    let pin = manifest(&source)?;
    let id = unique()?;
    // CreateDirectory reserves this name without replacing a concurrent
    // writer. On NTFS even an unrelated reader of a descendant can prevent
    // renaming a populated directory. Publish only the verification record.
    fs::create_dir(&destination)?;
    let _directory = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(
            FILE_FLAG_OPEN_REPARSE_POINT
                | windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
        )
        .open(&destination)?;
    checked(&destination)?;
    let pending = destination.join(".gatekit-profile-pending");
    let mut record = File::create_new(&pending)?;
    use io::Write;
    record.write_all(pin.as_bytes())?;
    record.sync_all()?;
    for relative in layout {
        fs::create_dir_all(destination.join(relative))?;
    }
    File::create_new(destination.join("session.lock"))?;
    let mut identity = File::create_new(destination.join("workspace.id"))?;
    identity.write_all(id.as_bytes())?;
    identity.sync_all()?;
    drop(record);
    crate::move_new(&pending, &destination.join("shared-install.txt"))
}

/// Read the recorded route as data only. A disconnected drive must not
/// prevent access to the profile, and this path cannot authorize launch.
pub fn recorded_source(profile: &Path) -> io::Result<PathBuf> {
    parse_pin(&read_pin(profile)?)
}

pub(crate) fn read_pin(profile: &Path) -> io::Result<String> {
    checked(profile)?;
    let path = profile.join("shared-install.txt");
    crate::validate_writable_file(&path)?;
    fs::read_to_string(path)
}

pub(crate) fn parse_pin(pin: &str) -> io::Result<PathBuf> {
    let mut lines = pin.lines();
    let invalid = || fail("Invalid shared installation record");
    if lines.next() != Some(INSTALL_MARKER) {
        return Err(invalid());
    }
    let source = PathBuf::from(lines.next().ok_or_else(invalid)?);
    if !source.is_absolute()
        || !matches!(source.components().next(), Some(std::path::Component::Prefix(p))
            if matches!(p.kind(), std::path::Prefix::VerbatimDisk(_)))
        || !EXECUTABLES.iter().all(|_| {
            lines
                .next()
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        })
        || lines.next().is_some()
    {
        return Err(invalid());
    }
    Ok(source)
}

pub fn verify(profile: &Path) -> io::Result<PathBuf> {
    let pin = read_pin(profile)?;
    let source = parse_pin(&pin)?;
    if resolve(&source)? != source || manifest(&source)? != pin {
        return Err(fail(
            "The installation changed. Verify the game and refresh this profile.",
        ));
    }
    verify_layout(profile)?;
    Ok(source)
}

pub(crate) fn verify_layout(profile: &Path) -> io::Result<()> {
    let dirs = if profile.join("AC").try_exists()? {
        WORKSPACE_DIRS
    } else if crate::appcontainer::Container::from_view(profile)?.is_some() {
        VIEW_DIRS
    } else {
        &PRIVATE_DIRS
    };
    for relative in dirs {
        let path = profile.join(relative);
        for ancestor in path.ancestors().take_while(|p| p.starts_with(profile)) {
            if !checked(ancestor)?.is_dir() {
                return Err(fail("Missing private directory"));
            }
        }
    }
    Ok(())
}

/// Open a zero-length private lease without following links. The caller
/// holds the directory route and acquires the lock on this same handle.
pub fn lease_file(path: &Path, writable: bool, create: bool) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .write(writable)
        .create(create)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    crate::validate_private_handle(&file, path)?;
    if file.metadata()?.len() != 0 {
        return Err(fail(&format!(
            "Unexpected data in profile lease {}",
            path.display()
        )));
    }
    Ok(file)
}

fn launch_file(root: &Path, create: bool) -> io::Result<File> {
    let gate = root.join("GateKit");
    resolve(&gate)?;
    lease_file(&gate.join("launching"), create, create)
}

/// Only the worker holding the workspace lease may publish startup.
/// A power loss can leave a delete-on-close file on disk. Windows releases
/// the lock with the process, even when cleanup never runs.
pub(crate) fn begin_launch(root: &Path) -> io::Result<File> {
    let file = launch_file(root, true)?;
    file.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => {
            io::Error::new(io::ErrorKind::WouldBlock, "Launch already in progress")
        }
        fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

pub(crate) fn launching(root: &Path) -> io::Result<bool> {
    let file = match launch_file(root, false) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

pub fn lock(profile: &Path) -> io::Result<File> {
    let profile = &resolve(profile)?;
    let path = profile.join("session.lock");
    // Keep the lock's directory entry fixed throughout admission.
    let file = lease_file(&path, true, false)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("Profile already in use: {}", profile.display()),
            ));
        }
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    if crate::process_job::occupied(profile)? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!(
                "Profile still has active game processes: {}",
                profile.display()
            ),
        ));
    }
    crate::appcontainer::recover_registration(profile)?;
    // All writers, including import, refresh and deployment, must see the
    // same recovered profile. A conflict keeps both copies and bars writes.
    let state = profile.join("GateKit");
    if state.try_exists()? {
        resolve(&state)?;
        if !profile.join("AC").try_exists()?
            && crate::appcontainer::Container::from_view(profile)?.is_none()
        {
            crate::launch::players::recover(profile)?;
        }
        if state.join("transaction").try_exists()? {
            crate::project::recover(profile)?;
        }
    }
    Ok(file)
}
