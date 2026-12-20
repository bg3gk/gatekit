//! Immutable per-revision package data. This module runs on the storage
//! worker. A changed archive with the same metadata cannot inherit a record.
use super::{ENTRY_LIMIT, HEADER_LEN, Hash, Sections, invalid};
use crate::player::world::protocol::Slot;
use gatekit_session::saves::SaveRevision;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

const MAGIC: &[u8; 8] = b"GKREV\0\0\x01";
const DIRECTORY: &str = "Snapshots";
const LIMIT: usize = 16 << 20;
const HEADER: usize = 8 + 32 * 3;

// Even if all packages are disabled, a new save may need to carry
// unclaimed sections from an earlier revision in this profile.
pub(in crate::player) fn has_snapshots(state: &Path) -> bool {
    gatekit_session::checked(&state.join(DIRECTORY)).is_ok_and(|meta| meta.is_dir())
}

pub(super) struct Record {
    path: PathBuf,
    key: Hash,
    archive: Hash,
}

impl Record {
    pub fn select(state: &Path, slot: &Slot, revision: &SaveRevision) -> Self {
        Self::new(
            state,
            slot,
            &revision.campaign,
            &revision.game,
            revision.digest,
        )
    }

    fn new(state: &Path, slot: &Slot, campaign: &str, game: &str, archive: Hash) -> Self {
        let key = Sha256::new()
            .chain_update(MAGIC)
            .chain_update(campaign)
            .chain_update(game)
            .chain_update(slot.time.to_le_bytes())
            .chain_update(&slot.name)
            .finalize();
        let path = state.join(DIRECTORY).join(format!("{key:x}.bin"));
        Self {
            path,
            key: key.into(),
            archive,
        }
    }

    fn encode(&self, sections: &Sections) -> io::Result<Vec<u8>> {
        let mut data = Vec::from(*MAGIC);
        data.extend_from_slice(&self.key);
        data.extend_from_slice(&self.archive);
        data.resize(HEADER, 0);
        for (name, section) in sections {
            if name.is_empty()
                || name.len() > 256
                || section.is_empty()
                || section.len() > ENTRY_LIMIT + HEADER_LEN
                || data.len() + name.len() + section.len() + 8 > LIMIT
            {
                return Err(invalid("Unsupported snapshot size"));
            }
            for field in [name.as_bytes(), section.as_slice()] {
                data.extend_from_slice(&(field.len() as u32).to_le_bytes());
                data.extend_from_slice(field);
            }
        }
        let hash = Sha256::digest(&data[HEADER..]);
        data[HEADER - 32..HEADER].copy_from_slice(&hash);
        Ok(data)
    }

    fn decode(&self, data: &[u8]) -> io::Result<Sections> {
        fn field<'a>(bytes: &mut &'a [u8], max: usize) -> Option<&'a [u8]> {
            let n = u32::from_le_bytes(bytes.split_off(..4)?.try_into().ok()?) as usize;
            if n == 0 || n > max {
                return None;
            }
            bytes.split_off(..n)
        }
        let Some((head, mut rows)) = data.split_at_checked(HEADER) else {
            return Err(invalid("Truncated revision"));
        };
        if data.len() > LIMIT
            || head[..8] != MAGIC[..]
            || head[8..40] != self.key
            || head[40..72] != self.archive
            || head[72..] != Sha256::digest(rows)[..]
        {
            return Err(invalid("Foreign or corrupt snapshot"));
        }
        let mut sections = Sections::new();
        while !rows.is_empty() {
            let name = field(&mut rows, 256)
                .and_then(|b| std::str::from_utf8(b).ok())
                .ok_or_else(|| invalid("Invalid snapshot package"))?;
            let section = field(&mut rows, ENTRY_LIMIT + HEADER_LEN)
                .ok_or_else(|| invalid("Invalid snapshot section"))?;
            if sections.insert(name.to_owned(), section.to_vec()).is_some() {
                return Err(invalid("Duplicate snapshot package"));
            }
        }
        Ok(sections)
    }

    pub fn restore(&self) -> io::Result<Sections> {
        let _route = match gatekit_session::hold_route(self.path.parent().unwrap()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Sections::new()),
            route => route?,
        };
        let file = match File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.path)
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Sections::new()),
            result => result?,
        };
        gatekit_session::validate_private_handle(&file, &self.path)?;
        let mut data = Vec::new();
        file.take(LIMIT as u64 + 1).read_to_end(&mut data)?;
        self.decode(&data)
    }

    pub fn publish(
        &self,
        sections: &Sections,
        confirm: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let directory = self.path.parent().unwrap();
        // A never-used profile needs no empty revision files. Once a
        // namespace exists, publish even an explicit clear atomically.
        if sections.is_empty() && !directory.try_exists()? {
            return confirm();
        }
        gatekit_session::packages::directory(directory.parent().unwrap(), DIRECTORY)?;
        let data = self.encode(sections)?;
        // A duplicate notification must never replace a previous revision.
        gatekit_session::publication::publish_private(&self.path, None, &data, false, confirm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::storage::tests::Profile;
    use std::fs;

    #[test]
    fn archive_timestamp_slot_campaign_and_content_must_all_match() -> io::Result<()> {
        let home = Profile::new();
        let slot = Slot {
            name: "Slot Ω".into(),
            time: 25,
            keys: [1, 2],
        };
        let record = Record::new(&home.0, &slot, "campaign", "revision", [1; 32]);
        let sections = Sections::from([
            ("a/b".into(), vec![0, 123, 255]),
            ("other/name".into(), vec![4]),
        ]);
        assert!(record.restore()?.is_empty());
        record.publish(&Sections::new(), || Ok(()))?;
        assert!(!has_snapshots(&home.0));
        assert!(
            record
                .publish(&sections, || Err(invalid("Cancelled")))
                .is_err()
        );
        assert!(!record.path.try_exists()?);
        record.publish(&sections, || Ok(()))?;
        assert!(has_snapshots(&home.0));
        assert_eq!(record.restore()?, sections);
        assert!(record.publish(&Sections::new(), || Ok(())).is_err());
        assert_eq!(record.restore()?, sections);
        assert!(
            Record::new(&home.0, &slot, "campaign", "revision", [2; 32])
                .restore()
                .is_err()
        );
        for other in [
            Record::new(&home.0, &slot, "different", "revision", [1; 32]),
            Record::new(&home.0, &slot, "campaign", "other", [1; 32]),
            Record::new(
                &home.0,
                &Slot {
                    name: "Branch".into(),
                    ..slot.clone()
                },
                "campaign",
                "revision",
                [1; 32],
            ),
            Record::new(
                &home.0,
                &Slot {
                    time: 26,
                    ..slot.clone()
                },
                "campaign",
                "revision",
                [1; 32],
            ),
        ] {
            assert!(other.restore()?.is_empty());
        }
        let mut data = fs::read(&record.path)?;
        *data.last_mut().unwrap() ^= 1;
        fs::write(&record.path, &data)?;
        assert!(record.restore().is_err());
        fs::remove_file(record.path)?;
        fs::remove_dir(home.0.join(DIRECTORY))?;
        assert!(fs::read_dir(&home.0)?.next().is_none());
        Ok(())
    }
}
