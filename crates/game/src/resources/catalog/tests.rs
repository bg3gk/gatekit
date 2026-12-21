use super::*;

#[test]
fn loose_queue_uses_keys_independent_of_paths() -> io::Result<()> {
    let root = std::env::temp_dir().join(crate::profile::unique()?);
    let mut inputs = Vec::new();
    for (provider, path, bytes) in [
        (
            "first",
            "Data/Public/A/Stats/Generated/Data/Base.txt",
            b"new entry \"Fire\"\ntype \"SpellData\"".as_slice(),
        ),
        (
            "second",
            "Data/Public/B/Stats/Generated/Data/New.txt",
            b"new entry \"Fire\"\ntype \"SpellData\"".as_slice(),
        ),
    ] {
        let dir = root.join(provider);
        let file = dir.join(path);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, bytes)?;
        fs::write(dir.join("Data/Asset.dds"), provider)?;
        inputs.push(Input {
            provider: provider.into(),
            path: dir,
            variant: String::new(),
        });
    }
    let catalog = Catalog::open(None, &inputs, vec![])?;
    let candidates = catalog.lookup("asset.DDS").collect::<Vec<_>>();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[1].range(1, 3)?, b"eco");
    assert!(candidates[0].range(4, 5).is_err());
    let report = catalog.query(&Query {
        key: Some("Fire".into()),
        ..Default::default()
    })?;
    assert_eq!(report["collisions"], 1);
    assert_eq!(report["rows"][0]["scope"], "SpellData");
    drop(catalog);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn provider_order_and_ambiguous_pak_reads() -> io::Result<()> {
    let root = std::env::temp_dir().join(crate::profile::unique()?);
    fs::create_dir(&root)?;
    let mut inputs = vec![];
    for (name, data) in [
        (
            "base",
            crate::content::tests::pack(&[("File.DDS", b"original")]),
        ),
        (
            "patch",
            crate::content::tests::pack(&[("FILE.dds", b"first"), ("file.dds", b"second")]),
        ),
    ] {
        let path = root.join(format!("{name}.pak"));
        fs::write(&path, data)?;
        inputs.push(Input {
            provider: name.into(),
            path,
            variant: String::new(),
        });
    }
    let q = Query {
        path: Some("file.dds".into()),
        range: Some((1, 3)),
        ..Default::default()
    };
    let cat = Catalog::open(None, &inputs, vec![])?;
    assert_eq!(cat.lookup("File.dds").count(), 3);
    assert!(cat.query(&q).is_err());
    let generation = cat.query(&Query::default())?["generation"].clone();
    drop(cat);
    inputs.reverse();
    let cat = Catalog::open(None, &inputs, vec![])?;
    let page = cat.query(&q)?;
    assert_ne!(generation, page["generation"]);
    assert_eq!(page["rows"][0]["range"]["bytes"], json!(b"rig"));
    drop(cat);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn xml_state_scope_includes_input_mode_and_owner() -> io::Result<()> {
    let text = br#"<ls:StateMachine xmlns:ls="clr-namespace:ls;assembly=Code">
      <ls:State Name="HUD" Layout="UI" Owner="Player"/>
      <!-- <ls:State Name="old" Layout="UI" Owner="Player"/> -->
      <ls:State Name="HUD" Layout="UI" Owner="Camera"/>
      </ls:StateMachine>"#;
    let keys = keys::decode("gui/statemachines/keyboard.xaml", "ui", text, false)?;
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0].scope, keys[1].scope);
    let pad = keys::decode("gui/statemachines/controller.xaml", "ui", text, false)?;
    assert_ne!(keys[0].scope, pad[0].scope);
    Ok(())
}

#[test]
fn exported_links_use_the_target_type_and_scope() -> io::Result<()> {
    let source = br#"<save>
      <node id="ClassDescription"><attribute id="UUID" value="cleric"/>
        <attribute id="ProgressionTableUUID" value="table"/></node>
      <node id="Progression"><attribute id="UUID" value="level"/>
        <attribute id="TableUUID" value="table"/></node>
      <node id="GameObjects"><attribute id="MapKey" value="template"/>
        <attribute id="Stats" value="potion"/></node>
      <node id="dialog"><attribute id="UUID" value="scene"/>
        <attribute id="TimelineId" value="track"/></node>
      <node id="EffectComponent"><attribute id="ID" value="voice"/>
        <attribute id="DialogNodeId" value="node"/>
        <attribute id="ReferenceId" value="reference"/></node>
      <region id="SoundBank"><node id="Resource"><attribute id="ID" value="sound"/>
        <attribute id="SourceFile" value="music.bnk"/>
        <attribute id="SoundEventUUID" value="event"/></node></region>
      <node id="VirtualTextureBank"><node id="Resource"><attribute id="ID" value="page"/>
        <attribute id="SourceFile" value=""/>
        <attribute id="GTexFileName" value="page.gtp"/></node></node>
    </save>"#;
    for (kind, scope, id, link) in [
        ("class", "ClassDescription", "cleric", "table"),
        ("progression", "Progression", "level", "table"),
        ("template", "RootTemplate", "template", "potion"),
        ("dialog", "Dialog", "scene", "track"),
        ("timeline", "TimelineComponent/node", "voice", "reference"),
        ("bank", "SoundBank", "sound", "music.bnk"),
        ("bank", "SoundEventUUID", "event", "sound"),
        ("bank", "VirtualTextureBank", "page", "page.gtp"),
    ] {
        let records = keys::decode("fixture.lsx", kind, source, false)?;
        let row = records.iter().find(|row| row.scope == scope).unwrap();
        assert_eq!(row.key, id);
        assert_eq!(row.link.as_deref(), Some(link));
    }
    assert_eq!(
        keys::kind("public/example/lists/spelllists.lsf"),
        "spell-list"
    );
    Ok(())
}

