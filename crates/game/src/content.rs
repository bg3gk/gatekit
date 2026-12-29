//! Local BG3 content. All mutations take the profile and game-view leases.
use gatekit_packages::archive;
#[cfg(test)]
mod archive_checks;
pub use archive::Archive;
pub(crate) mod changes;
mod localization;
pub(crate) mod native;
pub(crate) mod stats;
#[cfg(feature = "portraits")]
pub(crate) use library::portrait_inputs;
pub(crate) use library::{compile_content, physical_package, physical_queue, stats_inputs};
pub(crate) mod artwork;
pub use artwork::{mod_artwork, mod_banner, version as artwork_version};
mod library;
pub use gatekit_packages::lsf;
pub(crate) mod modules;
pub(crate) mod portraits;
#[cfg(test)]
mod save_checks;
#[cfg(feature = "portrait-research")]
pub use portraits::portrait_snapshot;
pub use portraits::{SaveArtwork, SaveImage, save_artwork};
pub(crate) mod saves;
mod slots;
pub use gatekit_session::saves::{SaveRevision, SaveSource};
pub use library::{clone_sources, install, list_mods, list_mods_observed, remove, toggle};
pub use library::{content_list, content_order, native_preview};
pub(crate) use library::{deployment, forget_package, package_priority, restore_content};
#[cfg(feature = "frame-research")]
pub use saves::{StudySave, slot_digest};
pub use saves::{latest_save, list_saves};
pub(crate) use saves::{module_comparison, startup_slot};
pub use slots::{copy, delete, export, import, open, preview};

#[cfg(test)]
pub(crate) mod tests;

use crate::{checked, fail, profile, validate_writable_file};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

pub type Step<'a> = &'a dyn Fn(&str) -> io::Result<()>;

fn config_enabled(public: &Path, key: &str, default: bool) -> io::Result<bool> {
    use io::Read;
    let path = public.join("config.lsf");
    let mut file = match crate::profile_shot::pin(&path, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(default),
        Err(error) => return Err(error),
    };
    crate::validate_private_handle(&file, &path)?;
    if file.metadata()?.len() > 1 << 20 {
        return Err(fail("Private config.lsf exceeds the supported size"));
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    let nodes = lsf::decode(&data)?;
    let mut entries = nodes.iter().filter(|node| {
        node.name == "ConfigEntry" && node.attrs.get("MapKey").is_some_and(|k| k == key)
    });
    let Some(entry) = entries.next() else {
        return Ok(default);
    };
    match (entries.next(), entry.attrs.get("Value").map(String::as_str)) {
        (None, Some("0")) => Ok(false),
        (None, Some("1")) => Ok(true),
        _ => Err(fail(&format!("Invalid private BG3 setting {key}"))),
    }
}

// Exact stock Public/modsettings.lsx emitted by build 27290467 on a new
// profile. A matching module UUID alone could hide manually added settings.
pub(crate) const RESET_SETTINGS_SHA: &str =
    "aee757688cd56e5349317d77c7d2594b298f31963b2c7511f526511c6537381d";

/// Poll between chunks, outside io::copy. The standard copy loop would retry
/// Interrupted and silently swallow a user's cancellation.
pub(crate) fn transfer(
    mut input: impl io::Read,
    mut output: impl io::Write,
    step: Step<'_>,
    name: &str,
) -> io::Result<u64> {
    let mut bytes = 0;
    loop {
        step(&format!("{name} · {} MiB", bytes >> 20))?;
        let chunk = io::copy(&mut io::Read::take(&mut input, 8 << 20), &mut output)?;
        bytes += chunk;
        if chunk < 8 << 20 {
            return Ok(bytes);
        }
    }
}

pub(crate) fn hash(path: &Path, step: Step<'_>, label: &str) -> io::Result<String> {
    let mut sha = Sha256::new();
    transfer(fs::File::open(path)?, &mut sha, step, label)?;
    Ok(format!("{:x}", sha.finalize()))
}

/// The exclusive handle stays delete-on-close until the bytes match the
/// digest and the write is durable. Keep it through a multi-file operation
/// so rollback can identify the exact created file even on cancellation.
pub(crate) fn verified_copy(
    source: fs::File,
    dest: &Path,
    hash: &str,
    step: Step<'_>,
    label: &str,
) -> io::Result<fs::File> {
    use io::Write;
    struct CheckedCopy<'a>(&'a mut fs::File, Sha256);
    impl Write for CheckedCopy<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = self.0.write(buf)?;
            self.1.update(&buf[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }
    let mut created = None;
    crate::packages::write_new(dest, |output| {
        let mut copy = CheckedCopy(output, Sha256::new());
        transfer(source, &mut copy, step, label)?;
        if hash != format!("{:x}", copy.1.finalize()) {
            return Err(fail("Source changed during copy"));
        }
        created = Some(copy.0.try_clone()?);
        Ok(())
    })?;
    created.ok_or_else(|| fail("Missing handle for verified copy"))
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
fn ensure_dir(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut new = Vec::new();
    let mut current = path.as_path();
    while !current.try_exists()? {
        new.push(current);
        current = current
            .parent()
            .ok_or_else(|| fail("No existing parent directory"))?;
    }
    profile::resolve(current)?;
    if !current.is_dir() {
        return Err(fail("Expected a directory"));
    }
    for p in new.into_iter().rev() {
        fs::create_dir(p)?;
    }
    profile::resolve(&path)
}
use gatekit_packages::changes::valid_uuid;
