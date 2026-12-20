use super::*;
const FILE: &str = "Public/Shared/Stats/Generated/Data/Spell_Projectile.txt";
const LIST: &str = "Public/Shared/Lists/SpellLists.lsx";
const ID: &str = "19a8a7cf-a497-442a-8ef9-262354891994";
const MAGIC: &str = "Projectile_MagicMissile";

const MULTICLASS: &str = "92744093-a9b4-4df1-9e84-9d0b1dfea91d";
const SCROLLS: &str = "0e33c4d4-d784-4cfb-852e-e510dd100ef2";
const WIZARD_SPELLS: &str = "11f331b0-e8b7-473b-9d1f-19e8e4178d7d";
const PROGRESSIONS: &str = "Public/SharedDev/Progressions/Progressions.lsx";

fn attributes(text: &str, id: &str) -> io::Result<BTreeMap<String, String>> {
    let doc = roxmltree::Document::parse(text).map_err(io::Error::other)?;
    for row in doc.descendants().filter(|n| n.has_tag_name("node")) {
        let attrs = row
            .children()
            .filter_map(|n| {
                Some((
                    n.attribute("id")?.to_owned(),
                    n.attribute("value")?.to_owned(),
                ))
            })
            .collect::<BTreeMap<_, _>>();
        if attrs.get("UUID").is_some_and(|v| v == id) {
            return Ok(attrs);
        }
    }
    Err(fail(&format!("Missing native record {id}")))
}

#[test]
#[ignore = "Requires installed BG3 stock archives under BG3_INSTALL"]
fn retail_class_progressions() -> io::Result<()> {
    let data = PathBuf::from(std::env::var_os("BG3_INSTALL").unwrap()).join("Data");
    let db = Database::open(&data)?;
    let wizard = Target::Progression(MULTICLASS.into());
    let source = &db.files[PROGRESSIONS];
    let row = attributes(source, MULTICLASS)?;
    assert_eq!(
        (
            &row["Name"][..],
            &row["Level"][..],
            &row["IsMulticlass"][..]
        ),
        ("Wizard", "1", "true")
    );
    assert!(
        db.base(&Target::Progression(
            "c201c736-3717-4c3c-9e36-2ae7387597a3".into()
        ))
        .is_err()
    );
    assert!(
        db.duplicates
            .contains(&Target::SpellList(WIZARD_SPELLS.into()))
    );
    let mut edit = db.base(&wizard)?;
    assert_eq!(edit["SelectSpells[1].Count"], 3);
    assert_eq!(edit["SelectSpells[2].SpellList"], WIZARD_SPELLS);
    assert_eq!(edit["SelectSpells[2].Count"], 6);
    let choices = db.minimum_choices[WIZARD_SPELLS];
    eprintln!("Wizard level 1 multiclass: {edit}, minimum available level 1 choices {choices}");
    edit["SelectSpells[2].Count"] = json!(choices + 1);
    assert!(db.prepare([(&wizard, &edit)]).is_err());
    edit["SelectSpells[2].Count"] = json!(7);
    let result = db.encode([(&wizard, &edit)])?;
    assert_eq!(result.len(), 1);
    let encoded = String::from_utf8(result[&format!("Data/{PROGRESSIONS}")].clone()).unwrap();
    assert_eq!(encoded.len(), source.len());
    assert_eq!(
        encoded
            .bytes()
            .zip(source.bytes())
            .filter(|(a, b)| a != b)
            .count(),
        1
    );
    let mut copy = Database::default();
    copy.index(PROGRESSIONS, encoded)?;
    assert_eq!(copy.base(&wizard)?, edit);
    Ok(())
}

