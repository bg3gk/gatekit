use super::*;
use crate::player::{Services, initialize, open_context, reload, samples};
use gatekit_packages::{
    resources::{Action, Key, Operation, Schema},
    storage::{self, Activation},
};
use gatekit_session::packages;
use serde_json::json;
use std::{fs, path::PathBuf};

const SCHEMA: &str = "gatekit/palette/item";

#[derive(Default)]
struct Probe {
    clients: [Option<sdk::Client>; 2],
    refuse: Option<u64>,
    skip_read: bool,
    invalid_ack: bool,
    events: Vec<(usize, u64, u64, Vec<u8>)>,
}
thread_local! {
    static PROBE: RefCell<Probe> = RefCell::default();
}

unsafe extern "C" fn init<const I: usize>(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { sdk::Client::new(api) }) else {
        return 1;
    };
    PROBE.with_borrow_mut(|p| p.clients[I] = Some(client));
    i32::from(!client.subscribe(sdk::RESOURCES_CHANGED, receive::<I>))
}

unsafe extern "C" fn receive<const I: usize>(event: *const sdk::Event) {
    let event = unsafe { &*event };
    PROBE.with_borrow_mut(|p| {
        let Some(client) = p.clients[I] else { return };
        let bytes = if p.skip_read {
            vec![]
        } else {
            client.resolved(SCHEMA).unwrap_or_default()
        };
        p.events.push((I, event.generation, event.value, bytes));
        let stale = sdk::Event {
            generation: event.generation - 1,
            ..*event
        };
        let wrong = sdk::Event {
            value: if event.value == 1 { 2 } else { 1 },
            ..*event
        };
        p.invalid_ack |= client.acknowledge_resources(&stale)
            || client.acknowledge_resources(&wrong)
            || p.clients[1 - I].is_some_and(|other| other.acknowledge_resources(event));
        if I == 1 && p.refuse == Some(event.value) {
            return;
        }
        p.invalid_ack |=
            client.acknowledge_resources(event) != (event.value != sdk::RESOURCE_ABORT);
        p.invalid_ack |= client.acknowledge_resources(event);
    });
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        gatekit_session::validate_tree(&self.0, true).unwrap();
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn stage(root: &Path, pkg: &Package, schema: &Schema, value: u32) -> io::Result<Index> {
    let path = root.join("Reload").join(&pkg.manifest.id);
    fs::create_dir_all(&path)?;
    let mut index = packages::index(pkg)?;
    for name in index
        .files
        .iter()
        .map(|file| file.member.as_str())
        .chain(["manifest.toml"])
    {
        let file = path.join(name);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::copy(pkg.root.join(name), file)?;
    }
    if pkg.manifest.id == "gatekit/palette" {
        index.schemas.push(schema.clone());
    } else {
        index.requires.insert(SCHEMA.into(), schema.digest()?);
    }
    index.operations.push(Operation {
        record: Key {
            schema: SCHEMA.into(),
            id: pkg.manifest.id.clone(),
        },
        native: None,
        ordinal: 0,
        path: vec![],
        original: None,
        action: Action::Create {
            value: json!({"score":value}),
        },
    });
    let index = {
        let mut source = Source::folder(&path)?;
        packages::build_index(&pkg.manifest, &source.inventory()?.files, index, |name| {
            source.size(name)
        })?
    };
    fs::write(path.join("index.cbor"), index.encode()?)?;
    Ok(index)
}

#[test]
fn group_uses_verified_snapshots_and_requires_matching_receipts() -> io::Result<()> {
    let home = Scratch(
        std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("resources-{}", gatekit_game::profile::unique()?)),
    );
    fs::create_dir(&home.0)?;
    PROBE.replace(Probe::default());
    let services = Arc::new(Services::default());
    let schema = toml::from_str::<Schema>(
        r#"
        id = "gatekit/palette/item"
        directory = "Items"
        [[fields]]
        path = ["score"]
        kind = "integer"
    "#,
    )
    .unwrap();
    let mut plugins = vec![];
    let mut indexes = vec![];
    let mut packages = vec![];
    let mut sources = vec![];
    for (name, entry) in [
        ("data", init::<0> as sdk::Init),
        ("resources", init::<1> as sdk::Init),
    ] {
        let pkg = packages::verify(&samples::examples().join(name))?;
        let ctx = open_context(&pkg, &home.0, services.clone(), 0)?;
        initialize(ctx, entry)?;
        plugins.push(ctx);
        indexes.push(stage(&home.0, &pkg, &schema, 1)?);
        packages.push(storage::Package {
            id: ctx.id.clone(),
            activation: Activation::Active,
            version: pkg.manifest.version.clone(),
            variant: "default".into(),
            sha256: pkg.sha256.clone(),
            options: Default::default(),
            schemas: Default::default(),
        });
        sources.push(pkg);
    }
    let snapshot = Snapshot {
        build: "1".into(),
        renderer: "dx11".into(),
        image_sha256: "a".repeat(64),
        modules: None,
        packages: Some(packages),
        decisions: vec![],
        outcomes: vec![],
        physical: None,
        reloads: Default::default(),
    };
    let resolved = resolve(&indexes, &[])?;
    services
        .records
        .activate(indexes, resolved, snapshot.clone(), true)?;
    let original = Arc::downgrade(&services.records.current()?);
    for source in &sources {
        stage(&home.0, source, &schema, 2)?;
    }
    let read = || reload::read(&plugins, 7, &home.0, None);
    let apply = |stage| reload::apply(&plugins, 7, stage);
    assert!(reload::apply(&plugins, 8, read()?).is_err());
    PROBE.with_borrow_mut(|p| p.refuse = Some(sdk::RESOURCE_PREPARE));
    assert!(apply(read()?).is_err());
    PROBE.with_borrow_mut(|p| {
        assert_eq!(
            p.events
                .iter()
                .map(|(i, _, phase, _)| (*i, *phase))
                .collect::<Vec<_>>(),
            [(0, 1), (1, 1), (1, 3), (0, 3)]
        );
        assert_ne!(p.events[0].3, p.events[3].3);
        p.refuse = None;
        p.skip_read = true;
    });
    assert!(apply(read()?).is_err());
    assert_eq!(services.records.snapshot()?, snapshot);
    assert!(plugins.iter().all(|ctx| ctx.generation() == 1));
    PROBE.with_borrow_mut(|p| p.skip_read = false);
    let stale = read()?;
    let group = read()?;
    let corrupt = home.0.join("Reload/gatekit/arcana/index.cbor");
    fs::write(&corrupt, b"incomplete")?;
    assert!(read().is_err());
    assert_eq!(apply(group)?, 1);
    assert!(apply(stale).is_err());
    assert!(original.upgrade().is_none());
    assert!(plugins.iter().all(|ctx| ctx.generation() == 2));
    let after = services.records.snapshot()?;
    assert_eq!(after.reloads[&schema.id], Adoption::Acknowledged);
    for (ctx, package) in plugins.iter().zip(after.packages.unwrap()) {
        assert_eq!(ctx.revision().sha256, package.sha256);
    }
    PROBE.with_borrow(|p| {
        let (_, generation, _, bytes) = p.events.last().unwrap();
        assert_eq!(
            bytes,
            br#"{"gatekit/arcana":{"score":2},"gatekit/palette":{"score":2}}"#
        );
        assert!(!p.invalid_ack);
        let late = sdk::Event {
            size: size_of::<sdk::Event>() as u32,
            kind: sdk::RESOURCES_CHANGED,
            generation: *generation,
            value: sdk::RESOURCE_COMMIT,
        };
        assert!(!p.clients[0].unwrap().acknowledge_resources(&late));
    });
    for source in &sources {
        stage(&home.0, source, &schema, 3)?;
    }
    PROBE.with_borrow_mut(|p| p.refuse = Some(sdk::RESOURCE_COMMIT));
    assert!(
        apply(read()?)
            .unwrap_err()
            .to_string()
            .contains("consumer result unknown")
    );
    assert_eq!(services.revision.load(Ordering::Acquire), 2);
    assert_eq!(
        services.records.snapshot()?.reloads[&schema.id],
        Adoption::Unknown
    );
    let staged = home.0.join("Reload/gatekit/palette");
    let loose = home.0.join("palette");
    fs::rename(&staged, &loose)?;
    fs::create_dir(&staged)?;
    let archive = staged.join("palette.gkm");
    packages::pack(&loose, &archive)?;
    PROBE.with_borrow_mut(|p| {
        p.refuse = None;
        p.events.clear();
    });
    let retry = read()?;
    fs::remove_file(archive)?;
    assert_eq!(apply(retry)?, 3);
    assert_eq!(
        services.records.snapshot()?.reloads[&schema.id],
        Adoption::Acknowledged
    );
    PROBE.with_borrow(|p| assert_eq!(p.events.len(), 4));
    Ok(())
}
