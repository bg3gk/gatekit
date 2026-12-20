//! One private launch path shared by the manager and command line.
use super::*;
use crate::{installation, launch, project, session_record::PlayerRun};
use serde_json::{Value, json};
use std::{os::windows::fs::OpenOptionsExt, process::Command};

/// Only the launching process owns the ephemeral plan and response. Keep
/// the route pins until these files have been retired, including on errors.
struct Pending<'a>(&'a Plan);

/// On an early return the renderer may still own the profile. Retirement
/// checks the live job and preserves the receipt if any writer remains.
struct ActiveRegistration(Option<crate::appcontainer::Registration>);
impl ActiveRegistration {
    fn finish(&mut self) -> io::Result<()> {
        if let Some(mut registration) = self.0.take() {
            registration.retire()?;
        }
        Ok(())
    }
}
impl Drop for ActiveRegistration {
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            eprintln!("Windows profile cleanup deferred: {error}");
        }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        for path in [self.0.report(), self.0.file()] {
            if let Err(e) = fs::remove_file(&path)
                && e.kind() != io::ErrorKind::NotFound
            {
                eprintln!("Cannot retire {}: {e}", path.display());
            }
        }
    }
}

fn private_view(ac: &crate::appcontainer::Container) -> io::Result<PathBuf> {
    let parent = ac.base().join("GameView");
    if !parent.try_exists()? {
        ac.create_directory(&parent, true)?;
    }
    if profile::resolve(&parent)? != parent {
        return Err(fail("Unexpected installation view path"));
    }
    Ok(parent.join("Workspace"))
}

fn provision(game: &Path, view: &Path) -> io::Result<()> {
    if !view.try_exists()? {
        installation::create_with_media(game, view)?;
    }
    if profile::resolve(view)? != view || installation::source(view)? != game {
        return Err(fail("Incorrect resource view owner"));
    }
    Ok(())
}

fn media_path(command: &mut Command, directory: &Path) -> io::Result<()> {
    let path = crate::profile_shot::drive_path(directory)?;
    let value = path
        .to_str()
        .ok_or_else(|| fail("Invalid media path"))?
        .replace('\\', "/");
    command.arg("-mediaPath").arg(format!("{value}/"));
    Ok(())
}

fn effects(active: &[packages::Package]) -> Vec<PathBuf> {
    active
        .iter()
        .filter_map(|p| p.manifest.resources.get("effects").map(|r| p.root.join(r)))
        .collect()
}

/// Project deployment uses the same resource selection and transaction as play.
pub fn deploy(root: &Path, project: &Path, vanilla: bool) -> io::Result<Value> {
    let mut access = profiles::Access::lock(root)?;
    let root = access.root.as_path();
    let game = profile::verify(root)?;
    let ac = crate::appcontainer::Container::reopen(root)?;
    let mods = directory(root, "GateKitMods")?;
    packages::recover(&mods)?;
    let state = directory(&root.join("GateKit"), "Player")?;
    let active = if vanilla {
        vec![]
    } else {
        packages::catalog(&mods, &state, BUILD)?.packages
    };
    let _pins = active
        .iter()
        .map(packages::pin)
        .collect::<io::Result<Vec<_>>>()?;
    let view = private_view(&ac)?;
    let resources = effects(&active);
    provision(&game, &view)?;
    access.provisioned(&view)?;
    if profile::verify(&view)? != game {
        return Err(fail("Container installation changed"));
    }
    project::sync_player(&view, &resources, None, &ac, Some(project), &active)?;
    installation::prepare_index(&view)?;
    crate::game_view::prepare(&game, &view)?;
    Ok(json!({"deployed":project,"root":access.root,"view":view}))
}

