use super::*;
use crate::content::tests::pack;
use gatekit_i18n::{Entry, Gender, loca};
use std::io::Write;

fn empty(home: &Path) -> Library {
    Library {
        home: home.into(),
        installed: BTreeMap::new(),
        state: Selection::default(),
        bundles: vec![],
        order: vec![],
        observed: None,
        issues: vec![],
    }
}

fn standard(candidate: &str, version: u16) -> Entry {
    Entry {
        handle: "hTesting".into(),
        version,
        text: candidate.into(),
    }
}

#[test]
fn assets_follow_their_module_across_archives_and_independent_toggles() -> io::Result<()> {
    crate::content::tests::fixture(|dir, root, _| {
        let a = include_str!("../../../../fixtures/ModDev/Mods/GateKitModDev/meta.lsx");
        let b = include_str!("../../../../fixtures/Research/Mods/GateKitResearch/meta.lsx");
        let first = modules::parse(a)?;
        let second = modules::parse(b)?;
        let shared = "Public/Game/GUI/Assets/Test.DDS";
        let local = "Data/Public/GateKitModDev/GUI/Assets/Local.DDS";
        let input = dir.join("Bundle");
        let pa = input.join("Mods/A.pak");
        fs::create_dir_all(pa.parent().unwrap())?;
        fs::create_dir_all(input.join(local).parent().unwrap())?;
        fs::write(input.join(local), b"loose A")?;
        fs::write(
            &pa,
            pack(&[("Mods/A/meta.lsx", a.as_bytes()), (shared, b"A")]),
        )?;
        fs::write(
            input.join("Mods/B.pak"),
            pack(&[("Mods/B/meta.lsx", b.as_bytes()), (shared, b"B")]),
        )?;
        install(root, &input, &|_| Ok(()))?;
        toggle(root, &["Bundle".into()], true)?;
        let ranks = positions([
            "gatekit:test/icon".into(),
            format!("bg3:{}", second.uuid),
            format!("bg3:{}", first.uuid),
        ]);
        for enabled in [true, false, true] {
            toggle(root, std::slice::from_ref(&first.uuid), enabled)?;
            let lib = Library::snapshot(root, &|_| Ok(()))?;
            assert_eq!(
                loose_owner(&lib.bundles[0], local),
                enabled.then(|| format!("bg3:{}", first.uuid))
            );
            let mut plan = changes::Resolution::new(root);
            let target = format!("Data/{shared}");
            plan.loose(&target, input.join(local), "gatekit:test/icon".into(), 1);
            match_icons(&lib, &ranks, &mut plan, &|_| Ok(()))?;
            let row = plan.preview().next().unwrap();
            let id = if enabled { &first.uuid } else { &second.uuid };
            assert_eq!(row["source"], format!("bg3:{id}"));
            assert_eq!(
                row["history"].as_array().unwrap().len(),
                if enabled { 3 } else { 2 }
            );
            let mut files = project::Collect::local_bundle(root, &pa, &|_| Ok(()))?;
            let mut imported = BTreeSet::new();
            plan.publish(&mut files, &mut imported)?;
            assert_eq!(
                fs::read(&files.items[&target].0)?,
                if enabled { b"A" } else { b"B" }
            );
            let local_files = deployment(root, &dir.join("missing"), &[], &[])?;
            compile_content(root, &[], local_files.assets, &mut files, &mut imported)?;
            assert_eq!(files.items.contains_key(local), enabled);
        }
        Ok(())
    })
}

#[test]
fn ambiguous_module_folders_are_independent_of_enumeration_order() -> io::Result<()> {
    let one = Module {
        uuid: "a".to_owned(),
        folder: "Shared".to_owned(),
        ..Default::default()
    };
    let mut two = one.clone();
    two.uuid = "b".into();
    two.enabled = true;
    let mut b = bundle("Pair".into(), Path::new("."), Vec::new(), true, true)?;
    b.modules = vec![one.clone(), two.clone()];
    let packed = [("A".to_owned(), one.clone()), ("B".to_owned(), two.clone())];
    for _ in 0..2 {
        assert_eq!(
            asset_owner(&b, "shared", Some(&packed)).as_deref(),
            Some("import:Pair")
        );
        assert_eq!(
            asset_owner(&b, "shared", None).as_deref(),
            Some("import:Pair")
        );
        assert_eq!(asset_owner(&b, "A", Some(&packed)), None);
        assert_eq!(
            asset_owner(&b, "B", Some(&packed)).as_deref(),
            Some("bg3:b")
        );
        assert_eq!(asset_owner(&b, "Game", Some(&packed[..1])), None);
        assert_eq!(
            asset_owner(&b, "Game", Some(&packed[1..])).as_deref(),
            Some("bg3:b")
        );
        b.modules.reverse();
    }
    Ok(())
}

