use super::*;
use sha2::{Digest, Sha256};
const TX: &str = "GateKit/transaction";
const ORIGINAL: &str = "GateKit/modsettings.original.lsx";
const SETTINGS: &str = "modsettings.lsx";

#[derive(Serialize, Deserialize)]
struct Journal {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_settings: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restored_settings: Option<String>,
    prior: Option<String>,
    next: String,
    changes: Vec<Change>,
}

// Never let a moved or copied transaction restore files into a different
// player's Home. Recovery always derives destinations from the locked view.
fn container_key(dest: &Destination) -> io::Result<Option<String>> {
    let Some(player) = &dest.player else {
        return Ok(None);
    };
    let id = dest.root.join("workspace.id");
    validate_writable_file(&id)?;
    let mut hash = Sha256::new();
    hash.update(player.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(digest(&id)?.as_bytes());
    Ok(Some(format!("{:x}", hash.finalize())))
}

#[derive(Serialize, Deserialize)]
struct Change {
    name: String,
    before: Option<String>,
    after: Option<String>,
}
fn hash(p: &Path) -> io::Result<Option<String>> {
    if !p.try_exists()? {
        return Ok(None);
    }
    validate_writable_file(p)?;
    digest(p).map(Some)
}
fn store<T: Serialize>(p: &Path, value: &T) -> io::Result<()> {
    crate::packages::write_new(p, |file| {
        serde_json::to_writer(file, value).map_err(io::Error::other)
    })
}
fn sibling(p: &Path, id: &str, index: usize) -> PathBuf {
    p.with_file_name(format!(".gatekit-transfer-{id}-{index}"))
}
fn copy(src: &Path, out: &Path, hash: &str) -> io::Result<()> {
    crate::content::verified_copy(File::open(src)?, out, hash, &|_| Ok(()), "Deploying").map(drop)
}
/// A published journal means the receipt is still old, unless the matching
/// next receipt is already live. Backup files are not shared with the game.
pub(super) fn recover(dest: &Destination) -> io::Result<()> {
    use crate::profiles::remove_artifact;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    };

    let folder = std::path::absolute(dest.root.join(TX))?;
    let _route = crate::player::hold_route(folder.parent().unwrap())?;
    let directory = match File::options()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&folder)
    {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        opened => opened?,
    };
    let metadata = directory.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(fail("Expected a private deployment transaction directory"));
    }
    let path = folder.join("changes");
    let record = match File::options()
        .access_mode(DELETE | FILE_GENERIC_READ)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
    {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Creation and final cleanup can both leave an empty directory.
            // The profile lease excludes other publishers. NTFS checks emptiness
            // again when retiring this exact directory handle.
            if fs::read_dir(&folder)?.next().is_none() {
                return remove_artifact(directory).map(drop);
            }
            return Err(fail(
                "Missing deployment journal. Preserved the transaction directory.",
            ));
        }
        opened => opened?,
    };
    crate::validate_private_handle(&record, &path)?;
    let journal: Journal = serde_json::from_reader(&record)?;
    if journal.container != container_key(dest)? {
        return Err(fail("Deployment journal belongs to another player"));
    }
    if journal.id.is_empty()
        || !journal
            .id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        return Err(fail("Invalid transaction identifier"));
    }
    let staged = folder.join("next");
    let next = hash(&staged)?;
    let current = hash(&dest.root.join(RECEIPT))?;
    let committed = next.is_none() && current.as_ref() == Some(&journal.next);
    if (!committed && current != journal.prior) || next.as_ref().is_some_and(|h| h != &journal.next)
    {
        return Err(fail("Deployment receipt changed during recovery"));
    }
    // No target may have been written before the staged receipt existed.
    // A missing next file means either a commit or interrupted preparation.
    let pending = if next.is_some() {
        Some(serde_json::from_reader::<_, Receipt>(File::open(&staged)?)?)
    } else {
        None
    };
    let old = if pending.is_some() {
        receipt(&dest.root)?
    } else {
        Receipt::new()
    };
    let mut backups = Vec::new();
    for (i, c) in journal.changes.iter().enumerate().rev() {
        let backup = folder.join(i.to_string());
        if let Some(h) = hash(&backup)? {
            if c.before.as_ref() != Some(&h) {
                return Err(fail("Transaction backup changed"));
            }
            backups.push(backup.clone());
        }
        let Some(pending) = &pending else {
            continue;
        };
        let after = pending
            .get(&c.name)
            .map(|item| &item.hash)
            .or_else(|| old.get(&c.name).and_then(|item| item.original.as_ref()));
        if after != c.after.as_ref() || (after.is_none() && !old.contains_key(&c.name)) {
            return Err(fail(
                "Journal target disagrees with the deployment receipts",
            ));
        }
        let target = dest.path(&c.name)?;
        let tmp = sibling(&target, &journal.id, i);
        if let Some(h) = hash(&tmp)? {
            if c.after.as_ref() != Some(&h) && c.before.as_ref() != Some(&h) {
                return Err(fail(&format!(
                    "Preserving unexpected transfer file: {}",
                    tmp.display()
                )));
            }
            fs::remove_file(&tmp)?;
        }
        let existing = hash(&target)?;
        if existing == c.before {
            continue;
        }
        if existing != c.after {
            return Err(fail(&format!(
                "Conflict during recovery: {}",
                target.display()
            )));
        }
        if let Some(h) = &c.before {
            copy(&backup, &tmp, h)?;
            fs::rename(tmp, &target)?;
        } else if existing.is_some() {
            fs::remove_file(&target)?;
        }
    }
    // A foreign file is never a reason to recursively delete the directory.
    let expected = 1 + backups.len() + usize::from(next.is_some());
    if fs::read_dir(&folder)?.count() != expected {
        return Err(fail(
            "Unexpected files in GateKit/transaction. Preserved them for review.",
        ));
    }
    // Retire a new backup on rollback, or an old one after deselection.
    // In both cases the game must already have the exact original bytes.
    let retire = match (committed, pending.is_some()) {
        (true, _) => journal.restored_settings,
        (false, true) => journal.created_settings,
        (false, false) => None,
    };
    if let Some(original) = retire
        && let Some(saved) =
            crate::release::checked_revision(&dest.root.join(ORIGINAL), Some(&original))?
    {
        let settings = dest.path(SETTINGS)?;
        let _pin = crate::profile_shot::pin(&settings, false)?;
        if receipt(&dest.root)?
            .get(SETTINGS)
            .is_some_and(|item| item.original.is_some())
            || hash(&settings)? != Some(original)
        {
            return Err(fail("Preserving unverified module settings backup"));
        }
        remove_artifact(saved)?;
    }
    for backup in backups {
        fs::remove_file(backup)?;
    }
    if next.is_some() {
        fs::remove_file(staged)?;
    }
    remove_artifact(record)?;
    remove_artifact(directory).map(drop)
}

