//! Shared Storage queries for Manager and the CLI.
pub use gatekit_game::storage::{SAVE_WARNING, Scope, inspect, list, read, read_checked};
use serde_json::{Value, json};
use std::{io, path::Path};

// Even a menu launch can load a save later. Warn before starting BG3,
// without reading every archive or requiring a second confirmation.
pub(crate) fn launch(
    vanilla: bool,
    job: &crate::Job,
    start: impl FnOnce() -> io::Result<Value>,
) -> io::Result<Value> {
    if !vanilla {
        return start();
    }
    job.step(SAVE_WARNING)?;
    let mut receipt = start()?;
    receipt["warning"] = SAVE_WARNING.into();
    Ok(receipt)
}

#[test]
fn vanilla_warning_precedes_start_and_survives_in_the_receipt() -> io::Result<()> {
    let seen = std::cell::Cell::new(false);
    let cancelled = crate::Cancellation::default();
    let job = crate::Job {
        send: &|message| {
            assert_eq!(message, SAVE_WARNING);
            seen.set(true);
        },
        cancelled: &cancelled,
    };
    let receipt = launch(false, &job, || Ok(json!({})))?;
    assert!(!seen.get() && receipt.get("warning").is_none());
    let receipt = launch(true, &job, || {
        assert!(seen.get());
        Ok(json!({"pid":42}))
    })?;
    assert_eq!(receipt, json!({"pid":42, "warning":SAVE_WARNING}));
    cancelled.cancel();
    assert!(launch(true, &job, || panic!("Cancelled launch")).is_err());
    Ok(())
}

#[derive(clap::Args)]
pub struct Request {
    /// Profile, campaign or save.
    #[arg(value_parser=["profile","campaign","save"])]
    scope: String,
    /// Exact slot used to select the campaign or revision.
    #[arg(long)]
    slot: Option<String>,
    /// Select a package record and return its bytes as lowercase hex.
    #[arg(long, requires = "key")]
    owner: Option<String>,
    #[arg(long, requires = "owner")]
    key: Option<String>,
}

impl Request {
    pub(crate) fn execute(self, root: &Path) -> io::Result<Value> {
        let scope = match self.scope.as_str() {
            "profile" => Scope::Profile,
            "campaign" => Scope::Campaign,
            "save" => Scope::Save,
            _ => return Err(io::Error::other("Invalid storage scope")),
        };
        if let (Some(owner), Some(key)) = (self.owner, self.key) {
            let bytes = read(root, scope, self.slot.as_deref(), &owner, &key)?;
            use std::fmt::Write;
            let mut hex = String::with_capacity(bytes.len() * 2);
            for b in bytes {
                write!(hex, "{b:02x}").unwrap();
            }
            Ok(json!({"scope":self.scope,"slot":self.slot,"owner":owner,"key":key,"hex":hex}))
        } else {
            list(root, scope, self.slot.as_deref())
        }
    }
}
#[derive(clap::Args)]
pub struct Restore {
    slot: String,
    /// Restore to a new profile, copying installed mods and just this save.
    #[arg(long)]
    new: Option<String>,
    /// Keep a separate copy of the source slot inside the selected profile.
    #[arg(long)]
    backup: bool,
    /// Publish the compatible subset. Without this flag, only preview.
    #[arg(long)]
    apply: bool,
    /// Reject changes to the archive after preview.
    #[arg(long, requires = "apply")]
    revision: Option<String>,
}

impl Restore {
    pub(crate) fn execute(self, root: &Path, job: &crate::Job) -> io::Result<Value> {
        use gatekit_game::{content, profiles, storage::restore};
        let mut preview = if self.apply {
            restore::prepare(root, &self.slot)?
        } else {
            restore::preview(root, &self.slot)?
        };
        let expected = preview["sha256"]
            .as_str()
            .ok_or_else(|| io::Error::other("Snapshot digest missing"))?
            .to_owned();
        if self.revision.is_some_and(|r| r != expected) {
            return Err(io::Error::other("Save changed since preview"));
        }
        let target = if let Some(new) = &self.new {
            let path = profiles::named(new)?;
            if path.try_exists()? {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Choose an unused profile name",
                ));
            }
            path
        } else {
            root.to_owned()
        };
        preview["target"] = json!(target);
        preview["backup_requested"] = json!(self.backup);
        if !self.apply {
            return Ok(preview);
        }
        let step = |message: &str| job.step(message);
        let backup = if self.backup {
            let path = root
                .join("GateKit/Backups")
                .join(gatekit_session::publication::unique()?);
            let report = content::export(root, &self.slot, &path, &step)?;
            let archive = gatekit_session::saves::archive_path(&path.join(&self.slot))?;
            let hash = gatekit_session::saves::archive_digest(&mut gatekit_session::pin(
                &archive, false,
            )?)?;
            if format!("{hash:x}") != expected {
                return Err(io::Error::other("Backup differs from preview"));
            }
            report["path"].clone()
        } else {
            Value::Null
        };
        if self.new.is_some() {
            let destination = crate::catalog::duplicate(
                &root.to_string_lossy(),
                &target.to_string_lossy(),
                false,
                true,
                false,
                false,
                job,
            )?;
            let path = Path::new(
                destination["root"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("Missing destination profile"))?,
            );
            if path != profiles::resolve_workspace(&target)? {
                return Err(io::Error::other("New profile destination changed"));
            }
            restore::copy(root, &self.slot, &target, &expected, &step)?;
        }
        job.step("Restoring compatible content")?;
        let mut applied = restore::apply(&target, &self.slot, &expected)?;
        applied["backup"] = backup;
        Ok(applied)
    }
}
