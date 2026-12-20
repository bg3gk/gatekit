//! Exercise a read-only answer inspection against the actual registry and
//! Rust selectors. Only the fixture supplies the missing live fields.
use gatekit_host::{
    contracts::Owner,
    ui::{
        registry::{Capability, Registry},
        *,
    },
};

const HANDLE: &str = "hd6d77cbbg5c4cg4ef4gbe4cg7f0d5e686f05";
const PAGE: &str = "Dialogue";

fn owner() -> Owner {
    Owner {
        package: "fixture/answers".into(),
        generation: 1,
    }
}

fn control(id: u64, parent: Option<u64>, role: &str, key: &str) -> Node {
    Node {
        id,
        parent,
        role: role.into(),
        key: Some(key.into()),
        text: None,
        command: None,
        command_parameter: None,
        parameter_binding: None,
        visible: Some(true),
        enabled: None,
        selected: None,
        bounds: None,
        actions: Default::default(),
    }
}

fn choices() -> Vec<Node> {
    let page = control(1, None, PAGE, "operation/2");
    let list = control(2, Some(1), "Answers", "answerList");
    let mut answer = control(3, Some(2), "Answer", HANDLE);
    answer.enabled = Some(true);
    answer.selected = Some(false);
    answer.command = Some("SelectAnswerCommand".into());
    answer.command_parameter = Some("item-1".into());
    // ContinueAnswer uses the same item template. Its visibility or label
    // cannot prove that an entry in the Answers collection is available.
    let mut other = answer.clone();
    other.role = "ContinueAnswer".into();
    other.command_parameter = Some("item-2".into());
    other.id = 4;
    other.parent = Some(1);
    other.selected = Some(true);
    vec![page, list, answer, other]
}

fn register() -> Registry {
    let mut registry = Registry::new("profile".into(), "session".into(), "build".into()).unwrap();
    registry
        .register(Capability {
            owner: owner(),
            player: 0,
            surface: PAGE.into(),
            authority: Authority::Fixture,
            modes: ["keyboard_mouse".into()].into(),
            actions: Default::default(),
        })
        .unwrap();
    registry
}

fn tree(rows: Vec<Node>, generation: u64, revision: u64) -> Snapshot {
    let scope = Surface {
        profile: "profile".into(),
        process_instance: "session".into(),
        build: "build".into(),
        player: 0,
        surface: PAGE.into(),
        input_mode: "keyboard_mouse".into(),
        generation,
    };
    Snapshot::new(scope, revision, revision, Authority::Fixture, None, rows).unwrap()
}

fn inspect(rows: Vec<Node>) -> String {
    let mut registry = register();
    registry.publish_active(&owner(), tree(rows, 1, 1)).unwrap();
    let active = registry.active(0, Authority::Fixture).unwrap();
    match inspect_answer(active) {
        Ok(result) => result.into(),
        Err(Failure::Missing) => "missing".into(),
        Err(Failure::Ambiguous) => "ambiguous".into(),
        Err(error) => panic!("unexpected query failure: {error:?}"),
    }
}

fn inspect_answer(tree: &Snapshot) -> Result<&'static str, Failure> {
    let query = |role: &str, key: Option<&str>, parent: Option<&Handle>| {
        tree.query(&Selector {
            role: Some(role.into()),
            key: key.map(str::to_owned),
            parent: parent.map(Handle::id),
            ..Default::default()
        })
    };
    let scene = query(PAGE, Some("operation/2"), None)?;
    let choices = query("Answers", Some("answerList"), Some(&scene))?;
    let answer = query("Answer", Some(HANDLE), Some(&choices))?;
    for control in [&scene, &choices, &answer] {
        match tree.inspect(control)?.visible {
            None => return Ok("unknown"),
            Some(false) => return Ok("hidden"),
            Some(true) => {}
        }
    }
    let next = query("ContinueAnswer", None, Some(&scene))?;
    let row = tree.inspect(&answer)?;
    let other = tree.inspect(&next)?;
    match (&row.command_parameter, &other.command_parameter) {
        (None, _) | (_, None) => return Ok("unknown"),
        (Some(a), Some(b)) if a == b => return Ok("ambiguous"),
        _ => {}
    }
    Ok(match row.enabled {
        None => "unknown",
        Some(false) => "disabled",
        Some(true) => "available",
    })
}

