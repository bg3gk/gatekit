//! Cross the actual SDK table with two independent provider contexts.
use super::*;
#[path = "../../../../../game/src/packages/tests/contract_image.rs"]
mod contract_image;
use sdk::{Client, bindings::Instance, fields::*};

const PHASES: [BindingPhase; 2] = [
    BindingPhase { key: 3, phase: 2 },
    BindingPhase { key: 4, phase: 2 },
];
const FIELDS: [FieldRange; 2] = [
    FieldRange {
        offset: 8,
        length: 16,
    },
    FieldRange {
        offset: 36,
        length: 12,
    },
];

fn proposal() -> FieldSet<'static> {
    FieldSet {
        family: "example.attachment",
        subkey: 4,
        instance: Instance {
            world: 1,
            entity: 12,
            model: 90,
            skeleton: 75,
            generation: 1,
        },
        representation: "attachment",
        ranges: &FIELDS,
        phases: &PHASES,
    }
}

unsafe extern "C" fn adapter(_: u64, _: u64, _: u32) -> i32 {
    abi::OK
}

fn point(key: u64, storage: u64, generation: u64) -> abi::Binding<'static> {
    abi::Binding::component(
        key,
        "phase",
        storage,
        Instance {
            world: 1,
            generation,
            ..Default::default()
        },
        12,
        8,
        "observer",
        adapter,
    )
}

fn provider(
    root: &Path,
    id: &str,
    services: &Arc<Services>,
    base: u64,
) -> io::Result<(&'static Context, Client)> {
    thread_local! { static CLIENT: Cell<Option<Client>> = const { Cell::new(None) }; }
    unsafe extern "C" fn init(api: *const sdk::Api) -> i32 {
        CLIENT.set(unsafe { Client::new(api) });
        0
    }
    // The fixture image only passes metadata inspection. Supply the
    // actual initialization entry in this module, never load that image.
    let mode = id.strip_prefix("example/").unwrap();
    let image = root.join(format!("{mode}.dll"));
    fs::write(&image, contract_image::dll_with_contracts(&[0]))?;
    let package = install(root, mode, &image, &digest(&image)?)?;
    let ctx = open_context(&package, root, services.clone(), sdk::CAN_WORLD)?;
    initialize(ctx, init)?;
    let client = CLIENT.take().unwrap();
    let rev = ctx.call(0, 0, || {
        client.replace_bindings(0, &[point(3, base, 1), point(4, base + 1, 1)])
    });
    assert_eq!(rev, Some(1));
    commit(ctx)?;
    Ok((ctx, client))
}

fn group_exclusion_ignores_representation_and_provider_local_identities(
    root: &Path,
) -> io::Result<()> {
    let services = Arc::new(Services::default());
    let (_, a) = provider(root, "example/first", &services, 101)?;
    let (b_ctx, b) = provider(root, "example/second", &services, 201)?;
    let set = proposal();
    let storage = a
        .field_storage(set.family, set.instance.entity, set.subkey)
        .unwrap();
    assert_eq!(
        b.field_storage(set.family, set.instance.entity, set.subkey),
        Some(storage)
    );
    assert_eq!(b.field_storage("Bad name", 12, 4), None);
    let a_phase = a.enter_binding(3, 1, 2, 1).unwrap();
    let lease = a.claim_fields(set).unwrap();
    let token = lease.token();
    let b_claim = FieldSet {
        representation: "another-name",
        instance: Instance {
            model: 99,
            skeleton: 24,
            generation: 75,
            ..set.instance
        },
        ranges: &[
            FieldRange {
                offset: 24,
                length: 8,
            },
            FieldRange {
                offset: 35,
                length: 2,
            },
        ],
        ..set
    };
    assert!(a.fields_current(token, set.instance));
    assert!(!b.fields_current(token, set.instance));
    assert!(b.enter_binding(4, 1, 2, 1).is_none());
    // A different callback thread must still see the reservation.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                assert!(!a.fields_current(token, set.instance));
                let _phase = b.enter_binding(3, 1, 2, 1).unwrap();
                assert!(!b.fields_current(token, set.instance));
                assert!(b.claim_fields(b_claim).is_none());
                let free = b
                    .claim_fields(FieldSet {
                        ranges: &b_claim.ranges[..1],
                        ..b_claim
                    })
                    .unwrap();
                assert!(b.fields_current(free.token(), b_claim.instance));
                let peer = b
                    .claim_fields(FieldSet {
                        instance: Instance {
                            entity: 13,
                            ..set.instance
                        },
                        ..set
                    })
                    .unwrap();
                assert_ne!(peer.token(), token);
            })
            .join()
            .unwrap()
    });
    let report = log(b_ctx)?;
    assert!(
        report.contains("example/first")
            && report.contains("example/second")
            && report.contains("offset 0x24")
    );
    let fixed = [point(3, 201, 1), point(4, 202, 1), point(5, storage, 1)];
    assert_eq!(b.replace_bindings(1, &fixed), None);
    assert!(a.fields_current(token, set.instance));
    drop(lease);
    assert!(!a.fields_current(token, set.instance));
    assert_eq!(b.replace_bindings(1, &fixed), Some(2));
    assert!(a.claim_fields(set).is_none());
    drop(a_phase);
    services.bindings.close()
}

