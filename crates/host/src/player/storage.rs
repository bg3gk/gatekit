//! Per-package settings. The engine owns every LSV. GateKit stores snapshots
//! in the selected Player state and guest preferences in a separate cache.
mod revisions;
pub(super) use revisions::has_snapshots;
mod session;
pub(super) use session::Live;
pub use session::{Sections, Session};

use gatekit_sdk::{CAMPAIGN, GUEST, SNAPSHOT};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

const CACHE_LIMIT: usize = 2 * 1024 * 1024;
const ENTRY_LIMIT: usize = 256 * 1024;
const SAVE_HEADER: &[u8; 8] = b"GKSAVE\0\x01";
const CACHE_HEADER: &[u8; 8] = b"GKCACH\0\x01";
const HEADER_LEN: usize = 8 + 32 + 4 + 32;
const CACHE: &str = "guest-cache.bin";
const STAGE: &str = "guest-cache.tmp";
type Hash = [u8; 32];

#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Host,
    Guest,
}

struct Transaction {
    id: u64,
    staged: Option<Vec<u8>>,
    prepared: Option<Vec<u8>>,
}

struct World {
    generation: u64,
    role: Role,
    campaign: Option<String>,
    readable: bool,
    payload: Vec<u8>,
    // Preserve an unknown engine section byte for byte. Never give it to a
    // plugin that declared a different schema.
    opaque: Option<Vec<u8>>,
    cache: Option<Cache>,
    saving: Option<Transaction>,
    last_transaction: u64,
}

/// One instance per active profile and package. Keep the mutex outside
/// callbacks so plugins can read or write during event delivery.
pub struct Storage {
    home: PathBuf,
    package: Hash,
    schema: u32,
    last_generation: u64,
    world: Option<World>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn canonical(id: &str) -> Option<String> {
    (id.len() == 36
        && id != "00000000-0000-0000-0000-000000000000"
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        }))
    .then(|| id.to_ascii_lowercase())
}

fn campaign_key(id: &str) -> Hash {
    Sha256::new()
        .chain_update(b"GateKit/guest/campaign/v1\0")
        .chain_update(id.as_bytes())
        .finalize()
        .into()
}

impl Storage {
    pub fn new(home: &Path, package_id: &str, schema: u32) -> Self {
        Self {
            home: home.into(),
            package: Sha256::digest(package_id.as_bytes()).into(),
            schema,
            last_generation: 0,
            world: None,
        }
    }

    /// A provider may supply a guest campaign ID only after qualifying its
    /// stability across reconnects. Each load needs a new generation, even
    /// when the same slot is reloaded.
    pub fn enter(
        &mut self,
        generation: u64,
        role: Role,
        verified_campaign: Option<&str>,
        section: &[u8],
    ) -> io::Result<()> {
        if generation <= self.last_generation {
            return Err(invalid("Stale world generation"));
        }
        self.last_generation = generation;
        self.world = None;
        let campaign = verified_campaign.and_then(canonical);
        let mut world = World {
            generation,
            role,
            campaign,
            readable: true,
            payload: Vec::new(),
            opaque: None,
            cache: None,
            saving: None,
            last_transaction: 0,
        };
        match role {
            Role::Host if section.len() > ENTRY_LIMIT + HEADER_LEN => {
                return Err(invalid("Save section exceeds the package limit"));
            }
            Role::Host if !section.is_empty() => match self.open(SAVE_HEADER, section) {
                Ok(bytes) => world.payload = bytes.to_vec(),
                Err(_) => world.opaque = Some(section.to_vec()),
            },
            Role::Guest => {
                // Never use the host's section as a guest preference.
                if let Some(id) = world.campaign.as_ref() {
                    let restore = Cache::load(self).and_then(|mut cache| {
                        let bytes = cache.restore(self, campaign_key(id))?;
                        Ok((cache, bytes))
                    });
                    match restore {
                        Ok((cache, bytes)) => {
                            world.payload = bytes;
                            world.cache = Some(cache);
                        }
                        Err(error) => {
                            // The provider reports the failure and may still
                            // offer session-only edits for this generation.
                            world.campaign = None;
                            self.world = Some(world);
                            return Err(error);
                        }
                    }
                }
            }
            _ => {}
        }
        self.world = Some(world);
        Ok(())
    }