#[test]
fn inspect_one_current_answer_excluding_continue_and_highlight() {
    assert_eq!(inspect(choices()), "available");
    let mut rows = choices();
    rows.remove(2);
    assert_eq!(inspect(rows), "missing");
    let mut rows = choices();
    let mut duplicate = rows[2].clone();
    duplicate.id = 5;
    duplicate.enabled = Some(false);
    rows.push(duplicate);
    assert_eq!(inspect(rows), "ambiguous");
    for i in 0..3 {
        let mut rows = choices();
        rows[i].visible = None;
        assert_eq!(inspect(rows.clone()), "unknown");
        rows[i].visible = Some(false);
        assert_eq!(inspect(rows), "hidden");
    }
    let mut rows = choices();
    rows[2].enabled = None;
    assert_eq!(inspect(rows.clone()), "unknown");
    rows[2].enabled = Some(false);
    assert_eq!(inspect(rows), "disabled");
    let mut rows = choices();
    rows[0].key = Some("operation/3".into());
    assert_eq!(inspect(rows), "missing");
}

#[test]
fn a_continue_binding_can_reuse_the_same_list_object_during_speech() {
    let mut rows = choices();
    rows[3].command_parameter = rows[2].command_parameter.clone();
    rows[1].visible = Some(false);
    assert_eq!(inspect(rows.clone()), "hidden");
    rows[1].visible = Some(true);
    assert_eq!(inspect(rows.clone()), "ambiguous");
    rows[3].command_parameter = None;
    assert_eq!(inspect(rows), "unknown");
}

#[test]
fn answer_read_does_not_survive_replacement_or_assert_an_input_owner() {
    let mut registry = register();
    registry.publish(&owner(), tree(choices(), 1, 1)).unwrap();
    assert_eq!(
        registry.active(0, Authority::Fixture).unwrap_err(),
        Failure::Missing
    );
    registry
        .publish_active(&owner(), tree(choices(), 1, 2))
        .unwrap();
    assert_eq!(
        registry.active(1, Authority::Fixture).unwrap_err(),
        Failure::Missing
    );
    assert_eq!(
        registry.active(0, Authority::Engine).unwrap_err(),
        Failure::Missing
    );
    let current = registry.active(0, Authority::Fixture).unwrap();
    let selector = Selector {
        role: Some("Answer".into()),
        key: Some(HANDLE.into()),
        parent: Some(2),
        ..Default::default()
    };
    let id = current.query(&selector).unwrap();
    let answer = current.inspect(&id).unwrap();
    assert!(answer.command.is_some() && answer.actions.is_empty());
    let mut next = choices();
    next[2].enabled = Some(false);
    assert_eq!(
        registry.publish_active(&owner(), tree(next.clone(), 1, 2)),
        Err(Failure::InvalidTree)
    );
    registry.publish_active(&owner(), tree(next, 1, 3)).unwrap();
    let current = registry.active(0, Authority::Fixture).unwrap();
    assert_eq!(current.inspect(&id), Err(Failure::Stale));
    let latest = current.query(&selector).unwrap();
    registry
        .publish_active(&owner(), tree(choices(), 2, 4))
        .unwrap();
    assert_eq!(
        registry
            .active(0, Authority::Fixture)
            .unwrap()
            .inspect(&latest),
        Err(Failure::Stale)
    );
    registry.unload(&owner(), 5);
    assert_eq!(
        registry.active(0, Authority::Fixture).unwrap_err(),
        Failure::Missing
    );
}
