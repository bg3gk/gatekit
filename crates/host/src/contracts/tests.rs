use super::*;
use gatekit_packages::contracts::{Import, Status};

const IMAGE: [u8; 32] = [3; 32];
const SERVICE: &str = "example/observer";
const ACTOR: Instance = Instance {
    world: 7,
    entity: u64::MAX,
    model: 13,
    skeleton: 2,
    generation: 4,
};

fn pose() -> Contract<Vec<u64>, bool> {
    Contract::new(
        Operation {
            operation: "gatekit/equipment.visibility".into(),
            generation: 1,
        },
        Side::Client,
        "evaluate",
    )
    .for_instance()
    .requires(4)
}

fn context() -> Context {
    Context {
        side: Side::Client,
        phase: "evaluate".into(),
        epoch: 9,
        instance: Some(ACTOR),
        revision: 21,
        rights: 4,
    }
}

fn module(offset: u32) -> Binding {
    Binding {
        location: Location::Module {
            image_sha256: IMAGE,
            module_sha256: [2; 32],
        },
        offset,
        length: 8,
        representation: "sample.v1".into(),
        access: Access::Observe,
    }
}

fn service(provider: Provider) -> Activation {
    let mut activation = Activation::new(
        SERVICE,
        "1.0.0",
        Requirements {
            exports: vec![provider.operation.clone()],
            ..Default::default()
        },
    );
    activation.grant(4);
    activation.provide(provider);
    activation
}

fn consumer(id: &str, optional: bool) -> Activation {
    let key = pose().key;
    let mut activation = Activation::new(
        id,
        "1.2.0",
        Requirements {
            imports: vec![Import {
                operation: key.operation,
                generation: key.generation,
                optional,
                feature: "Dialogue".into(),
                source: None,
            }],
            ..Default::default()
        },
    );
    activation.grant(4);
    activation.subscribe(&pose());
    activation
}

#[derive(Default)]
struct Adapter {
    active: BTreeSet<Binding>,
    log: Vec<(u32, bool)>,
    reject: Option<u32>,
    uncertain: Option<u32>,
}

impl Driver for Adapter {
    fn change(&mut self, binding: &Binding, attach: bool) -> Result<(), Failure> {
        self.log.push((binding.offset, attach));
        if self.reject == Some(binding.offset) && attach {
            return Err(Failure::Rejected("Representation mismatch".into()));
        }
        if self.uncertain == Some(binding.offset) && !attach {
            return Err(Failure::Uncertain("Detach unconfirmed".into()));
        }
        if attach {
            assert!(self.active.insert(binding.clone()));
        } else {
            assert!(self.active.remove(binding));
        }
        Ok(())
    }
}

#[test]
fn one_managed_point_and_one_snapshot_for_aliases_and_two_subscribers() {
    let mut registry = Registry::new(IMAGE);
    let mut adapter = Adapter::default();
    let op = pose();
    let source = registry
        .activate(
            service(Provider::new(&op, 7).bind("visibility", module(24))),
            &mut adapter,
        )
        .unwrap();
    assert!(registry.begin(&source, &op, context()).unwrap().is_none());
    let mut first = consumer("example/first", false);
    first.reserve("same-point", module(24));
    let first = registry.activate(first, &mut adapter).unwrap();
    let second = registry
        .activate(consumer("example/second", true), &mut adapter)
        .unwrap();
    assert_eq!(registry.bindings().count(), 1);
    assert_eq!(registry.bindings().next().unwrap().1.len(), 2);
    assert_eq!(adapter.log, [(24, true)]);
    let handle = registry.acquire(&second, &op).unwrap().unwrap();
    let batch = registry.begin(&source, &op, context()).unwrap().unwrap();
    assert!(matches!(
        registry.begin(&source, &op, context()),
        Err(Error::Busy)
    ));
    assert_eq!(registry.retire(&first, &mut adapter), Err(Error::Busy));
    let sample = vec![u64::MAX, (1 << 53) + 1];
    let address = sample.as_ptr();
    let collected = batch.collect(sample, |owner, data| {
        assert_eq!(data.as_ptr(), address);
        assert_eq!(data[1], (1 << 53) + 1);
        if owner == &first {
            registry.set_subscription(&handle, &op, false).unwrap();
        }
        Ok(Some(owner == &first))
    });
    let outcome = registry.finish(collected, &context()).unwrap();
    assert_eq!(
        outcome.proposals,
        [(first.clone(), true), (second.clone(), false)]
    );
    registry.retire(&first, &mut adapter).unwrap();
    assert!(registry.begin(&source, &op, context()).unwrap().is_none());
    assert_eq!(adapter.log, [(24, true)]);
    registry.retire(&source, &mut adapter).unwrap();
    assert_eq!(adapter.log, [(24, true), (24, false)]);
    assert!(!registry.current(&handle));
    assert!(registry.acquire(&second, &op).unwrap().is_none());
}

