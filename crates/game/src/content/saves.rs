//! Inspect complete LSV slots without extracting the level or story payloads.
use super::*;
use crate::{
    appcontainer::Container,
    mods::{SavedModule, saved_modules},
};
use archive::{Archive, MAX};
use modules::{Module, builtin, version};
use slots::archive_path;
use std::{fs::File, io::Read};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[cfg(feature = "frame-research")]
use gatekit_session::saves::archive_digest;
pub(super) use gatekit_session::saves::metadata;
use gatekit_session::saves::{campaign, shared, stamp};
/// Read the archive selected by a verified launch. This identifies an
/// input to a measurement, never an observed in-game load or transaction.
#[cfg(feature = "frame-research")]
pub struct StudySave {
    pub sha256: String,
    path: PathBuf,
    version: String,
}

#[cfg(feature = "frame-research")]
impl StudySave {
    pub fn confirm(&self) -> io::Result<()> {
        if stamp(&shared(&self.path)?)? != self.version {
            return Err(fail("The startup save changed during measurement"));
        }
        Ok(())
    }
}

#[cfg(feature = "frame-research")]
pub fn slot_digest(root: &Path, name: &str) -> io::Result<StudySave> {
    let ac = Container::reopen(root)?;
    snapshot_input(&SaveSource::new(&ac.player())?, name)
}

#[cfg(feature = "frame-research")]
fn snapshot_input(story: &SaveSource, name: &str) -> io::Result<StudySave> {
    let folder = story.slot(name)?;
    let _guard = crate::player::hold_route(&folder)?;
    let path = archive_path(&folder)?;
    let mut file = shared(&path)?;
    let version = stamp(&file)?;
    let sha256 = format!("{:x}", archive_digest(&mut file)?);
    let sample = StudySave {
        sha256,
        path,
        version,
    };
    sample.confirm()?;
    Ok(sample)
}

#[cfg(all(test, feature = "frame-research"))]
#[test]
fn study_input_hashes_the_archive_and_detects_replacement() -> io::Result<()> {
    let root = std::env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("study-save-{}", std::process::id()));
    fs::create_dir(&root)?;
    let result = (|| {
        let player = profile::resolve(&root)?;
        let story = player.join("PlayerProfiles/Public/Savegames/Story");
        let slot = story.join("Control");
        fs::create_dir_all(&slot)?;
        let input = SaveSource::new(&player)?;
        let path = slot.join("fixture.lsv");
        fs::write(&path, b"control data")?;
        let first = snapshot_input(&input, "Control")?;
        assert_eq!(first.sha256, crate::digest(&path)?);
        first.confirm()?;
        fs::write(&path, b"replaced archive")?;
        assert!(first.confirm().is_err());
        assert_ne!(first.sha256, snapshot_input(&input, "Control")?.sha256);
        fs::write(slot.join("other.lsv"), b"ambiguous")?;
        assert!(snapshot_input(&input, "Control").is_err());
        assert!(snapshot_input(&input, "../Control").is_err());
        Ok(())
    })();
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)?;
    result
}

pub(super) fn campaign_slots(story: &Path, id: &str, step: Step<'_>) -> io::Result<Vec<String>> {
    if !valid_uuid(id) {
        return Err(fail("Choose a known campaign ID"));
    }
    let mut selection = Vec::new();
    for path in entries(story)? {
        if !checked(&path)?.is_dir() {
            continue;
        }
        step(&path.file_name().unwrap().to_string_lossy())?;
        let group = archive_path(&path)
            .and_then(|p| Archive::open(&p)?.read("meta.lsf"))
            .and_then(|data| lsf::decode(&data))
            .and_then(|nodes| Ok(campaign(metadata(&nodes)?)));
        if let Ok(Some(group)) = group
            && group.eq_ignore_ascii_case(id)
        {
            selection.push(
                path.file_name()
                    .unwrap()
                    .to_str()
                    .ok_or_else(|| fail("Invalid slot name"))?
                    .into(),
            );
        }
    }
    Ok(selection)
}

