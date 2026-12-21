use super::*;
use Action::*;
use serde_json::json;

fn owner_index() -> Index {
    toml::from_str(&format!(
        r#"
package="example/items"
build="{}"
[[schemas]]
id="example/items/rule"
directory="Rules"
[[schemas.fields]]
path=["scale"]
kind="number"
min=0.0
max=2.0
reset=1.0
[[schemas.fields]]
path=["visible"]
kind="boolean"
[[schemas.fields]]
path=["linked"]
kind="text"
list=true
reference="example/items/rule"
[[schemas.fields]]
path=["stats","price"]
kind="text"
"#,
        "a".repeat(64)
    ))
    .unwrap()
}

fn patch(index: &Index) -> Index {
    let schema = &index.schemas[0];
    Index {
        package: "example/patch".into(),
        build: "b".repeat(64),
        requires: BTreeMap::from([(schema.id.clone(), schema.digest().unwrap())]),
        ..Default::default()
    }
}
fn key(id: &str) -> Key {
    Key {
        schema: "example/items/rule".into(),
        id: id.into(),
    }
}
fn path(s: &str) -> Vec<String> {
    s.split_terminator('/').map(String::from).collect()
}
fn push(index: &mut Index, id: &str, p: &str, action: Action) {
    index.operations.push(Operation {
        record: key(id),
        path: path(p),
        ordinal: index.operations.len() as u64,
        native: None,
        original: None,
        action,
    });
}

#[test]
fn save_outcomes_identify_ordered_sources_and_the_effective_value() {
    let mut owner = owner_index();
    push(
        &mut owner,
        "item",
        "",
        Create {
            value: json!({"visible":false}),
        },
    );
    let mut update = patch(&owner);
    push(&mut update, "item", "visible", Set { value: json!(true) });
    let indexes = [owner, update];
    let resolved = resolve(&indexes, &[]).unwrap();
    let outcome = crate::storage::outcomes(&resolved).unwrap().remove(0);
    assert_eq!(outcome.record, key("item"));
    assert_eq!(outcome.sources.len(), 2);
    for (source, index) in outcome.sources.iter().zip(&indexes) {
        assert_eq!(source.package, index.package);
        assert_eq!(source.build, index.build);
        assert_eq!(source.ordinal, 0);
    }
    let choice = resolved
        .choose(&key("item"), &path("visible"), "example/items", 0)
        .unwrap();
    let changed = resolve(&indexes, &[choice]).unwrap();
    let other = crate::storage::outcomes(&changed).unwrap().remove(0);
    assert_eq!(other.sources, outcome.sources);
    assert_ne!(other.result_sha256, outcome.result_sha256);
    assert_eq!(
        other.result_sha256.unwrap(),
        digest(&json!({"visible":false})).unwrap()
    );
}

#[test]
fn editor_and_binary_roundtrip() {
    let mut index = owner_index();
    push(
        &mut index,
        "item",
        "",
        Create {
            value: json!({"visible":false,"scale":0.95,"linked":[],"stats":{"price":""}}),
        },
    );
    push(&mut index, "item", "scale", Reset);
    push(&mut index, "item", "visible", Delete);
    push(&mut index, "item", "scale", Set { value: json!(0) });
    let bytes = index.encode().unwrap();
    assert_eq!(Index::decode(&bytes).unwrap(), index);
    let editor = toml::to_string_pretty(&index).unwrap();
    assert_eq!(
        toml::from_str::<Index>(&editor).unwrap().encode().unwrap(),
        bytes
    );
    let r = resolve(&[index], &[]).unwrap();
    assert_eq!(
        r.records[&key("item")].value,
        Some(json!({"scale":0,"linked":[],"stats":{"price":""}}))
    );
}

#[test]
fn competing_fields_rebuild_and_inheritance() {
    let mut base = owner_index();
    let mut other = patch(&base);
    push(
        &mut base,
        "child",
        "",
        Define {
            using: Some("parent".into()),
            value: json!({"visible":false}),
        },
    );
    push(
        &mut base,
        "parent",
        "",
        Define {
            using: None,
            value: json!({"scale":1,"stats":{"price":"A"}}),
        },
    );
    push(
        &mut other,
        "parent",
        "",
        Define {
            using: Some("parent".into()),
            value: json!({"scale":2,"stats":{"price":""}}),
        },
    );
    let inputs = [base, other];
    let r = resolve(&inputs, &[]).unwrap();
    assert_eq!(
        r.records[&key("child")].value,
        Some(json!({"scale":2,"visible":false,"stats":{"price":""}}))
    );
    let choice = r
        .choose(&key("parent"), &path("stats/price"), "example/items", 1)
        .unwrap();
    let mut changed = inputs;
    changed[0].build = "c".repeat(64);
    changed[0].operations[1].ordinal = 9;
    let chosen = resolve(&changed, std::slice::from_ref(&choice)).unwrap();
    assert!(chosen.stale.is_empty());
    let inherited = chosen.explain(&key("child"), &path("stats/price")).unwrap();
    assert_eq!(inherited.reason, Reason::Inherited);
    let parent = chosen
        .explain(inherited.inherited_from.unwrap(), &path("stats/price"))
        .unwrap();
    assert_eq!(parent.reason, Reason::Player);
    assert_eq!(parent.history.len(), 2);
    assert_eq!(parent.selected.unwrap().operation.ordinal, 9);
    assert_eq!(
        chosen.records[&key("child")].value,
        Some(json!({"scale":2,"visible":false,"stats":{"price":"A"}}))
    );
    assert!(chosen.references[&key("parent")].contains(&key("child")));
    push(
        &mut changed[1],
        "parent",
        "stats/price",
        Set { value: json!("B") },
    );
    let stale = resolve(&changed, std::slice::from_ref(&choice)).unwrap();
    assert_eq!(stale.stale, vec![choice]);
    assert_eq!(stale.records[&key("parent")].history.len(), 3);
}

