//! Inspect personal records, restore configuration and recover BG3 saves.
mod inspect;
pub mod restore;
use crate::{fail, mods, profiles};
use gatekit_packages::{
    archive::Archive,
    lsf,
    storage::{ENVELOPE_LIMIT, Envelope, Frame, decode_personal},
};
use gatekit_session::{hold_route, pin, saves, validate_private_handle};
pub use inspect::inspect;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Seek},
    path::Path,
};

pub const SAVE_WARNING: &str =
    "Saving without Host may discard GateKit records. Back up the save before continuing.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Profile,
    Campaign,
    Save,
}

/// Retained copies are never restored over a live slot. Import them under
/// the digest-based recovery folder name and keep the verified original.
pub fn recover(
    root: &Path,
    digest: Option<&str>,
    step: crate::content::Step<'_>,
) -> io::Result<Value> {
    let access = profiles::Access::lock(root)?;
    crate::profile::verify(&access.root)?;
    let state = access.view.as_ref().map(|view| view.join("GateKit/Player"));
    let Some(digest) = digest else {
        let retained = state
            .as_deref()
            .map(saves::previous)
            .transpose()?
            .unwrap_or_default();
        return Ok(json!({"retained":retained}));
    };
    let state = state.ok_or_else(|| fail("No previous revision in this profile"))?;
    recover_copy(&access, &state, digest, step)
}

pub(crate) fn recover_copy(
    access: &profiles::Access,
    state: &Path,
    digest: &str,
    step: crate::content::Step<'_>,
) -> io::Result<Value> {
    let archive = saves::recovery(state, digest)?;
    let dir = archive.parent().unwrap();
    let _hold = hold_route(dir)?;
    if std::fs::read_dir(dir)?.count() != 1 {
        return Err(fail("Unexpected files in recovery directory"));
    }
    let mut file = pin(&archive, false)?;
    validate_private_handle(&file, &archive)?;
    if format!("{:x}", saves::archive_digest(&mut file)?) != digest {
        return Err(fail("Recovery archive changed"));
    }
    let report = profiles::import_into(&access.player, None, Some(&archive), step)?;
    Ok(json!({"slot":dir.file_name().unwrap().to_string_lossy(),"sha256":digest,"import":report}))
}

fn archive<T>(
    player: &Path,
    slot: &str,
    read: impl FnOnce(&mut Archive, &[lsf::Node], String) -> io::Result<T>,
) -> io::Result<T> {
    let folder = saves::SaveSource::new(player)?.slot(slot)?;
    let _route = hold_route(&folder)?;
    let path = saves::archive_path(&folder)?;
    let mut file = pin(&path, false)?;
    validate_private_handle(&file, &path)?;
    let digest = format!("{:x}", saves::archive_digest(&mut file)?);
    file.rewind()?;
    let mut archive = Archive::from_file(file.try_clone()?)?;
    let nodes = lsf::decode(&archive.read_bounded("meta.lsf", 16 << 20)?)?;
    let result = read(&mut archive, &nodes, digest)?;
    validate_private_handle(&file, &path)?;
    if saves::archive_path(&folder)? != path {
        return Err(fail("Slot changed during inspection"));
    }
    Ok(result)
}

fn local(root: &Path, scope: &str) -> io::Result<Option<Vec<Frame>>> {
    let Some(view) = profiles::existing_view(root)? else {
        return Ok(None);
    };
    let state = view.join("GateKit/Player");
    let _hold = hold_route(&state)?;
    let path = state.join(format!("Storage-{scope}.bin"));
    let file = match pin(&path, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    validate_private_handle(&file, &path)?;
    if file.metadata()?.len() > ENVELOPE_LIMIT as u64 {
        return Err(fail("Personal records exceed limit"));
    }
    let mut bytes = Vec::new();
    file.take(ENVELOPE_LIMIT as u64).read_to_end(&mut bytes)?;
    decode_personal(scope, &bytes).map(Some)
}

struct Context {
    revision: Option<String>,
    campaign: Option<String>,
    records: Option<Vec<Frame>>,
}

fn open(root: &Path, scope: Scope, slot: Option<&str>) -> io::Result<Context> {
    mods::inspect(root, |root, player| {
        if scope == Scope::Profile {
            if slot.is_some() {
                return Err(fail("Profile storage has no save slot"));
            }
            return Ok(Context {
                revision: None,
                campaign: None,
                records: local(root, "profile")?,
            });
        }
        archive(
            player,
            slot.ok_or_else(|| fail("Select a save slot"))?,
            |source, nodes, hash| {
                let campaign = saves::campaign(saves::metadata(nodes)?);
                let records = if scope == Scope::Save {
                    envelope(&source.read_bounded("Globals.lsf", 64 << 20)?)?.map(|e| e.frames)
                } else {
                    local(
                        root,
                        campaign
                            .as_deref()
                            .ok_or_else(|| fail("GameSessionID unavailable"))?,
                    )?
                };
                Ok(Context {
                    campaign,
                    revision: Some(hash),
                    records,
                })
            },
        )
    })
}

fn envelope(globals: &[u8]) -> io::Result<Option<Envelope>> {
    lsf::gatekit_payload(globals)?
        .as_deref()
        .map(Envelope::decode)
        .transpose()
}

fn metadata(frames: &[Frame]) -> io::Result<Vec<Value>> {
    frames
        .iter()
        .map(|frame| {
            let mut record = serde_json::to_value(frame.metadata())?;
            record["length"] = json!(frame.bytes().len());
            record["sha256"] = json!(format!("{:x}", Sha256::digest(frame.bytes())));
            Ok(record)
        })
        .collect()
}

pub fn list(root: &Path, scope: Scope, slot: Option<&str>) -> io::Result<Value> {
    let context = open(root, scope, slot)?;
    Ok(
        json!({"scope":scope,"slot":slot,"revision":context.revision,"campaign":context.campaign,
        "present":context.records.is_some(),"records":metadata(context.records.as_deref().unwrap_or_default())?}),
    )
}

pub fn read(
    root: &Path,
    scope: Scope,
    slot: Option<&str>,
    owner: &str,
    key: &str,
) -> io::Result<Vec<u8>> {
    gatekit_packages::id(owner)?;
    let context = open(root, scope, slot)?;
    let frame = context
        .records
        .iter()
        .flatten()
        .find(|f| f.metadata().owner == owner && f.metadata().key == key)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No matching storage record"))?;
    Ok(frame.bytes().to_vec())
}
pub fn read_checked(
    root: &Path,
    scope: Scope,
    slot: Option<&str>,
    owner: &str,
    key: &str,
    sha256: &str,
) -> io::Result<Vec<u8>> {
    let value = read(root, scope, slot, owner, key)?;
    if format!("{:x}", Sha256::digest(&value)) != sha256 {
        return Err(fail("Storage record changed during inspection"));
    }
    Ok(value)
}
