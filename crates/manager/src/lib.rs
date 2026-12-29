//! Shared application operations for the CLI and the Desktop shell.
//!
//! Start with [`execute`] for CLI arguments, [`resolve_profile`] for a saved
//! selection or [`desktop`] for UI requests. Use [`layout`] for sidebar order and [`storage`] for saved records.

use clap::{Parser, Subcommand};
pub fn branding() -> &'static [u8] {
    include_bytes!("../assets/logo.png")
}
mod catalog;
mod conflicts;
mod content;
pub mod desktop;
mod development;
mod environment;
mod icons;
pub use catalog::resolve as resolve_profile;
pub use gatekit_game::content::{SaveArtwork, SaveImage, mod_artwork, mod_banner, save_artwork};
pub use icons::{avatar, monogram};
mod inventory;
pub mod layout;
mod packages;
mod resources;
pub mod storage;
pub use packages::package_impact;
mod updates;
pub use gatekit_game::launch::BUILD_WARNING;
pub use gatekit_game::launch::Cancellation;
#[cfg(feature = "portraits")]
pub use gatekit_game::portraits::Party;

/// Shared by the selected profile's background requests and its command
/// barrier. Never acquire this lock on the presentation thread.
#[derive(Default)]
#[cfg(feature = "portraits")]
pub struct PortraitWorker(std::sync::Mutex<gatekit_game::portraits::Browser>);

#[cfg(feature = "portraits")]
impl PortraitWorker {
    /// Wait for open files, then let the caller dispose of the detached
    /// in-memory index independently of the next command.
    pub fn release(&self) -> impl Send + use<> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
    pub fn party(
        &self,
        root: &Path,
        id: &str,
        slot: &str,
        version: &str,
        cancel: &Cancellation,
    ) -> io::Result<Party> {
        let mut worker = self
            .0
            .lock()
            .map_err(|_| io::Error::other("Portrait worker failed"))?;
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let vanilla = checked_profile(root, id)?.vanilla;
        let check = || {
            if cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
            }
            if checked_profile(root, id)?.vanilla != vanilla {
                return Err(io::Error::other("Profile settings changed"));
            }
            Ok(())
        };
        worker.party(root, vanilla, slot, version, &check)
    }
}
#[test]
#[cfg(feature = "portraits")]
fn retired_portrait_request_never_reopens_the_profile() {
    let cancel = Cancellation::default();
    cancel.cancel();
    let result = PortraitWorker::default().party(Path::new(""), "", "", "", &cancel);
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Interrupted);
}

use gatekit_game::release;

struct Job<'a> {
    send: &'a dyn Fn(String),
    cancelled: &'a Cancellation,
}
impl Job<'_> {
    fn step(&self, message: impl Into<String>) -> io::Result<()> {
        (self.send)(message.into());
        if self.cancelled.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }
        Ok(())
    }
}

/// Run a Manager command without the executable name. An embedding process
/// must set `GATEKIT_HOME` and an absolute `GATEKIT_EXE` before dispatch.
///
/// Invalid arguments return [`io::ErrorKind::InvalidInput`]. Execution can
/// also fail when a selected profile is unavailable. Use [`execute_observed`]
/// for progress and cancellation.
///
/// ```no_run
/// let profiles = gatekit_manager::execute(vec!["profile".into(), "list".into()])?;
/// println!("{profiles}");
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn execute(args: Vec<String>) -> io::Result<Value> {
    execute_observed(args, |_| {}, &Cancellation::default())
}

/// Run once at application startup, before loading the runtime, tools or profiles.
/// Detached update workers enter through their dedicated commands instead.
pub fn recover_installation() -> io::Result<()> {
    updates::recover(env::current_exe()?.parent().unwrap())
}
/// Check an action without accessing files, starting a game or changing settings.
pub fn validate(args: Vec<String>) -> io::Result<()> {
    parse_action(args)?.command.validate_capture()
}

/// A dialog can outlive a move or a deletion by another Manager client.
/// Revalidate the selected identity before applying commands to its old path.
pub fn check_profile(root: &Path, expected: &str) -> io::Result<()> {
    checked_profile(root, expected).map(drop)
}
fn checked_profile(root: &Path, expected: &str) -> io::Result<catalog::Profile> {
    let actual = gatekit_game::profiles::resolve_workspace(root)?;
    let profile = catalog::read(&actual)?;
    if profile.id != expected {
        return Err(io::Error::other(
            "The selected profile has been replaced. Review the new profile before continuing.",
        ));
    }
    Ok(profile)
}
fn parse_action(args: Vec<String>) -> io::Result<Cli> {
    Cli::try_parse_from(std::iter::once("gatekit".to_owned()).chain(args))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))
}

