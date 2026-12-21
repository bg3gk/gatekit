//! Protect every prior slot during F5 and compare the two LSV manifests.
//!
//! For a loaded test campaign use
//! `test-keys VIEW PID save-check --inactive SESSION --new-slot PROFILE --from SLOT`.
//! Check the source against the launch result, then replace `save-check` with
//! `f5` exactly once. Wait for the new slot and the module comparison. Stop
//! the matching session normally while the guard still holds the old slots.
//! The guard releases its pins after verifying the hashes at renderer exit.
use super::{Notification, Target, send_key};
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

    fn new_slot<'a>(&self, saves: &'a [Value]) -> io::Result<Option<&'a Value>> {
        let mut previous: BTreeSet<_> = self.slots.iter().map(PathBuf::as_path).collect();
        let mut added = None;
        for row in saves {
            let path = Path::new(
                row["path"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("Missing slot path"))?,
            );
            if previous.remove(path) {
                continue;
            }
            if self.slots.contains(path) || added.is_some() {
                return Err(io::Error::other("Ambiguous save inventory"));
            }
            added = Some(row);
        }
        if !previous.is_empty() {
            return Err(io::Error::other("Previous save slot disappeared"));
        }
        Ok(added.filter(|row| {
            row["pending"] != true && row["date"].is_string() && row["campaign"].is_string()
        }))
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
        || !matches!(source["kind"].as_str(), Some("quick" | "manual"))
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
        let mut pressed = false;
        let mut post = || {
            self.current()?;
            send_key(self.target, pid, "f5", &mut pressed)
        };
        let posted = if inactive {
            self.target.on_inactive_desktop(self.id, post)
        } else {
            post()
        };
        // A quicksave may finish after the observation window closes.
        let result =
            posted.and_then(|_| self.observe(&pins, &marker, watch, changes, old.as_ref()));
        if pressed && !pins.slots.is_empty() && (self.source.is_some() || result.is_err()) {
            if let Err(error) = &result {
                eprintln!("Quicksave did not qualify. {error}");
            }
            println!(
                "Holding existing slots until renderer {pid} exits. Stop this test session normally from another terminal."
            );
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
        let start = Instant::now();
        let deadline = start + Duration::from_secs(60);
        while !marker.try_exists()? {
            self.current()?;
            watch.wait(
                deadline,
                "No paired Save to Running marker for this session",
            )?;
        }
        self.current()?;
        let marker_ms = start.elapsed().as_millis();
        println!("{}", json!({"session":self.id,"marker_ms":marker_ms}));
        // The Save → Running events can precede the final LSV rename.
        loop {
            self.current()?;
            let inventory = list_saves(self.root, &|_| Ok(()))?;
            if let Some(new) = pins.new_slot(rows(&inventory)?)? {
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
                    json!({"session":self.id,"new":new,"ordered_modules_equal":matches,
                        "inventory_ms":start.elapsed().as_millis()})
                );
                return Ok(());
            }
            changes.wait(
                deadline,
                "Save marker observed but no new dated campaign slot",
            )?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_key_release_still_requires_save_protection() {
        use crate::{WM_KEYDOWN, WM_KEYUP, key_pair};
        for failure in [WM_KEYDOWN, WM_KEYUP] {
            let mut pressed = false;
            let result = key_pair(&mut pressed, |event| {
                if event == failure {
                    Err(io::Error::other("posting failed"))
                } else {
                    Ok(())
                }
            });
            assert!(result.is_err());
            assert_eq!(pressed, failure == WM_KEYUP);
        }
    }

    #[test]
    fn slot_must_be_new_unique_and_readable() -> io::Result<()> {
        let pins = Pins {
            directories: Vec::new(),
            files: Vec::new(),
            slots: BTreeSet::from([PathBuf::from("old")]),
            hashes: BTreeMap::new(),
        };
        let old = json!({"path":"old","date":"before","campaign":"one"});
        let mut rows = vec![old.clone()];
        assert!(pins.new_slot(&rows)?.is_none());
        rows.push(json!({"path":"new"}));
        assert!(pins.new_slot(&rows)?.is_none());
        rows[1] = json!({"path":"new","date":"after","campaign":"one","pending":true});
        assert!(pins.new_slot(&rows)?.is_none());
        rows[1]["pending"] = json!(false);
        assert_eq!(pins.new_slot(&rows)?, Some(&rows[1]));
        assert!(pins.new_slot(&rows[1..]).is_err());
        rows.push(old);
        assert!(pins.new_slot(&rows).is_err());
        rows[2] = json!({"path":"also-new"});
        assert!(pins.new_slot(&rows).is_err());
        Ok(())
    }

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
        let watch = Notification::watch(&story, false)?;
        let error = watch.wait(Instant::now(), "missing slot").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "missing slot");
        drop(watch);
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
        inventory["saves"][0]["kind"] = json!("unknown");
        assert!(baseline(&inventory, "test").is_err());
        inventory["saves"][0]["kind"] = json!("manual");
        assert_eq!(old, baseline(&inventory, "test").unwrap());
        inventory["saves"]
            .as_array_mut()
            .unwrap()
            .push(json!({"campaign":"story","kind":"honour"}));
        assert!(baseline(&inventory, "test").is_err());
        inventory["saves"].as_array_mut().unwrap().pop();
        inventory["saves"][0]["modules"][0]["version64"] = json!("145241946983300917");
        assert_ne!(old, baseline(&inventory, "test").unwrap());
        inventory["saves"][0]["difficulty"] = json!(["DifficultyHonour"]);
        assert!(baseline(&inventory, "test").is_err());
    }
}
