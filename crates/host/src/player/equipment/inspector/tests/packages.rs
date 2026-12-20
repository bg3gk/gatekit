//! Exercise two Rust guests against fixture exports without loading a native
//! library or attaching to the engine. Process exit releases the module pins.
use super::*;
use crate::player::{exchange, initialize, open_context, start, storage::Session};
use gatekit_game::packages::{self as library, Package};
use gatekit_sdk::{
    Api, Client,
    equipment::receipt::{self, Confirmation, Outcome},
    equipment::withdraw::{self, Acknowledgement, Withdrawal},
};
use std::{cell::Cell, process};

const TRANSFORM: &str = "example/transform";
const WORKER: &str = "GATEKIT_COMTRANSFORM_FIXTURE_PID";

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/fixtures/transform/service.rs"
));

thread_local! { static CLIENT:Cell<Option<Client>> = const {Cell::new(None)}; }

unsafe extern "C" fn provide(api: *const Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if ![
        gatekit_sdk::export_service!(visibility),
        gatekit_sdk::export_service!(receipt),
        gatekit_sdk::export_service!(withdraw),
        gatekit_sdk::export_service!(gatekit_sdk::ui::observe),
        gatekit_sdk::export_service!(transform),
    ]
    .into_iter()
    .all(|service| client.provide(service))
    {
        return 2;
    }
    CLIENT.set(Some(client));
    0
}

fn inputs() -> [transform::Input; 4] {
    [0, 1, 2, 3].map(|value| transform::Input { value })
}

fn check_batch(client: Client) {
    for _ in 0..10 {
        let output = client
            .transform::<_, transform::Output>(transform::SERVICE, &inputs())
            .unwrap();
        assert_eq!(
            output.iter().map(|row| row.value).collect::<Vec<_>>(),
            [0, 2, 4, 6]
        );
    }
}

