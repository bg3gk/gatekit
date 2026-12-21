use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs,
    io::{self, Read},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

pub(super) const FILE_NAME: &str = "preferences.sqlite";
const APPLICATION_ID: i32 = 1196118065;
const TABLE: &str = "CREATE TABLE preference (
        capability TEXT NOT NULL, target TEXT NOT NULL, policy_version INTEGER NOT NULL,
        quiet_id TEXT NOT NULL, quiet_digest TEXT NOT NULL,
        parade_id TEXT NOT NULL, parade_digest TEXT NOT NULL,
        rule TEXT NOT NULL CHECK(rule IN ('agree','quiet','parade','release')),
        PRIMARY KEY(capability,target,policy_version,quiet_id,quiet_digest,parade_id,parade_digest)
    ) WITHOUT ROWID";

struct Stage(PathBuf);

impl Stage {
    fn create(directory: &Path) -> Result<Self, Box<dyn Error>> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            ".preferences-{}-{time:x}-{id:x}.tmp",
            std::process::id()
        ));
        let file = fs::File::create_new(&path)?;
        let stage = Self(path);
        let db = Connection::open_with_flags(&stage.0, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.execute_batch("PRAGMA synchronous=FULL;")?;
        db.execute_batch(&format!(
            "BEGIN IMMEDIATE; {TABLE}; PRAGMA application_id={APPLICATION_ID}; COMMIT;"
        ))?;
        db.close().map_err(|(_, error)| error)?;
        file.sync_all()?;
        Ok(stage)
    }

    fn publish(&self, destination: &Path) -> io::Result<()> {
        let wide = |path: &Path| -> io::Result<Vec<u16>> {
            let mut encoded: Vec<_> = path.as_os_str().encode_wide().collect();
            if encoded.contains(&0) {
                return Err(io::Error::other("Invalid path containing NUL"));
            }
            encoded.push(0);
            Ok(encoded)
        };
        let source = wide(&self.0)?;
        let destination = wide(destination)?;
        // Both terminated UTF-16 buffers remain live during this synchronous
        // same-directory move. No replacement or copy-across-volume flag is set.
        if unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        } != 0
        {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::AlreadyExists {
            Ok(())
        } else {
            Err(error)
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) struct Scope<'a> {
    pub capability: &'a str,
    pub target: &'a str,
    pub policy_version: i64,
    pub quiet_id: &'a str,
    pub quiet_digest: String,
    pub parade_id: &'a str,
    pub parade_digest: String,
}

impl Scope<'static> {
    pub fn helmet() -> Self {
        Self {
            capability: "equipment.visibility",
            target: "fixture.player.helmet",
            policy_version: 1,
            quiet_id: "gatekit.examples.quiet-helm",
            quiet_digest: format!("{:x}", Sha256::digest(super::QUIET.as_bytes())),
            parade_id: "gatekit.examples.parade-gear",
            parade_digest: format!("{:x}", Sha256::digest(super::PARADE.as_bytes())),
        }
    }
}

pub(super) struct Preferences(Connection);

