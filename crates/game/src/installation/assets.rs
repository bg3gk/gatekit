//! Only the retail PAKs are shared. No source directories or loose overrides are inherited.
use super::{Base, RECORD, language};
use crate::{
    checked, digest, fail, packages::write_new, profile, profile_shot::pin, validate_writable_file,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};

use gatekit_session::media::{ARCHIVES, locales, patch};
const LANGUAGE: &str = "Localization/language.lsx";
const SPLASH: &str = "Video/Splash_Logo_Larian.bk2";

pub(super) fn scan(source: &Path, build: Option<u32>) -> io::Result<BTreeMap<String, (u64, u64)>> {
    let data = source.join("Data");
    checked(&data).map_err(|e| fail(&format!("Invalid BG3 Data directory: {e}")))?;
    let mut names: Vec<_> = ARCHIVES.lines().map(String::from).collect();
    if build.is_none() {
        for entry in fs::read_dir(&data)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if patch(&name) && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    let mut result = BTreeMap::new();
    for name in names.into_iter().chain(locales()) {
        let file = data.join(&name);
        let required =
            name == "Game.pak" || (build.is_some() && ARCHIVES.lines().any(|n| n == name));
        if !required && !file.try_exists()? {
            continue;
        }
        profile::resolve(&file).map_err(|e| fail(&format!("Invalid BG3 Data/{name}: {e}")))?;
        let meta = checked(&file)?;
        if !meta.is_file() {
            return Err(fail("Expected a regular retail PAK"));
        }
        result.insert(name, (meta.len(), meta.last_write_time()));
    }
    Ok(result)
}

fn add_archive(data: &Path, base: &Base, name: &str) -> io::Result<()> {
    let target = data.join(name);
    fs::create_dir_all(target.parent().unwrap())?;
    if base.shared_media {
        // BG3 enumerates these names. GateKit reads the pinned stock files.
        File::create_new(target)?;
        Ok(())
    } else {
        fs::hard_link(base.source.join("Data").join(name), target).map_err(|e| {
            fail(&format!(
                "Cannot share {name} by hard link on the game drive: {e}"
            ))
        })
    }
}

fn add_language(data: &Path, base: &Base) -> io::Result<()> {
    let source = base.source.join("Data");
    if let Some(xml) = language(&source, &base.archives)? {
        fs::create_dir_all(data.join("Localization"))?;
        write_new(&data.join(LANGUAGE), |file| file.write_all(&xml))?;
    }
    Ok(())
}

pub(super) fn stage(game: &Path, base: &Base) -> io::Result<PathBuf> {
    let data = game.join("Data");
    fs::create_dir(&data)?;
    for name in base.archives.keys() {
        add_archive(&data, base, name)?;
    }
    add_language(&data, base)?;
    Ok(data)
}

/// Base::read rejects a redirected Data directory before any traversal.
pub fn data(root: &Path) -> io::Result<PathBuf> {
    let game = profile::resolve(&root.join("Game"))?;
    Base::read(&game)?;
    Ok(game.join("Data"))
}

/// Count each owned file once. Only verified base archives are shared assets.
#[cfg(test)]
pub(crate) fn data_usage(root: &Path) -> io::Result<(u64, u64)> {
    let (private, shared, _) = data_sizes(root)?;
    Ok((private, shared))
}

pub(crate) fn data_sizes(root: &Path) -> io::Result<(u64, u64, u64)> {
    let (_, private, shared, allocated) = inspect_assets(root, Access::Count)?;
    Ok((private, shared, allocated))
}

/// Complete a new or interrupted catalog only after checking the existing files.
/// The caller holds the view lock and has recovered any project transaction.
pub(crate) fn prepare_index(root: &Path) -> io::Result<()> {
    inspect_assets(root, Access::Prepare)?;
    Ok(())
}

/// Hold the verified record, both directory trees and files until the last writer exits.
pub fn protect(root: &Path) -> io::Result<Vec<File>> {
    Ok(inspect_assets(root, Access::Play)?.0)
}

/// An update may have replaced the source already. Check the old private
/// projection independently before copying, replacing or removing it.
pub(super) fn retiring(root: &Path) -> io::Result<Vec<File>> {
    Ok(inspect_assets(root, Access::Retire)?.0)
}

#[derive(Clone, Copy, PartialEq)]
enum Access {
    Count,
    Prepare,
    Play,
    Retire,
}

fn stock(root: &Path, base: &Base, access: Access, held: &mut Vec<File>) -> io::Result<u64> {
    let source = base.source.join("Data");
    held.extend(crate::player::hold_route(&source)?);
    held.push(pin(&root.join("shared-install.txt"), false)?);
    if crate::appcontainer::shared_source(root)? != base.source {
        return Err(fail("Unexpected PAK source for the private game view"));
    }
    if base.shared_media {
        let bin = base.source.join("bin");
        held.push(pin(&bin, true)?);
        let receipt = fs::read_to_string(root.join("shared-install.txt"))?;
        let executables = ["bg3_dx11.exe", "bg3.exe"];
        if !receipt
            .lines()
            .skip(2)
            .eq(executables.map(|exe| base.bin[exe].as_str()))
        {
            return Err(fail(
                "The private PAK index does not match the selected installation",
            ));
        }
        for exe in executables {
            held.push(pin(&bin.join(exe), false)?);
        }
        if access == Access::Play && profile::verify(root)? != base.source {
            return Err(fail("The pinned installation changed"));
        }
        if scan(&base.source, base.build)? != base.archives {
            return Err(fail("The stock PAK list changed. Refresh the profile."));
        }
    }
    let mut cache = (base.shared_media && access == Access::Play)
        .then(|| super::integrity::Cache::open(root))
        .transpose()?;
    let mut total = 0u64;
    let mut dirs = BTreeSet::new();
    for (name, &(size, stamp)) in &base.archives {
        for dir in Path::new(name).ancestors().skip(1) {
            if !dir.as_os_str().is_empty() && dirs.insert(dir) {
                held.push(pin(&source.join(dir), true)?);
            }
        }
        let path = source.join(name);
        let file = if base.shared_media {
            pin(&path, false)?
        } else {
            // Independent research profiles may detach their own hard links.
            checked(&path)?;
            File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .open(&path)?
        };
        let meta = file.metadata()?;
        if size != meta.len() || stamp != meta.last_write_time() {
            return Err(fail(&format!(
                "Changed base archive: {name}. Refresh the profile."
            )));
        }
        if let Some(cache) = cache.as_mut() {
            cache.verify(name, &file, size)?;
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| fail("PAK size overflow"))?;
        held.push(file);
    }
    if let Some(cache) = cache {
        cache.save()?;
    }
    Ok(total)
}

fn inspect_assets(root: &Path, access: Access) -> io::Result<(Vec<File>, u64, u64, u64)> {
    let root = profile::resolve(root)?;
    let game = root.join("Game");
    let data = game.join("Data");
    let mut held = crate::player::hold_route(&game)?;
    held.push(pin(&game.join(RECORD), false)?);
    held.push(pin(&data, true)?);
    let base = Base::read(&game)?;
    let shared = if access == Access::Retire {
        0
    } else {
        stock(&root, &base, access, &mut held)?
    };
    let mut loose = BTreeMap::new();
    for (name, item) in crate::project::receipt(&root)? {
        if let Some(path) = name.strip_prefix("Data/") {
            loose.insert(path.to_lowercase(), item.hash);
        }
    }
    let mut private = 0u64;
    let mut allocated = 0u64;
    let mut remaining = base.archives.keys().collect::<BTreeSet<_>>();
    let mut has_language = false;
    let mut pending = vec![PathBuf::new()];
    while let Some(parent) = pending.pop() {
        for entry in fs::read_dir(data.join(&parent))? {
            let name = parent.join(entry?.file_name());
            let key = name
                .to_str()
                .ok_or_else(|| fail("Non-Unicode Data entry"))?
                .replace('\\', "/");
            let path = data.join(&name);
            let archive = remaining.remove(&key);
            if !archive && checked(&path)?.is_dir() {
                held.push(pin(&path, true)?);
                pending.push(name);
                continue;
            }
            if archive && !base.shared_media {
                checked(&path)?;
                if !same_file::is_same_file(&path, base.source.join("Data").join(&name))? {
                    return Err(fail("Private archive no longer shares its stock file"));
                }
                continue;
            }
            let file = pin(&path, false)?;
            allocated = allocated
                .checked_add(crate::handle_allocation(&file, &path)?)
                .ok_or_else(|| fail("Allocation size overflow"))?;
            let meta = file.metadata()?;
            let valid = if archive {
                meta.len() == 0
            } else if key == LANGUAGE {
                has_language = true;
                let xml = language(&data, &base.archives)?;
                xml.is_some() && xml == Some(fs::read(&path)?)
            } else if key == SPLASH {
                let marker = game.join(".gatekit-splash");
                held.push(pin(&marker, false)?);
                owned_splash(&marker, &meta)?
            } else {
                let lower = key.to_lowercase();
                if let Some(expected) = loose.remove(&lower) {
                    !lower.ends_with(".pak") && digest(&path)? == expected
                } else {
                    false
                }
            };
            if !valid {
                return Err(fail(&format!(
                    "Unexpected or modified private Data file: {key}"
                )));
            }
            held.push(file);
            private = private
                .checked_add(meta.len())
                .ok_or_else(|| fail("Private size overflow"))?;
        }
    }
    if let Some(name) = loose.keys().next() {
        return Err(fail(&format!("Missing deployed resource: {name}")));
    }
    if (!base.shared_media || access == Access::Play)
        && let Some(name) = remaining.first()
    {
        return Err(fail(&format!(
            "Missing shared archive: {name}. Refresh the profile."
        )));
    }
    if base.shared_media && access == Access::Prepare {
        for name in remaining {
            add_archive(&data, &base, name)?;
        }
        if !has_language {
            add_language(&data, &base)?;
        }
    }
    Ok((held, private, shared, allocated))
}

pub(super) fn owned_splash(marker: &Path, meta: &fs::Metadata) -> io::Result<bool> {
    if !marker.try_exists()? {
        return Ok(false);
    }
    validate_writable_file(marker)?;
    Ok(meta.len() == 0
        && checked(marker)?.len() <= 20
        && fs::read_to_string(marker)? == meta.creation_time().to_string())
}

/// Recover a previous launch's private override under the view lock. Never
/// create a video, delete a replacement or traverse a redirected directory.
pub(crate) fn retire_splash(root: &Path) -> io::Result<()> {
    let game = profile::resolve(&root.join("Game"))?;
    Base::read(&game)?;
    let marker = game.join(".gatekit-splash");
    if !marker.try_exists()? {
        return Ok(());
    }
    validate_writable_file(&marker)?;
    let splash = game.join("Data").join(SPLASH);
    if splash.try_exists()? {
        let _dirs = crate::player::hold_route(splash.parent().unwrap())?;
        validate_writable_file(&splash)?;
        if !owned_splash(&marker, &checked(&splash)?)? {
            return Err(fail(
                "Startup movie changed. Preserved the private video and marker.",
            ));
        }
        fs::remove_file(splash)?;
    }
    fs::remove_file(marker)
}

/// Called only for a profile being retired, with the profile lock held.
pub fn remove_data(root: &Path) -> io::Result<()> {
    let root = profile::resolve(root)?;
    let game = root.join("Game");
    let base = Base::read(&game)?;
    let data = game.join("Data");
    if base.shared_media {
        retiring(&root)?;
    }
    crate::validate_tree(&data, false)?;
    fs::remove_dir_all(data)
}