fn exercise(root: &Path, variants: Option<&Path>) -> io::Result<()> {
    let mut packages = Vec::new();
    for child in fs::read_dir(root.join("library"))? {
        let child = child?;
        if child.file_name() != ".gatekit" {
            packages.push(library::verify(&child.path())?);
        }
    }
    assert_eq!(packages.len(), 3);
    let report = library::operations(&packages);
    assert!(report.blocked.is_empty(), "{:?}", report.blocked);
    let services = Arc::new(Services {
        routes: exchange::Routes::resolve(&report),
        equipment: Equipment::open(root)?,
        revision: AtomicU64::new(1),
        ..Services::default()
    });
    let package = |id: &str| packages.iter().find(|p| p.manifest.id == id).unwrap();
    let open = |package: &Package| open_context(package, root, services.clone(), 0);
    let provider = open(package(PROVIDER))?;
    let rule = open(package(RULE))?;
    let wasm = open(package(TRANSFORM))?;
    initialize(provider, provide)?;
    exchange::verify(provider)?;
    start(package(RULE), rule)?;
    start(package(TRANSFORM), wasm)?;
    let plugins = vec![provider, rule, wasm];
    assert!(services.endpoints.set(plugins.clone()).is_ok());
    let session = Session::new(plugins, 0);
    let client = CLIENT.get().unwrap();
    let row = Observation {
        world: 1,
        subject: 2,
        item: 3,
        model: 4,
        skeleton: 5,
        generation: 6,
        camera: 7,
        slot: 2,
        view: 0,
        drawn: 0,
        cinematic: 0,
        dialogue: 1,
        visible: 1,
        proposal: 2,
    };
    let resolve = |items: &[Observation]| {
        client
            .transform::<_, Resolution>(visibility::SERVICE, items)
            .unwrap()
    };
    let decision = resolve(&[
        row,
        Observation {
            dialogue: 0,
            camera: 8,
            ..row
        },
        Observation { slot: 1, ..row },
        Observation {
            drawn: 1,
            slot: 3,
            ..row
        },
    ]);
    assert_eq!(
        decision.iter().map(|v| v.choice).collect::<Vec<_>>(),
        [0, 2, 2, 0]
    );
    assert_eq!(decision[3].receipt, 0);
    let report = |receipt, applied, observed| {
        client
            .transform::<_, Confirmation>(
                receipt::SERVICE,
                &[Outcome {
                    receipt,
                    applied,
                    observed,
                }],
            )
            .unwrap()[0]
            .accepted
    };
    assert_eq!(report(decision[0].receipt, 0, 2), 1);
    assert_eq!(report(decision[0].receipt, 1, 1), 0);
    let initial = show(&services);
    assert_eq!(initial["inputs"]["sequence"], decision[0].receipt);
    assert_eq!(initial["decision"]["reason"], "Disagreement");
    assert!(initial["applied"].is_null());
    assert_eq!(initial["observed"], true);
    check_batch(client);
    let id = initial["id"].as_str().unwrap().to_owned();
    let preview = execute(
        &services,
        SESSION,
        Command::Preview {
            id: id.clone(),
            choice: RULE.into(),
        },
    )
    .unwrap();
    assert_eq!(preview["preview"]["value"]["Flag"], false);
    assert_eq!(client.revision(visibility::SERVICE), Some(1));
    execute(
        &services,
        SESSION,
        Command::Apply {
            id,
            choice: RULE.into(),
        },
    )
    .unwrap();
    assert_eq!(client.revision(visibility::SERVICE), Some(2));
    let changed = resolve(&[row])[0];
    assert_eq!(changed.choice, 1);
    assert_eq!(report(changed.receipt, 1, 1), 1);
    let saved = show(&services);
    assert_eq!(saved["decision"]["reason"], "Player");
    assert_eq!(saved["applied"], false);
    assert_eq!(saved["observed"], false);
    check_batch(client);
    let id = saved["id"].as_str().unwrap().to_owned();
    execute(&services, SESSION, Command::Reset { id }).unwrap();
    let pending = resolve(&[row])[0];
    assert_eq!(pending.choice, 0);
    let retire =
        |items: &[Withdrawal]| client.transform::<_, Acknowledgement>(withdraw::SERVICE, items);
    let removed = Withdrawal::from(&row);
    assert!(retire(&[removed, Withdrawal { slot: 4, ..removed }]).is_none());
    assert_eq!(show(&services)["inputs"]["sequence"], pending.receipt);
    assert_eq!(retire(&[removed]).unwrap()[0].accepted, 1);
    assert_eq!(report(pending.receipt, 0, 1), 0);
    let replacement = resolve(&[Observation {
        generation: 9,
        ..row
    }])[0];
    assert_eq!(retire(&[removed]).unwrap()[0].accepted, 1);
    assert_eq!(report(replacement.receipt, 1, 1), 1);
    resolve(&[Observation {
        drawn: 1,
        generation: 9,
        ..row
    }]);
    assert!(
        !services
            .equipment
            .recent
            .snapshot()
            .unwrap()
            .iter()
            .any(|r| r.inputs.sequence == replacement.receipt)
    );
    if let Some(variants) = variants {
        transform_recovery(variants, &session, wasm, client, || {
            let answer = resolve(&[Observation {
                subject: 42,
                proposal: 0,
                ..row
            }])[0];
            assert_eq!(answer.choice, 1);
            assert_eq!(report(answer.receipt, 1, 1), 1);
        })?;
    }
    // Simulate a faulty guest with the same import. Neither its first
    // proposal nor its forged receipt may suppress the provider's intent.
    let bad = std::env::var_os("GATEKIT_INVALID_RECEIPT").expect("Set GATEKIT_INVALID_RECEIPT");
    *rule.guest.lock().unwrap() = Some(crate::player::wasm::Guest::load(
        &fs::read(bad)?,
        &rule.contracts,
    )?);
    let before = client.revision(visibility::SERVICE).unwrap();
    let retained = resolve(&[Observation { slot: 1, ..row }, row]);
    assert_eq!(retained.len(), 2);
    for decision in retained {
        assert_eq!(decision.choice, 2);
        assert_eq!(report(decision.receipt, 2, 2), 1);
    }
    assert_eq!(client.revision(visibility::SERVICE), Some(before + 1));
    assert_eq!(resolve(&[row])[0].choice, 2);
    assert_eq!(client.revision(visibility::SERVICE), Some(before + 1));
    check_batch(client);
    session.shutdown();
    assert!(rule.guest.lock().unwrap().is_none());
    assert!(wasm.guest.lock().unwrap().is_none());
    assert!(
        client
            .transform::<_, Resolution>(visibility::SERVICE, &[row])
            .is_none()
    );
    provider_only(root, package(PROVIDER), row)
}