#[test]
fn class_progression_keeps_neighboring_selectors_and_checks_references() -> io::Result<()> {
    let mut db = Database::default();
    let make_list = |uuid: &str, spells: &str| {
        format!(
            r#"<node id="SpellList"><attribute id="UUID" type="guid" value="{uuid}"/><attribute id="Spells" type="LSString" value="{spells}"/></node>"#
        )
    };
    db.index(
        LIST,
        format!(
            "<save>{}{}</save>",
            make_list(ID, "A"),
            make_list(SCROLLS, "A;B")
        ),
    )?;
    db.index(
        FILE,
        "new entry \"A\"\ntype \"SpellData\"\nnew entry \"B\"\ntype \"SpellData\"\n".into(),
    )?;
    let source = format!(
        r#"<save><region id="Progressions"><node id="root"><children>
        <node id="Progression">
            <attribute id="Name" type="LSString" value="Example"/>
            <attribute id="UUID" type="guid" value="{MULTICLASS}"/>
            <attribute id="TableUUID" type="guid" value="{WIZARD_SPELLS}"/>
            <attribute id="Level" type="uint8" value="1"/>
            <attribute id="ProgressionType" type="uint8" value="0"/>
            <attribute id="Selectors" type="LSString" value="Other(keep);SelectSpells({ID},1,0); SelectSpells( {ID} , 1 ,0,Foo);AddSpells({ID},,,,AlwaysPrepared)"/>
        </node>
        <!-- Preserve unrelated UTF-8 content — including accented names. -->
    </children></node></region></save>"#
    );
    db.index(PROGRESSIONS, source.clone())?;
    let wizard =
        Target::parse(&format!("Progression/{}", MULTICLASS.to_ascii_uppercase()))?.unwrap();
    assert!(Target::parse("Progression/invalid").is_err());
    let mut value = db.base(&wizard)?;
    for wrong in [json!(2), json!(-1), json!(1.5), json!("1")] {
        value["SelectSpells[2].Count"] = wrong;
        assert!(db.prepare([(&wizard, &value)]).is_err());
    }
    value["SelectSpells[2].Count"] = json!(2);
    for wrong in [json!(WIZARD_SPELLS), json!("bad),Other("), json!(true)] {
        value["SelectSpells[2].SpellList"] = wrong;
        assert!(db.prepare([(&wizard, &value)]).is_err());
    }
    value["SelectSpells[2].SpellList"] = json!(SCROLLS);
    value["AddSpells[1].SpellList"] = json!(SCROLLS);
    let changed = db.encode([(&wizard, &value)])?;
    let expected = source
        .replace(&format!("( {ID} , 1 ,"), &format!("( {SCROLLS} , 2 ,"))
        .replace(&format!("AddSpells({ID}"), &format!("AddSpells({SCROLLS}"));
    assert_eq!(
        changed[&format!("Data/{PROGRESSIONS}")],
        expected.as_bytes()
    );
    let list = Target::SpellList(SCROLLS.into());
    let duplicate = json!(["A", "A"]);
    let faults = db
        .prepare([(&wizard, &value), (&list, &duplicate)])
        .err()
        .unwrap();
    assert_eq!(faults.len(), 2);
    assert_eq!(faults[&wizard], faults[&list]);
    assert!(faults[&wizard].contains("SelectSpells[2].Count"));
    db.index(
        "Public/SharedDev/Lists/SpellLists.lsx",
        format!("<save>{}</save>", make_list(SCROLLS, "A;B")),
    )?;
    assert!(db.prepare([(&wizard, &value)]).is_err());
    db.index("Public/Shared/Progressions/Progressions.lsx", source)?;
    assert!(db.base(&wizard).is_err());
    Ok(())
}

