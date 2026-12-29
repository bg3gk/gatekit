use crate::{checked, fail, inactive, profile, session_record::Records};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(test)]
use std::thread;
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, WAIT_TIMEOUT},
    System::Threading::*,
};

pub(crate) mod audio;
mod monitor;
mod reply;
mod signals;
pub use signals::Cancellation;
#[cfg(test)]
pub(crate) use signals::Directory as TestDirectory;
pub(crate) mod players;
pub(crate) mod saves;
pub use monitor::Log;
pub(crate) use monitor::{close_check, watch};

fn lease_worker(args: &[OsString]) -> io::Result<()> {
    let [handles] = args else {
        return Err(fail("Missing profile lease handles"));
    };
    crate::process_job::lease_worker(handles.to_str().unwrap_or_default())
}

/// Private commands for the CLI worker and its helpers.
/// Call this before interpreting any arguments as a new user launch.
pub fn dispatch_player_worker() -> Option<io::Result<()>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (op, tail) = args.split_first()?;
    Some(match op.to_str()? {
        "__lease" => lease_worker(tail),
        "__launch" => worker(tail),
        "__observe" => match tail {
            [path, session, pid] => crate::capture::observe(
                Path::new(path),
                session.to_str().unwrap_or_default(),
                pid.to_string_lossy().parse().unwrap_or(0),
            ),
            _ => Err(fail("Invalid observer arguments")),
        },
        "__trace-folders" => crate::internal(&args),
        _ => return None,
    })
}

/// SDL 2.30.6 uses LoadLibraryA and treats commas as list separators.
pub fn needs_local_runtime(path: &Path) -> bool {
    path.to_str()
        .is_none_or(|s| !s.is_ascii() || s.contains(',') || s.len() >= 260)
}

pub(crate) fn pin_runtime(
    root: &Path,
    runtime: &Path,
    pins: &mut Vec<File>,
) -> io::Result<PathBuf> {
    use crate::profile_shot::pin;
    if !runtime.is_absolute() {
        return Err(fail("Expected an absolute runtime path"));
    }
    crate::validate_writable_file(&profile::resolve(runtime)?)?;
    pins.push(pin(runtime, false)?);
    if !needs_local_runtime(runtime) {
        return Ok(runtime.to_owned());
    }
    let file = runtime
        .file_name()
        .filter(|name| *name == "GateKit.dll" || *name == "GateKitMedia.dll")
        .ok_or_else(|| fail("Unexpected media or runtime name"))?;
    let local = root.join("Game/bin").join(file);
    pins.push(pin(&local, false)?);
    if crate::digest(&local)? != crate::digest(runtime)? {
        return Err(fail("The staged GateKit runtime changed"));
    }
    Ok(PathBuf::from(file))
}

/// Hold the private resource view through the entire game session.
/// The separate lease holder continues to protect any surviving descendants.
pub struct PlayerView {
    pub runtime: PathBuf,
    _pins: Vec<File>,
    _access: crate::profiles::Access,
}

/// Publish project, packages and local mods together before the renderer starts.
pub(crate) fn bind_player_view(
    access: crate::profiles::Access,
    image: &str,
    resources: &[PathBuf],
    runtime: &Path,
    private: (&crate::appcontainer::Container, Option<&Path>),
    active: &[crate::packages::Package],
    stats: crate::resources::PreparedFiles,
) -> io::Result<PlayerView> {
    let root = access.view()?.to_owned();
    let source = profile::verify(&root)?;
    if !runtime.is_absolute() {
        return Err(fail("Expected an absolute runtime path"));
    }
    crate::validate_writable_file(&profile::resolve(runtime)?)?;
    let local = needs_local_runtime(runtime).then_some(runtime);
    let (ac, project) = private;
    crate::project::sync_player(&root, resources, local, ac, project, active, stats)?;
    crate::game_view::select_renderer(&root, image)?;
    crate::firewall::prepare_renderers(&access.root, &root);
    crate::installation::prepare_index(&root)?;
    crate::installation::retire_splash(&root)?;
    let mut pins = crate::game_view::protect(&root)?;
    let runtime = pin_runtime(&root, runtime, &mut pins)?;
    crate::game_view::prepare(&source, &root)?;
    crate::process_job::bind_launcher(&root, &pins)?;
    Ok(PlayerView {
        runtime,
        _pins: pins,
        _access: access,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, clap::Args, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    /// Graphics backend (defaults to dx11).
    #[arg(long, value_parser = ["dx11", "vulkan"])]
    pub renderer: Option<String>,
    /// Start concealed on the interactive desktop. Use show to restore.
    #[arg(long)]
    pub hidden: bool,
    /// Enable the session-scoped Rust inspector and local research channel.
    #[arg(long = "develop")]
    pub developer: bool,
    /// Allow explicit, time-limited presentation markers without the developer console.
    #[arg(long)]
    pub frame_timing: bool,
    /// Start on an isolated non-interactive desktop for unattended testing.
    #[arg(long, conflicts_with_all=["visible","hidden"])]
    pub inactive: bool,
    #[arg(skip)]
    pub vanilla: bool,
    #[arg(skip)]
    pub profile_name: String,
    #[arg(skip)]
    pub icon: Option<PathBuf>,
    #[arg(skip)]
    pub achievements: bool,
    /// Enable sound for this game process.
    #[arg(long)]
    pub sound: bool,
    /// Keep the startup video.
    #[arg(long)]
    pub intro: bool,
    /// Load a save slot from this profile (directory name).
    #[arg(long, value_name="SLOT", conflicts_with_all=["level","continue_game"])]
    pub save: Option<String>,
    /// Start a test game, for example GustavX:Basic_Level_A.
    #[arg(long, value_name = "MODULE:LEVEL", conflicts_with = "continue_game")]
    pub level: Option<String>,
    /// Continue the most recent game.
    #[arg(long = "continue")]
    pub continue_game: bool,
    /// Request the controller interface at startup.
    #[arg(long)]
    pub gamepad: bool,
    /// Seconds to wait for the requested destination.
    #[arg(long, default_value_t = 180)]
    pub timeout: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            renderer: None,
            hidden: false,
            developer: false,
            frame_timing: false,
            inactive: false,
            vanilla: false,
            profile_name: String::new(),
            icon: None,
            achievements: true,
            sound: false,
            intro: false,
            save: None,
            level: None,
            continue_game: false,
            gamepad: false,
            timeout: 180,
        }
    }
}

