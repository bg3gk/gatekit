//! Display names are mutable. Only verified profile roots enter game operations.
mod registry;
pub use registry::resolve;
pub(crate) use registry::selector;
pub(crate) use registry::{Registry, settings_lock};

use crate::{Job, icons};
use gatekit_game::{self as game, appcontainer::Container, player, profile, profiles};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
};

pub(crate) fn random() -> io::Result<u64> {
    getrandom::u64().map_err(|e| io::Error::other(e.to_string()))
}
pub(crate) fn atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    profiles::write_private(path, data)
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub group: String,
    pub notes: String,
    pub favorite: bool,
    pub seed: u64,
    pub custom_icon: bool,
    pub vanilla: bool,
    pub renderer: String,
    pub hidden: bool,
    pub sound: bool,
    pub skip_intro: bool,
    pub achievements: bool,
    pub gamepad: bool,
    #[serde(rename = "continue")]
    pub resume: bool,
    pub save: String,
    pub level: String,
}
impl Profile {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.name.trim().is_empty()
            || self.name.chars().any(char::is_control)
            || self.name.len() > 512
            || self.notes.len() > 65536
            || !registry::is_id(&self.id)
            || !matches!(self.renderer.as_str(), "dx11" | "vulkan")
            || self.resume as u8 + (!self.save.is_empty()) as u8 + (!self.level.is_empty()) as u8
                > 1
        {
            return Err(io::Error::other(
                "Invalid profile name, identity, renderer or launch target",
            ));
        }
        if !self.save.is_empty() {
            game::project::component(&self.save)?;
        }
        Ok(())
    }
    pub(crate) fn write(&self, root: &Path) -> io::Result<()> {
        self.validate()?;
        atomic(
            &root.join("profile.toml"),
            toml::to_string_pretty(self)
                .map_err(io::Error::other)?
                .as_bytes(),
        )
    }
}
#[derive(clap::Args)]
pub struct Changes {
    #[arg(long)]
    renderer: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    group: Option<String>,
    #[arg(long)]
    notes: Option<String>,
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    favorite: Option<bool>,
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    vanilla: Option<bool>,
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    hidden: Option<bool>,
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    sound: Option<bool>,
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    skip_intro: Option<bool>,
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    achievements: Option<bool>,
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    gamepad: Option<bool>,
    #[arg(long, group = "target")]
    menu: bool,
    #[arg(long = "continue", group = "target")]
    resume: bool,
    #[arg(long, group = "target")]
    save: Option<String>,
    #[arg(long, group = "target")]
    level: Option<String>,
}
impl Changes {
    pub fn apply(self, p: &mut Profile) -> io::Result<()> {
        macro_rules! set {($($field:ident),*)=>{$(if let Some(value)=self.$field {p.$field=value;})*}}
        set!(
            renderer,
            notes,
            favorite,
            vanilla,
            hidden,
            sound,
            skip_intro,
            achievements,
            gamepad
        );
        if let Some(group) = self.group {
            p.group = group.trim().to_owned();
            if !p.group.is_empty() {
                crate::layout::check_name(&p.group)?;
            }
        }
        if self.menu || self.resume || self.save.is_some() || self.level.is_some() {
            p.resume = self.resume;
            p.save = self.save.unwrap_or_default();
            p.level = self.level.unwrap_or_default();
        }
        p.validate()
    }
}
pub(crate) fn read_settings(path: &Path, limit: u64) -> io::Result<String> {
    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    game::validate_private_handle(&file, path)?;
    if file.metadata()?.len() > limit {
        return Err(io::Error::other(format!(
            "Settings too large: {}",
            path.display()
        )));
    }
    let mut data = String::new();
    file.read_to_string(&mut data)?;
    Ok(data)
}
pub fn read(root: &Path) -> io::Result<Profile> {
    let data = read_settings(&root.join("profile.toml"), 256 << 10)?;
    let mut p: Profile = toml::from_str(&data).map_err(io::Error::other)?;
    p.validate()?;
    p.id.make_ascii_lowercase();
    Ok(p)
}
pub(crate) fn settings() -> io::Result<PathBuf> {
    player::directory(&profiles::home()?, "Settings")
}
pub fn list(layout_only: bool, quick: bool, job: &Job) -> io::Result<Value> {
    let mut profiles = vec![];
    let mut issues = vec![];
    let mut unavailable = vec![];
    let mut offline = vec![];
    let registry = Registry::load()?;
    let roots = registry.roots()?;
    let cancelled = job.cancelled;
    let read_row = |path: &PathBuf| {
        profiles::resolve_workspace(path).and_then(|root| {
            let p = registry.checked(&root)?;
            if !layout_only {
                return inspect(&root, p, false, quick);
            }
            // Sidebar operations never need to inventory mods, enumerate running
            // modules or lease a profile outside the category being edited.
            let ac = Container::reopen(&root)?;
            let last = last_run(&ac);
            Ok(
                json!({"id":p.id,"group":p.group,"favorite":p.favorite,"name":p.name,
                "workspace":ac.name(),
                "last_run":last.map_or(0,|(stamp,_)|stamp/1_000_000_000)}),
            )
        })
    };
    // Keep small libraries on the calling thread. Only parallelize passive
    // snapshots. A layout edit or full inventory retains its normal order.
    let read_group = |paths: &[PathBuf]| -> io::Result<Vec<_>> {
        paths
            .iter()
            .map(|path| {
                if cancelled.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
                }
                Ok(read_row(path))
            })
            .collect()
    };
    let rows = if quick && roots.len() >= 32 {
        std::thread::scope(|scope| -> io::Result<Vec<_>> {
            let mut tasks = vec![];
            for paths in roots.chunks(roots.len().div_ceil(4)) {
                tasks.push(
                    std::thread::Builder::new().spawn_scoped(scope, move || read_group(paths))?,
                );
            }
            let mut rows = Vec::with_capacity(roots.len());
            for task in tasks {
                rows.extend(
                    task.join()
                        .map_err(|_| io::Error::other("Catalog read failed"))??,
                );
            }
            Ok(rows)
        })?
    } else {
        read_group(&roots)?
    };
    let mut seen = BTreeMap::<_, usize>::new();
    for row in rows.iter().flatten() {
        *seen
            .entry(row["id"].as_str().unwrap().to_owned())
            .or_default() += 1;
    }
    for (path, row) in roots.into_iter().zip(rows) {
        match row {
            Ok(v) if seen[v["id"].as_str().unwrap()] > 1 => {
                issues.push(format!(
                    "{}: Duplicate profile ID {}",
                    path.display(),
                    v["id"]
                ));
                unavailable.push(path);
            }
            Ok(v) => profiles.push(v),
            Err(e) => {
                // Only a successful explicit removal releases a registered ID.
                if let Some(id) = registry.owner(&path) {
                    offline.push(json!({"id":id, "root":path, "offline":true,
                        "name":path.file_name().and_then(|v| v.to_str()).unwrap_or(id)}));
                    unavailable.push(path.clone());
                } else if path.try_exists().ok() != Some(false)
                    || !path.parent().is_some_and(Path::is_dir)
                {
                    unavailable.push(path.clone());
                }
                issues.push(format!("{}: {e}", path.display()));
            }
        }
    }
    profiles.sort_by_key(|v| {
        (
            !v["favorite"].as_bool().unwrap_or(false),
            std::cmp::Reverse(v["last_run"].as_u64()),
            v["name"].as_str().unwrap_or("").to_lowercase(),
        )
    });
    let mut data =
        json!({"profiles":profiles,"issues":issues,"unavailable":unavailable,"offline":offline});
    if quick {
        data["home"] = json!(profiles::home()?);
    }
    Ok(data)
}

