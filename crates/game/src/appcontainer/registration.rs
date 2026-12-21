//! Windows requires a registered SID at process creation. Keep its proof in
//! the controller's read-only root, outside the renderer's writable trees.
use super::{VIEW, pin_directory, platform::*, workspace_name};
use crate::{packages, process_job, profile, profile_shot::pin, validate_private_handle};
use gatekit_session::player_name;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{Storage::FileSystem::*, System::Threading::GetCurrentProcess};

const MARKER: &str = "registration.txt";

/// Callers hold the named workspace and game view locks through retirement.
/// Drop only releases handles. An interrupted controller can leave its
/// renderer running, so only explicit, quiescent recovery may delete a SID.
pub(crate) struct Registration {
    base: PathBuf,
    name: String,
    sid: String,
    _root: File,
    marker: Option<File>,
}

fn quiet(base: &Path) -> io::Result<()> {
    if !process_job::can_restore()
        || (process_job::occupied(&base.join(VIEW))?
            && !process_job::contains(unsafe { GetCurrentProcess() }).unwrap_or(false))
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Cannot change a Windows registration while the private view has active writers",
        ));
    }
    Ok(())
}

pub(super) fn folder_id(folder: &Path) -> io::Result<String> {
    let file = pin(folder, true)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // Query the pinned, non-reparse directory rather than trusting its name.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    Ok(format!(
        "{:08x}{:08x}{:08x}{:08x}{:08x}",
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
        info.ftCreationTime.dwHighDateTime,
        info.ftCreationTime.dwLowDateTime,
    ))
}

fn open_marker(path: &Path) -> io::Result<File> {
    let file = File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    validate_private_handle(&file, path)?;
    Ok(file)
}

fn read_marker(file: &mut File) -> io::Result<String> {
    let mut proof = String::new();
    file.rewind()?;
    file.take(1024).read_to_string(&mut proof)?;
    Ok(proof)
}

fn parse<'a>(proof: &'a str, header: &str) -> io::Result<&'a str> {
    proof
        .strip_prefix(header)
        .filter(|id| hex(id, 40))
        .ok_or_else(|| io::Error::other("Invalid Windows registration proof"))
}

fn delete_marker(file: &File) -> io::Result<()> {
    // Never unlink a replacement by pathname, even during recovery.
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    check(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    })
}

fn finish_retirement(marker: &File, package: Option<Package>) -> io::Result<()> {
    if let Some(package) = package {
        check_cache(&package.folder)?;
        package.delete_verified()?;
    }
    delete_marker(marker)
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn cache_stem(stem: &str) -> bool {
    let (guid, gpu) = stem
        .split_once("_VEN_")
        .map_or((stem, None), |(g, v)| (g, Some(v)));
    let mut parts = guid.split('-');
    if ![8, 4, 4, 4, 12]
        .into_iter()
        .all(|n| parts.next().is_some_and(|s| hex(s, n)))
        || parts.next().is_some()
    {
        return false;
    }
    let Some(gpu) = gpu else { return true };
    let Some((vendor, gpu)) = gpu.split_once("&DEV_") else {
        return false;
    };
    let Some((device, gpu)) = gpu.split_once("&SUBSYS_") else {
        return false;
    };
    let Some((subsystem, revision)) = gpu.split_once("&REV_") else {
        return false;
    };
    hex(vendor, 4) && hex(device, 4) && (hex(subsystem, 4) || hex(subsystem, 8)) && hex(revision, 2)
}

fn cache_file(path: &Path) -> io::Result<bool> {
    let Some((stem, kind)) = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.split_once(".dxcache"))
    else {
        return Ok(false);
    };
    if !cache_stem(stem) || !matches!(kind, "" | "-wal" | "-shm") {
        return Ok(false);
    }
    let mut file = pin(path, false)?;
    validate_private_handle(&file, path)?;
    if !kind.is_empty() {
        // Never accept an orphaned sidecar. The walk verifies the database
        // header independently regardless of enumeration order.
        let database = path.with_file_name(format!("{stem}.dxcache"));
        if !database.try_exists()? || !crate::checked(&database)?.is_file() {
            return Ok(false);
        }
    }
    let mut header = [0u8; 16];
    file.read_exact(&mut header)?;
    Ok(match kind {
        "" => &header == b"SQLite format 3\0",
        "-wal" => {
            matches!(
                u32::from_be_bytes(header[..4].try_into().unwrap()),
                0x377f0682 | 0x377f0683
            ) && header[4..8] == [0x00, 0x2d, 0xe2, 0x18]
        }
        "-shm" => header[..8] == [0x18, 0xe2, 0x2d, 0, 0, 0, 0, 0],
        _ => false,
    })
}