impl Options {
    pub(crate) fn backend(&self) -> &str {
        self.renderer.as_deref().unwrap_or("dx11")
    }

    pub(crate) fn arguments(&self) -> io::Result<Vec<OsString>> {
        if self.developer && self.vanilla {
            return Err(fail("Developer mode requires the GateKit runtime"));
        }
        if self.frame_timing && self.vanilla {
            return Err(fail("Presentation markers require the GateKit runtime"));
        }
        if !matches!(self.backend(), "dx11" | "vulkan") {
            return Err(fail("Choose dx11 or vulkan"));
        }
        if !(1..=3600).contains(&self.timeout) {
            return Err(fail("Use a timeout from 1 to 3600 seconds"));
        }
        let mut args = Vec::new();
        if self.gamepad {
            args.extend(["--initial-layout".into(), "gamepad".into()]);
        }
        match (&self.save, &self.level, self.continue_game) {
            (None, None, false) => {}
            (None, None, true) => args.push("--continue".into()),
            (Some(slot), None, false) => args.extend(["--save".into(), slot.into()]),
            (None, Some(level), false) => args.extend(["--level".into(), level.into()]),
            _ => return Err(fail("Choose one of --save, --level or --continue")),
        }
        Ok(args)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Request {
    pub opts: Options,
    pub(crate) media_only_build: bool,
    pub(crate) project: Option<PathBuf>,
    #[serde(skip)]
    channel: std::cell::RefCell<Option<reply::Sender>>,
    pub(crate) ticket: String,
    #[serde(skip)]
    replied: std::cell::Cell<bool>,
}

impl Request {
    pub(crate) fn local(opts: &Options) -> io::Result<Self> {
        Ok(Self {
            opts: opts.clone(),
            media_only_build: false,
            channel: Default::default(),
            project: None,
            ticket: profile::unique()?,
            replied: Default::default(),
        })
    }

    fn report(&self, root: &Path) -> PathBuf {
        root.join("Sessions")
            .join(format!("worker-{}", self.ticket))
    }
    pub(crate) fn check_cancelled(&self) -> io::Result<()> {
        if let Some(sender) = self.channel.borrow().as_ref() {
            sender.check_cancelled()?;
        }
        Ok(())
    }
    fn cancel_event(&self) -> Option<HANDLE> {
        self.channel
            .borrow()
            .as_ref()
            .map(reply::Sender::cancel_event)
    }
}

fn worker_path(caller: &Path, configured: Option<OsString>) -> io::Result<PathBuf> {
    if caller
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("gatekit.exe"))
    {
        return Ok(caller.to_owned());
    }
    let path = configured
        .map(PathBuf::from)
        .unwrap_or_else(|| caller.with_file_name("gatekit.exe"));
    if !path.is_absolute() || !path.is_file() {
        return Err(fail(
            "Set GATEKIT_EXE to the absolute path to gatekit.exe or place it next to the calling program",
        ));
    }
    Ok(path)
}

/// Game identity and observed destination returned by the launch worker.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub network: Value,
    pub startup_path: String,
    pub intro_skipped: bool,
    pub session: String,
    pub pid: u32,
    pub renderer: String,
    pub state: String,
    pub hidden: bool,
    pub muted: Option<bool>,
    pub save: Option<String>,
    pub level: Option<String>,
    pub loaded: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Ready(Box<Session>),
    Error { error: String },
}

#[derive(Serialize, Deserialize)]
struct PreparedLaunch {
    request: Request,
    profile: ProfileRevision,
}

/// The UI may exit before the worker has acquired the workspace lease.
/// Carry the exact settings approved under that lease across the handoff.
#[derive(Serialize, Deserialize, Eq, PartialEq)]
pub(crate) struct ProfileRevision {
    pub(crate) network: Option<crate::firewall::Network>,
    workspace: String,
    installation: String,
    settings: Option<String>,
}