pub(crate) fn thumb(archive: &Archive) -> Option<String> {
    let mut names = archive.names().filter(|n| {
        ["webp", "png", "jpg"]
            .iter()
            .any(|ext| extension(Path::new(n), ext))
    });
    let name = names.next()?;
    names.next().is_none().then(|| name.to_owned())
}
fn sidecar(path: &Path) -> Option<PathBuf> {
    ["webp", "png", "jpg"]
        .into_iter()
        .map(|e| path.with_extension(e))
        .find(|p| p.is_file())
}
pub(super) fn image(path: &Path) -> io::Result<Vec<u8>> {
    if let Some(p) = sidecar(path) {
        let file = crate::profile_shot::pin(&p, false)?;
        crate::validate_private_handle(&file, &p)?;
        if file.metadata()?.len() > MAX as u64 {
            return Err(fail("Oversized save preview"));
        }
        let mut bytes = Vec::new();
        file.take(MAX as u64).read_to_end(&mut bytes)?;
        return Ok(bytes);
    }
    let mut data = Archive::open(path)?;
    let name = thumb(&data).ok_or_else(|| fail("This save has no unique preview image"))?;
    data.read(&name)
}

pub(crate) struct Snapshot {
    pub(crate) path: PathBuf,
    pub archive: Archive,
    pub version: String,
}

impl Snapshot {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = archive_path(dir)?;
        let file = shared(&path)?;
        let version = Self::key(&file, &path)?;
        Ok(Self {
            path,
            archive: Archive::from_file(file)?,
            version,
        })
    }
    fn key(file: &File, path: &Path) -> io::Result<String> {
        let mut key = stamp(file)?;
        if let Some(side) = sidecar(path) {
            key.push('/');
            key.push_str(&stamp(&shared(&side)?)?);
        }
        Ok(key)
    }
    pub fn confirm(&self) -> io::Result<()> {
        if Self::key(&shared(&self.path)?, &self.path)? != self.version {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Save changed while reading",
            ));
        }
        Ok(())
    }
    pub fn preview(&mut self) -> io::Result<Vec<u8>> {
        if let Some(path) = sidecar(&self.path) {
            let mut result = Vec::new();
            shared(&path)?
                .take(MAX as u64 + 1)
                .read_to_end(&mut result)?;
            if result.len() > MAX {
                return Err(fail("Oversized save preview"));
            }
            return Ok(result);
        }
        let name = thumb(&self.archive).ok_or_else(|| fail("Save has no unique preview"))?;
        self.archive.read(&name)
    }
}

pub(crate) fn module_comparison(root: &Path, saved: &[SavedModule<'_>]) -> io::Result<Vec<Value>> {
    let mods = library::available(root, &|_| Ok(()))?;
    Ok(compare(saved, &mods, &mut Vec::new()))
}

fn compare(
    modules: &[SavedModule<'_>],
    mods: &BTreeMap<String, Module>,
    issues: &mut Vec<String>,
) -> Vec<Value> {
    let mut reported = Vec::new();
    for module in modules {
        let id = &module.uuid;
        let name = module.name;
        let required = module.version64;
        let selected = mods.get(id);
        let status = match selected {
            _ if builtin(id) => "base",
            None => "missing",
            Some(m) if m.ambiguous => "ambiguous provider",
            Some(m) if !m.enabled => "disabled",
            Some(m) if m.version64 != required => "version mismatch",
            _ => "active",
        };
        if !matches!(status, "base" | "active") {
            issues.push(format!("{name}: {status}"))
        }
        reported.push(json!({
            "uuid":id,"name":name,"folder":module.folder,"version":version(required),"version64":required,"status":status,
            "installed":selected.filter(|m|!m.ambiguous).map(|m|&m.version)
        }));
    }
    reported
}

#[test]
fn distinguishes_unavailable_disabled_and_mismatched_versions() {
    let mut modules = Vec::new();
    let mut mods = BTreeMap::new();
    for i in 0..4 {
        let id = format!("41f18580-f123-4816-9ac3-d84f3caf120{i}");
        modules.push(SavedModule {
            uuid: id.to_ascii_lowercase(),
            version64: "36028797018963968",
            name: "HonourX",
            folder: "HonourX",
        });
        if i > 0 {
            let v = if i == 2 {
                "72057594037927936"
            } else {
                "36028797018963968"
            };
            mods.insert(
                id,
                Module {
                    enabled: i > 1,
                    version64: v.into(),
                    version: version(v),
                    ..Module::default()
                },
            );
        }
    }
    for id in [
        "767D0062-D82C-279C-E16B-DFEE7FE94CDD",
        "b77b6210-ac50-4cb1-a3d5-5702fb9c744c",
    ] {
        modules.push(SavedModule {
            uuid: id.to_ascii_lowercase(),
            version64: "36028797018963968",
            name: "HonourX",
            folder: "HonourX",
        });
    }
    // A third-party module with the same display name still needs its PAK.
    let mut issues = Vec::new();
    let rows = compare(&modules, &mods, &mut issues);
    assert_eq!(rows[0]["status"], "missing");
    assert_eq!(rows[1]["status"], "disabled");
    assert_eq!(rows[2]["status"], "version mismatch");
    assert_eq!(rows[2]["version"], "1.0.0.0");
    assert_eq!(rows[2]["installed"], "2.0.0.0");
    assert_eq!(rows[3]["status"], "active");
    assert_eq!(rows[4]["status"], "base");
    assert_eq!(rows[5]["status"], "base");
    assert_eq!(issues.len(), 3);
}

fn kind(name: &str, save_type: Option<&str>) -> &'static str {
    if name.eq_ignore_ascii_case("HonourMode") {
        return "honour";
    }
    match save_type {
        Some("0") => return "manual",
        Some("1") => return "quick",
        Some("2") => return "auto",
        _ => {}
    }
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("quicksave_") || lower.starts_with("quicksave ") {
        "quick"
    } else if lower.starts_with("autosave_") || lower.starts_with("autosave ") {
        "auto"
    } else {
        "manual"
    }
}

#[test]
fn recorded_save_type_precedes_filename_guess() {
    assert_eq!(kind("AutoSave_1", Some("0")), "manual");
    assert_eq!(kind("Custom name", Some("1")), "quick");
    assert_eq!(kind("Custom name", Some("2")), "auto");
    assert_eq!(kind("QuickSave_0", None), "quick");
}

fn play_time(value: &str) -> Option<String> {
    // TimeStamp stores the journal clock. The game's save browser deducts
    // its initial 5,760 seconds before formatting the elapsed duration.
    const CLOCK_START: u32 = 5_760;
    let stamp = value.parse::<u32>().ok()?;
    if stamp == u32::MAX {
        return None;
    }
    let s = stamp.checked_sub(CLOCK_START)?;
    Some(format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60))
}