pub fn info(root: &Path, detail: bool) -> io::Result<Value> {
    inspect(root, read(root)?, detail, false)
}

fn inspect(root: &Path, p: Profile, detail: bool, quick: bool) -> io::Result<Value> {
    let mut out = serde_json::to_value(&p)?;
    let ac = Container::reopen(root)?;
    out["workspace"] = json!(ac.name());
    out["player"] = json!(ac.player());
    out["game"] = json!(profile::recorded_source(root)?);
    out["root"] = json!(root);
    out["icon"] = json!(root.join("GateKit/avatar.png"));
    let status = profiles::status_in(&ac)?;
    let stopped = status["state"] == "stopped";
    if !stopped {
        out["session"] = status.clone()
    } else {
        out["session"] = Value::Null;
    }
    let last = last_run(&ac);
    out["last_run"] = json!(last.as_ref().map_or(0, |(stamp, _)| stamp / 1_000_000_000));
    // File modification times change when folders move or evidence is exported.
    // Match the outcome to the same session's immutable completion record.
    out["last_outcome"] = json!(match last {
        None => "never".to_owned(),
        Some((_, path)) => {
            let end = path.with_extension("exit");
            if path.with_extension("timeout").is_file() {
                "timeout".into()
            } else if game::checked(&end).is_ok_and(|m| m.len() < 32768)
                && let Ok(data) = fs::read_to_string(end)
            {
                data.lines()
                    .find_map(|l| l.strip_prefix("kind="))
                    .unwrap_or("unknown")
                    .to_owned()
            } else if stopped {
                "interrupted".into()
            } else {
                "active".into()
            }
        }
    });
    out["last_crash"] = json!(out["last_outcome"] == "crash");
    if status["relink_pending"] == true {
        // The two installation records can disagree until recovery. Keep
        // the profile selectable without inspecting a partial game view.
        out["relink_pending"] = true.into();
        return Ok(out);
    }
    if quick {
        return Ok(out);
    }
    let installation =
        game::installation::profile_info(root).unwrap_or_else(|e| json!({"error": e.to_string()}));
    let source = installation["source"].as_str().map(Path::new);
    out["build"] = installation["build"].clone();
    crate::inventory::describe(root, &ac, source, &p, &mut out, detail)?;
    if detail {
        // Counting shared bytes also checks the original archives.
        if stopped && source.is_some() {
            out["usage"] = profiles::usage(root)?;
        }
        out["achievements_status"] = json!(if p.vanilla {
            "Controlled by BG3 and external loaders"
        } else if !p.achievements {
            "Use the game's normal rules"
        } else {
            "Requested for modded play. Steam availability is checked separately."
        });
        if status["achievements_status"].is_string() {
            out["achievements_status"] = status["achievements_status"].clone();
        }
    }
    out["installation"] = installation;
    Ok(out)
}

