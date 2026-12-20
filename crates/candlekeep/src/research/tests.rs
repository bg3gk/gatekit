use super::*;
use crate::Image;

fn empty() -> Result<Store> {
    let db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(include_str!("../schema.sql"))?;
    let mut store = Store(db);
    store.migrate()?;
    Ok(store)
}

fn target(renderer: &str) -> Target {
    let hash = if renderer == "dx11" { "ab" } else { "cd" }.repeat(32);
    Target {
        renderer: renderer.into(),
        executable: hash.clone(),
        module: hash,
        package: false,
    }
}

fn finding(fact: Fact) -> Finding {
    Finding {
        subject: "ui.panel".into(),
        author: "observer".into(),
        provenance: None,
        fact,
    }
}

fn subject() -> Finding {
    finding(Fact::Subject {
        name: "Panel".into(),
        kind: "field".into(),
        scope: "one instance".into(),
        symbols: Vec::new(),
    })
}

fn observation(key: &str, renderer: &str) -> Finding {
    finding(Fact::Observation(Box::new(Observation {
        key: key.into(),
        target: Some(target(renderer)),
        origin: Origin::Observation,
        source: "window observation".into(),
        source_sha256: "de".repeat(32),
        source_key: format!("frame-{key}"),
        method: "paired frames".into(),
        scope: "one selected process".into(),
        summary: "panel changed and restored".into(),
        trace: Some(format!("trace-{key}")),
        receipt: Some(Receipt {
            key: key.into(),
            body: Some("two samples".into()),
            body_sha256: None,
        }),
    })))
}

fn review(key: &str, op: Operation, status: Status, previous: Option<&Finding>) -> Finding {
    finding(Fact::Review {
        observation: key.into(),
        operation: op,
        status,
        expected: previous.map(|f| f.digest().unwrap()),
        reason: "field changed in controlled test".into(),
        source_revision: Some(9007199254740993),
    })
}

fn catalog() -> Result<Store> {
    let mut store = empty()?;
    for renderer in ["dx11", "vulkan"] {
        store.put_image(&Image {
            sha256: target(renderer).executable,
            name: format!("{renderer}.exe"),
            build: "fixture".into(),
            product: "fixture".into(),
            variant: renderer.into(),
            image_size: 4096,
        })?;
    }
    Ok(store)
}

fn portable(store: &Store) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    store.export_portable(&mut out)?;
    Ok(out)
}

