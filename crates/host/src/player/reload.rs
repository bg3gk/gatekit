//! Live changes never replace the pinned installation.
pub(super) mod resources;
mod responder;
use super::{Context, LAUNCH, LIVE, exchange, wasm};
use crate::composition::Revision;
use gatekit_packages::{Manifest, Package};
pub(super) use responder::{Replacement, retained};
use semver::{Version, VersionReq};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

pub(super) struct Release {
    installed: Revision,
    pub(super) manifest: Manifest,
    pub(super) responders: OnceLock<exchange::Responders>,
    revision: Mutex<Revision>,
    generation: AtomicU64,
}

impl Release {
    pub(super) fn new(pkg: &Package) -> Self {
        Self {
            installed: pkg.into(),
            manifest: pkg.manifest.clone(),
            responders: OnceLock::new(),
            revision: Mutex::new(pkg.into()),
            generation: AtomicU64::new(1),
        }
    }
}

impl Context {
    pub(super) fn revision(&self) -> Revision {
        self.release
            .revision
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(super) fn generation(&self) -> u64 {
        self.release.generation.load(Ordering::Acquire)
    }
}

pub(super) fn stage(id: Option<&str>) -> io::Result<Staged> {
    let plan = LAUNCH
        .get()
        .and_then(Option::as_ref)
        .filter(|p| p.startup.developer)
        .ok_or_else(|| io::Error::other("Developer mode is unavailable"))?;
    LIVE.get()
        .ok_or_else(|| io::Error::other("No running session"))?
        .stage(&plan.state, id)
}

pub(super) fn publish(staged: Staged) -> io::Result<u64> {
    LIVE.get()
        .ok_or_else(|| io::Error::other("No running session"))?
        .reload(staged)
}

/// Keep the entire profile route in place until all staging reads finish.
pub(super) struct Folder {
    path: PathBuf,
    _held: Vec<std::fs::File>,
}

impl std::ops::Deref for Folder {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

pub(super) fn folder(state: &Path, branch: &str, id: &str) -> io::Result<Folder> {
    if !matches!(branch, "Reload" | "ReloadCatalog") || !gatekit_sdk::valid_package_id(id) {
        return Err(io::Error::other("Invalid staging location"));
    }
    let target = state.join(branch).join(id);
    let held = gatekit_session::hold_route(&target)?;
    let path = gatekit_session::resolve(&target)?;
    if !path.starts_with(gatekit_session::resolve(state)?) {
        return Err(io::Error::other(
            "Staging folder escaped the selected profile",
        ));
    }
    Ok(Folder { path, _held: held })
}

struct Candidate {
    ctx: &'static Context,
    code: Option<wasm::Guest>,
    revision: Revision,
}

fn verify(ctx: &'static Context, path: &Path) -> io::Result<Candidate> {
    let (package, mut pinned) = ctx
        .files
        .try_lock()
        .map_err(|_| io::Error::other("Installed package busy"))?
        .stage_code(&ctx.release.manifest, path)?;
    let manifest = &package.manifest;
    let code = wasm::Guest::load(&pinned.wasm(manifest)?, &manifest.contracts)?;
    Ok(Candidate {
        ctx,
        code: Some(code),
        revision: (&package).into(),
    })
}

// Operation requirements and package dependencies are fixed by stage_code.
// Check reverse package constraints, including those of unchanged dependents.
fn versions(plugins: &[&Context], updates: &[Candidate]) -> io::Result<()> {
    let mut versions = BTreeMap::new();
    for ctx in plugins {
        versions.insert(
            &ctx.id,
            Version::parse(&ctx.revision().version).map_err(io::Error::other)?,
        );
    }
    for update in updates {
        versions.insert(
            &update.ctx.id,
            Version::parse(&update.revision.version).map_err(io::Error::other)?,
        );
    }
    for ctx in plugins {
        for (dependency, range) in &ctx.release.manifest.dependencies {
            let requirement = VersionReq::parse(range).map_err(io::Error::other)?;
            if !versions
                .get(dependency)
                .is_some_and(|v| requirement.matches(v))
            {
                return Err(io::Error::other(format!(
                    "{} requires {dependency} {range}",
                    ctx.id
                )));
            }
        }
    }
    Ok(())
}

struct Prepared<'a> {
    owner: &'a str,
    publications: Option<exchange::extensions::Publications<'a>>,
    guest: Option<(MutexGuard<'a, Option<wasm::Guest>>, wasm::Guest)>,
    revision: MutexGuard<'a, Revision>,
    next: Revision,
    generation: &'a AtomicU64,
    number: u64,
}

impl Candidate {
    fn prepare(self) -> io::Result<Prepared<'static>> {
        let ctx = self.ctx;
        let number = ctx
            .generation()
            .checked_add(1)
            .ok_or_else(|| io::Error::other("Package generation exhausted"))?;
        let guest = if let Some(code) = self.code {
            let slot = ctx
                .guest
                .try_lock()
                .map_err(|_| io::Error::other("Guest busy"))?;
            let old = slot
                .as_ref()
                .ok_or_else(|| io::Error::other("Guest unavailable"))?;
            if old.world().is_some() != code.world().is_some() {
                return Err(io::Error::other("World task declaration changed"));
            }
            if !old
                .declarations()
                .map(|(s, _)| s)
                .eq(code.declarations().map(|(s, _)| s))
            {
                return Err(io::Error::other("Transform declarations changed"));
            }
            Some((slot, code))
        } else {
            None
        };
        let publications = match &guest {
            Some((_, code)) if code.participates() => {
                Some(exchange::extensions::prepare(ctx, code, number)?)
            }
            _ => None,
        };
        Ok(Prepared {
            owner: &ctx.id,
            publications,
            guest,
            revision: ctx
                .release
                .revision
                .try_lock()
                .map_err(|_| io::Error::other("Release busy"))?,
            next: self.revision,
            generation: &ctx.release.generation,
            number,
        })
    }
}

pub(super) struct Staged {
    epoch: u64,
    updates: Vec<Candidate>,
    pub(super) resources: Option<resources::Change>,
    expected_revision: u64,
}

/// In-memory session fixtures construct their candidates without package files.
#[cfg(test)]
pub(super) fn staged_guest(ctx: &'static Context, code: wasm::Guest, epoch: u64) -> Staged {
    Staged {
        epoch,
        updates: vec![Candidate {
            ctx,
            code: Some(code),
            revision: ctx.revision(),
        }],
        resources: None,
        expected_revision: ctx.services.revision.load(Ordering::Acquire),
    }
}

pub(super) fn read(
    plugins: &[&'static Context],
    epoch: u64,
    state: &Path,
    id: Option<&str>,
) -> io::Result<Staged> {
    let services = &plugins
        .first()
        .ok_or_else(|| io::Error::other("No active packages"))?
        .services;
    let expected_revision = services.revision.load(Ordering::Acquire);
    let mut updates = Vec::new();
    let mut indexes = Vec::new();
    for &ctx in plugins {
        if id.is_some_and(|target| target != ctx.id) || !ctx.active.load(Ordering::Acquire) {
            continue;
        }
        let manifest = &ctx.release.manifest;
        if !manifest.is_wasm() && (manifest.entry.is_some() || manifest.is_native()) {
            if id.is_some() {
                return Err(io::Error::other("Native code requires a restart"));
            }
            continue;
        }
        let path = match folder(state, "Reload", &ctx.id) {
            Err(e) if id.is_none() && e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        let candidate = if manifest.is_wasm() {
            verify(ctx, &path)
        } else {
            resources::verify(ctx, &path).map(|(package, index)| {
                indexes.push(index);
                Candidate {
                    ctx,
                    code: None,
                    revision: (&package).into(),
                }
            })
        };
        updates.push(candidate.map_err(|e| io::Error::other(format!("{}: {e}", ctx.id)))?);
    }
    if updates.is_empty() {
        return Err(io::Error::other("No active staged packages"));
    }
    versions(plugins, &updates)?;
    Ok(Staged {
        epoch,
        resources: services.records.stage(indexes, &updates, plugins)?,
        updates,
        expected_revision,
    })
}

pub(super) fn apply(plugins: &[&Context], current: u64, staged: Staged) -> io::Result<u64> {
    let Staged {
        epoch,
        updates,
        resources,
        expected_revision,
    } = staged;
    if epoch != current {
        return Err(io::Error::other("World or catalog changed during staging"));
    }
    let services = &plugins
        .first()
        .ok_or_else(|| io::Error::other("No active packages"))?
        .services;
    // The session owns event delivery and has drained its tickets. An engine
    // transform still using the old generation must finish before publication.
    let _guard = services
        .code
        .try_write()
        .map_err(|_| io::Error::other("Transform in progress"))?;
    if expected_revision != services.revision.load(Ordering::Acquire)
        || updates.iter().any(|c| {
            !std::sync::Arc::ptr_eq(services, &c.ctx.services)
                || !c.ctx.active.load(Ordering::Acquire)
        })
    {
        return Err(io::Error::other("Stale package revision or session"));
    }
    let revision = expected_revision
        .checked_add(1)
        .ok_or_else(|| io::Error::other("Service revision exhausted"))?;
    let mut delivery = resources
        .as_ref()
        .map(|change| change.prepare(plugins))
        .transpose()?;
    let mut prepared = Vec::with_capacity(updates.len());
    for candidate in updates {
        let id = &candidate.ctx.id;
        prepared.push(
            candidate
                .prepare()
                .map_err(|e| io::Error::other(format!("{id}: {e}")))?,
        );
    }
    // All checks and allocations precede the first mutation.
    let mut records = resources
        .as_ref()
        .map(|change| services.records.lock(change))
        .transpose()?;
    for change in prepared {
        if let Some((mut slot, code)) = change.guest {
            *slot = Some(code);
        }
        let mut current = change.revision;
        *current = change.next;
        change.generation.store(change.number, Ordering::Release);
        super::inapi::retire_ui_readers(change.owner, change.number - 1);
        if let Some(publications) = change.publications {
            publications.commit();
        }
    }
    services.revision.store(revision, Ordering::Release);
    if let (Some(slot), Some(change)) = (&mut records, &resources) {
        **slot = Some(change.next.clone());
    }
    drop(records);
    drop(_guard);
    super::world_tasks::reloaded();
    if let Some(ref mut delivery) = delivery {
        delivery.commit(revision)?;
    }
    Ok(revision)
}
