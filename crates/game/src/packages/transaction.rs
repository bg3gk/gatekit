//! Publish one package on the library volume. The receipts file is the
//! commit point. Unknown occupants are never adopted or removed.
use super::{source::Inventory, *};
use std::{
    fs::{self, File},
    os::windows::fs::OpenOptionsExt,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

pub(super) fn lock(state: &Path) -> io::Result<File> {
    let path = state.join("packages.lock");
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)?;
    crate::validate_private_handle(&file, &path)?;
    file.try_lock().map_err(|e| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("Package state is busy: {e}"),
        )
    })?;
    Ok(file)
}

#[cfg(test)]
use gatekit_session::packages::ready;

const RECEIPTS: &str = "receipts.json";
const JOURNAL: &str = "transaction.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    tree_hash: String,
    folder: String,
    archive: bool,
    digest: String,
}
type Receipts = BTreeMap<String, Receipt>;

/// Retiring the read-only session view requires proof of ownership and of
/// unchanged contents. New runtime rules only apply to the active selection.
pub(crate) fn projected(mods: &Path) -> io::Result<BTreeMap<String, (PathBuf, String)>> {
    let library = Library::open(mods)?;
    let mut result = BTreeMap::new();
    let mut expected = BTreeSet::new();
    for (id, receipt) in &library.receipts {
        let old = library.previous(id)?;
        let root = library.target(&old)?;
        expected.insert(root.clone());
        result.insert(id.clone(), (root, receipt.digest.clone()));
    }
    for entry in fs::read_dir(&library.mods)? {
        let path = entry?.path();
        if path != library.state && !expected.remove(&path) {
            return Err(invalid("Unmanaged entry in projected GateKitMods"));
        }
    }
    if !expected.is_empty() {
        return Err(invalid("Missing projected package"));
    }
    Ok(result)
}

