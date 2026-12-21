//! Transactional inventory-based installation of portable Windows bundles.
use crate::{checked, digest, move_new, validate_writable_file};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};
mod download;
mod platform;
#[cfg(test)]
mod tests;
pub use download::{github, https};
pub use platform::UpdateOwner;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Progress {
    pub phase: String,
    pub done: usize,
    pub total: usize,
}

const MANIFEST: &str = "gatekit-release.json";

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: String,
    repository: Option<String>,
    #[serde(deserialize_with = "inventory_files")]
    files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    managed_dirs: BTreeSet<String>,
}

fn inventory_files<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Files;
    impl<'de> serde::de::Visitor<'de> for Files {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a unique digest per release file")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut files = BTreeMap::new();
            while let Some((key, digest)) = map.next_entry()? {
                if files.insert(key, digest).is_some() {
                    return Err(serde::de::Error::custom("Duplicate release member"));
                }
            }
            Ok(files)
        }
    }
    input.deserialize_map(Files)
}

fn inventory_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let file = gatekit_session::pin(path, false)?;
    crate::validate_private_handle(&file, path)?;
    let mut bytes = Vec::new();
    file.take((8 << 20) + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn err(s: impl Into<String>) -> io::Error {
    io::Error::other(s.into())
}

fn validate_name(key: &str) -> io::Result<()> {
    let head = key.split('/').next().unwrap().to_ascii_lowercase();
    if head.starts_with(".gatekit") || head.eq_ignore_ascii_case(MANIFEST) {
        return Err(err("Reserved release path"));
    }
    gatekit_packages::path::relative(key)
}
impl Manifest {
    fn parse(data: &[u8]) -> io::Result<Self> {
        let manifest = Self::parse_installed(data)?;
        if manifest.files.contains_key("GateKit Manager.exe")
            && !manifest.files.contains_key("gatekit-network.exe")
        {
            return Err(err("Missing gatekit-network.exe from release inventory"));
        }
        Ok(manifest)
    }

    // A new component is required in the incoming bundle, but the previous
    // installation can only own and restore files listed in its own inventory.
    fn parse_installed(data: &[u8]) -> io::Result<Self> {
        if data.len() > 8 << 20 {
            return Err(err("Release inventory too large"));
        }
        let manifest: Self = serde_json::from_slice(data)?;
        let mut names = BTreeSet::new();
        for (key, hash) in &manifest.files {
            validate_name(key)?;
            if !names.insert(key.to_lowercase())
                || hash.len() != 64
                || !hash.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return Err(err("Duplicate release path or invalid SHA-256"));
            }
        }
        let valid = manifest.directories();
        if valid.iter().any(|dir| !names.insert(dir.to_lowercase())) {
            return Err(err("Ambiguous release directory"));
        }
        if !manifest.managed_dirs.is_subset(&valid) {
            return Err(err("Invalid release directories"));
        }
        let expected: &[&str] = if manifest.files.contains_key("GateKit Manager.exe") {
            &[
                "GateKit Manager.exe",
                "gatekit.exe",
                "Runtime/GateKit.dll",
                "Runtime/GateKitMedia.dll",
            ]
        } else {
            &["candlekeep.exe", "tadpole.exe"]
        };
        for &name in expected {
            if !manifest.files.contains_key(name) {
                return Err(err(format!("Missing {name} from release inventory")));
            }
        }
        Ok(manifest)
    }
    fn directories(&self) -> BTreeSet<String> {
        self.files
            .keys()
            .flat_map(|s| s.match_indices('/').map(|(i, _)| s[..i].to_owned()))
            .collect()
    }

    fn read(root: &Path) -> io::Result<Self> {
        Self::parse(&inventory_bytes(&root.join(MANIFEST))?)
    }
}
fn target(root: &Path, name: &str, create: bool) -> io::Result<PathBuf> {
    let mut path = root.to_owned();
    for part in name.split('/').take(name.split('/').count() - 1) {
        path.push(part);
        if !path.try_exists()? {
            if !create {
                return Ok(root.join(name));
            }
            fs::create_dir(&path)?;
        }
        if !checked(&path)?.is_dir() {
            return Err(err("Unexpected installation path"));
        }
    }
    let dest = root.join(name);
    if fs::symlink_metadata(&dest).is_ok() {
        validate_writable_file(&dest)?;
    }
    Ok(dest)
}

/// Keep publication ownership on the original handles, even as files move
/// between the installation, the incoming tree and rollback storage.
#[derive(Default)]
struct Publication {
    dirs: BTreeSet<String>,
    unchanged: Vec<File>,
    incoming: BTreeMap<String, File>,
    previous: BTreeMap<String, File>,
    journal: Option<File>,
}