// Windows can record failed trust-list downloads in the OS registration
// even when all game folders point into the workspace. Recognize only the
// observed empty pairs. Never discard a payload or an orphaned component.
const TRUST_LISTS: [&str; 3] = [
    "http://ctldl.windowsupdate.com/msdownload/update/v3/static/trustedr/en/authrootstl.cab",
    "http://ctldl.windowsupdate.com/msdownload/update/v3/static/trustedr/en/disallowedcertstl.cab",
    "http://ctldl.windowsupdate.com/msdownload/update/v3/static/trustedr/en/pinrulesstl.cab",
];

fn empty_trust_cache(cache: &Path, path: &Path) -> io::Result<bool> {
    let root = cache.join("Microsoft/CryptnetUrlCache");
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Ok(false);
    };
    if !hex(name, 32)
        || !["Content", "MetaData"]
            .iter()
            .any(|dir| path == root.join(dir).join(name))
    {
        return Ok(false);
    }
    let private_file = |dir: &Path, name: &str| -> io::Result<File> {
        let path = dir.join(name);
        let file = pin(&path, false)?;
        validate_private_handle(&file, &path)?;
        Ok(file)
    };
    let _route = gatekit_session::hold_route(&root)?;
    let _content = pin(&root.join("Content"), true)?;
    let _metadata = pin(&root.join("MetaData"), true)?;
    let content = private_file(&root.join("Content"), name)?;
    if content.metadata()?.len() != 0 {
        return Ok(false);
    }
    let mut metadata = private_file(&root.join("MetaData"), name)?;
    let mut data = [0u8; 302];
    let size = metadata.metadata()?.len();
    if !(118..=data.len() as u64).contains(&size) {
        return Ok(false);
    }
    let data = &mut data[..size as usize];
    metadata.read_exact(data)?;
    if data[..12] != [112, 0, 0, 0, 1, 1, 2, 32, 1, 0, 0, 0]
        || data[12..16] != ((size - 116) as u32).to_le_bytes()
        || data[84..116] != [0; 32]
    {
        return Ok(false);
    }
    Ok(TRUST_LISTS.iter().any(|url| {
        url.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .eq(data[116..].iter().copied())
    }))
}