/// Run [`execute`] with a progress callback. Cancellation at a job step
/// returns [`io::ErrorKind::Interrupted`] and cannot undo earlier work.
pub fn execute_observed(
    args: Vec<String>,
    progress: impl Fn(String),
    cancelled: &Cancellation,
) -> io::Result<Value> {
    let cli = parse_action(args)?;
    dispatch(
        cli,
        &Job {
            send: &progress,
            cancelled,
        },
    )
}
use gatekit_game::{
    capture, firewall, launch, player,
    profiles::{self, Game, Retention},
    project::Project,
};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    version,
    about = "GateKit Manager · BG3 profiles and game sessions",
    after_help = "Choose a profile with --profile or gatekit.toml. Use --json for scripts."
)]
struct Cli {
    /// Write one machine-readable result to stdout.
    #[arg(long, global = true)]
    json: bool,
    /// Select a profile by absolute folder path or local name.
    #[arg(long, global = true, short = 'p')]
    profile: Option<String>,
    /// Path to gatekit.toml. Defaults to the nearest project directory.
    #[arg(long, global = true)]
    project: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}

#[derive(clap::Args)]
struct Capture<T: clap::Args> {
    #[command(flatten)]
    options: T,
    /// Require the session ID returned by status. Manager verifies its process.
    #[arg(long)]
    session: Option<String>,
    /// Also require this game process ID for --session.
    #[arg(long, requires = "session", value_parser = clap::value_parser!(u32).range(1..))]
    pid: Option<u32>,
}

impl<T: clap::Args> Capture<T> {
    // A queued or interactive request must never follow a restart. Only the
    // launcher's verified tuple is passed to the service, never a caller path.
    fn target(&self, current: (String, u32)) -> io::Result<(String, u32)> {
        if self.session.as_ref().is_some_and(|s| *s != current.0)
            || self.pid.is_some_and(|p| p != current.1)
        {
            return Err(io::Error::other("The selected capture session changed"));
        }
        Ok(current)
    }
}

#[derive(Subcommand)]
enum Action {
    /// Manage this installation in the user PATH.
    Path {
        #[command(subcommand)]
        action: environment::PathAction,
    },
    /// Configure development dependencies and register the CLI.
    Setup,
    /// Run tadpole, candlekeep, dev or i18n with the tool's own options.
    Tool {
        #[arg(trailing_var_arg = true, num_args = 1.., value_name = "NAME [ARGS]...")]
        args: Vec<OsString>,
    },
    /// Compile a Rust project or assemble a data or prebuilt project.
    Build(development::Options),
    /// Build and verify GKM and/or PAK outputs in dist.
    Package(development::Options),
    /// Import an intact BG3 package into a new author project.
    ImportPak {
        source: PathBuf,
        destination: PathBuf,
        #[arg(long)]
        id: String,
    },
    /// Extract a verified GKM into a new author project.
    Unpack {
        source: PathBuf,
        destination: PathBuf,
    },
    /// Check a project file, package directory or archive without loading code.
    Validate {
        source: PathBuf,
        /// Check external patch fields against an owner project, GKM or loose package. Repeat for more owners.
        #[arg(long, value_name = "OWNER")]
        schema: Vec<PathBuf>,
    },
    Update(updates::Update),
    Settings {
        #[arg(long)]
        repository: Option<String>,
    },
    Tools {
        #[command(subcommand)]
        action: updates::Tools,
    },
    Packages {
        #[command(subcommand)]
        action: packages::Packages,
    },
    /// Preview the full mod queue and change content priority.
    Content {
        #[command(subcommand)]
        action: packages::Content,
    },
    Saves {
        #[command(subcommand)]
        action: content::Saves,
    },
    /// Inspect resources, explain a field, or set a profile decision.
    Resources {
        #[command(subcommand)]
        action: resources::Command,
    },
    Mods {
        #[command(subcommand)]
        action: content::Mods,
    },
    Incidents {
        #[command(subcommand)]
        action: Incident,
    },
    /// Inspect live equipment decisions and profile choices without developer tools.
    Conflicts {
        #[arg(long, default_value = "en")]
        locale: String,
        #[command(subcommand)]
        action: gatekit_session::conflicts::Command,
    },
    Show,
    Hide,
    /// Check the local toolkit and selected installation.
    Doctor,
    /// Choose or inspect the BG3 installation.
    Game {
        #[command(subcommand)]
        action: GameAction,
    },
    /// Create and manage reusable private game profiles.
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Initialize gatekit.toml in the current directory.
    Init {
        #[command(flatten)]
        options: development::SdkInput,
        /// Create a data-only project without installing the SDK.
        #[arg(long, requires = "id", conflicts_with_all = ["sdk_archive", "profile"])]
        data: bool,
        #[arg(long, requires = "data", value_name = "PUBLISHER/PACKAGE")]
        id: Option<String>,
    },
    /// Synchronize the current project's files without starting BG3.
    Deploy,
    /// Synchronize and start BG3. Returns when the requested destination is ready.
    Run {
        #[command(flatten)]
        options: launch::Options,
        /// Override the profile's modded achievement preference for one GateKit session.
        #[arg(long, action=clap::ArgAction::Set)]
        achievements: Option<bool>,
        /// Open on the user's desktop even for a hidden project.
        #[arg(long, conflicts_with = "hidden")]
        visible: bool,
        #[arg(long, conflicts_with = "intro")]
        skip_intro: bool,
        #[arg(long, conflicts_with = "gamepad")]
        keyboard: bool,
        /// Override the project's sound setting for this renderer only.
        #[arg(long, conflicts_with = "sound")]
        mute: bool,
        /// Use the main menu instead of the project's save or level.
        #[arg(long,conflicts_with_all=["save","level","continue_game"])]
        menu: bool,
    },
    /// Inspect the current session.
    Status,
    /// Manage the optional Windows service independently of any profile.
    NetworkService {
        #[arg(value_parser=["status","install","repair","remove","decline"], default_value="status")]
        action: String,
    },
    /// Choose LAN and outbound Internet access for the next BG3 process.
    Network {
        #[arg(value_parser=["status","lan-on","lan-off","internet-on","internet-off","repair","disable"], default_value="status")]
        action: String,
    },
    /// Request a normal close of this profile's game.
    Stop,
    /// Capture a frame of the selected session.
    Shot(Capture<capture::Options>),
    /// Save a looping GIF (5 seconds, up to 1280x720 by default).
    Gif(Capture<capture::Gif>),
    /// Record numbered frames, a JSON manifest and an optional GIF.
    Series(Capture<capture::Series>),
}

