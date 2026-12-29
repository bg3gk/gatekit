//! Exercise native package registration without a game session.
mod fields;
use super::*;
use crate::player::{
    Services, initialize, open_context, start,
    storage::{Role, Sections, Session},
};
use gatekit_game::{digest, packages as library};
use std::{
    cell::Cell,
    env, fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{self, Command},
};

fn fixture(label: &str) -> io::Result<PathBuf> {
    let path = env::current_exe()?
        .parent()
        .unwrap()
        .canonicalize()?
        .join(format!("bindings-{label}-{}", process::id()));
    fs::create_dir(&path)?;
    Ok(path)
}

fn cleanup(root: &Path) -> io::Result<()> {
    assert_eq!(root.canonicalize()?, root);
    assert_eq!(
        root.parent().unwrap(),
        env::current_exe()?.parent().unwrap().canonicalize()?
    );
    gatekit_game::validate_tree(root, true)?;
    fs::remove_dir_all(root)
}

unsafe extern "C" fn attempt_registration(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { sdk::Client::new(api) }) else {
        return 1;
    };
    if client.replace_bindings(0, &[]).is_none()
        && !client.notify(1, 1, 1, 1)
        && client.field_storage("example.test", 1, 0).is_none()
        && client.enter_binding(1, 1, 1, 1).is_none()
    {
        2
    } else {
        0
    }
}

#[test]
fn only_a_declared_client_provider_for_this_build_can_register() -> io::Result<()> {
    let root = fixture("role")?;
    let source = crate::player::samples::examples().join("data");
    let mut pkg = library::verify(&source.canonicalize()?)?;
    let services = Arc::new(Services::fixture());
    let open = |pkg: &library::Package| open_context(pkg, &root, services.clone(), sdk::CAN_WORLD);
    let ctx = open(&pkg)?;
    assert_eq!(
        initialize(ctx, attempt_registration)
            .unwrap_err()
            .to_string(),
        "Plugin rejected activation (2)"
    );
    assert!(!ctx.active.load(Ordering::Acquire));
    assert!(
        services
            .bindings
            .lock()?
            .as_ref()
            .unwrap()
            .members
            .is_empty()
    );
    // The Host must independently reject an unsupported preflight decision.
    pkg.manifest.engine_provider = true;
    pkg.manifest.builds = vec![gatekit_session::BUILD];
    pkg.manifest.side = "server".into();
    assert_eq!(
        open(&pkg).err().unwrap().to_string(),
        "Game host role is unconfirmed"
    );
    pkg.manifest.side = "client".into();
    pkg.manifest.builds = vec![gatekit_session::BUILD - 1];
    assert_eq!(
        open(&pkg).err().unwrap().to_string(),
        "Package does not support this game build"
    );
    pkg.manifest.engine_provider = false;
    assert_eq!(
        open(&pkg).err().unwrap().to_string(),
        "Package does not support this game build"
    );
    cleanup(&root)
}

#[test]
fn a_full_observation_queue_never_delivers_a_partial_batch() -> io::Result<()> {
    thread_local! { static LAST: Cell<[u64;3]> = const { Cell::new([0;3]) }; }
    unsafe extern "C" fn adapter(_: u64, _: u64, _: u32) -> i32 {
        abi::OK
    }
    unsafe extern "C" fn receive(event: *const Observation) {
        let event = unsafe { &*event };
        let mut last = LAST.get();
        last[event.key as usize - 1] = event.epoch;
        LAST.set(last);
    }
    let hub = Hub::new([1; 32]);
    for (index, name) in ["example/first", "example/second", "example/third"]
        .into_iter()
        .enumerate()
    {
        let claim =
            abi::Binding::module(index as u64 + 1, "tick", hub.image, 8, 8, "tick", adapter)
                .observe(receive);
        hub.register(name, &[claim])?;
    }
    let complete = (QUEUE_LIMIT / 3) as u64;
    hub.transition(|runtime| {
        for epoch in 1..=complete {
            assert_eq!(runtime.notify("example/first", 1, 1, 1, epoch), Some(()));
        }
        assert_eq!(runtime.notify("example/first", 1, 1, 1, complete + 1), None);
        assert_eq!(runtime.queue.len(), complete as usize * 3);
        Ok(())
    })?;
    hub.drain();
    assert_eq!(LAST.get(), [complete; 3]);
    hub.close()
}

const EXAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../sdk/examples/binding-check"
);

fn install(base: &Path, mode: &str, dll: &Path, hash: &str) -> io::Result<library::Package> {
    let mut manifest =
        gatekit_game::project::Project::read(&Path::new(EXAMPLE).join("gatekit.toml"))?
            .package
            .unwrap();
    manifest.id = format!("example/{mode}");
    manifest.engine_provider = mode != "ordinary";
    let name = sdk::package_name(&manifest.id).unwrap();
    let folder = base.join(&name);
    let zip = base.join(format!("{name}-{}.gkm", manifest.version));
    let entry = format!("{name}.dll");
    manifest.entry = Some(entry.clone());
    fs::create_dir(&folder)?;
    fs::write(
        folder.join("manifest.toml"),
        toml::to_string(&manifest).map_err(io::Error::other)?,
    )?;
    let mode_path = folder.join(&manifest.resources["mode"]);
    if mode == "source" {
        fs::copy(Path::new(EXAMPLE).join("package/mode.txt"), mode_path)?;
    } else {
        fs::write(mode_path, mode)?;
    }
    fs::copy(dll, folder.join(&entry))?;
    let packed = gatekit_session::packages::pack(&folder, &zip)?;
    assert!(packed.warnings.is_empty(), "{:?}", packed.warnings);
    let pkg = library::install_reviewed(
        &base.join("GateKitMods"),
        &zip,
        false,
        Some(&packed.sha256),
        None,
    )?;
    assert_eq!(library::verify(&pkg.root)?.sha256, packed.sha256);
    assert_eq!(digest(&pkg.root.join(entry))?, hash);
    Ok(pkg)
}

