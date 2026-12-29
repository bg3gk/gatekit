use super::*;
use crate::ui::console::Console;
use serde_json::{Value, json};
use std::sync::Arc;

fn provider() -> Owner {
    Owner {
        package: "example/menu".into(),
        generation: 1,
    }
}
fn identity() -> Identity {
    Identity {
        profile: "profile".into(),
        session: "session".into(),
        pid: 1,
        created: 2,
        image: "image".into(),
        renderer: "dx11".into(),
        build: 3,
    }
}
fn bytes(rows: &[Control]) -> Vec<u8> {
    let mut data = vec![0; rows.len() * Control::SIZE];
    for (row, out) in rows.iter().zip(data.as_chunks_mut::<{ Control::SIZE }>().0) {
        row.encode(out).unwrap();
    }
    data
}
fn tree(sample: u64, name: &str) -> Vec<u8> {
    bytes(&[
        Control::new(sample, 1, 0, "Root", "ContentRoot", None).unwrap(),
        Control::new(sample, 2, 1, "FrameworkElement", name, Some(true)).unwrap(),
    ])
}
fn channel() -> Arc<Channel> {
    Arc::new(Channel::shared(identity(), vec![provider()]).unwrap())
}

#[test]
fn requests_are_explicit_single_use_and_read_only() {
    let endpoint = channel();
    let mut console = Console::default();
    let mut line = |request: &Value, commit: bool| -> Result<Value, String> {
        let result = console.execute(Some(endpoint.clone()), request, false);
        console.finish(commit && result.is_ok())?;
        result
    };
    let sample = &json!({"op":"sample","player":"shared"});
    let surfaces = &json!({"op":"surfaces","player":"shared"});
    let read = &json!({"op":"list","player":"shared","surface":"example/menu"});
    line(sample, false).unwrap();
    assert!(endpoint.requested().is_none());
    let request = line(sample, true).unwrap();
    assert_eq!(request["providers"][0], provider().package);
    let epoch = endpoint.requested().unwrap();
    let rows = tree(epoch, "CharacterPanel");
    endpoint.observe(&provider(), &rows).unwrap();
    assert_eq!(endpoint.observe(&provider(), &rows), Err(Failure::Stale));
    let surface = &line(surfaces, true).unwrap()[0];
    assert_eq!(surface["sample"], request["sample"]);
    assert_eq!(surface["mode"], MODE);
    assert_eq!(surface["player"], "shared");
    assert_eq!(
        line(read, true).unwrap()["nodes"][1]["key"],
        "CharacterPanel"
    );
    assert!(line(&json!({"op":"active","player":"shared"}), true).is_err());
    assert!(line(&json!({"op":"query","player":0,"surface":"example/menu","selector":{"key":"ContentRoot"}}),true).is_err());
    let snapshot = &json!({"op":"snapshot","player":"shared","surface":"example/menu"});
    let before = line(snapshot, true).unwrap();
    assert!(line(&json!({"op":"invoke","player":"shared","surface":"example/menu","selector":{"key":"ContentRoot"},"stamp":before["stamp"],"action":"activate","expected":{},"updates":3}),true).is_err());
    line(sample, true).unwrap();
    assert!(line(read, true).is_err());
    assert_eq!(endpoint.observe(&provider(), &rows), Err(Failure::Stale));
    let next = endpoint.requested().unwrap();
    endpoint
        .observe(&provider(), &tree(next, "PartyLine_c"))
        .unwrap();
    let diff =
        &json!({"op":"diff","player":"shared","surface":"example/menu","from":before["stamp"]});
    line(snapshot, false).unwrap();
    assert_eq!(
        line(diff, true).unwrap()["changes"][0]["after"]["key"],
        "PartyLine_c"
    );
    endpoint.retire_samples();
    assert!(line(read, true).is_err());
    line(sample, true).unwrap();
    let last = endpoint.requested().unwrap();
    endpoint
        .observe(&provider(), &bytes(&[Control::missing(last)]))
        .unwrap();
    assert_eq!(line(surfaces, true).unwrap()[0]["available"], false);
    assert!(line(diff, true).is_err());
}

#[test]
fn a_stamp_cannot_cross_channel_instances_even_with_identical_sample_numbers() {
    let first = channel();
    let second = channel();
    let mut console = Console::default();
    let request = json!({"op":"sample","player":"shared"});
    for owner in [&first, &second] {
        console
            .execute(Some(owner.clone()), &request, false)
            .unwrap();
        console.finish(true).unwrap();
        owner
            .observe(&provider(), &tree(owner.requested().unwrap(), "Overlay"))
            .unwrap();
    }
    let snapshot = json!({"op":"snapshot","player":"shared","surface":"example/menu"});
    let stamp = console
        .execute(Some(first.clone()), &snapshot, false)
        .unwrap()["stamp"]
        .clone();
    console.finish(true).unwrap();
    let diff = json!({"op":"diff","player":"shared","surface":"example/menu","from":stamp});
    assert!(console.execute(Some(second), &diff, false).is_err());
    assert_eq!(
        console.execute(Some(first), &diff, false).unwrap()["changes"],
        json!([])
    );
}