#[test]
fn delivery_pins_only_its_participants_and_their_claims() {
    let mut registry = Registry::new(IMAGE);
    let mut adapter = Adapter::default();
    let op = pose();
    let source = registry
        .activate(
            service(Provider::new(&op, 7).bind("visibility", module(24))),
            &mut adapter,
        )
        .unwrap();
    let listener = registry
        .activate(consumer("example/first", false), &mut adapter)
        .unwrap();
    let handle = registry.acquire(&listener, &op).unwrap().unwrap();
    let batch = registry.begin(&source, &op, context()).unwrap().unwrap();
    registry.set_subscription(&handle, &op, false).unwrap();
    assert_eq!(registry.retire(&listener, &mut adapter), Err(Error::Busy));
    assert_eq!(registry.retire(&source, &mut adapter), Err(Error::Busy));
    let independent = |offset| {
        let mut activation = Activation::new("example/other", "1.0.0", Requirements::default());
        activation.reserve("other", module(offset));
        activation
    };
    assert_eq!(
        registry.activate(independent(24), &mut adapter),
        Err(Error::Busy)
    );
    let other = registry.activate(independent(48), &mut adapter).unwrap();
    let other = registry
        .replace(&other, independent(64), &mut adapter)
        .unwrap();
    registry.retire(&other, &mut adapter).unwrap();
    assert_eq!(
        adapter.log,
        [(24, true), (48, true), (48, false), (64, true), (64, false)]
    );
    assert!(matches!(
        registry.begin(&source, &op, context()),
        Err(Error::Busy)
    ));
    let result = registry
        .finish(batch.collect(vec![], |_, _| Ok(Some(true))), &context())
        .unwrap();
    assert_eq!(result.proposals, [(listener.clone(), true)]);
    assert!(registry.begin(&source, &op, context()).unwrap().is_none());
    registry.retire(&listener, &mut adapter).unwrap();
}

#[test]
fn overlapping_writes_and_invalid_images_fail_before_attachment() {
    let mut registry = Registry::new(IMAGE);
    let mut adapter = Adapter::default();
    let source = registry
        .activate(
            service(Provider::new(&pose(), 1).bind("owned", module(32))),
            &mut adapter,
        )
        .unwrap();
    let attempt = |registry: &mut Registry, adapter: &mut Adapter, binding| {
        let mut package = Activation::new("example/conflict", "3.0.0", Requirements::default());
        package.reserve("claimed", binding);
        registry.activate(package, adapter)
    };
    for offset in [25, 32, 39] {
        let binding = Binding {
            access: Access::Exclusive,
            ..module(offset)
        };
        let Error::Overlap(report) = attempt(&mut registry, &mut adapter, binding).unwrap_err()
        else {
            panic!()
        };
        assert_eq!(report.owner.owner, source);
        assert_eq!(report.claimant.alias, "claimed");
    }
    let wrong = Binding {
        location: Location::Module {
            image_sha256: [5; 32],
            module_sha256: [2; 32],
        },
        ..module(8)
    };
    assert_eq!(
        attempt(&mut registry, &mut adapter, wrong),
        Err(Error::ImageMismatch)
    );
    assert_eq!(
        attempt(&mut registry, &mut adapter, module(u32::MAX)),
        Err(Error::InvalidBinding)
    );
    assert_eq!(adapter.log, [(32, true)]);
    attempt(&mut registry, &mut adapter, module(40)).unwrap();
    assert_eq!(adapter.active.len(), 2);
}

