//! Remember a digest only while the pinned file still has the same NTFS
//! identity, journal generation, update sequence number and change time.
use crate::{fail, player, profile_shot::pin, validate_private_handle};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    mem::offset_of,
    os::windows::io::{AsRawHandle, FromRawHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Storage::FileSystem::*,
    System::{IO::DeviceIoControl, Ioctl::*},
};

const CATALOG: &str = gatekit_session::STOCK_DATA;

#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Version {
    volume: u64,
    file: [u8; 16],
    journal: u64,
    usn: i64,
    changed: i64,
    digest: String,
}

pub(crate) fn version(file: &File, digest: &str) -> io::Result<Version> {
    let mut id = FILE_ID_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    let mut name = [0u16; 512];
    let handle = file.as_raw_handle();
    let mut output = [0u64; 512];
    let mut used = 0;
    // Resolve the local drive from the open file. Never use a caller-supplied volume.
    // All queries are synchronous. The record may have a variable-length tail.
    unsafe {
        if GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut id).cast(),
            size_of_val(&id) as u32,
        ) == 0
            || GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&raw mut basic).cast(),
                size_of_val(&basic) as u32,
            ) == 0
            || DeviceIoControl(
                handle,
                FSCTL_READ_FILE_USN_DATA,
                null(),
                0,
                output.as_mut_ptr().cast(),
                size_of_val(&output) as u32,
                &mut used,
                null_mut(),
            ) == 0
        {
            return Err(io::Error::other(format!(
                "USN record: {}",
                io::Error::last_os_error()
            )));
        }
        if used < offset_of!(USN_RECORD_V2, FileName) as u32 {
            return Err(fail("Short USN record"));
        }
        let record = output.as_ptr().cast::<USN_RECORD_V2>().read();
        if record.RecordLength > used {
            return Err(fail("Truncated USN record"));
        }
        let usn = match record.MajorVersion {
            2 => record.Usn,
            3 if used >= offset_of!(USN_RECORD_V3, FileName) as u32 => {
                output.as_ptr().cast::<USN_RECORD_V3>().read().Usn
            }
            _ => return Err(fail("Unsupported USN record")),
        };
        if usn <= 0 {
            return Err(fail("No change number"));
        }
        let n = GetFinalPathNameByHandleW(
            handle,
            name.as_mut_ptr(),
            name.len() as u32,
            VOLUME_NAME_DOS,
        ) as usize;
        let full = String::from_utf16(name.get(..n).ok_or_else(|| fail("Path too long"))?)
            .map_err(io::Error::other)?;
        let prefix = full
            .strip_prefix(r"\\?\")
            .and_then(|p| p.get(..2))
            .filter(|p| p.ends_with(':') && p.as_bytes()[0].is_ascii_alphabetic())
            .ok_or_else(|| fail("Expected local drive"))?;
        let volume: Vec<u16> = format!(r"{prefix}\").encode_utf16().chain([0]).collect();
        let volume = CreateFileW(
            volume.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        );
        if volume == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let volume = File::from_raw_handle(volume);
        let mut journal = USN_JOURNAL_DATA_V2::default();
        if DeviceIoControl(
            volume.as_raw_handle(),
            FSCTL_QUERY_USN_JOURNAL,
            null(),
            0,
            (&raw mut journal).cast(),
            size_of_val(&journal) as u32,
            &mut used,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::other(format!(
                "Volume query: {}",
                io::Error::last_os_error()
            )));
        }
        if used < size_of::<USN_JOURNAL_DATA_V0>() as u32
            || journal.UsnJournalID == 0
            || usn < journal.LowestValidUsn
            || usn >= journal.NextUsn
        {
            return Err(fail("Inactive change journal"));
        }
        Ok(Version {
            volume: id.VolumeSerialNumber,
            file: id.FileId.Identifier,
            journal: journal.UsnJournalID,
            usn,
            changed: basic.ChangeTime,
            digest: digest.into(),
        })
    }
}

#[derive(Default)]
pub(crate) struct Cache {
    path: PathBuf,
    previous: BTreeMap<String, Version>,
    next: BTreeMap<String, Version>,
}

