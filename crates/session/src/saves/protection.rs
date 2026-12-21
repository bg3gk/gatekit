//! Preserve a previous LSV until the matching publication is verified.
//! Work only on the archive worker. A cancelled or abandoned publication
//! can leave a verified private copy for explicit recovery.
use super::{SaveSource, archive_digest, archive_path, component, fail, shared, stamp};
use crate::{
    hold_route,
    packages::directory,
    pin,
    publication::{closed_artifact, publish_private_with, remove_artifact},
    validate_private_handle,
};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
};

const RECOVERY: &str = "SaveRecovery";
const PREFIX: &str = "Recovered-";

pub struct Protection {
    path: PathBuf,
    digest: String,
    owned: bool,
    identity: String,
    _pins: Vec<File>,
    _pinned: File,
}

impl Protection {
    /// Release only the exact copy created for this transaction. Older
    /// unresolved evidence must survive a subsequent successful save.
    pub fn release(self) -> io::Result<()> {
        if !self.owned {
            return Ok(());
        }
        let dir = self.path.parent().unwrap();
        drop(self._pinned);
        let mut file =
            closed_artifact(&self.path).ok_or_else(|| fail("Previous revision is busy"))?;
        if stamp(&file)? != self.identity
            || format!("{:x}", archive_digest(&mut file)?) != self.digest
        {
            return Err(fail("Previous revision was replaced"));
        }
        remove_artifact(file)?;
        drop(self._pins);
        fs::remove_dir(dir)
    }
}

fn verified(path: &Path, digest: &str) -> io::Result<String> {
    let mut file = pin(path, false)?;
    validate_private_handle(&file, path)?;
    if format!("{:x}", archive_digest(&mut file)?) != digest {
        return Err(fail("Recovery archive digest mismatch"));
    }
    stamp(&file)
}

impl SaveSource {
    /// Return the original archive stamp, or None only for an absent archive.
    pub fn protect(&self, state: &Path, name: &str) -> io::Result<Option<(String, Protection)>> {
        component(name)?;
        let _story = hold_route(&self.0)?;
        let slot = match self.slot(name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let _slot = hold_route(&slot)?;
        if fs::read_dir(&slot)?.next().transpose()?.is_none() {
            return Ok(None);
        }
        let original = archive_path(&slot)?;
        let mut source = shared(&original)?;
        let version = stamp(&source)?;
        let digest = format!("{:x}", archive_digest(&mut source)?);
        let recovery = directory(state, RECOVERY)?;
        let recovered = format!("{PREFIX}{digest}");
        let dest = directory(&recovery, &recovered)?;
        let pins = hold_route(&dest)?;
        // Two branches can contain identical archive bytes under different
        // names. Give those bytes one recoverable slot and matching LSV name.
        let path = dest.join(format!("{recovered}.lsv"));
        let owned = !path.try_exists()?;
        if owned {
            if fs::read_dir(&dest)?.next().transpose()?.is_some() {
                return Err(fail("Recovery folder is occupied"));
            }
            source.rewind()?;
            publish_private_with(
                &path,
                None,
                false,
                || Ok(()),
                |out| {
                    let count = io::copy(&mut source.by_ref().take((1 << 30) + 1), out)?;
                    if count > 1 << 30 || format!("{:x}", archive_digest(out)?) != digest {
                        return Err(fail("Save changed during copy"));
                    }
                    Ok(())
                },
            )?;
        }
        let pinned = pin(&path, false)?;
        let identity = verified(&path, &digest)?;
        if self.version(name)?.as_ref() != Some(&version) {
            return Err(fail("Save changed before protection"));
        }
        Ok(Some((
            version,
            Protection {
                path,
                digest,
                owned,
                identity,
                _pins: pins,
                _pinned: pinned,
            },
        )))
    }
}

/// Each directory is a distinct, importable slot. Never overwrite a live
/// slot while recovering an unconfirmed revision.
pub fn recovery(state: &Path, digest: &str) -> io::Result<PathBuf> {
    if digest.len() != 64 || !digest.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')) {
        return Err(fail("Invalid recovery digest"));
    }
    let dir = state.join(RECOVERY).join(format!("{PREFIX}{digest}"));
    let _hold = hold_route(&dir)?;
    let file = archive_path(&dir)?;
    verified(&file, digest)?;
    Ok(file)
}

pub fn previous(state: &Path) -> io::Result<Vec<String>> {
    let root = state.join(RECOVERY);
    if !root.try_exists()? {
        return Ok(vec![]);
    }
    let _hold = hold_route(&root)?;
    let mut ids = vec![];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(s) = name.to_str().and_then(|n| n.strip_prefix(PREFIX)) else {
            continue;
        };
        if entry.file_type()?.is_dir() && s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
        {
            ids.push(s.to_owned());
        }
    }
    ids.sort();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn previous_archive_survives_interruption_and_reused_slot() -> io::Result<()> {
        let root = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(crate::publication::unique()?);
        std::fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let story = directory(&root, "Story")?;
        let source = SaveSource(story.clone());
        assert!(source.protect(&root, "Slot")?.is_none());
        let dir = directory(&story, "Slot")?;
        assert!(source.protect(&root, "Slot")?.is_none());
        let file = dir.join("Slot.lsv");
        fs::write(&file, b"previous")?;
        let (_, retained) = source.protect(&root, "Slot")?.unwrap();
        let hash = retained.digest.clone();
        drop(retained);
        let branch = directory(&story, "Branch")?;
        fs::copy(&file, branch.join("Branch.lsv"))?;
        source.protect(&root, "Branch")?.unwrap().1.release()?;
        source.protect(&root, "Slot")?.unwrap().1.release()?;
        fs::write(&file, b"new revision")?;
        assert_eq!(fs::read(recovery(&root, &hash)?)?, b"previous");
        let (_, confirmed) = source.protect(&root, "Slot")?.unwrap();
        confirmed.release()?;
        assert_eq!(previous(&root)?, vec![hash]);
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
