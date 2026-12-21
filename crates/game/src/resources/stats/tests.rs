use super::*;

#[test]
fn metadata_and_texture_only_inputs_skip_stock_unless_a_guest_reads_it() -> io::Result<()> {
    let root = std::env::temp_dir().join(crate::profile::unique()?);
    fs::create_dir_all(root.join("Data/GUI"))?;
    fs::write(root.join("Data/GUI/Asset.dds"), b"opaque")?;
    let path = root.join("mod.pak");
    fs::write(
        &path,
        crate::content::tests::pack(&[("Mods/A/meta.lsx", b"metadata")]),
    )?;
    let inputs = [
        Input {
            path: root.clone(),
            provider: "bg3/test".into(),
            variant: String::new(),
        },
        Input {
            path,
            provider: "bg3/module".into(),
            variant: String::new(),
        },
    ];
    assert!(!needed(&inputs, &[], &[], std::iter::empty())?);
    let guest = gatekit_packages::Generator {
        wasm: "prepare.wasm".into(),
        reads: vec![key("Target_SacredFlame")],
        writes: vec![],
    };
    assert!(needed(&inputs, &[], &[], std::iter::once(&guest))?);
    fs::create_dir_all(root.join("Data/Public/Mod/Stats/Generated/Data"))?;
    fs::write(
        root.join("Data/Public/Mod/Stats/Generated/Data/Spell_Test.txt"),
        b"",
    )?;
    assert!(needed(&inputs, &[], &[], std::iter::empty())?);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}
#[test]
#[ignore = "Read retail BG3 Data and two author-supplied native packages"]
fn installed_spells() -> io::Result<()> {
    let path = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .ok_or_else(|| fail(name))
    };
    let mut inputs = stock(&path("GATEKIT_TEST_BG3_DATA")?)?;
    for (provider, name) in [
        ("fixture/first", "GATEKIT_TEST_FIRST_PAK"),
        ("fixture/second", "GATEKIT_TEST_SECOND_PAK"),
    ] {
        inputs.push(Input {
            provider: provider.into(),
            path: path(name)?,
            variant: String::new(),
        });
    }
    eprintln!("schema {}", schema().digest()?);
    let start = std::time::Instant::now();
    let plan = scan(&inputs, &[], &[])?;
    let shared = plan
        .definitions
        .values()
        .filter(|s| s.contains("fixture/first") && s.contains("fixture/second"))
        .count();
    eprintln!(
        "elapsed {:?}, keys {}, shared {shared}, spells {}, diagnostics {} {:?}",
        start.elapsed(),
        plan.definitions.len(),
        plan.resolution.records.len(),
        plan.diagnostics.len(),
        plan.diagnostics.iter().take(6).collect::<Vec<_>>()
    );
    for id in [
        "Target_MAG_Shadow_Shadowstep",
        "Projectile_MAG_LightningArrow_Shot",
    ] {
        let record = plan
            .resolution
            .records
            .get(&key(id))
            .ok_or_else(|| fail(id))?;
        eprintln!(
            "{id} {:?} {:?} {:?}",
            record.value.as_ref().map(|v| &v["UseCosts"]),
            record.value.as_ref().map(|v| &v["TargetRadius"]),
            record
                .history
                .iter()
                .map(|c| &c.package)
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(shared, 447);
    let shadow = key("Target_MAG_Shadow_Shadowstep");
    let arrow = key("Projectile_MAG_LightningArrow_Shot");
    let choose = |k: &Key, source: &str| -> io::Result<Decision> {
        let item = plan.resolution.records[k]
            .history
            .iter()
            .find(|c| c.package == source)
            .unwrap();
        plan.resolution
            .choose(k, &["UseCosts".into()], source, item.operation.ordinal)
    };
    let forward = [
        choose(&shadow, "fixture/first")?,
        choose(&arrow, "fixture/second")?,
    ];
    let reverse = [
        choose(&shadow, "fixture/second")?,
        choose(&arrow, "fixture/first")?,
    ];
    assert_eq!(
        plan.definitions
            .iter()
            .filter(|((kind, _), providers)| kind == "SpellData"
                && providers.contains("fixture/first")
                && providers.contains("fixture/second"))
            .count(),
        112
    );
    drop(plan);
    let selected = scan(&inputs, &[], &forward)?;
    assert_eq!(selected.files.len(), 1);
    let (path, data) = selected.files.first_key_value().unwrap();
    assert!(path.ends_with("/Spell_Target.txt"));
    assert_eq!(
        format!("{:x}", Sha256::digest(data)),
        "6cefe1a1ee1ea7f66afaa3e5cd1695482fc44a913b3f683c85d34f54a6248fd7"
    );
    let value = selected.resolution.records[&shadow].value.as_ref().unwrap();
    assert_eq!(value["UseCosts"], "BonusActionPoint:1");
    assert_eq!(value["TargetRadius"], "9");
    assert_eq!(
        selected.resolution.records[&arrow].value.as_ref().unwrap()["UseCosts"],
        "ActionPoint:1;BonusActionPoint:1;"
    );
    drop(selected);
    let parent = key("Target_ShadowStep");
    let patch = Index {
        package: "fixture/level".into(),
        build: "a".repeat(64),
        requires: BTreeMap::from([(SPELL.into(), schema().digest()?)]),
        operations: vec![Operation {
            record: parent.clone(),
            native: None,
            ordinal: 0,
            path: vec!["Level".into()],
            original: None,
            action: Action::Set { value: "2".into() },
        }],
        ..Default::default()
    };
    let reversed = scan(&inputs, &[patch], &reverse)?;
    let value = reversed.resolution.records[&shadow].value.as_ref().unwrap();
    assert_eq!(value["UseCosts"], "ActionPoint:1");
    assert_eq!(value["TargetRadius"], "9");
    assert_eq!(value["Level"], "2");
    assert_eq!(
        reversed.resolution.records[&arrow].value.as_ref().unwrap()["UseCosts"],
        "BonusActionPoint:1"
    );
    assert!(reversed.resolution.references[&parent].contains(&shadow));
    assert_eq!(reversed.files.len(), 2);
    drop(reversed);
    let end = inputs.len();
    inputs.swap(end - 1, end - 2);
    let alternate = scan(&inputs, &[], &[])?;
    let value = alternate.resolution.records[&shadow]
        .value
        .as_ref()
        .unwrap();
    assert_eq!(value["UseCosts"], "BonusActionPoint:1");
    assert_eq!(value["TargetRadius"], "9");
    Ok(())
}
