//! Publish a replacement Game directory and both installation records under
//! the workspace and view leases. The workspace record is published last.
//! Recovery only uses private files. Neither installation has to remain online.
use super::{Base, assess, prepare_media, refresh, status};
use crate::{
    appcontainer::folder_id, checked, digest, fail, profile, profiles, validate_writable_file,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

const JOURNAL: &str = "GateKit/relink.json";
const PIN: &str = "shared-install.txt";

fn conflict() -> io::Error {
    fail("Conflicting changes during installation recovery")
}

pub(crate) fn pending(root: &Path) -> io::Result<bool> {
    match checked(&root.join("GateKit")).and_then(|_| fs::symlink_metadata(root.join(JOURNAL))) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn publish(root: &Path, old: &str, next: &str) -> io::Result<()> {
    profiles::publish_private(&root.join(PIN), None, next.as_bytes(), true, || {
        if profile::read_pin(root)? != old {
            return Err(conflict());
        }
        Ok(())
    })
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Operation {
    Refresh,
    Relink,
}

pub(crate) fn apply(
    root: &Path,
    view: Option<&Path>,
    game: &Path,
    op: Operation,
) -> io::Result<Value> {
    let old = profile::read_pin(root)?;
    let source = profile::parse_pin(&old)?;
    if op == Operation::Refresh && source != game {
        return Err(conflict());
    }
    let (base, missing) = assess(game)?;
    let info = status(&base, &missing);
    if let Some(view) = view {
        if game.starts_with(view) || (view.starts_with(game) && !profile::player_view(game, view)?)
        {
            return Err(fail("Profile overlaps the installation"));
        }
        let base = prepare_media(base, &missing)?;
        if let Some(change) = Change::stage(root, view, op, old, &base, |stage| {
            refresh::prepare(view, stage, &base, true)
        })? {
            change.finish(root, view, |_| Ok(()))?;
        }
    } else {
        let next = profile::manifest(game)?;
        check_pin(&base, &next)?;
        if old != next {
            publish(root, &old, &next)?;
        }
    }
    Ok(info)
}

fn check_pin(base: &Base, pin: &str) -> io::Result<()> {
    if profile::parse_pin(pin)? != base.source
        || !pin
            .lines()
            .skip(2)
            .eq(["bg3_dx11.exe", "bg3.exe"].map(|n| base.bin[n].as_str()))
    {
        return Err(conflict());
    }
    Ok(())
}

// Private media has empty PAK entries. Hash the private projections only,
// never the retail archives. Detect edits after a crash, including additions
// to the retired directory before an interrupted cleanup resumes.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Files {
    directory: String,
    entries: BTreeMap<PathBuf, String>,
}

fn inventory(dir: &Path) -> io::Result<Files> {
    let directory = folder_id(dir)?;
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(folder) = stack.pop() {
        checked(&folder)?;
        for entry in fs::read_dir(folder)? {
            let path = entry?.path();
            let key = path.strip_prefix(dir).map_err(io::Error::other)?.to_owned();
            if checked(&path)?.is_dir() {
                files.insert(key, String::new());
                stack.push(path);
            } else {
                validate_writable_file(&path)?;
                files.insert(key, digest(&path)?);
            }
        }
    }
    if folder_id(dir)? != directory {
        return Err(conflict());
    }
    Ok(Files {
        directory,
        entries: files,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    id: String,
    old: String,
    next: String,
    before: Files,
    after: Files,
}

impl Change {
    fn stage(
        root: &Path,
        view: &Path,
        op: Operation,
        old: String,
        base: &Base,
        prepare: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<Option<Self>> {
        profile::verify_layout(view)?;
        let previous = Base::read(&view.join("Game"))?;
        if !previous.shared_media || profile::read_pin(view)? != old {
            return Err(fail("Container view belongs to a different installation"));
        }
        let next = profile::manifest(&base.source)?;
        check_pin(&previous, &old)?;
        check_pin(base, &next)?;
        // Refresh also repairs missing private files when the source is unchanged.
        if op == Operation::Relink
            && old == next
            && previous.bin == base.bin
            && previous.archives == base.archives
        {
            return Ok(None);
        }
        let id = profile::unique()?;
        let before = inventory(&view.join("Game"))?;
        let stage = view.join(format!(".game-staging-{id}"));
        fs::create_dir(&stage)?;
        let handle = same_file::Handle::from_path(&stage)?;
        let result = (|| {
            prepare(&stage)?;
            let after = inventory(&stage)?;
            let change = Self {
                id,
                old,
                next,
                before,
                after,
            };
            let bytes = serde_json::to_vec(&change)?;
            profiles::publish_private(&root.join(JOURNAL), None, &bytes, false, || {
                if profile::manifest(&base.source)? != change.next
                    || profile::read_pin(root)? != change.old
                    || profile::read_pin(view)? != change.old
                    || same_file::Handle::from_path(&stage)? != handle
                {
                    return Err(conflict());
                }
                Ok(())
            })?;
            Ok(Some(change))
        })();
        if result.is_err() && !pending(root)? && same_file::Handle::from_path(&stage)? == handle {
            drop(handle);
            crate::validate_tree(&stage, true)?;
            fs::remove_dir_all(stage)?;
        }
        result
    }

    fn finish(
        &self,
        root: &Path,
        view: &Path,
        mut checkpoint: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.id.is_empty() || !self.id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(conflict());
        }
        let current = profile::read_pin(root)?;
        let inner = profile::read_pin(view)?;
        if current != self.old && current != self.next
            || inner != self.old && inner != self.next
            || current == self.next && inner != self.next
        {
            return Err(conflict());
        }
        let stage = view.join(format!(".game-staging-{}", self.id));
        let retired = view.join(format!(".game-retired-{}", self.id));
        let game = view.join("Game");
        checkpoint("staged")?;
        let staged = stage.try_exists()?;
        if staged {
            if current != self.old || inner != self.old || inventory(&stage)? != self.after {
                return Err(conflict());
            }
            check_pin(&Base::read(&stage)?, &self.next)?;
            if game.try_exists()? {
                if retired.try_exists()? || inventory(&game)? != self.before {
                    return Err(conflict());
                }
                check_pin(&Base::read(&game)?, &self.old)?;
                refresh::move_view(&game, &retired, std::thread::sleep)?;
                checkpoint("retired")?;
            } else if inventory(&retired)? != self.before {
                return Err(conflict());
            }
            refresh::move_view(&stage, &game, std::thread::sleep)?;
            checkpoint("installed")?;
        }
        if inventory(&game)? != self.after {
            return Err(conflict());
        }
        check_pin(&Base::read(&game)?, &self.next)?;
        // When resuming after the swap, check the old projection before
        // advancing either pin. Cleanup can only start after both commits.
        if !staged && current != self.next && inventory(&retired)? != self.before {
            return Err(conflict());
        }
        if inner != self.next {
            publish(view, &self.old, &self.next)?;
            checkpoint("view")?;
        }
        if current != self.next {
            publish(root, &self.old, &self.next)?;
            checkpoint("workspace")?;
        }
        checkpoint("cleanup")?;
        if retired.try_exists()? {
            let remaining = inventory(&retired)?;
            if remaining.directory != self.before.directory
                || remaining
                    .entries
                    .iter()
                    .any(|(path, hash)| self.before.entries.get(path) != Some(hash))
            {
                return Err(conflict());
            }
            fs::remove_dir_all(&retired)?;
        }
        checkpoint("cleaned")?;
        fs::remove_file(root.join(JOURNAL))
    }
}

pub(crate) fn recover(root: &Path, view: &Path, op: Operation) -> io::Result<()> {
    profile::verify_layout(root)?;
    profile::verify_layout(view)?;
    let journal = root.join(JOURNAL);
    validate_writable_file(&journal)?;
    let change: Change = serde_json::from_slice(&fs::read(journal)?)?;
    if op == Operation::Refresh
        && profile::parse_pin(&change.old)? != profile::parse_pin(&change.next)?
    {
        return Err(fail(
            "Repeat profile relink to finish changing the game folder",
        ));
    }
    change.finish(root, view, |_| Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installation::{RECORD, stock_images};
    use std::fs::File;

    // Exercise recovery with small, deliberately unlaunchable media records.
    // No real image or source access is needed to finish the local publication.
    fn media(game: &Path) -> io::Result<Base> {
        let mut bin = stock_images();
        bin.insert("bg3.exe".into(), digest(&game.join("bin/bg3.exe"))?);
        bin.insert(
            "bg3_dx11.exe".into(),
            digest(&game.join("bin/bg3_dx11.exe"))?,
        );
        Ok(Base {
            source: game.to_owned(),
            store: "local".into(),
            build: None,
            bin,
            shared_media: true,
            archives: BTreeMap::from([("Game.pak".into(), (100, 1))]),
        })
    }

    fn projection(dir: &Path, base: &Base) -> io::Result<()> {
        fs::create_dir_all(dir.join("Data"))?;
        fs::create_dir(dir.join("bin"))?;
        fs::write(dir.join(RECORD), serde_json::to_vec(base)?)?;
        File::create_new(dir.join("Data/Game.pak"))?;
        Ok(())
    }

    #[test]
    fn resumes_after_each_rename_and_pin_even_when_both_sources_disappear() -> io::Result<()> {
        interrupted(Operation::Relink, true)
    }

    #[test]
    fn refresh_rebuilds_identical_media_and_resumes_with_equal_pins() -> io::Result<()> {
        interrupted(Operation::Refresh, false)
    }

    #[test]
    fn refresh_recovers_each_rename_and_pin_after_a_store_update() -> io::Result<()> {
        interrupted(Operation::Refresh, true)
    }

    fn interrupted(op: Operation, update: bool) -> io::Result<()> {
        for point in [
            "staged",
            "retired",
            "installed",
            "view",
            "workspace",
            "cleanup",
            "cleaned",
        ] {
            if !update && matches!(point, "view" | "workspace") {
                continue;
            }
            let temp = std::env::temp_dir()
                .canonicalize()?
                .join(profile::unique()?);
            fs::create_dir(&temp)?;
            let root = temp.join("Profile");
            let source = temp.join("First");
            let game = if op == Operation::Relink {
                temp.join("New Ω")
            } else {
                source.clone()
            };
            for path in [&source, &game] {
                fs::create_dir_all(path.join("bin"))?;
                fs::create_dir_all(path.join("Data"))?;
                fs::write(path.join("Data/Game.pak"), crate::content::tests::pack(&[]))?;
                for exe in ["bg3.exe", "bg3_dx11.exe", "SDL2.dll"] {
                    fs::write(path.join("bin").join(exe), crate::packages::tests::dll())?;
                }
                if source == game {
                    break;
                }
            }
            profile::create_workspace(&source, &root)?;
            let workspace = profile::lock(&root)?;
            let ac = crate::appcontainer::Container::open(&root)?;
            ac.create_directory(&ac.base().join("GameView"), true)?;
            let view = ac.base().join("GameView/Workspace");
            profile::create(&source, &view)?;
            let lease = profile::lock(&view)?;
            let dir = view.join("Game");
            projection(&dir, &media(&source)?)?;
            fs::write(dir.join("bin/notes"), "kept")?;
            if update {
                use std::io::Write;
                File::options()
                    .append(true)
                    .open(game.join("bin/bg3.exe"))?
                    .write_all(b"updated")?;
            }
            let base = media(&game)?;
            let old = profile::read_pin(&root)?;
            let change = Change::stage(&root, &view, op, old, &base, |stage| {
                // Substitute only the retail media projection. Preserve real private files.
                projection(stage, &base)?;
                refresh::preserve(&view, stage, &stage.join("Data"), &base)
            })?
            .expect("refresh must rebuild even with identical pins and inventories");
            assert_eq!(change.old != change.next, update);
            if !update {
                assert_eq!(change.before.entries, change.after.entries);
                assert_ne!(change.before.directory, change.after.directory);
            }
            if op == Operation::Relink {
                fs::rename(&source, temp.join("gone"))?;
                fs::rename(&game, temp.join("absent"))?;
            }
            let error = change
                .finish(&root, &view, |step| {
                    if step == point {
                        return Err(io::Error::other(step));
                    }
                    Ok(())
                })
                .unwrap_err();
            assert_eq!(error.to_string(), point);
            drop(lease);
            drop(workspace);
            assert!(profiles::Access::lock(&root).is_err());
            assert_eq!(profiles::status_in(&ac)?["relink_pending"], true);
            let stage = view.join(format!(".game-staging-{}", change.id));
            let retired = view.join(format!(".game-retired-{}", change.id));
            if op == Operation::Refresh {
                let retry = || profiles::refresh(&root, Some(&source));
                let foreign = match point {
                    "staged" => stage.clone(),
                    "retired" | "cleanup" => retired.clone(),
                    _ => dir.clone(),
                };
                let lease = profile::lock(&view)?;
                assert!(retry().is_err());
                drop(lease);
                assert!(pending(&root)?);
                for pin in [root.join(PIN), view.join(PIN)] {
                    let original = fs::read(&pin)?;
                    let other = change.old.replace("First", "Other");
                    fs::write(&pin, &other)?;
                    assert!(retry().is_err());
                    assert!(pending(&root)?);
                    assert_eq!(fs::read_to_string(&pin)?, other);
                    fs::write(pin, original)?;
                }
                let note = foreign.join("bin/notes");
                fs::write(&note, "edited")?;
                assert!(retry().is_err());
                assert!(pending(&root)?);
                assert_eq!(fs::read(&note)?, b"edited");
                fs::write(&note, "kept")?;
                let saved = view.join("saved");
                fs::rename(&foreign, &saved)?;
                let copy = Base::read(&saved)?;
                projection(&foreign, &copy)?;
                fs::write(foreign.join("bin/notes"), "kept")?;
                assert_eq!(inventory(&foreign)?.entries, inventory(&saved)?.entries);
                assert!(retry().is_err());
                assert!(pending(&root)?);
                assert_eq!(fs::read(foreign.join("bin/notes"))?, b"kept");
                fs::remove_dir_all(&foreign)?;
                fs::rename(&saved, &foreign)?;
                if point == "cleanup" {
                    fs::remove_file(retired.join("bin/notes"))?;
                }
                // Recovery precedes fresh assessment. The synthetic PE and PAK
                // are readable, but cannot supply the retail support libraries.
                for _ in 0..2 {
                    let error = retry().unwrap_err();
                    assert!(
                        error.to_string().contains("Private media requires"),
                        "{error}"
                    );
                    assert!(!pending(&root)?);
                    let _access = profiles::Access::lock(&root)?;
                    assert_eq!(profile::verify(&root)?, source);
                    assert_eq!(profile::verify(&view)?, source);
                    assert_eq!(inventory(&dir)?, change.after);
                }
            } else {
                assert!(profiles::refresh(&root, None).is_err());
                assert!(pending(&root)?);
                let _workspace = profile::lock(&root)?;
                let _lease = profile::lock(&view)?;
                recover(&root, &view, Operation::Relink)?;
                assert!(profile::verify(&root).is_err());
            }
            assert_eq!(profile::read_pin(&root)?, change.next);
            assert_eq!(profile::read_pin(&view)?, change.next);
            assert_eq!(profiles::view(&root)?, view);
            assert_eq!(inventory(&dir)?, change.after);
            assert!(!pending(&root)?);
            assert!(!stage.try_exists()? && !retired.try_exists()?);
            assert_eq!(fs::read(dir.join("bin/notes"))?, b"kept");
            drop(ac);
            crate::validate_tree(&temp, true)?;
            fs::remove_dir_all(temp)?;
        }
        Ok(())
    }
}
