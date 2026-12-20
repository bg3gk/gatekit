use gatekit_host::ui::{fixture::Menu, *};
use std::collections::BTreeSet;

#[path = "../examples/mod-menu/command.rs"]
mod command;

fn open_menu(view: &mut PackageView<'_>) -> Result<PackageResult, Failure> {
    command::open_journal(view.snapshot())
}
fn inspect_menu(view: &mut PackageView<'_>) -> Result<PackageResult, Failure> {
    Ok(PackageResult::Inspection(
        view.snapshot().surface.surface.clone(),
    ))
}
fn wait(mode: &str, surface: Option<&str>, generation: Option<u64>, frames: u32) -> PackageResult {
    PackageResult::WaitActive(ActiveRequest {
        mode: mode.to_owned(),
        surface: surface.map(str::to_owned),
        generation,
        frames,
    })
}

#[test]
fn scoped_enumeration_rejects_unknown_properties() {
    let menu = Menu::default();
    let base = menu.snapshot().unwrap();
    let mut nodes: Vec<_> = base.nodes().cloned().collect();
    for n in &mut nodes {
        if n.role == "Button" {
            n.key = Some("shared.name".into());
            n.command = Some("CustomEvent".into());
            n.command_parameter = Some("Open".into());
            n.text = Some("Open".into());
        }
    }
    let tree = Snapshot::new(base.surface, 1, 1, Authority::Fixture, None, nodes).unwrap();
    let group = tree.query(&key("mod.tools")).unwrap();
    let root = tree.query(&key("base.menu")).unwrap();
    assert_eq!(tree.children(&root).unwrap().len(), 2);
    assert_eq!(tree.descendants(&root).unwrap().len(), 3);
    let both = Selector {
        command: Some("CustomEvent".into()),
        command_parameter: Some("Open".into()),
        ..Default::default()
    };
    assert_eq!(tree.find_all(&both).unwrap().len(), 2);
    assert_eq!(tree.query(&both), Err(Failure::Ambiguous));
    let child = Selector {
        within: Some(group.id()),
        text: Some("Open".into()),
        enabled: Some(true),
        visible: Some(true),
        ..both
    };
    assert_eq!(tree.query(&child).unwrap().id(), 4);
    assert_eq!(
        tree.query(&Selector {
            selected: Some(false),
            ..child
        }),
        Err(Failure::UnknownProperty("selected"))
    );
    let candidates = tree.find_all(&key("shared.name")).unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(tree.query(&key("shared.name")), Err(Failure::Ambiguous));
    assert_eq!(
        tree.inspect(&candidates[1])
            .unwrap()
            .command_parameter
            .as_deref(),
        Some("Open")
    );
    assert!(serde_json::from_str::<Selector>(r#"{"misspelled":true}"#).is_err());
}

#[test]
fn a_package_cannot_dispatch_a_valid_handle_from_another_surface() {
    struct TwoMenus(Menu, Menu);
    impl Adapter for TwoMenus {
        fn snapshot(&self) -> Result<Snapshot, Failure> {
            self.0.snapshot()
        }
        fn snapshot_for(&self, surface: &Surface) -> Result<Snapshot, Failure> {
            if surface.player == self.0.player {
                self.0.snapshot()
            } else {
                self.1.snapshot()
            }
        }
        fn apply_checked(&mut self, _: &Handle, _: &str) -> Result<(), Failure> {
            panic!("foreign action reached dispatch")
        }
    }
    let mut adapter = TwoMenus(Menu::default(), Menu::default());
    adapter.1.player += 1;
    let foreign = adapter.1.snapshot().unwrap();
    let current = adapter.0.snapshot().unwrap();
    let mut session = PackageSession::new("menu".into(), 1, BTreeSet::from(["activate".into()]));
    assert!(matches!(
        session.run_on(&mut adapter, &current.surface, |_| command::open_journal(
            &foreign
        )),
        Err(Failure::Stale)
    ));
    assert!(session.ticket(1).is_none());
    assert!(matches!(
        session.run_on(&mut adapter, &foreign.surface, open_menu),
        Err(Failure::Stale)
    ));
}

#[test]
fn scoped_catalogue_and_active_transition_watch() {
    struct Surfaces {
        menu: Menu,
    }
    impl Adapter for Surfaces {
        fn snapshot(&self) -> Result<Snapshot, Failure> {
            self.menu.snapshot()
        }
        fn active_surface(&self, player: u32) -> Result<Snapshot, Failure> {
            self.menu.active_surface(player)
        }
        fn surfaces(&self, player: u32) -> Result<Vec<Surface>, Failure> {
            let mut list = self.menu.surfaces(player)?;
            if let Some(current) = list.first().cloned() {
                list.push(Surface {
                    player: current.player + 1,
                    ..current.clone()
                });
                list.push(Surface {
                    input_mode: "other".into(),
                    ..current.clone()
                });
                list.push(Surface {
                    profile: "foreign".into(),
                    ..current.clone()
                });
                list.push(Surface {
                    process_instance: "foreign".into(),
                    ..current.clone()
                });
                list.push(Surface {
                    build: "foreign".into(),
                    ..current.clone()
                });
                list.push(Surface {
                    surface: "addon".into(),
                    ..current
                });
            }
            Ok(list)
        }
        fn apply_checked(&mut self, _: &Handle, _: &str) -> Result<(), Failure> {
            panic!("read-only watch dispatched")
        }
    }
    let mut adapter = Surfaces {
        menu: Menu::default(),
    };
    let mut session = PackageSession::new("watcher".into(), 1, BTreeSet::new());
    assert!(matches!(session.run(&mut adapter, |view| {
            let surfaces = view.surfaces();
            assert_eq!(surfaces.len(), 2);
            Ok(PackageResult::Inspection(surfaces[1].surface.clone()))
        }),
        Ok(PackageStep::Inspection(s)) if s=="addon"));
    let watch = |_: &mut PackageView<'_>| Ok(wait("gamepad", Some("menu"), Some(2), 5));
    let PackageStep::Watch(id) = session.run(&mut adapter, watch).unwrap() else {
        panic!()
    };
    session.poll_active(&adapter);
    assert_eq!(session.watch(id).unwrap().state(), &WatchState::Pending);
    adapter.menu.advance();
    adapter.menu.mode = "gamepad".into();
    session.poll_active(&adapter); // The input mode alone does not satisfy the observed generation.
    assert_eq!(session.watch(id).unwrap().state(), &WatchState::Pending);
    adapter.menu.generation = 2;
    adapter.menu.advance();
    session.poll_active(&adapter);
    assert_eq!(
        session.watch(id).unwrap().state(),
        &WatchState::ModeTransitionObserved
    );
    assert_eq!(session.watch(id).unwrap().observation().unwrap().0, 3);
    let PackageStep::Watch(second) = session.run(&mut adapter, watch).unwrap() else {
        panic!()
    };
    assert_eq!(
        session.watch(second).unwrap().state(),
        &WatchState::AlreadyActive
    );
}

#[test]
fn incomplete_dispatch_remains_unknown_and_prevents_second_submission() {
    struct Interrupted {
        calls: u32,
        menu: Menu,
    }
    impl Adapter for Interrupted {
        fn snapshot(&self) -> Result<Snapshot, Failure> {
            self.menu.snapshot()
        }
        fn apply_checked(&mut self, _: &Handle, _: &str) -> Result<(), Failure> {
            self.calls += 1;
            Err(Failure::UnknownCompletion("provider history lost".into()))
        }
    }
    let mut adapter = Interrupted {
        calls: 0,
        menu: Menu::default(),
    };
    let mut session = PackageSession::new("mod".into(), 1, BTreeSet::from(["activate".into()]));
    let PackageStep::Ticket(id) = session.run(&mut adapter, open_menu).unwrap() else {
        panic!()
    };
    assert!(matches!(
        session.ticket(id).unwrap().events().last(),
        Some((_, Outcome::Failed(Failure::UnknownCompletion(_))))
    ));
    assert!(matches!(
        session.run(&mut adapter, open_menu),
        Err(Failure::UnknownCompletion(_))
    ));
    assert_eq!(adapter.calls, 1);
    assert!(matches!(
        session.run(&mut adapter, inspect_menu),
        Ok(PackageStep::Inspection(_))
    ));
}

#[test]
fn teardown_cancels_all_pending_and_revokes_package_access() {
    let mut menu = Menu::default();
    let mut session = PackageSession::new("overlay".into(), 7, BTreeSet::from(["activate".into()]));
    let PackageStep::Ticket(id) = session.run(&mut menu, open_menu).unwrap() else {
        panic!("expected ticket")
    };
    assert_eq!(session.ticket(id).unwrap().package(), "overlay@7");
    session.unload(menu.frame);
    assert!(matches!(
        session.run(&mut menu, open_menu),
        Err(Failure::Cancelled)
    ));
    menu.advance();
    session.observe(&menu.snapshot().unwrap());
    let ticket = session.take_finished(id).unwrap();
    assert_eq!(
        ticket.events().last().unwrap().1,
        Outcome::Failed(Failure::Cancelled)
    );
}

#[test]
fn retirement_blocks_redispatch_on_stale_catalogue_and_allows_fresh_generation() {
    let mut menu = Menu::default();
    let stale = menu.snapshot().unwrap().surface;
    let mut session = PackageSession::new("mod".into(), 1, BTreeSet::from(["activate".into()]));
    session.run(&mut menu, inspect_menu).unwrap();
    session.retire(&stale, menu.frame);
    assert!(matches!(
        session.run(&mut menu, open_menu),
        Err(Failure::Stale)
    ));
    menu.advance();
    assert_eq!(
        menu.snapshot().unwrap().query(&key("mod.journal.panel")),
        Err(Failure::Missing)
    );
    menu.player += 1;
    assert!(matches!(
        session.run(&mut menu, open_menu),
        Err(Failure::Stale)
    ));
    menu.player = stale.player;
    menu.generation += 1;
    assert!(matches!(
        session.run(&mut menu, open_menu),
        Ok(PackageStep::Ticket(_))
    ));
}

#[test]
fn active_watch_skips_retired_generations_and_unload_cancels_pending() {
    let mut menu = Menu::default();
    let baseline = menu.snapshot().unwrap().surface;
    let mut session = PackageSession::new("observer".into(), 1, BTreeSet::new());
    let request = |_: &mut PackageView<'_>| Ok(wait("gamepad", Some("menu"), None, 4));
    let PackageStep::Watch(id) = session.run(&mut menu, request).unwrap() else {
        panic!()
    };
    session.retire(&baseline, menu.frame);
    menu.mode = "gamepad".into();
    menu.generation = 2;
    menu.advance();
    session.retire(&menu.snapshot().unwrap().surface, menu.frame);
    session.poll_active(&menu);
    assert_eq!(session.watch(id).unwrap().state(), &WatchState::Pending);
    assert!(session.watch(id).unwrap().observation().is_none());
    menu.generation += 1;
    menu.advance();
    session.poll_active(&menu);
    let completed = session.take_finished_watch(id).unwrap();
    assert_eq!(completed.state(), &WatchState::ModeTransitionObserved);
    assert_eq!(completed.observation().unwrap().1.generation, 3);

    let request = |_: &mut PackageView<'_>| Ok(wait("keyboard_mouse", None, None, 4));
    let PackageStep::Watch(id) = session.run(&mut menu, request).unwrap() else {
        panic!()
    };
    session.unload(menu.frame);
    menu.mode = "keyboard_mouse".into();
    menu.advance();
    session.poll_active(&menu);
    assert_eq!(
        session.take_finished_watch(id).unwrap().state(),
        &WatchState::Failed(Failure::Cancelled)
    );
}

#[test]
fn reused_node_id_under_a_changed_parent_cannot_dispatch_an_old_handle() {
    struct Replaced {
        current: Snapshot,
        called: bool,
    }
    impl Adapter for Replaced {
        fn snapshot(&self) -> Result<Snapshot, Failure> {
            Ok(self.current.clone())
        }
        fn apply_checked(&mut self, h: &Handle, _: &str) -> Result<(), Failure> {
            self.current.inspect(h)?;
            self.called = true;
            Ok(())
        }
    }
    let original = Menu::default().snapshot().unwrap();
    let (handle, action, post, frames) = plan(&original);
    let mut nodes: Vec<_> = original.nodes().cloned().collect();
    nodes
        .iter_mut()
        .find(|n| n.key.as_deref() == Some("mod.tools"))
        .unwrap()
        .key = Some("unrelated.group".into());
    let current = Snapshot::new(
        original.surface,
        original.revision,
        original.frame + 1,
        original.authority,
        None,
        nodes,
    )
    .unwrap();
    let mut adapter = Replaced {
        current,
        called: false,
    };
    assert!(matches!(
        invoke(
            &mut adapter,
            "mod",
            handle,
            &action,
            post,
            &BTreeSet::from([action.clone()]),
            frames
        ),
        Err(Failure::Stale)
    ));
    assert!(!adapter.called);
}
fn key(id: &str) -> Selector {
    Selector {
        key: Some(id.into()),
        ..Selector::default()
    }
}
fn plan(tree: &Snapshot) -> (Handle, String, Expected, u32) {
    let PackageResult::Intent {
        target,
        action,
        expected,
        frames,
    } = command::open_journal(tree).unwrap()
    else {
        panic!("expected intent")
    };
    (target, action, expected, frames)
}
fn submit(menu: &mut Menu) -> Ticket {
    let (target, action, expected, frames) = plan(&menu.snapshot().unwrap());
    invoke(
        menu,
        "mod",
        target,
        &action,
        expected,
        &BTreeSet::from([action.clone()]),
        frames,
    )
    .unwrap()
}

#[test]
fn detached_observation_of_mod_and_base_controls() {
    let mut menu = Menu::default();
    let before = menu.snapshot().unwrap();
    let mut t = submit(&mut menu);
    t.observe(&before);
    assert_eq!(t.events(), &[(1, Outcome::Accepted), (1, Outcome::Applied)]);
    menu.advance();
    let after = menu.snapshot().unwrap();
    assert_eq!(before.diff(&after).unwrap(), [6]);
    t.observe(&after);
    assert_eq!(t.events().last(), Some(&(2, Outcome::Observed)));
    let base = after.query(&key("base.settings")).unwrap();
    let mut base_ticket = invoke(
        &mut menu,
        "other",
        base,
        "activate",
        Expected {
            selector: key("base.settings.panel"),
            state: State::Present,
        },
        &BTreeSet::from(["activate".into()]),
        2,
    )
    .unwrap();
    menu.advance();
    base_ticket.observe(&menu.snapshot().unwrap());
    assert_eq!(base_ticket.events().last(), Some(&(3, Outcome::Observed)));
}

#[test]
fn stale_ambiguous_and_foreign_player_or_authority() {
    let mut menu = Menu::default();
    let tree = menu.snapshot().unwrap();
    let any_button = Selector {
        role: Some("Button".into()),
        ..Selector::default()
    };
    assert_eq!(tree.query(&any_button), Err(Failure::Ambiguous));
    let h = tree.query(&key("mod.journal")).unwrap();
    menu.revision += 1;
    assert_eq!(menu.snapshot().unwrap().inspect(&h), Err(Failure::Stale));
    menu.revision -= 1;
    menu.player = 1;
    assert_eq!(menu.snapshot().unwrap().inspect(&h), Err(Failure::Stale));
    let mut asset = tree.clone();
    asset.authority = Authority::StaticAsset;
    assert_eq!(asset.inspect(&h), Err(Failure::Stale));
    let mut session = PackageSession::new("reader".into(), 1, BTreeSet::new());
    assert!(matches!(
        session.run(&mut menu, |view| {
            view.snapshot().query(&any_button)?;
            inspect_menu(view)
        }),
        Err(Failure::Ambiguous)
    ));
}

#[test]
fn cancellation_and_time_limit_do_not_create_observations() {
    let mut menu = Menu::default();
    let mut t = submit(&mut menu);
    menu.generation += 1;
    t.observe(&menu.snapshot().unwrap());
    assert_eq!(
        t.events().last().unwrap().1,
        Outcome::Failed(Failure::Cancelled)
    );
    let mut menu = Menu::default();
    let mut t = submit(&mut menu);
    menu.frame = t.deadline() + 1;
    t.observe(&menu.snapshot().unwrap());
    assert_eq!(
        t.events().last().unwrap().1,
        Outcome::Failed(Failure::Expired)
    );
    let mut menu = Menu::default();
    let mut t = submit(&mut menu);
    t.cancel(menu.frame);
    menu.advance();
    t.observe(&menu.snapshot().unwrap());
    assert_eq!(
        t.events().last().unwrap().1,
        Outcome::Failed(Failure::Cancelled)
    );
}

#[test]
fn requests_reject_invalid_or_unauthorized_actions() {
    let mut menu = Menu::default();
    let tree = menu.snapshot().unwrap();
    let (h, a, post, n) = plan(&tree);
    assert!(matches!(
        invoke(&mut menu, "mod", h, &a, post, &BTreeSet::new(), n),
        Err(Failure::Unsupported(_))
    ));
    let mut session = PackageSession::new("reader".into(), 1, BTreeSet::new());
    assert!(matches!(
        session.run(&mut menu, open_menu),
        Err(Failure::Unsupported(_))
    ));
    let valid = serde_json::json!({
        "target":{"key":"mod.journal"},
        "action":"activate",
        "expected":{"selector":{"key":"mod.journal.panel"}, "state":"present"},
        "frames":4
    });
    for (field, value) in [
        ("target", serde_json::json!({})),
        ("action", serde_json::json!("")),
        ("frames", serde_json::json!(0)),
        ("frames", serde_json::json!(u64::MAX)),
        (
            "expected",
            serde_json::json!({"selector":{"key":"result"},"state":"invented"}),
        ),
        ("unknown", serde_json::json!(1)),
    ] {
        let mut invalid = valid.clone();
        invalid[field] = value;
        assert!(ActionRequest::from_json(&serde_json::to_vec(&invalid).unwrap()).is_err());
    }
    assert!(ActionRequest::from_json(&vec![b' '; 8193]).is_err());
    let request = ActionRequest::from_json(&serde_json::to_vec(&valid).unwrap()).unwrap();
    let mut session = PackageSession::new("writer".into(), 1, BTreeSet::from(["activate".into()]));
    let PackageStep::Ticket(id) = session
        .run(&mut menu, |view| request.resolve(view.snapshot()))
        .unwrap()
    else {
        panic!()
    };
    menu.advance();
    session.observe(&menu.snapshot().unwrap());
    assert_eq!(
        session.take_finished(id).unwrap().events().last(),
        Some(&(2, Outcome::Observed))
    );
    assert!(matches!(
        Unavailable(RETAIL_UNAVAILABLE).snapshot(),
        Err(Failure::Unsupported(_))
    ));
}

#[test]
fn malformed_tree_rejected_before_query() {
    let menu = Menu::default();
    let tree = menu.snapshot().unwrap();
    let mut nodes = tree.nodes().cloned().collect::<Vec<_>>();
    nodes[0].parent = Some(4);
    assert!(matches!(
        Snapshot::new(tree.surface.clone(), 1, 1, Authority::Fixture, None, nodes),
        Err(Failure::InvalidTree)
    ));
}

#[test]
fn context_nodes_and_catalogue_respect_snapshot_budget() {
    struct Large(Snapshot);
    impl Adapter for Large {
        fn snapshot(&self) -> Result<Snapshot, Failure> {
            Ok(self.0.clone())
        }
        fn apply_checked(&mut self, _: &Handle, _: &str) -> Result<(), Failure> {
            panic!()
        }
    }
    let mut session = PackageSession::new("reader".into(), 1, BTreeSet::new());
    let mut tree = Menu::default().snapshot().unwrap();
    tree.coordinate_space = Some("x".repeat(16 * 1024));
    assert!(
        matches!(session.run(&mut Large(tree.clone()), inspect_menu), Err(Failure::Unsupported(reason)) if reason.contains("context"))
    );
    let mut nodes = tree.nodes().cloned().collect::<Vec<_>>();
    for node in &mut nodes {
        node.role = "x".repeat(16 * 1024);
        node.key = None;
        node.actions.clear();
    }
    let tree = Snapshot::new(tree.surface, 1, 1, Authority::Fixture, None, nodes).unwrap();
    assert!(
        matches!(session.run(&mut Large(tree.clone()), inspect_menu), Err(Failure::Unsupported(reason)) if reason.contains("node"))
    );
    let mut row = tree.nodes().next().unwrap().clone();
    row.role = "x".repeat(8192);
    let nodes = (1..=33)
        .map(|id| Node {
            id,
            parent: None,
            ..row.clone()
        })
        .collect();
    let tree = Snapshot::new(tree.surface, 1, 1, Authority::Fixture, None, nodes).unwrap();
    assert!(
        matches!(session.run(&mut Large(tree), inspect_menu), Err(Failure::Unsupported(reason)) if reason.contains("budget"))
    );
}