#[test]
#[ignore = "Set GATEKIT_LOOSE_PROBE to the generated import and BG3_INSTALL to the game"]
fn managed_loose_probe_order() -> io::Result<()> {
    let base = profile::resolve(&PathBuf::from(
        std::env::var_os("GATEKIT_LOOSE_PROBE").unwrap(),
    ))?;
    let data = PathBuf::from(std::env::var_os("BG3_INSTALL").unwrap()).join("Data");
    let home = base
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| fail("Missing probe path"))?;
    let mut lib = empty(home);
    let id = "GateKitLooseProbe";
    assert_eq!(base, bundle_path(home, id)?);
    let files = project::Collect::local_bundle(home, &base, &|_| Ok(()))?;
    let hashes = files
        .items
        .iter()
        .map(|(name, (_, digest))| (name.clone(), digest.clone()))
        .collect::<Files>();
    assert_eq!(hashes.len(), 3);
    lib.bundles.push(bundle(
        id.into(),
        &base,
        hashes.keys().cloned().collect(),
        true,
        true,
    )?);
    lib.state.imports.insert(id.into(), hashes.clone());
    let examples = crate::project::author::samples::examples();
    let arcana = crate::packages::verify(&examples.join("resources"))?;
    let frost = crate::packages::verify(&examples.join("overrides"))?;
    let title = gatekit_i18n::stable_handle("gatekit/arcana", "spells.title");
    let learned = gatekit_i18n::stable_handle("gatekit/arcana", "spells.learned");
    let fireball = "h297f1716g8822g481fgb2bcg6c7a0f6f757c";
    for language in ["ru", "de"] {
        let catalog = game_messages(&[&arcana, &frost], language)?;
        for last in [false, true] {
            let mut order = [
                "import:GateKitLooseProbe",
                "gatekit:gatekit/arcana",
                "gatekit:gatekit/frost",
            ];
            if last {
                order.rotate_left(1)
            }
            let ranks = positions(order.map(str::to_owned));
            let mut preview = Preview::default();
            let shown = archives(&lib, &ranks, &catalog, &data, Some(&mut preview), &|_| {
                Ok(())
            })?;
            let plan = archives(&lib, &ranks, &catalog, &data, None, &|_| Ok(()))?;
            assert_eq!(shown, plan);
            let rows = &plan.groups[&Variant::default()];
            let check = |key: &str, expected: &str, version: u16| {
                let actual = rows.iter().find(|row| row.handle == key).unwrap();
                assert_eq!(actual.text, expected);
                assert_eq!(actual.version, version);
                println!(
                    "{language} loose-last={last} {key} v{version} {} bytes {expected}",
                    expected.len()
                );
            };
            if language == "ru" {
                if last {
                    check(&title, "GateKitLoose-RU-XML-Title", 4);
                    check(fireball, "GateKitLoose-RU-LOCA-Spell", 2);
                    assert!(plan.changes.is_empty());
                } else {
                    check(&title, "Стихийная магия", 2);
                    check(fireball, "Огненная сфера", 2);
                    assert_eq!(plan.changes.len(), 2);
                }
                check(&learned, "Новое заклинание «[2]» у персонажа [1].", 1);
            } else {
                check(&title, "Arcane spells", 2);
                if last {
                    check(&learned, "GateKitLoose-EN-Learned-[1]-[2]", 7);
                } else {
                    check(&learned, "[1] learned [2].", 1);
                }
                assert!(plan.changes.is_empty());
            }
            for (provider, members) in &plan.changes {
                let projected = plan.project_loose(provider, members, "Russian")?;
                let entries =
                    gatekit_i18n::native_entries(&projected, provider.target.ends_with(".loca"), 2)
                        .map_err(io::Error::other)?;
                assert!(rows.contains(&entries[0]));
                assert!(entries[1].text.ends_with("-Control-Only"));
            }
        }
    }
    for (name, hash) in hashes {
        assert_eq!(digest(&base.join(name))?, hash)
    }
    Ok(())
}

