//! Publish one directory on the library volume. The receipts file is the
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
    folder: String,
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
        let (folder, _) = library.previous(id)?;
        let root = library.mods.join(folder);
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
    Ok(receipts.get(&package.manifest.id).is_some_and(|receipt| {
        package.root == mods.join(&receipt.folder) && package.sha256 == receipt.digest
    }))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    id: String,
    remove_from_profile: bool,
    folder: String,
    before: Option<Inventory>,
    after: Option<Inventory>,
}

impl Change {
    fn receipt(&self, tree: &Option<Inventory>) -> Option<Receipt> {
        tree.as_ref().map(|i| Receipt {
            folder: self.folder.clone(),
            digest: i.digest(),
        })
    }
}

struct Library {
    mods: PathBuf,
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

fn assert_tree(path: &Path, tree: &Inventory) -> io::Result<()> {
    if &Source::folder(path)?.inventory()? != tree {
        return Err(invalid(format!("Package changed at {}", path.display())));
    }
    Ok(())
}

// This also handles interruption during cleanup: remaining entries must be
// a subset of the journal, with the recorded contents and no links.
fn clean(path: &Path, expected: Option<&Inventory>) -> io::Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    let expected = expected.ok_or_else(|| invalid("Unexpected recovery directory"))?;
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
            if !seen.insert(receipt.folder.to_uppercase())
                || receipt.digest.len() != 64
                || !receipt.digest.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(invalid("Invalid package receipt"));
            }
        }
        let this = Self {
            mods,
            state,
            receipts,
            _guards: [library, owner, writer],
        };
        this.finish()?;
        Ok(this)
    }

    fn previous(&self, id: &str) -> io::Result<(String, Inventory)> {
        let receipt = self.receipts.get(id).ok_or_else(|| invalid(format!(
            "No import receipt for {id}. Manually installed packages must be managed by their owner."
        )))?;
        let root = self.mods.join(&receipt.folder);
        let mut old = Source::folder(&root)?;
        let known = old.inventory()?;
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
        if known.digest() != receipt.digest || identity.id != id {
            return Err(invalid(format!(
                "Foreign or modified files in {}",
                root.display()
            )));
        }
        Ok((receipt.folder.clone(), known))
    }

    fn begin(&self, change: &Change) -> io::Result<()> {
        for name in [JOURNAL, "next", "previous"] {
            if fs::symlink_metadata(self.state.join(name)).is_ok() {
                return Err(invalid(format!("Package staging path occupied: {name}")));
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
        folder_name(&change.folder)?;
        let target = self.mods.join(&change.folder);
        let next = self.state.join("next");
        let previous = self.state.join("previous");
        let record = self.receipts.get(&change.id);
        let before = change.receipt(&change.before);
        let after = change.receipt(&change.after);
        if before == after {
            return Err(invalid("Invalid no-op package journal"));
        }
        if record == after.as_ref() {
            if let Some(tree) = &change.after {
                assert_tree(&target, tree)?;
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
                crate::profile::verify(root)?;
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
                && target.try_exists()?
                && (previous.try_exists()? || change.before.is_none())
            {
                assert_tree(&target, tree)?;
                crate::move_new(&target, &next)?;
            }
            if let Some(tree) = &change.before {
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
        let target = self.mods.join(&change.folder);
        let next = self.state.join("next");
        let previous = self.state.join("previous");
        self.begin(&change)?;
        let result = (|| -> io::Result<()> {
            if let (Some(tree), Some(source)) = (&change.after, source) {
                fs::create_dir(&next)?;
                let mut guards = vec![source::directory(&next)?];
                for dir in &tree.directories {
                    let dest = next.join(dir);
                    fs::create_dir(&dest)?;
                    guards.push(source::directory(&dest)?);
                }
                for name in tree.files.keys() {
                    write_new(&next.join(name), |file| source.copy(name, file))?;
                }
                assert_tree(&next, tree)?;
            }
            if let Some(tree) = &change.before {
                assert_tree(&target, tree)?;
                crate::move_new(&target, &previous)?;
            }
            if let Some(tree) = &change.after {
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
    let mut source = Source::open(source)?;
    let (mut package, tree) = source.checked_package()?;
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
    let (folder, before) = if library.receipts.contains_key(id) {
        if !replace {
            return Err(invalid(format!("{id} is already installed")));
        }
        let (folder, old) = library.previous(id)?;
        if matches.len() != 1 {
            return Err(invalid(format!("Ambiguous installed ID {id}")));
        }
        (folder, Some(old))
    } else {
        let name = &source.folder_name;
        if !matches.is_empty()
            || fs::symlink_metadata(library.mods.join(name)).is_ok()
            || library
                .receipts
                .values()
                .any(|r| r.folder.to_uppercase() == name.to_uppercase())
        {
            return Err(invalid(format!(
                "Cannot import {id} into {name}. Check existing copies of this ID and choose a distinct safe directory if another package uses that name."
            )));
        }
        (name.clone(), None)
    };
    package.root = library.mods.join(&folder);
    if before.as_ref() != Some(&tree) {
        library.apply(
            Change {
                id: id.clone(),
                remove_from_profile: false,
                folder,
                before,
                after: Some(tree),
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
    let (folder, old) = library.previous(id)?;
    if expected.is_some_and(|digest| digest != old.digest()) {
        return Err(invalid("Installed package changed since review"));
    }
    library.apply(
        Change {
            id: id.to_owned(),
            remove_from_profile,
            folder,
            before: Some(old),
            after: None,
        },
        None,
    )
}

/// Restore an interrupted publication or complete post-commit cleanup.
pub fn recover(mods: &Path) -> io::Result<()> {
    if mods.join(".gatekit").try_exists()? {
        Library::open(mods)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::tests::{Fixture, data};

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
            format!("id = '{id}'\nmanifest_version = 88"),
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
                folder: "Old".into(),
                before: None,
                after: Some(tree),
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

    #[test]
    fn profile_removal_replays_selection_sources_and_position_after_commit() -> io::Result<()> {
        let f = Fixture::new()?;
        let game = f.0.join("Game");
        fs::create_dir_all(game.join("bin"))?;
        for exe in ["bg3.exe", "bg3_dx11.exe"] {
            fs::write(game.join("bin").join(exe), b"inert")?;
        }
        let root = f.0.join("Profile");
        crate::profile::create_workspace(&game, &root)?;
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
            folder: "Package".into(),
            remove_from_profile: true,
            before: Some(lib.previous(id)?.1),
            after: None,
        })?;
        fs::rename(target, lib.state.join("previous"))?;
        crate::profiles::write_json(&lib.state.join(RECEIPTS), &Receipts::new())?;
        drop(lib);
        recover(&mods)?;
        recover(&mods)?;
        assert!(!super::selected(&player, id)?);
        assert_eq!(crate::content::package_priority(&player)?, ["b/other"]);
        assert_eq!(
            json::<BTreeMap<String, String>>(&sources)?,
            [("b/other".into(), "keep".into())].into()
        );
        Ok(())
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
                folder: "Package".into(),
                before: Some(library.previous(id)?.1),
                after: Some(Source::folder(&new)?.inventory()?),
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