impl Action {
    fn validate_capture(&self) -> io::Result<()> {
        match self {
            Self::Series(opts) => opts.options.planned_samples().map(drop),
            Self::Gif(opts) => opts.options.planned_samples().map(drop),
            _ => Ok(()),
        }
    }
}
#[derive(Subcommand)]
enum Incident {
    List,
    Read { id: String },
}
#[derive(Subcommand)]
enum GameAction {
    /// Choose the folder containing bin and Data as the default for new profiles.
    ///
    /// Existing profiles keep their own game. Use profile relink to change one.
    Set { path: PathBuf },
    /// Identify the build and show its verified contents.
    Info,
}
#[derive(Subcommand)]
enum ProfileAction {
    /// Manage sidebar categories and the order of profiles.
    Layout {
        /// Reject a stale edit using the revision from profile list.
        #[arg(long)]
        expect: Option<u64>,
        #[command(subcommand)]
        edit: layout::Edit,
    },
    /// Create a private profile by name or absolute local path.
    Create {
        name: String,
        #[arg(long)]
        vanilla: bool,
        /// Choose a verified installation instead of the configured game.
        #[arg(long)]
        game: Option<PathBuf>,
    },
    Attach {
        path: PathBuf,
    },
    Rename {
        name: String,
        new_name: String,
    },
    Move {
        name: String,
        path: PathBuf,
    },
    Clone {
        name: String,
        target: String,
        #[arg(long)]
        settings: bool,
        #[arg(long)]
        mods: bool,
        #[arg(long)]
        saves: bool,
    },
    Delete {
        name: String,
        #[arg(long)]
        confirm: bool,
    },
    Info {
        name: String,
    },
    /// Inspect the profile environment without walking the storage tree.
    Summary {
        name: String,
    },
    /// Read or change the private game's installed language using a BCP 47 tag.
    Language {
        name: String,
        locale: Option<String>,
    },
    Set {
        name: String,
        #[command(flatten)]
        changes: catalog::Changes,
    },
    Icon {
        name: String,
        #[arg(long, required_unless_present = "generate")]
        from: Option<PathBuf>,
        #[arg(long, conflicts_with = "from")]
        generate: bool,
    },
    Open {
        name: String,
        #[arg(default_value = "root")]
        folder: String,
    },
    Shortcut {
        name: String,
    },
    Command {
        name: String,
    },
    /// List profiles and their active sessions.
    List {
        /// Defer inspecting mods, loaders and executable images.
        #[arg(long)]
        quick: bool,
    },
    /// Refresh a stopped profile after an update in the same game folder.
    Refresh {
        name: String,
        /// Confirm the original installation path.
        #[arg(long)]
        game: Option<PathBuf>,
    },
    /// Use a different BG3 installation for this stopped profile.
    ///
    /// Move or install BG3 yourself first. Manager checks the new installation
    /// and updates the private game view if present. The old game folder can
    /// be missing. Saves, settings, mods and the default game stay in place.
    Relink {
        name: String,
        /// New BG3 folder containing bin and Data.
        #[arg(long)]
        game: PathBuf,
    },
    /// Copy a save slot or settings from a chosen BG3 data directory.
    Import {
        name: String,
        #[arg(long)]
        settings: Option<PathBuf>,
        #[arg(long)]
        save: Option<PathBuf>,
    },
    /// Inspect, configure or remove inbound block rules for this profile only.
    Firewall {
        name: String,
        #[arg(value_parser=["status","setup","remove"],default_value="status")]
        action: String,
    },
    /// Show private and shared byte counts.
    Usage {
        name: String,
    },
    /// Set diagnostic retention limits for this profile.
    Retention {
        name: String,
        #[arg(long, default_value_t = 20)]
        sessions: usize,
        #[arg(long, default_value_t = 1024)]
        mib: u64,
    },
    /// Trim diagnostics to the configured limits, or remove them all.
    Clean {
        name: String,
        #[arg(long)]
        all: bool,
    },
}
fn profile_command(action: ProfileAction, job: &Job) -> io::Result<Value> {
    match action {
        ProfileAction::List { quick } => layout::catalog(None, quick, job),
        ProfileAction::Layout { expect, edit } => layout::catalog(Some((expect, edit)), false, job),
        ProfileAction::Summary { name } => catalog::info(&catalog::resolve(&name)?, false),
        ProfileAction::Language { name, locale } => {
            gatekit_game::installation::game_language(&catalog::resolve(&name)?, locale.as_deref())
        }
        ProfileAction::Info { name } => catalog::info(&catalog::resolve(&name)?, true),
        ProfileAction::Create {
            name,
            game,
            vanilla,
        } => catalog::create(&name, game.as_deref(), vanilla, job),
        ProfileAction::Attach { path } => catalog::attach(&path),
        ProfileAction::Rename { name, new_name } => catalog::modify(&name, |root, p| {
            p.name = new_name;
            p.validate()?;
            icons::refresh(root, p)
        }),
        ProfileAction::Set { name, changes } => catalog::modify(&name, |_, p| changes.apply(p)),
        ProfileAction::Clone {
            name,
            target,
            settings,
            mods,
            saves,
        } => catalog::duplicate(&name, &target, settings, mods, saves, false, job),
        ProfileAction::Move { name, path } => {
            catalog::duplicate(&name, &path.to_string_lossy(), true, true, true, true, job)
        }
        ProfileAction::Delete { name, confirm } => catalog::delete(&name, confirm),
        ProfileAction::Icon { name, from, .. } => {
            catalog::modify(&name, |root, p| icons::change(root, p, from.as_deref()))
        }
        ProfileAction::Open { name, folder } => catalog::folder(&name, &folder),
        ProfileAction::Command { name } => {
            let selector = catalog::selector(&name)?;
            Ok(json!({"command":format!("gatekit run -p \"{selector}\"")}))
        }
        ProfileAction::Shortcut { name } => {
            let root = catalog::resolve(&name)?;
            let game = gatekit_game::profile::verify(&root)?;
            let path = player::shortcut(&root.to_string_lossy(), &game, |root| {
                let profile = catalog::read(root)?;
                icons::refresh(root, &profile)?;
                Ok(profile.id)
            })?;
            Ok(json!({"path":path}))
        }
        ProfileAction::Refresh { name, game } => {
            profiles::refresh(&catalog::resolve(&name)?, game.as_deref())
        }
        ProfileAction::Relink { name, game } => catalog::relink(&name, &game),
        ProfileAction::Import {
            name,
            settings,
            save,
        } => profiles::import_observed(
            &catalog::resolve(&name)?,
            settings.as_deref(),
            save.as_deref(),
            &|s| job.step(s),
        ),
        ProfileAction::Firewall { name, action } => profile_policy(
            &name,
            &catalog::resolve(&name)?,
            &action,
            firewall::manage_container,
        ),
        ProfileAction::Usage { name } => profiles::usage(&catalog::resolve(&name)?),
        ProfileAction::Retention {
            name,
            sessions,
            mib,
        } => Retention { sessions, mib }.set(&catalog::resolve(&name)?),
        ProfileAction::Clean { name, all } => profiles::clean(&catalog::resolve(&name)?, all),
    }
}
fn doctor(job: &Job) -> io::Result<Value> {
    let exe = env::current_exe()?;
    let dir = exe.parent().unwrap();
    let tools = updates::tools(updates::Tools::Status, job)
        .unwrap_or_else(|e| json!({"error":e.to_string()}));
    let required = [
        "gatekit.exe",
        "gatekit-network.exe",
        "Runtime/GateKit.dll",
        "Runtime/GateKitMedia.dll",
    ];
    let missing: Vec<_> = required
        .into_iter()
        .filter(|name| !dir.join(name).is_file())
        .collect();
    let game = Game::get().and_then(|g| g.info());
    let ready = game
        .as_ref()
        .is_ok_and(|v| v["capabilities"]["isolated_launch"] == true)
        && missing.is_empty();
    let mut info =
        game.unwrap_or_else(|e| json!({"error":e.to_string(),"hint":"gatekit game set <PATH>"}));
    info.as_object_mut().unwrap().remove("bin");
    Ok(
        json!({"version":env!("CARGO_PKG_VERSION"),"executable":exe,"home":profiles::home()?,"game":info,"tools":tools,"missing":missing,"ready":ready,"development":environment::diagnostics()}),
    )
}