fn last_run(ac: &Container) -> Option<(u64, PathBuf)> {
    fs::read_dir(ac.base().join("GameView/Workspace/Sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let stamp = path
                .file_name()?
                .to_str()?
                .strip_prefix("gatekit-run-")?
                .strip_suffix(".start")?
                .split_once('-')?
                .0
                .parse::<u64>()
                .ok()?;
            Some((stamp, path))
        })
        .max_by_key(|(stamp, _)| *stamp)
}

/// Keep the selected profile at its verified path until the game layer
/// has acquired both leases and published the new installation.
pub fn relink(selector: &str, game: &Path) -> io::Result<Value> {
    let (root, _route) = registry::resolve_pinned(selector)?;
    let mut result = profiles::relink(&root, game)?;
    if let Some(warning) = crate::desktop::installation_message(&result["installation"]) {
        result["warning"] = warning.into();
    }
    Ok(result)
}

pub fn modify(
    name: &str,
    edit: impl FnOnce(&Path, &mut Profile) -> io::Result<()>,
) -> io::Result<Value> {
    let root = resolve(name)?;
    let guard = profiles::Access::lock(&root)?;
    let mut p = Registry::load()?.checked(&root)?;
    edit(&root, &mut p)?;
    p.write(&root)?;
    drop(guard);
    info(&root, false)
}
pub fn attach(path: &Path) -> io::Result<Value> {
    let root = profiles::open(&std::path::absolute(path)?.to_string_lossy())?;
    let _route = player::hold_route(&root)?;
    let _lock = settings_lock("profiles.lock")?;
    Registry::load()?.attach(&root, &read(&root)?.id)?;
    drop(_lock);
    info(&root, false)
}

