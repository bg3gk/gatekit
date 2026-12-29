use gatekit_host::{
    contracts::Owner,
    ui::{fixture::Menu, registry::*, *},
};

fn owner(generation: u64) -> Owner {
    Owner {
        package: "test/provider".into(),
        generation,
    }
}

fn player(player: u32) -> Access {
    Access {
        owner: Owner {
            package: "test/consumer".into(),
            generation: 1,
        },
        player,
        actions: ["activate".into()].into(),
    }
}

fn cap(player: u32) -> Capability {
    Capability {
        owner: owner(1),
        player,
        surface: "menu".into(),
        authority: Authority::Fixture,
        modes: ["keyboard_mouse".into(), "controller".into()].into(),
        actions: ["activate".into()].into(),
    }
}

fn key(key: &str) -> Selector {
    Selector {
        key: Some(key.into()),
        ..Default::default()
    }
}

fn expected() -> Expected {
    Expected {
        selector: key("mod.journal.panel"),
        state: State::Present,
    }
}

fn session() -> (Registry, Menu) {
    let mut menu = Menu::default();
    let scope = menu.snapshot().unwrap().surface;
    let mut registry = Registry::new(scope.profile, scope.process_instance, scope.build).unwrap();
    registry.register(cap(0)).unwrap();
    registry.update(&owner(1), &mut menu).unwrap();
    (registry, menu)
}

fn request(registry: &mut Registry) -> Result<Request, Failure> {
    let target = registry.snapshot(0, "menu")?.query(&key("mod.journal"))?;
    registry.prepare(&player(0), target, "activate", expected(), 2)
}

fn enqueue(registry: &mut Registry) -> u64 {
    let r = request(registry).unwrap();
    let id = r.id();
    registry.commit(r).unwrap();
    id
}

#[test]
fn active_observations_are_explicit_per_player_and_authority() {
    let (mut registry, menu) = session();
    let fixture = Authority::Fixture;
    let tree = menu.snapshot().unwrap();
    assert_eq!(registry.active(0, fixture).unwrap_err(), Failure::Missing);
    registry.publish_active(&owner(1), tree.clone()).unwrap();
    assert_eq!(registry.active(0, fixture).unwrap().surface, tree.surface);
    assert_eq!(registry.active(1, fixture).unwrap_err(), Failure::Missing);
    assert_eq!(
        registry.active(0, Authority::Engine).unwrap_err(),
        Failure::Missing
    );

    let mut other = tree.clone();
    other.surface.surface = "popup".into();
    registry
        .register(Capability {
            surface: "popup".into(),
            ..cap(0)
        })
        .unwrap();
    registry.publish_active(&owner(1), other.clone()).unwrap();
    assert_eq!(registry.active(0, fixture).unwrap_err(), Failure::Ambiguous);
    registry.publish(&owner(1), tree.clone()).unwrap();
    assert_eq!(registry.active(0, fixture).unwrap().surface, other.surface);
    registry.close(&owner(1), &other.surface, 2).unwrap();
    assert_eq!(registry.active(0, fixture).unwrap_err(), Failure::Missing);
    assert_eq!(
        registry.publish_active(&owner(1), other),
        Err(Failure::Stale)
    );
    registry.publish_active(&owner(1), tree).unwrap();
    registry.unload(&owner(1), 3);
    assert_eq!(registry.active(0, fixture).unwrap_err(), Failure::Missing);
}

#[test]
fn synchronous_provider_observes_a_later_revision_and_isolates_players() {
    let (mut registry, mut menu) = session();
    registry.register(cap(1)).unwrap();
    let mut other = Menu::default();
    other.player = 1;
    registry.update(&owner(1), &mut other).unwrap();
    let handle = registry
        .snapshot(0, "menu")
        .unwrap()
        .query(&key("mod.journal"))
        .unwrap();
    assert_eq!(
        registry
            .prepare(&player(1), handle, "activate", expected(), 1)
            .unwrap_err(),
        Failure::Stale
    );
    let id = enqueue(&mut registry);
    let duplicate = request(&mut registry).unwrap();
    assert_eq!(registry.commit(duplicate), Err(Failure::Busy));
    registry.update(&owner(1), &mut other).unwrap();
    assert_eq!(
        registry.ticket(&player(0), id).unwrap().events(),
        &[(1, Outcome::Accepted)]
    );
    assert_eq!(
        registry.ticket(&player(1), id).unwrap_err(),
        Failure::Missing
    );
    registry.update(&owner(1), &mut menu).unwrap();
    registry.update(&owner(1), &mut menu).unwrap();
    assert_eq!(
        registry.ticket(&player(0), id).unwrap().events().last(),
        Some(&(1, Outcome::Applied))
    );
    menu.advance();
    registry.update(&owner(1), &mut menu).unwrap();
    assert_eq!(
        registry.ticket(&player(0), id).unwrap().events(),
        &[
            (1, Outcome::Accepted),
            (1, Outcome::Dispatched),
            (1, Outcome::Applied),
            (2, Outcome::Observed)
        ]
    );
    assert_eq!(
        request(&mut registry).unwrap_err(),
        Failure::AlreadySatisfied
    );
    other.advance();
    assert_eq!(
        other.snapshot().unwrap().query(&key("mod.journal.panel")),
        Err(Failure::Missing)
    );
}

