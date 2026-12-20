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
