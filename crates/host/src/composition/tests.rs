use super::*;
use std::cell::Cell;

const PROVIDER: &str = "fixture/test-provider";
const BOW: &str = "example/dialogue-bow";
const TRANSFORM: &str = "example/transform";
const RULE: &str = r#"
[[resolution]]
operation = "gatekit/equipment.visibility"
generation = 1
scene = "Dialogue"
slot = "RangedMainHand"
prefer = "example/dialogue-bow"

[resolution.participants]
"fixture/test-provider" = "^1"
"example/dialogue-bow" = "^1"
"#;

fn owner(package: &str) -> Owner {
    Owner {
        package: package.to_owned(),
        generation: 1,
    }
}

fn revision() -> Revision {
    Revision {
        version: "1.2.3".into(),
        sha256: "d".repeat(64),
    }
}

fn target(policy: Policy) -> Target {
    Target {
        selector: Selector {
            side: Side::Client,
            operation: Operation {
                operation: "gatekit/equipment.visibility".into(),
                generation: 1,
            },
            phase: "visibility".into(),
            property: "visible".into(),
            scene: "Dialogue".into(),
            slot: "RangedMainHand".into(),
            view: "Copy".into(),
            policy,
        },
        provider: owner("gatekit/fixture"),
        provider_revision: 1,
        instance: Instance {
            world: 1,
            entity: 2,
            model: 3,
            skeleton: 4,
            generation: 5,
        },
        item: (1 << 53) + 1,
        camera: 7,
    }
}

struct Fixture {
    target: Target,
    current: Snapshot,
    fault: Option<DispatchError>,
    writes: usize,
    reads: Cell<usize>,
    preempt: bool,
}

impl Fixture {
    fn new(policy: Policy, value: Value) -> (Resource, Self) {
        let target = target(policy);
        (
            Resource::new(target.clone()),
            Self {
                target,
                current: Snapshot {
                    value,
                    revision: 14,
                },
                fault: None,
                writes: 0,
                reads: Cell::new(0),
                preempt: false,
            },
        )
    }
}

impl Provider for Fixture {
    fn sample(&self, target: &Target) -> Option<Snapshot> {
        self.reads.set(self.reads.get() + 1);
        (*target == self.target).then(|| self.current.clone())
    }
    fn compare_write(
        &mut self,
        target: &Target,
        before: &Snapshot,
        value: &Value,
    ) -> Result<Snapshot, DispatchError> {
        self.writes += 1;
        if let Some(fault) = self.fault.take() {
            return Err(fault);
        }
        if *target != self.target || *before != self.current {
            return Err(DispatchError::Rejected("Expired resource".into()));
        }
        self.current = Snapshot {
            value: value.clone(),
            revision: before.revision + 1,
        };
        let ack = self.current.clone();
        if self.preempt {
            self.current.revision += 1;
        }
        Ok(ack)
    }
}

fn visibility(round: &mut Round<Fixture>, id: &str, visible: bool) {
    round
        .offer(
            &owner(id),
            &revision(),
            Authority::Propose,
            Proposal::Replace(Value::Flag(visible)),
        )
        .unwrap();
}

fn disagreement(
    resource: &mut Resource,
    provider: &mut Fixture,
    preferences: &Preferences,
    rules: &[Compatibility],
) -> Receipt {
    let mut round = resource
        .begin(provider, vec!["fixture:dialogue".into()])
        .unwrap();
    visibility(&mut round, PROVIDER, true);
    visibility(&mut round, BOW, false);
    round.review(preferences, rules);
    round.commit()
}