pub(crate) fn worker(
    root: &Path,
    request: &mut launch::Request,
    expected: launch::ProfileRevision,
) -> io::Result<()> {
    let path = root.to_str().ok_or_else(|| fail("Invalid profile path"))?;
    if profiles::open(path)? != root || env::var_os("GATEKIT_PROFILE").is_some() {
        return Err(fail("Expected a private profile"));
    }
    let mut access = expected.acquire(root)?;
    let _starting = profile::begin_launch(root)?;
    let game = profile::verify(root)?;
    let container = crate::appcontainer::Container::reopen(root)?;
    let mut opts = request.opts.clone();
    let renderer = match request.opts.backend() {
        "dx11" => "dx11",
        "vulkan" => "vulkan",
        _ => return Err(fail("Unsupported renderer")),
    };
    request.opts.arguments()?;
    let player = container.player();
    let slot = (opts.continue_game || opts.save.is_some())
        .then(|| crate::content::startup_slot(&player, opts.save.as_deref()))
        .transpose()?;
    let image = if renderer == "dx11" {
        "bg3_dx11.exe"
    } else {
        "bg3.exe"
    };
    let mods = directory(root, "GateKitMods")?;
    packages::recover(&mods)?;
    let state = directory(&root.join("GateKit"), "Player")?;
    let selection = if opts.vanilla {
        packages::Catalog::default()
    } else {
        packages::catalog(&mods, &state, BUILD)?
    };
    let active = selection.packages;
    let _pinned = active
        .iter()
        .map(packages::pin)
        .collect::<io::Result<Vec<_>>>()?;
    let resources = effects(&active);
    let bin = env::current_exe()?.with_file_name("Runtime");
    let runtime = bin.join(if opts.vanilla {
        "GateKitMedia.dll"
    } else {
        "GateKit.dll"
    });
    validate_writable_file(&runtime)?;
    let _runtime = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&runtime)?;
    if !opts.vanilla {
        verify_runtime(&runtime)?;
    }
    let view = private_view(&container)?;
    provision(&game, &view)?;
    access.provisioned(&view)?;
    request.check_cancelled()?;
    let projection = super::projection::project(&container, &runtime, &active)?;
    let binding = launch::bind_player_view(
        access,
        image,
        &resources,
        &projection.runtime,
        (&container, request.project.as_deref()),
        &active,
    )?;
    let exe = view.join("Game/bin").join(image);
    verify_renderer(&exe)?;
    if let Some(slot) = slot {
        opts.save = Some(slot.confirm(&player)?);
        opts.continue_game = false;
        request.opts.clone_from(&opts);
    }
    let session_state = directory(&view.join("GateKit"), "Player")?;
    let profile_id = inspector_profile_id(root)?;
    crate::inspector::retire(&session_state, &profile_id)?;
    crate::capture::bridge::retire(&session_state)?;
    let plan = prepare_for(
        exe.clone(),
        session_state,
        projection.mods.clone(),
        &active,
        Some(container.sid().to_owned()),
        crate::content::package_priority(&state)?,
        Startup {
            hidden: opts.hidden && !opts.inactive,
            inactive: opts.inactive,
            developer: opts.developer,
            frame_timing: opts.frame_timing,
            profile_id,
            skip_intro: !opts.intro,
            save: opts.save.clone(),
        },
    )?;
    let _pending = Pending(&plan);
    let _guard = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(plan.file())?;
    let port = super::port::assign(&container)?;
    launch::players::clear_mod_marker(&player)?;
    let args = crate::portable::player_arguments(&player, &opts.arguments()?)?.0;
    let mut command = Command::new(&exe);
    command
        .args(args)
        .env("GATEKIT_PROFILE", &view)
        .env("GATEKIT_PLAN", plan.file())
        .env("GATEKIT_SESSION", &plan.session)
        .env("SDL_DYNAMIC_API", &binding.runtime)
        .current_dir(view.join("Game/bin"));
    if !opts.vanilla {
        command.env(
            "GATEKIT_MODDED_ACHIEVEMENTS",
            if opts.achievements { "1" } else { "0" },
        );
    }
    if opts.hidden {
        command.env("SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN", "1");
    }
    media_path(&mut command, &view.join("Game/Data"))?;
    let manifest = (!opts.vanilla)
        .then(|| crate::capture::bridge::configure(&mut command, &plan, &projection.runtime))
        .transpose()?;
    let desktop = opts.inactive.then(|| container.desktop()).transpose()?;
    let mut registration = ActiveRegistration(Some(crate::appcontainer::Registration::acquire(
        container.name(),
        container.base(),
    )?));
    request.check_cancelled()?;
    let mut run = PlayerRun::start(
        &view,
        &exe,
        Some(&plan.session),
        desktop.as_ref(),
        Some(port.port),
        &opts,
    )?;
    run.describe(
        &opts.profile_name,
        opts.icon.as_deref(),
        json!(
            active
                .iter()
                .map(|p| json!({"id":p.manifest.id,"version":p.manifest.version}))
                .collect::<Vec<_>>()
        ),
        &command,
    );
    let mut child = run.spawned(container.spawn_on(
        &command,
        desktop.as_ref(),
        registration.0.as_ref().unwrap(),
    ))?;
    run.log.expect_player(
        plan.report(),
        &plan.session,
        &plan.selected,
        &plan.startup.profile_id,
        state.join("last-run.json"),
    );
    let observe = move || -> io::Result<()> {
        let watched = run.watch(&mut child, &opts, Some(request));
        if let Err(error) = watched {
            if let Some(status) = child.try_wait()? {
                run.finish(status)?;
            }
            return Err(error);
        }
        let exit = child.wait()?;
        run.finish(exit)?;
        if !exit.success() {
            return Err(fail(&format!("Renderer failed: {exit}")));
        }
        Ok(())
    };
    let outcome = if let Some(desk) = &desktop {
        desk.on_thread(observe)
    } else {
        observe()
    };
    drop(manifest);
    crate::capture::bridge::retire(&plan.state)?;
    registration.finish()?;
    outcome
}