#[test]
fn replacement_requires_fresh_authority_and_invalidates_even_identical_controls() {
    let (mut registry, mut menu) = session();
    assert_eq!(registry.register(cap(0)), Err(Failure::Ambiguous));
    let stale = request(&mut registry).unwrap();
    let id = enqueue(&mut registry);
    registry.unload(&owner(1), 1);
    assert_eq!(registry.register(cap(0)), Err(Failure::Stale));
    let mut replacement = cap(0);
    replacement.owner = owner(2);
    registry.register(replacement).unwrap();
    registry.update(&owner(2), &mut menu).unwrap();
    assert_eq!(registry.commit(stale), Err(Failure::Stale));
    assert_eq!(
        registry.ticket(&player(0), id).unwrap().events().last(),
        Some(&(1, Outcome::Failed(Failure::Cancelled)))
    );
    assert_eq!(registry.update(&owner(1), &mut menu), Err(Failure::Stale));
    let pending = request(&mut registry).unwrap();
    registry.unload(&player(0).owner, 2);
    assert_eq!(registry.commit(pending), Err(Failure::Stale));
    assert_eq!(request(&mut registry).unwrap_err(), Failure::Stale);
    let (mut separate, _) = session();
    let pending = request(&mut separate).unwrap();
    let (mut third, _) = session();
    assert_eq!(third.commit(pending), Err(Failure::Stale));
}

#[test]
fn mode_changes_close_and_rebuild_cancel_or_expire_instead_of_retargeting() {
    let (mut registry, mut menu) = session();
    let id = enqueue(&mut registry);
    menu.mode = "controller".into();
    assert_eq!(registry.update(&owner(1), &mut menu), Err(Failure::Stale));
    menu.generation += 1;
    registry.update(&owner(1), &mut menu).unwrap();
    assert_eq!(
        registry.ticket(&player(0), id).unwrap().events().last(),
        Some(&(1, Outcome::Failed(Failure::Cancelled)))
    );
    let id = enqueue(&mut registry);
    menu.revision += 1;
    registry.update(&owner(1), &mut menu).unwrap();
    assert_eq!(
        registry.ticket(&player(0), id).unwrap().events().last(),
        Some(&(1, Outcome::Failed(Failure::Stale)))
    );
    let surface = menu.snapshot().unwrap().surface;
    registry.close(&owner(1), &surface, 1).unwrap();
    assert_eq!(registry.update(&owner(1), &mut menu), Err(Failure::Stale));
    menu.generation += 1;
    registry.update(&owner(1), &mut menu).unwrap();
    assert_eq!(registry.close(&owner(1), &surface, 1), Err(Failure::Stale));
    menu.advance();
    assert_eq!(
        menu.snapshot().unwrap().query(&key("mod.journal.panel")),
        Err(Failure::Missing)
    );
}