impl Publication {
    fn entry(&mut self, dir: &Path, key: &str) -> io::Result<PathBuf> {
        self.dirs
            .extend(key.match_indices('/').map(|(i, _)| key[..i].to_owned()));
        target(dir, key, true)
    }

    fn create(&mut self, dir: &Path, key: &str) -> io::Result<&mut File> {
        let path = self.entry(dir, key)?;
        let file = crate::profiles::new_artifact(&path)?;
        Ok(self.incoming.entry(key.to_owned()).or_insert(file))
    }

    fn confirm(&self, key: &str, path: &Path) -> io::Result<()> {
        let file = self
            .incoming
            .get(key)
            .ok_or_else(|| err("Missing verified release member"))?;
        crate::profiles::confirm_artifact(file, path)
    }
}

fn unpack(
    archive: &Path,
    stage: &Path,
    files: &mut Publication,
    root: &Path,
    old: Option<&Manifest>,
    progress: &mut dyn FnMut(Progress) -> io::Result<()>,
) -> io::Result<Manifest> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    let mut bytes = Vec::new();
    zip.by_name(MANIFEST)?
        .take((8 << 20) + 1)
        .read_to_end(&mut bytes)?;
    let manifest = Manifest::parse(&bytes)?;
    let mut seen = BTreeSet::new();
    let mut budget = 5u64 << 30;
    let total = zip.len();
    let mut free = platform::available(root)?;
    for i in 0..total {
        progress(Progress {
            phase: "Verifying archive".into(),
            done: i,
            total,
        })?;
        let item = zip.by_index(i)?;
        if item.is_dir() || item.name() == MANIFEST {
            continue;
        }
        let key = item.name().to_owned();
        let hash = manifest
            .files
            .get(&key)
            .ok_or_else(|| err(format!("Unlisted file: {key}")))?;
        if !item.is_file() || !seen.insert(key.clone()) {
            return Err(err("Unexpected release member"));
        }
        budget = budget
            .checked_sub(item.size())
            .ok_or_else(|| err("Release exceeds extraction budget"))?;
        // Reuse an installed file only after checking the supplied bytes as
        // well. Keep the exact local revision through the inventory move.
        if old
            .and_then(|m| m.files.get(&key))
            .is_some_and(|h| h.eq_ignore_ascii_case(hash))
            && target(root, &key, false)?.is_file()
        {
            use sha2::{Digest, Sha256};
            let size = item.size();
            let mut sha = Sha256::new();
            if io::copy(&mut item.take(size + 1), &mut sha)? != size
                || !format!("{:x}", sha.finalize()).eq_ignore_ascii_case(hash)
            {
                return Err(err(format!("Integrity check failed: {key}")));
            }
            let path = root.join(&key);
            let installed = gatekit_session::pin(&path, false)?;
            crate::validate_private_handle(&installed, &path)?;
            files.unchanged.push(installed);
            continue;
        }
        free = free
            .checked_sub(item.size())
            .ok_or_else(|| err("Insufficient space on destination volume"))?;
        let f = files.create(stage, &key)?;
        let size = item.size();
        if io::copy(&mut item.take(size + 1), f)? != size
            || !digest(&stage.join(&key))?.eq_ignore_ascii_case(hash)
        {
            return Err(err(format!("Integrity check failed: {key}")));
        }
        f.sync_all()?;
    }
    if seen.len() != manifest.files.len() {
        return Err(err("Incomplete release"));
    }
    progress(Progress {
        phase: "Verifying archive".into(),
        done: total,
        total,
    })?;
    Ok(manifest)
}

#[derive(Serialize, Deserialize)]
struct Change {
    name: String,
    before: Option<String>,
    after: Option<String>,
}

fn stage_pid(token: &str) -> Option<u32> {
    let (stamp, pid) = token.split_once('-')?;
    let stamp = u64::from_str_radix(stamp, 16).ok()?;
    let pid = u32::from_str_radix(pid, 16).ok()?;
    (pid != 0 && stamp != 0 && format!("{stamp:x}-{pid:x}") == token).then_some(pid)
}

/// Hold the exact private file verified against a publication receipt until
/// it has been moved or retired. A missing name is distinct from a mismatch.
pub fn checked_revision(path: &Path, expected: Option<&str>) -> io::Result<Option<File>> {
    use sha2::{Digest, Sha256};
    let mut file = match platform::transaction_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let mut sha = Sha256::new();
    io::copy(&mut file, &mut sha)?;
    if !expected.is_some_and(|v| v.eq_ignore_ascii_case(&format!("{:x}", sha.finalize()))) {
        return Err(err(format!("Review modified file {}", path.display())));
    }
    Ok(Some(file))
}