// Only call after create_container has reserved a new, private directory.
// Keep that exact directory pinned until publication or verified rollback.
fn initialize<T>(root: &Path, populate: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let route = player::hold_route(root)?;
    let result = populate();
    if let Err(error) = &result {
        let rollback = (|| {
            let guard = profile::lock(root)?;
            game::validate_tree(root, true)?;
            drop(guard);
            drop(route);
            fs::remove_dir_all(root)
        })();
        if let Err(cleanup) = rollback {
            return Err(io::Error::new(
                cleanup.kind(),
                format!("{error}. Cannot clean up {}: {cleanup}", root.display()),
            ));
        }
    }
    result
}

pub fn create(name: &str, game: Option<&Path>, vanilla: bool, job: &Job) -> io::Result<Value> {
    job.step("Checking the installation")?;
    let display = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("Choose a profile name"))?;
    let p = Profile {
        id: format!("{:016x}{:016x}", random()?, random()?),
        name: display.into(),
        group: String::new(),
        notes: String::new(),
        favorite: false,
        seed: 0,
        custom_icon: false,
        vanilla,
        renderer: "dx11".into(),
        hidden: false,
        sound: true,
        skip_intro: true,
        achievements: true,
        gamepad: false,
        resume: false,
        save: String::new(),
        level: String::new(),
    };
    p.validate()?;
    Registry::load()?.vacant(&profiles::named(name)?)?;
    let created = profiles::create_container(name, game)?;
    let root = profile::resolve(Path::new(created["root"].as_str().unwrap()))?;
    initialize(&root, || {
        let _guard = profile::lock(&root)?;
        job.step("Creating profile icon")?;
        player::directory(&root, "GateKitMods")?;
        player::directory(&root.join("GateKit"), "Player")?;
        icons::refresh(&root, &p)?;
        job.step("Saving profile settings")?;
        p.write(&root)
    })?;
    attach(&root)
}

pub fn folder(name: &str, folder: &str) -> io::Result<Value> {
    let root = resolve(name)?;
    let ac = Container::reopen(&root)?;
    let dest = match folder {
        "root" => root,
        "mods" => ac.player().join("Mods"),
        "packages" => root.join("GateKitMods"),
        "saves" => ac.player().join("PlayerProfiles/Public/Savegames/Story"),
        "logs" => {
            if ac.base().join("GameView/Workspace").is_dir() {
                profiles::view(&root)?.join("Game/bin")
            } else {
                root.join("Sessions")
            }
        }
        "incidents" => {
            let location = if ac.base().join("GameView/Workspace").is_dir() {
                profiles::view(&root)?
            } else {
                root
            };
            player::directory(&location, "Incidents")?
        }
        _ => return Err(io::Error::other("Unknown profile folder")),
    };
    let path = profile::resolve(&dest)?;
    open_folder(&path)?;
    Ok(json!({"path":path}))
}

pub(crate) fn open_folder(path: &Path) -> io::Result<()> {
    let _pins = player::hold_route(path)?;
    Command::new("explorer.exe")
        .arg(path.to_string_lossy().trim_start_matches(r"\\?\"))
        .spawn()?;
    Ok(())
}

fn copy(source: &Path, target: &Path, job: &Job) -> io::Result<()> {
    if !source.try_exists()? {
        return Ok(());
    }
    let meta = game::checked(source)?;
    if meta.is_dir() {
        if !target.try_exists()? {
            fs::create_dir_all(target)?;
        }
        game::checked(target)?;
        for item in fs::read_dir(source)? {
            let item = item?;
            copy(&item.path(), &target.join(item.file_name()), job).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("Cannot copy {}: {e}", item.path().display()),
                )
            })?;
        }
    } else {
        if job.cancelled.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Copy cancelled"));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut input = File::open(source)?;
        game::validate_private_handle(&input, source)?;
        let mut dest = File::create_new(target)?;
        // The source view's exclusive lease also blocks a zero-byte EOF
        // probe on Windows. The lock file has no transferable state.
        if source.ends_with("GameView/Workspace/session.lock") && input.metadata()?.len() == 0 {
            return Ok(());
        }
        use std::io::Read;
        use std::os::windows::fs::FileTimesExt;
        loop {
            if job.cancelled.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Copy cancelled"));
            }
            if io::copy(&mut Read::take(&mut input, 8 << 20), &mut dest)? == 0 {
                break;
            }
        }
        // BG3 sorts saves by their file times. The intro placeholder is
        // identified by its creation time, including after a volume change.
        dest.set_times(
            fs::FileTimes::new()
                .set_created(meta.created()?)
                .set_modified(meta.modified()?),
        )?;
        dest.sync_all()?;
        drop(dest);
        if game::digest(source)? != game::digest(target)? {
            return Err(io::Error::other("Profile copy changed in transit"));
        }
    }
    Ok(())
}
// The AppContainer identity and both renderer rules are tied to the old
// path. Even one rule left by a partial change must be removed there.
fn require_network_disabled(root: &Path) -> io::Result<()> {
    crate::firewall::manage_container(root, "remove")?;
    let status = crate::firewall::network(root, "status")?;
    if status["present"] == true {
        crate::firewall::retire_network(root)?;
        return check_network_status(root, &crate::firewall::network(root, "status")?);
    }
    check_network_status(root, &status)
}