#[test]
fn mixed_loose_projections_use_the_owned_source_and_leave_originals_intact() -> io::Result<()> {
    crate::content::tests::fixture(|dir, _, _| {
        let home = dir.join("library");
        fs::create_dir_all(home.join("GateKit"))?;
        let mut lib = empty(&home);
        let base = bundle_path(&home, "loose")?;
        let xml = "Data/Mods/GustavX/Localization/Russian/Strings.xml";
        let binary = "Data/Localization/Russian/Strings.loca";
        let inactive = "Data/Localization/English/Strings.loca";
        let bytes = loca::write(&[standard("original", 3)]).unwrap();
        let original=br#"<contentList><!-- untouched --><content contentuid="hTesting" version="3">original</content><content contentuid="other" extra="keep">&#65;</content></contentList>"#;
        for (target, data) in [
            (xml, original.as_slice()),
            (binary, &bytes),
            (inactive, &bytes),
        ] {
            let file = base.join(target);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::File::create_new(&file)?.write_all(data)?;
        }
        let mut files = project::Collect::local_bundle(&home, &base.join("Data"), &|_| Ok(()))?;
        let hashes = files
            .items
            .iter()
            .map(|(name, (_, digest))| (name.clone(), digest.clone()))
            .collect::<Files>();
        lib.bundles.push(bundle(
            "loose".into(),
            &base,
            hashes.keys().cloned().collect(),
            true,
            true,
        )?);
        lib.state.imports.insert("loose".into(), hashes.clone());
        let mut catalog = Messages::new("ru");
        catalog
            .add(
                "kit/mod",
                "ru",
                r#"{"overrides":{"bg3":{"hTesting":"updated <tag>"}}}"#,
            )
            .unwrap();
        let ranks = positions(["import:loose".into(), "gatekit:kit/mod".into()]);
        let mut preview = Preview::default();
        let shown = archives(&lib, &ranks, &catalog, dir, Some(&mut preview), &|_| Ok(()))?;
        let actual = archives(&lib, &ranks, &catalog, dir, None, &|_| Ok(()))?;
        assert_eq!(shown, actual);
        assert_eq!(actual.changes.len(), 2);
        assert_eq!(
            actual.groups[&Variant::default()],
            vec![standard("updated <tag>", 3)]
        );
        assert!(
            files
                .derived_loose(xml, &base.join(binary), b"wrong provider")
                .is_err()
        );
        actual.publish(&mut files, "Russian")?;
        let derived = fs::read_to_string(&files.items[xml].0)?;
        assert_eq!(
            derived,
            std::str::from_utf8(original)
                .unwrap()
                .replace("original", "updated &lt;tag&gt;")
        );
        assert_eq!(
            loca::read(&fs::read(&files.items[binary].0)?).unwrap(),
            vec![standard("updated <tag>", 3)]
        );
        assert_eq!(files.items[inactive].0, base.join(inactive));
        for (name, hash) in hashes {
            assert_eq!(digest(&base.join(name))?, hash)
        }
        let reverse = positions(["gatekit:kit/mod".into(), "import:loose".into()]);
        let loose = archives(&lib, &reverse, &catalog, dir, None, &|_| Ok(()))?;
        assert!(loose.changes.is_empty());
        assert_eq!(
            loose.groups[&Variant::default()],
            vec![standard("original", 3)]
        );
        fs::write(base.join(xml), b"<contentList/>")?;
        assert!(archives(&lib, &ranks, &catalog, dir, None, &|_| Ok(())).is_err());
        lib.bundles[0].enabled = false;
        let off = archives(&lib, &ranks, &catalog, dir, None, &|_| Ok(()))?;
        assert!(off.changes.is_empty());
        assert_eq!(
            off.groups[&Variant::default()],
            vec![standard("updated <tag>", 1)]
        );
        Ok(())
    })
}