fn staged(entry: &fs::DirEntry) -> bool {
    entry
        .file_name()
        .to_string_lossy()
        .strip_prefix(".gatekit-stage-")
        .is_some_and(|s| stage_pid(s).is_some())
}

/// Finish an interrupted publication before a portable application uses any
/// of its other binaries. Read-only installations need no lock on clean startup.
pub fn recover_bundle(
    root: &Path,
    manager: bool,
    mut progress: impl FnMut(Progress) -> io::Result<()>,
) -> io::Result<bool> {
    if !root.try_exists()? {
        return Ok(false);
    }
    let root = crate::profile::resolve(root)?;
    let _route = crate::player::hold_route(&root)?;
    let mut entries = fs::read_dir(&root)?;
    if !entries.try_fold(false, |found, entry| {
        Ok::<_, io::Error>(found || staged(&entry?))
    })? {
        return Ok(false);
    }
    if root
        .ancestors()
        .any(|path| path.join("workspace.id").exists())
    {
        return Err(err("Choose a folder outside profile data"));
    }
    let _lock = platform::publication_lock(&root)?;
    let exe = crate::profile::resolve(&env::current_exe()?)?;
    let image = (exe.parent() == Some(&root))
        .then(|| digest(&exe))
        .transpose()?;
    let restored = recover(&root, Some(manager), &mut progress);
    if let Some(hash) = image
        && digest(&exe).is_ok_and(|after| after != hash)
    {
        return Err(err(
            "The interrupted update restored a different executable. Restart GateKit.",
        ));
    }
    restored
}

// Empty staging directories can disappear after publication. Recreate only
// parents of verified rollback destinations and pin each before descending.
fn prepare_rollback(
    root: &Path,
    moves: &[(PathBuf, PathBuf, File)],
) -> io::Result<BTreeMap<PathBuf, Vec<File>>> {
    let mut held = BTreeMap::new();
    for (_, destination, _) in moves {
        let parent = destination
            .parent()
            .and_then(|p| p.strip_prefix(root).ok())
            .ok_or_else(|| err("Invalid rollback destination"))?;
        let mut path = root.to_owned();
        for part in parent.components() {
            let std::path::Component::Normal(name) = part else {
                return Err(err("Invalid rollback directory"));
            };
            path.push(name);
            if held.contains_key(&path) {
                continue;
            }
            if !path.try_exists()? {
                fs::create_dir(&path)?;
            }
            held.insert(path.clone(), crate::player::hold_route(&path)?);
        }
    }
    Ok(held)
}

