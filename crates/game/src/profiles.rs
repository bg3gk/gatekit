//! Portable manager configuration and private profile storage.
use crate::{
    appcontainer::{Container, shared_source},
    checked, fail, installation, profile, validate_writable_file,
};
use gatekit_packages::path::component;
use serde::{Deserialize, Serialize};
mod activation;
pub use activation::Activation;
pub(crate) use activation::digest as renderer_target;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

/// Resolve a portable home without initializing it during a read-only lookup.
pub fn home_path() -> io::Result<PathBuf> {
    let p = env::var_os("GATEKIT_HOME")
        .map(PathBuf::from)
        .or_else(|| env::current_exe().ok()?.parent().map(Path::to_owned))
        .ok_or_else(|| fail("Cannot resolve the portable GateKit folder"))?;
    if !p.is_absolute() {
        return Err(fail("GATEKIT_HOME must be absolute"));
    }
    for parent in p.ancestors().filter(|p| p.exists()) {
        checked(parent)?;
    }
    Ok(p)
}

pub fn default_root() -> io::Result<PathBuf> {
    Ok(home_path()?.join("Profiles"))
}

pub fn home() -> io::Result<PathBuf> {
    let p = home_path()?;
    fs::create_dir_all(&p)?;
    profile::resolve(&p)
}
pub fn directory() -> io::Result<PathBuf> {
    let dir = home()?.join("Profiles");
    fs::create_dir_all(&dir)?;
    checked(&dir)?;
    Ok(dir)
}

/// Verify the drive before canonicalization can hide a substituted path.
/// Keep this separate from parsing registrations so an absent volume only
/// affects the profiles on that volume. Never persist a resolved device name.
pub fn local_volume(path: &Path) -> io::Result<String> {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, QueryDosDeviceW,
    };

    fn first(buffer: &[u16]) -> &[u16] {
        &buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())]
    }
    fn device(name: &str) -> io::Result<Vec<u16>> {
        let name: Vec<_> = name.encode_utf16().chain([0]).collect();
        let mut buffer = [0u16; 2048];
        // The first entry identifies the current mapping. Others may be stale.
        if unsafe { QueryDosDeviceW(name.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(first(&buffer).to_vec())
    }
    // Windows mount-point names require a trailing backslash even when
    // the CLI used forward slashes or the route is already verbatim.
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(fail("Expected a local profile drive"));
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return Err(fail("Expected a local profile drive"));
    };
    let name = [letter as u16, b':' as u16, b'\\' as u16, 0];
    let mut format = [0u16; 32];
    let mut id = [0u16; 64];
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    // Both buffers are local to the calls and lengths are in UTF-16 units.
    unsafe {
        if !path.is_absolute()
            || !matches!(GetDriveTypeW(name.as_ptr()), DRIVE_FIXED | DRIVE_REMOVABLE)
        {
            return Err(fail("Expected an available local profile drive"));
        }
        if GetVolumeNameForVolumeMountPointW(name.as_ptr(), id.as_mut_ptr(), id.len() as u32) == 0
            || GetVolumeInformationW(
                name.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                format.as_mut_ptr(),
                format.len() as u32,
            ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    let volume = String::from_utf16(first(&id)).map_err(io::Error::other)?;
    let alias = volume
        .strip_prefix(r"\\?\")
        .and_then(|v| v.strip_suffix('\\'))
        .ok_or_else(|| fail("Expected a profile volume name"))?;
    check_volume(
        first(&format),
        &device(alias)?,
        &device(&format!("{}:", letter as char))?,
    )?;
    Ok(volume)
}

fn check_volume(format: &[u16], volume: &[u16], drive: &[u16]) -> io::Result<()> {
    if !format.iter().copied().eq("NTFS".encode_utf16()) {
        return Err(fail("Choose an NTFS drive for the profile"));
    }
    if volume.is_empty() || volume != drive {
        return Err(fail("Choose a profile path without a substituted drive"));
    }
    Ok(())
}

pub fn resolve_workspace(path: &Path) -> io::Result<PathBuf> {
    local_volume(path)?;
    profile::resolve(path)
}

pub fn named(name: &str) -> io::Result<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || path.file_name().is_none()
            || path.file_name().is_some_and(|v| {
                v.to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with(".gatekit-")
            })
            || matches!(name.rsplit(['/', '\\']).next(), Some("." | ".."))
        {
            return Err(fail(
                "Choose an absolute local profile directory below a drive root",
            ));
        }
        for part in path.components().skip(2) {
            let Component::Normal(value) = part else {
                return Err(fail("Profile paths cannot contain traversal components"));
            };
            component(value.to_str().ok_or_else(|| fail("Invalid profile path"))?)?;
        }
        return Ok(path.to_owned());
    }
    component(name)?;
    if name.to_ascii_lowercase().starts_with(".gatekit-") {
        return Err(fail("Reserved profile name"));
    }
    Ok(default_root()?.join(name))
}
pub fn open(name: &str) -> io::Result<PathBuf> {
    open_player(name).map(|(root, _)| root)
}

pub(crate) fn open_player(name: &str) -> io::Result<(PathBuf, Container)> {
    let path = named(name)?;
    local_volume(&path)?;
    if !path.is_dir() {
        return Err(fail(&format!(
            "Profile {name:?} not found. Use gatekit profile create {name}"
        )));
    }
    let path = profile::resolve(&path)?;
    for file in ["workspace.id", "shared-install.txt", "session.lock"] {
        validate_writable_file(&path.join(file))?;
    }
    let container = Container::reopen(&path)?;
    Ok((path, container))
}

pub fn create_container(name: &str, game: Option<&Path>) -> io::Result<Value> {
    let root = named(name)?;
    local_volume(&root)?;
    let game = match game {
        Some(game) => profile::resolve(game)?,
        None => profile::resolve(&Game::get()?.path)?,
    };
    // A workspace owns settings and packages before the first launch.
    installation::inspect(&game)?;
    if !Path::new(name).is_absolute() {
        directory()?;
    }
    profile::create_workspace(&game, &root)?;
    let _lock = profile::lock(&root)?;
    let ac = Container::open(&root)?;
    Ok(json!({"created":name,"root":root,"game":game,"player":ac.player()}))
}

fn named_root(root: &Path) -> io::Result<PathBuf> {
    let root = resolve_workspace(root)?;
    if Container::from_view(&root)?.is_some() {
        return Err(fail(
            "Select the named profile, not its container installation view",
        ));
    }
    Ok(root)
}

fn private_view(base: &Path) -> io::Result<Option<PathBuf>> {
    match fs::symlink_metadata(base.join("GameView")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => {
            result?;
            profile::resolve(&base.join("GameView"))?;
        }
    }
    let view = base.join("GameView/Workspace");
    match fs::symlink_metadata(&view) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => {
            other?;
        }
    }
    if profile::resolve(&view)? != view {
        return Err(fail("Unexpected container installation view"));
    }
    for name in ["workspace.id", "session.lock"] {
        validate_writable_file(&view.join(name))?;
    }
    Ok(Some(view))
}

fn installed_view(root: &Path, base: &Path) -> io::Result<Option<PathBuf>> {
    if installation::relink::pending(root)? {
        return Err(fail(
            "Interrupted installation change. Repeat profile refresh or relink to recover.",
        ));
    }
    let Some(view) = private_view(base)? else {
        return Ok(None);
    };
    // Compare the installation route, not the old image hashes. Refresh
    // must still be possible after the store has updated the renderer.
    let source = installation::source(&view)?;
    if profile::recorded_source(root)? != source || profile::recorded_source(&view)? != source {
        return Err(fail("Container view belongs to a different installation"));
    }
    Ok(Some(view))
}

fn not_provisioned() -> io::Error {
    fail("The container installation view is not provisioned. Launch this profile first.")
}

pub(crate) fn lock_view(root: &Path, base: &Path) -> io::Result<(Option<PathBuf>, Option<File>)> {
    let view = installed_view(root, base)?;
    let lease = view.as_deref().map(profile::lock).transpose()?;
    Ok((view, lease))
}

pub(crate) fn existing_view(root: &Path) -> io::Result<Option<PathBuf>> {
    let root = named_root(root)?;
    let ac = Container::reopen(&root)?;
    installed_view(&root, ac.base())
}

/// Read-only resolution for status and capture, including while BG3 is running.
pub fn view(root: &Path) -> io::Result<PathBuf> {
    existing_view(root)?.ok_or_else(not_provisioned)
}

/// Per-package Host storage is below the private view's Player state.
pub use gatekit_session::packages::PACKAGE_DATA;