#[test]
fn effective_scope_and_action_authority_cannot_be_forged_by_a_node() {
    let (mut registry, menu) = session();
    for field in ["profile", "process", "build"] {
        let mut tree = menu.snapshot().unwrap();
        match field {
            "profile" => tree.surface.profile.push('x'),
            "process" => tree.surface.process_instance.push('x'),
            _ => tree.surface.build.push('x'),
        }
        assert_eq!(registry.publish(&owner(1), tree), Err(Failure::Stale));
    }
    let mut asset = cap(1);
    asset.authority = Authority::StaticAsset;
    assert!(matches!(
        registry.register(asset),
        Err(Failure::Unsupported(_))
    ));
    let mut tree = menu.snapshot().unwrap();
    tree.authority = Authority::Engine;
    assert_eq!(
        registry.publish(&owner(1), tree.clone()),
        Err(Failure::InvalidTree)
    );
    let mut undeclared = menu.snapshot().unwrap();
    undeclared.surface.input_mode = "foreign".into();
    undeclared.surface.generation += 1;
    assert_eq!(
        registry.publish(&owner(1), undeclared),
        Err(Failure::InvalidTree)
    );
    let mut nodes = tree.nodes().cloned().collect::<Vec<_>>();
    nodes[3].actions.insert("delete".into());
    let make =
        |nodes| Snapshot::new(tree.surface.clone(), 2, 1, Authority::Fixture, None, nodes).unwrap();
    assert_eq!(
        registry.publish(&owner(1), make(nodes.clone())),
        Err(Failure::InvalidTree)
    );
    nodes[3].actions.remove("delete");
    nodes[2].enabled = Some(false);
    registry.publish(&owner(1), make(nodes)).unwrap();
    assert_eq!(request(&mut registry).unwrap_err(), Failure::Disabled);
    let mut read_only = player(0);
    read_only.actions.clear();
    let target = registry
        .snapshot(0, "menu")
        .unwrap()
        .query(&key("base.settings"))
        .unwrap();
    assert!(matches!(
        registry.prepare(&read_only, target, "activate", expected(), 2),
        Err(Failure::Unsupported(_))
    ));
}

#[test]
fn dispatched_timeout_is_indeterminate_and_never_retried() {
    let (mut registry, menu) = session();
    let surface = menu.snapshot().unwrap().surface;
    let first = enqueue(&mut registry);
    assert!(registry.dispatch(&owner(1), &surface, 4).unwrap().is_none());
    assert_eq!(
        registry.ticket(&player(0), first).unwrap().events().last(),
        Some(&(4, Outcome::Failed(Failure::Expired)))
    );
    assert_eq!(
        registry.snapshot(0, "menu").unwrap().frame,
        1,
        "Polling must not refresh a sample"
    );
    let id = enqueue(&mut registry);
    let dispatch = registry.dispatch(&owner(1), &surface, 5).unwrap().unwrap();
    assert!(registry.dispatch(&owner(1), &surface, 6).unwrap().is_none());
    assert!(registry.dispatch(&owner(1), &surface, 7).unwrap().is_none());
    assert!(matches!(
        registry.ticket(&player(0), id).unwrap().events().last(),
        Some((7, Outcome::Failed(Failure::UnknownCompletion(_))))
    ));
    assert_eq!(
        registry.acknowledge(&owner(1), dispatch, 7, Ok(())),
        Err(Failure::Stale)
    );
    let again = request(&mut registry).unwrap();
    assert!(matches!(
        registry.commit(again),
        Err(Failure::UnknownCompletion(_))
    ));
}

#[test]
fn only_the_ui_thread_can_dispatch_and_history_is_bounded() {
    let (mut registry, menu) = session();
    let surface = menu.snapshot().unwrap().surface;
    let first = enqueue(&mut registry);
    std::thread::scope(|threads| {
        threads
            .spawn(|| {
                assert_eq!(
                    registry.dispatch(&owner(1), &surface, 1).unwrap_err(),
                    Failure::WrongThread
                );
                assert_eq!(
                    registry.publish(&owner(1), menu.snapshot().unwrap()),
                    Err(Failure::WrongThread)
                );
            })
            .join()
            .unwrap();
    });
    let (mut other, _) = session();
    enqueue(&mut other);
    let foreign = other.dispatch(&owner(1), &surface, 1).unwrap().unwrap();
    let delivery = registry.dispatch(&owner(1), &surface, 1).unwrap().unwrap();
    assert_eq!(
        registry.acknowledge(&owner(1), foreign, 1, Ok(())),
        Err(Failure::Stale)
    );
    registry
        .acknowledge(&owner(1), delivery, 1, Err(Failure::Busy))
        .unwrap();
    for frame in 2..=65 {
        enqueue(&mut registry);
        let dispatch = registry
            .dispatch(&owner(1), &surface, frame)
            .unwrap()
            .unwrap();
        registry
            .acknowledge(&owner(1), dispatch, frame, Err(Failure::Busy))
            .unwrap();
    }
    assert_eq!(
        registry.ticket(&player(0), first).unwrap_err(),
        Failure::Missing
    );
    assert_eq!(
        registry
            .ticket(&player(0), first + 1)
            .unwrap()
            .events()
            .last(),
        Some(&(2, Outcome::Failed(Failure::Busy)))
    );
}

