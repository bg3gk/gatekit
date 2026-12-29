//! Equivalent declarations for both providers. The ignored integration test
//! also builds a real guest, runs Wasmi and forces faults after staging a fact.
use super::*;
use gatekit_session::inspector::Wake;
use std::{env, fs, path::Path, process::Command};

#[test]
fn a_failed_guest_preparation_preserves_the_complete_live_catalog() {
    fn prepare<'a>(
        ctx: &'a Context,
        schemas: &[Schema],
        generation: u64,
    ) -> io::Result<Publications<'a>> {
        guest::stage(ctx, schemas, generation, std::iter::empty())
    }
    let f = Fixture::new();
    let original = catalog(f.session).unwrap();
    let schemas: Vec<_> = original.iter().map(|e| e.schema.clone()).collect();
    // A guest cannot take over another publisher's slots.
    assert!(prepare(f.provider, &schemas, 1).is_err());
    assert!(prepare(f.first, &schemas, 1).is_err());
    assert_eq!(catalog(f.session).unwrap(), original);
    f.provider.registered.write().unwrap().provided.clear();
    let mut duplicate = schemas.clone();
    duplicate[1] = duplicate[0].clone();
    assert!(prepare(f.provider, &duplicate, 1).is_err());
    assert!(prepare(f.provider, &schemas[1..], 1).is_err());
    let mut bad = schemas.clone();
    bad[0].example = "{}".into();
    assert!(prepare(f.provider, &bad, 1).is_err());
    assert!(catalog(f.session).unwrap().is_empty());
    prepare(f.provider, &schemas, 1).unwrap().commit();
    let live = catalog(f.session).unwrap();
    assert_eq!(live.len(), schemas.len());
    for (before, now) in original.iter().zip(&live) {
        assert_ne!(before.token, now.token);
        assert_eq!(before.schema, now.schema);
    }
    let mut incompatible = schemas.clone();
    let action = incompatible
        .iter_mut()
        .find(|s| s.phase == "action")
        .unwrap();
    action.request[0].scalar = "u32".into();
    assert_eq!(action.request_size(), SUPPLY.schema().request_size());
    let error = prepare(f.provider, &incompatible, 2).err().unwrap();
    assert!(error.to_string().contains("schema changed"));
    assert_eq!(catalog(f.session).unwrap(), live);
    let mut reordered = schemas;
    reordered.reverse();
    let staged = prepare(f.provider, &reordered, 2).unwrap();
    assert_eq!(catalog(f.session), Err(Error::Busy));
    drop(staged);
    assert_eq!(catalog(f.session).unwrap(), live);
    let event = lookup(f.session, &SUPPLIED.schema()).unwrap().1;
    let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let feed = event
        .access(f.session, 1, |log| {
            log.connect(0, &1u32.to_le_bytes(), ready.clone(), Wake::new().unwrap())
        })
        .unwrap();
    prepare(f.provider, &reordered, 2).unwrap().commit();
    // The old Arc is still retained here. Waits must nevertheless end.
    assert!(ready.load(Ordering::Acquire));
    assert_eq!(feed.read(0, false).unwrap_err(), "stale");
    assert_eq!(event.access(f.session, 1, |_| Ok(())), Err(Error::Stale));
}