/// Resolve an existing PROFILE_ROOT. Never initialize an unlaunched package
/// or fall back to its installation, the Manager state, or another workspace.
pub fn package_settings(root: &Path, id: &str) -> io::Result<Option<PathBuf>> {
    if !gatekit_sdk::valid_package_id(id) {
        return Err(fail("Invalid package identity"));
    }
    let Some(view) = existing_view(root)? else {
        return Ok(None);
    };
    let mut path = view.join("GateKit/Player").join(PACKAGE_DATA);
    path.extend(id.split('/'));
    match crate::player::hold_route(&path) {
        Ok(_pins) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn status(root: &Path) -> io::Result<Value> {
    status_in(&Container::reopen(&named_root(root)?)?)
}

/// Reuse the pinned owner and storage routes of a verified catalog entry.
/// The workspace always owns `AC/<identity>` in the container layout.
pub fn status_in(ac: &Container) -> io::Result<Value> {
    let root = ac
        .base()
        .ancestors()
        .nth(2)
        .ok_or_else(|| fail("Missing container owner"))?;
    let pending = installation::relink::pending(root)?;
    let view = if pending {
        private_view(ac.base())?
    } else {
        installed_view(root, ac.base())?
    };
    let mut status = match &view {
        Some(view) => crate::launch::status(view),
        None => Ok(json!({"state":"stopped"})),
    }?;
    if status["state"] == "stopped" && profile::launching(root)? {
        status["state"] = json!("starting");
    }
    if pending {
        status["relink_pending"] = json!(true);
    }
    if status["pid"].is_number()
        && let Some(view) = view
        && let Some(record) = Activation::read(root)
        && record.confirmed_in(&view, &status)
    {
        status["achievements_status"] = json!(record.ready.achievements_status);
        status["loaded"] = json!(record.ready.loaded);
    }
    Ok(status)
}

/// Work on the same two resources and in the same lock order as Player.
/// The named workspace can be free while its game and view lease survive.
pub struct Access {
    pub root: PathBuf,
    pub player: PathBuf,
    pub(crate) view: Option<PathBuf>,
    _view: Option<File>,
    _workspace: File,
    _routes: Vec<File>,
}

impl Access {
    pub fn lock(root: &Path) -> io::Result<Self> {
        Self::acquire(root, None)
    }

    fn acquire(
        root: &Path,
        operation: Option<installation::relink::Operation>,
    ) -> io::Result<Self> {
        let root = named_root(root)?;
        let mut routes = gatekit_session::hold_route(&root)?;
        let workspace = profile::lock(&root)?;
        let container = Container::reopen(&root)?;
        let player = container.player();
        routes.extend(gatekit_session::hold_route(&player)?);
        let recovery = match operation {
            Some(op) if installation::relink::pending(&root)? => Some(op),
            _ => None,
        };
        let view = if recovery.is_some() {
            private_view(container.base())?
        } else {
            installed_view(&root, container.base())?
        };
        let mut access = Self {
            root,
            player,
            view: None,
            _workspace: workspace,
            _view: None,
            _routes: routes,
        };
        if let Some(view) = view {
            access.attach(view)?;
        }
        if let Some(op) = recovery {
            installation::relink::recover(&access.root, access.view()?, op)?;
            installed_view(&access.root, container.base())?;
        }
        crate::launch::saves::restore_private(&access.player)?;
        crate::packages::recover(&access.root.join("GateKitMods"))?;
        crate::storage::restore::recover(&access.root)?;
        Ok(access)
    }

    fn attach(&mut self, view: PathBuf) -> io::Result<()> {
        self._routes.extend(gatekit_session::hold_route(&view)?);
        self._view = Some(profile::lock(&view)?);
        self.view = Some(view);
        Ok(())
    }

    /// The first launch creates the view under the workspace lease. A
    /// subsequent launch must retain its existing lease through projection.
    pub(crate) fn provisioned(&mut self, path: &Path) -> io::Result<()> {
        if self.view.is_none() {
            let installed = view(&self.root)?;
            if installed != path {
                return Err(fail("Unexpected provisioned game view"));
            }
            self.attach(installed)?;
        }
        if self.view()? != path {
            return Err(fail("Game view changed during provisioning"));
        }
        Ok(())
    }

    pub(crate) fn view(&self) -> io::Result<&Path> {
        self.view
            .as_deref()
            .filter(|_| self._view.is_some())
            .ok_or_else(not_provisioned)
    }
}

pub(crate) use gatekit_session::publication::{
    closed_artifact, confirm_artifact, new_artifact, publish_private_with,
};
pub use gatekit_session::publication::{
    publish_private, remove_artifact, write_json, write_private,
};
#[derive(Serialize, Deserialize)]
pub struct Game {
    pub path: PathBuf,
}
impl Game {
    pub fn get() -> io::Result<Self> {
        let file = home_path()?.join("Settings/game.json");
        if file.try_exists()? {
            validate_writable_file(&file)?;
            let game: Self = serde_json::from_slice(&fs::read(file)?)?;
            if !game.path.is_absolute() {
                return Err(fail("Expected an absolute game path"));
            }
            Ok(game)
        } else {
            Ok(Self {
                path: match home_path()?.parent() {
                    Some(game)
                        if game.join("bin/bg3.exe").is_file()
                            && game.join("Data/Game.pak").is_file() =>
                    {
                        profile::resolve(game)?
                    }
                    _ => installation::discover()?,
                },
            })
        }
    }
    pub fn select(path: &Path) -> io::Result<Value> {
        let path = profile::resolve(path)?;
        let info = installation::inspect(&path)?;
        write_json(
            &crate::player::directory(&home()?, "Settings")?.join("game.json"),
            &Self { path },
        )?;
        Ok(info)
    }
    pub fn info(&self) -> io::Result<Value> {
        installation::inspect(&self.path)
    }
}
pub fn import(root: &Path, settings: Option<&Path>, save: Option<&Path>) -> io::Result<Value> {
    import_observed(root, settings, save, &|_| Ok(()))
}

pub fn import_observed(
    root: &Path,
    settings: Option<&Path>,
    save: Option<&Path>,
    step: crate::content::Step<'_>,
) -> io::Result<Value> {
    let access = Access::lock(root)?;
    profile::verify(&access.root)?;
    import_into(&access.player, settings, save, step)
}

pub(crate) fn import_into(
    bg: &Path,
    settings: Option<&Path>,
    save: Option<&Path>,
    step: crate::content::Step<'_>,
) -> io::Result<Value> {
    if settings.is_none() && save.is_none() {
        return Err(fail(
            "Provide --settings <BG3 data directory> and/or --save <.lsv or slot directory>",
        ));
    }
    let bg = profile::resolve(bg)?;
    let _private = gatekit_session::hold_route(&bg)?;
    let mut copies = Vec::new();
    if let Some(settings) = settings {
        let dir = profile::resolve(settings)?;
        for name in [
            "graphicSettings.lsx",
            "PlayerProfiles/playerprofiles8.lsf",
            "PlayerProfiles/Public/profile8.lsf",
            "PlayerProfiles/Public/config.lsf",
        ] {
            let source = dir.join(name);
            if source.try_exists()? {
                copies.push((source, bg.join(name)));
            }
        }
        if copies.is_empty() {
            return Err(fail(
                "Expected the Baldur's Gate 3 settings folder containing PlayerProfiles or graphicSettings.lsx",
            ));
        }
    }
    if let Some(save) = save {
        let p = profile::resolve(save)?;
        let (slot, entries) = if p.is_file() {
            // The game needs a matching slot suffix. A loose LSV may be
            // anywhere, including a directory shared by several archives.
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| fail("Invalid archive name"))?;
            let slot = p
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .filter(|name| {
                    name.strip_suffix(stem)
                        .is_some_and(|prefix| prefix.ends_with("__"))
                })
                .unwrap_or(stem);
            (slot, vec![p.clone()])
        } else {
            let slot = p
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| fail("Choose a named save slot"))?;
            let entries = fs::read_dir(&p)?
                .map(|e| e.map(|item| item.path()))
                .collect::<io::Result<Vec<_>>>()?;
            (slot, entries)
        };
        component(slot)?;
        let target =
            profile::resolve(&bg.join("PlayerProfiles/Public/Savegames/Story"))?.join(slot);
        let is_lsv = |p: &Path| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lsv"))
        };
        let archives = entries
            .iter()
            .filter(|path| is_lsv(path))
            .collect::<Vec<_>>();
        let [archive] = archives.as_slice() else {
            return Err(fail("Expected exactly one .lsv in the selected slot"));
        };
        if target.try_exists()? {
            checked(&target)?;
            for existing in fs::read_dir(&target)? {
                let other = existing?.path();
                if is_lsv(&other) && other.file_name() != archive.file_name() {
                    return Err(fail(
                        "This profile already contains another save in the requested slot",
                    ));
                }
            }
        }
        // One archive and at most one image in each supported format.
        // Reject ambiguous names even in case-sensitive source directories.
        let mut formats = std::collections::BTreeSet::new();
        for src in &entries {
            let ext = src
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if src != *archive
                && !(src.file_stem() == archive.file_stem()
                    && matches!(ext.as_str(), "webp" | "png" | "jpg" | "dds"))
            {
                continue;
            }
            if !formats.insert(ext) {
                return Err(fail("Ambiguous save sidecar format"));
            }
            let name = src.file_name().unwrap();
            component(
                name.to_str()
                    .ok_or_else(|| fail("Invalid save file name"))?,
            )?;
            copies.push((src.clone(), target.join(name)));
        }
    }
    let mut todo = Vec::new();
    let mut existing = Vec::new();
    for (src, dst) in copies {
        let _input = gatekit_session::hold_route(src.parent().unwrap())?;
        for a in dst.parent().unwrap().ancestors() {
            if a.try_exists()? {
                checked(a)?;
            }
        }
        let label = src.file_name().unwrap().to_string_lossy();
        let source = crate::profile_shot::pin(&src, false)?;
        let sha = crate::content::hash(&src, step, &label)?;
        if dst.try_exists()? {
            let route = gatekit_session::hold_route(dst.parent().unwrap())?;
            let file = crate::profile_shot::pin(&dst, false)?;
            crate::validate_private_handle(&file, &dst)?;
            if crate::content::hash(&dst, step, &label)? != sha {
                return Err(fail(&format!(
                    "Existing profile file differs: {}",
                    dst.display()
                )));
            }
            existing.push((route, file));
        } else {
            todo.push((source, dst, sha));
        }
    }
    let mut created = Vec::new();
    let mut dirs = Vec::new();
    let mut routes = BTreeMap::new();
    let result = (|| {
        for (source, dst, sha) in todo {
            for parent in dst
                .parent()
                .unwrap()
                .ancestors()
                .take_while(|path| path.starts_with(&bg) && *path != bg)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                if !parent.try_exists()? {
                    fs::create_dir(parent)?;
                    dirs.push(parent.to_owned());
                }
                checked(parent)?;
            }
            let directory = dst.parent().unwrap();
            if !routes.contains_key(directory) {
                routes.insert(
                    directory.to_owned(),
                    gatekit_session::hold_route(directory)?,
                );
            }
            let name = dst.file_name().unwrap().to_string_lossy();
            created.push(crate::content::verified_copy(
                source,
                &dst,
                &sha,
                step,
                &format!("Copying {name}"),
            )?);
        }
        Ok(json!({"imported":created.len(),"root":bg}))
    })();
    if result.is_err() {
        for file in created {
            remove_artifact(file)?;
        }
        drop(routes);
        for dir in dirs.into_iter().rev() {
            checked(&dir)?;
            fs::remove_dir(dir)?;
        }
    }
    result
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Retention {
    pub sessions: usize,
    pub mib: u64,
}
impl Default for Retention {
    fn default() -> Self {
        Self {
            sessions: 20,
            mib: 1024,
        }
    }
}
impl Retention {
    fn get(root: &Path) -> io::Result<Self> {
        checked(&root.join("GateKit"))?;
        let path = root.join("GateKit/retention.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        validate_writable_file(&path)?;
        let limit: Self = serde_json::from_slice(&fs::read(path)?)?;
        if limit.sessions == 0 || limit.mib == 0 {
            return Err(fail("Invalid retention limits"));
        }
        Ok(limit)
    }
    pub fn set(self, root: &Path) -> io::Result<Value> {
        let access = Access::lock(root)?;
        let root = access.view()?;
        if self.sessions == 0 || self.mib == 0 {
            return Err(fail("Choose positive retention limits"));
        }
        checked(&root.join("GateKit"))?;
        write_json(&root.join("GateKit/retention.json"), &self)?;
        Ok(json!(self))
    }
}
fn private_bytes(path: &Path, allocated: &mut u64) -> io::Result<u64> {
    let mut stack = vec![path.to_owned()];
    let mut size = 0;
    while let Some(path) = stack.pop() {
        let meta = checked(&path)?;
        if meta.is_dir() {
            for child in fs::read_dir(path)? {
                stack.push(child?.path());
            }
        } else {
            *allocated = allocated
                .checked_add(crate::private_allocation(&path)?)
                .ok_or_else(|| fail("Allocation size overflow"))?;
            size += meta.len();
        }
    }
    Ok(size)
}

fn count_view(
    root: &Path,
    allocated: &mut u64,
    rows: &mut BTreeMap<String, u64>,
) -> io::Result<u64> {
    let mut archives = 0;
    for item in fs::read_dir(root)? {
        let path = item?.path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name == "Game" {
            checked(&path)?;
            let (loose, shared, data_allocated) = installation::data_sizes(root)?;
            *allocated = allocated
                .checked_add(data_allocated)
                .ok_or_else(|| fail("Allocation size overflow"))?;
            rows.insert("View/Game/Data".into(), loose);
            archives = shared;
            for child in fs::read_dir(path)? {
                let entry = child?;
                if entry.file_name() == "Data" {
                    continue;
                }
                rows.insert(
                    format!("View/Game/{}", entry.file_name().to_string_lossy()),
                    private_bytes(&entry.path(), allocated)?,
                );
            }
        } else {
            rows.insert(format!("View/{name}"), private_bytes(&path, allocated)?);
        }
    }
    Ok(archives)
}

fn count_container(
    root: &Path,
    base: &Path,
    view: Option<&Path>,
    allocated: &mut u64,
    rows: &mut BTreeMap<String, u64>,
) -> io::Result<u64> {
    let mut shared = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_name() == "AC" {
            checked(&path)?;
            for item in fs::read_dir(path)? {
                if item?.path() != base {
                    return Err(fail("Unexpected entry in private profile storage"));
                }
            }
        } else {
            rows.insert(
                format!("Named/{}", entry.file_name().to_string_lossy()),
                private_bytes(&path, allocated)?,
            );
        }
    }
    for entry in fs::read_dir(base)? {
        let path = entry?.path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name != "GameView" {
            rows.insert(name, private_bytes(&path, allocated)?);
            continue;
        }
        checked(&path)?;
        for child in fs::read_dir(path)? {
            let path = child?.path();
            if view == Some(path.as_path()) {
                shared = count_view(&path, allocated, rows)?;
            } else {
                rows.insert(
                    format!("GameView/{}", path.file_name().unwrap().to_string_lossy()),
                    private_bytes(&path, allocated)?,
                );
            }
        }
    }
    Ok(shared)
}