#[test]
fn equal_claims_hold_until_the_last_owner_leaves_and_replay_is_pure() {
    let (mut resource, mut provider) = Fixture::new(Policy::Exclusive, Value::Flag(true));
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, PROVIDER, false);
    visibility(&mut round, BOW, false);
    let hidden = round.commit();
    assert_eq!(hidden.decision.accepted, [BOW, PROVIDER]);
    assert_eq!(hidden.observed.as_ref().unwrap().value, Value::Flag(false));
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    assert_eq!(round.baseline().value, Value::Flag(true));
    visibility(&mut round, BOW, false);
    assert!(round.commit().submission.is_none());
    assert_eq!(provider.writes, 1);
    let release = resource.begin(&mut provider, vec![]).unwrap().commit();
    assert_eq!(release.decision.reason, Reason::NoProposals);
    assert_eq!(
        provider.current,
        Snapshot {
            value: Value::Flag(true),
            revision: 16
        }
    );
    let stored = serde_json::to_vec(&hidden).unwrap();
    let copy: Receipt = serde_json::from_slice(&stored).unwrap();
    assert_eq!(copy, hidden);
    assert_eq!(copy.replay(), hidden.decision);
    assert_eq!(provider.writes, 2);
}

#[test]
fn preview_and_package_rules_survive_reordering_but_never_gain_authority() {
    let (mut resource, mut provider) = Fixture::new(Policy::Exclusive, Value::Flag(true));
    let mut prefs = Preferences::default();
    let conflict = disagreement(&mut resource, &mut provider, &prefs, &[]);
    assert_eq!(conflict.decision.reason, Reason::Disagreement);
    assert!(conflict.submission.is_none());
    assert_eq!(conflict.inputs.choices().len(), 3);
    let (choice, preview) = conflict.inputs.preview(Choice::Prefer(BOW.into())).unwrap();
    assert_eq!(preview.value, Some(Value::Flag(false)));
    assert_eq!(provider.writes, 0);
    assert!(
        conflict
            .inputs
            .preview(Choice::Prefer(TRANSFORM.into()))
            .is_err()
    );

    let mut rules = Compatibility::parse("example/compat", revision(), RULE).unwrap();
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, BOW, false);
    visibility(&mut round, PROVIDER, true);
    round.review(&prefs, &rules);
    let result = round.commit();
    assert_eq!(result.decision.reason, Reason::Compatibility);
    assert_eq!(result.decision.accepted, [BOW]);
    assert_eq!(result.decision.value, preview.value);

    let opposite = RULE.replacen(BOW, PROVIDER, 1);
    rules.extend(Compatibility::parse("example/other", revision(), &opposite).unwrap());
    let clash = disagreement(&mut resource, &mut provider, &prefs, &rules);
    assert_eq!(clash.decision.reason, Reason::ConflictingRules);
    assert_eq!(provider.current.value, Value::Flag(true));
    rules.reverse();
    let reversed = disagreement(&mut resource, &mut provider, &prefs, &rules);
    assert_eq!(clash.decision, reversed.decision);
    prefs.remember(choice);
    let selected = disagreement(&mut resource, &mut provider, &prefs, &rules);
    assert_eq!(selected.decision.reason, Reason::Player);
    assert_eq!(selected.decision.value, preview.value);

    let (mut world_resource, mut world) = Fixture::new(Policy::Exclusive, Value::Flag(true));
    world.target.selector.scene = "World".into();
    world.target.camera = 2;
    world_resource.target = world.target.clone();
    let unaffected = disagreement(&mut world_resource, &mut world, &prefs, &rules);
    assert_eq!(unaffected.decision.reason, Reason::Disagreement);
    assert!(unaffected.inputs.preference.is_none() && unaffected.inputs.compatibility.is_empty());
    assert_eq!(world.writes, 0);
    assert!(
        Compatibility::parse("example/compat", revision(), &RULE.replace("^1", "bad")).is_err()
    );
    assert!(
        Compatibility::parse(
            "example/compat",
            revision(),
            &RULE.replacen(BOW, TRANSFORM, 1)
        )
        .is_err()
    );
}