/// Use the real admission, publication and fit paths. A rejected import
/// keeps the original generation. A fault retires only the active handler.
fn transform_recovery(
    variants: &Path,
    session: &Session,
    guest: &crate::player::Context,
    client: Client,
    visibility: impl Fn(),
) -> io::Result<()> {
    let stage = |name: &str| session.stage(&variants.join(name), Some(TRANSFORM));
    let revision = || client.revision(transform::SERVICE).unwrap();
    let original = guest.revision();
    let before = (guest.generation(), revision());
    let changed = library::verify(&variants.join("changed-import/Reload").join(TRANSFORM))?;
    let [import] = changed.manifest.contracts.imports.as_slice() else {
        panic!("Expected the visibility operation");
    };
    assert_eq!(import.operation, visibility::OPERATION);
    assert!(!import.optional);
    assert!(stage("changed-import").is_err());
    assert_eq!((guest.generation(), revision()), before);
    assert_eq!(guest.revision(), original);
    check_batch(client);
    visibility();

    let batch = inputs();
    let request = |inputs: &[transform::Input]| {
        client
            .transform::<_, transform::Output>(transform::SERVICE, inputs)
            .unwrap()
    };
    // The control handler returns one zero per input.
    // Retiring a failed handler below leaves the route with no replies.
    let generation = guest.generation();
    let previous = revision();
    let control = session.reload(stage("control")?)?;
    assert_eq!(control, previous + 1);
    assert_eq!(guest.generation(), generation + 1);
    assert_ne!(guest.revision(), original);
    for _ in 0..10 {
        let values = request(&batch);
        assert_eq!(values.len(), batch.len());
        for value in values {
            assert_eq!(value.value, 0);
        }
    }
    assert_eq!(revision(), control);
    visibility();
    assert_eq!(session.reload(stage("base")?)?, control + 1);
    assert_eq!(guest.generation(), generation + 2);
    assert_eq!(guest.revision(), original);
    check_batch(client);
    visibility();
    for name in ["short-reply", "fault", "exhaust"] {
        let generation = guest.generation();
        let previous = revision();
        let committed = session.reload(stage(name)?)?;
        assert_eq!(committed, previous + 1);
        assert_eq!(guest.generation(), generation + 1);
        assert_ne!(guest.revision(), original);
        // The same module can process a valid prefix until the failure.
        assert_eq!(request(&batch[..2]).len(), 2);
        assert_eq!(revision(), committed);
        let stale = stage("base")?;
        assert!(request(&batch).is_empty(), "{name} leaked a partial batch");
        assert_eq!(revision(), committed + 1);
        assert!(request(&batch[..2]).is_empty());
        assert_eq!(revision(), committed + 1, "fault was replayed");
        assert!(session.reload(stale).is_err());
        assert_eq!(guest.generation(), generation + 1);
        visibility();
        assert_eq!(session.reload(stage("base")?)?, committed + 2);
        assert_eq!(guest.generation(), generation + 2);
        assert_eq!(guest.revision(), original);
        check_batch(client);
    }
    let log = fs::read_to_string(guest.home.join("plugin.log"))?;
    assert_eq!(
        log.matches("disabled after guest fault").count(),
        3,
        "{log}"
    );
    let bytes = batch.len() * transform::Output::SIZE;
    assert!(
        log.contains(&format!(
            "Expected {bytes} result bytes, received {}",
            bytes - 1
        )),
        "{log}"
    );
    Ok(())
}

