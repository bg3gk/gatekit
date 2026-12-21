//! GKSV payload of the GateKit region in Globals.lsf. The caller owns
//! transaction, world identity and schema-specific payload validation.
use crate::{cbor, id, invalid};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[cfg(test)]
mod tests;

pub use gatekit_sdk::STORAGE_SECTION_LIMIT as SECTION_LIMIT;
pub const RECORDS_LIMIT: usize = 16 << 20;
pub const METADATA_LIMIT: usize = 16 << 20;
const HEADER: usize = 28;
const FRAME_HEADER: usize = 12;
const TRAILER: usize = 32;
pub const ENVELOPE_LIMIT: usize = HEADER + METADATA_LIMIT + RECORDS_LIMIT + TRAILER;

/// None means no authoritative observation. An observed empty queue is Some(vec![]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub build: String,
    pub image_sha256: String,
    pub renderer: String,
    pub modules: Option<Vec<Module>>,
    pub packages: Option<Vec<Package>>,
    /// Active interleaving at launch. In particular, an override PAK may
    /// have no UUID and cannot be reconstructed from BG3's module list.
    pub physical: Option<Vec<Physical>>,
    pub decisions: Vec<Decision>,
    pub outcomes: Vec<Outcome>,
    /// Latest live delivery for each changed schema. Initial composition
    /// alone supplies no evidence of consumer adoption.
    pub reloads: BTreeMap<String, Adoption>,
}

/// Source identities only. No local paths, executable instructions or
/// derived launch artifacts belong in a portable save.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Physical {
    Package {
        id: String,
        archive_sha256: Option<String>,
    },
    Module {
        uuid: String,
        sha256: String,
    },
    Import {
        sha256: String,
    },
    External {
        sha256: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Adoption {
    Acknowledged,
    Unknown,
}

/// Composition evidence, independent of player overrides. Keep locators and
/// digests instead of copying entire Stats definitions into each save.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub record: crate::resources::Key,
    pub sources: Vec<Source>,
    pub result_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub package: String,
    pub build: String,
    pub ordinal: u64,
}

