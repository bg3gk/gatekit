//! Exercise the two SDK DLLs through the Host event owner and exchange queue.
use crate::{
    player::{Services, exchange, localization::Messages, open_context, sdk, start},
    research::inspector::{Action, Inspector},
    storage::{Role, Session},
};
use gatekit_session::{inspector::Identity, packages};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    os::windows::process::CommandExt,
    path::Path,
    process::Command,
    sync::{Arc, atomic::AtomicU64},
    thread,
};

const PROBE: &str = "example/catalog-probe";
const RULE: &str = "example/catalog-rule";

fn candidate(root: &Path) -> io::Result<String> {
    let mut entries = fs::read_dir(root.join("Reload").join(RULE))?;
    let item = entries.next().expect("Missing responder candidate")?;
    assert!(entries.next().is_none(), "Use a fresh fixture directory");
    Ok(format!("{:x}", Sha256::digest(fs::read(item.path())?)))
}

fn inspector() -> Inspector {
    Inspector::new(Identity {
        profile: "fixture".into(),
        session: "a".repeat(32),
        renderer: "dx11".into(),
        image: "b".repeat(64),
        created: u64::MAX - 3,
        pid: std::process::id(),
        build: gatekit_session::BUILD,
    })
    .unwrap()
}

#[test]
fn reconnect_keeps_one_receipt_for_each_accepted_action() {
    let mut client = inspector();
    for (name, args, action, result) in [
        (
            "reloadCatalog",
            vec![json!(PROBE)],
            Action::Catalog(PROBE.into()),
            Ok(2),
        ),
        (
            "reloadResponder",
            vec![json!(RULE), json!("installed")],
            Action::Responder(RULE.into(), "installed".into()),
            Err("stale".into()),
        ),
    ] {
        let queued = client.call(name, &args).unwrap();
        let ticket = &queued["details"]["ticket"];
        assert!(ticket.is_string());
        assert_eq!(client.take_action(), Some(action));
        client.disconnect();
        assert!(client.call(name, &args).is_err());
        assert!(client.take_action().is_none());
        let committed = result.is_ok();
        let receipt = client.finish_action(result);
        assert_eq!(receipt["details"]["ticket"], *ticket);
        assert_eq!(receipt["details"]["committed"], committed);
        assert!(client.finish_action(Ok(3)).is_null());
        client.disconnect();
        assert!(client.take_action().is_none());
        let recent = client.call("results", &[]).unwrap();
        let matching = recent["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["event"] == "reload" && row["details"]["ticket"] == *ticket)
            .collect::<Vec<_>>();
        assert_eq!(matching, [&receipt]);
    }
}

#[test]
#[ignore = "prepare GATEKIT_CATALOG_PREVIEW with the workbench responder --catalog example"]
fn catalog_delivers_once_across_native_publications() -> io::Result<()> {
    // Keep process-lifetime DLLs and their image budget out of other Host tests.
    let test = thread::current().name().unwrap().to_owned();
    let child = ["--ignored", "--exact", &test, "--nocapture"];
    if !env::args().skip(1).eq(child) {
        let status = Command::new(env::current_exe()?)
            .creation_flags(0x08000000)
            .args(child)
            .status()?;
        assert!(status.success(), "{status}");
        return Ok(());
    }
    let root = env::var_os("GATEKIT_CATALOG_PREVIEW").expect("Set GATEKIT_CATALOG_PREVIEW");
    let root = Path::new(&root);
    let home = env::current_exe()?.with_file_name(format!(
        "catalog-response-{}",
        gatekit_session::publication::unique()?
    ));
    fs::create_dir(&home)?;
    let held = gatekit_session::hold_route(&home)?;
    let installed = [
        packages::verify(&root.join("Example_CatalogProbe"))?,
        packages::verify(&root.join("Example_CatalogRule"))?,
    ];
    let report = packages::operations(&installed);
    assert!(report.blocked.is_empty(), "{report:?}");
    let caps = sdk::CAN_RESEARCH | sdk::CAN_WORLD | sdk::CAN_LOCALIZE;
    let services = Arc::new(Services {
        routes: exchange::Routes::resolve(&report),
        revision: AtomicU64::new(1),
        ..Services::fixture()
    });
    let probe = open_context(&installed[0], &home, services.clone(), caps)?;
    let rule = open_context(&installed[1], &home, services.clone(), caps)?;
    services
        .localization
        .publish(Messages::load("en", installed.iter())?)?;
    start(&installed[0], probe)?;
    start(&installed[1], rule)?;
    let endpoints = vec![probe, rule];
    assert!(services.endpoints.set(endpoints.clone()).is_ok());
    let session = Session::new(endpoints, caps);
    session.ready();
    session.enter(1, Role::Host, None, Default::default())?;
    let stage = |image: &str| session.stage_responder(root, RULE, image);
    let catalog = || session.stage_catalog(root, PROBE);
    let publish = |(messages, epoch)| session.publish_messages(messages, Some(epoch));
    let digest = candidate(root)?;
    let log = probe.home.join("plugin.log");

    let mut expected = String::new();
    let mut check = |world, revision, service, ticket, brightness| -> io::Result<()> {
        assert_eq!(publish(catalog()?)?, revision);
        let id = format!("world={world} catalog={revision} service={service} ticket={ticket}");
        expected.push_str(&format!(
            "submit {id}\nreply {id} count=1 brightness={brightness} label=Published\n"
        ));
        assert_eq!(fs::read_to_string(&log)?, expected);
        Ok(())
    };

    // An inspector worker must be able to prepare the image while delivery
    // owns the registry. The next publication retires that staging epoch.
    let old = {
        let _owner = rule.registered.write().unwrap();
        thread::scope(|scope| scope.spawn(|| stage(&digest)).join().unwrap())?
    };
    let duplicate = catalog()?;
    check(1, 2, 1, 1, 0.25)?;
    assert!(publish(duplicate).is_err());
    assert!(session.replace_responder(old).is_err());
    assert!(stage(&"0".repeat(64)).is_err());
    let replace = |image| session.replace_responder(stage(image)?);
    {
        let _transform = services.code.read().unwrap();
        assert!(replace(&digest).is_err());
    }
    assert_eq!(rule.generation(), 1);
    let stale = stage("installed")?;
    assert_eq!(replace(&digest)?, 2);
    assert!(session.replace_responder(stale).is_err());
    check(1, 3, 2, 2, 0.125)?;
    assert_eq!(replace(&digest)?, 2);
    check(1, 4, 2, 3, 0.125)?;
    assert_eq!(replace("installed")?, 3);
    check(1, 5, 3, 4, 0.25)?;

    let old_catalog = catalog()?;
    let old_code = stage(&digest)?;
    session.leave(1)?;
    assert_eq!(publish(catalog()?)?, 6);
    let world = (1_u64 << 53) + 1;
    session.enter(world, Role::Host, None, Default::default())?;
    assert!(publish(old_catalog).is_err());
    assert!(session.replace_responder(old_code).is_err());
    check(world, 7, 3, 5, 0.25)?;
    assert_eq!(replace(&digest)?, 4);
    check(world, 8, 4, 6, 0.125)?;
    assert_eq!(replace("installed")?, 5);
    check(world, 9, 5, 7, 0.25)?;
    assert_eq!(probe.generation(), 1);
    assert_eq!(rule.generation(), 5);
    let old_catalog = catalog()?;
    let old_code = stage(&digest)?;
    session.shutdown();
    assert!(session.replace_responder(old_code).is_err());
    assert!(publish(old_catalog).is_err());
    assert!(stage("installed").is_err());
    assert_eq!(fs::read_to_string(&log)?, expected);

    gatekit_session::validate_tree(&home, true)?;
    fs::remove_file(log)?;
    fs::remove_dir(&probe.home)?;
    fs::remove_dir(&rule.home)?;
    fs::remove_dir(home.join("example"))?;
    drop(held);
    fs::remove_dir(home)
}