/// A second Manager may edit the profile while progress is delivered.
/// Pin the rechecked inputs until the operation owns its workspace lease.
fn prepare_profile(
    root: &Path,
    job: &Job,
    matches: impl FnOnce(&catalog::Profile, &catalog::Profile) -> bool,
) -> io::Result<(catalog::Profile, Vec<std::fs::File>)> {
    let workspace = player::inspector_profile_id(root)?;
    let selected = catalog::read(root)?;
    job.step("Preparing private game files")?;
    let mut pins = gatekit_session::hold_route(root)?;
    for name in ["workspace.id", "profile.toml"] {
        pins.push(gatekit_session::pin(&root.join(name), false)?);
    }
    let current = catalog::read(root)?;
    if current.id != selected.id
        || player::inspector_profile_id(root)? != workspace
        || !matches(&selected, &current)
    {
        return Err(io::Error::other(
            "Profile changed while preparing private game files. Try again.",
        ));
    }
    Ok((current, pins))
}

fn dispatch(cli: Cli, job: &Job) -> io::Result<Value> {
    cli.command.validate_capture()?;
    job.step("Reading configuration")?;
    let action = match cli.command {
        Action::Setup => return environment::setup(job),
        Action::Path { action } => return environment::path(action),
        Action::Tool { .. } => return Err(io::Error::other("Use the CLI to stream tool output")),
        Action::Validate { source, schema } => return development::inspect_with(&source, &schema),
        Action::ImportPak {
            source,
            destination,
            id,
        } => return development::import_pak(&source, &destination, &id),
        Action::Unpack {
            source,
            destination,
        } => return development::unpack_project(&source, &destination),
        Action::Build(ref opts) | Action::Package(ref opts) => {
            let file = cli
                .project
                .or_else(|| {
                    env::current_dir()
                        .ok()?
                        .ancestors()
                        .map(|p| p.join("gatekit.toml"))
                        .find(|p| p.is_file())
                })
                .ok_or_else(|| io::Error::other("Missing gatekit.toml"))?;
            return development::run(&file, opts, matches!(cli.command, Action::Package(_)), job)
                .map_err(io::Error::other);
        }
        Action::Doctor => return doctor(job),
        Action::NetworkService { action } => {
            let decision = catalog::settings()?.join("network-offer");
            if action != "status" {
                let _guard = catalog::settings_lock("network.lock")?;
                if !decision.try_exists()? {
                    catalog::atomic(&decision, b"answered")?;
                }
                if action != "decline" {
                    firewall::service_setup(&action)?;
                }
            }
            let service = firewall::service_status();
            let offer = service == "absent" && !decision.try_exists()?;
            return Ok(json!({"service":service,"offer":offer}));
        }
        Action::Update(options) => return updates::manager(options, job),
        Action::Tools { action } => return updates::tools(action, job),
        Action::Settings { repository } => return updates::settings(repository),
        Action::Game { action } => {
            let (mut info, key) = match action {
                GameAction::Set { path } => (Game::select(&path)?, "warning"),
                GameAction::Info => (Game::get()?.info()?, "limitations"),
            };
            if let Some(message) = desktop::installation_message(&info) {
                info[key] = message.into();
            }
            return Ok(info);
        }
        Action::Profile { action } => return profile_command(action, job),
        Action::Init {
            options: opts,
            data: _,
            id,
        } => {
            if let Some(id) = id {
                return development::init_data(cli.project.as_deref(), &id);
            }
            if cli.profile.is_none() {
                return development::init(cli.project.as_deref(), &opts, job)
                    .map_err(io::Error::other);
            }
            let profile = cli
                .profile
                .ok_or_else(|| io::Error::other("Use gatekit init --profile NAME"))?;
            let profile = catalog::selector(&profile)?;
            let file = cli
                .project
                .unwrap_or(env::current_dir()?.join("gatekit.toml"));
            Project::init(&file, &profile)?;
            return Ok(json!({"created":file,"profile":profile}));
        }
        cmd => cmd,
    };
    let explicit = cli.project.is_some();
    let mut file =
        if cli.profile.is_some() && !matches!(action, Action::Run { .. } | Action::Deploy) {
            None
        } else if explicit {
            cli.project
        } else {
            env::current_dir()?
                .ancestors()
                .map(|p| p.join("gatekit.toml"))
                .find(|p| p.is_file())
        };
    let mut config = file
        .as_deref()
        .map(Project::read)
        .transpose()?
        .unwrap_or_default();
    let name = cli
        .profile
        .or_else(|| config.profile.clone())
        .ok_or_else(|| {
            io::Error::other(
                "Select --profile NAME or run gatekit init --profile NAME in a project",
            )
        })?;
    let root = catalog::resolve(&name)?;
    if !explicit
        && let Some(base) = config.profile.as_deref()
        && !base.eq_ignore_ascii_case(&name)
        && !base.eq_ignore_ascii_case(&catalog::read(&root)?.id)
    {
        file = None;
        config = Project::default();
    }
    if matches!(action, Action::Run { .. } | Action::Deploy) && config.package.is_some() {
        if catalog::read(&root)?.vanilla {
            return Err(io::Error::other(
                "Choose a modded profile for a build project",
            ));
        }
        let archive = development::runtime_archive(file.as_deref().unwrap(), job)?;
        packages::deploy_build(&root, &archive, job)?;
    }
    let root = match action {
        Action::Stop | Action::Shot(_) | Action::Gif(_) | Action::Series(_) => {
            profiles::view(&root)?
        }
        _ => root,
    };
    match action {
        Action::Deploy => {
            let project = file.as_deref().ok_or_else(|| {
                io::Error::other("Select the project with --project <gatekit.toml>")
            })?;
            let (current, _pins) = prepare_profile(&root, job, |a, b| {
                a.vanilla == b.vanilla && a.renderer == b.renderer
            })?;
            player::deploy(
                &root,
                project,
                current.vanilla,
                config.renderer.as_deref().unwrap_or(&current.renderer),
            )
        }
        Action::Run {
            options,
            visible,
            menu,
            mute,
            skip_intro,
            keyboard,
            achievements,
        } => {
            let resolve = |p: &catalog::Profile| {
                let mut options = options.clone();
                options.renderer = options
                    .renderer
                    .or_else(|| config.renderer.clone())
                    .or_else(|| Some(p.renderer.clone()));
                options.hidden =
                    !visible && (options.inactive || options.hidden || config.hidden || p.hidden);
                options.sound = !mute && (options.sound || config.sound || p.sound);
                options.intro = !skip_intro && (options.intro || config.intro || !p.skip_intro);
                options.gamepad = !keyboard && (options.gamepad || p.gamepad);
                options.vanilla = p.vanilla;
                options.achievements = achievements.unwrap_or(p.achievements);
                options.profile_name.clone_from(&p.name);
                options.icon = Some(root.join("GateKit/profile.ico"));
                if !menu
                    && !options.continue_game
                    && options.level.is_none()
                    && options.save.is_none()
                {
                    options.level.clone_from(&config.level);
                    options.save.clone_from(&config.save);
                    if options.level.is_none() && options.save.is_none() {
                        options.continue_game = p.resume;
                        options.level = (!p.level.is_empty()).then(|| p.level.clone());
                        options.save = (!p.save.is_empty()).then(|| p.save.clone());
                    }
                }
                options
            };
            let (current, _pins) = prepare_profile(&root, job, |a, b| {
                a.seed == b.seed && a.custom_icon == b.custom_icon && resolve(a) == resolve(b)
            })?;
            let options = resolve(&current);
            storage::launch(options.vanilla, job, || {
                let mut limited_build = false;
                let mut receipt = serde_json::to_value(launch::run_observed(
                    &root,
                    &options,
                    file.as_deref(),
                    |root, limited| {
                        if limited {
                            job.step(BUILD_WARNING)?;
                            limited_build = true;
                        }
                        icons::refresh(root, &current)
                    },
                    job.cancelled,
                )?)?;
                if limited_build {
                    receipt["build_warning"] = BUILD_WARNING.into();
                }
                Ok(receipt)
            })
        }
        Action::Status => profiles::status(&root),
        Action::Network { action } => profile_policy(&name, &root, &action, firewall::network),
        Action::Stop => launch::stop(&root),
        Action::Shot(opts) => {
            let (session, pid) = opts.target(launch::current(&root)?)?;
            Ok(serde_json::to_value(capture::shot(
                &root,
                &session,
                pid,
                &opts.options,
            )?)?)
        }
        Action::Gif(opts) => {
            let (session, pid) = opts.target(launch::current(&root)?)?;
            capture::gif(&root, &session, pid, opts.options)
        }
        Action::Series(opts) => {
            let (session, pid) = opts.target(launch::current(&root)?)?;
            Ok(serde_json::to_value(capture::series(
                &root,
                &session,
                pid,
                &opts.options,
            )?)?)
        }
        Action::Show | Action::Hide => gatekit_game::session_window::set_hidden(
            &profiles::view(&root)?,
            matches!(action, Action::Hide),
        ),
        Action::Incidents { action } => {
            let Ok(view) = profiles::view(&root) else {
                return Ok(json!({"incidents":[]}));
            };
            match action {
                Incident::List => gatekit_game::incidents::list(&view),
                Incident::Read { id } => gatekit_game::incidents::read(&view, &id),
            }
        }
        Action::Conflicts { locale, action } => conflicts::execute(&root, &locale, action),
        Action::Packages { action } => packages::execute(&root, action, job),
        Action::Content { action } => action.execute(&root, job),
        Action::Mods { action } => action.execute(&root, job),
        Action::Saves { action } => action.execute(&root, job),
        Action::Resources { action } => action.execute(&root),
        _ => unreachable!(),
    }
}