// Publication moves files on one volume. A persisted list of expected hashes
// lets the next installer distinguish an interrupted move from a user edit.
fn recover(
    root: &Path,
    kind: Option<bool>,
    progress: &mut dyn FnMut(Progress) -> io::Result<()>,
) -> io::Result<bool> {
    let mut restored = false;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let tx = entry.path();
        if !staged(&entry) || !checked(&tx)?.is_dir() {
            continue;
        }
        let pending = tx.join("pending.json");
        let committed = tx.join("committed.json");
        let done = committed.try_exists()?;
        if done && pending.try_exists()? {
            return Err(err("Ambiguous release journal"));
        }
        let record = if done { committed } else { pending };
        if !record.try_exists()? {
            continue;
        }
        crate::validate_tree(&tx, true)?;
        let route = crate::player::hold_route(&tx)?;
        let journal = platform::transaction_file(&record)?;
        if journal.metadata()?.len() > 32 << 20 {
            return Err(err("Oversized release transaction"));
        }
        let mut bytes = Vec::new();
        (&journal).read_to_end(&mut bytes)?;
        let (owner, steps): (PathBuf, Vec<Change>) = serde_json::from_slice(&bytes)?;
        if owner != root
            || steps.last().is_none_or(|s| s.name != MANIFEST)
            || serde_json::to_vec(&(&owner, &steps))? != bytes
        {
            return Err(err("Invalid release transaction"));
        }
        let manager = verify_recovery(root, &tx, &steps, done, kind)?;
        let mut names = BTreeSet::new();
        let mut rollback = Vec::new();
        let mut remove = Vec::new();
        let mut keep = Vec::new();
        for step in steps.iter().rev() {
            if !names.insert(step.name.to_lowercase())
                || (step.before.is_none() && step.after.is_none())
                || [&step.before, &step.after]
                    .into_iter()
                    .flatten()
                    .any(|hash| hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()))
            {
                return Err(err("Invalid release change"));
            }
            if step.name != MANIFEST {
                validate_name(&step.name)?;
                check_destination(&step.name, manager)?;
            }
            let original = target(&tx.join("previous"), &step.name, false)?;
            let staged = target(&tx.join("new"), &step.name, false)?;
            let path = target(root, &step.name, false)?;
            let previous = checked_revision(&original, step.before.as_deref())?;
            let incoming = checked_revision(&staged, step.after.as_deref())?;
            if done {
                let current = checked_revision(&path, step.after.as_deref())?;
                if incoming.is_some() || current.is_some() != step.after.is_some() {
                    return Err(err(format!(
                        "Incomplete committed release at {}",
                        path.display()
                    )));
                }
                keep.extend(current);
                remove.extend(previous.map(|file| (original, file)));
                continue;
            }
            if previous.is_none() && step.before.is_some() {
                // The previous file was never moved or has already been
                // restored. Missing backups alone do not prove either.
                keep.push(
                    checked_revision(&path, step.before.as_deref())?
                        .ok_or_else(|| err(format!("Missing original file {}", path.display())))?,
                );
                remove.extend(incoming.map(|file| (staged, file)));
                continue;
            }
            if let Some(file) = checked_revision(&path, step.after.as_deref())? {
                if incoming.is_some() {
                    return Err(err(format!("Ambiguous recovery file {}", path.display())));
                }
                rollback.push((path.clone(), staged.clone(), file.try_clone()?));
                remove.push((staged, file));
            } else if previous.is_some() && step.after.is_some() && incoming.is_none() {
                return Err(err(format!("Missing replacement file {}", path.display())));
            } else {
                remove.extend(incoming.map(|file| (staged, file)));
            }
            if let Some(file) = previous {
                rollback.push((original, path, file.try_clone()?));
                keep.push(file);
            }
        }
        // Verify the entire transaction before altering even its first
        // path. Keep the journal until all authorized deletions complete.
        let directories = prepare_rollback(root, &rollback)?;
        let total = rollback.len() + remove.len();
        let mut advance = |done| {
            progress(Progress {
                phase: "Recovering files".into(),
                done,
                total,
            })
        };
        let rolled_back = rollback.len();
        for (index, (source, destination, file)) in rollback.into_iter().enumerate() {
            advance(index)?;
            crate::profiles::confirm_artifact(&file, &source)?;
            move_new(&source, &destination)?;
        }
        // Keep the inventory proof until every payload has been retired.
        // Steps were visited in reverse order, starting with the inventory.
        for (index, (path, file)) in remove.into_iter().rev().enumerate() {
            advance(rolled_back + index)?;
            crate::profiles::confirm_artifact(&file, &path)?;
            crate::profiles::remove_artifact(file)?;
        }
        drop(keep);
        drop(directories);
        for step in &steps {
            for dir in ["previous", "new"] {
                let base = tx.join(dir);
                let path = base.join(&step.name);
                for parent in path.ancestors().skip(1).take_while(|d| *d != base) {
                    let _ = fs::remove_dir(parent);
                }
            }
        }
        crate::profiles::confirm_artifact(&journal, &record)?;
        crate::profiles::remove_artifact(journal)?;
        for dir in ["previous", "new"] {
            let _ = fs::remove_dir(tx.join(dir));
        }
        drop(route);
        let _ = fs::remove_dir(tx);
        restored = true;
    }
    Ok(restored)
}

fn verify_recovery(
    root: &Path,
    tx: &Path,
    steps: &[Change],
    done: bool,
    mut manager: Option<bool>,
) -> io::Result<bool> {
    let change = steps
        .last()
        .ok_or_else(|| err("Missing release transaction"))?;
    let previous = tx.join("previous").join(MANIFEST);
    let incoming = tx.join("new").join(MANIFEST);
    let current = root.join(MANIFEST);
    let original_in_place = !done && change.before.is_some() && !previous.try_exists()?;
    for (after, expected, path) in [
        (
            false,
            &change.before,
            if original_in_place {
                &current
            } else {
                &previous
            },
        ),
        (
            true,
            &change.after,
            if original_in_place || incoming.try_exists()? {
                &incoming
            } else {
                &current
            },
        ),
    ] {
        let inventory = if let Some(hash) = expected {
            if let Some(mut pin) = checked_revision(path, Some(hash))? {
                pin.rewind()?;
                let mut bytes = Vec::new();
                pin.take((8 << 20) + 1).read_to_end(&mut bytes)?;
                let data = if after {
                    Manifest::parse(&bytes)?
                } else {
                    Manifest::parse_installed(&bytes)?
                };
                let kind =
                    *manager.get_or_insert_with(|| data.files.contains_key("GateKit Manager.exe"));
                check_kind(&data, kind)?;
                Some(data)
            } else if after == done {
                return Err(err("Missing recovery inventory"));
            } else {
                // A previous cleanup may already have removed the discarded
                // inventory. In that case no corresponding payload may remain.
                for step in &steps[..steps.len() - 1] {
                    validate_name(&step.name)?;
                    let base = if after { "new" } else { "previous" };
                    if tx.join(base).join(&step.name).try_exists()?
                        || (after && step.before.is_none() && root.join(&step.name).try_exists()?)
                    {
                        return Err(err("Missing inventory for discarded release files"));
                    }
                }
                continue;
            }
        } else {
            None
        };
        for step in &steps[..steps.len() - 1] {
            let expected = if after { &step.after } else { &step.before };
            if let Some(digest) = expected
                && !inventory
                    .as_ref()
                    .and_then(|m| m.files.get(&step.name))
                    .is_some_and(|hash| hash.eq_ignore_ascii_case(digest))
            {
                return Err(err("Recovery entry is absent from the release inventory"));
            }
        }
    }
    Ok(manager.unwrap_or(false))
}