#[test]
fn regional_stock_precedes_fallback_and_supplies_variant_versions() -> io::Result<()> {
    crate::content::tests::fixture(|dir, _, _| {
        let lib = empty(dir);
        let stock = dir.join("Localization/Spanish/Spanish.pak");
        fs::create_dir_all(stock.parent().unwrap())?;
        let bytes = loca::write(&[standard("Base", 5)]).unwrap();
        fs::File::create_new(&stock)?
            .write_all(&pack(&[("Localization/Spanish/Spanish.loca", &bytes)]))?;
        let ranks = positions(["gatekit:kit/mod".into()]);
        let mut spanish = Messages::new("es");
        let fallback = r#"{
            "overrides":{"bg3":{"hTesting":"English"}},
            "variants":{"female":{"overrides":{"bg3":{"hTesting":"English F"}}}}
        }"#;
        spanish.add("kit/mod", "en", fallback).unwrap();
        let mut preview = Preview::default();
        let base = archives(&lib, &ranks, &spanish, dir, Some(&mut preview), &|_| Ok(()))?;
        assert!(base.groups.is_empty());
        assert_eq!(preview.conflicts[0]["source"], "bg3");
        assert_eq!(preview.conflicts[0]["result"], "Base");
        let mut regional = Messages::new("es-419");
        regional.add("kit/mod", "en", fallback).unwrap();
        let parent = archives(&lib, &ranks, &regional, dir, None, &|_| Ok(()))?;
        assert_eq!(
            parent.groups[&Variant::default()],
            vec![standard("Base", 5)]
        );
        assert_eq!(parent.groups.len(), 1);
        regional
            .add(
                "kit/mod",
                "es-419",
                r#"{"variants":{"female.neutral":{"overrides":{"bg3":{"hTesting":"Regional"}}}}}"#,
            )
            .unwrap();
        let selected = archives(&lib, &ranks, &regional, dir, None, &|_| Ok(()))?;
        assert_eq!(
            selected.groups[&Variant {
                speaker: Gender::Female,
                listener: Gender::Neutral
            }],
            vec![standard("Regional", 5)]
        );
        Ok(())
    })
}