pub fn managed(mods: &Path, package: &Package) -> io::Result<bool> {
    let path = mods.join(".gatekit").join(RECEIPTS);
    if !path.try_exists()? {
        return Ok(false);
    }
    let receipts: Receipts = json(&crate::profile::resolve(&path)?)?;
    let Some(receipt) = receipts.get(&package.manifest.id) else {
        return Ok(false);
    };
    folder_name(&receipt.folder)?;
    let dir = if receipt.archive {
        let Some(dir) = catalog::archive_directory(mods)? else {
            return Ok(false);
        };
        dir
    } else {
        mods.to_owned()
    };
    Ok(package.root == dir.join(&receipt.folder) && package.sha256 == receipt.digest)
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Installed {
    build: String,
    folder: String,
    payload: Payload,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
enum Payload {
    Directory(Inventory),
    Archive(String),
}

impl Payload {
    fn digest(&self) -> String {
        match self {
            Self::Directory(inventory) => inventory.digest(),
            Self::Archive(digest) => digest.clone(),
        }
    }

    fn archive(&self) -> bool {
        matches!(self, Self::Archive(_))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    id: String,
    remove_from_profile: bool,
    before: Option<Installed>,
    after: Option<Installed>,
}

impl Change {
    fn receipt(&self, tree: &Option<Installed>) -> Option<Receipt> {
        tree.as_ref().map(|i| Receipt {
            folder: i.folder.clone(),
            archive: i.payload.archive(),
            tree_hash: i.payload.digest(),
            digest: i.build.clone(),
        })
    }
}

struct Library {
    mods: PathBuf,
    archives: Option<PathBuf>,
    _route: Vec<File>,
    state: PathBuf,
    receipts: Receipts,
    _guards: [File; 3],
}

fn json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let file = source::regular(path)?;
    if file.metadata()?.len() > 32 << 20 {
        return Err(invalid("Oversized package metadata"));
    }
    serde_json::from_reader(io::BufReader::new(file)).map_err(io::Error::other)
}

fn folder_name(name: &str) -> io::Result<()> {
    source::component(name)?;
    if name.eq_ignore_ascii_case(".gatekit") {
        return Err(invalid("Reserved package directory"));
    }
    Ok(())
}

fn archive_hash(path: &Path) -> io::Result<String> {
    let _pin = source::regular(path)?;
    crate::digest(path)
}

fn assert_tree(path: &Path, tree: &Installed) -> io::Result<()> {
    let matches = match &tree.payload {
        Payload::Directory(i) => &Source::folder(path)?.inventory()? == i,
        Payload::Archive(hash) => &archive_hash(path)? == hash,
    };
    if !matches {
        return Err(invalid(format!("Package changed at {}", path.display())));
    }
    Ok(())
}

// This also handles interruption during cleanup: remaining entries must be
// a subset of the journal, with the recorded contents and no links.
fn clean(path: &Path, expected: Option<&Installed>) -> io::Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    let item = expected.ok_or_else(|| invalid("Unexpected recovery item"))?;
    let Payload::Directory(expected) = &item.payload else {
        assert_tree(path, item)?;
        return fs::remove_file(path);
    };
    let _guard = source::directory(path)?;
    let actual = Source::folder(path)?.inventory()?;
    if !actual.directories.is_subset(&expected.directories)
        || actual
            .files
            .iter()
            .any(|(name, hash)| expected.files.get(name) != Some(hash))
    {
        return Err(invalid(format!(
            "Unrecognized recovery files preserved in {}",
            path.display()
        )));
    }
    for (name, hash) in actual.files {
        let file = path.join(name);
        crate::validate_writable_file(&file)?;
        if crate::digest(&file)? != hash {
            return Err(invalid("Recovery file changed"));
        }
        fs::remove_file(file)?;
    }
    for name in actual.directories.into_iter().rev() {
        fs::remove_dir(path.join(name))?;
    }
    drop(_guard);
    fs::remove_dir(path)
}

impl Library {
    fn open(mods: &Path) -> io::Result<Self> {
        if !mods.try_exists()? {
            let absolute = std::path::absolute(mods)?;
            let parent = crate::profile::resolve(
                absolute
                    .parent()
                    .ok_or_else(|| invalid("Missing library parent"))?,
            )?;
            let _parent = source::directory(&parent)?;
            fs::create_dir(mods)?;
        }
        let mods = crate::profile::resolve(mods)?;
        let library = source::directory(&mods)?;
        let archives = catalog::archive_directory(&mods)?;
        let mut route = Vec::new();
        if let Some(dir) = &archives {
            route = gatekit_session::hold_route(dir)?;
            if crate::profile::resolve(dir)? != *dir {
                return Err(invalid("Unexpected player Mods route"));
            }
        }
        let state = mods.join(".gatekit");
        if !state.try_exists()? {
            fs::create_dir(&state)?;
        }
        let owner = source::directory(&state)?;
        let writer = lock(&state)?;
        let records = state.join(RECEIPTS);
        let receipts: Receipts = if records.try_exists()? {
            json(&records)?
        } else {
            Receipts::new()
        };
        let mut seen = BTreeSet::new();
        for (id, receipt) in &receipts {
            validate::id(id)?;
            folder_name(&receipt.folder)?;
            if !seen.insert((receipt.archive, receipt.folder.to_uppercase()))
                || receipt.digest.len() != 64
                || !receipt.digest.bytes().all(|b| b.is_ascii_hexdigit())
                || receipt.tree_hash.len() != 64
                || !receipt.tree_hash.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid("Invalid package receipt"));
            }
        }
        let this = Self {
            mods,
            archives,
            _route: route,
            state,
            receipts,
            _guards: [library, owner, writer],
        };
        this.finish()?;
        Ok(this)
    }

    fn destination(&self, name: &str, archive: bool) -> io::Result<PathBuf> {
        folder_name(name)?;
        if !archive {
            return Ok(self.mods.join(name));
        }
        if !name.ends_with(".gkm") {
            return Err(invalid("Expected a managed GKM filename"));
        }
        Ok(self
            .archives
            .as_ref()
            .ok_or_else(|| invalid("Missing player Mods directory"))?
            .join(name))
    }

    fn target(&self, item: &Installed) -> io::Result<PathBuf> {
        self.destination(&item.folder, item.payload.archive())
    }

    fn next(&self, change: &Change) -> io::Result<PathBuf> {
        // A file moved from the controller would keep its controller ACL.
        // Create the incoming archive alongside the target so BG3 can read it.
        if let Some(after) = &change.after
            && after.payload.archive()
        {
            return Ok(self.target(after)?.with_file_name(".gatekit-incoming.tmp"));
        }
        Ok(self.state.join("next"))
    }

    fn previous(&self, id: &str) -> io::Result<Installed> {
        let receipt = self.receipts.get(id).ok_or_else(|| invalid(format!(
            "No import receipt for {id}. Manually installed packages must be managed by their owner."
        )))?;
        let root = self.destination(&receipt.folder, receipt.archive)?;
        let mut old = Source::open(&root)?;
        if old.is_archive() != receipt.archive {
            return Err(invalid("Package storage type changed"));
        }
        let known = if receipt.archive {
            Payload::Archive(archive_hash(&root)?)
        } else {
            Payload::Directory(old.inventory()?)
        };
        // The original import validated the full manifest. A later SDK may
        // reject a retired entry format even when every file still matches.
        #[derive(Deserialize)]
        struct Identity {
            id: String,
        }
        let manifest = old.bytes("manifest.toml", 64 << 10)?;
        let identity: Identity =
            toml::from_str(std::str::from_utf8(&manifest).map_err(io::Error::other)?)
                .map_err(io::Error::other)?;
        if known.digest() != receipt.tree_hash || identity.id != id {
            return Err(invalid(format!(
                "Foreign or modified files in {}",
                root.display()
            )));
        }
        Ok(Installed {
            folder: receipt.folder.clone(),
            build: receipt.digest.clone(),
            payload: known,
        })
    }

    fn begin(&self, change: &Change) -> io::Result<()> {
        for path in [
            self.state.join(JOURNAL),
            self.next(change)?,
            self.state.join("previous"),
        ] {
            match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
                Ok(_) => {
                    return Err(invalid(format!(
                        "Package staging path occupied: {}",
                        path.display()
                    )));
                }
            }
        }
        if serde_json::to_vec_pretty(change)?.len() > 32 << 20 {
            return Err(invalid("Recovery journal exceeds 32 MiB"));
        }
        crate::profiles::write_json(&self.state.join(JOURNAL), change)
    }

    fn finish(&self) -> io::Result<()> {
        let journal = self.state.join(JOURNAL);
        if !journal.try_exists()? {
            return Ok(());
        }
        let change: Change = json(&journal)?;
        validate::id(&change.id)?;
        let next = self.next(&change)?;
        let previous = self.state.join("previous");
        let record = self.receipts.get(&change.id);
        let before = change.receipt(&change.before);
        let after = change.receipt(&change.after);
        if before == after {
            return Err(invalid("Invalid no-op package journal"));
        }
        if record == after.as_ref() {
            if let Some(tree) = &change.after {
                assert_tree(&self.target(tree)?, tree)?;
                if let Some(old) = &change.before
                    && old.payload.archive() != tree.payload.archive()
                {
                    let root = self
                        .mods
                        .parent()
                        .ok_or_else(|| invalid("Missing profile owner"))?;
                    catalog::retain_default(
                        &root.join("GateKit/Player"),
                        &change.id,
                        old.payload.archive(),
                    )?;
                }
            } else if change.remove_from_profile {
                // Receipt removal is the commit point. Replay these idempotent
                // writes before retiring the journal, even after a restart.
                if !self.mods.ends_with("GateKitMods") {
                    return Err(invalid("Invalid profile package directory"));
                }
                let root = self
                    .mods
                    .parent()
                    .ok_or_else(|| invalid("Missing profile root"))?;
                // Library::open checks ownership of any provisioned private
                // home. A bare workspace still needs a valid identity, pin
                // and physical layout. Cleanup never reads the old game.
                gatekit_session::inspector_profile_id(root)?;
                crate::profile::recorded_source(root)?;
                crate::profile::verify_layout(root)?;
                catalog::set_enabled(&self.mods, &root.join("GateKit/Player"), &change.id, false)?;
                crate::content::forget_package(root, &change.id)?;
                let sources = root.join("GateKit/sources.json");
                if sources.try_exists()? {
                    let mut map: BTreeMap<String, String> = json(&sources)?;
                    if map.remove(&change.id).is_some() {
                        crate::profiles::write_json(&sources, &map)?;
                    }
                }
            }
            clean(&previous, change.before.as_ref())?;
        } else if record == before.as_ref() {
            // Undo publication before restoring a previous directory. A failed
            // rename never permits replacing or deleting an unknown occupant.
            if let Some(tree) = &change.after
                && !next.try_exists()?
                && (previous.try_exists()? || change.before.is_none())
                && self.target(tree)?.try_exists()?
            {
                let target = self.target(tree)?;
                assert_tree(&target, tree)?;
                crate::move_new(&target, &next)?;
            }
            if let Some(tree) = &change.before {
                let target = self.target(tree)?;
                if previous.try_exists()? {
                    assert_tree(&previous, tree)?;
                    crate::move_new(&previous, &target)?;
                }
                assert_tree(&target, tree)?;
            }
            clean(&next, change.after.as_ref())?;
        } else {
            return Err(invalid("Package receipt changed during recovery"));
        }
        fs::remove_file(journal)
    }

    fn apply(&mut self, change: Change, source: Option<&mut Source>) -> io::Result<()> {
        let next = self.next(&change)?;
        let previous = self.state.join("previous");
        self.begin(&change)?;
        let result = (|| -> io::Result<()> {
            if let (Some(tree), Some(source)) = (&change.after, source) {
                match &tree.payload {
                    Payload::Directory(inventory) => {
                        fs::create_dir(&next)?;
                        let mut guards = vec![source::directory(&next)?];
                        for dir in &inventory.directories {
                            let dest = next.join(dir);
                            fs::create_dir(&dest)?;
                            guards.push(source::directory(&dest)?);
                        }
                        for name in inventory.files.keys() {
                            write_new(&next.join(name), |file| source.copy(name, file))?;
                        }
                    }
                    Payload::Archive(_) => {
                        let mut input = source::regular(&source.root)?;
                        write_new(&next, |out| io::copy(&mut input, out).map(drop))?;
                    }
                }
                assert_tree(&next, tree)?;
            }
            if let Some(tree) = &change.before {
                let target = self.target(tree)?;
                assert_tree(&target, tree)?;
                crate::move_new(&target, &previous)?;
            }
            if let Some(tree) = &change.after {
                let target = self.target(tree)?;
                crate::move_new(&next, &target)?;
                assert_tree(&target, tree)?;
            }
            let mut records = self.receipts.clone();
            if let Some(after) = change.receipt(&change.after) {
                records.insert(change.id.clone(), after);
            } else {
                records.remove(&change.id);
            }
            crate::profiles::write_json(&self.state.join(RECEIPTS), &records)?;
            self.receipts = records;
            Ok(())
        })();
        self.finish()?;
        result
    }
}

