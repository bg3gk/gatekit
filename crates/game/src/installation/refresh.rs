use super::{Base, RECORD, assets};
use crate::{checked, digest, fail, game_view, profile, validate_writable_file};
use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub fn create(source: &Path, root: &Path, local_view: bool) -> io::Result<()> {
    let base = super::scan(source, local_view)?;
    create_base(root, base)
}

pub(crate) fn create_with_media(source: &Path, root: &Path) -> io::Result<()> {
    let base = super::media_base(source)?;
    create_base(root, base)
}

fn create_base(root: &Path, base: Base) -> io::Result<()> {
    profile::create(&base.source, root)?;
    let root = profile::resolve(root)?;
    let _lock = profile::lock(&root)?;
    let result = install(&root, base);
    if result.is_err() && !root.join("Game").try_exists()? {
        // A retained stage can belong to a concurrent writer. Never let
        // outer profile cleanup undo the decision to preserve it.
        for entry in fs::read_dir(&root)? {
            if entry?.file_name().to_string_lossy().starts_with(".game-") {
                return result;
            }
        }
        drop(_lock);
        // Only the just-created profile, no imported content or source mappings.
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(&root)?;
    }
    result
}

/// The caller holds the profile lock, including while publishing the new pin.
pub fn refresh(source: &Path, root: &Path, local_view: bool) -> io::Result<()> {
    let root = profile::resolve(root)?;
    let previous = Base::read(&root.join("Game"))?;
    let base = if previous.shared_media {
        if crate::appcontainer::Container::from_view(&root)?.is_some() {
            return Err(fail(
                "Refresh a private game view through its named profile",
            ));
        }
        super::media_base(source)?
    } else {
        super::scan(source, local_view)?
    };
    if base.source.starts_with(&root)
        || (root.starts_with(&base.source) && !profile::player_view(&base.source, &root)?)
    {
        return Err(fail("Profile overlaps the installation"));
    }
    if base.shared_media
        && (base.source != previous.source
            || crate::appcontainer::shared_source(&root)? != base.source)
    {
        return Err(fail(
            "Unexpected installation source for the private PAK index",
        ));
    }
    install(&root, base)
}

fn copy_private(
    source: &Path,
    dest: &Path,
    keep: impl Fn(&Path, &Path) -> io::Result<bool>,
) -> io::Result<()> {
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let dir = source.join(&relative);
        checked(&dir)?;
        for entry in fs::read_dir(&dir)? {
            let name = relative.join(entry?.file_name());
            let src = source.join(&name);
            let dst = dest.join(&name);
            if checked(&src)?.is_dir() {
                fs::create_dir_all(&dst)?;
                pending.push(name);
            } else if keep(&name, &src)? {
                validate_writable_file(&src)?;
                if dst.try_exists()? {
                    return Err(fail(&format!(
                        "A private file conflicts with the new base: {}",
                        name.display()
                    )));
                }
                crate::packages::write_new(&dst, |out| {
                    io::copy(&mut fs::File::open(src)?, out).map(|_| ())
                })?;
            }
        }
    }
    Ok(())
}

/// Copy only private files, after checking the original mapping and previous base.
pub(super) fn preserve(root: &Path, stage: &Path, data: &Path, next: &Base) -> io::Result<()> {
    let game = root.join("Game");
    checked(&game)?;
    for entry in fs::read_dir(&game)? {
        let name = entry?.file_name();
        if !matches!(
            name.to_str(),
            Some("bin" | "Data" | RECORD | ".gatekit-splash")
        ) {
            return Err(fail(&format!(
                "Unrecognized entry in private Game: {name:?}"
            )));
        }
    }
    let _pins = next
        .shared_media
        .then(|| assets::retiring(root))
        .transpose()?;
    let base = Base::read(&game)?;
    if base.shared_media != next.shared_media {
        return Err(fail("Private archive mode changed during refresh"));
    }
    let old_data = game.join("Data");
    let placeholder = game.join(".gatekit-splash");
    copy_private(&old_data, data, |name, src| {
        let key = name.to_string_lossy().replace('\\', "/");
        if key == "Video/Splash_Logo_Larian.bk2"
            && assets::owned_splash(&placeholder, &checked(src)?)?
        {
            return Ok(false);
        }
        if let Some((size, stamp)) = base.archives.get(&key) {
            if base.shared_media {
                // The old catalog was verified and pinned above. The stage
                // already has the complete index for the new installation.
                return Ok(false);
            }
            let meta = checked(src)?;
            if (*size, *stamp) != (meta.len(), meta.last_write_time())
                && !same_file::is_same_file(src, base.source.join("Data").join(key))?
            {
                return Err(fail(
                    "Private file replaced a shared archive. Clear the conflict before refresh.",
                ));
            }
            return Ok(false);
        }
        if key == "Localization/language.lsx" {
            // Keep the profile's language preference, even if the store's default changed.
            if base.shared_media {
                super::language(&old_data, &next.archives)?;
            }
            if data.join(name).try_exists()? {
                fs::remove_file(data.join(name))?;
            }
        }
        Ok(true)
    })?;
    // A selected loader replaces the private bink DLL and owns a verified
    // backup beside it. Retain the pair only under its deployment receipt.
    let binaries = crate::binaries::Binaries::from_profile(root)?;
    if binaries.replacement("bink2w64.dll")?.is_some() {
        if !next.shared_media || next.build != Some(crate::player::BUILD) {
            return Err(fail("A loader needs a verified private installation"));
        }
        binaries.validate(&game.join("bin"), |name| {
            base.bin
                .keys()
                .any(|stock| stock.eq_ignore_ascii_case(name))
        })?;
        fs::remove_file(stage.join(crate::project::LOADER))?;
    }
    copy_private(&game.join("bin"), &stage.join("bin"), |name, src| {
        if let Some(expected) = binaries.replacement(name.to_str().unwrap_or_default())? {
            if digest(src)? != expected {
                return Err(fail("Modified private loader"));
            }
            return Ok(true);
        }
        if let Some(sha) = name.to_str().and_then(|name| base.bin.get(name)) {
            if digest(src)? != *sha {
                return Err(fail(&format!(
                    "Cannot refresh a modified stock file: {}",
                    name.display()
                )));
            }
            Ok(false)
        } else {
            Ok(true)
        }
    })
}

