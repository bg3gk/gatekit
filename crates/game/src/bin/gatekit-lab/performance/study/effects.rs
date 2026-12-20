use super::*;

fn attach(raw: &mut Value, media: bool, ids: &[&str]) {
    let mut packages = vec![];
    let mut expected = vec![];
    let mut hashes = vec![];
    for &id in ids {
        let hash = format!("{:x}", Sha256::digest(id.as_bytes()));
        let op = json!({"operation":"lab/lamp/glow","generation":2});
        let contracts = match id {
            "lab/client" => {
                json!({"imports":[{"operation":"lab/lamp/glow","generation":2,"optional":true}]})
            }
            "lab/lamp" => json!({"exports":[op]}),
            _ => json!({}),
        };
        packages.push(json!({"id":id,"version":"1.0.0","sha256":hash,"engine_provider":id=="lab/lamp","contracts":contracts}));
        expected.push(json!([id, hash]));
        hashes.push(hash);
    }
    let identity = &raw["identity"];
    let pid = identity["pid"].as_u64().unwrap();
    raw["launch"] = json!({
        "receipt":{"profile_id":"abc-def","launch":identity["session"],"build":27290467,
            "renderer":"dx11","image":identity["image"]["sha256"],"expected":expected,
            "approved":true,"diagnostic":null,"session":format!("{pid:032x}"),
            "pid":pid,"achievements_status":"Controlled","loaded":ids,"sha256":hashes,"errors":[]},
        "destination":"menu","requested_gamepad":false,
        "process_creation_filetime":pid+1,"destination_ready_filetime":pid+1+pid*10000,
        "runtime":if media {"GateKitMedia.dll"}else{"GateKit.dll"},
        "runtime_sha256":if media {"aa".repeat(32)}else{"bb".repeat(32)},
        "startup":{"profile_id":"abc-def","skip_intro":true,"inactive":true,"hidden":false},
        "locale":"en","priority":[],"packages":packages,"plan_sha256":"01".repeat(32)
    });
}