fn sample(name: &str) -> io::Result<PathBuf> {
    PathBuf::from(std::env::var_os(name).ok_or_else(|| fail(name))?).canonicalize()
}

#[test]
fn localization_identity_tracks_the_language_and_roles_not_the_title() -> io::Result<()> {
    let body =
        br#"<contentList><content contentuid="hExample" version="5">title</content></contentList>"#;
    let one =
        |path: &str| keys::decode(path, "localization", body, false).map(|v| v[0].scope.clone());
    let en = one("mods/owner/localization/english/english.xml")?;
    assert_eq!(en, one("mods/other/localization/english/renamed.xml")?);
    assert_ne!(en, one("mods/other/localization/german/english.xml")?);
    assert_ne!(
        en,
        one("mods/owner/localization/english/gender/neutral/english.xml")?
    );
    assert_ne!(en, one("mods/owner/localization/english/english_to_f.xml")?);
    Ok(())
}

#[test]
#[ignore = "Read one member in each bank and continuation of GATEKIT_TEST_BG3_DATA"]
fn installed_archive_ranges() -> io::Result<()> {
    let data = sample("GATEKIT_TEST_BG3_DATA")?;
    let cat = Catalog::open(Some(&data), &[], vec![])?;
    let mut parts = BTreeMap::<(u32, u32), Member>::new();
    for item in cat
        .members()
        .filter(|m| m.size().is_some_and(|len| len > 0))
    {
        parts
            .entry((item.row.source, item.part().unwrap()))
            .and_modify(|earlier| {
                if item.size() < earlier.size() {
                    *earlier = item
                }
            })
            .or_insert(item);
    }
    assert!(cat.sources.len() >= 28 && parts.len() > cat.sources.len());
    for (path, id, target) in [
        (
            "Public/Shared/ClassDescriptions/ClassDescriptions.lsx",
            "114e7aee-d1d4-4371-8d90-8a2080592faf",
            "64474b62-b4f5-46b3-b94a-c676c6da3116",
        ),
        (
            "Public/Shared/Progressions/Progressions.lsx",
            "1dbce574-fff1-49be-b7da-704f9b73cad9",
            "64474b62-b4f5-46b3-b94a-c676c6da3116",
        ),
        (
            "Public/Shared/Content/Assets/Sounds/Spells/[PAK]_Spells/_merged.lsf",
            "082a8bcd-9c2e-4c9a-97cd-5314baca720c",
            "1b158c41-ad91-2ce5-c2f4-385eabb2e9da",
        ),
    ] {
        let report = cat.query(&Query {
            path: Some(path.into()),
            key: Some(id.into()),
            ..Default::default()
        })?;
        assert_eq!(
            report["rows"][0]["contributions"][0]["link"], target,
            "{path}"
        );
    }
    for ((source, part), m) in &parts {
        let len = m.size().unwrap();
        let count = len.min(32) as usize;
        let bytes = m.range(len - count as u64, count)?;
        assert_eq!(bytes.len(), count);
        assert!(m.range(len, 1).is_err());
        assert!(cat.lookup(m.path()).any(|p| p.row == m.row));
        eprintln!("{source}/{part} {} {}", m.path(), bytes.len());
    }
    eprintln!(
        "{} archives / {} parts / {} members",
        cat.sources.len(),
        parts.len(),
        cat.rows.len()
    );
    Ok(())
}

#[test]
#[ignore = "Pair a small PAK, GKM and loose Data copy with identical virtual paths"]
fn paired_archive_bytes() -> io::Result<()> {
    let pak = sample("GATEKIT_TEST_FIRST_PAK")?;
    let gkm = sample("GATEKIT_TEST_GKM")?;
    let loose = sample("GATEKIT_TEST_LOOSE")?;
    let archive = gatekit_session::packages::verify(&gkm)?;
    let index = gatekit_session::packages::index(&archive)?;
    let paths = [
        ("test/pak".into(), pak),
        (index.package.clone(), gkm),
        ("test/loose".into(), loose),
    ];
    let inputs = paths.map(|(provider, path)| Input {
        provider,
        path,
        variant: String::new(),
    });
    let cat = Catalog::open(None, &inputs, vec![index])?;
    assert_eq!(cat.sources.len(), 3);
    let mut compared = 0;
    for group in cat
        .rows
        .chunk_by(|a, b| cat.get(*a).path().eq_ignore_ascii_case(cat.get(*b).path()))
    {
        assert_eq!(group.len(), 3);
        let first = cat.get(group[0]);
        let bytes = first.range(0, first.size().unwrap() as usize)?;
        for row in &group[1..] {
            let item = cat.get(*row);
            assert_eq!(item.size(), first.size());
            assert_eq!(item.range(0, bytes.len())?, bytes);
        }
        compared += 1;
        eprintln!("{} {} bytes", first.path(), bytes.len());
    }
    assert!(compared > 0);
    Ok(())
}