    pub fn leave(&mut self, generation: u64) {
        if self
            .world
            .as_ref()
            .is_some_and(|w| w.generation == generation)
        {
            self.world = None;
        }
    }

    pub fn read(&self, key: u32) -> Option<&[u8]> {
        let w = self.world.as_ref()?;
        match key {
            CAMPAIGN => Some(w.campaign.as_ref()?.as_bytes()),
            SNAPSHOT if w.role == Role::Host && w.readable && w.opaque.is_none() => {
                Some(&w.payload)
            }
            GUEST if w.role == Role::Guest => Some(&w.payload),
            _ => None,
        }
    }

    pub fn write(&mut self, key: u32, generation: u64, bytes: &[u8]) -> io::Result<()> {
        if key == GUEST && generation == 0 && bytes.is_empty() {
            return self.clear_guest();
        }
        if bytes.len() > ENTRY_LIMIT {
            return Err(invalid("Package data exceeds 256 KiB"));
        }
        let w = self.current(generation)?;
        match (key, w.role) {
            (SNAPSHOT, Role::Host) if w.opaque.is_none() => {
                let txn = w.saving.as_mut().ok_or_else(|| invalid("No active save"))?;
                if txn.prepared.is_some() {
                    return Err(invalid("The engine already received this save"));
                }
                txn.staged = Some(bytes.to_vec());
            }
            (GUEST, Role::Guest) => {
                if let Some(id) = w.campaign.as_ref() {
                    let key = campaign_key(id);
                    let mut cache = w
                        .cache
                        .take()
                        .ok_or_else(|| invalid("Guest cache unavailable"))?;
                    let result = cache.update(self, key, bytes);
                    self.current(generation)?.cache = Some(cache);
                    result?;
                }
                self.current(generation)?.payload = bytes.to_vec();
            }
            _ => return Err(invalid("Storage unavailable for this role or schema")),
        }
        Ok(())
    }

    pub fn begin_save(&mut self, generation: u64, transaction: u64) -> io::Result<()> {
        let w = self.current(generation)?;
        if w.role != Role::Host
            || !w.readable
            || w.saving.is_some()
            || transaction <= w.last_transaction
        {
            return Err(invalid("Unexpected save transaction"));
        }
        w.last_transaction = transaction;
        w.saving = Some(Transaction {
            id: transaction,
            staged: None,
            prepared: None,
        });
        Ok(())
    }

    /// Called after BEFORE_SAVE. The provider copies the immutable section
    /// before resolving the transaction. None means omit this mod's section.
    pub fn prepare(&mut self, generation: u64, transaction: u64) -> io::Result<Option<&[u8]>> {
        let w = self
            .world
            .as_ref()
            .ok_or_else(|| invalid("Missing world"))?;
        let bytes = w
            .saving
            .as_ref()
            .and_then(|t| t.staged.as_ref())
            .unwrap_or(&w.payload);
        let section = if let Some(opaque) = &w.opaque {
            opaque.clone()
        } else if bytes.is_empty() {
            Vec::new()
        } else {
            self.seal(SAVE_HEADER, bytes)
        };
        let txn = self.transaction(generation, transaction)?;
        let payload = txn.prepared.get_or_insert(section);
        Ok((!payload.is_empty()).then_some(payload.as_slice()))
    }

    /// Only a matching, successfully serialized transaction acknowledges a
    /// save. The client correlates that ID with its own immutable revision.
    pub fn finish(&mut self, generation: u64, transaction: u64, success: bool) -> io::Result<()> {
        self.validate_finish(generation, transaction, success)?;
        let txn = self.transaction(generation, transaction)?;
        let staged = txn.staged.take();
        let w = self.current(generation)?;
        if success && let Some(bytes) = staged {
            w.payload = bytes;
        }
        w.saving = None;
        Ok(())
    }

    fn validate_finish(
        &mut self,
        generation: u64,
        transaction: u64,
        success: bool,
    ) -> io::Result<()> {
        let txn = self.transaction(generation, transaction)?;
        if success && txn.prepared.is_none() {
            return Err(invalid("Missing serialized save section"));
        }
        Ok(())
    }

    fn current(&mut self, generation: u64) -> io::Result<&mut World> {
        self.world
            .as_mut()
            .filter(|w| w.generation == generation)
            .ok_or_else(|| invalid("Stale world generation"))
    }