impl ProfileRevision {
    fn read(root: &Path) -> io::Result<(Self, Vec<File>)> {
        let mut pins = vec![gatekit_session::pin(&root.join("workspace.id"), false)?];
        let workspace = gatekit_session::inspector_profile_id(root)?;
        let installation = profile::read_pin(root)?;
        let path = root.join("profile.toml");
        let settings = match gatekit_session::pin(&path, false) {
            Ok(file) => {
                crate::validate_private_handle(&file, &path)?;
                pins.push(file);
                Some(crate::digest(&path)?)
            }
            // A direct game API workspace can exist without a Manager catalog entry.
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok((
            Self {
                network: crate::firewall::Network::read(root).ok(),
                workspace,
                installation,
                settings,
            },
            pins,
        ))
    }

    pub(crate) fn acquire(self, root: &Path) -> io::Result<crate::profiles::Access> {
        let _route = gatekit_session::hold_route(root)?;
        let (current, _pins) = Self::read(root)?;
        if current != self {
            return Err(fail("Profile changed during launch. Try again."));
        }
        let access = crate::profiles::Access::lock(root)?;
        if (self.settings.is_none() && root.join("profile.toml").try_exists()?)
            || self.network != crate::firewall::Network::read(root).ok()
            || self.installation != profile::read_pin(root)?
        {
            return Err(fail("Profile changed during launch. Try again."));
        }
        Ok(access)
    }
}

/// The launcher owns the job and lock until BG3 exits. The caller returns as
/// soon as this request is ready. External Rust clients select gatekit.exe
/// through an absolute GATEKIT_EXE path or a sibling of their executable.
pub fn run(root: &Path, opts: &Options, project: Option<&Path>) -> io::Result<Session> {
    run_observed(
        root,
        opts,
        project,
        |_, limited| {
            if limited {
                eprintln!("{BUILD_WARNING}");
            }
            Ok(())
        },
        &Cancellation::default(),
    )
}

pub const BUILD_WARNING: &str = "Unverified BG3 build. The game may crash. Starting with the intro and media adapter only, without Host or GateKit save support. Use a disposable profile.";

pub fn run_observed(
    root: &Path,
    opts: &Options,
    project: Option<&Path>,
    prepare: impl FnOnce(&Path, bool) -> io::Result<()>,
    cancel: &Cancellation,
) -> io::Result<Session> {
    let worker = worker_path(&env::current_exe()?, env::var_os("GATEKIT_EXE"))?;
    opts.arguments()?;
    let root = profile::resolve(root)?;
    let access = crate::profiles::Access::lock(&root)?;
    let _records = Records::open(&root)?;
    let media = crate::installation::media_base(&profile::verify(&root)?)?;
    prepare(&root, media.build.is_none())?;
    // Initial provisioning can fail before the private view has a session.
    access.prune_before_worker()?;
    let (profile, _pins) = ProfileRevision::read(&root)?;
    let mut request = Request::local(opts)?;
    request.media_only_build = media.build.is_none();
    request.project = project.map(std::path::absolute).transpose()?;
    let launch = PreparedLaunch { request, profile };
    drop(access);
    let mut command = Command::new(worker);
    command
        .current_dir(&root)
        .arg("__launch")
        .arg(&root)
        .arg(serde_json::to_string(&launch)?);
    launch.request.launch(&root, &mut command, cancel)
}

pub fn worker(args: &[OsString]) -> io::Result<()> {
    let [path, payload, route] = args else {
        return Err(fail("Expected launch parameters"));
    };
    let root = profile::resolve(Path::new(path))?;
    let PreparedLaunch {
        mut request,
        profile,
    } = serde_json::from_str(
        payload
            .to_str()
            .ok_or_else(|| fail("Invalid launch options"))?,
    )?;
    let route = serde_json::from_str(
        route
            .to_str()
            .ok_or_else(|| fail("Invalid launch channel"))?,
    )?;
    request
        .channel
        .replace(Some(reply::Sender::inherited(&request.ticket, route)?));
    let _records = Records::open(&root)?;
    eprintln!("GateKit worker {}", request.ticket);
    let result = crate::player::worker(&root, &mut request, profile);
    if let Err(error) = &result {
        let _ = request.reply(Reply::Error {
            error: error.to_string(),
        });
    }
    result
}

pub(crate) use gatekit_session::creation_time;

mod shutdown;
#[cfg(test)]
pub(crate) use shutdown::controller as test_controller;

// Preserve the verified process object through a close request. A PID can
// be reused after discovery, including when a launch worker has crashed.
struct Live {
    id: String,
    pid: u32,
    info: Value,
    process: OwnedHandle,
    launcher: Option<(u32, u64)>,
    keeper: Option<(u32, u64)>,
    record: String,
}

fn live(root: &Path, path: &Path) -> io::Result<Option<Live>> {
    if path.with_extension("exit").try_exists()? {
        return Ok(None);
    }
    if checked(path)?.len() > 16384 {
        return Err(fail("Oversized session record"));
    }
    let data = fs::read_to_string(path)?;
    let mut fields = std::collections::BTreeMap::new();
    for line in data.lines() {
        let Some((key, value)) = line.split_once('=') else {
            return Ok(None);
        };
        if fields.insert(key, value).is_some() {
            return Ok(None);
        }
    }
    let field = |key: &str| fields.get(key).copied();
    let Some(id) = field("session") else {
        return Ok(None);
    };
    let Some(pid) = field("game_pid").and_then(|pid| pid.parse::<u32>().ok()) else {
        return Ok(None);
    };
    let Some(created) = field("process_creation_filetime").and_then(|s| s.parse::<u64>().ok())
    else {
        return Ok(None);
    };
    if !data.ends_with("record_complete=true\n") || path.file_stem() != Some(id.as_ref()) {
        return Ok(None);
    }
    let renderer = field("renderer").unwrap_or_default();
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return Ok(None);
    }
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut image = [0u16; 32768];
    let mut len = image.len() as u32;
    if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != WAIT_TIMEOUT
        || creation_time(raw)? != created
        || unsafe { QueryFullProcessImageNameW(raw, 0, image.as_mut_ptr(), &mut len) } == 0
    {
        return Ok(None);
    }
    let executable = match renderer {
        "dx11" => "bg3_dx11.exe",
        "vulkan" => "bg3.exe",
        _ => return Ok(None),
    };
    let image = PathBuf::from(OsString::from_wide(&image[..len as usize]));
    if !same_file::is_same_file(root.join("Game/bin").join(executable), &image)?
        || field("image_identity") != Some(crate::session_record::image_identity(&image)?.as_str())
        || field("workspace_sha256") != Some(crate::digest(&root.join("workspace.id"))?.as_str())
        || field("installation_sha256")
            != Some(crate::digest(&root.join("shared-install.txt"))?.as_str())
    {
        return Ok(None);
    }
    let state = if path.with_extension("stop").try_exists()?
        || path.with_extension("stopping").try_exists()?
    {
        "stopping"
    } else if path.with_extension("ready").try_exists()? {
        if field("destination") == Some("menu") {
            "menu"
        } else {
            "running"
        }
    } else if path.with_extension("timeout").try_exists()? {
        "timeout"
    } else {
        "starting"
    };
    let launcher = field("launcher_pid")
        .and_then(|s| s.parse::<u32>().ok())
        .zip(field("launcher_creation_filetime").and_then(|s| s.parse::<u64>().ok()))
        .filter(|&(owner, time)| {
            owner != 0
                && owner != pid
                && time != 0
                && time <= created
                && field("started_unix_ns")
                    .and_then(|s| s.parse::<u128>().ok())
                    .is_some_and(|stamp| id == format!("gatekit-run-{stamp}-{owner}"))
        });
    let keeper = field("keeper_pid")
        .and_then(|s| s.parse::<u32>().ok())
        .zip(field("keeper_creation_filetime").and_then(|s| s.parse::<u64>().ok()))
        .filter(|&(keeper, time)| {
            keeper != 0
                && keeper != pid
                && launcher.is_some_and(|(owner, birth)| {
                    keeper != owner && (birth..=created).contains(&time)
                })
        });
    Ok(Some(Live {
        id: id.to_owned(),
        pid,
        info: json!({"pid":pid,"session":id,"player_session":field("player_session"),"renderer":renderer,"hidden":field("desktop").is_some(),"state":state,
            "network":field("network").and_then(|s| serde_json::from_str::<Value>(s).ok())}),
        process,
        launcher,
        keeper,
        record: data,
    }))
}

