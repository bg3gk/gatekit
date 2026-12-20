use super::*;
use crate::ui::console::Console;
use gatekit_session::client::dialogue::{Answer, Body, Continuation};
use std::sync::Arc;

fn model() -> Model {
    let body = || Body {
        handle: None,
        bytes: 16,
        sha256: "a".repeat(64),
    };
    Model {
        instance: 2,
        show: false,
        body: body(),
        continuation: Continuation {
            binding: "absent",
            collection_index: None,
        },
        answers: vec![Answer {
            collection_index: 0,
            index: 2,
            enabled: true,
            event: 0,
            host_highlighted: false,
            body: body(),
            is_continue: false,
            local_highlighted: true,
        }],
    }
}

#[test]
fn shared_binding_and_hidden_answers_are_independent_of_enabled() {
    let mut view = model();
    let (state, rows) = controls(1, &view);
    assert_eq!(state, "hidden");
    assert_eq!(rows[4].visible, Some(false));
    assert_eq!(rows[4].enabled, Some(true));
    view.continuation = Continuation {
        binding: "shared",
        collection_index: Some(0),
    };
    view.answers[0].is_continue = true;
    let (state, rows) = controls(1, &view);
    assert_eq!(state, "shared");
    assert_eq!(rows[2].command_parameter, rows[4].command_parameter);
    assert_eq!(rows[1].visible, Some(false));
    view.show = true;
    assert_eq!(controls(1, &view).0, "shared");
    view.continuation = Continuation {
        binding: "separate",
        collection_index: None,
    };
    view.answers[0].is_continue = false;
    let (state, rows) = controls(1, &view);
    assert_eq!(state, "listed");
    assert!(
        rows.iter()
            .all(|row| row.visible.is_none() && row.actions.is_empty())
    );
    view.answers[0].enabled = false;
    assert_eq!(controls(1, &view).0, "disabled");
    view.answers.clear();
    assert_eq!(controls(1, &view).0, "empty");
}

#[test]
fn registration_is_neither_an_observation_nor_an_input_lease() {
    use crate::player::{sdk, storage::Session};
    let identity = inspector::Identity {
        profile: "profile".into(),
        session: "session".into(),
        pid: 1,
        created: 2,
        image: "image".into(),
        renderer: "vulkan".into(),
        build: gatekit_session::BUILD,
    };
    let ordinary = world::tests::Fixture::local();
    let run = Session::new(vec![], sdk::CAN_WORLD).with_world(Some(ordinary.provider), None);
    let mut providers = run.ui_providers();
    assert!(Observer::register(&run, &identity, &mut providers).is_none());
    assert!(providers.is_empty());
    let sandbox = world::tests::Fixture::local();
    let run = Session::new(vec![], sdk::CAN_WORLD | sdk::CAN_RESEARCH)
        .with_world(Some(sandbox.provider), None);
    let mut providers = run.ui_providers();
    assert!(providers.is_empty());
    let mut foreign = identity.clone();
    foreign.build += 1;
    assert!(Observer::register(&run, &foreign, &mut providers).is_none());
    let observer = Observer::register(&run, &identity, &mut providers).unwrap();
    assert!(observer.world.is_none());
    let channel = Arc::new(Channel::shared(identity, providers).unwrap());
    let mut console = Console::default();
    let mut line = |query| {
        let out = console.execute(Some(channel.clone()), &query, false);
        console.finish(out.is_ok()).unwrap();
        out
    };
    let request = || json!({"op":"sample","player":"shared"});
    let surfaces = || json!({"op":"surfaces","player":"shared"});
    let list = || json!({"op":"list","player":"shared","surface":SURFACE});
    let query =
        || json!({"op":"query","player":"shared","surface":SURFACE,"selector":{"role":"Answer"}});
    assert_eq!(line(request()).unwrap()["providers"][0], SURFACE);
    assert_eq!(line(surfaces()).unwrap(), json!([]));
    assert!(line(list()).is_err());
    let sample = channel.requested().unwrap();
    channel
        .publish_sample(&owner(), sample, sample, controls(1, &model()).1)
        .unwrap();
    assert_eq!(line(surfaces()).unwrap()[0]["available"], true);
    assert_eq!(
        line(list()).unwrap()["nodes"][0]["key"],
        "world-1/instance-2"
    );
    let answer = line(query()).unwrap();
    assert_eq!(answer["enabled"], true);
    assert_eq!(answer["selected"], true);
    assert_eq!(answer["visible"], false);
    assert_eq!(answer["actions"], json!([]));
    assert_eq!(answer["key"], "a".repeat(64));
    let guide = include_str!("../../../../UI.md").replace("\r\n", "\n");
    let requests = guide
        .split_once("<!-- retail answer inspection -->\n~~~jsonl\n")
        .unwrap()
        .1
        .split_once("\n~~~")
        .unwrap()
        .0
        .lines()
        .map(|s| {
            let mut request: serde_json::Value = serde_json::from_str(s).unwrap();
            assert_eq!(request["op"], "call");
            assert_eq!(request["name"], "ui");
            assert_eq!(request["args"].as_array().unwrap().len(), 1);
            request["args"][0].take()
        })
        .collect::<Vec<_>>();
    let [read_state, read_answer] = requests.as_slice() else {
        panic!("Expected state and answer queries");
    };
    let state = line(read_state.clone()).unwrap();
    assert_eq!(state["key"], "hidden");
    let mut read_answer = read_answer.clone();
    assert_eq!(read_answer["stamp"], "STAMP");
    assert_eq!(read_answer["selector"]["key"], "ANSWER_KEY");
    read_answer["stamp"] = state["stamp"].clone();
    read_answer["selector"]["key"] = answer["key"].clone();
    let observed = line(read_answer.clone()).unwrap();
    assert_eq!(observed["enabled"], true);
    assert_eq!(observed["selected"], true);
    assert_eq!(observed["visible"], false);
    assert_eq!(observed["parameter"], "item-0");
    assert!(line(json!({"op":"active","player":"shared"})).is_err());
    let before = line(json!({"op":"snapshot","player":"shared","surface":SURFACE})).unwrap();
    line(request()).unwrap();
    assert!(line(read_state.clone()).is_err());
    assert!(line(read_answer.clone()).is_err());
    assert!(line(query()).is_err());
    assert!(
        channel
            .publish_sample(&owner(), sample, sample, controls(1, &model()).1)
            .is_err()
    );
    let next = channel.requested().unwrap();
    channel
        .publish_sample(&owner(), next, next, controls(1, &model()).1)
        .unwrap();
    // The same dialogue and body can appear in two independent samples.
    let mut lookup = read_answer;
    assert_eq!(line(lookup.clone()).unwrap_err(), "UI Stale");
    let current = line(list()).unwrap();
    lookup["stamp"] = current["stamp"].clone();
    let fresh = line(lookup).unwrap();
    assert_eq!(fresh["key"], answer["key"]);
    assert_ne!(fresh["generation"], answer["generation"]);
    assert!(
        line(json!({"op":"diff","player":"shared","surface":SURFACE,"from":before["stamp"]}))
            .is_err()
    );
    channel.retire_samples();
    assert!(line(list()).is_err());
}
