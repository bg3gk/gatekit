//! Select the exact save archive for an observed engine transaction.
pub mod modules;
mod protection;
use crate::{Plan, checked, controller_parent, fail, player_name, resolve, validate_writable_file};
use gatekit_packages::{
    archive::Archive, changes::valid_uuid, lsf, path::windows_component as component,
};
pub use protection::{Protection, previous, recovery};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};

pub const VIEW: &str = "GameView/Workspace";
pub const PLAYER: &str = "Larian Studios/Baldur's Gate 3";

pub fn local_data(home: &Path) -> io::Result<PathBuf> {
    let base = home
        .parent()
        .ok_or_else(|| io::Error::other("Missing package directory"))?;
    let moniker = player_name(base)
        .map(OsString::from)
        .or_else(|| base.file_name().map(OsString::from))
        .ok_or_else(|| io::Error::other("Invalid package route"))?;
    Ok(home.join("AppData/Local/Packages").join(moniker).join("AC"))
}

/// Recover the player's existing data root from a verified in-process view.
/// Never provision a second container or depend on the controller's workspace.
fn runtime_player(view: &Path) -> io::Result<PathBuf> {
    let base = view
        .parent()
        .and_then(Path::parent)
        .filter(|base| base.join(VIEW) == view && player_name(base).is_some())
        .ok_or_else(|| io::Error::other("Missing private game view"))?;
    if !controller_parent(base, base.parent().unwrap())? {
        return Err(io::Error::other("Private player identity mismatch"));
    }
    Ok(local_data(&base.join("Home"))?.join(PLAYER))
}

/// Only an authenticated AppContainer plan has a private save route.
pub fn save_source(plan: &Plan) -> io::Result<SaveSource> {
    let view = plan
        .state
        .parent()
        .and_then(Path::parent)
        .filter(|view| plan.container_sid.is_some() && view.join("GateKit/Player") == plan.state)
        .ok_or_else(|| fail("No isolated save source"))?;
    let player = runtime_player(view)?;
    SaveSource::new(&player)
}

fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    files.sort();
    Ok(files)
}
fn extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case(ext))
}

pub fn slot(story: &Path, name: &str) -> io::Result<PathBuf> {
    component(name)?;
    let dir = story.join(name);
    if !checked(&dir)?.is_dir() || resolve(&dir)? != dir {
        return Err(fail("Choose the exact save folder name"));
    }
    Ok(dir)
}
pub fn archive_path(dir: &Path) -> io::Result<PathBuf> {
    let files = entries(dir)?
        .into_iter()
        .filter(|p| extension(p, "lsv"))
        .collect::<Vec<_>>();
    let [file] = files.as_slice() else {
        return Err(fail("Expected one LSV file in the slot"));
    };
    validate_writable_file(file)?;
    Ok(file.clone())
}

pub fn metadata(tree: &[lsf::Node]) -> io::Result<&BTreeMap<String, String>> {
    let mut matches = tree.iter().filter(|n| {
        n.name == "MetaData"
            && n.parent
                .is_some_and(|i| tree[i].name == "MetaData" && tree[i].parent.is_none())
    });
    let meta = matches
        .next()
        .ok_or_else(|| fail("Save is missing its metadata"))?;
    if matches.next().is_some() {
        return Err(fail("Ambiguous save metadata"));
    }
    Ok(&meta.attrs)
}
pub fn campaign(meta: &BTreeMap<String, String>) -> Option<String> {
    meta.get("GameSessionID")
        .filter(|s| valid_uuid(s))
        .map(|s| s.to_ascii_lowercase())
}

/// Exact archive selection for a transaction already observed in the game.
/// No lookup by timestamp, preview, most recent save or campaign is allowed.
pub struct SaveSource(PathBuf);

pub struct SaveRevision {
    pub campaign: String,
    pub game: String,
    /// This exact revision's native declarations. Malformed module metadata
    /// cannot authorize activation and must not hide unrelated owner records.
    pub modules: io::Result<Option<Vec<gatekit_packages::storage::Module>>>,
    pub digest: [u8; 32],
    path: PathBuf,
    version: String,
}