#[test]
fn strict_study_distinguishes_media_host_and_optional_dependent_effects() -> Result<()> {
    let dir = env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("effects-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let root = Scratch(dir);
    let path = root.0.join("study.toml");
    let plan = PLAN.split("\n[[group]]\nname=\"capture\"").next().unwrap();
    for (effect, media, before, after) in [
        ("host", true, vec![], vec![]),
        (
            "lab/lamp",
            false,
            vec!["lab/client", "lab/other"],
            vec!["lab/client", "lab/lamp", "lab/other"],
        ),
    ] {
        fs::write(
            &path,
            plan.replace(
                "unit=\"process\"",
                &format!("unit=\"process\"\neffect=\"{effect}\""),
            ),
        )?;
        let trial_path = root.0.join("b-5.json");
        for i in 1..=5 {
            for (label, process, plain, ids) in [
                ("a", 2 * i - 1, media, &before),
                ("b", 2 * i, false, &after),
            ] {
                let (mut raw, _) = fixture(process, process, false, false)?;
                attach(&mut raw, plain, ids);
                fs::write(
                    root.0.join(format!("{label}-{i}.json")),
                    serde_json::to_vec(&raw)?,
                )?;
            }
        }
        let result = run(&path, false)?;
        let g = &result["groups"]["passive"];
        assert_eq!(g["independent_launch_pairs"], 5);
        assert_eq!(
            g["differences"]["/process_to_destination_ready_us"]["median"],
            1000
        );
        let e = &g["launch_change"];
        if media {
            assert_eq!(e["control"], "media");
            assert_eq!(e["trial"], "empty_host");
        } else {
            assert_eq!(e["added"]["id"], "lab/lamp");
            let link = &e["changed_declared_links"][0];
            assert_eq!(link["control"]["status"], "missing_package");
            assert_eq!(link["trial"]["status"], "available");
        }
        let valid: Value = serde_json::from_slice(&fs::read(&trial_path)?)?;
        for (field, bad) in [
            ("/launch/receipt/session", json!(format!("{:032x}", 1))),
            ("/launch/receipt/image", json!("ff".repeat(32))),
            ("/launch/receipt/pid", json!(11)),
            ("/launch/receipt/approved", json!(false)),
            ("/launch/process_creation_filetime", json!(0)),
            ("/launch/destination_ready_filetime", json!(9)),
            ("/launch/destination", json!("running")),
            ("/launch/requested_gamepad", json!(true)),
            ("/launch/receipt/errors", json!(["Registration failed"])),
            ("/launch/runtime_sha256", json!("ef".repeat(32))),
            ("/launch/startup/inactive", json!(false)),
            ("/launch/priority", json!(["lab/other"])),
            ("/launch/locale", json!("fr")),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(field).unwrap() = bad;
            fs::write(&trial_path, serde_json::to_vec(&invalid)?)?;
            assert!(run(&path, false).is_err(), "accepted {field}");
        }
        let mut invalid = valid;
        invalid.as_object_mut().unwrap().remove("launch");
        fs::write(&trial_path, serde_json::to_vec(&invalid)?)?;
        assert!(run(&path, false).is_err());
    }
    Ok(())
}

#[test]
fn single_package_effect_preserves_inputs_and_dependency_order() -> Result<()> {
    let mut a = fixture(1, 1, false, false)?.0;
    let mut b = fixture(2, 2, false, false)?.0;
    attach(&mut a, false, &["lab/client", "lab/other"]);
    a["configuration"] = launch::validate(&a)?;
    for ids in [
        &["lab/client", "lab/other"][..],
        &["lab/other", "lab/client", "lab/lamp"],
        &["lab/client", "lab/interloper", "lab/other"],
        &["lab/client", "lab/other", "lab/lamp", "lab/interloper"],
    ] {
        attach(&mut b, false, ids);
        b["configuration"] = launch::validate(&b)?;
        assert!(
            launch::effect(
                "lab/lamp",
                std::slice::from_ref(&a),
                std::slice::from_ref(&b)
            )
            .is_err()
        );
    }
    attach(&mut b, false, &["lab/client", "lab/other", "lab/lamp"]);
    b["launch"]["packages"][0]["sha256"] = json!("ab".repeat(32));
    assert!(launch::validate(&b).is_err());
    for field in ["developer", "frame_timing"] {
        attach(&mut b, false, &["lab/client", "lab/other", "lab/lamp"]);
        b["launch"]["startup"][field] = json!(true);
        b["configuration"] = launch::validate(&b)?;
        assert!(
            launch::effect(
                "lab/lamp",
                std::slice::from_ref(&a),
                std::slice::from_ref(&b)
            )
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn incremental_collection_checks_launch_inputs_and_never_replaces_a_report() -> Result<()> {
    let dir = env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("incremental-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let root = Scratch(dir);
    let file = root.0.join("plan.toml");
    let plan = PLAN
        .split("\n[[group]]\nname=\"capture\"")
        .next()
        .unwrap()
        .replace(
            "unit=\"process\"",
            &format!(
                "unit=\"process\"\neffect=\"host\"\nsave_sha256=\"{}\"",
                "de".repeat(32)
            ),
        );
    fs::write(&file, &plan)?;
    let prepare =
        || collect::Job::prepare(&file, "passive", Path::new("D:/Test/GameView/Workspace"));
    let run_for = |i| -> Result<_> {
        let (mut raw, _) = fixture(i, i, false, false)?;
        attach(&mut raw, i % 2 == 1, &[]);
        raw["launch"]["save_sha256"] = json!("de".repeat(32));
        raw["launch"]["startup"]["save"] = json!("aa".repeat(32));
        raw["launch"]["destination"] = json!("running");
        Ok(raw)
    };
    let mut changed = run_for(1)?;
    changed["launch"]["save_sha256"] = json!("bc".repeat(32));
    let rejected = prepare()?.publish(changed)?;
    assert_eq!(rejected["complete"], false);
    assert!(!root.0.join("a-1.json").exists());
    let concurrent = prepare()?;
    let accepted = prepare()?.publish(run_for(1)?)?;
    assert_eq!(accepted["next"]["arm"], "trial");
    assert!(concurrent.publish(run_for(3)?).is_err());
    assert_eq!(
        accepted["sha256"],
        gatekit_game::digest(&root.0.join("a-1.json"))?
    );
    let duplicate = prepare()?.publish(run_for(1)?)?;
    assert_eq!(duplicate["complete"], false);
    assert!(!root.0.join("b-1.json").exists());
    fs::write(&file, plan.replace("0.9", "0.99"))?;
    assert!(prepare().is_err());
    fs::write(&file, &plan)?;
    let gap = root.0.join("b-2.json");
    fs::write(&gap, b"out of order")?;
    assert!(prepare().is_err());
    fs::remove_file(gap)?;
    for i in 2..=10 {
        let result = prepare()?.publish(run_for(i)?)?;
        assert_eq!(result["complete"], true, "{result}");
        assert_eq!(result["group_complete"], i == 10);
    }
    assert!(prepare().is_err());
    assert_eq!(
        run(&file, false)?["groups"]["passive"]["independent_launch_pairs"],
        5
    );
    fs::write(&file, plan.replace("Warmed menu", "Changed route"))?;
    assert!(run(&file, false).is_err());
    Ok(())
}