#[test]
fn play_time_removes_the_initial_journal_clock() {
    assert_eq!(play_time("5760").as_deref(), Some("0:00:00"));
    assert_eq!(play_time("5815").as_deref(), Some("0:00:55"));
    assert_eq!(play_time("9410").as_deref(), Some("1:00:50"));
    assert_eq!(play_time("5759"), None);
    assert_eq!(play_time("4294967295"), None);
}

pub(super) fn icon_names(tree: &[lsf::Node]) -> Vec<Option<&str>> {
    tree.iter()
        .filter(|node| {
            node.name == "CharacterMetaData"
                && node.parent.is_some_and(|i| tree[i].name == "PartyMetaData")
        })
        .map(|node| node.attrs.get("CharacterIconID").map(String::as_str))
        .take(65)
        .collect()
}

pub(super) fn party(tree: &[lsf::Node], info: &Value, leader: &str) -> Vec<Value> {
    let characters = info["Active Party"]["Characters"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let icons = icon_names(tree);
    let mut members=characters
        .iter()
        .take(64)
        .enumerate()
        .map(|(i, character)| {
            let icon = if icons.len() == characters.len() {
                icons[i]
            } else {
                None
            };
            json!({"origin":character["Origin"],"class":character["Classes"][0]["Main"],
            "party_index":i,"experience":character["Experience Points (Total)"],
            "level":character["Level"],"race":character["Race"],"icon":icon,"subregion":character["Subregion"]})
        })
        .collect::<Vec<_>>();
    // Retain the party order after moving a uniquely identified avatar.
    // LeaderName may be localized even when Origin uses the internal name.
    let unique = |matches: fn(&Value, &str) -> bool| {
        let mut indices = members
            .iter()
            .enumerate()
            .filter(|(_, member)| matches(member, leader));
        let (index, _) = indices.next()?;
        indices.next().is_none().then_some(index)
    };
    let index = unique(|m, name| !name.is_empty() && m["origin"] == name).or_else(|| {
        unique(|m, _| {
            (m["icon"] == "CustomIconSet" || m["icon"].is_null())
                && matches!(
                    m["origin"].as_str(),
                    Some("Generic" | "DarkUrge" | "Dark Urge")
                )
        })
    });
    if let Some(i) = index {
        members[..=i].rotate_right(1);
    }
    members
}

#[test]
fn active_avatar_precedes_companions_and_keeps_its_icon() {
    let tree = vec![
        lsf::Node {
            name: "PartyMetaData".into(),
            parent: None,
            attrs: BTreeMap::new(),
        },
        lsf::Node {
            name: "CharacterMetaData".into(),
            parent: Some(0),
            attrs: BTreeMap::from([("CharacterIconID".into(), "Gale portrait".into())]),
        },
        lsf::Node {
            name: "CharacterMetaData".into(),
            parent: Some(0),
            attrs: BTreeMap::from([("CharacterIconID".into(), "Astarion portrait".into())]),
        },
        lsf::Node {
            name: "CharacterMetaData".into(),
            parent: Some(0),
            attrs: BTreeMap::from([("CharacterIconID".into(), "CustomIconSet".into())]),
        },
    ];
    let info = json!({"Active Party":{"Characters":[{"Origin":"Gale"},{"Origin":"Astarion"},{"Origin":"Generic","Classes":[{"Main":"Bard"}]}]}});
    let tav = party(&tree, &info, "Тав");
    assert_eq!(tav[0]["class"], "Bard");
    assert_eq!(tav[0]["icon"], "CustomIconSet");
    assert_eq!(tav[1]["origin"], "Gale");
    assert_eq!(tav[2]["origin"], "Astarion");
    let origin = party(&tree, &info, "Astarion");
    assert_eq!(origin[0]["icon"], "Astarion portrait");
    assert_eq!(origin[1]["origin"], "Gale");
    assert_eq!(origin[2]["origin"], "Generic");
    let changed = party(
        &tree,
        &json!({"Active Party":{"Characters":[{"Origin":"Gale"}]}}),
        "Gale",
    );
    assert_eq!(changed.len(), 1);
    assert!(changed[0]["icon"].is_null());
}

fn inspect(
    dir: &Path,
    mods: Option<&BTreeMap<String, Module>>,
    mut row: Value,
) -> io::Result<Value> {
    let mut snapshot = Snapshot::open(dir)?;
    let file = &snapshot.path;
    let data = &mut snapshot.archive;
    let mut issues = Vec::new();
    let tree = lsf::decode(&data.read("meta.lsf")?)?;
    let meta = metadata(&tree)?;
    let info = data
        .read("SaveInfo.json")
        .ok()
        .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
        .unwrap_or(Value::Null);
    let string = |key: &str| meta.get(key).map(String::as_str).filter(|v| !v.is_empty());
    let party = party(&tree, &info, string("LeaderName").unwrap_or_default());
    let first = party.first().unwrap_or(&Value::Null);
    let time = string("SaveTime")
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|n| OffsetDateTime::from_unix_timestamp(n).ok());
    let name = info["Save Name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| file.file_stem()?.to_str())
        .unwrap_or_default();
    let group = campaign(meta);
    if group.is_none() {
        issues.push("Unknown campaign".to_owned());
    }
    row["campaign"] = json!(group);
    row["name"] = json!(name);
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    row["kind"] = json!(kind(stem, string("SaveGameType")));
    row["date"] = json!(time.and_then(|v| v.format(&Rfc3339).ok()));
    row["character"] = json!(string("LeaderName").or_else(|| first["origin"].as_str()));
    row["class"] = first["class"].clone();
    row["party"] = json!(party);
    row["level"] = first["level"].clone();
    row["location"] = json!(
        string("CurrentSubRegion")
            .or_else(|| first["subregion"].as_str().filter(|v| !v.is_empty()))
            .or_else(|| string("Level"))
            .or_else(|| info["Current Level"].as_str())
    );
    row["game_id"] = json!(string("GameID"));
    row["game_version"] = info["Game Version"].clone();
    row["difficulty"] = info["Difficulty"].clone();
    row["play_time"] = json!(string("TimeStamp").and_then(play_time));
    row["preview"] = json!(thumb(data).is_some() || sidecar(file).is_some());
    row["modules"] = match saved_modules(&tree) {
        Ok(Some(saved)) => {
            if let Some(mods) = mods {
                Value::Array(compare(&saved, mods, &mut issues))
            } else {
                let mut modules = compare(&saved, &BTreeMap::new(), &mut Vec::new());
                for m in &mut modules {
                    if m["status"] != "base" {
                        m["status"] = json!("required");
                    }
                }
                Value::Array(modules)
            }
        }
        Ok(None) => {
            issues.push("Save has no module settings".into());
            Value::Null
        }
        Err(error) => {
            issues.push(error.to_string());
            Value::Null
        }
    };
    row["issues"] = json!(issues);
    snapshot.confirm()?;
    row["version_key"] = Value::String(snapshot.version);
    Ok(row)
}

fn inventory(
    story: &Path,
    mods: Option<&BTreeMap<String, Module>>,
    step: Step<'_>,
) -> io::Result<Value> {
    let mut rows = Vec::new();
    for dir in entries(story)? {
        if !checked(&dir)?.is_dir() {
            continue;
        }
        let name = dir.file_name().unwrap().to_string_lossy();
        step(&name)?;
        let mut row = json!({"slot":name,"name":name,"path":dir,"preview":false,"modules":null,"campaign":null});
        match inspect(&dir, mods, row.clone()) {
            Ok(mut row) => {
                let mut bytes = 0;
                for path in entries(&dir)? {
                    bytes += checked(&path)?.len()
                }
                row["bytes"] = json!(bytes);
                rows.push(row)
            }
            Err(e) => {
                if e.kind() == io::ErrorKind::WouldBlock
                    || matches!(e.raw_os_error(), Some(32 | 33))
                {
                    row["pending"] = json!(true);
                }
                row["issues"] = json!([e.to_string()]);
                rows.push(row)
            }
        }
    }
    rows.sort_by(|a, b| {
        b["date"]
            .as_str()
            .cmp(&a["date"].as_str())
            .then_with(|| a["slot"].as_str().cmp(&b["slot"].as_str()))
    });
    let mut groups = Vec::<Value>::new();
    let mut indices = BTreeMap::new();
    for row in &mut rows {
        let Some(id) = row["campaign"].as_str() else {
            continue;
        };
        let index = *indices.entry(id.to_owned()).or_insert_with(|| {
            let name = row["character"].as_str().unwrap_or(id);
            groups.push(json!({"id":id,"name":name,"slots":[]}));
            groups.len() - 1
        });
        groups[index]["slots"]
            .as_array_mut()
            .unwrap()
            .push(row["slot"].clone());
        row["campaign_name"] = groups[index]["name"].clone();
    }
    Ok(json!({"saves":rows,"campaigns":groups}))
}

pub(crate) struct StartupSlot {
    name: String,
    tree: Vec<lsf::Node>,
    // Keep the selected archive stable through potentially long provisioning.
    _archive: Archive,
}

/// The launch worker already holds the profile lock. Use the same date and
/// tie break as the Overview page, even if files were copied out of order.
pub(crate) fn startup_slot(player: &Path, requested: Option<&str>) -> io::Result<StartupSlot> {
    let public = profile::resolve(&player.join("PlayerProfiles/Public"))?;
    // GlobalSwitches starts with this flag set. Only BG3's setup screen
    // clears it. A freshly generated port configuration has no entry.
    if config_enabled(&public, "ShowFirstTimeSetup", true)? {
        return Err(fail(
            "Start with --menu --visible and finish the game's first-time setup.",
        ));
    }
    let root = profile::resolve(&public.join("Savegames/Story"))?;
    let name = match requested {
        Some(slot) => slot.to_owned(),
        None => {
            let saves = inventory(&root, None, &|_| Ok(()))?;
            let latest = &saves["saves"][0];
            if !latest["date"].is_string() {
                return Err(fail("No dated save available in this profile"));
            }
            latest["slot"]
                .as_str()
                .ok_or_else(|| fail("Missing save slot"))?
                .to_owned()
        }
    };
    let unreadable = |error: io::Error| match error.kind() {
        io::ErrorKind::UnexpectedEof => fail(&format!(
            "Save slot {name} is incomplete. Restore a complete copy of the save."
        )),
        _ => fail(&format!(
            "Cannot open save slot {name} in this profile. {error}"
        )),
    };
    let folder = slots::slot(&root, &name).map_err(unreadable)?;
    let file = archive_path(&folder).map_err(unreadable)?;
    let mut archive = Archive::open(&file).map_err(unreadable)?;
    let bytes = archive.read("meta.lsf").map_err(unreadable)?;
    let tree = lsf::decode(&bytes).map_err(unreadable)?;
    metadata(&tree).map_err(unreadable)?;
    // SavegameManager checks the packed LSOF version, not the display
    // version in SaveInfo.json. Direct startup precedes its indexed lookup.
    let version = u64::from_le_bytes(archive::bytes(&bytes, 8)?);
    if !(0x0200_0004_8000_014b..=0x0204_0000_0000_02bc).contains(&version) {
        return Err(fail(&format!(
            "Incompatible save format {version:#x}. Review the save in BG3."
        )));
    }
    Ok(StartupSlot {
        name,
        tree,
        _archive: archive,
    })
}

impl StartupSlot {
    // Check the actual deployment including any project mappings. The worker
    // holds both leases here, so re-opening the library would deadlock.
    pub(crate) fn confirm(
        self,
        player: &Path,
        packages: &[crate::packages::Package],
    ) -> io::Result<String> {
        let public = profile::resolve(&player.join("PlayerProfiles/Public"))?;
        let mut issues = Vec::new();
        // A missing table makes no dependency assertion. When one is
        // present, validate every row before trusting its requirements.
        let Some(saved) = saved_modules(&self.tree)? else {
            return Ok(self.name);
        };
        compare(&saved, &BTreeMap::new(), &mut issues);
        if !issues.is_empty() {
            let settings = modules::settings(&public.join("modsettings.lsx"))?;
            let active = crate::mods::selected(&settings)?;
            let mut mods = BTreeMap::new();
            let mut add = |mut m: Module| {
                m.enabled = active.iter().any(|(id, _)| *id == m.uuid);
                m.ambiguous = mods.contains_key(&m.uuid);
                mods.insert(m.uuid.clone(), m);
            };
            // GKM modules are mounted by Host, so the physical Mods
            // directory alone cannot explain the deployed modsettings.
            for package in packages.iter().filter(|p| p.source().is_file()) {
                modules::projected(package.source())?
                    .into_iter()
                    .for_each(&mut add);
            }
            for path in entries(&player.join("Mods"))? {
                if !extension(&path, "pak") {
                    continue;
                }
                validate_writable_file(&path)?;
                if let Ok(list) = modules::inspect(&path, &mut Vec::new()) {
                    list.into_iter().for_each(&mut add);
                }
            }
            issues.clear();
            compare(&saved, &mods, &mut issues);
            if !issues.is_empty() {
                return Err(fail(&format!(
                    "Review the save in BG3 before starting directly. {}",
                    issues.join(", ")
                )));
            }
        }
        Ok(self.name)
    }
}

pub fn list_saves(root: &Path, step: Step<'_>) -> io::Result<Value> {
    let ac = Container::reopen(root)?;
    let story = profile::resolve(&ac.player().join("PlayerProfiles/Public/Savegames/Story"))?;
    let mods = (crate::profiles::status(root)?["state"] == "stopped")
        .then(|| library::available(root, step))
        .transpose()?;
    inventory(&story, mods.as_ref(), step)
}

/// Read only the compact metadata from each archive. Filesystem timestamps
/// cannot identify the latest save after a copy, move or import.
pub fn latest_save(root: &Path, step: Step<'_>) -> io::Result<Value> {
    let ac = Container::reopen(root)?;
    let story = profile::resolve(&ac.player().join("PlayerProfiles/Public/Savegames/Story"))?;
    let mut latest = None;
    for dir in entries(&story)? {
        if !checked(&dir)?.is_dir() {
            continue;
        }
        step(&dir.file_name().unwrap().to_string_lossy())?;
        let date = || -> io::Result<Option<i64>> {
            let mut slot = Snapshot::open(&dir)?;
            let nodes = lsf::decode(&slot.archive.read("meta.lsf")?)?;
            let time = metadata(&nodes)?
                .get("SaveTime")
                .and_then(|v| v.parse().ok())
                .filter(|&stamp| OffsetDateTime::from_unix_timestamp(stamp).is_ok());
            slot.confirm()?;
            Ok(time)
        };
        match date() {
            Ok(Some(t)) if latest.as_ref().is_none_or(|&(prev, _)| t > prev) => {
                latest = Some((t, dir))
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || matches!(e.raw_os_error(), Some(32 | 33)) =>
            {
                return Err(e);
            }
            _ => {}
        }
    }
    match latest {
        None => Ok(json!({"saves":[]})),
        Some((_, dir)) => {
            let name = dir.file_name().unwrap().to_string_lossy();
            let row = inspect(&dir, None, json!({"slot":name,"path":dir}))?;
            Ok(json!({"saves":[row]}))
        }
    }
}