impl Cache {
    pub fn open(root: &Path) -> io::Result<Self> {
        let dir = player::directory(&root.join("GateKit"), "Cache")?;
        Self::load(&dir)
    }

    fn load(dir: &Path) -> io::Result<Self> {
        let path = dir.join("retail-paks.json");
        let previous = if path.try_exists()? {
            let file = pin(&path, false)?;
            validate_private_handle(&file, &path)?;
            if file.metadata()?.len() > 65536 {
                return Err(fail("Oversized PAK cache"));
            }
            let saved: BTreeMap<String, Version> = serde_json::from_reader(file).map_err(|_| {
                fail(
                    "Invalid private PAK cache. Preserve the file and move it outside the profile.",
                )
            })?;
            if saved.keys().any(|name| {
                !CATALOG
                    .lines()
                    .any(|line| line.splitn(3, ' ').nth(2) == Some(name))
            }) {
                return Err(fail("Unrecognized PAK cache entries"));
            }
            saved
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            path,
            previous,
            next: BTreeMap::new(),
        })
    }

    pub fn verify(&mut self, name: &str, file: &File, size: u64) -> io::Result<()> {
        if let Some(id) = self.verify_checked(name, file, size, &|| Ok(()))? {
            self.next.insert(name.to_owned(), id);
        }
        Ok(())
    }

    fn verify_checked(
        &self,
        name: &str,
        file: &File,
        size: u64,
        check: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<Option<Version>> {
        let (expected, bytes) = CATALOG
            .lines()
            .find_map(|line| {
                let (sha, rest) = line.split_once(' ')?;
                let (len, entry) = rest.split_once(' ')?;
                (entry == name).then_some((sha, len.parse::<u64>().ok()?))
            })
            .ok_or_else(|| fail(&format!("No verified depot reference for {name}")))?;
        if bytes != size {
            return Err(fail(&format!("Retail PAK size mismatch: {name}")));
        }
        self.verify_content(name, file, expected, check)
    }

    fn verify_content(
        &self,
        name: &str,
        file: &File,
        expected: &str,
        check: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<Option<Version>> {
        let before = version(file, expected).ok();
        if before.is_none() || before.as_ref() != self.previous.get(name) {
            if checked_digest(file, check)? != expected {
                return Err(fail(&format!(
                    "Retail PAK SHA-256 mismatch: {name}. Verify the game installation."
                )));
            }
            if before != version(file, expected).ok() {
                return Err(fail(&format!("PAK changed during verification: {name}")));
            }
        }
        Ok(before)
    }

    pub fn read_only(root: &Path) -> io::Result<Self> {
        let dir = root.join("GateKit/Cache");
        if !dir.try_exists()? {
            return Ok(Self::default());
        }
        let _pins = player::hold_route(&dir)?;
        Self::load(&dir)
    }

    #[cfg(feature = "portraits")]
    pub fn verify_portraits(
        &mut self,
        files: &[(String, File)],
        check: &(dyn Fn() -> io::Result<()> + Sync),
    ) -> io::Result<()> {
        // Stripe the large continuation files across a bounded set of readers.
        // Each handle has one reader. Publish only after every part passed.
        let readers = files.len().min(4);
        let cache = &*self;
        self.next = std::thread::scope(|scope| {
            let jobs = (0..readers)
                .map(|offset| {
                    scope.spawn(move || {
                        let mut verified = Vec::new();
                        for (name, file) in files.iter().skip(offset).step_by(readers) {
                            check()?;
                            if let Some(id) =
                                cache.verify_checked(name, file, file.metadata()?.len(), check)?
                            {
                                verified.push((name.clone(), id));
                            }
                        }
                        Ok::<_, io::Error>(verified)
                    })
                })
                .collect::<Vec<_>>();
            let mut next = BTreeMap::new();
            for job in jobs {
                next.extend(
                    job.join()
                        .map_err(|_| fail("Portrait verification worker failed"))??,
                );
            }
            Ok::<_, io::Error>(next)
        })?;
        check()
    }

    pub fn save(self) -> io::Result<()> {
        if self.previous == self.next {
            return Ok(());
        }
        crate::profiles::write_json(&self.path, &self.next)
    }
}

pub(crate) fn checked_digest(
    mut file: &File,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buf = vec![0; 4 << 20];
    let mut remaining = 64 << 20;
    loop {
        let count = file.read(&mut buf)?;
        if count == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&buf[..count]);
        if count >= remaining {
            check()?;
            remaining = 64 << 20;
        } else {
            remaining -= count;
        }
    }
}