fn dispatched() -> (Registry, Dispatch) {
    let (mut registry, menu) = session();
    let id = enqueue(&mut registry);
    let surface = menu.snapshot().unwrap().surface;
    let delivery = registry.dispatch(&owner(1), &surface, 1).unwrap().unwrap();
    assert_eq!(delivery.id, id);
    assert_eq!(registry.ticket(&player(0), id).unwrap().deadline(), 3);
    (registry, delivery)
}

fn opened() -> Snapshot {
    let mut menu = Menu::default();
    let target = menu.snapshot().unwrap().query(&key("mod.journal")).unwrap();
    menu.apply_checked(&target, "activate").unwrap();
    menu.advance();
    let tree = menu.snapshot().unwrap();
    assert_eq!(tree.revision, 2);
    tree.query(&key("mod.journal.panel")).unwrap();
    tree
}

fn events(registry: &Registry, id: u64) -> &[(u64, Outcome)] {
    registry.ticket(&player(0), id).unwrap().events()
}

fn assert_confirmed(registry: &Registry, id: u64, applied: u64, observed: u64) {
    assert_eq!(
        registry.ticket(&player(0), id).unwrap().observed_sample(),
        Some(2)
    );
    assert_eq!(
        events(registry, id),
        &[
            (1, Outcome::Accepted),
            (1, Outcome::Dispatched),
            (applied, Outcome::Applied),
            (observed, Outcome::Observed),
        ]
    );
}

#[test]
fn either_order_confirms_once_without_republishing() {
    for early in [false, true] {
        let (mut registry, delivery) = dispatched();
        let id = delivery.id;
        let surface = delivery.target.surface().clone();
        let ack = if early { 2 } else { 1 };
        if early {
            registry.publish(&owner(1), opened()).unwrap();
            assert_eq!(
                events(&registry, id).last(),
                Some(&(1, Outcome::Dispatched))
            );
            registry
                .snapshot(0, "menu")
                .unwrap()
                .query(&key("mod.journal.panel"))
                .unwrap();
        }
        registry
            .acknowledge(&owner(1), delivery, ack, Ok(()))
            .unwrap();
        if !early {
            registry.publish(&owner(1), opened()).unwrap();
        }
        assert!(registry.dispatch(&owner(1), &surface, 4).unwrap().is_none());
        assert_confirmed(&registry, id, ack, 2);
    }
}

#[test]
fn repeated_publication_cannot_add_a_second_confirmation() {
    let (mut registry, delivery) = dispatched();
    let id = delivery.id;
    registry.publish(&owner(1), opened()).unwrap();
    registry
        .acknowledge(&owner(1), delivery, 2, Ok(()))
        .unwrap();
    assert_confirmed(&registry, id, 2, 2);
    registry.publish(&owner(1), opened()).unwrap();
    assert_confirmed(&registry, id, 2, 2);
}

#[test]
fn transient_match_survives_without_replacing_the_current_tree() {
    let (mut registry, delivery) = dispatched();
    let id = delivery.id;
    registry.publish_active(&owner(1), opened()).unwrap();
    let mut repeated = opened();
    repeated.frame = 3;
    registry.publish(&owner(1), repeated).unwrap();
    let mut closed = Menu::default().snapshot().unwrap();
    closed.revision = 3;
    closed.frame = 3;
    registry.publish(&owner(1), closed).unwrap();
    registry
        .acknowledge(&owner(1), delivery, 3, Ok(()))
        .unwrap();
    assert_confirmed(&registry, id, 3, 3);
    let current = registry.snapshot(0, "menu").unwrap();
    assert_eq!(current.revision, 3);
    assert_eq!(
        current.query(&key("mod.journal.panel")),
        Err(Failure::Missing)
    );
}

fn assert_blocked(registry: &mut Registry) {
    let retry = request(registry).unwrap();
    let result = registry.commit(retry);
    assert!(
        matches!(result, Err(Failure::UnknownCompletion(_))),
        "{result:?}"
    );
}

#[test]
fn late_success_without_a_deadline_check_is_indeterminate() {
    let (mut registry, delivery) = dispatched();
    let id = delivery.id;
    registry
        .acknowledge(&owner(1), delivery, 4, Ok(()))
        .unwrap();
    let log = events(&registry, id);
    assert!(
        matches!(
            log.last(),
            Some((4, Outcome::Failed(Failure::UnknownCompletion(_))))
        ),
        "{log:?}"
    );
}

