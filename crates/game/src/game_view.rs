//! Stage and verify the private game binaries for the selected installation.
use crate::{binaries::Binaries, checked, digest, fail, installation::Base};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

fn renderer(name: &str) -> bool {
    matches!(name, "bg3.exe" | "bg3_dx11.exe")
}

/// Materialize only the requested image, while holding the profile lease.
/// Publication never overwrites an existing path, even after a race.
pub(crate) fn select_renderer(root: &Path, name: &str) -> io::Result<()> {
    if !renderer(name) {
        return Err(fail("Invalid renderer image"));
    }
    let game = root.join("Game");
    let base = Base::read(&game)?;
    let bin = game.join("bin");
    checked(&bin)?;
    let path = bin.join(name);
    if base.shared_media && !path.try_exists()? {
        crate::place_artifact(&base.source.join("bin").join(name), &path, &base.bin[name])?;
    }
    crate::validate_writable_file(&path)
}

fn validate(view: &Path, base: &Base, binaries: &Binaries) -> io::Result<()> {
    checked(view)?;
    let bin = view.join("bin");
    checked(&bin)?;
    if bin.join("steam_appid.txt").try_exists()? {
        return Err(fail(
            "Private bin contains a Steam application identity override",
        ));
    }
    for (name, hash) in &base.bin {
        let hash = if let Some(replacement) = binaries.replacement(name)? {
            if !base.shared_media {
                return Err(fail("Loader outside a verified private profile"));
            }
            replacement
        } else {
            hash.as_str()
        };
        let private = bin.join(name);
        if base.shared_media && renderer(name) && !private.try_exists()? {
            continue;
        }
        crate::validate_writable_file(&private)?;
        if digest(&private)? != hash {
            return Err(fail(&format!(
                "Private stock file failed validation: {name}"
            )));
        }
    }
    binaries.validate(&bin, |name| {
        base.bin.keys().any(|n| name.eq_ignore_ascii_case(n))
    })
}

/// Keep the view, its declared stock images and borrowed archives stable for
/// the full lifetime of the process group. Validate bytes after taking pins.
pub(crate) fn protect(root: &Path) -> io::Result<Vec<fs::File>> {
    use crate::profile_shot::pin;
    let game = root.join("Game");
    let bin = game.join("bin");
    let mut pins = vec![
        pin(root, true)?,
        pin(&root.join("workspace.id"), false)?,
        pin(&root.join("shared-install.txt"), false)?,
        pin(&game, true)?,
        pin(&bin, true)?,
    ];
    pins.extend(Binaries::from_profile(root)?.protect(&bin)?);
    pins.extend(crate::installation::protect(root)?);
    let base = Base::read(&game)?;
    for name in base.bin.keys() {
        let path = bin.join(name);
        if base.shared_media && renderer(name) && !path.try_exists()? {
            continue;
        }
        pins.push(pin(&path, false)?);
    }
    Ok(pins)
}

/// Every launch checks the exact private images and rejects undeclared libraries.
pub fn prepare(install: &Path, profile: &Path) -> io::Result<PathBuf> {
    let game = profile.join("Game");
    let base = Base::read(&game)?;
    let binaries = Binaries::from_profile(profile)?;
    base.check_source(install)?;
    crate::installation::data(profile)?;
    validate(&game, &base, &binaries)?;
    Ok(game)
}

pub(crate) fn stage(install: &Path, profile: &Path, stage: &Path, base: &Base) -> io::Result<()> {
    let bin = stage.join("bin");
    fs::create_dir(&bin)?;
    for (name, hash) in &base.bin {
        if base.shared_media
            && renderer(name)
            && !profile.join("Game/bin").join(name).try_exists()?
        {
            continue;
        }
        let source = if base.build.is_some() && name.ends_with(".dll") {
            crate::installation::original(&install.join("bin"), name, hash)?
        } else {
            install.join("bin").join(name)
        };
        checked(&source)?;
        let output = bin.join(name);
        fs::copy(source, &output)?;
        if digest(&output)? != *hash {
            return Err(fail(&format!(
                "Installed file changed during staging: {name}"
            )));
        }
    }
    Ok(())
}
