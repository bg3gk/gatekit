use super::*;

fn queue() -> Vec<Index> {
    [OWNER, "test/cost", "test/reach"]
        .map(|id| Index {
            package: id.into(),
            ..Default::default()
        })
        .to_vec()
}

const FIRST: &str = "Public/First/Stats/Generated/Data/Spell_A.txt";
const LAST: &str = "Public/Last/Stats/Generated/Data/Spell_B.txt";
const BASE: &str = r#"new entry "Parent"
type "SpellData"
data "UseCosts" "ActionPoint:1"
data "Level" "1"
data "TargetRadius" "9"
data "SpellFlags" "Verbal"
new entry "Child"
type "SpellData"
using "Parent"
data "SpellFlags" ""
"#;
const COST: &str = r#"new entry "Parent"
type "SpellData"
using "Parent"
data "Level" "3"
data "UseCosts" "BonusActionPoint:1"
"#;
const REACH: &str = r#"new entry "Parent"
type "SpellData"
using "Parent"
data "UseCosts" "ActionPoint:2" // keep
data "TargetRadius" "18"
new entry "List"
type "SpellData"
data "ContainerSpells" "Parent;Child;"
"#;

fn fixture(last: &str) -> io::Result<Catalog> {
    let mut c = Catalog::default();
    c.add(
        OWNER,
        "Public/Stock/Stats/Generated/Data/Spell.txt",
        BASE.as_bytes().to_vec(),
    )?;
    c.add("test/cost", FIRST, COST.as_bytes().to_vec())?;
    c.add("test/reach", LAST, last.as_bytes().to_vec())?;
    Ok(c)
}

#[test]
fn native_projection_checks_generated_edits() -> io::Result<()> {
    let (mut indexes, projection) = fixture(REACH)?.compile(queue())?;
    let patch = indexes.last_mut().unwrap();
    patch.operations.push(Operation {
        record: key("Parent"),
        ordinal: patch.operations.len() as u64,
        native: None,
        original: None,
        path: vec!["TargetRadius".into()],
        action: Action::Set { value: "21".into() },
    });
    let result = projection.finish(indexes.clone(), &[])?;
    assert_eq!(result.files[LAST], REACH.replace("18", "21").as_bytes());
    let (_, projection) = fixture(REACH)?.compile(queue())?;
    indexes
        .last_mut()
        .unwrap()
        .operations
        .last_mut()
        .unwrap()
        .action = Action::Delete;
    assert!(projection.finish(indexes, &[]).is_err());
    Ok(())
}

#[test]
fn field_choice_retains_paths_and_inheritance() -> io::Result<()> {
    eprintln!("spell schema {}", schema().digest()?);
    let raw = fixture(REACH)?.finish(queue(), &[])?;
    let price = raw
        .resolution
        .choose(&key("Parent"), &["UseCosts".into()], "test/cost", 0)?;
    let plan = fixture(REACH)?.finish(queue(), std::slice::from_ref(&price))?;
    assert_eq!(plan.files.len(), 1);
    assert_eq!(
        plan.files[LAST],
        REACH
            .replace("ActionPoint:2", "BonusActionPoint:1")
            .as_bytes()
    );
    let child = &plan.resolution.records[&key("Child")];
    let value = child.value.as_ref().unwrap();
    assert_eq!(value["UseCosts"], "BonusActionPoint:1");
    assert_eq!(value["TargetRadius"], "18");
    assert_eq!(value["Level"], "3");
    assert_eq!(value["SpellFlags"], "");
    assert!(plan.resolution.references[&key("Child")].contains(&key("List")));
    let updated = fixture(&REACH.replace("ActionPoint:2", "ActionPoint:3"))?
        .finish(queue(), std::slice::from_ref(&price))?;
    assert_eq!(updated.resolution.stale, [price]);
    assert!(updated.files.is_empty());
    Ok(())
}

#[test]
fn field_patch_appends_omitted_lines_and_rejects_injection() -> io::Result<()> {
    let mut indexes = queue();
    let i = indexes.last_mut().unwrap();
    i.requires.insert(SPELL.into(), schema().digest()?);
    i.operations.push(Operation {
        record: key("Parent"),
        path: vec!["Level".into()],
        ordinal: 0,
        native: None,
        original: None,
        action: Action::Set { value: "0".into() },
    });
    let plan = fixture(REACH)?.finish(indexes.clone(), &[])?;
    let text = std::str::from_utf8(&plan.files[LAST]).unwrap();
    assert!(text.contains("data \"Level\" \"0\"\nnew entry \"List\""));
    indexes.last_mut().unwrap().operations[0].action = Action::Set {
        value: "3\"\nnew entry \"Foo".into(),
    };
    assert!(fixture(REACH)?.finish(indexes, &[]).is_err());
    Ok(())
}

#[test]
fn unknown_parent_and_ambiguous_source_stay_unselectable() -> io::Result<()> {
    let c = fixture(&format!("{REACH}\n{REACH}"))?.finish(queue(), &[])?;
    assert!(!c.resolution.records.contains_key(&key("Parent")));
    assert!(!c.resolution.records.contains_key(&key("Child")));
    assert!(c.diagnostics.iter().any(|d| d.contains("Ambiguous")));
    let c = fixture(&REACH.replace("using \"Parent\"", "using \"Uninstalled\""))?
        .finish(queue(), &[])?;
    assert!(c.diagnostics.iter().any(|d| d.contains("Uninstalled")));
    assert!(c.files.is_empty());
    Ok(())
}

#[test]
fn linked_spell_lists_preserve_unknown_attributes_and_require_known_targets() -> io::Result<()> {
    let uuid = "6693b4df-af9f-468d-86ff-7b16f435bde4";
    let path = "Public/First/Lists/SpellLists.lsx";
    let text = r#"<attribute id="Spells" value="Parent;"/><unknown/>"#;
    let start = text.find("Parent;").unwrap();
    let build = |target: &str| -> io::Result<Plan> {
        let mut c = fixture(REACH)?;
        c.add_lists(
            "test/cost",
            path,
            text.into(),
            vec![ListSpan {
                uuid: uuid.into(),
                spells: Some(start..start + 7),
            }],
        )?;
        let mut indexes = queue();
        let patch = indexes.last_mut().unwrap();
        patch.requires.insert(LIST.into(), list_schema().digest()?);
        patch.operations.push(Operation {
            record: Key {
                schema: LIST.into(),
                id: uuid.into(),
            },
            path: vec!["Spells".into()],
            original: None,
            native: None,
            ordinal: 0,
            action: Action::Add {
                value: target.into(),
            },
        });
        c.finish(indexes, &[])
    };
    let plan = build("Child")?;
    assert_eq!(
        plan.files[path],
        text.replace("Parent;", "Parent;Child").as_bytes()
    );
    assert!(
        plan.resolution.references[&key("Child")]
            .iter()
            .any(|k| k.id == uuid)
    );
    assert!(build("Absent").is_err());
    Ok(())
}