impl SaveRevision {
    /// Read on a worker. The old handle can survive a slot replacement.
    pub fn gatekit(&self) -> io::Result<Option<Vec<u8>>> {
        let file = shared(&self.path)?;
        if stamp(&file)? != self.version {
            return Err(fail("The selected save revision changed"));
        }
        let mut archive = Archive::from_file(file)?;
        let payload = lsf::gatekit_payload(&archive.read_bounded("Globals.lsf", 64 << 20)?)?;
        self.confirm()?;
        Ok(payload)
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn confirm(&self) -> io::Result<()> {
        if stamp(&shared(&self.path)?)? != self.version {
            return Err(fail("The selected save revision changed"));
        }
        Ok(())
    }
}

impl SaveSource {
    pub fn slot(&self, name: &str) -> io::Result<PathBuf> {
        slot(&self.0, name)
    }

    pub fn new(player: &Path) -> io::Result<Self> {
        let story = player.join("PlayerProfiles/Public/Savegames/Story");
        if !story.is_absolute() || resolve(&story)? != story {
            return Err(fail("Unexpected Story save route"));
        }
        Ok(Self(story))
    }

    /// Compare an opened file identity before and after a transaction.
    /// A missing archive is only valid for a new save, never for a load.
    pub fn version(&self, name: &str) -> io::Result<Option<String>> {
        let dir = match self.slot(name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            dir => dir?,
        };
        Ok(Some(stamp(&shared(&archive_path(&dir)?)?)?))
    }

    /// This hashes the complete LSV. Run only from a worker. The game can
    /// replace or delete the slot at any point, including during the hash.
    pub fn revision(&self, slot: &str, time: u64) -> io::Result<SaveRevision> {
        let dir = self.slot(slot)?;
        let path = archive_path(&dir)?;
        let mut file = shared(&path)?;
        let version = stamp(&file)?;
        let mut archive = Archive::from_file(file.try_clone()?)?;
        let nodes = lsf::decode(&archive.read_bounded("meta.lsf", 16 << 20)?)?;
        let meta = metadata(&nodes)?;
        let campaign = campaign(meta).ok_or_else(|| fail("Missing campaign identity"))?;
        let game = meta
            .get("GameID")
            .filter(|v| valid_uuid(v))
            .ok_or_else(|| fail("Missing save revision identity"))?
            .to_ascii_lowercase();
        if time == 0 || meta.get("SaveTime").and_then(|s| s.parse::<u64>().ok()) != Some(time) {
            return Err(fail("Engine time does not match the selected revision"));
        }
        let revision = SaveRevision {
            campaign,
            game,
            modules: modules::saved_modules(&nodes)
                .map(|list| list.as_deref().map(modules::observed)),
            digest: archive_digest(&mut file)?.into(),
            path,
            version,
        };
        revision.confirm()?;
        Ok(revision)
    }
}

pub fn archive_digest(file: &mut File) -> io::Result<sha2::digest::Output<Sha256>> {
    use std::io::Seek;
    let size = file.metadata()?.len();
    if size > 1 << 30 {
        return Err(fail("LSV exceeds the runtime snapshot limit"));
    }
    file.rewind()?;
    let mut hash = Sha256::new();
    if io::copy(&mut file.take(size + 1), &mut hash)? != size {
        return Err(fail("LSV changed during the snapshot"));
    }
    Ok(hash.finalize())
}

// Unlike the launch path, a browser must allow the renderer to replace a
// quicksave while it is open. Check the final handle path before reading,
// and recheck the directory entry and both file stamps before publishing.
pub fn shared(path: &Path) -> io::Result<File> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, GetFinalPathNameByHandleW,
    };
    let file = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    crate::validate_private_handle(&file, path)?;
    let mut name = vec![0u16; path.as_os_str().encode_wide().count() + 1];
    // The file owns the handle for the call. VOLUME_NAME_DOS and
    // FILE_NAME_NORMALIZED are both zero. They match resolve.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            name.as_mut_ptr(),
            name.len() as u32,
            0,
        )
    } as usize;
    if len == 0 || len >= name.len() {
        return Err(io::Error::last_os_error());
    }
    // BG3 writes .WebP sidecars. Only the extension can vary in case.
    let actual = PathBuf::from(std::ffi::OsString::from_wide(&name[..len]));
    if actual.parent() != path.parent()
        || !actual.as_os_str().eq_ignore_ascii_case(path.as_os_str())
    {
        return Err(fail("Save path changed"));
    }
    Ok(file)
}

pub fn stamp(file: &File) -> io::Result<String> {
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // Both the handle and the output structure live for this synchronous query.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let meta = file.metadata()?;
    Ok(format!(
        "{:x}.{:x}.{:x}.{:x}.{:x}",
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
        meta.last_write_time(),
        meta.len()
    ))
}
