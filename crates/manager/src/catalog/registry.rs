//! A registration reserves both the permanent identity and its selected path.
//! Discovery is useful for portable folders but must never replace either one.
use super::{Profile, read, read_settings, settings};
use gatekit_game::{player, profile, profiles};
use serde::de::{Deserialize, Deserializer, Error, MapAccess, Visitor};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub(crate) fn settings_lock(name: &str) -> io::Result<(File, Vec<File>)> {
    let folder = settings()?;
    let route = player::hold_route(&folder)?;
    let guard = profile::lease_file(&folder.join(name), true, true)?;
    guard.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            "Another Manager is editing the profile catalog",
        ),
        fs::TryLockError::Error(error) => error,
    })?;
    Ok((guard, route))
}

fn key(path: &Path) -> String {
    path.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('/', r"\")
        .to_lowercase()
}

pub(super) fn is_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Default)]
pub(crate) struct Registry {
    by_id: BTreeMap<String, PathBuf>,
    by_path: BTreeMap<String, String>,
}

impl<'de> Deserialize<'de> for Registry {
    fn deserialize<D: Deserializer<'de>>(source: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Registry;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("unique profile IDs and absolute local folders")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Registry, M::Error> {
                let mut result = Registry::default();
                while let Some((mut id, path)) = map.next_entry::<String, String>()? {
                    id.make_ascii_lowercase();
                    if !is_id(&id) || !Path::new(&path).is_absolute() {
                        return Err(M::Error::custom("Invalid profile registration"));
                    }
                    let path = profiles::named(&path).map_err(M::Error::custom)?;
                    if result.by_path.insert(key(&path), id.clone()).is_some()
                        || result.by_id.insert(id, path).is_some()
                    {
                        return Err(M::Error::custom("Duplicate profile registration"));
                    }
                }
                Ok(result)
            }
        }
        source.deserialize_map(Entries)
    }
}