#[test]
fn both_deadline_orders_block_only_the_affected_generation() {
    for check_first in [false, true] {
        let (mut registry, delivery) = dispatched();
        let id = delivery.id;
        let surface = delivery.target.surface().clone();
        if check_first {
            assert!(registry.dispatch(&owner(1), &surface, 4).unwrap().is_none());
        }
        let reply = registry.acknowledge(&owner(1), delivery, 4, Ok(()));
        assert_eq!(
            reply,
            if check_first {
                Err(Failure::Stale)
            } else {
                Ok(())
            }
        );
        assert_blocked(&mut registry);
        assert!(registry.dispatch(&owner(1), &surface, 4).unwrap().is_none());
        assert!(matches!(
            events(&registry, id),
            [
                (1, Outcome::Accepted),
                (1, Outcome::Dispatched),
                (4, Outcome::Failed(Failure::UnknownCompletion(_)))
            ]
        ));

        let mut other = Menu::default().snapshot().unwrap();
        other.surface.surface = "popup".into();
        registry
            .register(Capability {
                surface: "popup".into(),
                ..cap(0)
            })
            .unwrap();
        registry.publish(&owner(1), other).unwrap();
        let target = registry
            .snapshot(0, "popup")
            .unwrap()
            .query(&key("mod.journal"))
            .unwrap();
        let independent = registry
            .prepare(&player(0), target, "activate", expected(), 2)
            .unwrap();
        registry.commit(independent).unwrap();
        let mut fresh = Menu::default().snapshot().unwrap();
        fresh.surface.generation += 1;
        registry.publish(&owner(1), fresh).unwrap();
        enqueue(&mut registry);
    }
}

#[test]
fn both_facts_must_arrive_by_the_last_inclusive_update() {
    for (sample, ack) in [(3, 3), (2, 4), (4, 3)] {
        let (mut registry, delivery) = dispatched();
        let id = delivery.id;
        let mut tree = opened();
        tree.frame = sample;
        if sample <= ack {
            registry.publish(&owner(1), tree.clone()).unwrap();
        }
        registry
            .acknowledge(&owner(1), delivery, ack, Ok(()))
            .unwrap();
        if sample > ack {
            registry.publish(&owner(1), tree).unwrap();
        }
        let ticket = registry.ticket(&player(0), id).unwrap();
        if sample == 3 && ack == 3 {
            assert_eq!(ticket.events().last(), Some(&(3, Outcome::Observed)));
            assert_eq!(ticket.observed_sample(), Some(3));
        } else {
            assert!(matches!(
                ticket.events().last(),
                Some((4, Outcome::Failed(Failure::UnknownCompletion(_))))
            ));
            assert_eq!(ticket.observed_sample(), None);
            let mut closed = Menu::default().snapshot().unwrap();
            closed.frame = 4;
            closed.revision = 3;
            registry.publish(&owner(1), closed).unwrap();
            assert_blocked(&mut registry);
        }
    }
}

#[test]
fn deadline_is_inclusive_but_applied_without_observation_blocks_retry() {
    for publish in [false, true] {
        let (mut registry, delivery) = dispatched();
        let id = delivery.id;
        let surface = delivery.target.surface().clone();
        registry
            .acknowledge(&owner(1), delivery, 3, Ok(()))
            .unwrap();
        assert_eq!(events(&registry, id).last(), Some(&(3, Outcome::Applied)));
        if publish {
            let mut tree = Menu::default().snapshot().unwrap();
            tree.frame = 4;
            registry.publish(&owner(1), tree).unwrap();
        } else {
            assert!(registry.dispatch(&owner(1), &surface, 4).unwrap().is_none());
        }
        assert!(matches!(
            events(&registry, id).last(),
            Some((4, Outcome::Failed(Failure::UnknownCompletion(_))))
        ));
        assert_blocked(&mut registry);
    }
}

#[test]
fn a_match_before_dispatch_invalidates_the_queued_target() {
    let (mut registry, menu) = session();
    let id = enqueue(&mut registry);
    registry.publish(&owner(1), opened()).unwrap();
    let surface = menu.snapshot().unwrap().surface;
    assert!(registry.dispatch(&owner(1), &surface, 2).unwrap().is_none());
    assert_eq!(
        events(&registry, id),
        &[(1, Outcome::Accepted), (2, Outcome::Failed(Failure::Stale))]
    );
}