impl Preferences {
    pub fn open(profile: &Path) -> Result<Self, Box<dyn Error>> {
        let profile = std::path::absolute(profile)?;
        let directory = profile.join("GateKit-inspector-fixture");
        for ancestor in directory.ancestors().collect::<Vec<_>>().into_iter().rev() {
            if !ancestor.try_exists()? {
                match fs::create_dir(ancestor) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(e.into()),
                }
            }
            if !gatekit_game::checked(ancestor)?.is_dir() {
                return Err("Invalid fixture preference directory".into());
            }
        }
        let path = directory.join(FILE_NAME);
        if !path.try_exists()? {
            Stage::create(&directory)?.publish(&path)?;
        }
        gatekit_game::validate_writable_file(&path)?;
        // Identify foreign files before SQLite can perform hot-journal recovery.
        // SQLite stores the unused user_version and application_id fields big-endian.
        let mut header = [0; 72];
        fs::File::open(&path)?.read_exact(&mut header)?;
        if &header[..16] != b"SQLite format 3\0"
            || header[60..64] != [0; 4]
            || header[68..72] != APPLICATION_ID.to_be_bytes()
        {
            return Err("Unrecognized fixture preference database".into());
        }
        for suffix in ["-journal", "-shm", "-wal"] {
            match gatekit_game::validate_writable_file(
                &directory.join(format!("{FILE_NAME}{suffix}")),
            ) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                result => result?,
            }
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let application: i32 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let reserved: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let matches: bool = db.query_row(
            "SELECT count(*) = 1 AND max(sql) = ?1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'",
            [TABLE],
            |r| r.get(0),
        )?;
        if application != APPLICATION_ID || reserved != 0 || !matches {
            return Err("Unrecognized fixture preference database".into());
        }
        Ok(Self(db))
    }

    pub fn get(&self, s: &Scope<'_>) -> rusqlite::Result<Option<String>> {
        self.0
            .query_row(
                "SELECT rule FROM preference WHERE
            (capability,target,policy_version,quiet_id,quiet_digest,parade_id,parade_digest)
            = (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    s.capability,
                    s.target,
                    s.policy_version,
                    s.quiet_id,
                    s.quiet_digest,
                    s.parade_id,
                    s.parade_digest
                ],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn save(&self, s: &Scope<'_>, rule: &str) -> rusqlite::Result<()> {
        self.0.execute(
            "INSERT INTO preference
            (capability,target,policy_version,quiet_id,quiet_digest,parade_id,parade_digest,rule)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT DO UPDATE SET rule=excluded.rule",
            params![
                s.capability,
                s.target,
                s.policy_version,
                s.quiet_id,
                s.quiet_digest,
                s.parade_id,
                s.parade_digest,
                rule
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use crate::tests::{finish, profile, retire};
    use std::{env, os::windows::process::CommandExt, process::Command, sync::Barrier, thread};

    #[test]
    fn interruption_before_publication_allows_next_open() {
        const CHILD: &str = "GATEKIT_INSPECTOR_STAGE_TEST";
        if let Some(directory) = env::var_os(CHILD) {
            let _stage = Stage::create(Path::new(&directory)).unwrap();
            std::process::exit(73); // Deliberately skip Drop and publication.
        }
        let profile = profile();
        let directory = profile.join("GateKit-inspector-fixture");
        fs::create_dir(&profile).unwrap();
        fs::create_dir(&directory).unwrap();
        let test =
            "preferences::publication_tests::interruption_before_publication_allows_next_open";
        let status = Command::new(env::current_exe().unwrap())
            .args(["--exact", test])
            .env(CHILD, &directory)
            .creation_flags(0x0800_0000)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73));
        assert!(!directory.join(FILE_NAME).exists());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        let staged = fs::read_dir(&directory)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(staged.extension().unwrap(), "tmp");
        let db = Preferences::open(&profile).unwrap();
        db.save(&Scope::helmet(), "quiet").unwrap();
        assert_eq!(db.get(&Scope::helmet()).unwrap().as_deref(), Some("quiet"));
        drop(db);
        retire(&staged);
        finish(&profile);
    }

    #[test]
    fn racing_publishers_share_one_database() {
        let profile = profile();
        let directory = profile.join("GateKit-inspector-fixture");
        fs::create_dir(&profile).unwrap();
        fs::create_dir(&directory).unwrap();
        let barrier = Barrier::new(2);
        thread::scope(|threads| {
            for rule in ["quiet", "parade"] {
                let (profile, directory, barrier) = (&profile, &directory, &barrier);
                threads.spawn(move || {
                    let stage = Stage::create(directory).unwrap();
                    barrier.wait();
                    stage.publish(&directory.join(FILE_NAME)).unwrap();
                    let db = Preferences::open(profile).unwrap();
                    let mut scope = Scope::helmet();
                    scope.target = rule;
                    db.save(&scope, rule).unwrap();
                });
            }
        });
        let db = Preferences::open(&profile).unwrap();
        for rule in ["quiet", "parade"] {
            let mut scope = Scope::helmet();
            scope.target = rule;
            assert_eq!(db.get(&scope).unwrap().as_deref(), Some(rule));
        }
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        drop(db);
        finish(&profile);
    }

    #[test]
    fn matching_application_id_cannot_claim_another_schema() {
        for sql in [
            "CREATE TABLE preference(rule TEXT)".to_owned(),
            format!("{TABLE}; CREATE TABLE other(value TEXT)"),
        ] {
            let profile = profile();
            let directory = profile.join("GateKit-inspector-fixture");
            fs::create_dir_all(&directory).unwrap();
            let path = directory.join(FILE_NAME);
            let db = Connection::open(&path).unwrap();
            db.pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            db.execute_batch(&sql).unwrap();
            drop(db);
            let before = fs::read(&path).unwrap();
            assert!(Preferences::open(&profile).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);
            finish(&profile);
        }
    }

    #[test]
    fn occupied_empty_and_foreign_destinations_are_preserved() {
        for bytes in [b"".as_slice(), b"unrelated file"] {
            let profile = profile();
            let directory = profile.join("GateKit-inspector-fixture");
            fs::create_dir(&profile).unwrap();
            fs::create_dir(&directory).unwrap();
            let destination = directory.join(FILE_NAME);
            fs::write(&destination, bytes).unwrap();
            Stage::create(&directory)
                .unwrap()
                .publish(&destination)
                .unwrap();
            assert!(Preferences::open(&profile).is_err());
            assert_eq!(fs::read(&destination).unwrap(), bytes);
            finish(&profile);
        }
    }
}