#[test]
fn failed_replacement_reverses_partial_install_and_unknown_cleanup_stops_dispatch() {
    let mut registry = Registry::new(IMAGE);
    let mut adapter = Adapter {
        reject: Some(32),
        ..Default::default()
    };
    let op = pose();
    let source = registry
        .activate(
            service(Provider::new(&op, 1).bind("old", module(8))),
            &mut adapter,
        )
        .unwrap();
    let replace = || {
        service(
            Provider::new(&op, 2)
                .bind("new", module(16))
                .bind("fails", module(32)),
        )
    };
    assert!(matches!(
        registry.replace(&source, replace(), &mut adapter),
        Err(Error::Registration(_))
    ));
    assert_eq!(
        adapter.log,
        [
            (8, true),
            (8, false),
            (16, true),
            (32, true),
            (16, false),
            (8, true)
        ]
    );
    assert_eq!(registry.provider(&op.key), Some((&source, 1)));
    assert_eq!(adapter.active, BTreeSet::from([module(8)]));
    adapter.uncertain = Some(16);
    assert!(matches!(
        registry.replace(&source, replace(), &mut adapter),
        Err(Error::RestartRequired(_))
    ));
    assert!(registry.provider(&op.key).is_none());
    assert!(matches!(
        registry.begin(&source, &op, context()),
        Err(Error::RestartRequired(_))
    ));
}

#[test]
fn changed_signature_authority_and_undeclared_use_are_rejected() {
    let op = pose();
    let mut registry = Registry::new(IMAGE);
    let source = registry
        .activate(service(Provider::new(&op, 1)), &mut ())
        .unwrap();
    let mut undeclared = Activation::new("example/first", "1.0.0", Requirements::default());
    undeclared.subscribe(&op);
    assert_eq!(
        registry.activate(undeclared, &mut ()),
        Err(Error::UndeclaredImport(op.key.clone()))
    );
    let mut denied = consumer("example/first", false);
    denied.grant(0);
    assert_eq!(registry.activate(denied, &mut ()), Err(Error::Unauthorized));
    let first = registry
        .activate(consumer("example/first", false), &mut ())
        .unwrap();
    let mismatch = Contract::<Vec<f64>, bool>::new(op.key.clone(), Side::Client, "evaluate")
        .for_instance()
        .requires(4);
    assert_eq!(
        registry.acquire(&first, &mismatch),
        Err(Error::ContractMismatch(op.key.clone()))
    );
    let changed = service(Provider::new(&pose().semantics("late"), 2));
    assert_eq!(
        registry.replace(&source, changed, &mut ()),
        Err(Error::ContractMismatch(op.key.clone()))
    );
    assert!(matches!(
        registry.begin(
            &source,
            &op,
            Context {
                rights: 0,
                ..context()
            }
        ),
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        registry.begin(
            &source,
            &op,
            Context {
                side: Side::Server,
                ..context()
            }
        ),
        Err(Error::WrongPhase)
    ));
}

#[test]
fn revalidate_instance_scope_ownership_and_revision_after_delivery() {
    let mut registry = Registry::new(IMAGE);
    let op = pose();
    let point = Binding {
        location: Location::Component {
            storage: 2,
            instance: ACTOR,
        },
        ..module(4)
    };
    let mut adapter = Adapter::default();
    let source = registry
        .activate(
            service(Provider::new(&op, 1).bind("field", point)),
            &mut adapter,
        )
        .unwrap();
    registry
        .activate(consumer("example/first", false), &mut adapter)
        .unwrap();
    let stale = |instance| Context {
        instance: Some(instance),
        ..context()
    };
    assert!(matches!(
        registry.begin(
            &source,
            &op,
            stale(Instance {
                generation: 5,
                ..ACTOR
            })
        ),
        Err(Error::StaleInstance)
    ));
    for (actual, expected) in [
        (stale(Instance { world: 8, ..ACTOR }), Error::StaleInstance),
        (stale(Instance { entity: 1, ..ACTOR }), Error::StaleInstance),
        (stale(Instance { model: 14, ..ACTOR }), Error::StaleInstance),
        (
            stale(Instance {
                skeleton: 3,
                ..ACTOR
            }),
            Error::StaleInstance,
        ),
        (
            stale(Instance {
                generation: 5,
                ..ACTOR
            }),
            Error::StaleInstance,
        ),
        (
            Context {
                epoch: 10,
                ..context()
            },
            Error::WrongPhase,
        ),
        (
            Context {
                revision: 22,
                ..context()
            },
            Error::StaleRevision,
        ),
        (
            Context {
                rights: 0,
                ..context()
            },
            Error::Unauthorized,
        ),
    ] {
        let batch = registry.begin(&source, &op, context()).unwrap().unwrap();
        let collected = batch.collect(vec![], |_, _| Ok(Some(false)));
        assert_eq!(registry.finish(collected, &actual).unwrap_err(), expected);
    }
}