fn publish_popup(registry: &mut Registry) {
    registry
        .register(Capability {
            surface: "popup".into(),
            ..cap(0)
        })
        .unwrap();
    let mut popup = opened();
    popup.surface.surface = "popup".into();
    registry.publish(&owner(1), popup).unwrap();
}

#[test]
fn neighbouring_success_before_close_cannot_follow_a_reopened_surface() {
    let (mut registry, delivery) = dispatched();
    let id = delivery.id;
    let old = delivery.target.clone();
    publish_popup(&mut registry);
    assert_eq!(
        events(&registry, id).last(),
        Some(&(1, Outcome::Dispatched))
    );
    registry.close(&owner(1), old.surface(), 2).unwrap();
    let mut fresh = Menu::default().snapshot().unwrap();
    fresh.surface.generation += 1;
    fresh.frame = 2;
    registry.publish(&owner(1), fresh).unwrap();
    assert_eq!(
        events(&registry, id).last(),
        Some(&(2, Outcome::Failed(Failure::Cancelled)))
    );
    assert_eq!(
        registry.acknowledge(&owner(1), delivery, 2, Ok(())),
        Err(Failure::Stale)
    );
    assert_eq!(
        registry
            .prepare(&player(0), old, "activate", expected(), 2)
            .unwrap_err(),
        Failure::Stale
    );
}

#[test]
fn only_the_target_can_confirm_an_applied_action() {
    let (mut registry, delivery) = dispatched();
    let id = delivery.id;
    registry
        .acknowledge(&owner(1), delivery, 1, Ok(()))
        .unwrap();
    publish_popup(&mut registry);
    assert_eq!(events(&registry, id).last(), Some(&(1, Outcome::Applied)));
    registry.publish(&owner(1), opened()).unwrap();
    assert_confirmed(&registry, id, 1, 2);
}

#[test]
fn unrelated_or_rejected_publications_cannot_seed_a_confirmation() {
    let (mut registry, delivery) = dispatched();
    let id = delivery.id;
    publish_popup(&mut registry);
    registry.register(cap(1)).unwrap();
    let mut other = opened();
    other.surface.player = 1;
    registry.publish(&owner(1), other).unwrap();
    assert_eq!(registry.publish(&owner(2), opened()), Err(Failure::Stale));
    let mut newer = Menu::default().snapshot().unwrap();
    newer.revision = 3;
    newer.frame = 2;
    registry.publish(&owner(1), newer).unwrap();
    assert_eq!(registry.publish(&owner(1), opened()), Err(Failure::Stale));
    let mut conflicting = opened();
    conflicting.revision = 3;
    assert_eq!(
        registry.publish(&owner(1), conflicting),
        Err(Failure::InvalidTree)
    );
    registry
        .acknowledge(&owner(1), delivery, 2, Ok(()))
        .unwrap();
    assert_eq!(events(&registry, id).last(), Some(&(2, Outcome::Applied)));
}

#[test]
fn a_matching_publication_cannot_override_rejection_or_cancellation() {
    for end in [
        "reject",
        "close",
        "replace",
        "unload provider",
        "unload caller",
    ] {
        let (mut registry, delivery) = dispatched();
        let id = delivery.id;
        registry.publish(&owner(1), opened()).unwrap();
        let failure = if end == "reject" {
            registry
                .acknowledge(&owner(1), delivery, 2, Err(Failure::Busy))
                .unwrap();
            Failure::Busy
        } else {
            match end {
                "close" => registry
                    .close(&owner(1), delivery.target.surface(), 2)
                    .unwrap(),
                "replace" => {
                    let mut fresh = opened();
                    fresh.surface.generation += 1;
                    registry.publish(&owner(1), fresh).unwrap();
                }
                "unload provider" => registry.unload(&owner(1), 2),
                "unload caller" => registry.unload(&player(0).owner, 2),
                _ => unreachable!(),
            }
            assert_eq!(
                registry.acknowledge(&owner(1), delivery, 3, Ok(())),
                Err(Failure::Stale)
            );
            Failure::Cancelled
        };
        assert_eq!(
            registry.ticket(&player(0), id).unwrap().observed_sample(),
            None
        );
        assert_eq!(
            events(&registry, id),
            &[
                (1, Outcome::Accepted),
                (1, Outcome::Dispatched),
                (2, Outcome::Failed(failure))
            ],
            "{end}"
        );
    }
}