    fn transaction(&mut self, generation: u64, id: u64) -> io::Result<&mut Transaction> {
        self.current(generation)?
            .saving
            .as_mut()
            .filter(|t| t.id == id)
            .ok_or_else(|| invalid("Stale save transaction"))
    }

    fn seal(&self, header: &[u8; 8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
        out.extend_from_slice(header);
        out.extend_from_slice(&self.package);
        out.extend_from_slice(&self.schema.to_le_bytes());
        out.extend_from_slice(&Sha256::digest(payload));
        out.extend_from_slice(payload);
        out
    }

    fn open<'a>(&self, header: &[u8; 8], data: &'a [u8]) -> io::Result<&'a [u8]> {
        let (head, payload) = data
            .split_at_checked(HEADER_LEN)
            .ok_or_else(|| invalid("Truncated package data"))?;
        if &head[..8] != header
            || head[8..40] != self.package
            || head[40..44] != self.schema.to_le_bytes()
            || head[44..] != Sha256::digest(payload)[..]
        {
            return Err(invalid("Incompatible or damaged package data"));
        }
        Ok(payload)
    }

    fn clear_guest(&mut self) -> io::Result<()> {
        let _route = gatekit_session::hold_route(&self.home)?;
        let held = self.world.as_ref().is_some_and(|w| w.cache.is_some());
        let _lock = if held { None } else { Some(lock(&self.home)?) };
        self.remove_owned(STAGE)?;
        self.remove_owned(CACHE)?;
        if let Some(w) = &mut self.world
            && w.role == Role::Guest
        {
            w.payload.clear();
            if let Some(cache) = &mut w.cache {
                cache.digest = None;
                cache.entries.clear();
            }
        }
        Ok(())
    }

    /// A torn header cannot prove ownership. Keep an ambiguous staging
    /// file untouched and use another name. Never read it as a committed
    /// cache, even if it appears to have a complete payload.
    fn remove_owned(&self, name: &str) -> io::Result<bool> {
        let path = self.home.join(name);
        let mut file = match File::options()
            .access_mode(FILE_GENERIC_READ | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
            file => file?,
        };
        gatekit_session::validate_private_handle(&file, &path)?;
        if name == CACHE
            && let Some(cache) = self.world.as_ref().and_then(|w| w.cache.as_ref())
        {
            cache.verify(&file)?;
            gatekit_session::publication::remove_artifact(file)?;
            return Ok(true);
        }
        let owner = [CACHE_HEADER.as_slice(), &self.package].concat();
        let mut prefix = [0; 40];
        let n = file.metadata()?.len().min(prefix.len() as u64) as usize;
        file.read_exact(&mut prefix[..n])?;
        if n < prefix.len() || prefix != owner.as_slice() {
            let matched = prefix
                .iter()
                .zip(&owner)
                .take_while(|(a, b)| a == b)
                .count();
            if name == STAGE && prefix[matched..].iter().all(|b| *b == 0) {
                return Ok(false);
            }
            return Err(invalid("Unrecognized guest cache file"));
        }
        gatekit_session::publication::remove_artifact(file)?;
        Ok(true)
    }
}

fn lock(home: &Path) -> io::Result<File> {
    gatekit_session::resolve(home)?;
    let path = home.join("guest-cache.lock");
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)?;
    gatekit_session::validate_private_handle(&file, &path)?;
    if file.metadata()?.len() != 0 {
        return Err(invalid("Unexpected guest cache lock data"));
    }
    file.try_lock()
        .map_err(|e| io::Error::new(io::ErrorKind::WouldBlock, e))?;
    Ok(file)
}

struct Cache {
    _lock: File,
    digest: Option<Hash>,
    // Oldest first. A touch moves a campaign to the end without clock skew.
    entries: Vec<(Hash, Vec<u8>)>,
}