/// Windows creates graphics and network caches in the real AC root.
/// Reject any other files, links and still-open writers before OS cleanup.
pub(super) fn check_cache(folder: &Path) -> io::Result<()> {
    let cache = folder.join("AC");
    let mut pending = vec![folder.to_owned()];
    while let Some(dir) = pending.pop() {
        let _pin = pin(&dir, true)?;
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if crate::checked(&path)?.is_dir() {
                pending.push(path);
            } else if !(dir == cache && cache_file(&path)?) && !empty_trust_cache(&cache, &path)? {
                return Err(io::Error::other(format!(
                    "Unexpected data retained in Windows package: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

impl Registration {
    fn open(name: &str, base: &Path) -> io::Result<Self> {
        let invalid = || io::Error::other("Registration owner mismatch");
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        let workspace = base.parent().and_then(Path::parent).ok_or_else(invalid)?;
        if player_name(base).as_deref() != Some(name)
            || profile::resolve(base)? != base
            || workspace_name(workspace, &owner)? != name
        {
            return Err(invalid());
        }
        let expected = Package::ephemeral(name)?;
        let sid = unsafe { sid_string(expected.sid)? };
        let root = pin_directory(base, &owner, &sid, false)?;
        let path = base.join("owner.txt");
        let owner = pin(&path, false)?;
        validate_private_handle(&owner, &path)?;
        let mut text = String::new();
        owner.take(1024).read_to_string(&mut text)?;
        if text != format!("GateKit Player v1\n{name}\n{sid}\n") {
            return Err(invalid());
        }
        let marker = match open_marker(&base.join(MARKER)) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Self {
            base: base.into(),
            name: name.into(),
            sid,
            _root: root,
            marker,
        })
    }

    /// Recover under the same workspace and view locks as a normal launch.
    /// An absent marker never authorizes a change to Windows state.
    pub(crate) fn recover(name: &str, base: &Path) -> io::Result<()> {
        Self::open(name, base)?.retire()
    }

    pub(crate) fn acquire(name: &str, base: &Path) -> io::Result<Self> {
        let mut this = Self::open(name, base)?;
        quiet(base)?;
        this.retire()?;
        // Creation must succeed from an absent OS profile. A matching name
        // alone never grants ownership of an existing registration.
        let mut package = Package::register(name.into())?;
        let id = folder_id(&package.folder)?;
        let path = base.join(MARKER);
        let proof = format!("{}{id}", this.header());
        packages::write_new(&path, |f| f.write_all(proof.as_bytes()))?;
        let mut marker = open_marker(&path)?;
        if read_marker(&mut marker)? != proof {
            return Err(io::Error::other("Windows registration proof changed"));
        }
        package.active = false;
        this.marker = Some(marker);
        Ok(this)
    }

    pub(crate) fn home(&self, base: &Path) -> io::Result<PathBuf> {
        if base != self.base || self.marker.is_none() {
            return Err(io::Error::other("Inactive private profile registration"));
        }
        Ok(base.join("Home"))
    }

    fn header(&self) -> String {
        format!("GateKit registration v3\n{}\n{}\n", self.name, self.sid)
    }

    pub(crate) fn retire(&mut self) -> io::Result<()> {
        let header = self.header();
        let Some(file) = &mut self.marker else {
            return Ok(());
        };
        quiet(&self.base)?;
        let proof = read_marker(file)?;
        let id = parse(&proof, &header)?;
        let folder = Package::location(&self.name)?;
        // A prior crash may have followed Windows cleanup but preceded
        // removal of the marker. Never adopt a newly created directory.
        let package = if folder.try_exists()? {
            let package = Package::existing(&self.name)?;
            if unsafe { sid_string(package.sid)? } != self.sid || folder_id(&package.folder)? != id
            {
                return Err(io::Error::other("Windows package identity has changed"));
            }
            Some(package)
        } else {
            unregistered(&folder, &self.sid)?;
            None
        };
        finish_retirement(file, package)?;
        self.marker = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn already_removed_package_retires_the_receipt() -> io::Result<()> {
        let target = profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
        let path = target.join(format!("registration-{}.txt", profile::unique()?));
        let proof = b"registration receipt";
        packages::write_new(&path, |file| file.write_all(proof))?;
        let marker = open_marker(&path)?;
        finish_retirement(&marker, None)?;
        drop(marker);
        assert!(!path.try_exists()?);
        Ok(())
    }

    #[test]
    fn recovery_requires_the_matching_directory_id() -> io::Result<()> {
        let header = "GateKit registration v3\nprofile\nsid\n";
        let id = "9".repeat(40);
        let proof = format!("{header}{id}");
        assert_eq!(parse(&proof, header)?, id);
        assert!(parse(&proof, "another profile").is_err());
        for invalid in ["", "123", &format!("{id}\n"), &"z".repeat(40)] {
            assert!(parse(&format!("{header}{invalid}"), header).is_err());
        }
        Ok(())
    }

    #[test]
    fn strict_cache_identifiers() {
        let guid = "F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768";
        assert!(cache_stem(guid));
        assert!(cache_stem(&format!(
            "{guid}_VEN_10DE&DEV_2684&SUBSYS_40E4&REV_A1"
        )));
        assert!(!cache_stem(&format!(
            "{guid}_VEN_10DE&DEV_2684&SUBSYS_40E4&REV_A1_"
        )));
        assert!(!cache_stem(&format!(
            "{guid}_VEN_10DE&DEV_2684&SUBSYS_40E4"
        )));
        assert!(!cache_stem(&guid[1..]));
        assert!(!cache_stem(&guid.replace('F', "G")));
    }

    #[test]
    fn only_empty_windows_trust_cache_pairs_can_retire() -> io::Result<()> {
        let root = profile::resolve(std::env::current_exe()?.parent().unwrap())?
            .join(format!("trust-cache-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let cache = root.join("AC/Microsoft/CryptnetUrlCache");
        let name = "0123456789ABCDEF0123456789ABCDEF";
        let content = cache.join("Content").join(name);
        let metadata = cache.join("MetaData").join(name);
        fs::create_dir_all(content.parent().unwrap())?;
        fs::create_dir_all(metadata.parent().unwrap())?;
        fs::write(&content, [])?;
        assert!(check_cache(&root).is_err());
        for url in TRUST_LISTS {
            let mut data = vec![0u8; 116];
            data[..12].copy_from_slice(&[112, 0, 0, 0, 1, 1, 2, 32, 1, 0, 0, 0]);
            data[12..16].copy_from_slice(&(2 * (url.len() as u32 + 1)).to_le_bytes());
            data.extend(url.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            fs::write(&metadata, &data)?;
            check_cache(&root)?;
            let writer = File::options().write(true).open(&metadata)?;
            assert!(check_cache(&root).is_err());
            drop(writer);
            fs::write(&content, [1])?;
            assert!(check_cache(&root).is_err());
            fs::write(&content, [])?;
            data[116] ^= 1;
            fs::write(&metadata, data)?;
            assert!(check_cache(&root).is_err());
        }
        fs::remove_dir_all(root)
    }

    fn check_cache_layout(root: &Path) -> io::Result<()> {
        let cache = root.join("AC");
        fs::create_dir_all(cache.join("Temp"))?;
        let name =
            "6F75932F-7DFC-4FB0-B4B8-12DE1AC415DA_VEN_10DE&DEV_2684&SUBSYS_40E4&REV_A1.dxcache";
        let db = cache.join(name);
        let wal = cache.join(format!("{name}-wal"));
        let shm = cache.join(format!("{name}-shm"));
        fs::write(&wal, b"\x37\x7f\x06\x82\x00\x2d\xe2\x18\0\0\x10\0\0\0\0\0")?;
        assert!(check_cache(root).is_err());
        fs::write(&shm, b"\x18\xe2\x2d\0\0\0\0\0\0\0\0\0\x01\0\0\x10")?;
        fs::write(&db, b"SQLite format 3\0")?;
        check_cache(root)?;
        let writer = File::options().write(true).open(&db)?;
        assert!(check_cache(root).is_err());
        drop(writer);
        fs::write(&db, b"unrelated data!!")?;
        assert!(check_cache(root).is_err());
        fs::write(&db, b"SQLite format 3\0")?;
        fs::write(cache.join("Temp").join(name), b"SQLite format 3\0")?;
        assert!(check_cache(root).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "Registers and retires one temporary Windows AppContainer"]
    fn exclusive_crash_recovery() -> io::Result<()> {
        let temp = profile::resolve(std::env::current_exe()?.parent().unwrap())?
            .join(format!("fixture-{}", profile::unique()?));
        let created = match fs::create_dir(&temp) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e),
        };
        assert_eq!(profile::resolve(&temp)?, temp);
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        let root = temp.join(format!("registration-{}", profile::unique()?));
        directory(&root, &owner, "")?;
        fs::write(root.join("workspace.id"), profile::unique()?)?;
        File::create_new(root.join("session.lock"))?;
        let name = workspace_name(&root, &owner)?;
        let package = Package::ephemeral(&name)?;
        let sid = unsafe { sid_string(package.sid)? };
        let folder = Package::location(&name)?;
        unregistered(&folder, &sid)?;
        let base = root
            .join("AC")
            .join(name.strip_prefix("gatekit.player.").unwrap());
        fs::create_dir(root.join("AC"))?;
        directory(&base, &owner, &format!("(A;OICI;GRGX;;;{sid})"))?;
        fs::write(
            base.join("owner.txt"),
            format!("GateKit Player v1\n{name}\n{sid}\n"),
        )?;
        let view = base.join(VIEW);
        fs::create_dir_all(&view)?;
        fs::write(view.join("workspace.id"), profile::unique()?)?;
        File::create_new(view.join("session.lock"))?;
        let locks = (profile::lock(&root)?, profile::lock(&view)?);
        let marker = base.join(MARKER);
        assert!(Registration::acquire("gatekit.player.other", &base).is_err());
        let lease = Registration::acquire(&name, &base)?;
        assert_eq!(lease.home(&base)?, base.join("Home"));
        assert!(lease.home(&root).is_err());
        assert!(Registration::acquire(&name, &base).is_err());
        drop(lease);
        let first = folder_id(&folder)?;
        let proof = fs::read(&marker)?;
        fs::write(&marker, b"invalid")?;
        assert!(Registration::acquire(&name, &base).is_err());
        assert_eq!(first, folder_id(&folder)?);
        fs::write(&marker, proof)?;
        Registration::recover(&name, &base)?;
        unregistered(&folder, &sid)?;
        assert!(!marker.try_exists()?);
        Registration::recover(&name, &base)?;
        let mut recovered = Registration::acquire(&name, &base)?;
        assert_ne!(first, folder_id(&folder)?);
        recovered.retire()?;
        recovered.retire()?;
        drop((recovered, locks));
        unregistered(&folder, &sid)?;
        assert!(!marker.try_exists()?);
        check_cache_layout(&root.join("Synthetic"))?;
        assert_eq!(profile::resolve(&root)?, root);
        assert_eq!(root.parent(), Some(temp.as_path()));
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(root)?;
        if created && fs::read_dir(&temp)?.next().is_none() {
            fs::remove_dir(temp)?;
        }
        Ok(())
    }
}