fn profile_policy(
    name: &str,
    root: &Path,
    action: &str,
    apply: fn(&Path, &str) -> io::Result<Value>,
) -> io::Result<Value> {
    if action == "status" {
        return apply(root, action);
    }
    let _access = profiles::Access::lock(root)?;
    let _index = catalog::settings_lock("profiles.lock")?;
    if catalog::resolve(name)? != root {
        return Err(io::Error::other(
            "Selected profile changed during network setup",
        ));
    }
    apply(root, action)
}

fn internal(args: &[OsString]) -> Option<io::Result<()>> {
    if let Some(result) = launch::dispatch_player_worker() {
        return Some(result);
    }
    let (op, tail) = args.split_first()?;
    Some(match op.to_str()? {
        "__replace" => match tail {
            [pid, hash] => updates::replace(&pid.to_string_lossy(), &hash.to_string_lossy()),
            _ => Err(io::Error::other("Invalid self-update request")),
        },
        "__retire-update" => match tail {
            [pid, name, hash] => updates::retire(
                &pid.to_string_lossy(),
                &name.to_string_lossy(),
                &hash.to_string_lossy(),
            ),
            _ => Err(io::Error::other("Invalid update cleanup request")),
        },
        "__cleanup" => match tail {
            [token, hash, owner] => release::cleanup(
                token.to_str().unwrap_or_default(),
                hash.to_str().unwrap_or_default(),
                owner.to_str().unwrap_or_default(),
            ),
            _ => Err(io::Error::other("Invalid cleanup arguments")),
        },
        _ => return None,
    })
}
fn parse<T: Parser>(machine: bool) -> T {
    match T::try_parse() {
        Ok(c) => c,
        Err(err) if machine && err.use_stderr() => {
            println!("{}", json!({"error":err.to_string()}));
            std::process::exit(2)
        }
        Err(err) => err.exit(),
    }
}