pub(super) fn apply(
    dest: &Destination,
    project: &Path,
    old: &Receipt,
    inputs: &BTreeMap<String, (PathBuf, String)>,
) -> io::Result<Value> {
    apply_local(
        dest,
        project,
        old,
        inputs,
        &BTreeSet::new(),
        &BTreeMap::new(),
    )
}
pub(super) fn apply_local(
    dest: &Destination,
    project: &Path,
    old: &Receipt,
    inputs: &BTreeMap<String, (PathBuf, String)>,
    imported: &BTreeSet<String>,
    projections: &BTreeMap<String, String>,
) -> io::Result<Value> {
    let mut next = old.clone();
    let mut changes = Vec::new();
    let mut retained = Vec::new();
    let mut unchanged = 0;
    let original_path = dest.root.join(ORIGINAL);
    let owners: BTreeMap<_, _> = old
        .iter()
        .map(|(name, item)| (name.to_lowercase(), (name, item)))
        .collect();
    let owned = old
        .iter()
        .filter_map(|(k, v)| (v.owner == project).then_some(k));
    let names: BTreeSet<_> = owned.chain(inputs.keys()).collect();
    let mut backup = None;
    for name in names {
        if let Some((previous, item)) = owners.get(&name.to_lowercase()) {
            if item.owner != project {
                return Err(fail(&format!("Another project owns {name}")));
            }
            if *previous != name {
                return Err(fail("Ambiguous filename case change"));
            }
        }
        let file = dest.path(name)?;
        // Unchanged outputs will not appear in the journal's copy loop.
        // Hold their read handles across the commit so their first digest
        // remains authoritative while another file is being staged.
        let mut hold = if inputs.contains_key(name) && file.try_exists()? {
            Some(crate::profile_shot::pin(&file, false)?)
        } else {
            None
        };
        let before = hash(&file)?;
        let mut original = old.get(name).and_then(|item| item.original.clone());
        let restore = if name == LOADER {
            if dest.player.is_none() {
                return Err(fail("Loader replacement requires a private Player view"));
            }
            dest.path(ORIGINAL_DLL)?
        } else {
            original_path.clone()
        };
        if original.is_some() && hash(&restore)? != original {
            return Err(fail("Original deployment backup is missing or changed"));
        }
        if name == LOADER && !old.contains_key(name) {
            let expected = &crate::installation::stock_images()["bink2w64.dll"];
            if before.as_ref() != Some(expected)
                || inputs.get(ORIGINAL_DLL).map(|p| &p.1) != Some(expected)
            {
                return Err(fail(
                    "Replacing a DLL requires a verified original and loader backup",
                ));
            }
            original = before.clone();
        }
        if let Some(actual) = &before {
            // A new profile may have had no settings file to back up. BG3 can
            // initialize that file during the first launch, or restore the
            // exact original. Accept only those two known states.
            let stock_reset = dest.player.is_some()
                && name == SETTINGS
                && actual == crate::content::RESET_SETTINGS_SHA;
            let restored = name == SETTINGS && original.as_ref() == Some(actual);
            if name == SETTINGS && (!old.contains_key(name) || (stock_reset && original.is_none()))
            {
                // An explicit settings mapping takes over the game's own file.
                // Save its exact bytes once, including any unrecognized fields.
                validate_settings(&file)?;
                if inputs.contains_key(name) {
                    if original_path.try_exists()? {
                        return Err(fail("Preserving an unowned module settings backup"));
                    }
                    backup = Some((file, actual.clone()));
                }
                original = Some(actual.clone());
            } else if !(name == LOADER && !old.contains_key(name))
                && !restored
                && !stock_reset
                && old.get(name).is_none_or(|item| item.hash != *actual)
            {
                return Err(fail(&format!("Foreign or locally modified file: {name}")));
            }
        }
        let after = if let Some((_, h)) = inputs.get(name) {
            next.insert(
                name.clone(),
                Item {
                    owner: project.to_owned(),
                    hash: h.clone(),
                    local: imported.contains(name),
                    original,
                    projection: projections.get(name).cloned(),
                },
            );
            Some(h.clone())
        } else {
            next.remove(name);
            original
        };
        if before != after {
            changes.push(Change {
                name: name.clone(),
                before,
                after,
            });
        } else {
            if let Some(file) = hold.take() {
                retained.push(file);
            }
            unchanged += 1;
        }
    }
    let prior = {
        let path = dest.root.join(RECEIPT);
        let _guard = if path.try_exists()? {
            Some(crate::profile_shot::pin(&path, false)?)
        } else {
            None
        };
        if receipt(&dest.root)? != *old {
            return Err(fail("Deployment receipt changed during preparation"));
        }
        hash(&path)?
    };
    let result = json!({"changed":changes.len(),"unchanged":unchanged,"managed":next.len()});
    if changes.is_empty() && *old == next {
        return Ok(result);
    }
    let dir = dest.root.join(TX);
    let journal = Journal {
        id: crate::profile::unique()?,
        container: container_key(dest)?,
        created_settings: backup.as_ref().map(|(_, sha)| sha.clone()),
        restored_settings: if !next.contains_key(SETTINGS) {
            old.get(SETTINGS).and_then(|item| item.original.clone())
        } else {
            None
        },
        prior,
        next: format!("{:x}", Sha256::digest(serde_json::to_vec(&next)?)),
        changes,
    };
    fs::create_dir(&dir)?;
    if let Err(error) = store(&dir.join("changes"), &journal) {
        fs::remove_dir(&dir)?;
        return Err(error);
    }
    let update = (|| -> io::Result<()> {
        for (i, c) in journal.changes.iter().enumerate() {
            let file = dest.path(&c.name)?;
            if sibling(&file, &journal.id, i).try_exists()? {
                return Err(fail("Staging path occupied"));
            }
            if let Some(h) = &c.before {
                copy(&file, &dir.join(i.to_string()), h)?;
            }
        }
        store(&dir.join("next"), &next)?;
        if let Some((file, sha)) = backup {
            copy(&file, &original_path, &sha)?;
        }
        for (i, c) in journal.changes.iter().enumerate() {
            let file = dest.path(&c.name)?;
            let tmp = sibling(&file, &journal.id, i);
            if let Some(h) = &c.after {
                // The canonical loader name sorts before its backup. Restore
                // from that verified copy before retiring the backup itself.
                let source = match inputs.get(&c.name) {
                    Some((path, _)) => path.clone(),
                    None if c.name == LOADER => dest.path(ORIGINAL_DLL)?,
                    None => original_path.clone(),
                };
                copy(&source, &tmp, h)?;
            }
            if hash(&file)? != c.before {
                return Err(fail("Destination changed during deployment"));
            }
            match (&c.before, &c.after) {
                (None, Some(_)) => crate::move_new(&tmp, &file)?,
                (Some(_), Some(_)) => fs::rename(tmp, &file)?,
                (_, None) => fs::remove_file(&file)?,
            }
            if c.after.is_some() {
                retained.push(crate::profile_shot::pin(&file, false)?);
                if hash(&file)? != c.after {
                    return Err(fail("Published file changed before commit"));
                }
            }
        }
        for change in journal.changes.iter().filter(|c| c.after.is_none()) {
            if dest.path(&change.name)?.try_exists()? {
                return Err(fail("Retired file reappeared before commit"));
            }
        }
        if hash(&dest.root.join(RECEIPT))? != journal.prior {
            return Err(fail("Deployment receipt changed"));
        }
        fs::rename(dir.join("next"), dest.root.join(RECEIPT))?;
        Ok(())
    })();
    // Rollback may need to replace a file already published by this transaction.
    drop(retained);
    recover(dest)?;
    update?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_empty_transaction_can_recover_without_a_journal() -> io::Result<()> {
        let parent = crate::profile::resolve(std::env::current_exe()?.parent().unwrap())?;
        let base = parent.join(format!("deployment-windows-{}", crate::profile::unique()?));
        let game = base.join("source");
        let root = base.join("profile");
        fs::create_dir(&base)?;
        fs::create_dir_all(game.join("bin"))?;
        fs::create_dir(game.join("Data"))?;
        for name in [
            "bin/bg3.exe",
            "bin/bg3_dx11.exe",
            "bin/SDL2.dll",
            "Data/Game.pak",
        ] {
            fs::write(game.join(name), name)?;
        }
        crate::installation::create(&game, &root, true)?;
        let tx = root.join(TX);
        let changes = tx.join("changes");
        let result = (|| -> io::Result<()> {
            // The writer died just before publishing the journal.
            fs::create_dir(&tx)?;
            let lock = crate::profile::lock(&root)?;
            assert!(!tx.try_exists()?);
            let source = base.join("payload");
            fs::write(&source, b"selected")?;
            let dest = Destination::ordinary(&root)?;
            let files =
                BTreeMap::from([("bin/version.dll".into(), (source.clone(), digest(&source)?))]);
            apply(&dest, &base.join("gatekit.toml"), &Receipt::new(), &files)?;
            let committed = receipt(&root)?;
            assert_eq!(committed.len(), 1);

            // Cleanup lost power between deleting the journal and its directory.
            fs::create_dir(&tx)?;
            assert!(crate::profile::lock(&root).is_err());
            assert!(tx.is_dir());
            drop(lock);
            drop(crate::profile::lock(&root)?);
            assert!(!tx.try_exists()?);
            assert_eq!(receipt(&root)?, committed);
            assert_eq!(fs::read(dest.path("bin/version.dll")?)?, b"selected");

            fs::create_dir(&tx)?;
            let unknown = tx.join("notes");
            fs::write(&unknown, b"keep")?;
            assert!(crate::profile::lock(&root).is_err());
            assert_eq!(fs::read(&unknown)?, b"keep");
            fs::rename(unknown, &changes)?;
            assert!(crate::profile::lock(&root).is_err());
            assert_eq!(fs::read(&changes)?, b"keep");
            fs::remove_file(&changes)?;
            fs::hard_link(&source, &changes)?;
            assert!(crate::profile::lock(&root).is_err());
            assert!(same_file::is_same_file(&source, &changes)?);
            fs::remove_file(&changes)?;
            fs::remove_dir(&tx)?;
            fs::write(&tx, b"replacement")?;
            assert!(crate::profile::lock(&root).is_err());
            assert_eq!(fs::read(&tx)?, b"replacement");
            assert_eq!(receipt(&root)?, committed);
            Ok(())
        })();
        installation::remove_data(&root)?;
        crate::validate_tree(&base, true)?;
        if crate::profile::resolve(&base)? == base && base.parent() == Some(parent.as_path()) {
            fs::remove_dir_all(base)?;
        }
        result
    }

    #[test]
    fn private_transaction_rolls_back_both_roots_and_rejects_moved_journal() -> io::Result<()> {
        let parent = crate::profile::resolve(std::env::current_exe()?.parent().unwrap())?;
        let base = parent.join(format!("deployment-recovery-{}", crate::profile::unique()?));
        let root = base.join("view");
        let data = root.join("Game/Data");
        let player = base.join("player");
        fs::create_dir(&base)?;
        fs::create_dir_all(root.join("GateKit"))?;
        fs::create_dir_all(&data)?;
        fs::create_dir(&player)?;
        fs::write(root.join("workspace.id"), crate::profile::unique()?)?;
        let owner = root.join("GateKit/package-resources");
        let dest = Destination {
            data,
            root: root.clone(),
            player: Some(player.clone()),
        };
        let input = base.join("input");
        fs::write(&input, b"first")?;
        let digest = digest(&input)?;
        let mut items = BTreeMap::from([
            (
                "Data/Public/ok.lsfx".into(),
                (input.clone(), digest.clone()),
            ),
            ("Mods/Example.pak".into(), (input.clone(), digest.clone())),
        ]);
        apply(&dest, &owner, &Receipt::new(), &items)?;
        let old = receipt(&root)?;
        // Both old targets have been removed by the time this stale input
        // fails its digest check. The rollback restores both storage roots.
        fs::write(&input, b"second")?;
        items.clear();
        items.insert("bin/changing.dll".into(), (input.clone(), digest));
        assert!(apply(&dest, &owner, &old, &items).is_err());
        assert_eq!(fs::read(dest.data.join("Public/ok.lsfx"))?, b"first");
        assert_eq!(fs::read(player.join("Mods/Example.pak"))?, b"first");
        assert_eq!(receipt(&root)?, old);
        assert!(!root.join(TX).exists());

        // A failed first takeover must not leave a backup that will block
        // another attempt after the player changes their module order.
        let settings = dest.path(SETTINGS)?;
        let initial = include_str!("../../fixtures/Research-modsettings.lsx");
        let updated = include_str!("../../fixtures/ModDev-modsettings.lsx");
        fs::write(&settings, initial)?;
        fs::write(&input, updated)?;
        items.clear();
        items.insert(SETTINGS.into(), (input.clone(), "0".repeat(64)));
        assert!(apply(&dest, &owner, &old, &items).is_err());
        assert_eq!(fs::read_to_string(&settings)?, initial);
        assert!(!root.join(ORIGINAL).exists());
        assert!(!root.join(TX).exists());
        let changed = format!("{initial}\n");
        fs::write(&settings, &changed)?;
        items.get_mut(SETTINGS).unwrap().1 = crate::digest(&input)?;
        apply(&dest, &owner, &old, &items)?;
        assert_eq!(fs::read_to_string(root.join(ORIGINAL))?, changed);
        apply(&dest, &owner, &receipt(&root)?, &BTreeMap::new())?;
        assert_eq!(fs::read_to_string(&settings)?, changed);
        assert!(!root.join(ORIGINAL).exists());

        let tx = root.join(TX);
        fs::create_dir(&tx)?;
        store(
            &tx.join("changes"),
            &Journal {
                id: crate::profile::unique()?,
                container: container_key(&dest)?,
                created_settings: None,
                restored_settings: None,
                prior: hash(&root.join(RECEIPT))?,
                next: "unused".into(),
                changes: vec![],
            },
        )?;
        let foreign = Destination {
            root: root.clone(),
            data: dest.data.clone(),
            player: Some(base.join("other")),
        };
        assert!(recover(&foreign).is_err());
        assert!(tx.join("changes").exists());
        recover(&dest)?;
        assert!(!tx.exists());
        crate::validate_tree(&base, true)?;
        if crate::profile::resolve(&base)? == base && base.parent() == Some(parent.as_path()) {
            fs::remove_dir_all(base)?;
        }
        Ok(())
    }

    #[test]
    fn deploy_update_and_recovery() -> io::Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("gatekit-txn-{}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("GateKit"))?;
        let dest = Destination {
            data: root.clone(),
            root: root.clone(),
            player: None,
        };
        let source = root.join("build.dll");
        fs::write(&source, b"old")?;
        let project = root.join("gatekit.toml");
        let mut items =
            BTreeMap::from([("bin/version.dll".into(), (source.clone(), digest(&source)?))]);
        let target = dest.path("bin/version.dll")?;
        apply(&dest, &project, &Receipt::new(), &items)?;
        let old = receipt(&root)?;
        assert_eq!(apply(&dest, &project, &old, &items)?["changed"], 0);
        fs::write(&source, b"new")?;
        items.get_mut("bin/version.dll").unwrap().1 = digest(&source)?;
        apply(&dest, &project, &old, &items)?;
        assert_eq!(fs::read(&target)?, b"new");
        let next = receipt(&root)?;
        fs::write(&target, b"foreign")?;
        assert!(apply(&dest, &project, &next, &BTreeMap::new()).is_err());
        assert_eq!(fs::read(&target)?, b"foreign");
        let dir = root.join(TX);
        fs::create_dir(&dir)?;
        fs::copy(&source, dir.join("0"))?;
        let mut interrupted = old;
        interrupted.get_mut("bin/version.dll").unwrap().hash = digest(&target)?;
        store(&dir.join("next"), &interrupted)?;
        store(
            &dir.join("changes"),
            &Journal {
                id: "a-1".into(),
                container: None,
                created_settings: None,
                restored_settings: None,
                prior: hash(&root.join(RECEIPT))?,
                next: digest(&dir.join("next"))?,
                changes: vec![Change {
                    name: "bin/version.dll".into(),
                    before: hash(&source)?,
                    after: hash(&target)?,
                }],
            },
        )?;
        let other = sibling(&target, "a-1", 0);
        fs::write(&other, b"unrelated")?;
        assert!(recover(&dest).is_err());
        assert_eq!(fs::read(&other)?, b"unrelated");
        fs::remove_file(other)?;
        let private = dir.join("unrelated");
        fs::write(&private, b"unrelated")?;
        assert!(recover(&dest).is_err());
        assert_eq!(fs::read(&private)?, b"unrelated");
        fs::remove_file(private)?;
        recover(&dest)?;
        assert_eq!(fs::read(&target)?, b"new");
        apply(&dest, &project, &next, &BTreeMap::new())?;
        assert!(!target.exists());
        fs::remove_dir_all(root)
    }
    #[test]
    fn unsafe_targets() {
        for name in [
            "bin/../file",
            "bin/version.dll:stream",
            "Data/Localization/English.pak",
            "Data/Game.pak",
            "Mods/x.exe",
            "bin/NUL.dll",
            "C:/file",
            "/absolute",
            "bin/bg3.exe",
            "bin/./test",
            "Data/Video/Splash_Logo_Larian.bk2",
        ] {
            assert!(key(name).is_err(), "{name}");
        }
        assert!(key("bin/AnyMod/Settings.exe").is_ok());
    }
}