pub(super) fn compile(name: &str) -> io::Result<Vec<u8>> {
    let root = env::current_exe()?.with_file_name(format!("shop-{name}-{}", std::process::id()));
    fs::create_dir(&root)?;
    let sdk = root.join("libgatekit_sdk.rlib");
    let module = root.join("shop.wasm");
    let project = Path::new(env!("CARGO_MANIFEST_DIR"));
    let rustc = || {
        let mut command = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
        command.args([
            "--target=wasm32-unknown-unknown",
            "--edition=2024",
            "-O",
            "-Cstrip=symbols",
            "-Cpanic=abort",
        ]);
        command
    };
    let mut library = rustc();
    library
        .arg(project.join("../../sdk/rust/lib.rs"))
        .args([
            "--crate-name=gatekit_sdk",
            "--crate-type=rlib",
            r#"--cfg=feature="provider""#,
            "-o",
        ])
        .arg(&sdk);
    let mut guest = rustc();
    if name == "reader_peer" {
        guest.arg("--cfg=peer");
    }
    if name == "alternate" {
        guest.arg("--cfg=alternate");
    }
    if let Some(mode) = name.strip_prefix("modifier_") {
        guest.arg(format!("--cfg={mode}"));
    }
    guest
        .arg(
            project
                .join("src/player/exchange/extensions/tests")
                .join(match name {
                    "client" | "script_client" => "client.rs",
                    "modifier" => "modifier.rs",
                    _ if name.starts_with("modifier_") => "modifier.rs",
                    "reader" | "reader_peer" => "reader.rs",
                    _ => "provider.rs",
                }),
        )
        .args(["--crate-type=cdylib", "--extern"])
        .arg(format!("gatekit_sdk={}", sdk.display()))
        .arg("-o")
        .arg(&module);
    let result = (|| {
        for mut command in [library, guest] {
            let output = command.output()?;
            if !output.status.success() {
                return Err(io::Error::other(
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                ));
            }
        }
        fs::read(&module)
    })();
    for file in [module, sdk] {
        if file.exists() {
            fs::remove_file(file)?;
        }
    }
    fs::remove_dir(root)?;
    result
}

