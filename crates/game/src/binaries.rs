//! Binary allowlist derived from the deployment receipt, never from the game directory.
use crate::{checked, digest, fail, validate_writable_file};
use std::{collections::BTreeMap, fs, io, path::Path};

pub(crate) struct Binaries(BTreeMap<String, String>);

impl Binaries {
    pub fn from_profile(root: &Path) -> io::Result<Self> {
        let mut pins = BTreeMap::new();
        for (key, item) in crate::project::receipt(root)? {
            let key = key.to_lowercase();
            if let Some(path) = key.strip_prefix("bin/")
                && (path.ends_with(".dll") || path.ends_with(".exe"))
            {
                pins.insert(path.to_owned(), item.hash);
            }
        }
        Ok(Self(pins))
    }
    pub fn replacement(&self, name: &str) -> io::Result<Option<&str>> {
        if name != "bink2w64.dll" {
            return Ok(None);
        }
        let Some(hash) = self.0.get(name) else {
            return Ok(None);
        };
        if self.0.get("bink2w64_original.dll") != crate::installation::stock_images().get(name) {
            return Err(fail("Missing verified original for the installed loader"));
        }
        Ok(Some(hash))
    }

    pub fn protect(&self, bin: &Path) -> io::Result<Vec<fs::File>> {
        self.0
            .keys()
            .map(|name| {
                let path = crate::profile::resolve(&bin.join(name))?;
                let file = crate::profile_shot::pin(&path, false)?;
                crate::validate_private_handle(&file, &path)?;
                Ok(file)
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Enumerate the actual directory entries. Do not follow reparse points,
    /// trust a short-name alias or accept an unrequested DLL in a subfolder.
    pub fn validate(&self, bin: &Path, stock: impl Fn(&str) -> bool) -> io::Result<()> {
        let mut unseen = self.0.clone();
        let mut queue = vec![bin.to_owned()];
        while let Some(dir) = queue.pop() {
            if !checked(&dir)?.is_dir() {
                return Err(fail("Expected a private bin directory"));
            }
            for item in fs::read_dir(&dir)? {
                let path = item?.path();
                if checked(&path)?.is_dir() {
                    queue.push(path);
                    continue;
                }
                let name = path
                    .strip_prefix(bin)
                    .map_err(io::Error::other)?
                    .to_str()
                    .ok_or_else(|| fail("Non-Unicode path in private bin"))?
                    .replace('\\', "/")
                    .to_lowercase();
                if !name.ends_with(".dll") && !name.ends_with(".exe") {
                    continue;
                }
                validate_writable_file(&path)?;
                if stock(&name) && self.replacement(&name)?.is_none() {
                    continue;
                }
                let Some(expected) = unseen.remove(&name) else {
                    return Err(fail(&format!("Unverified binary in profile bin: {name}")));
                };
                if digest(&path)? != expected {
                    return Err(fail(&format!("Deployed binary digest mismatch: {name}")));
                }
            }
        }
        if let Some(name) = unseen.keys().next() {
            return Err(fail(&format!(
                "Deployed binary absent or conflicts with a stock file: {name}"
            )));
        }
        Ok(())
    }
}