#[test]
fn changing_the_contract_or_participant_invalidates_only_this_preference() {
    let (mut resource, mut provider) = Fixture::new(Policy::Exclusive, Value::Flag(true));
    let rules = Compatibility::parse("example/compat", revision(), RULE).unwrap();
    let mut prefs = Preferences::default();
    let before = disagreement(&mut resource, &mut provider, &prefs, &[]);
    let (choice, _) = before
        .inputs
        .preview(Choice::Prefer(PROVIDER.into()))
        .unwrap();
    prefs.remember(choice);
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, PROVIDER, true);
    let mut update = revision();
    update.sha256 = "b".repeat(64);
    round
        .offer(
            &owner(BOW),
            &update,
            Authority::Propose,
            Proposal::Replace(Value::Flag(false)),
        )
        .unwrap();
    let mut copy = round.review(&prefs, &rules).clone();
    assert_eq!(
        copy.resolve().preference,
        Some(RuleStatus::DifferentRevision)
    );
    assert_eq!(copy.resolve().reason, Reason::Compatibility);
    copy.contributions.get_mut(BOW).unwrap().revision.version = "2.0.0".into();
    assert_eq!(
        copy.resolve().compatibility,
        [RuleStatus::DifferentRevision]
    );
    assert_eq!(copy.resolve().reason, Reason::Disagreement);
    copy.contributions.remove(BOW);
    assert_eq!(
        copy.resolve().preference,
        Some(RuleStatus::DifferentParticipants)
    );
    copy.target.selector.operation.generation += 1;
    assert_eq!(
        copy.resolve().preference,
        Some(RuleStatus::DifferentGeneration)
    );
    assert_eq!(
        copy.resolve().compatibility,
        [RuleStatus::DifferentGeneration]
    );
    copy.target.selector.operation.generation -= 1;
    copy.preference.as_mut().unwrap().policy_version += 1;
    assert_eq!(copy.resolve().preference, Some(RuleStatus::DifferentPolicy));
}

#[test]
fn external_same_value_and_replaced_instances_cannot_inherit_a_lease() {
    let (mut resource, mut provider) = Fixture::new(Policy::Exclusive, Value::Flag(true));
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, BOW, false);
    round.commit();
    provider.current.revision += 1;
    let released = resource.begin(&mut provider, vec![]).unwrap().commit();
    assert!(released.superseded && released.submission.is_none());
    assert_eq!(provider.current.value, Value::Flag(false));

    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, PROVIDER, true);
    round.commit();
    provider.target.instance.generation += 1;
    assert!(resource.begin(&mut provider, vec![]).is_err());
    let mut replacement = Resource::new(provider.target.clone());
    assert!(
        replacement
            .begin(&mut provider, vec![])
            .unwrap()
            .commit()
            .submission
            .is_none()
    );
    assert_eq!(provider.current.value, Value::Flag(true));
}

#[test]
fn refusal_observation_and_unknown_completion_are_distinct() {
    let (mut resource, mut provider) = Fixture::new(Policy::Exclusive, Value::Flag(true));
    provider.fault = Some(DispatchError::Rejected("Phase ended".into()));
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, BOW, false);
    let denied = round.commit();
    assert!(matches!(denied.submission, Some(Submission::Rejected(_))));
    assert_eq!(denied.observed, Some(denied.inputs.before));
    assert_eq!(provider.reads.get(), 2);

    provider.preempt = true;
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, BOW, false);
    let changed = round.commit();
    let Some(Submission::Acknowledged(ack)) = changed.submission else {
        panic!()
    };
    assert!(changed.superseded);
    assert_ne!(ack, changed.observed.unwrap());
    provider.fault = Some(DispatchError::UnknownCompletion("Lost reply".into()));
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, PROVIDER, true);
    let unknown = round.commit();
    assert!(matches!(unknown.submission, Some(Submission::Unknown(_))));
    assert!(unknown.quarantine.is_some());
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    visibility(&mut round, PROVIDER, true);
    assert!(round.commit().submission.is_none());
    assert_eq!(provider.writes, 3);
}

