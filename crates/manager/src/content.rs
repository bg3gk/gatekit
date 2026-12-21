//! Commands share the same profile-scoped operations as the desktop.
use clap::Subcommand;
use gatekit_game::content;
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Mods {
    /// List PAKs, loose bundles, selected modules, conflicts and missing dependencies.
    List,
    /// Hash deployed PAKs and show the actual order in each player's settings.
    Deployed,
    /// Import a PAK, a ZIP or a folder rooted at Mods, Data or bin.
    Install { path: PathBuf },
    /// Select a module UUID or a whole local bundle.
    Enable {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    Disable {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Remove the entire imported bundle containing each selected module.
    Remove {
        #[arg(required = true)]
        ids: Vec<String>,
        #[arg(long)]
        confirm: bool,
    },
}
impl Mods {
    pub(crate) fn execute(self, root: &Path, job: &crate::Job) -> io::Result<Value> {
        job.step("Reading BG3 mods")?;
        match self {
            Self::List => content::list_mods_observed(root, &|s| job.step(s)),
            Self::Deployed => gatekit_game::mods::deployed(root),
            Self::Install { path } => content::install(root, &path, &|s| job.step(s)),
            Self::Enable { ids } => content::toggle(root, &ids, true),
            Self::Disable { ids } => content::toggle(root, &ids, false),
            Self::Remove { ids, confirm } => content::remove(root, &ids, confirm, &|s| job.step(s)),
        }
    }
}

#[derive(Subcommand)]
pub enum Saves {
    /// Compare a saved activation, module list, world, Story and observed references.
    Inspect { slot: String },
    /// List owner records or read a single record without running package code.
    Storage(crate::storage::Request),
    /// Preview or restore the saved configuration in this profile or a new one.
    Restore(crate::storage::Restore),
    /// List retained revisions or import one to a separate recovery slot.
    Recover {
        #[arg(long)]
        revision: Option<String>,
    },
    /// Read the newest dated slot without scanning mod archives.
    Latest,
    /// Show campaigns and save slots, most recent first.
    List,
    /// Read the exact module list and archive SHA-256 of one stopped profile's slot.
    Modules { slot: String },
    /// Decode a preview to the profile cache or a new PNG.
    Preview {
        slot: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Copy a slot directory or its LSV into this profile.
    Import { path: PathBuf },
    /// Copy the slot and associated files to a new subdirectory of the output folder.
    Export {
        slot: String,
        #[arg(long)]
        output: PathBuf,
    },
    Copy {
        slot: String,
        #[arg(long)]
        to: String,
    },
    /// Open the save directory or a slot in Explorer.
    Open { slot: Option<String> },
    /// Preview the exact selection. Repeat with its token to permanently delete it.
    Delete {
        slots: Vec<String>,
        #[arg(long)]
        campaign: Option<String>,
        #[arg(long)]
        confirm: Option<String>,
    },
}
impl Saves {
    pub(crate) fn execute(self, root: &Path, job: &crate::Job) -> io::Result<Value> {
        job.step("Reading save slots")?;
        match self {
            Self::List => content::list_saves(root, &|s| job.step(s)),
            Self::Inspect { slot } => crate::storage::inspect(root, &slot),
            Self::Storage(request) => request.execute(root),
            Self::Restore(request) => request.execute(root, job),
            Self::Recover { revision } => {
                gatekit_game::storage::recover(root, revision.as_deref(), &|s| job.step(s))
            }
            Self::Modules { slot } => gatekit_game::mods::save_modules(root, &slot),
            Self::Latest => content::latest_save(root, &|s| job.step(s)),
            Self::Preview { slot, output } => content::preview(root, &slot, output.as_deref()),
            Self::Import { path } => content::import(root, &path, &|s| job.step(s)),
            Self::Export { slot, output } => {
                content::export(root, &slot, &output, &|s| job.step(s))
            }
            Self::Copy { slot, to } => {
                content::copy(root, &slot, &crate::catalog::resolve(&to)?, &|s| {
                    job.step(s)
                })
            }
            Self::Open { slot } => content::open(root, slot.as_deref()),
            Self::Delete {
                slots,
                campaign,
                confirm,
            } => content::delete(
                root,
                &slots,
                campaign.as_deref(),
                confirm.as_deref(),
                &|s| job.step(s),
            ),
        }
    }
}
