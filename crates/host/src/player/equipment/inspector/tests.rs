use super::*;
use crate::composition::{Compatibility, Revision};
use std::fs;
mod packages;

const PROVIDER: &str = "fixture/test-provider";
const RULE: &str = "example/dialogue-bow";
const SESSION: &str = "00000112233445566778899aabbccdde";

fn revision() -> Revision {
    Revision {
        version: "1.0.0".into(),
        sha256: "e".repeat(64),
    }
}

fn sample(receipt: u64, revision_number: u64) -> Inputs {
    let snapshot = Snapshot {
        value: Value::Flag(true),
        revision: 6,
    };
    let contribution = |value| Contribution {
        generation: 1,
        revision: revision(),
        proposal: Proposal::Replace(Value::Flag(value)),
    };
    Inputs {
        sequence: receipt,
        epoch: Some(1),
        target: Target {
            provider: Owner {
                package: PROVIDER.into(),
                generation: 1,
            },
            provider_revision: revision_number,
            selector: Selector {
                operation: Operation {
                    operation: VISIBILITY.into(),
                    generation: VISIBILITY_GENERATION,
                },
                side: Side::Client,
                phase: visibility::PHASE.into(),
                property: "visible".into(),
                scene: "Dialogue".into(),
                slot: gatekit_sdk::equipment::VISIBILITY_SLOTS[2].into(),
                view: "2".into(),
                policy: Policy::Exclusive,
            },
            instance: Instance {
                world: 1,
                entity: 2,
                model: 3,
                skeleton: 4,
                generation: 6,
            },
            item: u64::MAX,
            camera: 0,
        },
        evidence: Vec::new(),
        baseline: snapshot.clone(),
        before: snapshot,
        contributions: BTreeMap::from([
            (PROVIDER.into(), contribution(true)),
            (RULE.into(), contribution(false)),
        ]),
        failures: Vec::new(),
        preference: None,
        compatibility: Vec::new(),
    }
}

fn show(services: &Services) -> Json {
    execute(services, SESSION, Command::Show { id: None }).unwrap()
}

#[test]
fn receipts_distinguish_submission_write_and_independent_observation() {
    let services = Services::default();
    let history = &services.equipment.recent;
    let first = sample(1, 0);
    let provider = first.target.provider.clone();
    history.record(first);
    let before = show(&services);
    assert_eq!(before["acknowledged"], false);
    assert!(before["observed"].is_null());
    assert_eq!(before["decision"]["reason"], "Disagreement");
    let mut wrong = provider.clone();
    wrong.generation += 1;
    assert!(!history.confirm(&wrong, 0, 1, None, Some(true)));
    assert!(!history.confirm(&provider, 1, 1, None, Some(true)));
    assert!(history.confirm(&provider, 0, 1, Some(false), Some(true)));
    assert!(!history.confirm(&provider, 0, 1, None, Some(false)));
    let after = show(&services);
    assert_eq!(after["applied"], false);
    assert_eq!(after["observed"], true);
    for locale in ["en", "ru"] {
        let labels = Labels::new(locale).unwrap();
        let lines = labels.lines(&after).join("\n");
        assert!(lines.contains(&labels.text("Disagreement")));
        assert!(lines.contains(&labels.text("RangedMainHand")));
        assert!(lines.contains(&u64::MAX.to_string()));
        assert!(!lines.contains("Camera 0"));
        assert_ne!(labels.text("RangedMainHand"), "RangedMainHand");
    }
    history.record(sample(2, 0));
    let latest = show(&services);
    assert_eq!(latest["id"], before["id"]);
    assert_eq!(latest["acknowledged"], false);
    assert!(!history.confirm(&provider, 0, 1, None, None));
    assert!(history.confirm(&provider, 0, 2, None, Some(false)));
    let mut next = sample(3, 0);
    next.target.instance.model += 1;
    history.record(next);
    assert_ne!(show(&services)["id"], before["id"]);
    let id = before["id"].as_str().unwrap().to_owned();
    assert!(execute(&services, SESSION, Command::Show { id: Some(id) }).is_err());
}