fn changes(root: &Path, old: Option<&Manifest>, new: Option<&Manifest>) -> io::Result<Vec<Change>> {
    let mut paths = BTreeSet::new();
    for m in [old, new].into_iter().flatten() {
        paths.extend(m.files.keys());
    }
    let mut updates = vec![];
    for name in paths {
        let dst = target(root, name, false)?;
        let after = new.and_then(|m| m.files.get(name));
        let before = if dst.try_exists()? {
            let current = digest(&dst)?;
            if !old
                .and_then(|m| m.files.get(name))
                .is_some_and(|h| h.eq_ignore_ascii_case(&current))
            {
                return Err(err(format!(
                    "Unmanaged or modified file: {}",
                    dst.display()
                )));
            }
            if after.is_some_and(|h| h.eq_ignore_ascii_case(&current)) {
                continue;
            }
            Some(current)
        } else {
            None
        };
        if before.is_some() || after.is_some() {
            updates.push(Change {
                name: name.clone(),
                before,
                after: after.cloned(),
            });
        }
    }
    Ok(updates)
}

fn managed_folder(root: &Path) -> io::Result<PathBuf> {
    let root = std::path::absolute(root)?;
    for p in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !p.try_exists()? {
            fs::create_dir(p)?;
        }
        if !checked(p)?.is_dir() {
            return Err(err("Expected an ordinary installation directory"));
        }
        if (p.join("bin/bg3.exe").try_exists()? || p.join("bin/bg3_dx11.exe").try_exists()?)
            && !root.starts_with(p.join("GateKit"))
        {
            return Err(err("Choose a directory outside the game installation"));
        }
    }
    if root.parent().is_none()
        || root.join("bg3.exe").try_exists()?
        || root.join("bg3_dx11.exe").try_exists()?
    {
        return Err(err("Choose a separate GateKit directory"));
    }
    fs::canonicalize(root)
}

fn remove_empty(root: &Path, dirs: &BTreeSet<String>) {
    for name in dirs.iter().rev() {
        if let Ok(path) = crate::profile::resolve(&root.join(name)) {
            let _ = fs::remove_dir(path);
        }
    }
}