pub fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let machine = args.iter().any(|a| a == "--json");
    let outcome = if let Some(result) = internal(&args) {
        result
    } else {
        let cli = parse::<Cli>(machine);
        if let Action::Tool { args } = &cli.command {
            match recover_installation().and_then(|_| environment::tool(args)) {
                Ok(code) => std::process::exit(code),
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(2);
                }
            }
        }
        recover_installation()
            .and_then(|()| {
                dispatch(
                    cli,
                    &Job {
                        send: &|message| {
                            if message == storage::SAVE_WARNING || message == BUILD_WARNING {
                                eprintln!("{message}");
                            }
                        },
                        cancelled: &Cancellation::default(),
                    },
                )
            })
            .map(|v| {
                if machine {
                    println!("{v}")
                } else {
                    if let Some(object) = v.as_object() {
                        for (key, value) in object {
                            match value {
                                Value::String(s) => println!("{key:16} {s}"),
                                Value::Object(_) | Value::Array(_) => {
                                    println!("{key:16} {value:#}")
                                }
                                _ => println!("{key:16} {value}"),
                            }
                        }
                    } else {
                        println!("{v:#}")
                    }
                }
            })
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if machine {
                println!(
                    "{}",
                    json!({"error":e.to_string(),"kind":format!("{:?}",e.kind())})
                );
            } else {
                eprintln!("GateKit: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn tools_receive_their_own_options() {
        let Action::Tool { args, .. } =
            Cli::try_parse_from(["gatekit", "tool", "tadpole", "--json", "--help", "-p", "42"])
                .unwrap()
                .command
        else {
            panic!()
        };
        assert_eq!(args, ["tadpole", "--json", "--help", "-p", "42"]);
    }

    #[test]
    fn command_tree_has_no_conflicting_arguments() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn capture_can_require_the_exact_session_selected_before_a_restart() {
        for kind in ["shot", "series", "gif"] {
            let parse = |extra: &[&str]| {
                Cli::try_parse_from(["gatekit", kind].into_iter().chain(extra.iter().copied()))
            };
            assert!(parse(&[]).is_ok());
            assert!(parse(&["--session", "first"]).is_ok());
            assert!(parse(&["--pid", "7"]).is_err());
            assert!(parse(&["--session", "first", "--pid", "0"]).is_err());
            for (session, pid, ok) in [("first", 7, true), ("next", 7, false), ("first", 8, false)]
            {
                let current = (session.to_string(), pid);
                let resolve = |args: &[&str]| match parse(args).unwrap().command {
                    Action::Shot(opts) => opts.target(current.clone()),
                    Action::Series(opts) => opts.target(current.clone()),
                    Action::Gif(opts) => opts.target(current.clone()),
                    _ => unreachable!(),
                };
                assert_eq!(resolve(&["--session", "first", "--pid", "7"]).is_ok(), ok);
                assert_eq!(resolve(&["--session", "first"]).is_ok(), session == "first");
            }
        }
    }

    #[test]
    fn capture_limits_run_before_profile_access_or_output_creation() {
        for (kind, parameter, value, valid, oversized) in [
            ("series", "--interval", "1ms", "1s", "1001ms"),
            ("gif", "--fps", "100", "10s", "10001ms"),
            ("gif", "--fps", "3", "333.333334s", "333.333334001s"),
        ] {
            let arguments = |duration: &str| {
                [kind, parameter, value, "--duration", duration]
                    .map(str::to_owned)
                    .to_vec()
            };
            validate(arguments(valid)).unwrap();
            let expected = validate(arguments(oversized)).unwrap_err().to_string();
            assert!(expected.contains("1..1000"), "{expected}");
            let result = execute_observed(
                arguments(oversized),
                |_| panic!("accessed configuration"),
                &Cancellation::default(),
            );
            assert_eq!(result.unwrap_err().to_string(), expected);
        }
    }

    #[test]
    fn private_profiles_use_the_same_options_for_names_and_paths() {
        for profile in ["A", r"E:\Lab Profiles\A"] {
            let cli = Cli::try_parse_from([
                "gatekit",
                "run",
                "-p",
                profile,
                "--hidden",
                "--develop",
                "--mute",
                "--renderer",
                "vulkan",
            ])
            .unwrap();
            let Action::Run { options, mute, .. } = cli.command else {
                panic!()
            };
            assert_eq!(cli.profile.as_deref(), Some(profile));
            assert!(options.hidden && options.developer && mute);
            assert_eq!(options.renderer.as_deref(), Some("vulkan"));
            for action in ["status", "setup", "remove"] {
                Cli::try_parse_from(["gatekit", "profile", "firewall", profile, action]).unwrap();
            }
            let relink = ["gatekit", "profile", "relink", profile];
            assert!(Cli::try_parse_from(relink).is_err());
            Cli::try_parse_from(
                relink
                    .into_iter()
                    .chain(["--game", r"D:\Игры\Baldurs Gate 3"]),
            )
            .unwrap();
            for action in [
                "status",
                "lan-on",
                "lan-off",
                "internet-on",
                "internet-off",
                "repair",
                "disable",
            ] {
                Cli::try_parse_from(["gatekit", "network", action, "-p", profile]).unwrap();
            }
            assert!(Cli::try_parse_from(["gatekit", "network", "setup", "-p", profile]).is_err());
        }
    }

    #[test]
    fn frame_timing_requires_no_console_or_visibility_change() {
        let cli = Cli::try_parse_from([
            "gatekit",
            "run",
            "-p",
            "A",
            "--inactive",
            "--mute",
            "--frame-timing",
        ])
        .unwrap();
        let Action::Run { options, mute, .. } = cli.command else {
            panic!()
        };
        assert!(options.inactive && mute && options.frame_timing);
        assert!(!options.developer && !options.hidden);
    }

    #[test]
    fn profile_commands_reject_route_overrides() {
        for args in [
            &["profile", "create", "A", "--container"][..],
            &["profile", "create", "A", "--trust-local"],
            &["profile", "refresh", "A", "--trust-local"],
            &["run", "-p", "A", "--container"],
            &["run", "-p", "A", "--trust-local"],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("gatekit").chain(args.iter().copied()))
                    .is_err()
            );
        }
        Cli::try_parse_from(["gatekit", "game", "set", r"E:\Fixture"]).unwrap();
    }
}
