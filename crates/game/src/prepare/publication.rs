//! The reference is the only commit point. The journal names the two
//! immutable groups so recovery never needs to enumerate or guess ownership.
use super::*;
use crate::profiles::{
    Access, closed_artifact, publish_private, publish_private_with, remove_artifact,
};
use gatekit_session::{hold_route, packages::source::regular};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const ACTIVE: &str = "active.cbor";
const JOURNAL: &str = "transaction.cbor";
const MAX_METADATA: usize = 512 << 10;

pub struct Published {
    pub group: Group,
    pub resolution: Resolution,
    pub cache_hit: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Reference {
    key: String,
    digest: String,
    lengths: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Change {
    before: Option<Reference>,
    after: Reference,
}

impl Reference {
    fn new(group: &Group) -> Self {
        Self {
            key: group.key.clone(),
            digest: group.digest(),
            lengths: group
                .files
                .iter()
                .map(|(name, bytes)| (name.clone(), bytes.len() as u64))
                .collect(),
        }
    }
    fn path(&self, dir: &Path) -> io::Result<PathBuf> {
        for s in [&self.digest, &self.key] {
            if s.len() != 64
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err(fail("Invalid Prepare digest"));
            }
        }
        if self.lengths.len() > MAX_GUESTS {
            return Err(fail("Excessive Prepare member count"));
        }
        Ok(dir.join(format!("{}.group", self.digest)))
    }
    fn load(&self, mut file: &File) -> io::Result<Group> {
        let mut group = Group {
            key: self.key.clone(),
            files: BTreeMap::new(),
        };
        let mut total = 0;
        for (name, len) in &self.lengths {
            gatekit_packages::path::relative(name)?;
            if !(1..=SCRATCH as u64).contains(len) || total + len > GRAPH_IO as u64 {
                return Err(fail("Invalid Prepare member length"));
            }
            total += len;
            let mut bytes = vec![0; *len as usize];
            file.read_exact(&mut bytes)?;
            group.files.insert(name.clone(), bytes);
        }
        if total != file.metadata()?.len() || self.digest != group.digest() {
            return Err(fail("Prepare group integrity failure"));
        }
        Ok(group)
    }
    fn open(&self, dir: &Path) -> io::Result<Group> {
        self.load(&regular(&self.path(dir)?)?)
    }
    fn retire(&self, dir: &Path) -> io::Result<()> {
        let path = self.path(dir)?;
        if missing(&path)? {
            return Ok(());
        }
        let file = closed_artifact(&path)
            .ok_or_else(|| fail("Prepare artifact still in use or unsafe"))?;
        self.load(&file)?;
        remove_artifact(file).map(drop)
    }
}

fn missing(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

fn read<T: DeserializeOwned>(mut file: &File) -> io::Result<T> {
    if file.metadata()?.len() > MAX_METADATA as u64 {
        return Err(fail("Excessive Prepare metadata"));
    }
    let mut data = vec![];
    file.read_to_end(&mut data)?;
    cbor::decode(&data)
}

fn active(dir: &Path) -> io::Result<Option<Reference>> {
    let path = dir.join(ACTIVE);
    if missing(&path)? {
        return Ok(None);
    }
    read(&regular(&path)?).map(Some)
}

fn recover(dir: &Path) -> io::Result<Option<Reference>> {
    let visible = active(dir)?;
    let path = dir.join(JOURNAL);
    if missing(&path)? {
        return Ok(visible);
    }
    let journal = closed_artifact(&path)
        .ok_or_else(|| fail("Cannot open Prepare transaction exclusively"))?;
    let change: Change = read(&journal)?;
    if change
        .before
        .as_ref()
        .is_some_and(|r| r.digest == change.after.digest)
    {
        return Err(fail("Invalid Prepare transaction"));
    }
    let retire = if visible.as_ref() == Some(&change.after) {
        change.before.as_ref()
    } else if visible == change.before {
        Some(&change.after)
    } else {
        return Err(fail("Prepare reference changed during transaction"));
    };
    // Preserve both files on any uncertainty about the committed bytes.
    if let Some(reference) = &visible {
        reference.open(dir)?;
    }
    if let Some(old) = retire {
        old.retire(dir)?;
    }
    remove_artifact(journal)?;
    Ok(visible)
}

impl Plan<'_> {
    /// The caller holds the profile lease. Inspection never executes a guest
    /// or repairs an interrupted publication.
    pub(crate) fn cached(&self, root: &Path) -> io::Result<Option<Group>> {
        // A new profile must reject the same malformed graph as one with
        // an active group. Inventory is not allowed to run the guest.
        let key = self.inspect()?;
        let dir = root.join("GateKit/Prepare");
        if missing(&dir)? {
            return Ok(None);
        }
        let _route = hold_route(&dir)?;
        let Some(reference) = active(&dir)? else {
            return Ok(None);
        };
        if reference.key != key {
            return Ok(None);
        }
        reference.open(&dir).map(Some)
    }

    /// The caller's current() must resample the generation and recompute
    /// the plan key from retained, verified inputs under this profile lease.
    pub fn publish(
        &self,
        access: &Access,
        generation: u64,
        current: impl FnMut() -> io::Result<(u64, String)>,
    ) -> io::Result<Published> {
        self.publish_checked(access, generation, current, |built| {
            resolve(&built, self.choices)
        })
    }

    /// Validate downstream native projections before switching the group.
    pub(crate) fn publish_checked(
        &self,
        access: &Access,
        generation: u64,
        current: impl FnMut() -> io::Result<(u64, String)>,
        validate: impl FnOnce(Vec<Index>) -> io::Result<Resolution>,
    ) -> io::Result<Published> {
        self.commit(access, generation, current, validate, |_| Ok(()))
    }

    fn commit(
        &self,
        access: &Access,
        generation: u64,
        mut current: impl FnMut() -> io::Result<(u64, String)>,
        validate: impl FnOnce(Vec<Index>) -> io::Result<Resolution>,
        step: impl Fn(&str) -> io::Result<()>,
    ) -> io::Result<Published> {
        let state = access.root.join("GateKit");
        let _state = hold_route(&state)?;
        let dir = state.join("Prepare");
        if missing(&dir)? {
            fs::create_dir(&dir)?;
        }
        let _route = hold_route(&dir)?;
        // A launch worker can share one Access across preparation jobs.
        let writer = crate::profile::lease_file(&dir.join("writer.lock"), true, true)?;
        writer
            .try_lock()
            .map_err(|e| io::Error::new(io::ErrorKind::WouldBlock, e))?;
        let before = recover(&dir)?;
        let key = self.inspect()?;
        let mut confirm = || {
            let (actual, observed) = current()?;
            if generation != actual || observed != key || active(&dir)? != before {
                return Err(fail("Prepare selection changed"));
            }
            Ok(())
        };
        confirm()?;
        if let Some(reference) = &before {
            let group = reference.open(&dir)?;
            if group.key == key {
                let resolution = validate(group.materialize(self)?)?;
                confirm()?;
                return Ok(Published {
                    group,
                    resolution,
                    cache_hit: true,
                });
            }
        }
        let group = self.execute()?;
        let resolution = validate(group.materialize(self)?)?;
        let after = Reference::new(&group);
        let body = after.path(&dir)?;
        if !missing(&body)? {
            return Err(fail("Unmanaged Prepare artifact preserved"));
        }
        let change = Change {
            before: before.clone(),
            after,
        };
        let journal = cbor::encode(&change)?;
        if journal.len() > MAX_METADATA {
            return Err(fail("Prepare transaction exceeds metadata budget"));
        }
        publish_private(&dir.join(JOURNAL), None, &journal, false, &mut confirm)?;
        step("journal")?;
        publish_private_with(
            &body,
            None,
            false,
            || Ok(()),
            |file| {
                for bytes in group.files.values() {
                    file.write_all(bytes)?;
                }
                Ok(())
            },
        )?;
        step("staged")?;
        let handle = regular(&body)?;
        change.after.load(&handle)?;
        publish_private(
            &dir.join(ACTIVE),
            None,
            &cbor::encode(&change.after)?,
            before.is_some(),
            &mut confirm,
        )?;
        step("committed")?;
        drop(handle);
        if recover(&dir)?.as_ref() != Some(&change.after) {
            return Err(fail("Prepare commit was not confirmed"));
        }
        Ok(Published {
            group,
            resolution,
            cache_hit: false,
        })
    }
}

#[cfg(test)]
pub(super) fn exercise(plan: &Plan<'_>) -> io::Result<()> {
    let parent = crate::profile::resolve(std::env::current_exe()?.parent().unwrap())?
        .join(format!("prepared-{}", crate::profile::unique()?));
    fs::create_dir(&parent)?;
    let installation = parent.join("source");
    fs::create_dir_all(installation.join("bin"))?;
    for name in ["bg3.exe", "bg3_dx11.exe"] {
        fs::write(installation.join("bin").join(name), b"inert")?;
    }
    let root = parent.join("profile");
    crate::profile::create_workspace(&installation, &root)?;
    crate::appcontainer::Container::open(&root)?;
    let mut access = Access::lock(&root)?;
    let dir = access.root.join("GateKit/Prepare");
    let invalid = Plan {
        target: "",
        ..*plan
    };
    assert!(invalid.cached(&access.root).is_err());
    assert!(plan.cached(&access.root)?.is_none());
    assert!(missing(&dir)?);
    let old = || Ok((10, plan.inspect()?));
    let published = plan.publish(&access, 10, old)?;
    assert!(!published.cache_hit);
    assert!(plan.publish(&access, 10, old)?.cache_hit);
    assert!(Access::lock(&root).is_err());
    assert!(plan.publish(&access, 11, old).is_err());
    assert!(
        plan.publish(&access, 10, || Ok((10, String::new())))
            .is_err()
    );
    let next = Plan {
        target: "other-target",
        ..*plan
    };
    let new = || Ok((11, next.inspect()?));
    let reject = |_| Err(fail("Native output cannot be rendered"));
    assert!(plan.publish_checked(&access, 10, old, reject).is_err());
    assert!(next.publish_checked(&access, 11, new, reject).is_err());
    assert!(next.cached(&access.root)?.is_none());
    assert!(plan.cached(&access.root)?.is_some());
    for phase in ["journal", "staged", "committed"] {
        let failure = next.commit(
            &access,
            11,
            new,
            |built| resolve(&built, next.choices),
            |step| {
                if step != phase {
                    return Ok(());
                }
                // The same workspace lease can be shared between workers. A second
                // writer must not recover this transaction while it is active.
                std::thread::scope(|s| {
                    let result = s.spawn(|| plan.publish(&access, 10, old)).join().unwrap();
                    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::WouldBlock);
                });
                Err(fail("interrupted"))
            },
        );
        assert_eq!(failure.err().unwrap().to_string(), "interrupted");
        // The next publisher opens a fresh workspace and sees only files
        // left at the interrupted commit point.
        drop(access);
        access = Access::lock(&root)?;
        let visible = active(&dir)?.unwrap().open(&dir)?;
        if phase == "committed" {
            assert_eq!(visible, next.execute()?);
            assert!(next.publish(&access, 11, new)?.cache_hit);
        } else {
            assert_eq!(visible, published.group);
            assert!(plan.publish(&access, 10, old)?.cache_hit);
        }
        assert!(missing(&dir.join(JOURNAL))?);
        assert_eq!(fs::read_dir(&dir)?.count(), 3);
        eprintln!(
            "Prepare recovered {phase}: {} members, digest {}",
            visible.files.len(),
            visible.digest()
        );
    }
    let mut calls = 0;
    let stale = plan.publish(&access, 10, || {
        calls += 1;
        if calls == 3 { new() } else { old() }
    });
    assert!(stale.is_err());
    assert_eq!(calls, 3);
    assert!(next.publish(&access, 11, new)?.cache_hit);
    // Retaining an old body across the switch prevents reclamation.
    // Recovery cannot retire it until the reader has released its handle.
    let previous = active(&dir)?.unwrap();
    let retained = regular(&previous.path(&dir)?)?;
    let error = plan.publish(&access, 10, old).err().unwrap();
    assert!(error.to_string().contains("still in use"));
    assert_eq!(plan.cached(&access.root)?.unwrap(), published.group);
    assert_eq!(previous.load(&retained)?, next.execute()?);
    assert!(!missing(&dir.join(JOURNAL))?);
    drop(retained);
    assert!(plan.publish(&access, 10, old)?.cache_hit);
    assert!(missing(&previous.path(&dir)?)?);
    assert!(missing(&dir.join(JOURNAL))?);
    let body = active(&dir)?.unwrap().path(&dir)?;
    fs::write(&body, b"changed")?;
    assert!(plan.publish(&access, 10, old).is_err());
    assert_eq!(fs::read(&body)?, b"changed");
    drop(access);
    crate::validate_tree(&parent, true)?;
    fs::remove_dir_all(parent)
}
