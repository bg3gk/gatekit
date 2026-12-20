//! Protect every prior slot during F5 and compare the two LSV manifests.
//!
//! For a loaded test campaign use
//! `test-keys VIEW PID save-check --inactive SESSION --new-slot PROFILE --from SLOT`.
//! Check the source against the launch result, then replace `save-check` with
//! `f5` exactly once. Wait for the new slot and the module comparison. Stop
//! the matching session normally while the guard still holds the old slots.
//! The guard releases its pins after verifying the hashes at renderer exit.
use super::{Notification, Target, send};
use gatekit_game::{
    appcontainer::Container, checked, content::list_saves, launch, profile, profiles,
    validate_private_handle,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

pub(super) struct Session<'a> {
    pub target: &'a Target,
    pub view: &'a Path,
    pub id: &'a str,
    pub root: &'a Path,
    pub source: Option<&'a str>,
}

struct Pins {
    directories: Vec<File>,
    files: Vec<File>,
    slots: BTreeSet<PathBuf>,
    hashes: BTreeMap<PathBuf, String>,
}

fn directory(path: &Path) -> io::Result<File> {
    let pin = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    if !checked(path)?.is_dir() {
        return Err(io::Error::other("Unexpected save directory entry"));
    }
    Ok(pin)
}

fn read_pin(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    validate_private_handle(&file, path)?;
    Ok(file)
}

fn digest(file: &mut File) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

impl Pins {
    fn open(story: &Path) -> io::Result<Self> {
        let mut pins = Self {
            directories: vec![directory(story)?],
            files: Vec::new(),
            slots: BTreeSet::new(),
            hashes: BTreeMap::new(),
        };
        for slot in fs::read_dir(story)? {
            let slot = slot?;
            let dir = slot.path();
            pins.directories.push(directory(&dir)?);
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                let mut file = read_pin(&path)?;
                let relative = PathBuf::from(slot.file_name()).join(entry.file_name());
                pins.hashes.insert(relative, digest(&mut file)?);
                pins.files.push(file);
            }
            pins.slots.insert(dir);
        }
        Ok(pins)
    }

    fn confirm(&self, story: &Path) -> io::Result<()> {
        for (name, expected) in &self.hashes {
            if digest(&mut read_pin(&story.join(name))?)? != *expected {
                return Err(io::Error::other("Original save content changed"));
            }
        }
        Ok(())
    }
}

fn rows(inventory: &Value) -> io::Result<&[Value]> {
    inventory["saves"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other("Missing inventory"))
}

fn manifest(row: &Value) -> io::Result<Value> {
    let entries = row["modules"]
        .as_array()
        .filter(|entries| !entries.is_empty())
        .ok_or_else(|| io::Error::other("Missing module list"))?;
    let mut modules = Vec::new();
    for entry in entries {
        if !entry["uuid"].is_string() || !entry["version64"].is_string() {
            return Err(io::Error::other("Missing module identity"));
        }
        modules.push(json!({"uuid":entry["uuid"],"version64":entry["version64"]}));
    }
    Ok(json!({"slot":row["slot"],"date":row["date"],"campaign":row["campaign"],"modules":modules}))
}

fn baseline(inventory: &Value, slot: &str) -> io::Result<Value> {
    let rows = rows(inventory)?;
    let source = rows
        .iter()
        .find(|row| row["slot"] == slot)
        .ok_or_else(|| io::Error::other("Source slot not in this profile"))?;
    // Only exercise normal, multi-save campaigns. A custom ruleset may use a
    // single save even without the HonourMode filename.
    if !source["campaign"].is_string()
        || source["kind"] != "quick"
        || !source["difficulty"]
            .as_array()
            .is_some_and(|d| d.contains(&json!("RulesetLarian")))
        || rows
            .iter()
            .any(|row| row["campaign"] == source["campaign"] && row["kind"] == "honour")
    {
        return Err(io::Error::other("Expected a standard multi-save campaign"));
    }
    manifest(source)
}

