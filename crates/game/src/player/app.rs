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
        let catalog = self
            .0
            .startup
            .resources
            .catalog_digest
            .as_ref()
            .map(|_| self.0.catalog_file());
        for path in [self.0.report(), self.0.file()].into_iter().chain(catalog) {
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

/// Deployment and launch must make exactly the same runtime choice. Ordinary
/// PAKs are handled separately and never imply a request to start Host.
struct Runtime {
    state: PathBuf,
    path: PathBuf,
    active: Vec<packages::Package>,
}

fn select_runtime(
    root: &Path,
    vanilla: bool,
    build: impl Into<Option<u32>>,
) -> io::Result<Runtime> {
    let build = build.into();
    let mods = directory(root, "GateKitMods")?;
    packages::recover(&mods)?;
    let state = directory(&root.join("GateKit"), "Player")?;
    let (name, active) = if vanilla {
        ("GateKitMedia.dll", vec![])
    } else {
        let catalog = packages::catalog(&mods, &state, build)?;
        if build.is_none() {
            if !catalog.packages.is_empty() || catalog.disabled.iter().any(|p| p.selected) {
                return Err(fail(
                    "Enabled GateKit packages require a supported Host. Select Vanilla explicitly to launch without them.",
                ));
            }
            ("GateKitMedia.dll", vec![])
        } else {
            ("GateKit.dll", catalog.packages)
        }
    };
    let path = env::current_exe()?.with_file_name("Runtime").join(name);
    Ok(Runtime {
        state,
        path,
        active,
    })
}

#[test]
fn experimental_launch_respects_selection_after_folder_damage() -> io::Result<()> {
    use crate::packages::tests::{Fixture, data};

    let fixture = Fixture::new()?;
    let root = &fixture.0;
    let mods = root.join("GateKitMods");
    let state = root.join("GateKit/Player");
    fs::create_dir(&mods)?;
    fs::create_dir_all(&state)?;
    let folder = mods.join("Example");
    let id = "demo/example";
    data(&folder, id, "")?;
    packages::set_enabled(&mods, &state, id, true)?;
    let require_host = || {
        let Err(error) = select_runtime(root, false, None) else {
            panic!("Selected package silently omitted");
        };
        assert!(error.to_string().contains("require a supported Host"));
    };
    require_host();
    let enabled = select_runtime(root, false, BUILD)?;
    assert!(enabled.path.ends_with("GateKit.dll"));
    assert_eq!(enabled.active.len(), 1);
    assert_eq!(enabled.active[0].manifest.id, id);

    fs::remove_file(folder.join("data.txt"))?;
    require_host();
    let vanilla = select_runtime(root, true, None)?;
    assert!(vanilla.path.ends_with("GateKitMedia.dll"));
    assert!(vanilla.active.is_empty());

    data(&mods.join("Other"), "demo/other", "")?;
    fs::create_dir(mods.join("NoManifest"))?;
    require_host();
    packages::set_enabled(&mods, &state, "demo/other", true)?;
    let catalog = packages::catalog(&mods, &state, BUILD)?;
    assert_eq!(catalog.packages.len(), 1);
    assert_eq!(catalog.packages[0].manifest.id, "demo/other");
    assert!(
        catalog
            .disabled
            .iter()
            .any(|d| d.root == folder && d.selected)
    );
    require_host();
    packages::set_enabled(&mods, &state, "demo/other", false)?;
    packages::set_enabled(&mods, &state, id, false)?;
    assert!(
        select_runtime(root, false, None)?
            .path
            .ends_with("GateKitMedia.dll")
    );
    packages::set_enabled(&mods, &state, "demo/other", true)?;
    require_host();
    let other = select_runtime(root, false, BUILD)?;
    assert_eq!(other.active.len(), 1);
    assert_eq!(other.active[0].manifest.id, "demo/other");
    Ok(())
}

#[test]
fn vanilla_mounts_only_the_selected_ordinary_pak_even_with_an_installed_gkm() -> io::Result<()> {
    use crate::content::{
        self,
        tests::{fixture, native_packages, pack},
    };
    fixture(|parent, root, _| {
        let first = include_bytes!("../../fixtures/ModDev/Mods/GateKitModDev/meta.lsx");
        let second = include_bytes!("../../fixtures/Research/Mods/GateKitResearch/meta.lsx");
        let pak = parent.join("Ordinary.pak");
        fs::write(&pak, pack(&[("Mods/GateKitModDev/meta.lsx", first)]))?;
        content::install(root, &pak, &|_| Ok(()))?;
        content::toggle(root, &["Ordinary.pak".into()], true)?;
        let settings = parent.join("missing");
        let vanilla = || -> io::Result<String> {
            let chosen = select_runtime(root, true, BUILD)?;
            assert!(chosen.path.ends_with("GateKitMedia.dll"));
            assert!(chosen.active.is_empty());
            Ok(content::deployment(root, &settings, &[], &chosen.active)?
                .settings
                .unwrap())
        };
        let expected = vanilla()?;
        assert!(expected.contains("GateKitModDev"));
        let gkm = native_packages::create(parent, root, "second", second, true)?;
        assert_eq!(vanilla()?, expected);
        assert!(select_runtime(root, false, None).is_err());
        assert!(select_runtime(root, true, None)?.active.is_empty());
        let enabled = select_runtime(root, false, BUILD)?;
        assert!(enabled.path.ends_with("GateKit.dll"));
        assert_eq!(enabled.active.len(), 1);
        packages::set_enabled(
            &root.join("GateKitMods"),
            &enabled.state,
            &gkm.manifest.id,
            false,
        )?;
        assert_eq!(vanilla()?, expected);
        assert!(select_runtime(root, false, BUILD)?.active.is_empty());
        assert!(
            select_runtime(root, false, None)?
                .path
                .ends_with("GateKitMedia.dll")
        );
        Ok(())
    })
}

/// Project deployment uses the same resource selection and transaction as play.
pub fn deploy(root: &Path, project: &Path, vanilla: bool, renderer: &str) -> io::Result<Value> {
    let mut access = profiles::Access::lock(root)?;
    let root = access.root.as_path();
    let game = profile::verify(root)?;
    let build = installation::media_base(&game)?
        .build
        .ok_or_else(|| fail("Project deployment requires a supported BG3 build"))?;
    let ac = crate::appcontainer::Container::reopen(root)?;
    let Runtime {
        active,
        path: runtime,
        state,
    } = select_runtime(root, vanilla, build)?;
    let (_, stats, _pins) = if vanilla {
        crate::resources::vanilla(root)?
    } else {
        crate::resources::prepare(
            &access,
            &active,
            &state,
            profiles::renderer_target(renderer)?,
        )?
    };
    let view = private_view(&ac)?;
    let projection = super::projection::project(&ac, &runtime, &active)?;
    let resources = effects(&projection.active);
    provision(&game, &view)?;
    access.provisioned(&view)?;
    if profile::verify(&view)? != game {
        return Err(fail("Container installation changed"));
    }
    project::sync_player(
        &view,
        &resources,
        None,
        &ac,
        Some(project),
        &projection.active,
        stats,
    )?;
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
    let preference = expected.network;
    let mut access = expected.acquire(root)?;
    let _starting = profile::begin_launch(root)?;
    let game = profile::verify(root)?;
    let media = installation::media_base(&game)?;
    let build = media.build;
    if request.media_only_build != build.is_none() {
        return Err(fail(
            "Game build changed during launch. Refresh the profile.",
        ));
    }
    let container = crate::appcontainer::Container::reopen(root)?;
    let mut opts = request.opts.clone();
    let renderer = match request.opts.backend() {
        "dx11" => "dx11",
        "vulkan" => "vulkan",
        _ => return Err(fail("Unsupported renderer")),
    };
    request.opts.arguments()?;
    if build.is_none() {
        if opts.developer || opts.frame_timing || request.project.is_some() {
            return Err(fail(
                "Developer mode, presentation markers and projects require a supported Host",
            ));
        }
        if opts.save.is_some() || opts.continue_game {
            return Err(fail(
                "Direct save loading requires a supported BG3 renderer. Start at the menu.",
            ));
        }
        if (opts.hidden || opts.inactive) && media.bin["SDL2.dll"] != SDL_HASH {
            return Err(fail("Concealment requires a verified SDL library"));
        }
        opts.intro = true;
    }
    let player = container.player();
    let slot = (opts.continue_game || opts.save.is_some())
        .then(|| crate::content::startup_slot(&player, opts.save.as_deref()))
        .transpose()?;
    let image = if renderer == "dx11" {
        "bg3_dx11.exe"
    } else {
        "bg3.exe"
    };
    let Runtime {
        active,
        path: runtime,
        state,
    } = select_runtime(root, opts.vanilla, build)?;
    if build.is_none() {
        opts.vanilla = true;
        request.opts.clone_from(&opts);
    }
    let (mut prepared, stats, _pinned) = if opts.vanilla {
        crate::resources::vanilla(root)?
    } else {
        crate::resources::prepare(
            &access,
            &active,
            &state,
            gatekit_session::renderer_digest(Path::new(image))?,
        )?
    };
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
    let resources = effects(&projection.active);
    let binding = launch::bind_player_view(
        access,
        image,
        &resources,
        &projection.runtime,
        (&container, request.project.as_deref()),
        &projection.active,
        stats,
    )?;
    let mut module_pins = Vec::new();
    if !opts.vanilla {
        let physical = crate::content::physical_queue(root, &active, false)?;
        prepared.modules = crate::content::modules::sources(
            &player.join("Mods"),
            &active,
            &physical,
            &mut module_pins,
        )?;
        prepared.physical = Some(physical);
    }
    let exe = view.join("Game/bin").join(image);
    let staged = installation::Base::read(&view.join("Game"))?;
    if staged.bin != media.bin || staged.build != build {
        return Err(fail(
            "The private renderer does not match the selected installation",
        ));
    }
    if let Some(slot) = slot {
        opts.save = Some(slot.confirm(&player, &active)?);
        opts.continue_game = false;
        request.opts.clone_from(&opts);
    }
    let session_state = directory(&view.join("GateKit"), "Player")?;
    let catalog = if prepared.catalog.is_empty() {
        None
    } else {
        use sha2::{Digest, Sha256};
        let bytes = gatekit_packages::cbor::encode(&std::mem::take(&mut prepared.catalog))?;
        if bytes.len() > 128 << 20 {
            return Err(fail("Native resource index exceeds 128 MiB"));
        }
        prepared.catalog_digest = Some(format!("{:x}", Sha256::digest(&bytes)));
        Some(bytes)
    };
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
            resources: prepared,
            hidden: opts.hidden && !opts.inactive,
            inactive: opts.inactive,
            developer: opts.developer,
            frame_timing: opts.frame_timing,
            profile_id,
            skip_intro: !opts.intro,
            save: opts.save.clone(),
        },
    )?;
    let _catalog = if let Some(bytes) = catalog {
        use std::io::Write;
        let file = plan.catalog_file();
        packages::write_new(&file, |f| f.write_all(&bytes))?;
        Some(gatekit_session::packages::source::regular(&file)?)
    } else {
        None
    };
    let _pending = Pending(&plan);
    let _catalog_pin = _catalog;
    let _guard = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(plan.file())?;
    let (network, diagnostic) = crate::firewall::launch_network(root, preference);
    let port = super::port::assign(&container, network.lan)?;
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
        json!({"lan":network.lan,"internet":network.internet,"diagnostic":diagnostic}),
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
        network,
    ))?;
    run.log.expect_player(
        plan.report(),
        (build, staged.bin[image].clone()),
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