fn active(root: &Path) -> io::Result<Option<Live>> {
    let sessions = profile::resolve(&root.join("Sessions"))?;
    let mut selected = None;
    for item in fs::read_dir(sessions)? {
        let item = item?;
        let path = item.path();
        if path.extension().is_some_and(|s| s == "game")
            && item
                .file_name()
                .to_string_lossy()
                .starts_with("gatekit-run-")
            && let Some(info) = live(root, &path)?
            && selected.replace(info).is_some()
        {
            return Err(fail("Multiple live sessions claim this profile"));
        }
    }
    Ok(selected)
}

pub fn status(root: &Path) -> io::Result<Value> {
    if let Some(mut live) = active(root)? {
        let launch = live.info["network"].take();
        live.info["network"] = match crate::firewall::observed(&live.process) {
            Ok(mode) => json!({
                "lan": mode.lan, "internet":mode.internet, "diagnostic":launch["diagnostic"]
            }),
            Err(error) => json!({"diagnostic": error.to_string()}),
        };
        let inactive = live.info["hidden"].as_bool().unwrap_or(false);
        live.info["inactive"] = json!(inactive);
        live.info["preview_ready"] = json!(
            root.join("Sessions")
                .join(&live.id)
                .with_extension("frame")
                .try_exists()?
        );
        live.info["launcher_pid"] = json!(live.launcher.map(|p| p.0));
        if let Some(status) = crate::session_window::status(live.pid, inactive).as_object() {
            live.info.as_object_mut().unwrap().extend(status.clone());
        }
        return Ok(live.info);
    }
    if crate::process_job::occupied(root)? {
        return Ok(json!({"state":"busy"}));
    }
    Ok(json!({"state":"stopped"}))
}

pub fn current(root: &Path) -> io::Result<(String, u32)> {
    active(root)?
        .map(|live| (live.id, live.pid))
        .ok_or_else(|| fail("No active session for this profile"))
}

/// Resolve the token from the verified launch record. An unclean shutdown
/// can leave older inspector descriptors beside the current one.
pub(crate) fn inspector_target(
    root: &Path,
    profile: String,
) -> io::Result<crate::inspector::Identity> {
    let live = active(root)?.ok_or_else(|| fail("No active session for this profile"))?;
    if crate::installation::Base::read(&root.join("Game"))?
        .build
        .is_none()
    {
        return Err(fail("The inspector requires a verified Host adapter"));
    }
    let session = live.info["player_session"]
        .as_str()
        .ok_or_else(|| fail("No Player session for this launch"))?;
    let renderer = live.info["renderer"].as_str().unwrap_or_default();
    let image = match renderer {
        "dx11" => "bg3_dx11.exe",
        "vulkan" => "bg3.exe",
        _ => return Err(fail("Unknown inspector renderer")),
    };
    Ok(crate::inspector::Identity {
        profile,
        session: session.to_owned(),
        pid: live.pid,
        created: creation_time(live.process.as_raw_handle())?,
        image: crate::player::renderer_digest(Path::new(image))?.to_owned(),
        renderer: renderer.to_owned(),
        build: crate::player::BUILD,
    })
}