// Only the local stage or the validated retired directory is eligible.
fn discard(game: &Path) -> io::Result<()> {
    crate::validate_tree(game, false)?;
    fs::remove_dir_all(game)
}

// Windows can deny a directory rename while a reader holds any child open.
// Retry the rename alone, never the copy or the transaction. A new occupant
// on either side must stop the transfer, including during rollback.
pub(super) fn move_view(
    from: &Path,
    to: &Path,
    mut wait: impl FnMut(std::time::Duration),
) -> io::Result<()> {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    let source = same_file::Handle::from_path(from)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut delay = Duration::from_millis(2);
    loop {
        let error = match crate::move_new(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
        ) || remaining.is_zero()
            || to.try_exists()?
        {
            return Err(error);
        }
        wait(remaining.min(delay));
        delay = (delay * 2).min(Duration::from_millis(50));
        if !checked(from)?.is_dir() || same_file::Handle::from_path(from)? != source {
            return Err(fail("Game view changed while waiting for readers"));
        }
    }
}

pub(super) fn prepare(root: &Path, stage: &Path, base: &Base, update: bool) -> io::Result<()> {
    let data = assets::stage(stage, base)
        .map_err(|e| io::Error::new(e.kind(), format!("Preparing game data: {e}")))?;
    game_view::stage(&base.source, root, stage, base)
        .map_err(|e| io::Error::new(e.kind(), format!("Preparing game binaries: {e}")))?;
    fs::write(
        stage.join(RECORD),
        serde_json::to_vec(base).map_err(io::Error::other)?,
    )?;
    if update {
        preserve(root, stage, &data, base)?;
    }
    Ok(())
}

fn install(root: &Path, base: Base) -> io::Result<()> {
    let pin = root.join("shared-install.txt");
    validate_writable_file(&pin)?;
    let existing = fs::read_to_string(&pin)?;
    if existing.lines().next() != Some(profile::INSTALL_MARKER) {
        return Err(fail("Invalid profile pin"));
    }
    let game = root.join("Game");
    let update = game.try_exists()?;
    let id = profile::unique()?;
    let stage = root.join(format!(".game-staging-{id}"));
    let retired = root.join(format!(".game-retired-{id}"));
    let next = root.join(format!(".new-pin-{id}"));
    fs::create_dir(&stage)?;
    let original_stage = same_file::Handle::from_path(&stage)?;
    let result = (|| {
        prepare(root, &stage, &base, update)?;
        fs::write(&next, profile::manifest(&base.source)?)?;
        if update {
            move_view(&game, &retired, std::thread::sleep)?;
        }
        // Never replace a Game directory created by another writer.
        if let Err(e) = move_view(&stage, &game, std::thread::sleep) {
            if update {
                move_view(&retired, &game, std::thread::sleep)?;
            }
            return Err(io::Error::new(
                e.kind(),
                format!("Publishing game view: {e}"),
            ));
        }
        if let Err(e) = fs::rename(&next, &pin) {
            move_view(&game, &stage, std::thread::sleep)?;
            if update {
                move_view(&retired, &game, std::thread::sleep)?;
            }
            return Err(io::Error::new(
                e.kind(),
                format!("Publishing installation record: {e}"),
            ));
        }
        Ok(())
    })();
    if let Err(e) = result {
        if stage.try_exists()? {
            if !checked(&stage)?.is_dir() || same_file::Handle::from_path(&stage)? != original_stage
            {
                return Err(fail("Preserving a replaced game staging directory"));
            }
            drop(original_stage);
            discard(&stage)?;
        }
        if next.try_exists()? {
            fs::remove_file(next)?;
        }
        return Err(e);
    }
    if update {
        discard(&retired)?;
    }
    Ok(())
}