#[test]
fn observers_share_the_same_sample_and_only_an_authorized_veto_can_cancel() {
    let (mut resource, mut provider) = Fixture::new(Policy::Cancellable, Value::Pending);
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    for id in [BOW, PROVIDER] {
        assert_eq!(round.baseline().revision, 14);
        assert!(
            round
                .offer(&owner(id), &revision(), Authority::Observe, Proposal::Veto)
                .is_err()
        );
        round
            .offer(
                &owner(id),
                &revision(),
                Authority::Observe,
                Proposal::Observe,
            )
            .unwrap();
    }
    round
        .offer(
            &owner(TRANSFORM),
            &revision(),
            Authority::Veto,
            Proposal::Veto,
        )
        .unwrap();
    assert!(
        round
            .offer(
                &owner(TRANSFORM),
                &revision(),
                Authority::Veto,
                Proposal::Veto
            )
            .is_err()
    );
    let published = round.commit();
    assert_eq!(provider.reads.get(), 2);
    assert_eq!(published.decision.accepted, [TRANSFORM]);
    assert_eq!(published.decision.reason, Reason::Cancelled);
    assert_eq!(provider.writes, 1);
    provider.current = Snapshot {
        value: Value::Pending,
        revision: 14,
    };
    assert!(resource.begin(&mut provider, vec![]).is_err());
    provider.current.revision = 16;
    let allowed = resource.begin(&mut provider, vec![]).unwrap().commit();
    assert_eq!(allowed.decision.reason, Reason::Allowed);
    assert_eq!(provider.current.value, Value::Flag(false));
    assert_eq!(provider.writes, 2);
}

#[test]
fn membership_conflicts_preserve_unrelated_additions() {
    let mut effective = BTreeSet::new();
    for (key, also_add) in [("Fireball", true), ("Magic Missile", false)] {
        let (mut resource, mut provider) = Fixture::new(
            Policy::Membership { member: key.into() },
            Value::Flag(false),
        );
        let mut round = resource.begin(&mut provider, vec![]).unwrap();
        visibility(&mut round, PROVIDER, true);
        visibility(&mut round, BOW, also_add);
        let result = round.commit();
        if result.decision.value == Some(Value::Flag(true)) {
            effective.insert(key);
        } else {
            assert_eq!(result.decision.reason, Reason::Disagreement);
        }
    }
    assert_eq!(effective, BTreeSet::from(["Fireball"]));
}

#[test]
fn ten_recalculations_always_add_five_millimetres_to_the_original() {
    let (mut resource, mut provider) = Fixture::new(
        Policy::Add {
            unit: "mm".into(),
            min: -50,
            max: 50,
        },
        Value::Integer(0),
    );
    for _ in 0..10 {
        let mut round = resource.begin(&mut provider, vec![]).unwrap();
        assert_eq!(round.baseline().value, Value::Integer(0));
        round
            .offer(
                &owner(TRANSFORM),
                &revision(),
                Authority::Propose,
                Proposal::Delta(5),
            )
            .unwrap();
        assert_eq!(round.commit().decision.value, Some(Value::Integer(5)));
    }
    assert_eq!(provider.writes, 1);
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    for (id, n) in [(BOW, i64::MAX), (PROVIDER, 7), (TRANSFORM, -i64::MAX)] {
        round
            .offer(
                &owner(id),
                &revision(),
                Authority::Propose,
                Proposal::Delta(n),
            )
            .unwrap();
    }
    assert_eq!(round.commit().decision.value, Some(Value::Integer(7)));
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    round
        .offer(
            &owner(TRANSFORM),
            &revision(),
            Authority::Propose,
            Proposal::Delta(51),
        )
        .unwrap();
    assert_eq!(round.commit().decision.reason, Reason::OutOfBounds);
    assert_eq!(provider.current.value, Value::Integer(0));
}