#[test]
fn rankings_cover_every_pair_and_alternating_triples() -> io::Result<()> {
    let dir = crate::content::tests::scratch_dir()?;
    let home = dir.join(format!("native-{}", profile::unique()?));
    fs::create_dir(&home)?;
    let mut lib = empty(&home);
    for id in ["a", "b"] {
        let target = format!("Mods/{id}.pak");
        let file = bundle_path(&home, id)?.join(&target);
        fs::create_dir_all(file.parent().unwrap())?;
        let other = Entry {
            handle: format!("unrelated-{id}"),
            text: "keep".into(),
            version: 4,
        };
        let rows = [standard(id, 3), other.clone()];
        let data = loca::write(&rows).map_err(io::Error::other)?;
        let xml = gatekit_i18n::xml::write(&rows).map_err(io::Error::other)?;
        let misc = loca::write(&[other]).map_err(io::Error::other)?;
        let pak = pack(&[
            ("Localization/Russian/messages.loca", &data),
            ("Localization/Russian/messages.xml", &xml),
            ("Localization/Russian/other.loca", &misc),
        ]);
        fs::File::create_new(&file)?.write_all(&pak)?;
        lib.state.imports.insert(
            id.into(),
            BTreeMap::from([(target.clone(), digest(&file)?)]),
        );
        lib.bundles.push(Bundle {
            id: id.into(),
            name: id.into(),
            path: file,
            kind: "override",
            managed: true,
            projected: false,
            enabled: true,
            modules: vec![],
            issues: vec![],
            files: vec![target],
            artwork: None,
        });
    }
    for (order, expected) in [
        (vec!["import:a", "import:b"], None),
        (vec!["import:a", "gatekit:a/one"], Some("one")),
        (vec!["gatekit:a/one", "import:a"], Some("a")),
        (vec!["gatekit:a/one", "gatekit:a/two"], Some("two")),
        (vec!["import:a", "gatekit:a/one", "import:b"], Some("b")),
        (
            vec!["gatekit:a/one", "import:a", "gatekit:a/two"],
            Some("two"),
        ),
    ] {
        let mut messages = Messages::new("ru");
        for source in &order {
            if let Some(id) = source.strip_prefix("gatekit:") {
                let text = id.split_once('/').unwrap().1;
                messages
                    .add(
                        id,
                        "ru",
                        &json!({"overrides":{"bg3":{"hTesting":text}}}).to_string(),
                    )
                    .unwrap()
            }
        }
        for bundle in &mut lib.bundles {
            bundle.enabled = order.contains(&format!("import:{}", bundle.id).as_str())
        }
        let ranks = positions(order.iter().map(|s| s.to_string()));
        let mut preview = Preview::default();
        let display = archives(&lib, &ranks, &messages, &dir, Some(&mut preview), &|_| {
            Ok(())
        })?;
        let published = archives(&lib, &ranks, &messages, &dir, None, &|_| Ok(()))?;
        assert_eq!(display, published);
        assert_eq!(preview.conflicts.len(), 1);
        let summary = &preview.conflicts[0];
        assert_eq!(summary["history"].as_array().unwrap().len(), order.len());
        if let Some(expected) = expected {
            let actual = &published.groups[&Variant::default()][0];
            assert_eq!(actual.text, expected);
            assert_eq!(summary["source"], *order.last().unwrap());
            assert_eq!(summary["result"], expected);
            if order.contains(&"import:a") {
                assert_eq!(actual.version, 3)
            }
            let should_project = order.contains(&"import:a") && expected != "a";
            assert_eq!(published.changes.len(), usize::from(should_project));
            for (provider, members) in &published.changes {
                assert_eq!(provider.target, "Mods/a.pak");
                assert_eq!(members.len(), 2);
                let mut archive = Archive::open(&provider.path)?;
                let replacements = published.replacements(&mut archive, members, "Russian")?;
                assert_eq!(replacements.len(), 2);
                assert!(!replacements.contains_key("Localization/Russian/other.loca"));
                let records =
                    loca::read(&replacements["Localization/Russian/messages.loca"]).unwrap();
                assert_eq!(records[0], *actual);
                assert_eq!(records[1].text, "keep");
                assert_eq!(
                    gatekit_i18n::xml::read(&replacements["Localization/Russian/messages.xml"])
                        .unwrap(),
                    records
                );
            }
        } else {
            assert!(published.groups.is_empty() && published.changes.is_empty());
            assert_eq!(summary["reason_code"], "unverified_native");
        }
    }
    let mut messages = Messages::new("ru");
    messages
        .add(
            "a/one",
            "ru",
            r#"{"overrides":{"bg3":{"hTesting":"fixed"}}}"#,
        )
        .unwrap();
    let ranks = positions(["import:a".into(), "gatekit:a/one".into()]);
    lib.bundles[0].managed = false;
    lib.bundles[0].enabled = true;
    lib.bundles[1].enabled = false;
    assert!(archives(&lib, &ranks, &messages, &dir, None, &|_| Ok(())).is_err());
    let mut preview = Preview::default();
    archives(&lib, &ranks, &messages, &dir, Some(&mut preview), &|_| {
        Ok(())
    })?;
    assert_eq!(preview.conflicts[0]["reason_code"], "unverified_native");
    lib.bundles[0].projected = true;
    let ordinary = archives(&lib, &ranks, &messages, &dir, None, &|_| Ok(()))?;
    assert!(ordinary.changes.is_empty());
    assert_eq!(ordinary.groups[&Variant::default()][0].text, "fixed");
    for b in &lib.bundles {
        assert_eq!(digest(&b.path)?, lib.state.imports[&b.id][&b.files[0]]);
    }
    assert_eq!(profile::resolve(&home)?.parent(), Some(dir.as_path()));
    crate::validate_tree(&home, true)?;
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn fallback_language_never_displaces_localized_pak() {
    let mut cat = Messages::new("ru");
    cat.add(
        "a/one",
        "en",
        r#"{"overrides":{"bg3":{"hTesting":"English"}}}"#,
    )
    .unwrap();
    let mut result = Resolution::new(
        cat.export_layers().unwrap(),
        &positions(["import:a".into(), "gatekit:a/one".into()]),
    );
    for text in ["Native", "Native"] {
        result.native(
            native::Native {
                entry: standard(text, 4),
                variant: Variant::default(),
                source: "import:a".into(),
                path: "A".into(),
            },
            1,
            "ru",
            0,
            None,
        );
    }
    let mut p = Preview::default();
    let groups = result.finish("ru", Some(&mut p)).unwrap().groups;
    assert_eq!(groups[&Variant::default()], vec![standard("Native", 4)]);
    assert_eq!(p.conflicts[0]["history"].as_array().unwrap().len(), 2);
}

#[test]
fn active_cards_come_from_the_resolved_static_owner() {
    let mut cat = Messages::new("pt-BR");
    cat.add(
        "a/one",
        "en",
        r#"{"mod":{"title":"Title","description":"Description"}}"#,
    )
    .unwrap();
    cat.add("a/one", "pt", r#"{"mod":{"title":"Título"}}"#)
        .unwrap();
    cat.add(
        "a/two",
        "pt",
        r#"{"overrides":{"a/one":{"mod":{"title":"Novo título"}}}}"#,
    )
    .unwrap();
    let mut p = Preview::default();
    p.card("a/one", &cat);
    p.translation_conflicts(
        &cat,
        &positions(["gatekit:a/one".into(), "gatekit:a/two".into()]),
    );
    assert_eq!(p.cards["a/one"]["mod.title"], "Novo título");
    assert_eq!(p.cards["a/one"]["mod.description"], "Description");
    assert_eq!(p.conflicts[0]["source"], "gatekit:a/two");
}

#[test]
fn independent_grammar_pairs_and_conservative_conflicts() {
    let mut cat = Messages::new("en");
    cat.add(
        "a/one",
        "en",
        r#"{
        "overrides":{"bg3":{"hTesting":"Base"}},
        "variants":{"female":{"overrides":{"bg3":{"hTesting":"Female"}}}}
    }"#,
    )
    .unwrap();
    let ranks = positions(["gatekit:a/one".into(), "import:a".into()]);
    let mut result = Resolution::new(cat.export_layers().unwrap(), &ranks);
    result.native(
        native::Native {
            entry: standard("Native", 2),
            variant: Variant::default(),
            source: "import:a".into(),
            path: "A".into(),
        },
        2,
        "en",
        0,
        None,
    );
    let groups = result.finish("en", None).unwrap().groups;
    assert_eq!(
        groups[&Variant {
            speaker: Gender::Female,
            ..Default::default()
        }][0]
            .text,
        "Female"
    );
    assert_eq!(groups[&Variant::default()][0].text, "Native");
    let mut result = Resolution::new(cat.export_layers().unwrap(), &ranks);
    for v in [1, 2] {
        result.native(
            native::Native {
                entry: standard("Native", v),
                variant: Variant::default(),
                source: "import:a".into(),
                path: "A".into(),
            },
            2,
            "en",
            0,
            None,
        );
    }
    assert!(result.finish("en", None).is_err());
}

#[test]
#[ignore = "Requires stock English and Russian PAKs under BG3_INSTALL"]
fn stock_fireball_version() -> io::Result<()> {
    let data = PathBuf::from(std::env::var_os("BG3_INSTALL").unwrap()).join("Data");
    let mut cat = Messages::new("ru");
    cat.add(
        "a/one",
        "ru",
        r#"{"overrides":{"bg3":{"h297f1716g8822g481fgb2bcg6c7a0f6f757c":"Огненная сфера"}}}"#,
    )
    .unwrap();
    let mut preview = Preview::default();
    let ranks = positions(["gatekit:a/one".into()]);
    let rows = archives(
        &empty(&data),
        &ranks,
        &cat,
        &data,
        Some(&mut preview),
        &|_| Ok(()),
    )?;
    assert_eq!(rows.groups[&Variant::default()][0].version, 2);
    assert_eq!(preview.conflicts[0]["result"], "Огненная сфера");
    Ok(())
}
