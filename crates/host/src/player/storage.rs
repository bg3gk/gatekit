//! Shared owner records for a single selected profile and current world.
mod personal;
mod session;
use gatekit_packages::storage::{Frame, Record, Visibility, edit_records};
use gatekit_sdk::{
    self as sdk,
    storage::{Edit, Schema, Scope},
};
use personal::Local;
pub(super) use session::Live;
pub use session::Session;
#[cfg(test)]
use std::path::PathBuf;
use std::{
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

pub type Sections = Vec<Frame>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Guest,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn canonical(id: &str) -> Option<String> {
    (id.len() == 36
        && id != "00000000-0000-0000-0000-000000000000"
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        }))
    .then(|| id.to_ascii_lowercase())
}

#[derive(Default)]
pub(super) struct Hub {
    generation: Arc<AtomicU64>,
    profile: Option<Local>,
    world: Mutex<Option<World>>,
}

struct World {
    generation: u64,
    campaign: Option<String>,
    personal: Option<Local>,
    save: Option<Sections>,
    staged: Option<(u64, Sections)>,
}

impl Hub {
    pub(super) fn open(root: &Path) -> Self {
        let profile = Local::open(root, "profile")
            .map_err(|e| super::message(root, &format!("Profile storage unavailable. {e}")))
            .ok();
        Self {
            profile,
            ..Self::default()
        }
    }

    pub(super) fn read(&self, owner: &str, kind: u32, name: &str, index: u32) -> Option<Vec<u8>> {
        if kind == sdk::CAMPAIGN && name.is_empty() && index == 0 {
            return Some(
                self.world
                    .try_lock()
                    .ok()?
                    .as_ref()
                    .filter(|w| self.generation.load(Ordering::Acquire) == w.generation)?
                    .campaign
                    .as_ref()?
                    .as_bytes()
                    .to_vec(),
            );
        }
        if kind != sdk::STORAGE_READ {
            return None;
        }
        if name == "publication" {
            let ticket = i32::try_from(index).ok()?;
            let status = self
                .profile
                .as_ref()
                .and_then(|p| p.status(ticket))
                .or_else(|| {
                    self.world
                        .try_lock()
                        .ok()?
                        .as_ref()?
                        .personal
                        .as_ref()?
                        .status(ticket)
                })?;
            return Some(vec![status]);
        }
        let mut fields = name.split('\0');
        let scope = Scope::parse(fields.next()?, fields.next()?.parse().ok()?)?;
        let target = fields.next()?;
        let key = fields.next()?;
        if fields.next().is_some() {
            return None;
        }
        let query = |frames: &Sections| {
            let frame = if target.is_empty() && key.is_empty() {
                frames.get(index as usize)
            } else {
                let owner = if target.is_empty() { owner } else { target };
                frames
                    .iter()
                    .find(|f| f.metadata().owner == owner && f.metadata().key == key)
            };
            let Some(frame) = frame else {
                return Some(vec![]);
            };
            let m = frame.metadata();
            let mut result = m.owner.as_bytes().to_vec();
            result.push(0);
            Schema {
                key: &m.key,
                id: &m.schema_id,
                digest: &m.schema_digest,
                encoding: &m.encoding,
                public: m.visibility == Visibility::Public,
            }
            .append(&mut result)
            .ok()?;
            result.extend(frame.bytes());
            Some(result)
        };
        match scope {
            Scope::Profile => self.profile.as_ref()?.read(query),
            Scope::Campaign(g) => self
                .world
                .try_lock()
                .ok()?
                .as_ref()
                .filter(|w| w.generation == g && self.generation.load(Ordering::Acquire) == g)?
                .personal
                .as_ref()?
                .read(query),
            Scope::Save(g) => query(
                self.world
                    .try_lock()
                    .ok()?
                    .as_ref()
                    .filter(|w| w.generation == g && self.generation.load(Ordering::Acquire) == g)?
                    .save
                    .as_ref()?,
            ),
        }
    }

    pub(super) fn write(
        &self,
        owner: &str,
        mutation: Edit<'_>,
        before_save: bool,
    ) -> io::Result<i32> {
        let s = mutation.schema;
        let record = Record {
            owner: owner.into(),
            key: s.key.into(),
            schema_id: s.id.into(),
            schema_digest: s.digest.into(),
            encoding: s.encoding.into(),
            visibility: if s.public {
                Visibility::Public
            } else {
                Visibility::Internal
            },
        };
        let change = |frames: &mut Sections| edit_records(frames, owner, record, mutation.bytes);
        let unavailable = || invalid("Storage context unavailable");
        match mutation.scope {
            Scope::Profile => self
                .profile
                .as_ref()
                .ok_or_else(unavailable)?
                .queue(None, change),
            Scope::Campaign(g) => self
                .world
                .try_lock()
                .ok()
                .as_ref()
                .and_then(|w| w.as_ref())
                .filter(|w| w.generation == g && self.generation.load(Ordering::Acquire) == g)
                .and_then(|w| w.personal.as_ref())
                .ok_or_else(unavailable)?
                .queue(Some((self.generation.clone(), g)), change),
            Scope::Save(g) if before_save => {
                let mut current = self.world.try_lock().map_err(|_| unavailable())?;
                let (_, staged) = current
                    .as_mut()
                    .filter(|w| w.generation == g && self.generation.load(Ordering::Acquire) == g)
                    .and_then(|w| w.staged.as_mut())
                    .ok_or_else(unavailable)?;
                change(staged)?;
                Ok(0)
            }
            _ => Err(unavailable()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    pub(super) struct Profile(pub(super) PathBuf);
    impl Profile {
        pub(super) fn new() -> Self {
            static INDEX: AtomicUsize = AtomicUsize::new(0);
            let base = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
            fs::create_dir_all(&base).unwrap();
            let path = base.canonicalize().unwrap().join(format!(
                "storage-{}-{}",
                std::process::id(),
                INDEX.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for Profile {
        fn drop(&mut self) {
            let clean = |home: &Path| -> io::Result<()> {
                for name in [
                    "plugin.log",
                    "Storage-profile.bin",
                    "Storage-aaaaaaaa-1234-1234-1234-123456789abc.bin",
                    "Storage-bbbbbbbb-1234-1234-1234-123456789abc.bin",
                ] {
                    let file = home.join(name);
                    if file.try_exists()? {
                        fs::remove_file(file)?;
                    }
                }
                fs::remove_dir(home)
            };
            let result = (|| {
                for dir in [
                    "gatekit/arcana",
                    "gatekit/palette",
                    "gatekit/first",
                    "gatekit/second",
                    "gatekit/lamp-guest",
                    "gatekit/reputation",
                    "gatekit/play-clock",
                    "gatekit",
                    "example/transform",
                    "example/counter",
                    "example/storage-counts",
                    "example/dialogue-bow",
                    "example",
                ] {
                    let path = self.file(dir);
                    if path.try_exists()? {
                        clean(&path)?;
                    }
                }
                clean(&self.0)
            })();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
}