pub fn usage(root: &Path) -> io::Result<Value> {
    let root = named_root(root)?;
    let container = Container::reopen(&root)?;
    let view = installed_view(&root, container.base())?;
    let mut rows = BTreeMap::new();
    let mut allocated = 0;
    let archives = count_container(
        &root,
        container.base(),
        view.as_deref(),
        &mut allocated,
        &mut rows,
    )?;
    let retention = view
        .as_deref()
        .map(Retention::get)
        .transpose()?
        .unwrap_or_default();
    Ok(
        json!({"allocated_bytes":allocated,"private_bytes":rows.values().sum::<u64>(),"shared_bytes":archives,"bytes":rows,"retention":retention,
            "view":view,"player":container.player()}),
    )
}

/// CLI cleanup resolves a named profile. Launcher-side prune already owns
/// the lease for the exact installation view.
pub fn clean(root: &Path, all: bool) -> io::Result<Value> {
    let access = Access::lock(root)?;
    prune(access.view()?, all)
}

fn refresh_view(
    root: &Path,
    view: Option<&Path>,
    requested: Option<&Path>,
    local_view: bool,
) -> io::Result<Value> {
    let old = shared_source(root)?;
    let game = requested
        .map(profile::resolve)
        .transpose()?
        .unwrap_or_else(|| old.clone());
    if old != game {
        return Err(fail(
            "Refresh uses the current installation. Use profile relink to change the game folder.",
        ));
    }
    if let Some(view) = view
        && !installation::Base::read(&view.join("Game"))?.shared_media
    {
        installation::refresh(&game, view, local_view)?;
        let bytes = profile::manifest(&game)?;
        if profile::read_pin(view)? != bytes {
            return Err(fail("The installation changed during refresh"));
        }
        if profile::read_pin(root)? != bytes {
            write_private(&root.join("shared-install.txt"), bytes.as_bytes())?;
        }
    } else {
        installation::relink::apply(root, view, &game, installation::relink::Operation::Refresh)?;
    }
    Ok(
        json!({"refreshed":root.file_name().and_then(|s|s.to_str()),"root":root,"view":view,"game":game}),
    )
}

pub fn refresh(root: &Path, game: Option<&Path>) -> io::Result<Value> {
    let access = Access::acquire(root, Some(installation::relink::Operation::Refresh))?;
    refresh_view(&access.root, access.view.as_deref(), game, false)
}

/// Explicitly replace this workspace's installation. Never consult or update
/// the Manager default. Only the new source needs to be online.
pub fn relink(root: &Path, game: &Path) -> io::Result<Value> {
    let game = std::path::absolute(game)?;
    local_volume(&game)?;
    let game = profile::resolve(&game)?;
    let _route = gatekit_session::hold_route(&game)?;
    let root = named_root(root)?;
    for parent in game.ancestors() {
        if parent == root
            || parent.join("shared-install.txt").try_exists()?
            || parent.join(".gatekit-profile-pending").try_exists()?
        {
            return Err(fail("Profile overlaps the game installation"));
        }
    }
    if root.starts_with(&game) && !profile::player_workspace(&game, &root) {
        return Err(fail("Profile overlaps the game installation"));
    }
    let op = installation::relink::Operation::Relink;
    let access = Access::acquire(&root, Some(op))?;
    profile::verify_layout(&root)?;
    let installation = installation::relink::apply(&root, access.view.as_deref(), &game, op)?;
    Ok(
        json!({"relinked":root.file_name().and_then(|s|s.to_str()),"root":root,"view":access.view,"game":game,"installation":installation}),
    )
}

// Session and capture suffixes use decimal UTC nanoseconds and a PID.
// Worker tickets are independently generated in hexadecimal before the game starts.
fn pair(s: &str, radix: u32) -> Option<(u128, u32)> {
    let (a, b) = s.split_once('-')?;
    if ![a, b].iter().all(|s| s.chars().all(|c| c.is_digit(radix))) {
        return None;
    }
    Some((
        u128::from_str_radix(a, radix).ok()?,
        u32::from_str_radix(b, radix).ok()?,
    ))
}

pub(crate) fn engine_log(kind: &str, name: &str) -> bool {
    let Some((prefix, date)) = name.strip_suffix(".log").and_then(|n| n.split_once('.')) else {
        return false;
    };
    kind == prefix
        && (21..=26).contains(&date.len())
        && date.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 | 13 | 16 | 19 => c == b'-',
            10 => c == b'T',
            _ => c.is_ascii_digit(),
        })
}