pub(super) fn supply(f: &Fixture, action: &Extension, amount: i32) -> Result<i32> {
    f.session
        .extension_call(|| {
            Ok(
                invoke(f.session, "console", None, action, &amount.to_le_bytes())
                    .map(|out| i32::from_le_bytes(out.try_into().unwrap())),
            )
        })
        .unwrap()
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn wasm_and_native_participants_share_the_snapshot_in_either_order() -> io::Result<()> {
    let modifier = compile("modifier")?;
    for reversed in [false, true] {
        let f = Fixture::ordered(None, Some(&modifier), reversed);
        let action = f.handle("action");
        assert_eq!(supply(&f, &action, 12), Ok(18));
        initialize(f.second, join::<8>)?;
        assert_eq!(supply(&f, &action, 12), Ok(30));
        let decision = TRACE.take().unwrap();
        assert_eq!(decision.reason, Reason::Conflict);
        assert_eq!(decision.original, 12);
        assert_eq!(
            decision
                .proposals
                .iter()
                .map(|p| (p.owner.as_str(), p.proposal))
                .collect::<Vec<_>>(),
            [
                ("sample/a", Proposal::Replace(18)),
                ("sample/b", Proposal::Replace(8))
            ]
        );
    }
    for amount in [-1, -2, -3] {
        let f = Fixture::with_client(None, Some(&modifier));
        let action = f.handle("action");
        assert_eq!(supply(&f, &action, amount), Err(Error::Conflict));
        assert_eq!(TRACE.take().unwrap().reason, Reason::Invalid);
        assert_eq!(STOCKED.get(), 0);
        assert_eq!(supply(&f, &action, 12), Ok(12));
        assert!(TRACE.take().unwrap().proposals.is_empty());
    }
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn suspended_consumer_releases_its_instance_and_preserves_peer_writes() -> io::Result<()> {
    let client = compile("client")?;
    let owner = compile("peer")?;
    for module in [None, Some(owner.as_slice())] {
        for (mode, expected) in [
            (0, Ok(12)),
            (1, Err(Error::OutcomeUnknown)),
            (2, Err(Error::OutcomeUnknown)),
            (3, Err(Error::OutcomeUnknown)),
            (4, Err(Error::OutcomeUnknown)),
        ] {
            let f = Fixture::with_client(module, Some(&client));
            let endpoint = catalog(f.session)
                .unwrap()
                .into_iter()
                .find(|op| op.schema.operation == "sample/a/order")
                .unwrap();
            let event = lookup(f.session, &SUPPLIED.schema()).unwrap().1;
            EVENT.set(event.token);
            let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let feed = event
                .access(f.session, 1, |log| {
                    log.connect(0, &1u32.to_le_bytes(), ready.clone(), Wake::new().unwrap())
                })
                .unwrap();
            assert_eq!(supply(&f, &endpoint, mode), expected);
            let read = lookup(f.session, &STOCK.schema()).unwrap().1;
            assert_eq!(
                supply(
                    &f,
                    &Extension {
                        script: None,
                        world: 1,
                        token: read.token,
                        schema: STOCK.schema()
                    },
                    1
                ),
                Ok(12)
            );
            assert!(ready.load(Ordering::Acquire));
            let entry = feed.read(0, true).unwrap();
            assert_eq!(entry.cursor, 1);
            assert_eq!(entry.fact, 12_i32.to_le_bytes());
            assert_eq!(entry.state, 12_i32.to_le_bytes());
            if mode != 0 {
                assert_eq!(supply(&f, &endpoint, 0), Err(Error::Stale));
            }
            assert!(f.first.guest.try_lock().is_ok());
            assert!(f.provider.guest.try_lock().is_ok());
        }
    }
    for (interruption, result, quantity) in [
        (Interruption::Before, Err(Error::Stale), 0),
        (Interruption::After, Ok(12), 12),
        (Interruption::ReplaceQuery, Err(Error::OutcomeUnknown), 12),
        (Interruption::DetachCaller, Err(Error::Stale), 0),
    ] {
        let f = Fixture::with_client(None, Some(&client));
        let endpoint = catalog(f.session)
            .unwrap()
            .into_iter()
            .find(|op| op.schema.operation == "sample/a/order")
            .unwrap();
        INTERRUPT.set(interruption);
        assert_eq!(supply(&f, &endpoint, 0), result);
        assert_eq!(STOCKED.get(), quantity);
    }
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn guest_provider_commit_and_retirement() -> io::Result<()> {
    let module = compile("commit")?;
    let other = Fixture::create(Some(&module));
    let other_action = other.handle("action");
    let other_read = other.handle("query");
    assert_eq!(other.execute(&other_action, None), Ok(12));
    for (amount, error) in [
        (-1, Error::Unavailable), // trap
        (-2, Error::Unavailable), // fuel
        (-3, Error::Invalid),     // truncated event
        (12, Error::Capacity),    // journal full
    ] {
        let f = Fixture::create(Some(&module));
        let action = f.handle("action");
        let query = f.handle("query");
        let event = f.handle("event");
        let source = lookup(f.session, &event.schema).unwrap().1;
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let feed = source
            .access(f.session, 1, |log| {
                let feed =
                    log.connect(0, &1u32.to_le_bytes(), ready.clone(), Wake::new().unwrap())?;
                if error == Error::Capacity {
                    log.exhaust();
                }
                Ok(feed)
            })
            .unwrap();
        assert_eq!(supply(&f, &action, 0), Err(Error::Invalid));
        assert_eq!(f.execute(&query, None), Ok(0));
        assert!(!ready.load(Ordering::Acquire));
        assert_eq!(supply(&f, &action, amount), Err(error));
        assert!(ready.load(Ordering::Acquire));
        assert_eq!(feed.read(0, true).unwrap_err(), "stale");
        assert_eq!(f.execute(&query, None), Err(Error::Stale));
        assert_eq!(f.execute(&action, None), Err(Error::Stale));
        assert!(catalog(f.session).unwrap().is_empty());
        assert_eq!(other.execute(&other_read, None), Ok(12));
    }
    initialize(other.first, join::<8>).unwrap();
    let event = other.handle("event");
    let read = |after| {
        stream::read(
            other.session,
            "console",
            None,
            &event,
            &1u32.to_le_bytes(),
            true,
            after,
        )
    };
    let baseline = read(u64::MAX).unwrap();
    assert_eq!(
        (baseline.cursor, baseline.state.as_slice()),
        (1, &12i32.to_le_bytes()[..])
    );
    assert_eq!(other.execute(&other_action, None), Ok(20));
    let update = read(1).unwrap();
    assert_eq!(update.cursor, 2);
    assert_eq!(update.fact, 8i32.to_le_bytes());
    assert_eq!(update.state, 20i32.to_le_bytes());
    assert_eq!(other.execute(&other_read, None), Ok(20));
    other.session.leave(1)?;
    other.session.enter(2, Role::Host, None, vec![])?;
    assert_eq!(other.execute(&other_read, None), Err(Error::Stale));
    assert_eq!(read(2), Err(Error::Stale));
    let fresh = other.handle("query");
    assert_eq!(other.execute(&fresh, None), Ok(0));
    INTERRUPT.set(Interruption::Point);
    assert_eq!(
        other.execute(&other.handle("action"), None),
        Err(Error::Stale)
    );
    assert_eq!(other.execute(&fresh, None), Ok(0));
    Ok(())
}

#[test]
#[ignore = "manual provider latency measurement, requires wasm32-unknown-unknown"]
fn provider_cost() -> io::Result<()> {
    use std::{hint::black_box, time::Instant};
    fn write(call: Call, request: supply::Add) -> Result<supply::Receipt> {
        let client = CLIENT.get().unwrap();
        let change = adjust::Change {
            original: request.amount,
        };
        let delta = ADJUST.resolve(client, POINT.get(), change)?.value;
        let quantity = STOCKED.get().checked_add(delta).ok_or(Error::Invalid)?;
        call.current(client)?;
        SUPPLIED.emit(
            client,
            EVENT.get(),
            supplied::Bin { id: 1 },
            supplied::Fact { delta },
            stock::Count { quantity },
        )?;
        STOCKED.set(quantity);
        Ok(supply::Receipt { quantity })
    }
    fn replace(_: Call, change: adjust::Change) -> Result<adjust::Vote> {
        Ok(adjust::Vote {
            kind: 1,
            value: change.original + 6,
        })
    }
    unsafe extern "C" fn attach(api: *const Api) -> i32 {
        let Some(client) = (unsafe { Client::new(api) }) else {
            return 1;
        };
        i32::from(
            ADJUST
                .participate(
                    client,
                    sdk::import_service!(adjust, "Stock"),
                    sdk::extension_handler!(adjust, replace),
                    None,
                )
                .is_err(),
        )
    }
    let module = compile("cost")?;
    for (name, code) in [("native", None), ("wasm", Some(module.as_slice()))] {
        let f = Fixture::create(code);
        if code.is_none() {
            // Exclude interruption probes in the regular native fixture.
            EVENT.set(f.handle("event").token);
            remove(f.provider, f.handle("action").token).unwrap();
            f.provider
                .call(0, 0, || {
                    SUPPLY.publish(
                        CLIENT.get().unwrap(),
                        sdk::export_service!(supply),
                        sdk::extension_handler!(supply, write),
                    )
                })
                .unwrap();
        }
        let mut quantity = 0;
        for (phase, voters) in [("query", 0), ("action", 0), ("action", 2)] {
            if voters == 2 {
                for participant in [f.first, f.second] {
                    initialize(participant, attach)?;
                }
            }
            let operation = f.handle(phase);
            let mut samples = Vec::with_capacity(1000);
            for i in 0..1100 {
                let start = Instant::now();
                let result = black_box(f.execute(&operation, None));
                let nanos = start.elapsed().as_nanos();
                if phase == "action" {
                    quantity += if voters == 0 { 12 } else { 18 };
                }
                assert_eq!(result, Ok(quantity));
                if i >= 100 {
                    samples.push(nanos);
                }
            }
            samples.sort_unstable();
            println!(
                "provider={name} phase={phase} voters={voters} n=1000 ns p50={} p95={} p99={} max={}",
                samples[499], samples[949], samples[989], samples[999]
            );
        }
    }
    Ok(())
}