#[test]
fn only_explicit_complete_orders_may_sequence_noncommuting_corrections() {
    let (mut resource, mut provider) = Fixture::new(Policy::Ordered, Value::Steps(vec![]));
    let mut round = resource.begin(&mut provider, vec![]).unwrap();
    for (id, step) in [(BOW, b'X'), (PROVIDER, b'Y')] {
        round
            .offer(
                &owner(id),
                &revision(),
                Authority::Propose,
                Proposal::Step(vec![step]),
            )
            .unwrap();
    }
    let mut prefs = Preferences::default();
    let inputs = round.review(&prefs, &[]);
    assert_eq!(inputs.resolve().reason, Reason::OrderRequired);
    let order = |first: &str, second: &str| Choice::Order(vec![first.into(), second.into()]);
    assert!(inputs.preview(order(BOW, BOW)).is_err());
    let (choice, preview) = inputs.preview(order(PROVIDER, BOW)).unwrap();
    let (_, reverse) = inputs.preview(order(BOW, PROVIDER)).unwrap();
    assert_ne!(preview.value, reverse.value);
    prefs.remember(choice);
    round.review(&prefs, &[]);
    assert_eq!(round.commit().decision, preview);
    assert_eq!(
        provider.current.value,
        Value::Steps(vec![vec![b'Y'], vec![b'X']])
    );
}

#[test]
fn preference_files_are_profile_local_and_reject_stale_writers_and_links() -> std::io::Result<()> {
    use std::fs;
    let output = std::env::current_exe()?.parent().unwrap().to_owned();
    let root = output.join(format!("effect-rules-{}", std::process::id()));
    let _held = gatekit_game::player::hold_route(&output)?;
    fs::create_dir(&root)?;
    let a = root.join("A");
    let b = root.join("B");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    {
        let mut first = Preferences::open(&a)?;
        let mut stale = Preferences::open(&a)?;
        let (mut resource, mut provider) = Fixture::new(Policy::Exclusive, Value::Flag(true));
        let conflict = disagreement(&mut resource, &mut provider, &first, &[]);
        let (choice, expected) = conflict.inputs.preview(Choice::Prefer(BOW.into())).unwrap();
        first.remember(choice);
        first.save()?;
        assert!(stale.save().is_err());
        let mut current = Preferences::open(&a)?;
        assert_eq!(
            disagreement(&mut resource, &mut provider, &current, &[]).decision,
            expected
        );
        assert!(Preferences::open(&b)?.entries().is_empty());
        current.forget(&conflict.inputs.target.selector);
        current.save()?;
        assert!(Preferences::open(&a)?.entries().is_empty());
        let alias = b.join("effect-rules.json");
        fs::hard_link(a.join("effect-rules.json"), &alias)?;
        assert!(Preferences::open(&b).is_err());
        assert!(current.save().is_err());
        fs::remove_file(alias)?;
    }
    fs::remove_file(a.join("effect-rules.json"))?;
    fs::remove_file(a.join("effect-rules.lock"))?;
    fs::remove_dir(a)?;
    fs::remove_dir(b)?;
    fs::remove_dir(root)
}