#[cfg(test)]
fn publish(root: &Path, archive: Option<&Path>) -> io::Result<Value> {
    publish_with(root, archive, false, None, &mut |_| Ok(()))
}
fn publish_with(
    root: &Path,
    archive: Option<&Path>,
    manager: bool,
    expected: Option<&str>,
    progress: &mut dyn FnMut(Progress) -> io::Result<()>,
) -> io::Result<Value> {
    let _archive = archive
        .map(|path| gatekit_session::pin(path, false))
        .transpose()?;
    if let Some(path) = archive {
        archive_version(path, manager)?;
    }
    for ancestor in root.ancestors() {
        if ancestor.join("workspace.id").exists() {
            return Err(err("Choose a folder outside profile data"));
        }
    }
    let removing = archive.is_none();
    if removing && !root.is_dir() {
        return Err(err("GateKit directory does not exist"));
    }
    let root = managed_folder(root)?;
    let _route = crate::player::hold_route(&root)?;
    let _lock = platform::publication_lock(&root)?;
    recover(&root, None, progress)?;
    let inventory = target(&root, MANIFEST, false)?;
    let (old, old_digest) = if inventory.try_exists()? {
        use sha2::{Digest, Sha256};
        let bytes = inventory_bytes(&inventory)?;
        let release = Manifest::parse_installed(&bytes)?;
        // Recovery can restore the inventory itself. Check it here,
        // under the lock, before preparing an update or removal.
        check_kind(&release, manager)?;
        (Some(release), Some(format!("{:x}", Sha256::digest(&bytes))))
    } else {
        (None, None)
    };
    if removing && old.is_none() {
        return Err(err("Missing GateKit release inventory"));
    }
    if expected.is_some() && expected != old_digest.as_deref() {
        return Err(err("Installed release changed before publication"));
    }
    let mut own_image = None;
    let token = crate::profile::unique()?;
    let tx = root.join(format!(".gatekit-stage-{token}"));
    fs::create_dir(&tx)?;
    let incoming = tx.join("new");
    let rollback = tx.join("previous");
    let mut restored = true;
    let mut files = Publication::default();
    let result = (|| {
        fs::create_dir(&incoming)?;
        fs::create_dir(&rollback)?;
        let mut new = archive
            .map(|p| unpack(p, &incoming, &mut files, &root, old.as_ref(), progress))
            .transpose()?;
        if let Some(release) = &new {
            check_kind(release, manager)?;
        }
        let mut steps = changes(&root, old.as_ref(), new.as_ref())?;
        if let Some(step) = steps.iter().find(|s| s.name == "gatekit.exe")
            && let Some(before) = &step.before
            && same_file::is_same_file(root.join("gatekit.exe"), env::current_exe()?)?
        {
            own_image = Some((before.clone(), step.after.clone()));
        }
        let mut obsolete = old.map(|m| m.managed_dirs).unwrap_or_default();
        let mut created = BTreeSet::new();
        let after = if let Some(release) = &mut new {
            release.managed_dirs.clear();
            for name in release.directories() {
                let missing = !root.join(&name).try_exists()?;
                if missing {
                    created.insert(name.clone());
                }
                if obsolete.remove(&name) || missing {
                    release.managed_dirs.insert(name);
                }
            }
            let path = incoming.join(MANIFEST);
            let file = files.create(&incoming, MANIFEST)?;
            file.write_all(&serde_json::to_vec(release)?)?;
            file.sync_all()?;
            Some(digest(&path)?)
        } else {
            None
        };
        steps.push(Change {
            name: MANIFEST.to_owned(),
            before: old_digest,
            after,
        });
        let pending = tx.join("pending.json");
        let journal = files
            .journal
            .insert(crate::profiles::new_artifact(&tx.join("list.tmp"))?);
        serde_json::to_writer(&mut *journal, &(&root, &steps))?;
        journal.sync_all()?;
        move_new(&tx.join("list.tmp"), &pending)?;
        let mut applied = vec![];
        let result = (|| {
            for (i, change) in steps.iter().enumerate() {
                progress(Progress {
                    phase: if removing {
                        "Removing files"
                    } else {
                        "Installing files"
                    }
                    .into(),
                    done: i,
                    total: steps.len(),
                })?;
                let name = &change.name;
                let dst = target(&root, name, true)?;
                let from = incoming.join(name);
                let backup = if let Some(sha) = &change.before {
                    let b = files.entry(&rollback, name)?;
                    move_new(&dst, &b)
                        .map_err(|e| err(format!("Cannot replace {}: {e}", dst.display())))?;
                    applied.push((change, false));
                    // The name can change between the preflight and this rename.
                    let saved = checked_revision(&b, Some(sha))?
                        .ok_or_else(|| err(format!("File changed during update: {name}")))?;
                    files.previous.insert(name.to_owned(), saved);
                    true
                } else {
                    false
                };
                if change.after.is_some() {
                    files.confirm(name, &from)?;
                    move_new(&from, &dst)?;
                    if !backup {
                        applied.push((change, true));
                    } else {
                        applied.last_mut().unwrap().1 = true;
                    }
                }
            }
            progress(Progress {
                phase: if removing {
                    "Removing files"
                } else {
                    "Installing files"
                }
                .into(),
                done: steps.len(),
                total: steps.len(),
            })?;
            // Report callbacks may outlive a rename. Confirm the installed
            // and rollback objects once more before committing the inventory.
            for (name, file) in &files.incoming {
                crate::profiles::confirm_artifact(file, &target(&root, name, false)?)?;
            }
            for (name, file) in &files.previous {
                crate::profiles::confirm_artifact(file, &target(&rollback, name, false)?)?;
            }
            crate::profiles::confirm_artifact(files.journal.as_ref().unwrap(), &pending)?;
            move_new(&pending, &tx.join("committed.json"))?;
            Ok::<(), io::Error>(())
        })();
        if let Err(error) = result {
            for (change, installed) in applied.into_iter().rev() {
                let dst = root.join(&change.name);
                if installed {
                    if files.confirm(&change.name, &dst).is_err() {
                        // A newly introduced name no longer points at our
                        // file. Nothing preceded it, so preserve both objects
                        // and finish rollback without an outstanding claim.
                        if change.before.is_none() {
                            files.incoming.remove(&change.name);
                        } else {
                            restored = false;
                        }
                        continue;
                    }
                    // Keep user edits and the recovery directory on rollback conflicts.
                    if !digest(&dst).is_ok_and(|h| {
                        change
                            .after
                            .as_ref()
                            .is_some_and(|sha| sha.eq_ignore_ascii_case(&h))
                    }) || move_new(&dst, &incoming.join(&change.name)).is_err()
                    {
                        restored = false;
                        continue;
                    }
                }
                let backup = rollback.join(&change.name);
                if change.before.is_some()
                    && (files.previous.get(&change.name).is_some_and(|file| {
                        crate::profiles::confirm_artifact(file, &backup).is_err()
                    }) || move_new(&backup, &dst).is_err())
                {
                    restored = false;
                }
            }
            remove_empty(&root, &created);
            if !restored {
                return Err(err(format!(
                    "{error}. Preserve rollback files at {}",
                    rollback.display()
                )));
            }
            return Err(error);
        }
        remove_empty(&root, &obsolete);
        Ok(
            json!({"directory":root,"version":new.map(|m|m.version),"changed":steps.len()-1,"uninstalled":removing}),
        )
    })();
    if restored
        && let Err(e) = clear_stage(
            &root,
            &tx,
            files,
            result.is_ok(),
            own_image.filter(|_| result.is_ok()),
        )
    {
        let detail = format!("Temporary files remain in {}: {e}", tx.display());
        return match result {
            Ok(mut value) => {
                value["warning"] = json!(detail);
                Ok(value)
            }
            Err(error) => Err(err(format!("{error}. {detail}"))),
        };
    }
    result
}