impl Registry {
    pub(crate) fn load() -> io::Result<Self> {
        let dir = profiles::home_path()?.join("Settings");
        if !dir.try_exists()? {
            return Ok(Self::default());
        }
        let _pins = player::hold_route(&dir)?;
        match read_settings(&dir.join("profiles.json"), 16 << 20) {
            Ok(data) => Ok(serde_json::from_str(&data)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn roots(&self) -> io::Result<Vec<PathBuf>> {
        let mut roots: BTreeMap<_, _> = self
            .by_id
            .values()
            .map(|path| (key(path), path.clone()))
            .collect();
        let dir = profiles::default_root()?;
        if profiles::local_volume(&dir).is_ok() && dir.try_exists()? {
            for entry in fs::read_dir(profile::resolve(&dir)?)? {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_dir()
                    && !entry
                        .file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .starts_with(".gatekit-")
                    && path.join("profile.toml").is_file()
                {
                    roots.entry(key(&path)).or_insert(path);
                }
            }
        }
        Ok(roots.into_values().collect())
    }

    pub(crate) fn owner(&self, path: &Path) -> Option<&str> {
        self.by_path.get(&key(path)).map(String::as_str)
    }

    pub(crate) fn vacant(&self, path: &Path) -> io::Result<()> {
        if let Some(id) = self.owner(path) {
            return Err(io::Error::other(format!(
                "Folder already registered to profile {id}"
            )));
        }
        Ok(())
    }

    pub(crate) fn checked(&self, path: &Path) -> io::Result<Profile> {
        let p = read(path)?;
        if let Some(id) = self.owner(path)
            && p.id != id
        {
            return Err(io::Error::other(format!(
                "Expected profile {id} at {}. Found {}. Restore the original profile.",
                path.display(),
                p.id
            )));
        }
        if let Some(registered) = self.by_id.get(&p.id)
            && key(registered) != key(path)
        {
            return Err(io::Error::other(format!(
                "Profile {} is registered at {}. A copy cannot take its place.",
                p.id,
                registered.display()
            )));
        }
        Ok(p)
    }

    pub(crate) fn attach(&self, path: &Path, id: &str) -> io::Result<()> {
        if let Some(old) = self.by_id.get(id)
            && key(old) != key(path)
        {
            let online = profiles::local_volume(old).is_ok();
            let occupied = online && old.try_exists()?;
            // Only the registered source can have rules for its old SID.
            // A missing source on an online volume has no container to open.
            if occupied
                && let Ok(_route) = player::hold_route(old)
                && self.checked(old).is_ok()
                && let Ok(root) = profiles::open(&old.to_string_lossy())
            {
                super::require_network_disabled(&root)?;
            }
            if !online || occupied || !old.parent().is_some_and(Path::is_dir) {
                return Err(io::Error::other(format!(
                    "Profile {id} already registered at {}. Reconnect the original volume.",
                    old.display()
                )));
            }
        }
        self.publish(id, Some(path))
    }

    /// Called under profiles.lock after checking the source against this snapshot.
    pub(crate) fn publish(&self, id: &str, path: Option<&Path>) -> io::Result<()> {
        let mut entries = self.by_id.clone();
        entries.remove(id);
        if let Some(path) = path {
            if self.owner(path).is_some_and(|owner| owner != id) {
                return Err(io::Error::other(
                    "Destination registered to another profile",
                ));
            }
            if read(path)?.id != id {
                return Err(io::Error::other("Profile changed during registration"));
            }
            entries.insert(id.to_owned(), path.to_owned());
        }
        let data = serde_json::to_vec_pretty(&entries)?;
        if data.len() > 16 << 20 {
            return Err(io::Error::other("Profile registry too large"));
        }
        super::atomic(&settings()?.join("profiles.json"), &data)
    }
}

/// Persist a durable selector in generated commands and projects. An explicit
/// detached folder outside discovery must remain usable without attachment.
pub(crate) fn selector(name: &str) -> io::Result<String> {
    let root = resolve(name)?;
    let id = read(&root)?.id;
    if Path::new(name).is_absolute()
        && Registry::load()?.owner(&root).is_none()
        && !profile::resolve(&profiles::default_root()?)
            .is_ok_and(|dir| root.parent() == Some(&dir))
    {
        return Ok(root.to_string_lossy().into_owned());
    }
    Ok(id)
}

pub fn resolve(name: &str) -> io::Result<PathBuf> {
    resolve_pinned(name).map(|(root, _)| root)
}

pub(super) fn resolve_pinned(name: &str) -> io::Result<(PathBuf, Vec<File>)> {
    let registry = Registry::load()?;
    let open = |path: &Path, expected: Option<&str>| {
        let path = profiles::named(&path.to_string_lossy())?;
        profiles::local_volume(&path)?;
        let route = player::hold_route(&path)?;
        let root = profile::resolve(&path)?;
        let p = registry.checked(&root)?;
        if expected.is_some_and(|id| id != p.id) {
            return Err(io::Error::other("Selected profile changed during lookup"));
        }
        Ok((profiles::open(&root.to_string_lossy())?, route))
    };
    if Path::new(name).is_absolute() {
        return open(Path::new(name), None);
    }
    let id = name.to_ascii_lowercase();
    if let Some(path) = registry.by_id.get(&id) {
        return open(path, Some(&id)).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "Registered profile {id} at {} is unavailable. {error}",
                    path.display()
                ),
            )
        });
    }
    let mut found = Vec::new();
    let mut seen = BTreeMap::<String, usize>::new();
    for path in registry.roots()? {
        let Ok(root) = profiles::resolve_workspace(&path) else {
            continue;
        };
        let Ok(p) = registry.checked(&root) else {
            continue;
        };
        *seen.entry(p.id.clone()).or_default() += 1;
        if p.id == id || (!is_id(name) && p.name.eq_ignore_ascii_case(name)) {
            found.push((root, p.id));
        }
    }
    match found.as_slice() {
        [(path, id)] if seen[id] == 1 => open(path, Some(id)),
        [] => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Unknown profile {name}"),
        )),
        _ => Err(io::Error::other(
            "Ambiguous profile name or ID. Use the full path.",
        )),
    }
}