pub fn outcomes(resolved: &crate::resources::Resolution) -> io::Result<Vec<Outcome>> {
    resolved
        .records
        .iter()
        .filter(|(_, record)| record.history.len() > 1)
        .map(|(key, record)| {
            let sources = record
                .history
                .iter()
                .map(|source| Source {
                    package: source.package.clone(),
                    build: source.build.clone(),
                    ordinal: source.operation.ordinal,
                })
                .collect();
            let result_sha256 = record
                .value
                .as_ref()
                .map(cbor::encode)
                .transpose()?
                .map(|bytes| format!("{:x}", Sha256::digest(bytes)));
            Ok(Outcome {
                record: key.clone(),
                sources,
                result_sha256,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub uuid: String,
    /// BG3 Version64 in unsigned decimal, like the archive module table.
    pub version: String,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub id: String,
    pub activation: Activation,
    pub version: String,
    pub variant: String,
    pub sha256: String,
    pub options: BTreeMap<String, String>,
    pub schemas: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Activation {
    Unconfirmed,
    Active,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub choice: crate::resources::Decision,
    pub result: String,
}

fn digest(text: &str) -> io::Result<()> {
    if text.len() != 64 || !text.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')) {
        return Err(invalid("Invalid GKSV SHA-256"));
    }
    Ok(())
}

fn required(fields: &[&str]) -> io::Result<()> {
    if fields
        .iter()
        .any(|s| s.trim().is_empty() || s.chars().any(char::is_control))
    {
        return Err(invalid("Invalid GKSV identity"));
    }
    Ok(())
}

fn validate_modules(modules: Option<&[Module]>) -> io::Result<()> {
    let mut uuids = BTreeSet::new();
    for module in modules.into_iter().flatten() {
        if !crate::changes::valid_uuid(&module.uuid)
            || !module.version.bytes().all(|b| b.is_ascii_digit())
            || module.version.parse::<u64>().is_err()
        {
            return Err(invalid("Invalid native module UUID or Version64"));
        }
        if !uuids.insert(module.uuid.to_ascii_lowercase()) {
            return Err(invalid("Duplicate GKSV module"));
        }
        if let Some(hash) = &module.sha256 {
            digest(hash)?;
        }
    }
    Ok(())
}

impl Snapshot {
    fn validate(&self) -> io::Result<()> {
        required(&[&self.build, &self.renderer])?;
        digest(&self.image_sha256)?;
        validate_modules(self.modules.as_deref())?;
        let mut identities = BTreeSet::new();
        for source in self.physical.iter().flatten() {
            match source {
                Physical::Package {
                    id: package,
                    archive_sha256,
                } => {
                    id(package)?;
                    if let Some(sha256) = archive_sha256 {
                        digest(sha256)?;
                    }
                    if !identities.insert(("package", package.clone())) {
                        return Err(invalid("Repeated physical package"));
                    }
                }
                Physical::Module { uuid, sha256 } => {
                    if !crate::changes::valid_uuid(uuid)
                        || !identities.insert(("module", uuid.to_ascii_lowercase()))
                    {
                        return Err(invalid("Invalid or repeated physical module"));
                    }
                    digest(sha256)?;
                }
                Physical::Import { sha256 } | Physical::External { sha256 } => digest(sha256)?,
            }
        }
        for schema in self.reloads.keys() {
            required(&[schema])?;
        }
        let mut records = BTreeSet::new();
        for outcome in &self.outcomes {
            required(&[&outcome.record.schema, &outcome.record.id])?;
            if outcome.sources.len() < 2 || !records.insert(&outcome.record) {
                return Err(invalid("Invalid GKSV composition history"));
            }
            for source in &outcome.sources {
                required(&[&source.package])?;
                digest(&source.build)?;
            }
            if let Some(hash) = &outcome.result_sha256 {
                digest(hash)?;
            }
        }
        let mut packages = BTreeSet::new();
        for package in self.packages.iter().flatten() {
            id(&package.id)?;
            if !packages.insert(&package.id) {
                return Err(invalid("Duplicate GKSV package"));
            }
            required(&[&package.version, &package.variant])?;
            digest(&package.sha256)?;
            for (schema, hash) in &package.schemas {
                required(&[schema])?;
                digest(hash)?;
            }
        }
        for decision in &self.decisions {
            let choice = &decision.choice;
            required(&[&choice.record.schema, &choice.record.id])?;
            digest(&choice.participants)?;
            digest(&choice.selected)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Internal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub owner: String,
    pub key: String,
    pub visibility: Visibility,
    pub schema_id: String,
    pub schema_digest: String,
    pub encoding: String,
}

impl Record {
    fn validate(&self) -> io::Result<()> {
        id(&self.owner)?;
        required(&[&self.key, &self.schema_id, &self.encoding])?;
        digest(&self.schema_digest)
    }
}

#[derive(Serialize, Deserialize)]
struct Metadata {
    #[serde(flatten)]
    record: Record,
    length: usize,
    sha256: String,
}

/// Keep metadata extensions, encoding and payload together. Reading a frame
/// does not imply that its owner or its schema is installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    record: Record,
    raw: std::sync::Arc<[u8]>,
    body: usize,
}

fn within(length: usize, budget: usize) -> io::Result<()> {
    if length > budget {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GKSV size limit exceeded",
        ));
    }
    Ok(())
}

fn take<'a>(src: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    src.split_off(..n)
        .ok_or_else(|| invalid("Truncated GKSV data"))
}

fn size(src: &mut &[u8]) -> io::Result<usize> {
    usize::try_from(u64::from_le_bytes(take(src, 8)?.try_into().unwrap()))
        .map_err(|_| invalid("GKSV size overflow"))
}

fn count(src: &mut &[u8]) -> io::Result<usize> {
    Ok(u32::from_le_bytes(take(src, 4)?.try_into().unwrap()) as usize)
}

impl Frame {
    pub fn new(record: Record, bytes: &[u8]) -> io::Result<Self> {
        within(bytes.len(), SECTION_LIMIT)?;
        record.validate()?;
        let metadata = Metadata {
            record,
            length: bytes.len(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
        };
        let encoded = cbor::encode(&metadata)?;
        within(encoded.len(), METADATA_LIMIT)?;
        let body = FRAME_HEADER + encoded.len();
        let total = body + bytes.len();
        let mut raw = Vec::with_capacity(total);
        raw.extend((total as u64).to_le_bytes());
        raw.extend((encoded.len() as u32).to_le_bytes());
        raw.extend(encoded);
        raw.extend(bytes);
        Ok(Self {
            record: metadata.record,
            raw: raw.into(),
            body,
        })
    }

    pub fn decode(raw: &[u8]) -> io::Result<Self> {
        let mut src = raw;
        if size(&mut src)? != raw.len() {
            return Err(invalid("Invalid GKSV frame length"));
        }
        let len = count(&mut src)?;
        within(len, METADATA_LIMIT)?;
        let metadata = take(&mut src, len)?;
        within(src.len(), SECTION_LIMIT)?;
        let meta: Metadata = cbor::decode(metadata)?;
        meta.record.validate()?;
        if meta.length != src.len() || meta.sha256 != format!("{:x}", Sha256::digest(src)) {
            return Err(invalid("GKSV payload mismatch"));
        }
        Ok(Self {
            record: meta.record,
            raw: raw.into(),
            body: FRAME_HEADER + len,
        })
    }

    pub fn metadata(&self) -> &Record {
        &self.record
    }
    pub fn bytes(&self) -> &[u8] {
        &self.raw[self.body..]
    }
    pub fn encoded(&self) -> &[u8] {
        &self.raw
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub snapshot: Snapshot,
    pub frames: Vec<Frame>,
}

/// Prevalidated records and deterministic snapshot bytes awaiting the
/// current transaction's native module table. Frames keep their shared
/// backing until final assembly.
pub struct Staged {
    snapshot: Vec<u8>,
    position: usize,
    frames: Vec<Frame>,
    metadata: usize,
    frame_size: usize,
}

impl Staged {
    /// Assemble one contiguous payload. Copy each immutable frame once and
    /// hash only the final envelope. A missing observation remains null.
    pub fn finish(&self, modules: Option<Vec<Module>>) -> io::Result<Vec<u8>> {
        validate_modules(modules.as_deref())?;
        let encoded = cbor::encode(&modules)?;
        within(self.metadata - 1 + encoded.len(), METADATA_LIMIT)?;
        let (before, after) = self.snapshot.split_at(self.position);
        Ok(seal(
            &[before, &encoded, &after[1..]],
            &self.frames,
            self.frame_size,
        ))
    }
}

fn seal(parts: &[&[u8]], frames: &[Frame], frame_size: usize) -> Vec<u8> {
    let length = parts.iter().map(|s| s.len()).sum::<usize>();
    let total = HEADER + length + frame_size + TRAILER;
    let mut raw = Vec::with_capacity(total);
    raw.extend(b"GKSV\0\0\0\0");
    raw.extend((total as u64).to_le_bytes());
    raw.extend((length as u64).to_le_bytes());
    raw.extend((frames.len() as u32).to_le_bytes());
    for part in parts {
        raw.extend_from_slice(part);
    }
    for frame in frames {
        raw.extend_from_slice(frame.encoded());
    }
    raw.extend(Sha256::digest(&raw));
    raw
}

impl Envelope {
    /// Only the authenticated owner can change its records. A changed
    /// declaration cannot implicitly replace an opaque frame.
    pub fn edit(&mut self, caller: &str, record: Record, value: Option<&[u8]>) -> io::Result<()> {
        self.snapshot.validate()?;
        edit_frames(
            &mut self.frames,
            caller,
            record,
            value,
            cbor::encode(&self.snapshot)?.len(),
        )
    }

    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let snapshot = cbor::encode(&self.snapshot)?;
        self.snapshot.validate()?;
        let frame_size = validate_frames(snapshot.len(), &self.frames)? - snapshot.len();
        Ok(seal(&[&snapshot], &self.frames, frame_size))
    }

    pub fn stage(self) -> io::Result<Staged> {
        self.snapshot.validate()?;
        let snapshot = cbor::encode(&self.snapshot)?;
        let position = cbor::placeholder(&snapshot, "modules")?;
        let frame_size = validate_frames(snapshot.len(), &self.frames)? - snapshot.len();
        let metadata = snapshot.len() + self.frames.iter().map(|f| f.body).sum::<usize>();
        Ok(Staged {
            snapshot,
            position,
            frames: self.frames,
            metadata,
            frame_size,
        })
    }

    /// Absence is represented by a missing region. Empty input is corrupt.
    pub fn decode(raw: &[u8]) -> io::Result<Self> {
        within(raw.len(), ENVELOPE_LIMIT)?;
        if raw.len() < HEADER + TRAILER {
            return Err(invalid("Truncated GKSV envelope"));
        }
        let (mut src, checksum) = raw.split_at(raw.len() - TRAILER);
        if &Sha256::digest(src)[..] != checksum {
            return Err(invalid("GKSV checksum mismatch"));
        }
        if take(&mut src, 8)? != b"GKSV\0\0\0\0" {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Unsupported GKSV envelope",
            ));
        }
        if size(&mut src)? != raw.len() {
            return Err(invalid("Invalid GKSV total length"));
        }
        let len = size(&mut src)?;
        within(len, METADATA_LIMIT)?;
        let n = count(&mut src)?;
        let snapshot = cbor::decode(take(&mut src, len)?)?;
        let mut frames = Vec::new();
        for _ in 0..n {
            let mut prefix = src;
            let length = size(&mut prefix)?;
            frames.push(Frame::decode(take(&mut src, length)?)?);
        }
        if !src.is_empty() {
            return Err(invalid("Trailing GKSV frame bytes"));
        }
        let envelope = Self { snapshot, frames };
        envelope.snapshot.validate()?;
        validate_frames(len, &envelope.frames)?;
        Ok(envelope)
    }
}

pub fn edit_records(
    frames: &mut Vec<Frame>,
    caller: &str,
    record: Record,
    value: Option<&[u8]>,
) -> io::Result<()> {
    edit_frames(frames, caller, record, value, 0)
}

fn edit_frames(
    frames: &mut Vec<Frame>,
    caller: &str,
    record: Record,
    value: Option<&[u8]>,
    snapshot_bytes: usize,
) -> io::Result<()> {
    if caller != record.owner {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Storage owner mismatch",
        ));
    }
    record.validate()?;
    let index = frames
        .iter()
        .position(|f| f.record.owner == record.owner && f.record.key == record.key);
    if let Some(i) = index {
        if frames[i].record != record {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Storage declaration mismatch",
            ));
        }
        if value == Some(frames[i].bytes()) {
            return Ok(());
        }
    }
    let Some(bytes) = value else {
        if let Some(i) = index {
            frames.remove(i);
        }
        return Ok(());
    };
    let replacement = Frame::new(record, bytes)?;
    let unchanged = frames
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (Some(i) != index).then_some(f));
    validate_frames(snapshot_bytes, unchanged.chain([&replacement]))?;
    match index {
        Some(i) => frames[i] = replacement,
        None => frames.push(replacement),
    }
    Ok(())
}