// Windows permits renaming the running image but cannot unlink it before exit.
// Clear the rest now and ask the new CLI to remove only the verified old image.
fn clear_stage(
    root: &Path,
    tx: &Path,
    mut files: Publication,
    committed: bool,
    own_image: Option<(String, Option<String>)>,
) -> io::Result<()> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    crate::validate_tree(tx, true)?;
    if own_image.is_some() {
        files.previous.remove("gatekit.exe");
    }
    let mut discard = if committed {
        drop(files.incoming);
        files.previous
    } else {
        drop(files.previous);
        files.incoming
    };
    let inventory = discard.remove(MANIFEST);
    let source = tx.join(if committed { "previous" } else { "new" });
    for (name, file) in discard {
        crate::profiles::confirm_artifact(&file, &source.join(name))?;
        crate::profiles::remove_artifact(file)?;
    }
    if let Some(file) = inventory {
        crate::profiles::confirm_artifact(&file, &source.join(MANIFEST))?;
        crate::profiles::remove_artifact(file)?;
    }
    if let Some(journal) = files.journal {
        crate::profiles::remove_artifact(journal)?;
    }
    let incoming = tx.join("new");
    let previous = tx.join("previous");
    remove_empty(&incoming, &files.dirs);
    remove_empty(&previous, &files.dirs);
    if incoming.try_exists()? {
        fs::remove_dir(incoming)?;
    }
    let Some((hash, next)) = own_image else {
        if previous.try_exists()? {
            fs::remove_dir(previous)?;
        }
        return fs::remove_dir(tx);
    };
    let Some(next) = next else {
        return Err(err(
            "Remove previous/gatekit.exe and the empty staging folders after GateKit exits",
        ));
    };
    let exe = root.join("gatekit.exe");
    validate_writable_file(&exe)?;
    if !digest(&exe)?.eq_ignore_ascii_case(&next) {
        return Err(err("Updated CLI was modified"));
    }
    let mut cmd = Command::new(exe);
    let token = tx
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(".gatekit-stage-"))
        .filter(|s| stage_pid(s) == Some(std::process::id()))
        .ok_or_else(|| err("Unexpected publication stage"))?;
    let owner = UpdateOwner::current()?.to_string();
    #[cfg(not(test))]
    cmd.args(["__cleanup", token, &hash, &owner]);
    #[cfg(test)]
    cmd.args(["--exact", "release::tests::self_update_worker"])
        .env("GATEKIT_TEST_CLEANUP_STAGE", token)
        .env("GATEKIT_TEST_CLEANUP_OWNER", owner)
        .env("GATEKIT_TEST_CLEANUP_HASH", hash);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub fn cleanup(token: &str, sha: &str, owner: &str) -> io::Result<()> {
    let pid = stage_pid(token).ok_or_else(|| err("Invalid release stage"))?;
    let owner = owner.parse::<UpdateOwner>()?;
    if pid != owner.pid() || sha.len() != 64 || !sha.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(err("Invalid cleanup arguments"));
    }
    owner.wait()?;
    let exe = env::current_exe()?;
    let tx = exe
        .parent()
        .unwrap()
        .join(format!(".gatekit-stage-{token}"));
    let previous = tx.join("previous");
    let path = crate::profile::resolve(&previous.join("gatekit.exe"))?;
    let route = crate::player::hold_route(&previous)?;
    let file = checked_revision(&path, Some(sha))?.ok_or_else(|| err("Missing previous CLI"))?;
    crate::profiles::remove_artifact(file)?;
    drop(route);
    fs::remove_dir(previous)?;
    fs::remove_dir(tx)
}