#[test]
fn reloading_a_subscriber_keeps_its_position_and_renews_its_generation() {
    let mut registry = Registry::new(IMAGE);
    let op = pose();
    registry
        .activate(service(Provider::new(&op, 1)), &mut ())
        .unwrap();
    let first = registry
        .activate(consumer("example/z", false), &mut ())
        .unwrap();
    let second = registry
        .activate(consumer("example/a", false), &mut ())
        .unwrap();
    let handle = registry.acquire(&first, &op).unwrap().unwrap();
    let next = registry
        .replace(&first, consumer("example/z", false), &mut ())
        .unwrap();
    assert_ne!(first.generation, next.generation);
    assert!(!registry.current(&handle));
    assert_eq!(
        registry.subscribers(&op.key),
        [next.clone(), second.clone()]
    );
    let current = registry.acquire(&next, &op).unwrap().unwrap();
    registry.set_subscription(&current, &op, false).unwrap();
    registry.set_subscription(&current, &op, true).unwrap();
    assert_eq!(registry.subscribers(&op.key), [next, second]);
}

#[test]
fn an_unhealthy_provider_cannot_be_reused_when_detachment_is_rejected() {
    let mut registry = Registry::new(IMAGE);
    let op = pose();
    let source = registry
        .activate(
            service(Provider::new(&op, 1).bind("visibility", module(24))),
            &mut Adapter::default(),
        )
        .unwrap();
    let result = registry.withdraw(&source, &op.key, "Probe failed", &mut ());
    assert!(matches!(result, Err(Error::RestartRequired(_))));
    assert!(registry.restart_required().is_some());
    assert!(registry.provider(&op.key).is_none());
    assert!(matches!(
        registry.begin(&source, &op, context()),
        Err(Error::RestartRequired(_))
    ));
}

#[test]
fn probe_loss_and_replacement_expire_handles_without_disabling_independent_handlers() {
    let mut registry = Registry::new(IMAGE);
    let op = pose();
    let source = registry
        .activate(service(Provider::new(&op, 1)), &mut ())
        .unwrap();
    let first = registry
        .activate(consumer("example/first", false), &mut ())
        .unwrap();
    let second = registry
        .activate(consumer("example/second", true), &mut ())
        .unwrap();
    let handle = registry.acquire(&first, &op).unwrap().unwrap();
    let next = registry
        .replace(&source, service(Provider::new(&op, 2)), &mut ())
        .unwrap();
    assert!(!registry.current(&handle));
    assert_eq!(registry.retire(&source, &mut ()), Err(Error::StaleOwner));
    assert_eq!(registry.provider(&op.key), Some((&next, 2)));
    let handle = registry.acquire(&first, &op).unwrap().unwrap();
    let batch = registry.begin(&next, &op, context()).unwrap().unwrap();
    let collected = batch.collect(vec![], |id, _| {
        if id == &first {
            Err("consumer.rs:8".into())
        } else {
            Ok(Some(false))
        }
    });
    let result = registry.finish(collected, &context()).unwrap();
    assert_eq!(
        result.failures,
        [(first.clone(), "consumer.rs:8".to_owned())]
    );
    assert_eq!(result.proposals, [(second.clone(), false)]);
    assert!(matches!(
        registry.set_subscription(&handle, &op, true),
        Err(Error::Registration(_))
    ));
    let batch = registry.begin(&next, &op, context()).unwrap().unwrap();
    let collected = batch.collect(vec![], |_, _| Ok(Some(true)));
    assert_eq!(
        registry.finish(collected, &context()).unwrap().proposals,
        [(second.clone(), true)]
    );
    registry
        .withdraw(&next, &op.key, "Live read failed", &mut ())
        .unwrap();
    assert!(!registry.current(&handle));
    assert!(registry.report().blocked.contains_key(&first.package));
    assert!(!registry.report().blocked.contains_key(&second.package));
    assert!(
        registry
            .report()
            .links
            .iter()
            .all(|link| link.status == Status::ProbeFailed)
    );
    assert!(registry.acquire(&second, &op).unwrap().is_none());
}