fn every_phase_and_instance_must_still_match_after_a_transition(root: &Path) -> io::Result<()> {
    let services = Arc::new(Services::default());
    let (_, a) = provider(root, "example/first", &services, 101)?;
    let (_, mirror) = provider(root, "example/mirror", &services, 101)?;
    let set = proposal();
    assert!(mirror.enter_binding(3, 1, 2, 1).is_none());
    assert!(a.enter_binding(3, 0, 2, 1).is_none());
    assert!(a.enter_binding(3, 1, 2, 0).is_none());
    assert!(a.claim_fields(set).is_none());
    let phase = a.enter_binding(3, 1, 2, 1).unwrap();
    for invalid in [
        FieldSet { ranges: &[], ..set },
        FieldSet {
            ranges: &[FieldRange {
                offset: u32::MAX,
                length: 1,
            }],
            ..set
        },
        FieldSet {
            phases: &PHASES[1..],
            ..set
        },
        FieldSet {
            phases: &[PHASES[0], BindingPhase { key: 5, phase: 2 }],
            ..set
        },
        FieldSet {
            instance: Instance {
                world: 2,
                ..set.instance
            },
            ..set
        },
    ] {
        assert!(a.claim_fields(invalid).is_none());
    }
    let original = a.claim_fields(set).unwrap();
    let token = original.token();
    for successor in [
        Instance {
            world: 2,
            ..set.instance
        },
        Instance {
            entity: 13,
            ..set.instance
        },
        Instance {
            skeleton: 76,
            ..set.instance
        },
        Instance {
            model: 91,
            ..set.instance
        },
        Instance {
            generation: 2,
            ..set.instance
        },
    ] {
        assert!(!a.fields_current(token, successor));
    }
    let unrelated = [point(3, 101, 1), point(4, 102, 1), point(5, 103, 1)];
    assert_eq!(a.replace_bindings(1, &unrelated), Some(2));
    assert!(a.fields_current(token, set.instance));
    drop(phase);
    assert!(!a.fields_current(token, set.instance));
    assert!(a.enter_binding(3, 1, 2, 2).is_none());
    let before = a.enter_binding(4, 2, 1, 2).unwrap();
    assert!(!a.fields_current(token, set.instance));
    drop(before);
    let _phase = a.enter_binding(4, 2, 2, 2).unwrap();
    assert!(a.fields_current(token, set.instance));
    // Changing the other callback must expire the complete group.
    assert_eq!(
        a.replace_bindings(2, &[point(3, 111, 2), unrelated[1]]),
        Some(3)
    );
    assert!(!a.fields_current(token, set.instance));
    let successor = a.claim_fields(set).unwrap();
    assert_ne!(token, successor.token());
    drop(original);
    assert!(a.fields_current(successor.token(), set.instance));
    services.bindings.close()?;
    assert!(!a.fields_current(successor.token(), set.instance));
    Ok(())
}

fn shutdown_during_a_component_callback(root: &Path) -> io::Result<()> {
    let services = Arc::new(Services::default());
    let (ctx, client) = provider(root, "example/first", &services, 101)?;
    let phase = client.enter_binding(3, 1, 2, 1).unwrap();
    let fields = client.claim_fields(proposal()).unwrap();
    let shutdown = std::thread::spawn(move || {
        services.bindings.close().unwrap();
        ctx.deliver(&sdk::Event {
            size: size_of::<sdk::Event>() as u32,
            kind: sdk::SHUTDOWN,
            generation: 1,
            value: 0,
        });
    });
    shutdown.join().unwrap();
    // Only cleanup may run after shutdown. This callback owns its thread's
    // scope, even though the other thread has already revoked the lease.
    drop(fields);
    drop(phase);
    let next = Arc::new(Services::default());
    let (_, other) = provider(root, "example/second", &next, 201)?;
    let _phase = other
        .enter_binding(3, 1, 2, 1)
        .expect("shutdown leaked the prior callback's scope on this thread");
    let _fields = other.claim_fields(proposal()).unwrap();
    next.bindings.close()
}

#[test]
fn component_fields() -> io::Result<()> {
    isolated(
        "player::bindings::packages::fields::component_fields",
        &["groups", "lifetimes", "shutdown"],
        |root, case| match case {
            "groups" => group_exclusion_ignores_representation_and_provider_local_identities(root),
            "lifetimes" => every_phase_and_instance_must_still_match_after_a_transition(root),
            "shutdown" => shutdown_during_a_component_callback(root),
            _ => unreachable!(),
        },
    )
}