fn provider_only(root: &Path, package: &Package, row: Observation) -> io::Result<()> {
    let report = library::operations(std::slice::from_ref(package));
    assert!(report.blocked.is_empty());
    let services = Arc::new(Services {
        routes: exchange::Routes::resolve(&report),
        revision: AtomicU64::new(1),
        ..Services::default()
    });
    let provider = open_context(package, root, services.clone(), 0)?;
    initialize(provider, provide)?;
    exchange::verify(provider)?;
    assert!(services.endpoints.set(vec![provider]).is_ok());
    let session = Session::new(vec![provider], 0);
    let client = CLIENT.get().unwrap();
    let resolve = || {
        client
            .transform::<_, Resolution>(visibility::SERVICE, &[row])
            .unwrap()[0]
    };
    let confirm = |receipt| {
        client
            .transform::<_, Confirmation>(
                receipt::SERVICE,
                &[Outcome {
                    receipt,
                    applied: 2,
                    observed: 2,
                }],
            )
            .unwrap()[0]
            .accepted
    };
    let own = resolve();
    assert_eq!(own.choice, 2);
    assert_eq!(confirm(own.receipt), 1);
    let pending = resolve();
    assert_eq!(
        client
            .transform::<_, Acknowledgement>(withdraw::SERVICE, &[Withdrawal::from(&row)])
            .unwrap()[0]
            .accepted,
        1
    );
    assert_eq!(confirm(pending.receipt), 0);
    assert!(services.equipment.recent.snapshot().unwrap().is_empty());
    session.shutdown();
    Ok(())
}

#[test]
#[ignore = "requires GATEKIT_PROVIDER_PACKAGE, GATEKIT_VISIBILITY_PACKAGE, GATEKIT_WASM_PACKAGE and GATEKIT_INVALID_RECEIPT"]
fn installed_visibility_and_fit() -> io::Result<()> {
    installed(None)
}

#[test]
#[ignore = "requires the three installed package inputs, GATEKIT_INVALID_RECEIPT and GATEKIT_TRANSFORM_VARIANTS"]
fn installed_transform_recovery() -> io::Result<()> {
    let variants =
        std::env::var_os("GATEKIT_TRANSFORM_VARIANTS").expect("Set GATEKIT_TRANSFORM_VARIANTS");
    installed(Some(Path::new(&variants)))
}

fn installed(variants: Option<&Path>) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let output = exe.parent().unwrap();
    let _held = gatekit_game::player::hold_route(output)?;
    let case = if variants.is_some() {
        "recovery"
    } else {
        "visibility"
    };
    let folder = |pid: u32| output.join(format!("{case}-{pid}"));
    if let Ok(pid) = std::env::var(WORKER) {
        let root = folder(pid.parse().map_err(io::Error::other)?);
        let _guard = gatekit_game::player::hold_route(&root)?;
        return exercise(&root, variants);
    }
    let sources = [
        "GATEKIT_PROVIDER_PACKAGE",
        "GATEKIT_VISIBILITY_PACKAGE",
        "GATEKIT_WASM_PACKAGE",
    ]
    .map(|key| std::env::var_os(key).unwrap_or_else(|| panic!("Set {key}")));
    let root = folder(process::id());
    fs::create_dir(&root)?;
    let mods = root.join("library");
    let mut packages = Vec::new();
    let outcome = (|| -> io::Result<_> {
        for (path, id) in sources.iter().zip([PROVIDER, RULE, TRANSFORM]) {
            let package = library::install(&mods, Path::new(path), false)?;
            packages.push(package);
            if packages.last().unwrap().manifest.id != id {
                return Err(io::Error::other("Unexpected fixture package"));
            }
        }
        process::Command::new(&exe)
            .args([
                "--ignored",
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(WORKER, process::id().to_string())
            .status()
    })();
    let completed = root.join("effect-rules.json").try_exists()?
        && Preferences::open(&root)?.entries().is_empty();
    // No native package was loaded. Only the fixture created these paths.
    for package in &packages {
        library::uninstall_reviewed(&mods, &package.manifest.id, Some(&package.sha256))?;
    }
    gatekit_game::validate_tree(&root, true)?;
    for name in [
        "example/dialogue-bow/plugin.log",
        "example/transform/plugin.log",
        "effect-rules.json",
        "effect-rules.lock",
        "library/.gatekit/receipts.json",
        "library/.gatekit/packages.lock",
    ] {
        let path = root.join(name);
        if path.try_exists()? {
            fs::remove_file(path)?;
        }
    }
    for id in [
        PROVIDER,
        RULE,
        TRANSFORM,
        "fixture",
        "example",
        "library/.gatekit",
        "library",
    ] {
        let path = root.join(id);
        if path.try_exists()? {
            fs::remove_dir(path)?;
        }
    }
    fs::remove_dir(&root)?;
    assert!(outcome?.success());
    assert!(
        completed,
        "Worker must persist and reset the profile choice"
    );
    Ok(())
}