#[test]
fn precise_numeric_and_list_edits() -> io::Result<()> {
    let mut db = Database::default();
    let text = "new entry \"A\"\r\ntype \"SpellData\"\r\ndata \"Level\" \"1\"\r\ndata \"TargetRadius\" \"18\"\r\ndata \"SpellProperties\" \"raw\"\r\nnew entry \"B\"\r\ntype \"SpellData\"\r\nusing \"A\"\r\ndata \"Level\" \"3\"\r\n";
    let lsx = format!(
        r#"<save><region id="SpellLists"><node id="SpellList"><attribute id="UUID" type="guid" value="{ID}"/><attribute id="Spells" type="LSString" value="A"/></node></region></save>"#
    );
    db.index(FILE, text.into())?;
    db.index(LIST, lsx.clone())?;
    let a = Target::SpellData("A".into());
    let b = Target::SpellData("B".into());
    let list = Target::SpellList(ID.into());
    let mut one = db.base(&a)?;
    let mut two = db.base(&b)?;
    assert_eq!(one["Level"], 1);
    assert_eq!(db.base(&list)?, json!(["A"]));
    assert!(db.validate_change(&list, &json!(["NotASpell"])).is_err());
    assert!(db.validate_change(&b, &json!({"Level":11})).is_err());
    assert!(db.validate_change(&b, &json!({"Power":1})).is_err());
    assert!(db.validate_change(&b, &json!({"Level":"2"})).is_err());
    one["TargetRadius"] = json!(21);
    two["Level"] = json!(2);
    let output = db.encode([(&b, &two), (&list, &json!(["A", "B"])), (&a, &one)])?;
    assert_eq!(
        output[&format!("Data/{FILE}")],
        text.replace("\"18\"", "\"21\"")
            .replace("\"3\"", "\"2\"")
            .as_bytes()
    );
    assert_eq!(
        output[&format!("Data/{LIST}")],
        lsx.replace("value=\"A\"", "value=\"A;B\"").as_bytes()
    );
    assert!(db.encode([(&a, &one), (&a, &one)]).is_err());
    assert!(db.encode([(&b, &db.base(&b)?)])?.is_empty());
    Ok(())
}

#[test]
#[ignore = "Requires installed BG3 stock archives under BG3_INSTALL"]
fn retail_spell_records() -> io::Result<()> {
    let data = PathBuf::from(std::env::var_os("BG3_INSTALL").unwrap()).join("Data");
    let db = Database::open(&data)?;
    let target = Target::SpellData(MAGIC.into());
    let mut edit = db.base(&target)?;
    eprintln!(
        "{} files, {} spell names, {} duplicate targets, Magic Missile {edit}",
        db.files.len(),
        db.names.len(),
        db.duplicates.len()
    );
    assert_eq!(edit["AmountOfTargets"], 3);
    assert_eq!(edit["TargetRadius"].as_f64(), Some(18.0));
    edit["TargetRadius"] = json!(21);
    let list = &Target::SpellList(SCROLLS.into());
    let attrs = attributes(&db.files[LIST], SCROLLS)?;
    assert_eq!(attrs["Name"], "Fighter, Eldritch Knight spell scroll list");
    let mut archive = Archive::open(&data.join("Shared.pak"))?;
    let classes = archive.read("Public/Shared/ClassDescriptions/ClassDescriptions.lsx")?;
    let subclass = attributes(
        std::str::from_utf8(&classes).map_err(io::Error::other)?,
        "b722614a-303f-411a-bb19-a1882ad1f4cc",
    )?;
    assert_eq!(subclass["Name"], "EldritchKnight");
    assert_eq!(subclass["SpellList"], SCROLLS);
    let mut names = db.base(list)?;
    eprintln!(
        "Selected {list:?} in {} with {} entries",
        db.record(list)?.file,
        names.as_array().unwrap().len()
    );
    names.as_array_mut().unwrap().retain(|v| v != MAGIC);
    assert_eq!(names.as_array().unwrap().len(), 57);
    let changed = db.encode([(&target, &edit), (list, &names)])?;
    assert_eq!(changed.len(), 2);
    let mut copy = Database::default();
    for (path, bytes) in changed {
        copy.index(
            path.strip_prefix("Data/").unwrap(),
            String::from_utf8(bytes).unwrap(),
        )?;
    }
    assert_eq!(copy.base(&target)?["TargetRadius"].as_f64(), Some(21.0));
    assert_eq!(copy.base(list)?, names);
    Ok(())
}