fn check_network_status(root: &Path, status: &Value) -> io::Result<()> {
    match status["present"].as_bool() {
        Some(false) => Ok(()),
        Some(true) => Err(io::Error::other(format!(
            "Before moving or deleting this profile, disable its LAN rules with gatekit -p \"{}\" network disable",
            root.display()
        ))),
        None => Err(io::Error::other("Cannot verify this profile's LAN rules")),
    }
}

fn retire(root: &Path, id: &str) -> io::Result<()> {
    if read(root)?.id != id {
        return Err(io::Error::other("Profile changed before deletion"));
    }
    let parent = root
        .parent()
        .ok_or_else(|| io::Error::other("Missing profile parent"))?;
    let retired = parent.join(format!(".gatekit-retiring-{id}"));
    fs::rename(root, &retired)
        .map_err(|e| io::Error::new(e.kind(), format!("Cannot retire {}: {e}", root.display())))?;
    // The renamed root can no longer be acquired by its former catalog path.
    let result = (|| {
        let _lock = profile::lock(&retired)?;
        game::validate_tree(&retired, true)?;
        if read(&retired)?.id != id {
            return Err(io::Error::other("Profile identity changed"));
        }
        Ok::<_, io::Error>(())
    })();
    if let Err(e) = result {
        fs::rename(&retired, root)?;
        return Err(e);
    }
    fs::remove_dir_all(&retired)
}
pub fn delete(name: &str, confirm: bool) -> io::Result<Value> {
    if !confirm {
        return Err(io::Error::other(
            "Use --confirm to permanently delete this profile including its saves",
        ));
    }
    let root = resolve(name)?;
    let guard = profiles::Access::lock(&root)?;
    let _index = settings_lock("profiles.lock")?;
    let registry = Registry::load()?;
    let p = registry.checked(&root)?;
    require_network_disabled(&root)?;
    game::validate_tree(&root, true)?;
    drop(guard);
    retire(&root, &p.id)?;
    registry.publish(&p.id, None)?;
    Ok(json!({"deleted":root,"id":p.id}))
}
pub fn duplicate(
    name: &str,
    target: &str,
    settings: bool,
    mods: bool,
    saves: bool,
    moving: bool,
    job: &Job,
) -> io::Result<Value> {
    let root = resolve(name)?;
    let guard = profiles::Access::lock(&root)?;
    let source = Registry::load()?.checked(&root)?;
    let game = profile::verify(&root)?;
    let old = Container::reopen(&root)?;
    if moving {
        // Unknown data under the identity-specific Windows tree cannot be
        // remapped safely. Keep the source intact until it has been reviewed.
        for item in fs::read_dir(root.join("AC"))? {
            if item?.path() != old.base() {
                return Err(io::Error::other("Unexpected profile identity folder"));
            }
        }
        for item in fs::read_dir(old.base())? {
            let item = item?;
            if !matches!(
                item.file_name().to_str(),
                Some("Home" | "Code" | "GameView" | "owner.txt")
            ) {
                return Err(io::Error::other(format!(
                    "Review private data before moving: {}",
                    item.path().display()
                )));
            }
        }
        if !Path::new(target).is_absolute() {
            return Err(io::Error::other("Move requires an absolute destination"));
        }
        game::validate_tree(&root, true)?;
    }
    job.step("Reserving profile folder")?;
    Registry::load()?.vacant(&profiles::named(target)?)?;
    let created = profiles::create_container(target, Some(&game))?;
    let dest = profile::resolve(Path::new(created["root"].as_str().unwrap()))?;
    let (p, dest_lease) = initialize(&dest, || {
        let lease = profiles::Access::lock(&dest)?;
        let new = Container::reopen(&dest)?;
        let mut p = source.clone();
        if moving {
            job.step("Moving private files")?;
            for entry in fs::read_dir(&root)? {
                let item = entry?;
                if matches!(
                    item.file_name().to_str(),
                    Some(
                        "AC" | "workspace.id"
                            | "profile.toml"
                            | "session.lock"
                            | "shared-install.txt"
                    )
                ) {
                    continue;
                }
                copy(&item.path(), &dest.join(item.file_name()), job)?;
            }
            // The package name under AppData changes with the new Windows identity.
            for entry in fs::read_dir(old.home())? {
                let item = entry?;
                if item.file_name() != "AppData" {
                    copy(&item.path(), &new.home().join(item.file_name()), job)?;
                }
            }
            fn home_tree(
                dir: &Path,
                src: &Container,
                dst: &Container,
                job: &Job,
            ) -> io::Result<()> {
                for item in fs::read_dir(dir)? {
                    let item = item?;
                    let path = item.path();
                    if game::checked(&path)?.is_dir() {
                        home_tree(&path, src, dst, job)?;
                    } else {
                        let relative = path.strip_prefix(src.home()).unwrap();
                        let mut target = dst.home().to_owned();
                        for part in relative.iter() {
                            if part == src.name() {
                                target.push(dst.name());
                            } else {
                                target.push(part)
                            }
                        }
                        copy(&path, &target, job)?;
                    }
                }
                Ok(())
            }
            home_tree(&old.home().join("AppData"), &old, &new, job)?;
            for (folder, writable) in [("GameView", true), ("Code", false)] {
                let from = old.base().join(folder);
                if from.exists() {
                    let to = new.base().join(folder);
                    new.create_directory(&to, writable)?;
                    copy(&from, &to, job)?;
                }
            }
        } else {
            p.id = format!("{:016x}{:016x}", random()?, random()?);
            p.name = dest.file_name().unwrap().to_string_lossy().into_owned();
            p.favorite = false;
            if !settings {
                p.hidden = false;
                p.gamepad = false;
                p.skip_intro = true;
                p.sound = true;
                p.achievements = true;
                p.renderer = "dx11".into();
                p.resume = false;
                p.level.clear();
                p.save.clear();
            }
            if !saves {
                p.resume = false;
                p.save.clear();
            }
            p.seed = 0;
            p.custom_icon = false;
            icons::refresh(&dest, &p)?;
            let (from, to) = (old.player(), new.player());
            if settings {
                job.step("Copying settings")?;
                for path in [
                    "graphicSettings.lsx",
                    "PlayerProfiles/playerprofiles8.lsf",
                    "PlayerProfiles/Public/profile8.lsf",
                    "PlayerProfiles/Public/config.lsf",
                ] {
                    copy(&from.join(path), &to.join(path), job)?;
                }
            }
            if mods {
                job.step("Copying mods and load order")?;
                for path in [
                    "GateKitMods",
                    "GateKit/BG3Mods",
                    "GateKit/Player/packages.json",
                    "GateKit/sources.json",
                ] {
                    copy(&root.join(path), &dest.join(path), job)?;
                }
                let choices = Path::new("GateKit/Player").join(gatekit_session::packages::CHOICES);
                copy(&root.join(&choices), &dest.join(&choices), job)?;
                for (src, path) in game::content::clone_sources(&root)? {
                    copy(&src, &to.join(path), job)?;
                }
            }
            if saves {
                job.step("Copying save slots")?;
                let path = "PlayerProfiles/Public/Savegames";
                copy(&from.join(path), &to.join(path), job)?;
            }
            player::directory(&dest, "GateKitMods")?;
            player::directory(&dest.join("GateKit"), "Player")?;
        }
        job.step("Verifying profile")?;
        // Indexing scans profile.toml even before attachment. Keep a moved
        // profile undiscoverable until its copied private view checks out.
        let dest_lease = if moving {
            drop(lease);
            profiles::usage(&dest)?;
            job.step("Committing profile move")?;
            profiles::Access::lock(&dest)?
        } else {
            lease
        };
        p.write(&dest)?;
        Ok((p, dest_lease))
    })?;
    let index_lock = settings_lock("profiles.lock")?;
    let registry = Registry::load()?;
    if registry.checked(&root)?.id != source.id {
        return Err(io::Error::other("Source profile changed during copy"));
    }
    registry.vacant(&dest)?;
    if moving {
        require_network_disabled(&root)?;
    }
    registry.publish(&p.id, Some(&dest))?;
    drop(old);
    drop(guard);
    if moving && let Err(e) = retire(&root, &source.id) {
        if root.is_dir() {
            registry.publish(&source.id, Some(&root))?;
        }
        return Err(io::Error::other(format!(
            "Move could not retire the previous path. Verified copy preserved at {}. {e}",
            dest.display()
        )));
    }
    drop(index_lock);
    drop(dest_lease);
    info(&dest, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retiring_a_path_requires_removing_even_a_partial_lan_rule_pair() {
        let root = Path::new(r"D:\Player profiles\One");
        for configured in [false, true] {
            let status = json!({"present":true,"configured":configured});
            let error = check_network_status(root, &status).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(r#"gatekit -p "D:\Player profiles\One" network disable"#)
            );
        }
        assert!(check_network_status(root, &json!({"present":false,"blocked":true})).is_ok());
        assert!(check_network_status(root, &json!({"configured":false})).is_err());
    }

    #[test]
    #[ignore = "requires GATEKIT_TEST_GAME and the isolated gpui-actions test home"]
    fn cancel_create_after_icon_before_publication() -> io::Result<()> {
        use crate::Cancellation;
        let target =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/manager-tmp/gpui-actions");
        let home = PathBuf::from(std::env::var_os("GATEKIT_HOME").expect("Specify a test home"));
        assert_eq!(profile::resolve(&home)?, profile::resolve(&target)?);
        let profiles = profiles::directory()?;
        assert!(fs::read_dir(&profiles)?.next().is_none());
        let game =
            PathBuf::from(std::env::var_os("GATEKIT_TEST_GAME").expect("Specify the installation"));
        let cancel = Cancellation::default();
        let notify = |label: String| {
            if label == "Saving profile settings" {
                assert!(profiles.join("Cancelled/GateKit/profile.ico").is_file());
                cancel.cancel();
            }
        };
        let job = Job {
            send: &notify,
            cancelled: &cancel,
        };
        let result = create("Cancelled", Some(&game), true, &job);
        assert!(cancel.is_cancelled());
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(fs::read_dir(&profiles)?.next().is_none());
        assert!(Registry::load()?.roots()?.is_empty());
        Ok(())
    }

    #[test]
    fn cancellation_removes_only_the_idle_reservation() -> io::Result<()> {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
            .join("manager-tmp");
        fs::create_dir_all(&parent)?;
        let home = profile::resolve(&parent)?.join(format!("reservation-{:016x}", random()?));
        fs::create_dir(&home)?;
        let root = home.join("New");
        fs::create_dir(&root)?;
        fs::write(root.join("workspace.id"), format!("{:016x}", random()?))?;
        fs::write(root.join("session.lock"), [])?;
        let held = profile::lock(&root)?;
        let cancelled = || Err::<(), _>(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        assert_eq!(
            initialize(&root, cancelled).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(root.join("session.lock").is_file());
        drop(held);
        let result = initialize(&root, || {
            let _guard = profile::lock(&root)?;
            fs::create_dir(root.join("GateKit"))?;
            fs::write(root.join("GateKit/avatar.png"), b"partial")?;
            cancelled()
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(fs::read_dir(&home)?.next().is_none());
        fs::remove_dir(home)
    }
}