pub fn bundle_info(root: &Path, manager: bool) -> io::Result<Value> {
    inspect_bundle(root, manager, true, |_, _| Ok(()))
}

/// Opening a tab should not read the entire toolchain. Only an explicit
/// verification or installation check needs every payload digest.
pub fn inspect_bundle(
    root: &Path,
    manager: bool,
    verify: bool,
    mut progress: impl FnMut(usize, usize) -> io::Result<()>,
) -> io::Result<Value> {
    let old = Manifest::read(root)?;
    check_kind(&old, manager)?;
    let mut missing = Vec::new();
    let mut bytes = 0u64;
    for (index, (name, hash)) in old.files.iter().enumerate() {
        if index % 32 == 0 {
            progress(index, old.files.len())?;
        }
        let file = target(root, name, false)?;
        if file.is_file() {
            bytes += crate::private_allocation(&file)?;
            if !verify || digest(&file)?.eq_ignore_ascii_case(hash) {
                continue;
            }
        }
        missing.push(name.clone());
    }
    progress(old.files.len(), old.files.len())?;
    Ok(
        json!({"installed":true,"version":old.version,"repository":old.repository,"path":root,"ready":missing.is_empty(),"verified":verify && missing.is_empty(),"missing":missing,"bytes":bytes}),
    )
}
fn check_kind(data: &Manifest, manager: bool) -> io::Result<()> {
    if data.files.contains_key("GateKit Manager.exe") != manager {
        return Err(err("Wrong GateKit bundle type"));
    }
    for key in data.files.keys() {
        check_destination(key, manager)?;
    }
    Ok(())
}

fn check_destination(key: &str, manager: bool) -> io::Result<()> {
    let top = key.split('/').next().unwrap().to_ascii_lowercase();
    if matches!(
        top.as_str(),
        "profiles" | "settings" | "cache" | "temp" | "profile.toml" | "gatekitmods" | "home" | "ac"
    ) || (manager && top == "tools")
    {
        return Err(err("Bundle overlaps mutable application data"));
    }
    Ok(())
}
pub fn archive_version(path: &Path, manager: bool) -> io::Result<String> {
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let mut bytes = Vec::new();
    zip.by_name(MANIFEST)?
        .take((8 << 20) + 1)
        .read_to_end(&mut bytes)?;
    let data = Manifest::parse(&bytes)?;
    check_kind(&data, manager)?;
    if !manager {
        for name in ["gatekit-dev.exe", "gatekit-i18n.exe"] {
            if !data.files.contains_key(name) {
                return Err(err(format!("Missing {name} from tools archive")));
            }
        }
    }
    Ok(data.version)
}
pub fn apply_bundle(
    root: &Path,
    archive: Option<&Path>,
    manager: bool,
    mut progress: impl FnMut(Progress),
) -> io::Result<Value> {
    apply_checked(root, archive, manager, |p| {
        progress(p);
        Ok(())
    })
}
pub fn apply_checked(
    root: &Path,
    archive: Option<&Path>,
    manager: bool,
    mut progress: impl FnMut(Progress) -> io::Result<()>,
) -> io::Result<Value> {
    publish_with(root, archive, manager, None, &mut progress)
}

/// Compare the inventory under the publication lock. Another updater can
/// complete while the detached worker waits for Manager to exit.
pub fn replace_manager(root: &Path, archive: &Path, inventory: &str) -> io::Result<Value> {
    publish_with(root, Some(archive), true, Some(inventory), &mut |_| Ok(()))
}
#[cfg(test)]
fn update(source: Option<PathBuf>) -> io::Result<Value> {
    publish(env::current_exe()?.parent().unwrap(), source.as_deref())
}
#[cfg(test)]
fn uninstall() -> io::Result<Value> {
    update(None)
}