fn log(ctx: &Context) -> io::Result<String> {
    match fs::read_to_string(ctx.home.join("plugin.log")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

fn exercise(base: &Path, case: &str) -> io::Result<()> {
    let dll =
        PathBuf::from(env::var_os("GATEKIT_BINDING_DLL").expect("Build the binding-check DLL"));
    let hash = env::var("GATEKIT_BINDING_SHA256")
        .expect("Supply its SHA-256")
        .to_ascii_lowercase();
    assert!(dll.is_absolute());
    assert_eq!(digest(&dll)?, hash);
    let (first, second, alias, key_a, key_b) = if case == "reverse" {
        ("observer", "source", "mirror", 22, 11)
    } else {
        ("source", "observer", "pulse", 11, 22)
    };
    let modes = [
        first,
        second,
        "overlap",
        "exclusive",
        "representation",
        "image",
        "ordinary",
        "reject",
        "rollback",
        "neighbor",
    ];
    let packages = modes
        .iter()
        .map(|mode| install(base, mode, &dll, &hash))
        .collect::<io::Result<Vec<_>>>()?;
    // Manifest compatibility cannot establish ownership of dynamic ranges.
    assert!(library::operations(&packages).blocked.is_empty());
    let services = Arc::new(Services {
        bindings: Arc::new(Hub::new([0x42; 32])),
        ..Services::fixture()
    });
    let home = base.join("State");
    fs::create_dir(&home)?;
    let mut active = vec![];
    for (mode, pkg) in modes.into_iter().zip(&packages) {
        let ctx = open_context(pkg, &home, services.clone(), sdk::CAN_WORLD)?;
        let result = start(pkg, ctx);
        let overlap = |claim: &str, offset: u32| {
            format!(
                "example/{mode} ({claim}, offset {offset:#x}, length 8) overlaps example/{first} ({alias}, offset 0x0, length 8)"
            )
        };
        let expected = match mode {
            "overlap" => overlap("shifted", 4),
            "exclusive" => overlap("writer", 0),
            "representation" => overlap("vector", 0),
            "image" => "Binding does not match this game image".into(),
            "ordinary" => "Plugin rejected activation (3)".into(),
            "reject" => "Plugin rejected activation (5)".into(),
            "rollback" => "example/rollback binding 89 declined a change".into(),
            _ => {
                result?;
                active.push(ctx);
                continue;
            }
        };
        assert_eq!(result.unwrap_err().to_string(), expected);
        assert!(!ctx.active.load(Ordering::Acquire));
        assert_eq!(
            log(ctx)?,
            match mode {
                "rollback" => "attached\ndetached\nverified gone\nshutdown\n",
                "reject" | "ordinary" => "",
                _ => "shutdown\n",
            }
        );
        let slot = services.bindings.lock()?;
        let runtime = slot.as_ref().unwrap();
        assert_eq!(runtime.members.len(), 2);
        assert_eq!(runtime.registry.bindings().count(), 1);
        assert_eq!(runtime.registry.bindings().next().unwrap().1.len(), 2);
        assert!(runtime.queue.is_empty());
        assert!(runtime.registry.restart_required().is_none());
    }
    let [a, b, c] = *active.as_slice() else {
        panic!("Unexpected active provider set")
    };
    if case == "abort" {
        let mut startup = Startup::new(services.bindings.clone());
        startup.plugins = active;
        drop(startup);
        assert_eq!(log(a)?, "attached\ndetached\nverified gone\nshutdown\n");
        assert_eq!(log(b)?, "shutdown\n");
        assert_eq!(log(c)?, log(a)?);
        assert!(
            [a, b, c]
                .iter()
                .all(|ctx| !ctx.active.load(Ordering::Acquire))
        );
        return Ok(());
    }
    services.endpoints.set(active.clone()).ok().unwrap();
    let session = Session::new(active, sdk::CAN_WORLD);
    let hub = &services.bindings;
    session.ready();
    assert_eq!(log(a)?, "attached\npublished 1 true\n");
    assert_eq!(log(b)?, "published 1 false\n");
    hub.drain();
    assert_eq!(
        log(a)?,
        format!("attached\npublished 1 true\nreceived 1 on {key_a}\n")
    );
    assert_eq!(
        log(b)?,
        format!("published 1 false\nreceived 1 on {key_b}\n")
    );
    session.enter(1, Role::Host, None, Sections::new())?;
    hub.drain();
    assert_eq!(hub.lock()?.as_ref().unwrap().registry.bindings().count(), 1);
    hub.close()?;
    session.shutdown();
    let retired = "detached\nverified gone\nretired Some(2)\npublished 2 false\nshutdown\n";
    assert_eq!(
        log(a)?,
        format!("attached\npublished 1 true\nreceived 1 on {key_a}\n{retired}")
    );
    assert_eq!(
        log(b)?,
        format!(
            "published 1 false\nreceived 1 on {key_b}\nattached\npublished 2 true\nreceived 2 on {key_b}\ndetached\nverified gone\nshutdown\n"
        )
    );
    assert_eq!(
        log(c)?,
        format!("attached\npublished 1 true\nreceived 1 on 33\n{retired}")
    );
    Ok(())
}

#[test]
#[ignore = "requires the separately built binding-check DLL and its SHA-256"]
fn native_packages() -> io::Result<()> {
    isolated(
        "player::bindings::packages::native_packages",
        &["forward", "reverse", "abort"],
        exercise,
    )
}

fn isolated(
    test: &str,
    cases: &[&str],
    run: impl Fn(&Path, &str) -> io::Result<()>,
) -> io::Result<()> {
    // Host keeps native modules and verified files pinned until process exit.
    // Give each activation order a fresh process. Clean up only after it exits.
    const CHILD: &str = "GATEKIT_BINDING_ORDER";
    if let Ok(order) = env::var(CHILD) {
        let root = env::current_dir()?.canonicalize()?;
        assert_eq!(
            root.parent().unwrap(),
            env::current_exe()?.parent().unwrap().canonicalize()?
        );
        assert!(cases.contains(&order.as_str()));
        let base = root.join(&order);
        fs::create_dir(&base)?;
        run(&base, &order)?;
        return fs::write(base.join("complete"), order);
    }
    for &order in cases {
        let root = fixture(order)?;
        let status = Command::new(env::current_exe()?)
            .current_dir(&root)
            .creation_flags(0x08000000)
            .env(CHILD, order)
            .args(["--include-ignored", "--exact", test, "--nocapture"])
            .status()?;
        let marker = fs::read_to_string(root.join(order).join("complete"));
        cleanup(&root)?;
        assert!(status.success(), "Provider fixture failed in {order} order");
        assert_eq!(marker?, order);
    }
    Ok(())
}