#[test]
fn preview_profile_reload_and_recovery_use_the_same_rules() -> io::Result<()> {
    let output = std::env::current_exe()?.parent().unwrap().to_owned();
    let _held = gatekit_game::player::hold_route(&output)?;
    let path = output.join(format!("conflict-view-{}", std::process::id()));
    fs::create_dir(&path)?;
    {
        let services = Services {
            equipment: Equipment::open(&path)?,
            ..Services::default()
        };
        let history = &services.equipment.recent;
        let rules = Compatibility::parse(
            "example/compatibility",
            revision(),
            r#"
[[resolution]]
operation = "gatekit/equipment.visibility"
generation = 1
scene = "Dialogue"
slot = "RangedMainHand"
prefer = "example/dialogue-bow"

[resolution.participants]
"fixture/test-provider" = "^1"
"example/dialogue-bow" = "^1"
"#,
        )?;
        let mut first = sample(1, 0);
        first.select(&Preferences::default(), &rules);
        history.record(first);
        let initial = show(&services);
        assert_eq!(initial["decision"]["reason"], "Compatibility");
        let id = initial["id"].as_str().unwrap().to_owned();
        let command = Command::Preview {
            id: id.clone(),
            choice: PROVIDER.into(),
        };
        assert!(execute(&services, "different", command.clone()).is_err());
        let result = execute(&services, SESSION, command).unwrap();
        assert_eq!(result["preview"]["value"]["Flag"], true);
        assert_eq!(result["decision"]["value"]["Flag"], false);
        assert!(!path.join("effect-rules.json").exists());
        let save = Command::Apply {
            id: id.clone(),
            choice: PROVIDER.into(),
        };
        assert!(execute(&services, SESSION, save.clone()).unwrap()["changed"] == true);
        assert_eq!(services.revision.load(Ordering::Acquire), 1);
        assert!(execute(&services, SESSION, save).is_err());
        let mut repeated = sample(2, 1);
        let reloaded = Preferences::open(&path)?;
        repeated.select(&reloaded, &rules);
        assert_eq!(repeated.resolve().accepted, [PROVIDER]);
        let mut upgraded = sample(3, 2);
        upgraded
            .contributions
            .get_mut(PROVIDER)
            .unwrap()
            .revision
            .sha256 = "f".repeat(64);
        upgraded.select(&reloaded, &rules);
        services.revision.store(2, Ordering::Release);
        history.record(upgraded);
        let stale = show(&services);
        assert_eq!(stale["decision"]["preference"], "DifferentRevision");
        assert_eq!(stale["decision"]["reason"], "Compatibility");
        let forget = Command::Reset {
            id: stale["id"].as_str().unwrap().to_owned(),
        };
        assert_eq!(
            execute(&services, SESSION, forget).unwrap()["changed"],
            true
        );
        assert!(Preferences::open(&path)?.entries().is_empty());
    }
    fs::remove_file(path.join("effect-rules.json"))?;
    fs::remove_file(path.join("effect-rules.lock"))?;
    fs::remove_dir(path)
}

#[test]
fn history_batch_size_and_wire_commands_are_bounded() {
    let services = Services::default();
    for id in 1..=257 {
        let mut input = sample(id, 0);
        input.target.instance.entity = id;
        services.equipment.recent.record(input);
    }
    let list = execute(&services, SESSION, Command::List { page: 4 }).unwrap();
    assert_eq!(list["count"], 256);
    assert_eq!(list["records"].as_array().unwrap().len(), 64);
    assert!(serde_json::to_vec(&list).unwrap().len() < 64 << 10);
    assert!(serde_json::from_value::<Command>(json!({"op":"eval","code":"return 1"})).is_err());
    assert!(
        serde_json::from_value::<Command>(
            json!({"op":"apply","id":"abc","choice":"baseline","target":"other"})
        )
        .is_err()
    );
}