#[test]
fn explicit_upgrade_preserves_the_catalog_and_its_portable_digest() -> Result<()> {
    let path =
        std::env::current_exe()?.with_file_name(format!("upgrade-{}.sqlite", std::process::id()));
    std::fs::File::create_new(&path)?;
    let db = Connection::open(&path)?;
    db.execute_batch(include_str!("../schema.sql"))?;
    drop(db);
    let mut store = Store::open(&path)?;
    assert_eq!(store.schema_version()?, 1);
    store.import_portable(&portable(&catalog()?)?[..])?;
    let before = portable(&store)?;
    assert!(store.record_findings(&[subject()]).is_err());
    assert_eq!(Store::open_read_only(&path)?.schema_version()?, 1);
    assert_eq!(portable(&Store::open_read_only(&path)?)?, before);
    store.migrate()?;
    store.migrate()?;
    assert_eq!(store.schema_version()?, 2);
    assert_eq!(portable(&store)?, before);
    store.record_findings(&[subject()])?;
    let after = portable(&store)?;
    assert_ne!(before, after);
    store.import_portable(&before[..])?;
    assert_eq!(portable(&store)?, after);
    drop(store);
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
fn reviews_survive_replay_rename_ambiguity_and_independent_withdrawal() -> Result<()> {
    let mut store = catalog()?;
    let initial = subject();
    let read = review("dx", Operation::Read, Status::Verified, None);
    let action = review("dx", Operation::Action, Status::Verified, None);
    let other = review("vk", Operation::Action, Status::Verified, None);
    let group = [
        initial.clone(),
        observation("dx", "dx11"),
        observation("vk", "vulkan"),
        read.clone(),
        action.clone(),
        other.clone(),
    ];
    let first = store.record_findings(&group)?;
    let mut client = empty()?;
    client.import_portable(&portable(&store)?[..])?;
    let withdrawal = review("dx", Operation::Action, Status::Stale, Some(&action));
    let rename = finding(Fact::Rename {
        name: "Splash".into(),
        reason: "specific owner".into(),
        expected: initial.digest()?,
    });
    let mut second = subject();
    second.subject = "ui.other".into();
    store.record_findings(&[withdrawal.clone(), rename, second])?;
    let saved = portable(&store)?;
    assert_eq!(store.record_findings(&group)?, first);
    assert_eq!(portable(&store)?, saved);
    client.import_portable(&saved[..])?;
    assert_eq!(portable(&client)?, saved);
    assert_eq!(client.subjects("Panel")?, ["ui.other", "ui.panel"]);
    assert_eq!(client.subjects("Splash")?, ["ui.panel"]);
    for (renderer, op, expected) in [
        ("dx11", Operation::Read, read),
        ("dx11", Operation::Action, withdrawal),
        ("vulkan", Operation::Action, other),
    ] {
        assert_eq!(
            client
                .qualification("ui.panel", &target(renderer), op)?
                .unwrap()
                .finding,
            expected
        );
    }
    let receipt = client.receipt("ui.panel", "dx")?;
    assert_eq!(receipt.observation, first[1]);
    assert_eq!(receipt.reviews.len(), 2);
    assert!(client.receipt("ui.other", "dx").is_err());
    assert!(client.receipt("ui.panel", "trace-dx").is_err());
    assert_eq!(store.findings("ui.panel")?, client.findings("ui.panel")?);
    Ok(())
}

#[test]
fn stale_reviews_cannot_withdraw_a_later_observation() -> Result<()> {
    let mut store = catalog()?;
    let a = review("first", Operation::Read, Status::Verified, None);
    let b = review("second", Operation::Read, Status::Verified, Some(&a));
    store.record_findings(&[
        subject(),
        observation("first", "dx11"),
        observation("second", "dx11"),
        a.clone(),
        b.clone(),
    ])?;
    let saved = portable(&store)?;
    for item in [
        review("first", Operation::Read, Status::Stale, Some(&a)),
        review("first", Operation::Read, Status::Stale, Some(&b)),
        review("second", Operation::Action, Status::Stale, Some(&b)),
        review("second", Operation::Location, Status::Verified, None),
        review("missing", Operation::Read, Status::Candidate, None),
    ] {
        assert!(
            store
                .record_findings(&[observation("extra", "vulkan"), item])
                .is_err()
        );
        assert_eq!(portable(&store)?, saved);
    }
    Ok(())
}

#[test]
fn read_history_is_continuous_per_target_and_independent_of_actions() -> Result<()> {
    let mut store = catalog()?;
    let a = review("a", Operation::Read, Status::Verified, None);
    let b = review("b", Operation::Read, Status::Verified, Some(&a));
    let action = review("a", Operation::Action, Status::Verified, None);
    let vulkan = review("vk", Operation::Read, Status::Verified, None);
    let mut package = observation("pak", "dx11");
    let Fact::Observation(record) = &mut package.fact else {
        unreachable!()
    };
    let pak = Target {
        package: true,
        ..target("dx11")
    };
    record.target = Some(pak.clone());
    store.record_findings(&[
        subject(),
        observation("a", "dx11"),
        observation("b", "dx11"),
        observation("vk", "vulkan"),
        package,
        a,
        b.clone(),
        vulkan,
        review("pak", Operation::Read, Status::Candidate, None),
        action.clone(),
        review("a", Operation::Action, Status::Stale, Some(&action)),
    ])?;
    let initial = store.research_snapshot(&["ui.panel"])?;
    let verified = |snapshot: &Snapshot, key| snapshot.verified_read("ui.panel", key).is_some();
    assert!(verified(&initial, "a") && verified(&initial, "b"));
    assert!(!verified(&initial, "pak"));
    assert!(
        initial
            .current("ui.panel", &pak, Operation::Action)
            .is_none()
    );
    assert!(
        store
            .record_findings(&[review("pak", Operation::Location, Status::Verified, None)])
            .is_err()
    );
    let withdrawal = review("b", Operation::Read, Status::Stale, Some(&b));
    store.record_findings(&[
        withdrawal.clone(),
        observation("c", "dx11"),
        review("c", Operation::Read, Status::Verified, Some(&withdrawal)),
    ])?;
    let current = store.research_snapshot(&["ui.panel"])?;
    assert!(current.revision > initial.revision);
    assert!(!verified(&current, "a") && !verified(&current, "b"));
    assert!(verified(&current, "c") && verified(&current, "vk"));
    assert!(verified(&initial, "a") && !verified(&initial, "c"));
    assert!(store.receipt("ui.panel", "a").is_ok());
    Ok(())
}

#[test]
fn owners_can_check_private_bodies_without_publishing_them() -> Result<()> {
    let mut db = catalog()?;
    let mut private = observation("private", "dx11");
    let Fact::Observation(record) = &mut private.fact else {
        unreachable!()
    };
    record.origin = Origin::Private;
    let receipt = record.receipt.as_mut().unwrap();
    let body = "owner's sample\r\npath and data belong to this receipt only";
    receipt.body = None;
    receipt.body_sha256 = Some(format!("{:x}", Sha256::digest(body.as_bytes())));
    db.record_findings(&[subject(), private, observation("public", "vulkan")])?;
    let baseline = portable(&db)?;
    assert!(!std::str::from_utf8(&baseline)?.contains("owner's sample"));
    let view = db.receipt("ui.panel", "private")?;
    let line = serde_json::to_string(&PrivateReceipt {
        observation_sha256: view.observation.digest.clone(),
        body: body.to_owned(),
    })?;
    assert_eq!(view.private_body(line.as_bytes())?, body);
    let other = db.receipt("ui.panel", "public")?;
    assert!(other.private_body(line.as_bytes()).is_err());
    for invalid in [
        line.replace("sample", "changed"),
        line.replace(&view.observation.digest, &other.observation.digest),
        format!("{line}\n{line}"),
        String::new(),
        String::from("invalid"),
    ] {
        assert!(view.private_body(invalid.as_bytes()).is_err());
    }
    assert_eq!(baseline, portable(&db)?);
    Ok(())
}

#[test]
fn partial_references_and_wrong_targets_never_verify_a_read() -> Result<()> {
    let mut store = catalog()?;
    store.record_findings(&[subject()])?;
    let mut changed = observation("dx", "dx11");
    let Fact::Observation(record) = &mut changed.fact else {
        unreachable!()
    };
    record.target.as_mut().unwrap().renderer = "vulkan".into();
    assert!(store.record_findings(&[changed]).is_err());
    for origin in [Origin::Reference, Origin::Lead, Origin::Fixture] {
        let mut item = observation("dx", "dx11");
        let Fact::Observation(record) = &mut item.fact else {
            unreachable!()
        };
        record.origin = origin;
        if origin == Origin::Reference {
            record.receipt.as_mut().unwrap().body = None;
        }
        assert!(
            store
                .record_findings(&[item, review("dx", Operation::Read, Status::Verified, None)])
                .is_err()
        );
    }
    assert_eq!(store.findings("ui.panel")?.len(), 1);
    Ok(())
}

#[test]
fn corrupt_histories_rollback_even_with_a_valid_portable_checksum() -> Result<()> {
    for sql in [
        "UPDATE finding SET digest=lower(hex(zeroblob(32))) WHERE revision=3",
        "DELETE FROM finding WHERE revision=3",
        "UPDATE revision SET author='different' WHERE revision=3",
        "UPDATE revision SET kind='image' WHERE revision=3",
    ] {
        let mut source = catalog()?;
        source.record_findings(&[subject(), observation("dx", "dx11")])?;
        source.0.execute_batch(sql)?;
        let mut target = empty()?;
        let before = portable(&target)?;
        assert!(
            target.import_portable(&portable(&source)?[..]).is_err(),
            "{sql}"
        );
        assert_eq!(portable(&target)?, before);
    }
    Ok(())
}