pub(crate) use gatekit_session::write_new;

/// Import one package. Updating requires both explicit replacement and a
/// matching receipt. Manual installations never become managed implicitly.
pub fn install(mods: &Path, source: &Path, replace: bool) -> io::Result<Package> {
    install_reviewed(mods, source, replace, None, None)
}

pub fn install_reviewed(
    mods: &Path,
    source: &Path,
    replace: bool,
    expected: Option<&str>,
    previous: Option<&str>,
) -> io::Result<Package> {
    publish(mods, source, replace, expected, previous, false)
}

pub(crate) fn project_reviewed(
    mods: &Path,
    source: &Path,
    replace: bool,
    expected: Option<&str>,
    previous: Option<&str>,
) -> io::Result<Package> {
    publish(mods, source, replace, expected, previous, true)
}

fn publish(
    mods: &Path,
    source: &Path,
    replace: bool,
    expected: Option<&str>,
    previous: Option<&str>,
    projection: bool,
) -> io::Result<Package> {
    let mut source = Source::open(source)?;
    let (mut package, mut tree) = source.checked_package()?;
    if projection && source.is_archive() {
        tree = gatekit_session::packages::physical(&package.manifest, tree);
    }
    if expected.is_some_and(|digest| digest != package.sha256) {
        return Err(invalid("Package changed since review"));
    }
    let id = &package.manifest.id;
    let destination = if mods.try_exists()? {
        crate::profile::resolve(mods)?
    } else {
        let path = std::path::absolute(mods)?;
        crate::profile::resolve(
            path.parent()
                .ok_or_else(|| invalid("Missing library parent"))?,
        )?
    };
    if destination.starts_with(&package.root) {
        return Err(invalid("Package source contains the library"));
    }
    let mut library = Library::open(mods)?;
    if let Some(digest) = previous
        && !library.receipts.get(id).is_some_and(|r| r.digest == digest)
    {
        return Err(invalid("Installed package changed since review"));
    }
    let matches = catalog::matches(&library.mods, id)?;
    let before = if library.receipts.contains_key(id) {
        if !replace {
            return Err(invalid(format!("{id} is already installed")));
        }
        let old = library.previous(id)?;
        if matches != [library.target(&old)?] {
            return Err(invalid(format!("Ambiguous installed ID {id}")));
        }
        Some(old)
    } else {
        if !matches.is_empty() {
            return Err(invalid(format!(
                "Cannot import {id}. Check existing copies of this ID."
            )));
        }
        None
    };
    let archive = !projection && source.is_archive() && library.archives.is_some();
    let retained = before
        .as_ref()
        .filter(|old| old.payload.archive() == archive);
    let folder = match retained {
        Some(old) => old.folder.clone(),
        None if archive => format!("{}.gkm", source.folder_name),
        None => source.folder_name.clone(),
    };
    package.root = library.destination(&folder, archive)?;
    if retained.is_none()
        && (fs::symlink_metadata(&package.root).is_ok()
            || library
                .receipts
                .values()
                .any(|r| r.archive == archive && r.folder.to_uppercase() == folder.to_uppercase()))
    {
        return Err(invalid(format!(
            "Cannot import {id} into occupied destination {folder}"
        )));
    }
    let after = Installed {
        folder,
        build: package.sha256.clone(),
        payload: if archive {
            Payload::Archive(archive_hash(&source.root)?)
        } else {
            Payload::Directory(tree)
        },
    };
    if before.as_ref() != Some(&after) {
        library.apply(
            Change {
                id: id.clone(),
                remove_from_profile: false,
                before,
                after: Some(after),
            },
            Some(&mut source),
        )?;
    }
    Ok(package)
}

