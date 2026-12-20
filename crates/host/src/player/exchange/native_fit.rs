//! Direct fit delivery through the SDK, independent of an inspector connection.
use super::{Context, Delivery, Key, Responder, Routes, dispatch, fit, sdk};
use crate::player::{Services, initialize, reload::Release, storage::Storage};
use gatekit_session::packages::{self, contracts::Import};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    env, fs, io,
    path::Path,
    sync::{Arc, Mutex, atomic::AtomicU64},
};

sdk::service! {
    mod native_mount {
        operation: "gatekit/palette/mount.adjust", generation: 1,
        side: "client", phase: "fit", description: "Propose a local Z offset in metres.",
        request Mount { slot: u32 },
        response Offset { z: f32 }
    }
}
use native_mount::{Mount, Offset, SERVICE};

thread_local! {
    static PROVIDER: Cell<Option<sdk::Client>> = const { Cell::new(None) };
}

unsafe extern "C" fn provide(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { sdk::Client::new(api) }) else {
        return 1;
    };
    PROVIDER.set(Some(client));
    i32::from(!client.provide(sdk::export_service!(native_mount)))
}

fn adjust(mount: Mount) -> Offset {
    Offset {
        z: if mount.slot == 1 { 0.04 } else { 0. },
    }
}

fn reject_second(mount: Mount) -> Offset {
    // The SDK has already encoded one reply when the second record fails.
    Offset {
        z: if mount.slot == 1 { f32::NAN } else { 0.01 },
    }
}

fn reenter(mount: Mount) -> Offset {
    // Take the client once so a regression reports a failure without recursion.
    if let Some(client) = PROVIDER.take()
        && client.transform::<_, Offset>(SERVICE, &[mount]).is_some()
    {
        return Offset { z: -1. };
    }
    adjust(mount)
}

#[test]
fn native_fit_requires_opt_in_and_attributes_only_complete_replies() -> io::Result<()> {
    let home = env::current_exe()?.with_file_name(format!(
        "native-fit-{}",
        gatekit_session::publication::unique()?
    ));
    fs::create_dir(&home)?;
    let held = gatekit_session::hold_route(&home)?;
    let import = Import {
        operation: SERVICE.operation.into(),
        generation: SERVICE.generation,
        feature: "Mount".into(),
        optional: false,
        source: None,
    };
    let key = Key {
        op: import.contract(),
        phase: SERVICE.phase.into(),
        request: Mount::SIZE,
        response: Offset::SIZE,
    };
    let examples = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../sdk/examples")
        .canonicalize()?;
    // Pin real resources for each context. The operation and callback are
    // supplied by this test directly, without installing or loading a DLL.
    let mut provider = packages::verify(&examples.join("data"))?;
    let mut listener = packages::verify(&examples.join("resources"))?;
    let sources = [packages::pin(&provider)?, packages::pin(&listener)?];
    provider.manifest.contracts.exports.push(key.op.clone());
    listener.manifest.contracts.imports.push(import);
    let packages = [provider, listener];
    let report = packages::operations(&packages);
    assert!(report.blocked.is_empty(), "{report:?}");
    let revision = (1_u64 << 53) + 1;
    let services = Arc::new(Services {
        routes: Routes::resolve(&report),
        revision: AtomicU64::new(revision),
        ..Services::default()
    });
    let mut sources = sources.into_iter();
    let [provider, listener] = packages.each_ref().map(|package| {
        let id = &package.manifest.id;
        let ctx: &'static Context = Box::leak(Box::new(Context {
            release: Release::new(package),
            bindings: None,
            id: id.clone(),
            contracts: package.manifest.contracts.clone(),
            rules: Vec::new(),
            registered: Mutex::default(),
            capabilities: 0,
            root: package.root.clone(),
            storage: Mutex::new(Storage::new(&home, id, package.manifest.schema)),
            home: home.clone(),
            services: services.clone(),
            events: Mutex::default(),
            guest: Mutex::default(),
            active: true.into(),
            files: Mutex::new(sources.next().unwrap()),
        }));
        ctx
    });
    let endpoints = [provider, listener];
    assert!(services.endpoints.set(endpoints.to_vec()).is_ok());
    initialize(provider, provide)?;
    let client = PROVIDER.take().unwrap();
    let request = [Mount { slot: 0 }, Mount { slot: 1 }];
    let transform = || client.transform::<_, Offset>(SERVICE, &request);
    let installed = sdk::replaceable_handler!(native_mount, adjust);
    let register = |direct, handler: sdk::exchange::Handler| {
        listener.registered.lock().unwrap().handlers.insert(
            key.op.clone(),
            Responder {
                contract: key.clone(),
                installed: handler,
                active: Arc::new(handler),
                direct,
            },
        );
    };
    register(false, sdk::handler!(native_mount, adjust));
    assert!(super::verify(listener).is_err());
    assert!(transform().unwrap().is_empty());
    register(true, installed);
    assert_eq!(transform().unwrap(), request.map(adjust));

    let mut input = [0; 2 * Mount::SIZE];
    for (mount, bytes) in request
        .iter()
        .zip(input.as_chunks_mut::<{ Mount::SIZE }>().0)
    {
        mount.encode(bytes).unwrap();
    }
    let observe = || {
        let _generation = services.code.try_read().unwrap();
        let mut handlers = fit::Handlers::new(revision);
        let output = dispatch(
            provider,
            &endpoints,
            &key,
            &input,
            Delivery::Fit(Some(&mut handlers)),
        )?;
        let current = client.revision(SERVICE).unwrap();
        handlers.finish(
            current,
            &provider.id,
            provider.generation(),
            key.clone(),
            &input,
            output,
        )
    };
    let details = observe().unwrap().details();
    assert_eq!(details["revision"], revision);
    assert_eq!(details["records"], 2);
    assert_eq!(details["omitted"], 0);
    let [reply] = details["replies"].as_array().unwrap().as_slice() else {
        panic!("Expected one contributor for the complete batch");
    };
    assert_eq!(reply["package"], listener.id);
    assert_eq!(reply["generation"], listener.generation());
    let bytes = [0_f32.to_le_bytes(), 0.04_f32.to_le_bytes()].concat();
    assert_eq!(
        reply["response_sha256"],
        format!("{:x}", Sha256::digest(bytes))
    );

    let replace = |handler| {
        listener
            .registered
            .lock()
            .unwrap()
            .replace(&key.op, handler)
    };
    replace(Some(sdk::handler!(native_mount, reject_second)))?;
    assert!(transform().unwrap().is_empty());
    assert!(observe().is_none());
    replace(Some(sdk::handler!(native_mount, reenter)))?;
    PROVIDER.set(Some(client));
    assert_eq!(transform().unwrap(), request.map(adjust));
    assert!(PROVIDER.take().is_none());
    replace(None)?;
    assert_eq!(observe().unwrap().details(), details);
    gatekit_session::validate_tree(&home, true)?;
    let log = home.join("plugin.log");
    if log.try_exists()? {
        fs::remove_file(log)?;
    }
    drop(held);
    fs::remove_dir(home)
}