pub fn stop(root: &Path) -> io::Result<Value> {
    shutdown::request(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_rechecks_the_prepared_workspace_and_settings_before_startup() -> io::Result<()> {
        let parent = profile::resolve(env::current_exe()?.parent().unwrap())?;
        let base = parent.join(format!("gatekit-handoff-{}", profile::unique()?));
        let source = base.join("source");
        let root = base.join("workspace");
        fs::create_dir(&base)?;
        fs::create_dir_all(source.join("bin"))?;
        for name in ["bin/bg3.exe", "bin/bg3_dx11.exe"] {
            fs::write(source.join(name), name)?;
        }
        profile::create_workspace(&source, &root)?;
        let container = crate::appcontainer::Container::open(&root)?;
        let settings = root.join("profile.toml");
        let direct = ProfileRevision::read(&root)?.0;
        drop(direct.acquire(&root)?);
        // The worker must not follow a relink after the UI approved launch,
        // even when both installations have identical renderer hashes.
        let direct = ProfileRevision::read(&root)?.0;
        let moved = base.join("moved");
        fs::rename(&source, &moved)?;
        let pin = root.join("shared-install.txt");
        fs::write(&pin, profile::manifest(&moved)?)?;
        assert!(direct.acquire(&root).is_err());
        fs::rename(&moved, &source)?;
        fs::write(&pin, profile::manifest(&source)?)?;
        let direct = ProfileRevision::read(&root)?.0;
        let dir = gatekit_session::packages::directory(&root, "GateKit")?;
        let choice = dir.join("network.json");
        fs::write(&choice, br#"{"lan":false,"internet":true}"#)?;
        assert!(direct.acquire(&root).is_err());
        fs::remove_file(choice)?;
        fs::remove_dir(dir)?;
        let direct = ProfileRevision::read(&root)?.0;
        fs::write(&settings, "vanilla = false")?;
        assert!(direct.acquire(&root).is_err());

        let wire = {
            let _access = crate::profiles::Access::lock(&root)?;
            let (profile, _pins) = ProfileRevision::read(&root)?;
            assert!(fs::write(&settings, "vanilla = true").is_err());
            serde_json::to_vec(&PreparedLaunch {
                request: Request::local(&Options::default())?,
                profile,
            })?
        };
        // The UI closed before the worker took the lease. Another Manager
        // can now change the settings, even to a value of the same length.
        let receive = || serde_json::from_slice::<PreparedLaunch>(&wire);
        let old = fs::read(&settings)?;
        fs::write(&settings, "vanilla = true ")?;
        let mut launch = receive()?;
        let error = crate::player::worker(&root, &mut launch.request, launch.profile).unwrap_err();
        assert!(
            error.to_string().contains("Profile changed during launch"),
            "{error}"
        );
        assert!(!root.join("GateKit/launching").try_exists()?);
        assert!(!root.join("GateKitMods").try_exists()?);
        assert!(!container.base().join("GameView").try_exists()?);
        fs::remove_file(&settings)?;
        assert!(receive()?.profile.acquire(&root).is_err());
        fs::write(&settings, old)?;
        let identity = root.join("workspace.id");
        let original = fs::read(&identity)?;
        fs::write(&identity, profile::unique()?)?;
        assert!(receive()?.profile.acquire(&root).is_err());
        fs::write(identity, original)?;
        drop(receive()?.profile.acquire(&root)?);
        drop(container);
        crate::validate_tree(&base, true)?;
        assert_eq!(profile::resolve(&base)?, base);
        assert_eq!(base.parent(), Some(parent.as_path()));
        fs::remove_dir_all(base)
    }

    #[test]
    fn sdl_search_name_requires_a_verified_local_runtime() -> io::Result<()> {
        assert!(!needs_local_runtime(Path::new(r"C:\GateKit\GateKit.dll")));
        assert!(needs_local_runtime(Path::new(
            r"C:\Player, Mods\GateKit.dll"
        )));
        let root = env::temp_dir().join(format!("gatekit-local-{}", profile::unique()?));
        let runtime = root.join("Ω/GateKit.dll");
        let local = root.join("Game/bin/GateKit.dll");
        fs::create_dir_all(runtime.parent().unwrap())?;
        fs::create_dir_all(local.parent().unwrap())?;
        fs::write(&runtime, b"expected")?;
        assert!(pin_runtime(&root, &runtime, &mut Vec::new()).is_err());
        fs::write(&local, b"foreign")?;
        assert!(pin_runtime(&root, &runtime, &mut Vec::new()).is_err());
        fs::write(&local, b"expected")?;
        let mut pins = Vec::new();
        assert_eq!(
            pin_runtime(&root, &runtime, &mut pins)?,
            Path::new("GateKit.dll")
        );
        assert!(fs::write(&local, b"replace").is_err());
        drop(pins);
        fs::remove_dir_all(root)
    }

    #[test]
    fn external_clients_select_an_explicit_or_sibling_worker() -> io::Result<()> {
        let dir = env::temp_dir().join(format!("gatekit-worker-{}", profile::unique()?));
        fs::create_dir(&dir)?;
        let caller = dir.join("client.exe");
        let worker = dir.join("gatekit.exe");
        let other = env::current_exe()?;
        assert!(worker_path(&caller, None).is_err());
        File::create_new(&worker)?;
        assert_eq!(worker_path(&caller, None)?, worker);
        assert_eq!(
            worker_path(&caller, Some(other.clone().into_os_string()))?,
            other
        );
        assert!(worker_path(&caller, Some("gatekit.exe".into())).is_err());
        assert_eq!(worker_path(&worker, Some(other.into_os_string()))?, worker);
        fs::remove_dir_all(dir)
    }

    #[test]
    fn reply_is_visible_while_worker_and_caller_hold_the_profile() -> io::Result<()> {
        let root = env::temp_dir().join(format!("gatekit-reply-{}", profile::unique()?));
        fs::create_dir_all(root.join("Sessions"))?;
        let request = Request {
            media_only_build: false,
            opts: Options::default(),
            channel: Default::default(),
            project: None,
            ticket: profile::unique()?,
            replied: Default::default(),
        };
        {
            let _caller = Records::open(&root)?;
            let _worker = Records::open(&root)?;
            let _held = crate::profile_shot::pin_profile(&root)?;
            let cancel = Cancellation::default().listen()?;
            let (inbox, sender) = reply::Inbox::new(&request.ticket, &cancel)?;
            request.channel.replace(Some(sender));
            request.reply(Reply::Error {
                error: "completed".into(),
            })?;
            let me = (
                std::process::id(),
                creation_time(unsafe { GetCurrentProcess() })?,
            );
            assert!(inbox.receive(&request.ticket, (me.0, me.1 + 1)).is_err());
            assert!(inbox.receive(&request.ticket, (me.0 + 1, me.1)).is_err());
            let reply = inbox.receive(&request.ticket, me)?;
            assert!(matches!(reply, Some(Reply::Error{error}) if error == "completed"));
        }
        fs::remove_dir_all(root)
    }
    #[test]
    fn rejects_conflicting_or_unsupported_launch_options() {
        for opts in [
            Options {
                vanilla: true,
                developer: true,
                ..Options::default()
            },
            Options {
                vanilla: true,
                frame_timing: true,
                ..Options::default()
            },
            Options {
                timeout: 0,
                ..Options::default()
            },
            Options {
                renderer: Some("dx12".into()),
                ..Options::default()
            },
            Options {
                level: Some("GustavX:A".into()),
                save: Some("B".into()),
                ..Options::default()
            },
            Options {
                level: Some("GustavX:A".into()),
                continue_game: true,
                ..Options::default()
            },
        ] {
            assert!(opts.arguments().is_err());
        }
    }
}

#[cfg(test)]
mod lifecycle {
    use super::*;
    use signals::Directory;
    use std::io::Write;
    use std::process::Stdio;
    const SLOT: &str = "Astarion Ω-123__QuickSave 0";

    fn listen(request: &Request) -> io::Result<(Request, reply::Inbox)> {
        let copy = serde_json::from_value(serde_json::to_value(request)?)?;
        let cancel = Cancellation::default().listen()?;
        let (inbox, sender) = reply::Inbox::new(&request.ticket, &cancel)?;
        request.channel.replace(Some(sender));
        Ok((copy, inbox))
    }

    fn response(listener: &(Request, reply::Inbox)) -> io::Result<Reply> {
        if unsafe { WaitForSingleObject(listener.1.event(), 7000) }
            != windows_sys::Win32::Foundation::WAIT_OBJECT_0
        {
            return Err(fail("Missing launch reply"));
        }
        let owner = (
            std::process::id(),
            creation_time(unsafe { GetCurrentProcess() })?,
        );
        listener
            .1
            .receive(&listener.0.ticket, owner)?
            .ok_or_else(|| fail("Missing launch receipt"))
    }

    #[test]
    #[ignore = "Inert process writing a short, synthetic engine log"]
    fn mock_client() -> io::Result<()> {
        let root = PathBuf::from(env::var_os("GATEKIT_MOCK_ROOT").unwrap());
        let mut log = File::create_new(root.join("Game/bin/network.fresh.log"))?;
        writeln!(log, "ServerLoadProtocol: Load savegame request: {SLOT}")?;
        writeln!(
            log,
            "ServerLoadProtocol: Received level loaded (Test) from 1"
        )?;
        if env::var_os("GATEKIT_WAIT_FOR_RUNNING").is_some() {
            File::create_new(root.join("test-load"))?;
            Directory::watch(&root, false)?.until(|| root.join("test-running").try_exists())?;
        }
        writeln!(log, "SERVER STATE SWAP - from: LoadLevel, to: Running")?;
        writeln!(log, "CLIENT STATE SWAP - from: PrepareRunning, to: Running")?;
        Directory::watch(&root, false)?.until(|| root.join("test-exit").try_exists())
    }

    #[test]
    fn open_log_confirms_a_late_running_pair_without_an_audio_client() -> io::Result<()> {
        let parent = profile::resolve(env::current_exe()?.parent().unwrap())?;
        for sound in [false, true] {
            let root = parent.join(format!("gatekit-silent-{}", profile::unique()?));
            for folder in ["Game/bin", "Sessions", "Incidents"] {
                fs::create_dir_all(root.join(folder))?;
            }
            let mut log = Log::before(&root)?;
            let request = Request::local(&Options {
                save: Some(SLOT.into()),
                timeout: 5,
                sound,
                ..Default::default()
            })?;
            let reply = listen(&request)?;
            let mut child = inactive::Renderer::Ordinary(
                Command::new(env::current_exe()?)
                    .env("GATEKIT_MOCK_ROOT", &root)
                    .env("GATEKIT_WAIT_FOR_RUNNING", "1")
                    .args(["--ignored", "--exact", "launch::lifecycle::mock_client"])
                    .stdout(Stdio::null())
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            Directory::watch(&root, false)?.until(|| root.join("test-load").try_exists())?;
            assert!(!log.reached(&request.opts)?);
            let session = root.join("Sessions/gatekit-run-42-123");
            let stop = session.with_extension("stop");
            File::create_new(&stop)?;
            thread::scope(|scope| -> io::Result<()> {
                let dir = &root;
                let worker = scope.spawn(move || {
                    monitor::watch_session(
                        dir,
                        "gatekit-run-42-123",
                        &mut child,
                        &request,
                        &mut log,
                        None,
                    )
                });
                Directory::watch(&root.join("Sessions"), false)?.until_removed(&stop)?;
                assert!(!session.with_extension("ready").try_exists()?);
                File::create_new(root.join("test-running"))?;
                let info = response(&reply)?;
                File::create_new(root.join("test-exit"))?;
                assert!(worker.join().unwrap()?.success());
                assert!(
                    matches!(info, Reply::Ready(s) if s.muted.is_none() && s.save.as_deref() == Some(SLOT))
                );
                Ok(())
            })?;
            crate::validate_tree(&root, true)?;
            fs::remove_dir_all(&root)?;
        }
        Ok(())
    }

    #[test]
    fn player_receipt_failure_does_not_block_stop() -> io::Result<()> {
        const TOKEN: &str = "0123456789abcdef0123456789abcdef";
        const ID: &str = "gatekit-run-42-123";
        let parent = profile::resolve(env::current_exe()?.parent().unwrap())?;
        for case in [
            "confirmed",
            "wrong-session",
            "wrong-pid",
            "wrong-hash",
            "wrong-order",
            "timeout",
        ] {
            let root = parent.join(format!("gatekit-receipt-{}", profile::unique()?));
            fs::create_dir(&root)?;
            for folder in ["Game/bin", "Sessions", "Incidents"] {
                fs::create_dir_all(root.join(folder))?;
            }
            let report = root.join(format!("{TOKEN}.ready"));
            let last = root.join("last-run.json");
            let request = Request::local(&Options {
                continue_game: true,
                timeout: if case == "timeout" { 1 } else { 5 },
                ..Default::default()
            })?;
            let reply = listen(&request)?;
            let session = root.join("Sessions").join(ID);
            let stop = session.with_extension("stop");
            File::create_new(&stop)?;
            let marker = session.with_extension("ready");
            let mut log = Log::before(&root)?;
            log.expect_player(
                report.clone(),
                (
                    Some(crate::player::BUILD),
                    crate::player::renderer_digest(Path::new("bg3_dx11.exe"))?.into(),
                ),
                TOKEN,
                &[
                    ("demo/a".into(), "ab".repeat(32)),
                    ("demo/b".into(), "cd".repeat(32)),
                ],
                "fixture-profile",
                last.clone(),
            );
            let mut child = inactive::Renderer::Ordinary(
                Command::new(env::current_exe()?)
                    .env("GATEKIT_MOCK_ROOT", &root)
                    .args(["--ignored", "--exact", "launch::lifecycle::mock_client"])
                    .stdout(Stdio::null())
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            let pid = child.id();
            thread::scope(|scope| -> io::Result<()> {
                let dir = &root;
                let worker = scope.spawn(move || {
                    let status = watch(dir, ID, &mut child, &request, &mut log)?;
                    Ok::<_, io::Error>((status, log.launch_result(), log.take_ready()))
                });
                let changes = Directory::watch(&root.join("Sessions"), false)?;
                changes.until_removed(&stop)?;
                assert!(!marker.exists() && !last.exists());
                if case != "timeout" {
                    let token = if case == "wrong-session" {
                        "other"
                    } else {
                        TOKEN
                    };
                    let pid = if case == "wrong-pid" { 0 } else { pid };
                    crate::profiles::write_json(
                        &report,
                        &crate::player::Ready {
                            pid,
                            achievements_status: String::new(),
                            session: token.into(),
                            loaded: if case == "wrong-order" {
                                vec!["demo/b".into(), "demo/a".into()]
                            } else {
                                vec!["demo/a".into(), "demo/b".into()]
                            },
                            sha256: vec![
                                "ab".repeat(32),
                                if case == "wrong-hash" { "bb" } else { "cd" }.repeat(32),
                            ],
                            errors: vec!["bad".into()],
                            startup_error: None,
                            sdl_entry_unix_us: 0,
                            first_poll_unix_us: 0,
                        },
                    )?;
                }
                let info = response(&reply)?;
                match info {
                    Reply::Ready(session) if case == "confirmed" => {
                        assert_eq!(session.loaded, ["demo/a", "demo/b"]);
                        assert_eq!(session.errors, ["bad"]);
                        assert!(marker.exists() && last.exists());
                        let record: crate::profiles::Activation =
                            serde_json::from_slice(&fs::read(&last)?)?;
                        assert!(record.approved);
                        assert_eq!(record.launch, ID);
                        assert_eq!(record.profile_id, "fixture-profile");
                        fs::remove_file(&report)?;
                    }
                    Reply::Error { error } if case != "confirmed" => {
                        assert!(error.contains("GateKit"), "{error}");
                        assert!(!marker.exists());
                        if matches!(case, "wrong-hash" | "wrong-order") {
                            let report: crate::profiles::Activation =
                                serde_json::from_slice(&fs::read(&last)?)?;
                            assert!(!report.approved);
                            assert!(report.diagnostic.is_some());
                            assert_eq!(report.ready.errors, ["bad"]);
                        } else {
                            assert!(!last.exists());
                        }
                        assert_eq!(
                            session.with_extension("timeout").exists(),
                            case == "timeout"
                        );
                    }
                    _ => panic!("Unexpected response for {case}"),
                }
                // The mock has no window. Stop is consumed by the monitor
                // even after rejection, then the fixture exits voluntarily.
                File::create_new(&stop)?;
                changes.until_removed(&stop)?;
                File::create_new(root.join("test-exit"))?;
                let (exit, result, ready) = worker.join().unwrap()?;
                assert!(exit.success());
                assert_eq!(result.is_ok(), case == "confirmed");
                assert_eq!(ready.is_some(), case == "confirmed");
                if let Some(ready) = ready {
                    assert_eq!(ready.sha256, ["ab".repeat(32), "cd".repeat(32)]);
                }
                Ok(())
            })?;
            crate::validate_tree(&root, true)?;
            assert_eq!(profile::resolve(&root)?, root);
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn tracks_one_live_session_and_stops_only_that_session() -> io::Result<()> {
        let parent = profile::resolve(env::current_exe()?.parent().unwrap())?;
        let root = parent.join(format!("gatekit-monitor-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let bin = root.join("Game/bin");
        fs::create_dir_all(&bin)?;
        fs::create_dir(root.join("GateKit"))?;
        fs::create_dir(root.join("Sessions"))?;
        File::create_new(root.join("session.lock"))?;
        fs::write(root.join("workspace.id"), profile::unique()?)?;
        fs::write(root.join("shared-install.txt"), b"fixture")?;
        // The child is a copy of this very test harness. It has no game assets.
        let client = bin.join("bg3_dx11.exe");
        fs::copy(env::current_exe()?, &client)?;
        let request = Request {
            media_only_build: false,
            channel: Default::default(),
            opts: Options {
                save: Some(SLOT.to_owned()),
                timeout: 5,
                ..Default::default()
            },
            project: None,
            ticket: profile::unique()?,
            replied: Default::default(),
        };
        let reply = listen(&request)?;
        thread::scope(|scope| -> io::Result<()> {
            let dir = &root;
            let worker = scope.spawn(move || -> io::Result<()> {
                let _lock = profile::lock(dir)?;
                let mut child = Command::new(client);
                child
                    .env("GATEKIT_MOCK_ROOT", dir)
                    .args(["--ignored", "--exact", "launch::lifecycle::mock_client"])
                    .stdout(Stdio::null())
                    .stdin(Stdio::null())
                    .stderr(Stdio::null());
                let status = Records::open(dir)?.run_fixture(&mut child, "dx11", Some(&request))?;
                assert!(status.success());
                Ok(())
            });
            let info = match response(&reply)? {
                Reply::Ready(session) => *session,
                Reply::Error { error } => return Err(fail(&error)),
            };
            assert_eq!(info.state, "running");
            assert_eq!(info.save.as_deref(), Some(SLOT));
            let (id, pid) = current(&root)?;
            assert_eq!(info.session, id);
            assert_eq!(info.pid, pid);
            let me = (
                std::process::id(),
                creation_time(unsafe { GetCurrentProcess() })?,
            );
            reply.0.verify(&root, me, &info)?;
            assert!(reply.0.verify(&root, (me.0, me.1 + 1), &info).is_err());
            for altered in [
                Session {
                    network: json!({"internet": true, "lan": true}),
                    ..info.clone()
                },
                Session {
                    session: "other".into(),
                    ..info.clone()
                },
                Session {
                    pid: 0,
                    ..info.clone()
                },
                Session {
                    renderer: "vulkan".into(),
                    ..info.clone()
                },
                Session {
                    state: "menu".into(),
                    ..info.clone()
                },
                Session {
                    save: None,
                    ..info.clone()
                },
                Session {
                    startup_path: "level".into(),
                    ..info.clone()
                },
                Session {
                    level: None,
                    ..info.clone()
                },
                Session {
                    hidden: !info.hidden,
                    ..info.clone()
                },
            ] {
                assert!(reply.0.verify(&root, me, &altered).is_err());
            }
            assert!(profile::lock(&root).is_err());
            fs::write(root.join("shared-install.txt"), b"changed")?;
            assert!(current(&root).is_err());
            fs::write(root.join("shared-install.txt"), b"fixture")?;
            let stopped = shutdown::observe(&root, |path| {
                assert_eq!(path, root.join("Sessions").join(id).with_extension("stop"));
                Directory::watch(&root.join("Sessions"), false)?.until_removed(path)?;
                File::create_new(root.join("test-exit"))?;
                worker.join().unwrap()
            })?;
            assert_eq!(stopped["state"], "stopped");
            assert!(current(&root).is_err());
            Ok(())
        })?;
        crate::validate_tree(&root, true)?;
        assert_eq!(profile::resolve(&root)?, root);
        fs::remove_dir_all(root)
    }
}