#[test]
fn inventory_diff_uses_opaque_ids_despite_reordered_duplicate_names() {
    let channel = channel();
    let mut console = Console::default();
    let mut issue = |command: Value| {
        let result = console
            .execute(Some(channel.clone()), &command, false)
            .unwrap();
        console.finish(true).unwrap();
        result
    };
    let mut initial = None;
    for open in [false, true, false] {
        issue(json!({"op":"sample","player":"shared"}));
        let sample = channel.requested().unwrap();
        let mut rows = vec![Control::new(sample, 1, 0, "Root", "ContentRoot", None).unwrap()];
        let mut page = |id, name| {
            rows.push(Control::new(sample, id, 1, "FrameworkElement", name, Some(true)).unwrap());
        };
        if open {
            page(22, "CharacterPanel");
        }
        page(15, "Overlay");
        for id in if open { [20, 19] } else { [19, 20] } {
            page(id, "ScreenFade");
        }
        channel.observe(&provider(), &bytes(&rows)).unwrap();
        if let Some(stamp) = initial.take() {
            let update =
                issue(json!({"op":"diff","player":"shared","surface":"example/menu","from":stamp}));
            let changes = update["changes"].as_array().unwrap();
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0]["id"], 22);
            assert_eq!(
                changes[0][if open { "after" } else { "before" }]["key"],
                "CharacterPanel"
            );
            assert!(
                changes[0]
                    .get(if open { "before" } else { "after" })
                    .is_none()
            );
        }
        initial = Some(
            issue(json!({"op":"snapshot","player":"shared","surface":"example/menu"}))["stamp"]
                .clone(),
        );
    }
}

#[test]
fn reject_unregistered_ambiguous_and_expired_data_before_publication() {
    assert!(Channel::shared(identity(), vec![]).is_err());
    assert!(Channel::shared(identity(), vec![provider(), provider()]).is_err());
    let endpoint = channel();
    let command = json!({"op":"sample","player":"shared"});
    let mut console = Console::default();
    assert!(
        console
            .execute(Some(endpoint.clone()), &command, true)
            .is_err()
    );
    console
        .execute(Some(endpoint.clone()), &command, false)
        .unwrap();
    endpoint.retire_samples();
    assert!(console.finish(true).is_err());
    assert_eq!(endpoint.requested(), None);
    console
        .execute(Some(endpoint.clone()), &command, false)
        .unwrap();
    console.finish(true).unwrap();
    let sample = endpoint.requested().unwrap();
    let old = Owner {
        generation: 2,
        ..provider()
    };
    assert_eq!(
        endpoint.observe(&old, &tree(sample, "page")),
        Err(Failure::Stale)
    );
    let mut bad = Control::new(sample, 1, 0, "Element", "bad", None).unwrap();
    bad.key[9] = b'X';
    assert_eq!(
        endpoint.observe(&provider(), &bytes(&[bad])),
        Err(Failure::InvalidTree)
    );
    bad.key[9] = 0;
    bad.parent = 1;
    assert_eq!(
        endpoint.observe(&provider(), &bytes(&[bad])),
        Err(Failure::InvalidTree)
    );
    endpoint.retire_samples();
    assert_eq!(
        endpoint.observe(&provider(), &tree(sample, "page")),
        Err(Failure::Stale)
    );
}

#[test]
fn console_ticket_confirms_a_publication_before_acknowledgement() {
    use crate::ui::{Adapter, fixture::Menu};

    // Shared samples are read-only. Use the player channel for an action.
    let mut menu = Menu::default();
    let initial = menu.snapshot().unwrap();
    let surface = &initial.surface;
    let session = Identity {
        profile: surface.profile.clone(),
        session: surface.process_instance.clone(),
        image: surface.build.clone(),
        ..identity()
    };
    let cap = Capability {
        owner: provider(),
        surface: surface.surface.clone(),
        player: surface.player,
        authority: initial.authority,
        modes: [surface.input_mode.clone()].into(),
        actions: ["activate".into()].into(),
    };
    let endpoint = Arc::new(Channel::new(session, cap).unwrap());
    endpoint
        .try_registry()
        .unwrap()
        .update(&provider(), &mut menu)
        .unwrap();
    endpoint.visible.store(true, Release);

    let mut console = Console::default();
    let mut line = |command: Value| {
        let result = console
            .execute(Some(endpoint.clone()), &command, false)
            .unwrap();
        console.finish(true).unwrap();
        result
    };
    let before = line(json!({"op":"snapshot","player":0,"surface":"menu"}));
    let receipt = line(json!({
        "op":"invoke", "player":0, "surface":"menu", "stamp":before["stamp"],
        "selector":{"key":"mod.journal"}, "action":"activate",
        "expected":{"key":"mod.journal.panel"}, "updates":2
    }));
    let ticket = json!({"op":"ticket","player":0,"id":receipt["ticket"]});
    let dispatch = {
        let mut registry = endpoint.try_registry().unwrap();
        let dispatch = registry
            .dispatch(&provider(), surface, menu.frame)
            .unwrap()
            .unwrap();
        let local = initial.handle(dispatch.target.id()).unwrap();
        menu.apply_checked(&local, &dispatch.action).unwrap();
        menu.advance();
        registry
            .publish(&provider(), menu.snapshot().unwrap())
            .unwrap();
        dispatch
    };
    assert_eq!(
        line(ticket.clone())["events"],
        json!([
            {"state":"Accepted","update":"1"},
            {"state":"Dispatched","update":"1"}
        ])
    );
    endpoint
        .try_registry()
        .unwrap()
        .acknowledge(&provider(), dispatch, 3, Ok(()))
        .unwrap();
    assert_eq!(
        line(ticket)["events"],
        json!([
            {"state":"Accepted","update":"1"},
            {"state":"Dispatched","update":"1"},
            {"state":"Applied","update":"3"},
            {"state":"Observed","update":"3","sample":"2"}
        ])
    );
}