#[test]
fn lists_and_tombstones() {
    let mut index = owner_index();
    for id in ["one", "two", "three"] {
        push(
            &mut index,
            id,
            "",
            Create {
                value: json!({"linked":[]}),
            },
        );
    }
    for action in [
        Add {
            value: json!("two"),
        },
        Add {
            value: json!("two"),
        },
        InsertAfter {
            anchor: json!("two"),
            value: json!("three"),
        },
        Append {
            value: json!("two"),
        },
    ] {
        push(&mut index, "one", "linked", action);
    }
    let run = |index: &Index| resolve(std::slice::from_ref(index), &[]);
    assert_eq!(
        run(&index).unwrap().records[&key("one")].value,
        Some(json!({"linked":["two","three","two"]}))
    );
    push(
        &mut index,
        "one",
        "linked",
        InsertBefore {
            anchor: json!("two"),
            value: json!("one"),
        },
    );
    assert!(run(&index).is_err());
    index.operations.pop();
    push(&mut index, "two", "", Delete);
    assert!(run(&index).is_err());
    push(
        &mut index,
        "one",
        "linked",
        Remove {
            value: json!("two"),
        },
    );
    assert!(run(&index).unwrap().records[&key("two")].value.is_none());
    push(&mut index, "two", "", Replace { value: json!({}) });
    assert!(run(&index).is_err());
    index.operations.last_mut().unwrap().action = Create { value: json!({}) };
    assert!(run(&index).is_ok());
}

#[test]
fn unknown_schema_can_be_inspected_but_cannot_contribute() {
    let base = owner_index();
    let mut other = patch(&base);
    push(
        &mut other,
        "a",
        "",
        Create {
            value: json!({"scale":1}),
        },
    );
    let bytes = other.encode().unwrap();
    assert_eq!(Index::decode(&bytes).unwrap(), other);
    assert!(resolve(std::slice::from_ref(&other), &[]).is_err());
    let mut inputs = [base, other];
    assert!(resolve(&inputs, &[]).is_ok());
    inputs[0].schemas[0].fields[0].min = Some(0.2);
    assert!(resolve(&inputs, &[]).is_err());
    inputs[0].package = "example/other".into();
    assert!(inputs[0].encode().is_err());
}

#[test]
fn cycles_bad_shapes_and_ambiguous_keys() {
    let mut index = owner_index();
    push(
        &mut index,
        "a",
        "",
        Define {
            using: Some("b".into()),
            value: json!({}),
        },
    );
    push(
        &mut index,
        "b",
        "",
        Define {
            using: Some("a".into()),
            value: json!({}),
        },
    );
    assert!(resolve(std::slice::from_ref(&index), &[]).is_err());
    index.operations[1].action = Create {
        value: json!({"scale":false}),
    };
    assert!(index.encode().is_err());
    index.operations[1].action = Create {
        value: json!({"scale":3}),
    };
    assert!(index.encode().is_err());
    index.operations[1].action = Create {
        value: json!({"scale":2}),
    };
    for op in &mut index.operations {
        op.native = Some(Native {
            scope: "level".into(),
            key: "a".into(),
        });
    }
    assert!(resolve(&[index], &[]).is_err());
}

#[test]
fn replaced_fields_and_ambiguous_rebinds() {
    let mut base = owner_index();
    let mut other = patch(&base);
    push(
        &mut base,
        "item",
        "",
        Create {
            value: json!({"scale":1,"visible":true}),
        },
    );
    push(
        &mut other,
        "item",
        "",
        Replace {
            value: json!({"visible":false}),
        },
    );
    let mut inputs = [base, other];
    let before = resolve(&inputs, &[]).unwrap();
    let key = key("item");
    assert_eq!(before.records[&key].value, Some(json!({"visible":false})));
    let selection = before
        .choose(&key, &path("scale"), "example/items", 0)
        .unwrap();
    let after = resolve(&inputs, std::slice::from_ref(&selection)).unwrap();
    assert_eq!(
        after.records[&key].value,
        Some(json!({"visible":false,"scale":1}))
    );
    assert_eq!(after.records[&key].overrides[0].history_index, 0);
    push(&mut inputs[0], "item", "scale", Set { value: json!(1) });
    let ambiguous = resolve(&inputs, &[selection]).unwrap();
    assert_eq!(ambiguous.stale.len(), 1);
    assert!(
        ambiguous
            .choose(&key, &path("scale"), "example/items", 0)
            .is_err()
    );
}

#[test]
fn unique_lists_and_long_inheritance() {
    let mut index = owner_index();
    index.schemas[0].fields[2].unique = true;
    push(
        &mut index,
        "0",
        "",
        Create {
            value: json!({"scale":1}),
        },
    );
    for n in 1..1000 {
        push(
            &mut index,
            &n.to_string(),
            "",
            Define {
                using: Some((n - 1).to_string()),
                value: json!({}),
            },
        );
    }
    let good = resolve(std::slice::from_ref(&index), &[]).unwrap();
    assert_eq!(good.records[&key("999")].value, Some(json!({"scale":1})));
    push(
        &mut index,
        "999",
        "linked",
        Set {
            value: json!(["0", "0"]),
        },
    );
    assert!(resolve(&[index], &[]).is_err());
}
