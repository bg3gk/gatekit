//! Compare private artifacts with one explicitly selected Candlekeep revision.
use crate::frame_files::private;
use gatekit_candlekeep::{
    Store,
    research::{Fact, Observation, Operation, Origin, Review, Snapshot, Status, Target},
};
use std::{
    error::Error,
    path::{Path, PathBuf},
};

pub mod campaign;
pub mod frame;
pub mod marker;
mod modules;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub const MODULES: &str = "bg3.save.meta.module-short-desc";
pub const SESSION: &str = "bg3.save.private-session-correlation";
pub const DISCOVERY: &str = "bg3.ui.main-menu.stock-override.discovery-cycle";
pub const PAUSE_SAVES: &str = "bg3.ui.pause.selected-module.open-save-list";

const SUBJECTS: &[&str] = &[
    frame::FRAME,
    frame::OPEN_SAVES,
    frame::OPEN_CONTROLLER_OPTIONS,
    frame::OPEN_RESEARCH_PANEL,
    frame::INPUT_OPTION,
    frame::KEYBOARD_SELECTION,
    frame::KEYBOARD_SUPERSESSION,
    DISCOVERY,
    PAUSE_SAVES,
    MODULES,
    SESSION,
    campaign::ACTION,
    marker::PLAYER_MARKER_ACTION,
    marker::MARKER_OBSERVATION,
];

pub struct Reviews {
    root: PathBuf,
    catalog: Store,
    snapshot: Snapshot,
}

fn catalog<T>(value: gatekit_candlekeep::Result<T>) -> Result<T> {
    value.map_err(|err| err as Box<dyn Error>)
}

impl Reviews {
    pub fn open(profile: &Path) -> Result<Self> {
        Self::optional(profile)?.ok_or_else(|| "Missing profile research catalog".into())
    }

    pub fn optional(profile: &Path) -> Result<Option<Self>> {
        let root = gatekit_game::profile::resolve(profile)?;
        let folder = private(&root, "GateKit")?;
        let path = folder.join("research.sqlite");
        if !path.try_exists()? {
            return Ok(None);
        }
        for name in [
            "research.sqlite",
            "research.sqlite-wal",
            "research.sqlite-shm",
            "research.sqlite-journal",
        ] {
            if folder.join(name).try_exists()? {
                gatekit_game::validate_writable_file(&private(&folder, name)?)?;
            }
        }
        let db = catalog(Store::open_read_only(&path))?;
        let snapshot = catalog(db.research_snapshot(SUBJECTS))?;
        Ok(Some(Self {
            root,
            catalog: db,
            snapshot,
        }))
    }

    pub fn check_revision(&self) -> Result<()> {
        if !catalog(self.catalog.changes_since(self.snapshot.revision, 1))?.is_empty() {
            return Err("The observation catalog changed during review".into());
        }
        Ok(())
    }

    pub fn recorded(&self, subject: &str, key: &str) -> Result<bool> {
        self.check_revision()?;
        Ok(self.snapshot.observation(subject, key).is_some())
    }

    /// Require continuous review, the exact image, a full receipt and a trace
    /// belonging to the same sample. A private digest reference is insufficient.
    fn sample(
        &self,
        subject: &str,
        key: &str,
        renderer: &str,
        build: &str,
    ) -> Result<Option<(&Observation, &str)>> {
        self.check_revision()?;
        let Some(obs) = self.snapshot.verified_read(subject, key) else {
            return Ok(None);
        };
        let Some(target) = obs.target.as_ref() else {
            return Ok(None);
        };
        if target.renderer != renderer
            || target.executable != build
            || target.module != build
            || target.package
            || obs.origin != Origin::Observation
        {
            return Ok(None);
        }
        Ok(Some((obs, body(obs)?)))
    }

    pub fn session_receipt(&self, renderer: &str, build: &str, key: &str) -> Result<Option<&str>> {
        Ok(self
            .sample(SESSION, key, renderer, build)?
            .map(|(_, body)| body))
    }

    pub fn package_review(
        &self,
        subject: &str,
        operation: Operation,
        renderer: &str,
        build: &str,
        package: &str,
    ) -> Result<Option<Review<'_>>> {
        self.check_revision()?;
        let target = Target {
            renderer: renderer.into(),
            executable: build.into(),
            module: package.into(),
            package: true,
        };
        Ok(self.snapshot.current(subject, &target, operation))
    }
}

pub fn body(obs: &Observation) -> Result<&str> {
    let Some(receipt) = &obs.receipt else {
        return Err("Missing receipt".into());
    };
    if obs.trace.as_deref() != Some(&obs.key)
        || receipt.key != obs.key
        || obs.origin != Origin::Observation
    {
        return Err("Receipt and trace do not identify a direct observation".into());
    }
    receipt
        .body
        .as_deref()
        .ok_or_else(|| "Missing receipt body".into())
}