/// A preview may reuse the game's verification receipt but must never create
/// or rewrite its cache while a session owns the view.
pub(crate) fn read_resource(view: &Path, data: &Path, name: &str) -> io::Result<File> {
    use std::io::{Seek, SeekFrom};
    crate::project::component(name)?;
    let mut cache = Cache::read_only(view)?;
    let _pins = player::hold_route(data)?;
    let mut file = pin(&data.join(name), false)?;
    cache.verify(name, &file, file.metadata()?.len())?;
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn cache_preserves_unknown_files_and_rejects_shared_links() -> io::Result<()> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .canonicalize()?
            .join(format!("pak-integrity-{}", crate::profile::unique()?));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("GateKit"))?;
        let path = Cache::open(&root)?.path;
        fs::write(&path, b"unrelated")?;
        assert!(Cache::open(&root).is_err());
        assert_eq!(fs::read(&path)?, b"unrelated");
        fs::write(&path, b"{}")?;
        let alias = root.join("alias");
        fs::hard_link(&path, &alias)?;
        assert!(Cache::open(&root).is_err());
        fs::remove_file(alias)?;
        let mut cache = Cache::open(&root)?;
        let candidate = path.with_extension("json.new");
        fs::write(&candidate, b"{}")?;
        cache.next.insert(
            "Game.pak".into(),
            Version {
                volume: 0,
                file: [0; 16],
                journal: 0,
                usn: 0,
                changed: 0,
                digest: "test".into(),
            },
        );
        cache.save()?;
        assert_eq!(fs::read(&candidate)?, b"{}");
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(root)
    }

    #[test]
    #[cfg(feature = "portraits")]
    fn cancelling_archive_verification_does_not_publish_a_partial_digest() -> io::Result<()> {
        let path = std::env::current_exe()?
            .with_file_name(format!("verify-{}", crate::profile::unique()?));
        File::create_new(&path)?.set_len(65 << 20)?;
        let mut file = pin(&path, false)?;
        let cache = Cache::default();
        let outcome = cache.verify_content("Game.pak", &file, "", &|| {
            Err(io::ErrorKind::Interrupted.into())
        });
        assert_eq!(outcome.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(std::io::Seek::stream_position(&mut file)?, 64 << 20);
        drop(file);
        fs::remove_file(path)
    }

    #[test]
    fn same_size_and_time_cannot_reuse_an_old_digest() -> io::Result<()> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .canonicalize()?
            .join(format!("pak-integrity-{}", crate::profile::unique()?));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("GateKit"))?;
        let path = root.join("Game.pak");
        fs::write(&path, b"good")?;
        let time = fs::metadata(&path)?.modified()?;
        let expected = crate::digest(&path)?;
        let mut cache = Cache::open(&root)?;
        if let Some(id) =
            cache.verify_content("Game.pak", &pin(&path, false)?, &expected, &|| Ok(()))?
        {
            cache.next.insert("Game.pak".into(), id);
        }
        eprintln!(
            "NTFS cache probe: {:?}",
            version(&pin(&path, false)?, &expected).map(drop)
        );
        cache.save()?;
        let cache = Cache::open(&root)?;
        let file = pin(&path, false)?;
        assert!(File::options().write(true).open(&path).is_err());
        cache.verify_content("Game.pak", &file, &expected, &|| Ok(()))?;
        if !cache.previous.is_empty() {
            use std::io::Seek;
            assert_eq!((&file).stream_position()?, 0);
        }
        drop(file);
        fs::write(&path, b"evil")?;
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(time)?;
        assert_eq!(fs::metadata(&path)?.modified()?, time);
        assert!(
            cache
                .verify_content("Game.pak", &pin(&path, false)?, &expected, &|| Ok(()))
                .is_err()
        );
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(root)
    }
}