#[test]
fn engine_log_fraction_can_omit_leading_zeroes() {
    for fraction in ["0", "12", "88056", "000009"] {
        assert!(engine_log(
            "network",
            &format!("network.2026-12-16T20-46-44-{fraction}.log")
        ));
    }
    for fraction in ["", "-", "abc", "0000000", "..\\x"] {
        assert!(!engine_log(
            "network",
            &format!("network.2026-12-16T20-46-44-{fraction}.log")
        ));
    }
}

// A similarly named directory or export is never a cleanup target. All paths below are
// constructed locally, including file names referenced from a capture manifest.
fn regular(p: &Path) -> io::Result<Option<u64>> {
    match checked(p) {
        Ok(m) if m.is_file() => {
            validate_writable_file(p)?;
            Ok(Some(m.len()))
        }
        Ok(_) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn record(path: &Path, id: &str) -> io::Result<Option<String>> {
    if !matches!(regular(path)?, Some(1..=16384)) {
        return Ok(None);
    }
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(None);
    };
    Ok(
        (text.starts_with(&format!("schema=gatekit.session\nsession={id}\n"))
            && text.ends_with("record_complete=true\n"))
        .then_some(text),
    )
}
fn capture_record(path: &Path, id: &str) -> io::Result<Option<Value>> {
    if !matches!(regular(path)?, Some(1..=1048576)) {
        return Ok(None);
    }
    let Ok(value) = serde_json::from_slice::<Value>(&fs::read(path)?) else {
        return Ok(None);
    };
    Ok((value["session"] == id).then_some(value))
}

#[derive(Default)]
struct Diagnostics {
    files: BTreeMap<PathBuf, u64>,
    dirs: Vec<PathBuf>,
}
impl Diagnostics {
    fn add(&mut self, p: PathBuf) -> io::Result<()> {
        if let Some(n) = regular(&p)? {
            self.files
                .insert(p.clone(), n.max(crate::private_allocation(&p)?));
        }
        Ok(())
    }
    fn captures(&mut self, dir: PathBuf, id: &str) -> io::Result<()> {
        if !dir.try_exists()? || !checked(&dir)?.is_dir() {
            return Ok(());
        }
        for item in fs::read_dir(&dir)? {
            let path = item?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name
                .strip_prefix("clip-")
                .and_then(|n| n.strip_suffix(".gif"))
                .and_then(|s| pair(s, 10))
                .is_some()
            {
                self.add(path)?;
            } else if let Some(s) = name
                .strip_prefix("shot-")
                .and_then(|n| n.strip_suffix(".jpg").or_else(|| n.strip_suffix(".png")))
                && pair(s, 10).is_some()
            {
                self.add(path)?;
            } else if name
                .strip_prefix("series-")
                .and_then(|s| pair(s, 10))
                .is_some()
                && checked(&path)?.is_dir()
            {
                let manifest = path.join("manifest.json");
                let Some(report) = capture_record(&manifest, id)? else {
                    continue;
                };
                let Some(frames) = report["frames"].as_array() else {
                    continue;
                };
                if frames.len() > 1000 || report["count"] != frames.len() {
                    continue;
                }
                for (i, frame) in frames.iter().enumerate() {
                    for ext in ["jpg", "png"] {
                        let filename = format!("{:06}.{ext}", i + 1);
                        if frame["file"] == filename {
                            self.add(path.join(filename))?;
                        }
                    }
                }
                if report["gif"].is_string() {
                    self.add(path.join("replay.gif"))?;
                }
                self.add(manifest)?;
                self.dirs.push(path);
            }
        }
        self.dirs.push(dir);
        Ok(())
    }

    fn collect(root: &Path, id: &str) -> io::Result<Option<Self>> {
        let mut group = Self::default();
        let sessions = root.join("Sessions");
        let path = sessions.join(id);
        let Some(start) = record(&path.with_extension("start"), id)? else {
            return Ok(None);
        };
        let (end, ext) = if let Some(exit) = record(&path.with_extension("exit"), id)? {
            (exit, "exit")
        } else if let Some(error) = record(&path.with_extension("spawn-error"), id)? {
            (error, "spawn-error")
        } else {
            return Ok(None);
        };
        if !end.starts_with(start.trim_end_matches("record_complete=true\n")) {
            return Ok(None);
        }
        group.add(path.with_extension("start"))?;
        group.add(path.with_extension(ext))?;
        let game = path.with_extension("game");
        if record(&game, id)?.is_some() {
            group.add(game)?;
        }
        for flag in ["ready", "stop", "stopping", "timeout", "frame", "saved"] {
            let marker = path.with_extension(flag);
            if regular(&marker)? == Some(0) {
                group.add(marker)?;
            }
        }
        for (key, name) in end.lines().filter_map(|s| s.split_once('=')) {
            if key == "worker_ticket" && pair(name, 16).is_some() {
                for suffix in ["log", "stdout", "stderr"] {
                    use std::os::windows::fs::OpenOptionsExt;
                    use windows_sys::Win32::Storage::FileSystem::{
                        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
                    };
                    let log = sessions.join(format!("worker-{name}.{suffix}"));
                    // A launcher can still be flushing diagnostics after its game exits.
                    if let Ok(handle) = File::options()
                        .read(true)
                        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                        .share_mode(FILE_SHARE_READ)
                        .open(&log)
                    {
                        crate::validate_private_handle(&handle, &log)?;
                        group.files.insert(log, handle.metadata()?.len());
                    }
                }
            } else if let Some(kind @ ("network" | "gold")) = key.strip_suffix("_log")
                && engine_log(kind, name)
            {
                // A helper can outlive the renderer. Keep the entire receipt
                // until the log writer closes so the next prune can retry.
                use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
                let log = root.join("Game/bin").join(name);
                match crate::profile_shot::pin(&log, false) {
                    Ok(handle) => {
                        crate::validate_private_handle(&handle, &log)?;
                        group.files.insert(log, handle.metadata()?.len());
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                        return Ok(None);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        group.captures(root.join("Captures").join(id), id)?;
        Ok(Some(group))
    }
    fn incidents(root: &Path, groups: &mut BTreeMap<(u128, u32), Self>) -> io::Result<()> {
        use crate::incidents::{ATTACHMENTS, MAX_REPORT, SCHEMA, session_id, staging_tag};
        let incidents = root.join("Incidents");
        if !incidents.try_exists()? {
            return Ok(());
        }
        let _route = crate::player::hold_route(&incidents)?;
        for item in fs::read_dir(&incidents)? {
            let item = item?;
            let name = item.file_name();
            let Some(id) = name.to_str() else { continue };
            let Some(session) = session_id(id) else {
                continue;
            };
            let key = pair(session.trim_start_matches("gatekit-run-"), 10).unwrap();
            let folder = item.path();
            if !checked(&folder)?.is_dir() {
                continue;
            }
            let document = folder.join("report.json");
            let pending = folder.join("report.pending");
            let staged = matches!(regular(&pending)?, Some(1..=256))
                && fs::read(&pending)? == staging_tag(id).as_bytes();
            let report = if matches!(regular(&document)?, Some(1..=MAX_REPORT)) {
                serde_json::from_slice::<Value>(&fs::read(&document)?).unwrap_or_default()
            } else {
                Value::Null
            };
            let sealed =
                report["schema"] == SCHEMA && report["id"] == id && report["session"] == session;
            if !staged && !sealed {
                continue;
            }
            // A worker can stop during publication, before writing the exit receipt.
            if !groups.contains_key(&key) && !crate::process_job::can_restore() {
                continue;
            }
            let group = groups.entry(key).or_default();
            if staged {
                group.add(pending)?;
            }
            group.add(document)?;
            group.add(folder.join("report.txt"))?;
            for (field, file) in ATTACHMENTS {
                if !sealed || report[field] == file {
                    group.add(folder.join(file))?;
                }
            }
            group.dirs.push(folder);
        }
        Ok(())
    }
    fn remove(self) -> io::Result<bool> {
        // Keep the completion records until the other files are gone so cleanup can be retried.
        let mut paths: Vec<_> = self.files.into_keys().collect();
        paths.sort_by_key(|p| match p.extension().and_then(|s| s.to_str()) {
            Some("pending") => 5,
            Some("start") => 3,
            Some("exit" | "spawn-error") => 4,
            Some("json") if p.ends_with("report.json") => 2,
            Some("json") => 1,
            _ => 0,
        });
        let mut files = Vec::new();
        for path in paths {
            let Some(file) = closed_artifact(&path) else {
                return Ok(false);
            };
            files.push(file);
        }
        for file in files {
            remove_artifact(file)?;
        }
        for dir in self.dirs {
            if checked(&dir)?.is_dir() && fs::read_dir(&dir)?.next().is_none() {
                fs::remove_dir(dir)?;
            }
        }
        Ok(true)
    }
}

fn artifact_json<T: serde::de::DeserializeOwned + Serialize>(file: &File) -> Option<T> {
    use std::io::Read;
    if file.metadata().ok()?.len() > 4 << 20 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take((4 << 20) + 1).read_to_end(&mut bytes).ok()?;
    let value = serde_json::from_slice(&bytes).ok()?;
    (serde_json::to_vec_pretty(&value).ok()? == bytes).then_some(value)
}

fn interrupted_plans(view: &Path, mods: &Path) -> io::Result<u64> {
    let state = view.join("GateKit/Player");
    if !state.try_exists()? {
        return Ok(0);
    }
    let _route = crate::player::hold_route(&state)?;
    let mut removed = 0;
    for entry in fs::read_dir(&state)? {
        let path = entry?.path();
        if path.extension().is_none_or(|s| s != "plan") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        let Some(file) = closed_artifact(&path) else {
            continue;
        };
        let Some(plan) = artifact_json::<crate::player::Plan>(&file) else {
            continue;
        };
        if plan.session != id
            || plan.state != state
            || plan.mods != mods
            || !["bg3.exe", "bg3_dx11.exe"]
                .iter()
                .any(|name| plan.exe == view.join("Game/bin").join(name))
        {
            continue;
        }
        let report = plan.report();
        match fs::symlink_metadata(&report) {
            Ok(_) => {
                let Some(ready) = closed_artifact(&report) else {
                    continue;
                };
                let Some(r) = artifact_json::<crate::player::Ready>(&ready)
                    .filter(|r| r.session == id && r.pid != 0)
                else {
                    continue;
                };
                let fault = report.with_extension("fault");
                if fault.try_exists()? {
                    let Some(notice) = closed_artifact(&fault) else {
                        continue;
                    };
                    if crate::incidents::Notice::belongs_to(&notice, r.pid)? {
                        removed += remove_artifact(notice)?;
                    }
                }
                removed += remove_artifact(ready)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        removed += remove_artifact(file)?;
    }
    Ok(removed)
}

// Worker stderr starts in the named workspace before a view exists. Only a
// closed log with its own ticket header belongs to this rotation.
fn trim(
    owner: Option<&Path>,
    groups: BTreeMap<(u128, u32), Diagnostics>,
    limit: Retention,
    all: bool,
) -> io::Result<(u64, u64)> {
    use std::io::Read;
    enum Entry {
        Session(Diagnostics),
        Worker(PathBuf),
    }
    let mut entries: Vec<_> = groups
        .into_iter()
        .map(|(id, group)| (id, Entry::Session(group)))
        .collect();
    let sessions = owner.map(|root| root.join("Sessions"));
    let _route = sessions
        .as_deref()
        .map(crate::player::hold_route)
        .transpose()?;
    if let Some(sessions) = sessions {
        for item in fs::read_dir(sessions)? {
            let path = item?.path();
            let Some(ticket) = path
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("worker-"))
                .and_then(|s| s.strip_suffix(".log"))
            else {
                continue;
            };
            let Some(key) = pair(ticket, 16) else {
                continue;
            };
            if format!("{:x}-{:x}", key.0, key.1) == ticket {
                entries.push((key, Entry::Worker(path)));
            }
        }
    }
    entries.sort_by_key(|(id, _)| *id);
    let (mut removed, mut retained, mut count) = (0, 0u64, 0);
    let mut evict = all;
    for ((time, pid), entry) in entries.into_iter().rev() {
        let mut worker = None;
        let len = match &entry {
            Entry::Session(group) => group.files.values().sum::<u64>(),
            Entry::Worker(path) => {
                let Some(mut file) = closed_artifact(path) else {
                    continue;
                };
                let header = format!("GateKit worker {time:x}-{pid:x}\n");
                let mut bytes = vec![0; header.len()];
                if file.read_exact(&mut bytes).is_err() || bytes != header.as_bytes() {
                    continue;
                }
                let len = file.metadata()?.len();
                if len == header.len() as u64 {
                    removed += remove_artifact(file)?;
                    continue;
                }
                worker = Some(file);
                len
            }
        };
        // Keep a contiguous window of the newest complete diagnostics.
        // Once a run exceeds the budget, all older runs expire with it.
        evict |= count >= limit.sessions
            || retained.saturating_add(len) > limit.mib.saturating_mul(1 << 20);
        if evict {
            if let Some(file) = worker {
                remove_artifact(file)?;
            } else if let Entry::Session(group) = entry
                && !group.remove()?
            {
                retained += len;
                continue;
            }
            removed += len;
        } else {
            retained += len;
            count += 1;
        }
    }
    Ok((removed, retained))
}

impl Access {
    pub(crate) fn prune_before_worker(&self) -> io::Result<()> {
        if let Some(view) = &self.view {
            prune(view, false)?;
        } else {
            trim(
                Some(&self.root),
                BTreeMap::new(),
                Retention::default(),
                false,
            )?;
        }
        Ok(())
    }
}

/// Caller holds the profile lock. Include sealed orphan diagnostics in the budget.
/// A newly opened worker log has no completed record, even if other runs are being trimmed.
pub(crate) fn prune(root: &Path, all: bool) -> io::Result<Value> {
    let root = &profile::resolve(root)?;
    let limit = Retention::get(root)?;
    for key in ["Sessions", "Game", "Game/bin", "Incidents", "Captures"] {
        let path = root.join(key);
        if path.try_exists()? {
            checked(&path)?;
        }
    }
    let mut groups = BTreeMap::new();
    for item in fs::read_dir(root.join("Sessions"))? {
        let item = item?;
        let name = item.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".start")) else {
            continue;
        };
        let Some(key) = id.strip_prefix("gatekit-run-").and_then(|s| pair(s, 10)) else {
            continue;
        };
        if let Some(group) = Diagnostics::collect(root, id)? {
            groups.insert(key, group);
        }
        // A worker can exit between creating the external dump and sealing
        // the incident report. Never infer ownership from its name alone.
        let staged = item.path().with_extension("dmp");
        if staged.try_exists()?
            && crate::process_job::can_restore()
            && let Some(game) = record(&item.path().with_extension("game"), id)?
            && crate::incidents::owned_dump(&staged, &game)
        {
            groups.entry(key).or_default().add(staged)?;
        }
    }
    Diagnostics::incidents(root, &mut groups)?;
    let (removed, used) = if crate::process_job::can_restore()
        && let Some(ac) = Container::from_view(root)?
    {
        let owner = ac
            .base()
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| fail("Missing private workspace"))?;
        let plans = interrupted_plans(root, &ac.base().join("Code/GateKitMods"))?;
        let (removed, kept) = trim(Some(owner), groups, limit, all)?;
        (plans + removed, kept)
    } else {
        trim(None, groups, limit, all)?
    };
    Ok(json!({"removed_bytes":removed,"retained_bytes":used}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::PLAYER;

    #[test]
    fn profile_paths_must_address_the_ntfs_volume_directly() -> io::Result<()> {
        let native = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let fs = native("NTFS");
        let device = native(r"\Device\HarddiskVolume5");
        check_volume(&fs, &device, &device)?;
        assert!(check_volume(&native("exFAT"), &device, &device).is_err());
        assert!(check_volume(&fs, &[], &[]).is_err());
        assert!(check_volume(&fs, &device, &native(r"\??\D:\Games")).is_err());
        for path in [
            r"relative",
            r"X:relative",
            r"\\server\share\Profiles",
            r"\\?\UNC\server\share",
        ] {
            assert!(local_volume(Path::new(path)).is_err());
        }
        for name in [
            ".GateKit-retired",
            "COM¹",
            "LPT².txt",
            "A:stream",
            &"x".repeat(256),
        ] {
            assert!(named(name).is_err());
            assert!(named(&format!(r"X:\Fixtures\{name}")).is_err());
        }
        let path = env::temp_dir();
        let volume = local_volume(&path)?;
        assert_eq!(local_volume(&path.canonicalize()?)?, volume);
        assert_eq!(
            local_volume(Path::new(&path.to_string_lossy().replace('\\', "/")))?,
            volume
        );
        Ok(())
    }

    #[test]
    fn mutable_publication_keeps_torn_stages_and_never_overwrites_a_racing_owner() -> io::Result<()>
    {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("write-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let path = root.join("receipt.json");
        let old = path.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&old, b"partial\0\0")?;
        let first = json!({"session":"previous"});
        write_json(&path, &first)?;
        let held = File::options().read(true).share_mode(0).open(&path)?;
        assert!(write_json(&path, &"next").is_err());
        drop(held);
        assert_eq!(fs::read(&path)?, serde_json::to_vec_pretty(&first)?);
        assert_eq!(fs::read_dir(&root)?.count(), 2);
        write_json(&path, &"next")?;
        assert_eq!(fs::read(&path)?, b"\"next\"");
        assert_eq!(fs::read(&old)?, b"partial\0\0");
        let other = root.join("active");
        fs::hard_link(&path, &other)?;
        assert!(write_json(&path, &"linked").is_err());
        assert_eq!(fs::read(&other)?, b"\"next\"");
        fs::remove_file(&other)?;
        let result = publish_private(&other, None, b"ours", false, || {
            fs::write(&other, b"foreign")
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&other)?, b"foreign");
        assert_eq!(fs::read_dir(&root)?.count(), 3);
        for file in [path, old, other] {
            fs::remove_file(file)?;
        }
        fs::remove_dir(root)
    }

    #[test]
    fn cleanup_only_retires_closed_owned_handoffs_and_logs() -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let target = profile::resolve(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(2)
                .unwrap()
                .join(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into())),
        )?;
        let root = target.join(format!("player-clean-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let state = root.join("GateKit/Player");
        let sessions = root.join("Sessions");
        let mods = root.join("GateKitMods");
        for path in [&state, &sessions, &mods] {
            fs::create_dir_all(path)?;
        }
        let plan = crate::player::prepare(
            root.join("Game/bin/bg3.exe"),
            state.clone(),
            mods.clone(),
            &[],
        )?;
        let mut ready = crate::player::Ready {
            session: "other".into(),
            pid: 1,
            achievements_status: String::new(),
            loaded: vec![],
            sha256: vec![],
            errors: vec![],
            startup_error: None,
            sdl_entry_unix_us: 0,
            first_poll_unix_us: 0,
        };
        write_json(&plan.report(), &ready)?;
        assert_eq!(interrupted_plans(&root, &mods)?, 0);
        ready.session.clone_from(&plan.session);
        write_json(&plan.report(), &ready)?;
        let notice = plan.report().with_extension("fault");
        let fault = crate::incidents::Notice::fixture(ready.pid);
        fs::write(&notice, fault)?;
        assert_eq!(interrupted_plans(&root, &root)?, 0);
        let guard = File::options().read(true).share_mode(1).open(plan.file())?;
        assert_eq!(interrupted_plans(&root, &mods)?, 0);
        drop(guard);
        let guard = File::options().append(true).open(&notice)?;
        assert_eq!(interrupted_plans(&root, &mods)?, 0);
        drop(guard);
        let foreign = state.join(format!("{}.plan", "a".repeat(32)));
        fs::write(&foreign, b"Other data")?;
        assert!(interrupted_plans(&root, &mods)? > 0);
        assert!(!plan.file().exists() && !plan.report().exists() && foreign.exists());
        assert!(!notice.exists());
        drop(plan);
        for ticket in ["1-a", "2-a", "3-a"] {
            fs::write(
                sessions.join(format!("worker-{ticket}.log")),
                format!("GateKit worker {ticket}\nError"),
            )?;
        }
        let unowned = sessions.join("worker-4-a.log");
        fs::write(&unowned, b"Other data")?;
        let active = File::options()
            .append(true)
            .open(sessions.join("worker-3-a.log"))?;
        let limit = Retention {
            sessions: 1,
            mib: 1,
        };
        let (removed, kept) = trim(Some(&root), BTreeMap::new(), limit, false)?;
        assert_eq!(removed, kept);
        assert!(kept > 0 && !sessions.join("worker-1-a.log").exists());
        let mut group = Diagnostics::default();
        group.files.insert(root.join("mock-session"), 1 << 20);
        let (removed, retained) = trim(
            Some(&root),
            BTreeMap::from([((5, 1), group)]),
            Retention {
                sessions: 2,
                ..limit
            },
            false,
        )?;
        assert_eq!((removed, retained), (kept, 1 << 20));
        assert!(sessions.join("worker-3-a.log").exists() && unowned.exists());
        drop(active);
        let groups = BTreeMap::from([((5, 1), Diagnostics::default())]);
        assert_eq!(trim(Some(&root), groups, limit, false)?, (kept, 0));
        assert_eq!(fs::read(unowned)?, b"Other data");
        assert_eq!(profile::resolve(&root)?, root);
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(root)
    }

    fn fixture() -> io::Result<(PathBuf, PathBuf)> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("gatekit-profiles-{}", profile::unique()?));
        let source = root.join("install");
        fs::create_dir_all(source.join("bin"))?;
        fs::create_dir(source.join("Data"))?;
        fs::write(source.join("Data/Game.pak"), b"shared")?;
        for name in ["bg3.exe", "bg3_dx11.exe"] {
            fs::write(source.join("bin").join(name), name)?;
        }
        let path = root.join("private");
        installation::create(&source, &path, true)?;
        for dir in ["Incidents", "Captures"] {
            fs::create_dir(path.join(dir))?;
        }
        Ok((root, path))
    }

    fn isolated_fixture() -> io::Result<(PathBuf, PathBuf, PathBuf)> {
        let (base, _) = fixture()?;
        let workspace = base.join("named");
        let source = base.join("install");
        profile::create_workspace(&source, &workspace)?;
        let ac = Container::open(&workspace)?;
        assert!(!workspace.join("Home").exists());
        ac.create_directory(&ac.base().join("GameView"), true)?;
        let view = ac.base().join("GameView/Workspace");
        installation::create(&source, &view, true)?;
        for dir in ["Incidents", "Captures"] {
            fs::create_dir(view.join(dir))?;
        }
        Ok((base, workspace, view))
    }

    #[test]
    fn provisioning_attaches_one_view_and_independent_profiles_can_start_in_either_order()
    -> io::Result<()> {
        let (base, first, first_view) = isolated_fixture()?;
        let game = base.join("install");
        let second = base.join("second");
        profile::create_workspace(&game, &second)?;
        let second_view = {
            let container = Container::open(&second)?;
            let mut access = Access::lock(&second)?;
            assert!(access.view().is_err());
            container.create_directory(&container.base().join("GameView"), true)?;
            let view = container.base().join("GameView/Workspace");
            installation::create(&game, &view, true)?;
            assert!(access.provisioned(&first_view).is_err());
            access.provisioned(&view)?;
            assert_eq!(access.view()?, view);
            assert_eq!(
                profile::lock(&view).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            view
        };
        for (a, b) in [(&first, &second), (&second, &first)] {
            let left = Access::lock(a)?;
            let starting = profile::begin_launch(a)?;
            let right = Access::lock(b)?;
            assert_eq!(status(a)?["state"], "starting");
            assert_eq!(status(b)?["state"], "stopped");
            assert_ne!(left.player, right.player);
            assert_ne!(left.view()?, right.view()?);
            fs::write(left.player.join("settings"), b"A")?;
            fs::write(right.player.join("settings"), b"B")?;
            let denied = std::thread::scope(|scope| {
                scope
                    .spawn(|| Access::lock(a).err().map(|e| e.kind()))
                    .join()
                    .unwrap()
            });
            assert_eq!(denied, Some(io::ErrorKind::WouldBlock));
            for view in [&first_view, &second_view] {
                assert_eq!(
                    profile::lock(view).unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
            }
            drop(starting);
            drop(left);
            let reopened = Access::lock(a)?;
            assert_eq!(status(a)?["state"], "stopped");
            assert_eq!(fs::read(reopened.player.join("settings"))?, b"A");
            assert_eq!(fs::read(right.player.join("settings"))?, b"B");
            assert!(Access::lock(b).is_err());
        }
        fs::remove_dir_all(base)
    }

    #[test]
    fn exclusive_access_pins_the_selected_player_directory() -> io::Result<()> {
        let (base, root, _) = isolated_fixture()?;
        let guard = Access::lock(&root)?;
        let player = guard.player.clone();
        let moved = player.with_file_name("detached");
        let renamed = fs::rename(&player, &moved).is_ok();
        if renamed {
            fs::rename(&moved, &player)?;
        }
        drop(guard);
        fs::rename(&player, &moved)?;
        fs::rename(&moved, &player)?;
        fs::remove_dir_all(base)?;
        assert!(
            !renamed,
            "The selected player's directory moved during a mutation"
        );
        Ok(())
    }

    #[test]
    fn cancelled_import_cannot_remove_a_same_content_replacement() -> io::Result<()> {
        let (base, root, _) = isolated_fixture()?;
        fs::write(base.join("graphicSettings.lsx"), b"original")?;
        fs::create_dir(base.join("PlayerProfiles"))?;
        fs::write(base.join("PlayerProfiles/playerprofiles8.lsf"), b"second")?;
        let data = Container::reopen(&root)?.player();
        let first = data.join("graphicSettings.lsx");
        let second = data.join("PlayerProfiles/playerprofiles8.lsf");
        let moved = data.join("taken");
        let result = import_observed(&root, Some(&base), None, &|label| {
            if label.starts_with("Copying playerprofiles8.lsf") {
                if fs::rename(&first, &moved).is_ok() {
                    fs::write(&first, b"original")?;
                }
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
        let replaced = moved.try_exists()?;
        let retained = first.try_exists()?;
        let partial = second.try_exists()?;
        fs::remove_dir_all(base)?;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(
            replaced, retained,
            "Rollback confused files with identical bytes"
        );
        assert!(!partial);
        Ok(())
    }

    #[test]
    fn full_settings_and_slot_import_releases_every_file_on_cancellation_and_commit()
    -> io::Result<()> {
        let (base, root, _) = isolated_fixture()?;
        let settings = base.join("source");
        fs::create_dir_all(settings.join("PlayerProfiles/Public"))?;
        for relative in [
            "graphicSettings.lsx",
            "PlayerProfiles/playerprofiles8.lsf",
            "PlayerProfiles/Public/profile8.lsf",
            "PlayerProfiles/Public/config.lsf",
        ] {
            fs::write(settings.join(relative), b"settings")?;
        }
        let slot = base.join("Slot");
        fs::create_dir(&slot)?;
        for ext in ["lsv", "WebP", "jpg", "png", "dds"] {
            fs::write(slot.join(format!("Save.{ext}")), b"data")?;
        }
        fs::write(slot.join("Other.WebP"), b"unrelated")?;
        let copies = std::cell::Cell::new(0);
        let result = import_observed(&root, Some(&settings), Some(&slot), &|label| {
            if label.starts_with("Copying ") {
                copies.set(copies.get() + 1);
                if copies.get() == 9 {
                    return Err(io::ErrorKind::Interrupted.into());
                }
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let player = Container::reopen(&root)?.player();
        assert!(!player.join("graphicSettings.lsx").try_exists()?);
        assert!(
            !player
                .join("PlayerProfiles/Public/Savegames/Story/Slot")
                .try_exists()?
        );
        for count in [9, 0] {
            assert_eq!(
                import(&root, Some(&settings), Some(&slot))?["imported"],
                count
            );
        }
        fs::write(player.join("graphicSettings.lsx"), b"updated")?;
        fs::remove_dir_all(base)
    }

    #[test]
    fn surviving_view_prevents_workspace_mutation_after_worker_exit() -> io::Result<()> {
        let (base, root, view) = isolated_fixture()?;
        let source = base.join("install");
        let library = || crate::player::Library::open(root.to_str().unwrap(), &source);
        let player = Container::reopen(&root)?.player();
        let parked = player.join(".gatekit-parked/Slot");
        fs::create_dir_all(&parked)?;
        fs::write(parked.join("save.lsv"), b"pending")?;
        let worker = profile::lock(&root)?;
        let game = profile::lock(&view)?;
        drop(worker);
        assert_eq!(
            Access::lock(&root).err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(library().err().unwrap().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            crate::player::deploy(&root, &base.join("project.toml"), true, "dx11")
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(parked.is_dir());
        assert!(!root.join("GateKitMods").try_exists()?);
        drop(game);
        let held = library()?;
        for path in [&root, &view] {
            assert_eq!(
                profile::lock(path).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
        drop(held);
        drop(Access::lock(&root)?);
        assert!(!parked.try_exists()?);
        assert_eq!(
            fs::read(player.join("PlayerProfiles/Public/Savegames/Story/Slot/save.lsv"))?,
            b"pending"
        );
        fs::remove_dir_all(base)
    }

    #[test]
    fn package_settings_resolve_only_a_verified_private_view() -> io::Result<()> {
        let (base, root, view) = isolated_fixture()?;
        let source = base.join("install");
        let other = base.join("other");
        profile::create_workspace(&source, &other)?;
        let _container = Container::open(&other)?;
        let id = "example/gear";
        let wrong = root.join("GateKit/Player/Mods/example/gear");
        fs::create_dir_all(&wrong)?;
        assert_eq!(package_settings(&root, id)?, None);
        let path = view.join("GateKit/Player/Mods/example/gear");
        assert!(!path.try_exists()?);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, b"foreign")?;
        assert!(package_settings(&root, id).is_err());
        assert_eq!(fs::read(&path)?, b"foreign");
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert_eq!(package_settings(&root, id)?, Some(path.clone()));
        assert_eq!(package_settings(&other, id)?, None);
        assert_eq!(package_settings(&root, "example/other")?, None);
        for invalid in [
            "../gear",
            "example/..",
            "example/gear/nested",
            "example/aux",
        ] {
            assert!(package_settings(&root, invalid).is_err());
        }
        fs::write(view.join("shared-install.txt"), b"incomplete")?;
        assert!(package_settings(&root, id).is_err());
        drop(_container);
        fs::remove_dir_all(base)
    }

    #[test]
    fn interrupted_launch_can_restart_without_a_false_live_session() -> io::Result<()> {
        let (base, root, _) = isolated_fixture()?;
        let path = root.join("GateKit/launching");
        assert_eq!(status(&root)?["state"], "stopped");
        assert!(!path.exists());
        File::create_new(&path)?;
        for _ in 0..2 {
            let lease = profile::lock(&root)?;
            assert_eq!(status(&root)?["state"], "stopped");
            let worker = profile::begin_launch(&root)?;
            assert_eq!(status(&root)?["state"], "starting");
            assert_eq!(
                profile::begin_launch(&root).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(
                profile::lock(&root).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            drop(worker);
            drop(lease);
            assert_eq!(status(&root)?["state"], "stopped");
        }
        for marker in [&path, &root.join("session.lock")] {
            fs::write(marker, b"other owner")?;
            if marker == &path {
                assert!(profile::begin_launch(&root).is_err());
                assert!(status(&root).is_err());
            } else {
                assert!(profile::lock(&root).is_err());
            }
            assert_eq!(fs::read(marker)?, b"other owner");
            fs::write(marker, [])?;
        }
        fs::hard_link(&path, base.join("alias"))?;
        assert!(profile::begin_launch(&root).is_err());
        assert!(status(&root).is_err());
        fs::remove_dir_all(base)
    }

    fn session(path: &Path, stamp: u32, complete: bool) -> io::Result<String> {
        let id = format!("gatekit-run-{stamp}-42");
        let context = format!("schema=gatekit.session\nsession={id}\nworker_ticket={stamp}-a\n");
        fs::write(
            path.join(format!("Sessions/{id}.start")),
            format!("{context}record_complete=true\n"),
        )?;
        if complete {
            let end = format!(
                "{context}network_log=network.2026-11-27T21-10-35-{stamp:06}.log\nexit_code=0\nrecord_complete=true\n"
            );
            fs::write(path.join(format!("Sessions/{id}.exit")), end)?;
        }
        Ok(id)
    }

    #[test]
    fn container_import_and_accounting_use_real_home_and_count_shared_paks_once() -> io::Result<()>
    {
        let (base, ordinary) = fixture()?;
        assert!(view(&ordinary).is_err());
        assert!(Container::open(&ordinary).is_err());
        let named = base.join("named");
        profile::create_workspace(&base.join("install"), &named)?;
        let _workspace = profile::lock(&named)?;
        assert!(clean(&named, true).is_err());
        assert!(refresh(&named, None).is_err());
        let container = Container::open(&named)?;
        let ac = container.base().to_owned();
        let player = container.player();
        let story = "PlayerProfiles/Public/Savegames/Story";
        fs::create_dir_all(player.join(story))?;
        container.create_directory(&ac.join("Code"), false)?;
        fs::write(ac.join("Code/GateKit.dll"), b"runtime")?;
        assert!(installed_view(&named, &ac)?.is_none());

        let view = ac.join("GameView/Workspace");
        container.create_directory(&ac.join("GameView"), true)?;
        installation::create(&base.join("install"), &view, true)?;
        let (resolved, lease) = lock_view(&named, &ac)?;
        assert_eq!(resolved.as_ref(), Some(&view));
        assert_eq!(
            lock_view(&named, &ac).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let slot = base.join("Tav");
        fs::create_dir(&slot)?;
        fs::write(slot.join("Tav.lsv"), b"slot")?;
        fs::write(base.join("graphicSettings.lsx"), b"settings")?;
        let imported = import_into(&player, Some(&base), Some(&slot), &|_| Ok(()))?;
        assert_eq!(imported["imported"], 2);
        assert_eq!(imported["root"], json!(player));
        fs::write(slot.join("Tav.lsv"), b"changed")?;
        assert!(import_into(&player, None, Some(&slot), &|_| Ok(())).is_err());
        assert_eq!(fs::read(player.join(story).join("Tav/Tav.lsv"))?, b"slot");
        for root in [&named, &view] {
            let dummy = root.join(PLAYER);
            assert!(!dummy.join(story).join("Tav").exists());
            assert!(!dummy.join("graphicSettings.lsx").exists());
        }
        let mut rows = BTreeMap::new();
        assert_eq!(
            count_container(&named, &ac, resolved.as_deref(), &mut 0, &mut rows)?,
            6
        );
        assert_eq!(rows["Home"], 12);
        assert_eq!(rows["Code"], 7);
        assert!(!rows.contains_key("Named/Game/Data"));
        for root in [&named, &view] {
            assert!(!root.join("Temp").exists());
            assert!(!root.join("Home").exists());
        }
        fs::create_dir(named.join("Home"))?;
        assert!(Container::reopen(&named).is_err());
        fs::remove_dir(named.join("Home"))?;
        assert_eq!(rows["View/Game/Data"], 0);
        let other = player.join("linked.lsv");
        fs::hard_link(slot.join("Tav.lsv"), &other)?;
        assert!(count_container(&named, &ac, resolved.as_deref(), &mut 0, &mut rows).is_err());
        fs::remove_file(other)?;
        drop(lease);
        drop(container);
        drop(_workspace);
        fs::remove_dir_all(base)
    }

    #[test]
    fn container_refresh_updates_both_pins_and_rejects_a_redirected_view() -> io::Result<()> {
        let (base, _) = fixture()?;
        let source = base.join("install");
        let named = base.join("named");
        profile::create_workspace(&source, &named)?;
        let workspace = profile::lock(&named)?;
        let ac = Container::open(&named)?.base().to_owned();
        for file in ["bg3.exe", "bg3_dx11.exe", "SDL2.dll"] {
            fs::write(source.join("bin").join(file), crate::packages::tests::dll())?;
        }
        fs::write(
            source.join("Data/Game.pak"),
            crate::content::tests::pack(&[("data", b"fixture")]),
        )?;
        assert!(profile::verify(&named).is_err());
        let first = refresh_view(&named, None, None, true)?;
        assert_eq!(first["refreshed"], "named");
        assert_eq!(profile::verify(&named)?, source);
        Container::reopen(&named)?.create_directory(&ac.join("GameView"), true)?;
        let view = ac.join("GameView/Workspace");
        junction::create(base.join("private"), &view)?;
        assert!(installed_view(&named, &ac).is_err());
        fs::remove_dir(&view)?;
        installation::create(&source, &view, true)?;
        fs::write(source.join("bin/bg3.exe"), b"second update")?;
        let (verified, lease) = lock_view(&named, &ac)?;
        assert!(refresh_view(&named, verified.as_deref(), Some(&base), true).is_err());
        refresh_view(&named, verified.as_deref(), None, true)?;
        assert_eq!(profile::verify(&named)?, source);
        assert_eq!(profile::verify(&view)?, source);
        assert_eq!(fs::read(view.join("Game/bin/bg3.exe"))?, b"second update");
        assert!(!named.join("Game").exists());
        drop(lease);
        drop(workspace);
        fs::remove_dir_all(base)
    }

    #[test]
    fn cleanup_only_trims_generated_files_for_complete_sessions() -> io::Result<()> {
        let (base, workspace, path) = isolated_fixture()?;
        let old = session(&path, 9, true)?;
        let latest = session(&path, 10, true)?;
        let interrupted = session(&path, 11, false)?;
        Retention {
            sessions: 1,
            mib: 1,
        }
        .set(&workspace)?;
        let lock = profile::lock(&path)?;
        let sessions = path.join("Sessions");
        let interrupted_file = sessions.join(format!("{interrupted}.start"));
        let own = sessions.join("worker-9-a.log");
        let log = path.join("Game/bin/network.2026-11-27T21-10-35-000009.log");
        let folder = path.join(format!("Incidents/{old}-timeout"));
        fs::create_dir(&folder)?;
        let incident = folder.join("last-frame.jpg");
        let captures = path.join("Captures").join(&old);
        let series = captures.join("series-234-12");
        fs::create_dir_all(&series)?;
        let timeout = folder.join("report.json");
        fs::write(
            &timeout,
            json!({"schema":crate::incidents::SCHEMA,"id":format!("{old}-timeout"),
                "session":old,"kind":"timeout","image":"last-frame.jpg"})
            .to_string(),
        )?;
        fs::write(
            series.join("manifest.json"),
            json!({"session":old,"frames":[{"file":"000001.jpg"}],"count":1,"gif":"replay.gif"})
                .to_string(),
        )?;
        let auto = [
            own,
            log,
            incident,
            series.join("000001.jpg"),
            series.join("replay.gif"),
            captures.join("shot-123-1.png"),
        ];
        for file in &auto {
            fs::write(file, b"automatic")?;
        }
        let unrelated = path.join("Captures/gatekit-run-backup");
        fs::create_dir(&unrelated)?;
        let foreign = [
            sessions.join(format!("{old}.backup")),
            sessions.join("worker-11-a.log"),
            path.join("Game/bin/gold.2026-11-27T21-10-35-000009.log"),
            series.join("mine.txt"),
            captures.join("my-export.jpg"),
            unrelated.join("notes"),
            Container::reopen(&workspace)?.player().join("save.lsv"),
        ];
        for file in &foreign {
            fs::write(file, b"preserve")?;
        }
        let worker = sessions.join("worker-a-b.log");
        let current = File::create_new(&worker)?;
        let flushing = sessions.join("worker-9-a.stderr");
        let trailing = File::create_new(&flushing)?;
        let trimmed = prune(&path, false)?;
        assert!(trimmed["removed_bytes"].as_u64().unwrap() > 0);
        for file in auto {
            assert!(!file.exists(), "{file:?}");
        }
        assert!(!timeout.exists());
        assert!(sessions.join(format!("{latest}.exit")).exists());
        assert_eq!(prune(&path, true)?["retained_bytes"], 0);
        assert!(!sessions.join(format!("{latest}.exit")).exists());
        assert!(interrupted_file.exists() && worker.exists());
        assert!(flushing.exists());
        drop(trailing);
        for file in foreign {
            assert_eq!(fs::read(file)?, b"preserve");
        }
        drop(current);
        drop(lock);
        fs::remove_dir_all(base)
    }

    #[test]
    fn cleanup_budgets_orphan_dumps_and_defers_active_writers() -> io::Result<()> {
        let (base, workspace, path) = isolated_fixture()?;
        Retention {
            sessions: 8,
            mib: 1,
        }
        .set(&workspace)?;
        let lock = profile::lock(&path)?;
        let id = "gatekit-run-3-1";
        let folder = path.join("Incidents").join(id);
        fs::create_dir(&folder)?;
        let dump = folder.join("crash.dmp");
        let report = folder.join("report.json");
        let notes = folder.join("my-research.txt");
        fs::write(&notes, b"keep")?;
        fs::write(
            &report,
            json!({
                "schema": crate::incidents::SCHEMA, "id": id, "session": id,
                "kind": "crash", "dump": "crash.dmp"
            })
            .to_string(),
        )?;
        let image = folder.join("last-frame.jpg");
        fs::write(&image, b"unlisted")?;
        fs::write(
            folder.join("report.pending"),
            crate::incidents::staging_tag(id),
        )?;
        let writer = File::create_new(&dump)?;
        writer.set_len(2 << 20)?;
        assert!(prune(&path, false)?["retained_bytes"].as_u64().unwrap() >= 2 << 20);
        assert!(dump.exists() && report.exists());
        drop(writer);
        assert!(prune(&path, false)?["removed_bytes"].as_u64().unwrap() >= 2 << 20);
        assert!(!dump.exists() && !report.exists());
        assert_eq!(fs::read(notes)?, b"keep");
        assert_eq!(fs::read(image)?, b"unlisted");
        drop(lock);
        fs::remove_dir_all(base)
    }

    #[test]
    fn cleanup_requires_matching_receipt_for_an_interrupted_report() -> io::Result<()> {
        let (base, _, path) = isolated_fixture()?;
        let lock = profile::lock(&path)?;
        let id = "gatekit-run-4-1";
        let folder = path.join("Incidents").join(id);
        fs::create_dir(&folder)?;
        let dump = folder.join("crash.dmp");
        let pending = folder.join("report.pending");
        let report = folder.join("report.json");
        fs::write(&dump, b"partial")?;
        fs::write(&report, b"{")?;
        prune(&path, true)?;
        assert!(dump.exists() && report.exists());
        fs::write(&pending, crate::incidents::staging_tag("gatekit-run-5-1"))?;
        prune(&path, true)?;
        assert!(dump.exists() && pending.exists());
        fs::write(&pending, crate::incidents::staging_tag(id))?;
        prune(&path, true)?;
        assert!(!folder.exists());
        drop(lock);
        fs::remove_dir_all(base)
    }

    #[test]
    fn cleanup_budget_and_link_refusal() -> io::Result<()> {
        let (base, workspace, path) = isolated_fixture()?;
        let old = session(&path, 20, true)?;
        let new = session(&path, 21, true)?;
        for id in [&old, &new] {
            let dir = path.join("Captures").join(id);
            fs::create_dir(&dir)?;
            let file = dir.join("shot-1-2.jpg");
            File::create_new(file)?.set_len(700 * 1024)?;
        }
        Retention {
            sessions: 8,
            mib: 1,
        }
        .set(&workspace)?;
        let lock = profile::lock(&path)?;
        let trimmed = prune(&path, false)?;
        assert!(trimmed["retained_bytes"].as_u64().unwrap() <= 1 << 20);
        assert!(path.join("Captures").join(&new).exists());
        assert!(!path.join("Captures").join(&old).exists());
        let external = base.join("other");
        fs::create_dir(&external)?;
        fs::write(external.join("shot-1-2.jpg"), "keep")?;
        let pending = session(&path, 22, true)?;
        let link = path.join("Captures").join(pending);
        junction::create(&external, &link)?;
        assert!(prune(&path, true).is_err());
        assert!(external.join("shot-1-2.jpg").exists());
        fs::remove_dir(link)?;
        drop(lock);
        fs::remove_dir_all(base)
    }

    #[test]
    fn import_and_usage_preserve_private_state() -> io::Result<()> {
        let (base, path, view) = isolated_fixture()?;
        let slot = base.join("Tav Ω__Story");
        fs::create_dir(&slot)?;
        let archive = slot.join("Story.lsv");
        fs::write(&archive, "save")?;
        fs::write(slot.join("Story.WebP"), "preview")?;
        fs::write(slot.join("unrelated.png"), "foreign")?;
        let bytes = usage(&path)?;
        assert_eq!(bytes["shared_bytes"], 6);
        assert_eq!(import(&path, None, Some(&slot))?["imported"], 2);
        assert_eq!(import(&path, None, Some(&archive))?["imported"], 0);
        let after = usage(&path)?;
        assert_eq!(
            after["private_bytes"].as_u64().unwrap(),
            bytes["private_bytes"].as_u64().unwrap() + 11
        );
        fs::write(&archive, "changed")?;
        assert!(import(&path, None, Some(&archive)).is_err());
        let destination = Container::reopen(&path)?
            .player()
            .join("PlayerProfiles/Public/Savegames/Story/Tav Ω__Story");
        assert_eq!(fs::read(destination.join("Story.lsv"))?, b"save");
        assert!(!destination.join("unrelated.png").exists());
        fs::write(slot.join("other.lsv"), "other")?;
        fs::write(slot.join("other.WebP"), "private")?;
        assert!(import(&path, None, Some(&slot)).is_err());
        assert_eq!(
            import(&path, None, Some(&slot.join("other.lsv")))?["imported"],
            1
        );
        let standalone = destination.parent().unwrap().join("other");
        assert_eq!(fs::read(standalone.join("other.lsv"))?, b"other");
        assert!(!standalone.join("other.WebP").exists());
        let alias = installation::data(&view)?.join("foreign.pak");
        fs::hard_link(&archive, &alias)?;
        assert!(usage(&path).is_err());
        fs::remove_file(alias)?;
        fs::remove_dir_all(base)
    }
}