#[test]
fn registry_dispatch_checks_live_generation_and_phase_before_composition() {
    use crate::contracts::{Activation, Contract, Provider as Service};
    use gatekit_packages::contracts::{Import, Requirements};
    let (_, mut provider) = Fixture::new(Policy::Exclusive, Value::Flag(true));
    let key = provider.target.selector.operation.clone();
    let service = Contract::<Snapshot, bool>::new(key.clone(), Side::Client, "visibility")
        .for_instance()
        .requires(1);
    let mut registry = Registry::new([42; 32]);
    let mut host = Activation::new(
        "gatekit/fixture",
        "1.2.3",
        Requirements {
            exports: vec![key.clone()],
            ..Default::default()
        },
    );
    host.grant(1);
    host.provide(Service::new(&service, 10));
    let bound = registry.activate(host, &mut ()).unwrap();
    provider.target.provider = bound.clone();
    provider.target.provider_revision = 10;
    let mut resource = Resource::new(provider.target.clone());
    let mut context = Context {
        side: Side::Client,
        phase: "visibility".into(),
        epoch: 5,
        rights: 1,
        instance: Some(provider.target.instance),
        revision: provider.current.revision,
    };
    for id in [BOW, PROVIDER] {
        let mut plugin = Activation::new(
            id,
            "1.2.3",
            Requirements {
                imports: vec![Import {
                    operation: key.operation.clone(),
                    generation: key.generation,
                    optional: false,
                    feature: "Bow visibility".into(),
                    source: None,
                }],
                ..Default::default()
            },
        );
        plugin.grant(1);
        plugin.subscribe(&service);
        registry.activate(plugin, &mut ()).unwrap();
    }
    let proposal = |_: &Owner, visible: bool| {
        Ok((
            revision(),
            Authority::Propose,
            Proposal::Replace(Value::Flag(visible)),
        ))
    };
    let batch = registry
        .begin(&bound, &service, context.clone())
        .unwrap()
        .unwrap();
    let round = resource.begin(&mut provider, vec![]).unwrap();
    let collected = batch.collect(round.baseline().clone(), |_, _| Ok(Some(false)));
    context.epoch += 1;
    assert!(matches!(
        round.deliver(&mut registry, collected, &context, proposal),
        Err(Error::WrongPhase)
    ));
    assert_eq!(provider.writes, 0);
    let batch = registry
        .begin(&bound, &service, context.clone())
        .unwrap()
        .unwrap();
    let round = resource.begin(&mut provider, vec![]).unwrap();
    let collected = batch.collect(round.baseline().clone(), |owner, baseline| {
        assert_eq!(baseline.value, Value::Flag(true));
        if owner.package == PROVIDER {
            Err("Handler failed".into())
        } else {
            Ok(Some(false))
        }
    });
    let receipt = round
        .deliver(&mut registry, collected, &context, proposal)
        .unwrap();
    assert_eq!(receipt.inputs.epoch, Some(6));
    assert_eq!(receipt.inputs.failures[0].0.package, PROVIDER);
    assert_eq!(receipt.decision.accepted, [BOW]);
    assert_eq!(provider.current.value, Value::Flag(false));
    assert!(resource.needs_release());
    resource.begin(&mut provider, vec![]).unwrap().commit();
    assert!(!resource.needs_release());
    assert_eq!(provider.current.value, Value::Flag(true));
}

#[test]
fn a_pinned_data_package_can_resolve_a_live_dispute_without_an_entry() -> std::io::Result<()> {
    use gatekit_game::packages;
    use std::fs;
    let output = std::env::current_exe()?.parent().unwrap().to_owned();
    let _held = gatekit_game::player::hold_route(&output)?;
    let root = output.join(format!("compatibility-{}", std::process::id()));
    fs::create_dir(&root)?;
    let manifest = root.join("manifest.toml");
    let rules = root.join("Resolutions.toml");
    fs::write(
        &manifest,
        r#"
manifest_version = 1
id = "example/compatibility"
title = "Dialogue"
description = "Choose Dialogue Bow in dialogue."
author = "Example"
version = "1.0.0"
api = 2
schema = 1
side = "client"
builds = [27290467]
[resources]
resolutions = "Resolutions.toml"
"#,
    )?;
    fs::write(&rules, RULE)?;
    {
        let package = packages::verify(&root)?;
        let mut pin = packages::pin(&package)?;
        let loaded = Compatibility::load(&package, &mut pin)?;
        assert_eq!(loaded[0].revision.sha256, package.sha256);
        assert!(pin.resource(&package.manifest, "resolutions", 5).is_err());
        let (mut resource, mut provider) = Fixture::new(Policy::Exclusive, Value::Flag(true));
        let result = disagreement(
            &mut resource,
            &mut provider,
            &Preferences::default(),
            &loaded,
        );
        assert_eq!(result.decision.reason, Reason::Compatibility);
        assert_eq!(result.decision.accepted, [BOW]);
    }
    fs::remove_file(rules)?;
    fs::remove_file(manifest)?;
    fs::remove_dir(root)
}