impl Session<'_> {
    fn current(&self) -> io::Result<()> {
        if launch::current(self.view)? != (self.id.to_owned(), self.target.pid()) {
            return Err(io::Error::other("Wrong session or renderer"));
        }
        Ok(())
    }

    pub(super) fn run(&self, inactive: bool, check_only: bool) -> io::Result<()> {
        if profiles::view(self.root)? != profile::resolve(self.view)? {
            return Err(io::Error::other("Wrong profile"));
        }
        self.current()?;
        let player = Container::reopen(self.root)?.player();
        let story = profile::resolve(&player.join("PlayerProfiles/Public/Savegames/Story"))?;
        let pins = Pins::open(&story)?;
        let old = self
            .source
            .map(|slot| baseline(&list_saves(self.root, &|_| Ok(()))?, slot))
            .transpose()?;
        let dir = profile::resolve(&self.view.join("Sessions"))?;
        let marker = dir.join(self.id).with_extension("saved");
        let watch = Notification::watch(&dir, false)?;
        let changes = Notification::watch(&story, true)?;
        if marker.try_exists()? || !marker.with_extension("ready").try_exists()? {
            return Err(io::Error::other("Expected a fresh, ready test session"));
        }
        self.current()?;
        println!(
            "{}",
            json!({"session":self.id,"existing":pins.slots.len(),"sha256":pins.hashes,"source":old})
        );
        if check_only {
            return Ok(());
        }
        // Keep the existing campaign protected even when the save times out,
        // the worker fails or a late quicksave rotation runs during shutdown.
        let pid = self.target.pid();
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(handle) };
        let post = || {
            self.current()?;
            send(self.target, pid, "f5")
        };
        let result = if inactive {
            self.target.on_inactive_desktop(self.id, post)
        } else {
            post()
        }
        .and_then(|_| self.observe(&pins, &marker, watch, changes, old.as_ref()));
        if self.source.is_some() {
            if let Err(error) = &result {
                eprintln!("Quicksave did not qualify. {error}");
            }
            println!("Holding existing slots until renderer {pid} exits.");
            let _ = io::stdout().flush();
            if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
                return Err(io::Error::last_os_error());
            }
        }
        pins.confirm(&story)?;
        println!("{}", json!({"verified_original_files":pins.files.len()}));
        result
    }

    fn observe(
        &self,
        pins: &Pins,
        marker: &Path,
        watch: Notification,
        changes: Notification,
        old: Option<&Value>,
    ) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !marker.try_exists()? {
            self.current()?;
            watch.wait(deadline)?;
        }
        // The Save → Running events can precede the final LSV rename.
        loop {
            self.current()?;
            let inventory = list_saves(self.root, &|_| Ok(()))?;
            let saves = rows(&inventory)?;
            if saves.len() > pins.slots.len() + 1
                || !pins.slots.iter().all(|path| {
                    saves
                        .iter()
                        .any(|row| row["path"].as_str().map(Path::new) == Some(path))
                })
            {
                return Err(io::Error::other("Unexpected change to save inventory"));
            }
            if let Some(new) = saves.iter().find(|row| {
                row["path"]
                    .as_str()
                    .is_some_and(|p| !pins.slots.contains(Path::new(p)))
                    && row["date"].is_string()
                    && row["campaign"].is_string()
            }) {
                if new["kind"] != "quick"
                    || old.is_some_and(|row| row["campaign"] != new["campaign"])
                {
                    return Err(io::Error::other("Unexpected save kind or campaign"));
                }
                let new = manifest(new)?;
                let matches = old.map(|row| row["modules"] == new["modules"]);
                self.current()?;
                println!(
                    "{}",
                    json!({"session":self.id,"new":new,"ordered_modules_equal":matches})
                );
                return Ok(());
            }
            changes.wait(deadline)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_archives_and_thumbnails_stay_read_only_while_new_slots_are_created() -> io::Result<()> {
        let story = std::env::temp_dir().join(format!("save-guard-{}", std::process::id()));
        let old = story.join("Тав__QuickSave_0");
        let new = story.join("Тав__QuickSave_1");
        fs::create_dir(&story)?;
        fs::create_dir(&old)?;
        let archive = old.join("QuickSave_0.lsv");
        let preview = old.join("QuickSave_0.WebP");
        fs::write(&archive, b"old")?;
        fs::write(&preview, b"preview")?;
        let writer = File::options().write(true).open(&archive)?;
        assert!(Pins::open(&story).is_err());
        drop(writer);
        let pins = Pins::open(&story)?;
        assert_eq!(pins.files.len(), 2);
        for path in [&archive, &preview] {
            assert!(fs::write(path, b"overwritten").is_err());
            assert!(fs::remove_file(path).is_err());
            assert!(fs::rename(path, old.join("other")).is_err());
        }
        assert!(fs::rename(&old, &new).is_err());
        fs::create_dir(&new)?;
        fs::write(new.join("QuickSave_1.lsv"), b"new")?;
        pins.confirm(&story)?;
        drop(pins);
        fs::remove_dir_all(story)
    }

    #[test]
    fn source_must_be_a_standard_campaign_and_module_versions_are_exact() {
        let mut inventory = json!({"saves":[{
            "slot":"test","campaign":"story","kind":"quick","difficulty":["DifficultyMedium","RulesetLarian"],
            "modules":[{"uuid":"one","version64":"145241946983300916"},{"uuid":"two","version64":"36028797018963968"}]
        }]});
        let old = baseline(&inventory, "test").unwrap();
        assert!(baseline(&inventory, "other").is_err());
        inventory["saves"][0]["modules"][0]["version64"] = json!("145241946983300917");
        assert_ne!(old, baseline(&inventory, "test").unwrap());
        inventory["saves"][0]["difficulty"] = json!(["DifficultyHonour"]);
        assert!(baseline(&inventory, "test").is_err());
    }
}