fn validate_frames<'a>(
    snapshot_bytes: usize,
    frames: impl IntoIterator<Item = &'a Frame>,
) -> io::Result<usize> {
    let mut pairs = BTreeSet::new();
    let mut payload = 0;
    let mut metadata = snapshot_bytes;
    within(metadata, METADATA_LIMIT)?;
    for frame in frames {
        if !pairs.insert((&frame.record.owner, &frame.record.key)) {
            return Err(invalid("Repeated GKSV owner/key"));
        }
        payload += frame.bytes().len();
        metadata += frame.body;
        within(payload, RECORDS_LIMIT)?;
        within(metadata, METADATA_LIMIT)?;
    }
    Ok(metadata + payload)
}

/// Private profile files bind the whole sequence to its scope. Save data
/// is never read from these files.
pub fn encode_personal(scope: &str, frames: &[Frame]) -> io::Result<Vec<u8>> {
    let length = validate_frames(0, frames)?;
    let mut raw = Vec::with_capacity(length + 32);
    for f in frames {
        raw.extend(f.encoded());
    }
    raw.extend(
        Sha256::new()
            .chain_update(scope)
            .chain_update(&raw)
            .finalize(),
    );
    Ok(raw)
}

pub fn decode_personal(scope: &str, raw: &[u8]) -> io::Result<Vec<Frame>> {
    within(raw.len(), RECORDS_LIMIT + METADATA_LIMIT + 32)?;
    let (mut body, trailer) = raw.split_at_checked(raw.len().saturating_sub(32)).unwrap();
    if &Sha256::new()
        .chain_update(scope)
        .chain_update(body)
        .finalize()[..]
        != trailer
    {
        return Err(invalid("Invalid personal storage digest"));
    }
    let mut frames = Vec::new();
    while !body.is_empty() {
        let mut head = body;
        let length = size(&mut head)?;
        frames.push(Frame::decode(take(&mut body, length)?)?);
    }
    validate_frames(0, &frames)?;
    Ok(frames)
}