impl Cache {
    fn load(store: &Storage) -> io::Result<Self> {
        let _route = gatekit_session::hold_route(&store.home)?;
        let mut cache = Self {
            _lock: lock(&store.home)?,
            digest: None,
            entries: vec![],
        };
        let path = store.home.join(CACHE);
        let file = match File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(cache),
            file => file?,
        };
        gatekit_session::validate_private_handle(&file, &path)?;
        if file.metadata()?.len() > CACHE_LIMIT as u64 {
            return Err(invalid("Oversized guest cache"));
        }
        let mut data = Vec::new();
        file.take(CACHE_LIMIT as u64).read_to_end(&mut data)?;
        let mut rows = store.open(CACHE_HEADER, &data)?;
        cache.digest = Some(Sha256::digest(&data).into());
        let mut seen = BTreeSet::new();
        while !rows.is_empty() {
            let (head, rest) = rows
                .split_at_checked(36)
                .ok_or_else(|| invalid("Truncated guest cache"))?;
            let key: Hash = head[..32].try_into().unwrap();
            let len = u32::from_le_bytes(head[32..].try_into().unwrap()) as usize;
            if !seen.insert(key) || !(1..=ENTRY_LIMIT).contains(&len) || len > rest.len() {
                return Err(invalid("Invalid guest campaign entry"));
            }
            cache.entries.push((key, rest[..len].to_vec()));
            rows = &rest[len..];
        }
        Ok(cache)
    }

    /// The cache lock coordinates GateKit writers. An external edit or a
    /// newer schema from another writer must survive a stale session.
    fn verify(&self, mut file: &File) -> io::Result<()> {
        if file.metadata()?.len() > CACHE_LIMIT as u64 {
            return Err(invalid("Oversized guest cache"));
        }
        let mut digest = Sha256::new();
        io::copy(&mut file, &mut digest)?;
        if self.digest != Some(digest.finalize().into()) {
            return Err(invalid("Guest cache changed while open"));
        }
        Ok(())
    }

    fn restore(&mut self, store: &Storage, key: Hash) -> io::Result<Vec<u8>> {
        let Some(index) = self.entries.iter().position(|(k, _)| *k == key) else {
            return Ok(vec![]);
        };
        let payload = self.entries[index].1.clone();
        if index + 1 != self.entries.len() {
            self.update(store, key, &payload)?;
        }
        Ok(payload)
    }

    fn update(&mut self, store: &Storage, key: Hash, payload: &[u8]) -> io::Result<()> {
        let mut entries = self.entries.clone();
        entries.retain(|(k, _)| *k != key);
        if !payload.is_empty() {
            entries.push((key, payload.to_vec()));
        }
        let mut size = HEADER_LEN;
        let mut keep = entries.len();
        for (_, bytes) in entries.iter().rev() {
            let next = size + 36 + bytes.len();
            if next > CACHE_LIMIT {
                break;
            }
            keep -= 1;
            size = next;
        }
        entries.drain(..keep);
        let mut rows = Vec::with_capacity(size - HEADER_LEN);
        for (id, bytes) in &entries {
            rows.extend_from_slice(id);
            rows.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            rows.extend_from_slice(bytes);
        }
        let data = store.seal(CACHE_HEADER, &rows);
        self.publish(store, &data)?;
        self.digest = Some(Sha256::digest(&data).into());
        self.entries = entries;
        Ok(())
    }

    fn publish(&self, store: &Storage, data: &[u8]) -> io::Result<()> {
        let _route = gatekit_session::hold_route(&store.home)?;
        let path = store.home.join(CACHE);
        let stage = store.remove_owned(STAGE)?.then_some(STAGE);
        gatekit_session::publication::publish_private(
            &path,
            stage,
            data,
            self.digest.is_some(),
            || {
                if self.digest.is_none() {
                    return Ok(());
                }
                let file = File::options()
                    .read(true)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .share_mode(FILE_SHARE_READ)
                    .open(&path)?;
                gatekit_session::validate_private_handle(&file, &path)?;
                self.verify(&file)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const ID: &str = "aaaaaaaa-1234-1234-1234-123456789abc";
    const OTHER: &str = "bbbbbbbb-1234-1234-1234-123456789abc";
    const MOD: &str = "example/gear";

    pub(super) struct Profile(pub(super) PathBuf);
    impl Profile {
        pub(super) fn new() -> Self {
            static INDEX: AtomicUsize = AtomicUsize::new(0);
            let base = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
            fs::create_dir_all(&base).unwrap();
            let path = base.canonicalize().unwrap().join(format!(
                "storage-{}-{}",
                std::process::id(),
                INDEX.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn store(&self) -> Storage {
            Storage::new(&self.0, MOD, 1)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for Profile {
        fn drop(&mut self) {
            let clean = |home: &Path| -> io::Result<()> {
                for name in [CACHE, STAGE, "guest-cache.lock", "plugin.log"] {
                    let file = home.join(name);
                    if file.try_exists()? {
                        fs::remove_file(file)?;
                    }
                }
                fs::remove_dir(home)
            };
            let result = (|| {
                for dir in [
                    "gatekit/arcana",
                    "gatekit/palette",
                    "gatekit/first",
                    "gatekit/second",
                    "gatekit/lamp-guest",
                    "gatekit/play-clock",
                    "gatekit",
                    "example/transform",
                    "example/counter",
                    "example/dialogue-bow",
                    "example",
                ] {
                    let path = self.file(dir);
                    if path.try_exists()? {
                        clean(&path)?;
                    }
                }
                clean(&self.0)
            })();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
    fn slot(store: &mut Storage, generation: u64, id: u64, payload: &[u8]) -> Vec<u8> {
        store.begin_save(generation, id).unwrap();
        store.write(SNAPSHOT, generation, payload).unwrap();
        let data = store.prepare(generation, id).unwrap().unwrap().to_vec();
        store.finish(generation, id, true).unwrap();
        data
    }

    #[test]
    fn selected_slot_survives_restart_and_cache_free_b_a_b() -> io::Result<()> {
        let profile = Profile::new();
        let mut s = profile.store();
        s.enter(1, Role::Host, Some(ID), &[])?;
        let a = slot(&mut s, 1, 1, b"A");
        let b = slot(&mut s, 1, 2, b"B");
        drop(s);
        let clean = Profile::new();
        for mut s in [profile.store(), clean.store()] {
            for (i, (section, value)) in
                [(&b, b"B"), (&a, b"A"), (&b, b"B")].into_iter().enumerate()
            {
                s.enter((i + 1) as u64, Role::Host, Some(ID), section)?;
                assert_eq!(s.read(SNAPSHOT), Some(value.as_slice()));
                assert_eq!(s.read(GUEST), None);
            }
            s.enter(4, Role::Host, Some(ID), &[])?;
            assert_eq!(s.read(SNAPSHOT), Some(&[][..]));
        }
        assert!(fs::read_dir(&profile.0)?.next().is_none());
        assert!(fs::read_dir(&clean.0)?.next().is_none());
        Ok(())
    }

    #[test]
    fn failed_save_and_late_events_cannot_acknowledge_a_new_revision() -> io::Result<()> {
        let p = Profile::new();
        let mut s = p.store();
        s.enter(1, Role::Host, Some(ID), &[])?;
        let a = slot(&mut s, 1, 1, b"A");
        assert!(s.begin_save(1, 1).is_err());
        s.begin_save(1, 2)?;
        s.write(SNAPSHOT, 1, b"B")?;
        assert!(s.finish(1, 2, true).is_err());
        assert!(s.begin_save(1, 3).is_err());
        let b = s.prepare(1, 2)?.unwrap().to_vec();
        assert_ne!(a, b);
        assert!(s.write(SNAPSHOT, 1, b"C").is_err());
        assert!(s.finish(1, 1, true).is_err());
        s.finish(1, 2, false)?;
        assert_eq!(s.read(SNAPSHOT), Some(b"A".as_slice()));
        s.begin_save(1, 3)?;
        assert_eq!(s.prepare(1, 3)?, Some(a.as_slice()));
        s.enter(2, Role::Host, Some(ID), &b)?;
        s.leave(1);
        assert!(s.write(SNAPSHOT, 1, b"stale").is_err());
        assert!(s.finish(1, 3, true).is_err());
        assert!(s.enter(1, Role::Host, Some(ID), &a).is_err());
        assert_eq!(s.read(SNAPSHOT), Some(b"B".as_slice()));
        s.begin_save(2, 1)?;
        s.write(SNAPSHOT, 2, &[])?;
        assert!(s.prepare(2, 1)?.is_none());
        s.finish(2, 1, true)?;
        s.leave(2);
        assert!(s.read(SNAPSHOT).is_none());
        Ok(())
    }

    #[test]
    fn foreign_and_unknown_schema_sections_are_opaque_and_bounded() -> io::Result<()> {
        let p = Profile::new();
        let mut s = p.store();
        s.enter(1, Role::Host, Some(ID), &[])?;
        let bytes = slot(&mut s, 1, 1, b"untouched");
        for mut unknown in [
            Storage::new(&p.0, MOD, 2),
            Storage::new(&p.0, "other/gear", 1),
        ] {
            unknown.enter(1, Role::Host, Some(ID), &bytes)?;
            assert!(unknown.read(SNAPSHOT).is_none());
            unknown.begin_save(1, 1)?;
            assert!(unknown.write(SNAPSHOT, 1, b"override").is_err());
            assert_eq!(unknown.prepare(1, 1)?, Some(bytes.as_slice()));
        }
        assert!(
            s.enter(
                2,
                Role::Host,
                Some(ID),
                &vec![0; ENTRY_LIMIT + HEADER_LEN + 1]
            )
            .is_err()
        );
        assert!(s.read(SNAPSHOT).is_none());
        Ok(())
    }

    #[test]
    fn guest_scopes_by_profile_and_canonical_id_never_reads_the_host() -> io::Result<()> {
        let a = Profile::new();
        let b = Profile::new();
        let mut s = a.store();
        s.enter(1, Role::Guest, Some(ID), b"foreign")?;
        assert_eq!(s.read(GUEST), Some(&[][..]));
        assert!(s.begin_save(1, 1).is_err());
        assert!(s.write(SNAPSHOT, 1, b"foreign").is_err());
        s.write(GUEST, 1, b"A")?;
        s.enter(2, Role::Guest, Some(OTHER), &[])?;
        assert_eq!(s.read(GUEST), Some(&[][..]));
        s.write(GUEST, 2, b"B")?;
        drop(s);
        let data = fs::read(a.file(CACHE))?;
        assert!(!data.windows(ID.len()).any(|w| w == ID.as_bytes()));
        assert!(data.windows(32).any(|w| w == campaign_key(ID)));
        let mut s = a.store();
        s.enter(1, Role::Guest, Some(&ID.to_ascii_uppercase()), &[])?;
        assert_eq!(s.read(CAMPAIGN), Some(ID.as_bytes()));
        assert_eq!(s.read(GUEST), Some(b"A".as_slice()));
        let mut peer = b.store();
        peer.enter(1, Role::Guest, Some(ID), &[])?;
        assert_eq!(peer.read(GUEST), Some(&[][..]));
        s.enter(2, Role::Host, Some(ID), &[])?;
        assert_eq!(s.read(SNAPSHOT), Some(&[][..]));
        assert!(s.write(GUEST, 2, b"foreign").is_err());
        s.enter(3, Role::Guest, Some(OTHER), &[])?;
        assert_eq!(s.read(GUEST), Some(b"B".as_slice()));
        s.write(GUEST, 0, &[])?;
        assert!(!a.file(CACHE).exists());
        assert_eq!(s.read(GUEST), Some(&[][..]));
        Ok(())
    }

    #[test]
    fn actor_snapshots_do_not_cross_profiles_when_the_same_party_reconnects() -> io::Result<()> {
        let a = Profile::new();
        let b = Profile::new();
        let actor_1 = "12345678-1234-1234-1234-123456780001";
        let actor_2 = "12345678-1234-1234-1234-123456780002";
        for (profile, first, second) in [(&a, "Light", "Dark"), (&b, "Dark", "Automatic")] {
            let mut guest = profile.store();
            guest.enter(1, Role::Guest, Some(ID), &[])?;
            let snapshot = serde_json::json!({
                "version": 1,
                "actors": {
                    (actor_1): { "theme": first },
                    (actor_2): { "theme": second }
                }
            });
            guest.write(GUEST, 1, &serde_json::to_vec(&snapshot)?)?;
        }
        for (profile, first, second) in [(&b, "Dark", "Automatic"), (&a, "Light", "Dark")] {
            let mut guest = profile.store();
            guest.enter(1, Role::Guest, Some(ID), &[])?;
            let snapshot: serde_json::Value = serde_json::from_slice(guest.read(GUEST).unwrap())?;
            assert_eq!(snapshot["actors"][actor_1]["theme"], first);
            assert_eq!(snapshot["actors"][actor_2]["theme"], second);
            guest.enter(2, Role::Guest, Some(OTHER), &[])?;
            assert_eq!(guest.read(GUEST), Some(&[][..]));
        }
        Ok(())
    }

    #[test]
    fn wrong_schema_or_foreign_file_cannot_be_rewritten_as_current_cache() -> io::Result<()> {
        let p = Profile::new();
        let mut guest = p.store();
        guest.enter(1, Role::Guest, Some(ID), &[])?;
        guest.write(GUEST, 1, b"Keep this")?;
        drop(guest);
        let data = fs::read(p.file(CACHE))?;
        let mut other = Storage::new(&p.0, MOD, 2);
        assert!(other.enter(1, Role::Guest, Some(ID), &[]).is_err());
        assert!(other.read(CAMPAIGN).is_none());
        other.write(GUEST, 1, b"Memory only")?;
        assert_eq!(fs::read(p.file(CACHE))?, data);
        fs::write(p.file(CACHE), b"foreign")?;
        assert!(other.write(GUEST, 0, &[]).is_err());
        assert_eq!(fs::read(p.file(CACHE))?, b"foreign");
        Ok(())
    }

    #[test]
    fn unqualified_identity_never_touches_the_disk() -> io::Result<()> {
        let p = Profile::new();
        let mut s = p.store();
        for (i, id) in [
            None,
            Some(""),
            Some("lobby:1"),
            Some("00000000-0000-0000-0000-000000000000"),
        ]
        .into_iter()
        .enumerate()
        {
            let generation = i as u64 + 1;
            s.enter(generation, Role::Guest, id, &[])?;
            assert!(s.read(CAMPAIGN).is_none());
            assert_eq!(s.read(GUEST), Some(&[][..]));
            s.write(GUEST, generation, b"session")?;
            assert_eq!(s.read(GUEST), Some(b"session".as_slice()));
        }
        assert!(fs::read_dir(&p.0)?.next().is_none());
        Ok(())
    }

    #[test]
    fn exact_serialized_limit_evicts_the_least_recently_read_campaign() -> io::Result<()> {
        let p = Profile::new();
        let mut s = p.store();
        let id = |i: u64| format!("aaaaaaaa-1234-1234-1234-{i:012x}");
        for i in 1..=8 {
            s.enter(i, Role::Guest, Some(&id(i)), &[])?;
            let size = if i == 8 {
                CACHE_LIMIT - HEADER_LEN - 8 * 36 - 7 * ENTRY_LIMIT
            } else {
                ENTRY_LIMIT
            };
            s.write(GUEST, i, &vec![i as u8; size])?;
        }
        assert_eq!(p.file(CACHE).metadata()?.len(), CACHE_LIMIT as u64);
        s.enter(9, Role::Guest, Some(&id(1)), &[])?;
        drop(s);
        let mut s = p.store();
        s.enter(1, Role::Guest, Some(&id(9)), &[])?;
        assert!(s.write(GUEST, 1, &vec![0; ENTRY_LIMIT + 1]).is_err());
        s.write(GUEST, 1, b"x")?;
        s.enter(2, Role::Guest, Some(&id(2)), &[])?;
        assert_eq!(s.read(GUEST), Some(&[][..]));
        s.enter(3, Role::Guest, Some(&id(1)), &[])?;
        assert_eq!(s.read(GUEST).unwrap().len(), ENTRY_LIMIT);
        assert!(p.file(CACHE).metadata()?.len() <= CACHE_LIMIT as u64);
        Ok(())
    }

    #[test]
    fn a_failed_publication_preserves_data_and_rejects_foreign_stages() -> io::Result<()> {
        let p = Profile::new();
        let mut s = p.store();
        s.enter(1, Role::Guest, Some(ID), &[])?;
        s.write(GUEST, 1, b"original")?;
        let original = fs::read(p.file(CACHE))?;
        let held = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(p.file(CACHE))?;
        assert!(s.write(GUEST, 1, b"other").is_err());
        assert_eq!(s.read(GUEST), Some(b"original".as_slice()));
        assert_eq!(fs::read(p.file(CACHE))?, original);
        assert!(!p.file(STAGE).exists());
        drop(held);
        fs::write(p.file(STAGE), &original[..40])?;
        s.write(GUEST, 1, b"recovered")?;
        assert!(!p.file(STAGE).exists());
        fs::write(p.file(STAGE), b"foreign")?;
        assert!(s.write(GUEST, 1, b"no").is_err());
        assert_eq!(fs::read(p.file(STAGE))?, b"foreign");
        Ok(())
    }

    #[test]
    fn interrupted_guest_stage_is_never_adopted_or_mistaken_for_an_owner() -> io::Result<()> {
        let profile = Profile::new();
        let mut store = profile.store();
        store.enter(1, Role::Guest, Some(ID), &[])?;
        store.write(GUEST, 1, b"committed")?;
        let previous = fs::read(profile.file(CACHE))?;
        let mut tail = previous[..16].to_vec();
        tail.resize(previous.len(), 0);
        for pending in [
            Vec::new(),
            previous[..5].to_vec(),
            previous[..39].to_vec(),
            tail,
        ] {
            fs::write(profile.file(STAGE), &pending)?;
            store.write(GUEST, 1, b"next")?;
            assert_eq!(fs::read(profile.file(STAGE))?, pending);
            store.write(GUEST, 0, &[])?;
            assert_eq!(fs::read(profile.file(STAGE))?, pending);
            assert!(!profile.file(CACHE).exists());
        }
        store.write(GUEST, 1, b"final")?;
        drop(store);
        let mut restored = profile.store();
        restored.enter(2, Role::Guest, Some(ID), &[])?;
        assert_eq!(restored.read(GUEST), Some(b"final".as_slice()));
        Ok(())
    }

    #[test]
    fn guest_publication_checks_live_handles_links_and_lock_contents() -> io::Result<()> {
        let profile = Profile::new();
        let mut store = profile.store();
        store.enter(1, Role::Guest, Some(ID), &[])?;
        store.write(GUEST, 1, b"original")?;
        let committed = fs::read(profile.file(CACHE))?;
        let stage = profile.file(STAGE);
        let active = File::create_new(&stage)?;
        assert!(store.write(GUEST, 1, b"lost").is_err());
        drop(active);
        fs::remove_file(&stage)?;
        fs::hard_link(profile.file(CACHE), &stage)?;
        assert!(store.write(GUEST, 1, b"lost").is_err());
        assert!(store.write(GUEST, 0, &[]).is_err());
        fs::remove_file(&stage)?;
        drop(store);
        let lock = profile.file("guest-cache.lock");
        fs::write(&lock, b"foreign")?;
        assert!(
            profile
                .store()
                .enter(2, Role::Guest, Some(ID), &[])
                .is_err()
        );
        assert_eq!(fs::read(&lock)?, b"foreign");
        assert_eq!(fs::read(profile.file(CACHE))?, committed);
        Ok(())
    }

    #[test]
    fn an_external_replacement_cannot_be_overwritten_by_a_stale_guest() -> io::Result<()> {
        let active = Profile::new();
        let replacement = Profile::new();
        let mut a = active.store();
        a.enter(1, Role::Guest, Some(ID), &[])?;
        a.write(GUEST, 1, b"first")?;
        let mut b = replacement.store();
        b.enter(1, Role::Guest, Some(ID), &[])?;
        b.write(GUEST, 1, b"second")?;
        let other = fs::read(replacement.file(CACHE))?;
        fs::write(active.file(CACHE), &other)?;
        assert!(a.write(GUEST, 1, b"third").is_err());
        assert!(a.write(GUEST, 0, &[]).is_err());
        assert_eq!(a.read(GUEST), Some(b"first".as_slice()));
        assert_eq!(fs::read(active.file(CACHE))?, other);
        fs::remove_file(active.file(CACHE))?;
        assert!(a.write(GUEST, 1, b"third").is_err());
        assert!(!active.file(CACHE).exists());
        assert!(!active.file(STAGE).exists());
        Ok(())
    }

    #[test]
    fn second_writer_and_corruption_are_reported_without_overwriting_data() -> io::Result<()> {
        let p = Profile::new();
        let mut a = p.store();
        let mut b = p.store();
        a.enter(1, Role::Guest, Some(ID), &[])?;
        a.write(GUEST, 1, b"old")?;
        assert!(b.enter(1, Role::Guest, Some(ID), &[]).is_err());
        assert!(b.read(CAMPAIGN).is_none());
        assert!(b.write(GUEST, 0, &[]).is_err());
        drop(a);
        let mut data = fs::read(p.file(CACHE))?;
        *data.last_mut().unwrap() ^= 1;
        fs::write(p.file(CACHE), &data)?;
        assert!(b.enter(2, Role::Guest, Some(ID), &[]).is_err());
        b.write(GUEST, 2, b"temporary")?;
        assert_eq!(fs::read(p.file(CACHE))?, data);
        b.write(GUEST, 0, &[])?;
        assert!(!p.file(CACHE).exists());
        Ok(())
    }
}