/// Remove only a previously imported package with its original contents.
pub fn uninstall(mods: &Path, id: &str) -> io::Result<()> {
    uninstall_reviewed(mods, id, None)
}

pub fn uninstall_reviewed(mods: &Path, id: &str, expected: Option<&str>) -> io::Result<()> {
    remove(mods, id, expected, false)
}

/// The caller owns the same profile lease used for content reordering.
pub fn uninstall_profile(root: &Path, id: &str, expected: &str) -> io::Result<()> {
    gatekit_session::inspector_profile_id(root)?;
    crate::profile::verify(root)?;
    remove(&root.join("GateKitMods"), id, Some(expected), true)
}

fn remove(
    mods: &Path,
    id: &str,
    expected: Option<&str>,
    remove_from_profile: bool,
) -> io::Result<()> {
    validate::id(id)?;
    let mut library = Library::open(mods)?;
    let old = library.previous(id)?;
    if let Some(digest) = expected
        && digest != old.build
    {
        return Err(invalid("Installed package changed since review"));
    }
    library.apply(
        Change {
            id: id.to_owned(),
            remove_from_profile,
            before: Some(old),
            after: None,
        },
        None,
    )
}

/// The caller holds the profile and view leases. Acquire the package
/// writer lock only when an interrupted publication needs recovery.
pub fn recover(mods: &Path) -> io::Result<()> {
    let state = mods.join(".gatekit");
    if state.try_exists()? {
        let _guard = source::directory(&state)?;
        if state.join(JOURNAL).try_exists()? {
            Library::open(mods)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::tests::{Fixture, data};

    fn archive_fixture() -> io::Result<(Fixture, PathBuf, PathBuf, PathBuf)> {
        let fixture = Fixture::new()?;
        let game = fixture.0.join("Game");
        fs::create_dir_all(game.join("bin"))?;
        for exe in ["bg3.exe", "bg3_dx11.exe"] {
            fs::write(game.join("bin").join(exe), b"inert")?;
        }
        let root = fixture.0.join("Profile");
        crate::profile::create_workspace(&game, &root)?;
        let container = crate::appcontainer::Container::open(&root)?;
        let archives = container.player().join("Mods");
        let mods = root.join("GateKitMods");
        fs::create_dir(root.join("GateKit/Player"))?;
        let source = fixture.0.join("Cards");
        data(&source, "demo/cards", "")?;
        let gkm = fixture.0.join("source.gkm");
        gatekit_session::packages::pack(&source, &gkm)?;
        Ok((fixture, mods, archives, gkm))
    }

    #[test]
    fn managed_archive_uses_player_mods_preserves_selection_and_refuses_foreign_files()
    -> io::Result<()> {
        let (fixture, mods, archives, gkm) = archive_fixture()?;
        let root = mods.parent().unwrap();
        let state = root.join("GateKit/Player");
        let id = "demo/cards";
        let manual = archives.join("manual.gkm");
        fs::copy(&gkm, &manual)?;
        let loaded = catalog::catalog(&mods, &state, crate::player::BUILD)?;
        assert_eq!(loaded.packages.len(), 1);
        assert!(!managed(&mods, &loaded.packages[0])?);
        assert!(!loaded.packages[0].warnings.is_empty());
        assert!(install(&mods, &gkm, true).is_err());
        assert!(uninstall(&mods, id).is_err());
        assert_eq!(fs::read(&manual)?, fs::read(&gkm)?);
        fs::remove_file(manual)?;
        let target = archives.join("Demo_Cards.gkm");
        fs::write(&target, b"unrelated")?;
        assert!(install(&mods, &gkm, false).is_err());
        assert_eq!(fs::read(&target)?, b"unrelated");
        fs::remove_file(&target)?;
        let old = install(&mods, &gkm, false)?;
        assert_eq!(old.root, target);
        assert!(managed(&mods, &old)?);
        assert_eq!(fs::read(&target)?, fs::read(&gkm)?);
        assert_eq!(fs::read_dir(&mods)?.count(), 1);
        assert_eq!(fs::read_dir(&archives)?.count(), 1);
        let current = catalog::catalog(&mods, &state, crate::player::BUILD)?;
        assert_eq!(current.packages.len(), 1);
        assert_eq!(current.packages[0].warnings, Vec::<String>::new());
        let folder = fixture.0.join("Cards");
        fs::write(folder.join("data.txt"), b"new")?;
        let new = fixture.0.join("new.gkm");
        gatekit_session::packages::pack(&folder, &new)?;
        let package = verify(&new)?;
        check_update(&current, &state, &old, &package)?;
        catalog::set_enabled(&mods, &state, id, false)?;
        let pin = pin(&old)?;
        assert!(install(&mods, &new, true).is_err());
        assert!(uninstall(&mods, id).is_err());
        drop(pin);
        let updated =
            install_reviewed(&mods, &new, true, Some(&package.sha256), Some(&old.sha256))?;
        assert_eq!(updated.root, target);
        assert_eq!(fs::read(&target)?, fs::read(&new)?);
        assert!(
            catalog::catalog(&mods, &state, crate::player::BUILD)?
                .packages
                .is_empty()
        );
        assert!(uninstall_reviewed(&mods, id, Some(&old.sha256)).is_err());
        fs::write(&target, b"modified")?;
        assert!(uninstall(&mods, id).is_err());
        assert!(install(&mods, &new, true).is_err());
        assert_eq!(fs::read(&target)?, b"modified");
        fs::copy(&new, &target)?;
        uninstall_profile(root, id, &updated.sha256)?;
        assert!(!target.try_exists()?);
        assert!(new.try_exists()? && gkm.try_exists()?);
        Ok(())
    }

    #[test]
    fn replacing_archive_with_loose_or_back_keeps_selection() -> io::Result<()> {
        let (fixture, mods, _, gkm) = archive_fixture()?;
        let state = mods.parent().unwrap().join("GateKit/Player");
        let old = install(&mods, &gkm, false)?;
        let loose = install(&mods, &fixture.0.join("Cards"), true)?;
        assert!(loose.root.is_dir() && !old.root.exists());
        assert_eq!(
            catalog::catalog(&mods, &state, crate::player::BUILD)?
                .packages
                .len(),
            1
        );
        catalog::set_enabled(&mods, &state, "demo/cards", false)?;
        let new = install(&mods, &gkm, true)?;
        assert!(new.root.is_file() && !loose.root.exists());
        assert!(
            catalog::catalog(&mods, &state, crate::player::BUILD)?
                .packages
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn interrupted_gkm_publication_recovers_the_receipted_file() -> io::Result<()> {
        let (fixture, mods, archives, gkm) = archive_fixture()?;
        let folder = fixture.0.join("Cards");
        fs::write(folder.join("data.txt"), b"new")?;
        let new = fixture.0.join("new.gkm");
        gatekit_session::packages::pack(&folder, &new)?;
        for committed in [false, true] {
            let old = install(&mods, &gkm, false)?;
            let id = &old.manifest.id;
            let mut library = Library::open(&mods)?;
            let before = library.previous(id)?;
            let change = Change {
                id: id.clone(),
                remove_from_profile: false,
                after: Some(Installed {
                    folder: before.folder.clone(),
                    build: verify(&new)?.sha256,
                    payload: Payload::Archive(archive_hash(&new)?),
                }),
                before: Some(before),
            };
            library.begin(&change)?;
            let next = library.next(&change)?;
            assert_eq!(next.parent(), Some(archives.as_path()));
            fs::copy(&new, &next)?;
            let previous = library.state.join("previous");
            fs::rename(&old.root, &previous)?;
            fs::rename(&next, &old.root)?;
            if committed {
                library
                    .receipts
                    .insert(id.clone(), change.receipt(&change.after).unwrap());
                crate::profiles::write_json(&library.state.join(RECEIPTS), &library.receipts)?;
            }
            let state = mods.parent().unwrap().join("GateKit/Player");
            let read = || catalog::catalog(&mods, &state, crate::player::BUILD);
            assert!(read().is_err());
            drop(library);
            assert!(ready(&mods).is_err());
            let foreign = if committed { &previous } else { &old.root };
            let bytes = fs::read(foreign)?;
            fs::write(foreign, b"personal")?;
            assert!(read().is_err());
            assert!(recover(&mods).is_err());
            assert_eq!(fs::read(foreign)?, b"personal");
            fs::write(foreign, bytes)?;
            let root = mods.parent().unwrap();
            let lease = crate::profile::lock(root)?;
            assert!(read().is_err());
            assert!(crate::profiles::Access::lock(root).is_err());
            assert_eq!(fs::read(&previous)?, fs::read(&gkm)?);
            assert_eq!(fs::read(&old.root)?, fs::read(&new)?);
            assert!(mods.join(".gatekit").join(JOURNAL).exists());
            drop(lease);
            let access = crate::profiles::Access::lock(root)?;
            let loaded = read()?;
            assert_eq!(loaded.packages.len(), 1);
            assert_eq!(
                loaded.packages[0].sha256,
                verify(if committed { &new } else { &gkm })?.sha256
            );
            recover(&mods)?;
            assert_eq!(
                fs::read(&old.root)?,
                fs::read(if committed { &new } else { &gkm })?
            );
            assert!(!previous.exists() && !next.exists());
            uninstall(&mods, id)?;
            drop(access);
        }
        Ok(())
    }

    #[test]
    fn retire_owned_projection_after_runtime_validation_changes() -> io::Result<()> {
        let f = Fixture::new()?;
        let mods = f.0.join("GateKitMods");
        let folder = f.0.join("Old");
        let id = "a/package";
        data(&folder, id, "")?;
        // Simulate an owned projection whose entry format is no longer loadable.
        fs::write(
            folder.join("manifest.toml"),
            format!("id = '{id}'\nentry = 88"),
        )?;
        assert!(verify(&folder).is_err());
        let mut old = Source::folder(&folder)?;
        let tree = old.inventory()?;
        let digest = tree.digest();
        let mut library = Library::open(&mods)?;
        library.apply(
            Change {
                id: id.into(),
                remove_from_profile: false,
                before: None,
                after: Some(Installed {
                    folder: "Old".into(),
                    payload: Payload::Directory(tree),
                    build: digest.clone(),
                }),
            },
            Some(&mut old),
        )?;
        drop(library);
        let target = mods.join("Old");
        assert_eq!(projected(&mods)?[id].1, digest);
        let file = target.join("data.txt");
        fs::write(&file, b"external")?;
        assert!(projected(&mods).is_err());
        assert!(uninstall_reviewed(&mods, id, Some(&digest)).is_err());
        assert_eq!(fs::read(&file)?, b"external");
        fs::write(&file, b"v1")?;
        uninstall_reviewed(&mods, id, Some(&digest))?;
        assert!(!target.try_exists()?);
        assert!(folder.try_exists()?);
        Ok(())
    }

    fn interrupted_profile_removal(provision: bool) -> io::Result<(Fixture, PathBuf)> {
        let f = Fixture::new()?;
        let game = f.0.join("Game");
        fs::create_dir_all(game.join("bin"))?;
        for exe in ["bg3.exe", "bg3_dx11.exe", "SDL2.dll"] {
            fs::write(game.join("bin").join(exe), crate::packages::tests::dll())?;
        }
        fs::create_dir(game.join("Data"))?;
        fs::write(game.join("Data/Game.pak"), crate::content::tests::pack(&[]))?;
        let root = f.0.join("Profile");
        crate::profile::create_workspace(&game, &root)?;
        if provision {
            crate::appcontainer::Container::open(&root)?;
        }
        let mods = root.join("GateKitMods");
        let player = root.join("GateKit/Player");
        fs::create_dir(&player)?;
        fs::create_dir(root.join("GateKit/BG3Mods"))?;
        let package = f.0.join("Package");
        let id = "a/package";
        data(&package, id, "")?;
        let target = install(&mods, &package, false)?.root;
        catalog::set_enabled(&mods, &player, id, true)?;
        let sources = root.join("GateKit/sources.json");
        fs::write(&sources, br#"{"a/package":"remove","b/other":"keep"}"#)?;
        fs::write(root.join("GateKit/BG3Mods/selection.json"),br#"{"imports":{},"enabled":[],"order":[{"package":"a/package"},{"package":"b/other"}],"disabled":[]}"#)?;
        let lib = Library::open(&mods)?;
        lib.begin(&Change {
            id: id.into(),
            remove_from_profile: true,
            before: Some(lib.previous(id)?),
            after: None,
        })?;
        fs::rename(target, lib.state.join("previous"))?;
        crate::profiles::write_json(&lib.state.join(RECEIPTS), &Receipts::new())?;
        drop(lib);
        Ok((f, root))
    }

    fn assert_removed(root: &Path) -> io::Result<()> {
        let state = root.join("GateKitMods/.gatekit");
        assert!(!state.join(JOURNAL).try_exists()?);
        assert!(!state.join("previous").try_exists()?);
        let player = root.join("GateKit/Player");
        let sources = root.join("GateKit/sources.json");
        assert_eq!(
            gatekit_session::packages::selection(&player)?.get("a/package"),
            Some(&false)
        );
        assert_eq!(crate::content::package_priority(&player)?, ["b/other"]);
        assert_eq!(
            json::<BTreeMap<String, String>>(&sources)?,
            [("b/other".into(), "keep".into())].into()
        );
        Ok(())
    }

    #[test]
    fn profile_removal_replays_selection_sources_and_position_after_commit() -> io::Result<()> {
        let (_fixture, root) = interrupted_profile_removal(false)?;
        let _lease = crate::profile::lock(&root)?;
        for _ in 0..2 {
            recover(&root.join("GateKitMods"))?;
            assert_removed(&root)?;
        }
        Ok(())
    }

    #[test]
    fn profile_removal_recovers_during_relink_without_the_old_game() -> io::Result<()> {
        let (fixture, root) = interrupted_profile_removal(true)?;
        let moved = fixture.0.join("Moved");
        fs::rename(fixture.0.join("Game"), &moved)?;
        assert!(crate::profile::verify(&root).is_err());
        crate::profiles::relink(&root, &moved)?;
        assert_removed(&root)?;
        assert_eq!(crate::profile::verify(&root)?, moved);
        let _access = crate::profiles::Access::lock(&root)?;
        assert_removed(&root)
    }

    #[test]
    fn profile_removal_recovers_after_a_renderer_update_without_repinning() -> io::Result<()> {
        let (fixture, root) = interrupted_profile_removal(false)?;
        fs::write(fixture.0.join("Game/bin/bg3.exe"), b"changed")?;
        let pin = crate::profile::read_pin(&root)?;
        let _lease = crate::profile::lock(&root)?;
        for _ in 0..2 {
            recover(&root.join("GateKitMods"))?;
            assert_removed(&root)?;
            assert_eq!(crate::profile::read_pin(&root)?, pin);
            assert!(crate::profile::verify(&root).is_err());
        }
        Ok(())
    }

    #[test]
    fn profile_removal_requires_an_owned_intact_workspace() -> io::Result<()> {
        let (fixture, root) = interrupted_profile_removal(true)?;
        let _lease = crate::profile::lock(&root)?;
        let mods = root.join("GateKitMods");
        let sources = root.join("GateKit/sources.json");
        let original = fs::read(&sources)?;
        let player = root.join("GateKit/Player");
        let marker = crate::appcontainer::Container::reopen(&root)?
            .base()
            .join("owner.txt");
        let owner = fs::read(&marker)?;
        fs::write(&marker, b"foreign")?;
        assert!(recover(&mods).is_err());
        assert_eq!(fs::read(&marker)?, b"foreign");
        fs::write(&marker, owner)?;
        for name in ["workspace.id", "Sessions", "shared-install.txt"] {
            let path = root.join(name);
            let saved = fixture.0.join(name);
            fs::rename(&path, &saved)?;
            assert!(recover(&mods).is_err(), "{name}");
            assert!(mods.join(".gatekit").join(JOURNAL).is_file());
            assert_eq!(fs::read(&sources)?, original);
            assert!(super::selected(&player, "a/package")?);
            assert_eq!(
                crate::content::package_priority(&player)?,
                ["a/package", "b/other"]
            );
            fs::rename(&saved, &path)?;
        }
        recover(&mods)?;
        assert_removed(&root)
    }

    #[test]
    fn recovery_honors_the_receipt_commit_and_keeps_unknown_files() -> io::Result<()> {
        for committed in [false, true] {
            let f = Fixture::new()?;
            let old = f.0.join("Package");
            let new = f.0.join("Replacement");
            let mods = f.0.join("GateKitMods");
            let id = "a/package";
            data(&old, id, "")?;
            data(&new, id, "")?;
            fs::write(new.join("data.txt"), "v2")?;
            let target = install(&mods, &old, false)?.root;
            let mut library = Library::open(&mods)?;
            assert!(Library::open(&mods).is_err());
            let change = Change {
                id: id.into(),
                remove_from_profile: false,
                before: Some(library.previous(id)?),
                after: Some(Installed {
                    folder: "Package".into(),
                    payload: Payload::Directory(Source::folder(&new)?.inventory()?),
                    build: verify(&new)?.sha256,
                }),
            };
            library.begin(&change)?;
            let previous = library.state.join("previous");
            fs::rename(&target, &previous)?;
            fs::rename(&new, &target)?;
            if committed {
                library
                    .receipts
                    .insert(id.into(), change.receipt(&change.after).unwrap());
                crate::profiles::write_json(&library.state.join(RECEIPTS), &library.receipts)?;
            }
            drop(library);
            assert!(ready(&mods).is_err());
            let foreign = if committed { &previous } else { &target }.join("personal");
            fs::write(&foreign, b"preserve")?;
            assert!(recover(&mods).is_err());
            assert_eq!(fs::read(&foreign)?, b"preserve");
            fs::remove_file(foreign)?;
            recover(&mods)?;
            recover(&mods)?;
            ready(&mods)?;
            assert_eq!(
                fs::read(target.join("data.txt"))?,
                if committed { b"v2" } else { b"v1" }
            );
            assert!(!previous.exists());
            uninstall(&mods, id)?;
        }
        Ok(())
    }
}
