use super::*;

#[test]
fn verify_decoded_png_after_relocation_and_reject_unbound_or_mutated_copies() -> Result<()> {
    let mut bytes = Vec::new();
    let rgb = [0, 128, 255, 255, 0, 0];
    {
        let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
        writer.finish()?;
    }
    let mut data = json!({"width":2,"height":1,"bytes":bytes.len(),"trigger":{}});
    assert!(verify_png(&data, &bytes).is_err());
    data["trigger"]["png_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
    let checked = verify_png(&data, &bytes)?;
    assert_eq!(checked["rgb_sha256"], format!("{:x}", Sha256::digest(rgb)));
    data["width"] = json!(3);
    assert!(verify_png(&data, &bytes).is_err());
    data["width"] = json!(2);
    bytes[0] ^= 1;
    assert!(verify_png(&data, &bytes).is_err());
    data["trigger"]["png_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
    assert!(verify_png(&data, &bytes).is_err());
    Ok(())
}

fn example() -> (Value, Value) {
    let session = "1a".repeat(16);
    let image = gatekit_game::installation::stock_images()["bg3_dx11.exe"].clone();
    let receipt = json!({
        "ticket":format!("{session}.0000000000000008"),"state":"published",
        "result":{"pid":42,"renderer":"dx11","session":"gatekit-run-10","stage":"present",
        "source":"DXGI swapchain","frame":5,"surface_generation":1,"source_qpc_100ns":212,"bytes":31,
        "trigger":{"event":"world.leave","world":12,"phase":"first_qualified_capture_scan",
        "submitted_qpc_100ns":10,"armed_qpc_100ns":40,"armed_through_qpc_100ns":103,
        "deadline_qpc_100ns":10000,"event_qpc_100ns":185,"presentation_qpc_100ns":212,
        "player_session":session,"profile_id":"test","image_sha256":image,
        "process_creation_filetime":"134420501945891853"}}
    });
    // One unrelated missing marker after the event. The measurement
    // window remains incomplete even if this pair is verified.
    let report = json!({"complete":false,"identity":{"pid":42,"created_filetime":134420501945891853u64,
        "session":"gatekit-run-10","image":{"variant":"dx11","sha256":image}},
        "frames":{"missing_callbacks":1,"duplicates":[],"rows":[
            [1,1,1,4,100,120,130,2],
            [1,1,1,5,210,220,230,3],
            [1,1,1,6,300,310,320,2],
            [1,1,1,8,400,410,420,2]
        ]}
    });
    (receipt, report)
}

#[test]
fn a_later_gap_stays_visible_and_does_not_repair_a_local_gap() -> Result<()> {
    let (shot, report) = example();
    let out = markers(&shot, &report)?;
    assert_eq!(out["complete"], true);
    assert_eq!(out["window_complete"], false);
    assert_eq!(out["window_missing_callbacks"], 1);
    assert_eq!(out["event_to_scan_100ns"], 27);
    assert_eq!(out["scan_to_forward_100ns"], 8);
    for (row, field, wrong) in [
        (0, 3, 3),
        (1, 2, 2),
        (1, 7, 2),
        (1, 7, 1),
        (1, 4, 214),
        (1, 5, 211),
        (0, 4, 104),
        (0, 6, 220),
        (2, 3, 5),
        (2, 4, 212),
    ] {
        let mut changed = report.clone();
        changed["frames"]["rows"][row][field] = json!(wrong);
        assert!(markers(&shot, &changed).is_err());
    }
    let mut other = report.clone();
    other["frames"]["duplicates"] = json!([[1, 5]]);
    assert!(markers(&shot, &other).is_err());
    Ok(())
}

#[test]
fn same_counter_and_in_callback_have_no_independent_first_callback_proof() -> Result<()> {
    let (mut shot, report) = example();
    for (stamp, label) in [
        (110, "inside_callback"),
        (130, "same_counter"),
        (210, "same_counter"),
        (211, "inside_callback"),
    ] {
        shot["result"]["trigger"]["event_qpc_100ns"] = json!(stamp);
        let out = markers(&shot, &report)?;
        assert_eq!(out["status"], label);
        assert_eq!(out["complete"], false);
    }
    for stamp in [0, 102, 103, 212, u64::MAX] {
        shot["result"]["trigger"]["event_qpc_100ns"] = json!(stamp);
        assert!(markers(&shot, &report).is_err());
    }
    Ok(())
}

#[test]
fn match_exact_birth_and_world_retirement_joined_to_the_same_source_observation() -> Result<()> {
    let (shot, report) = example();
    let id = identity(&shot, &report)?;
    let mut foreign = report.clone();
    let mut matching = shot.clone();
    foreign["identity"]["image"]["sha256"] = json!("bf".repeat(32));
    matching["result"]["trigger"]["image_sha256"] = foreign["identity"]["image"]["sha256"].clone();
    assert!(identity(&matching, &foreign).is_err());
    for (field, value) in [
        ("player_session", json!("ab".repeat(16))),
        ("process_creation_filetime", json!("134420501945891852")),
        ("image_sha256", json!("bb".repeat(32))),
        ("presentation_qpc_100ns", json!(218)),
        ("event", json!("world.enter")),
    ] {
        let mut wrong = shot.clone();
        wrong["result"]["trigger"][field] = value;
        assert!(identity(&wrong, &report).is_err());
    }
    let data = json!({"identity":id,"sequence":7,"dropped":0,"events":[
        {"sequence":6,"event":"Host","token":"","world":12,"equipmentWorld":38,"thread":22,
            "qpc_100ns":185,"details":{"generation":12,"kind":gatekit_sdk::WORLD_LEAVE,"value":0}},
        {"sequence":7,"event":"world","token":"","world":0,"equipmentWorld":0,"thread":22,
            "qpc_100ns":185,"details":{"generation":0}}
    ]});
    let confirm = |value| -> Result<_> {
        let mut events = Events::default();
        events.line(&id, value)?;
        host(&events, &shot["result"]["trigger"])
    };
    assert!(confirm(data.clone()).is_ok());
    let mut wrong = data.clone();
    wrong["identity"]["profile"] = json!("foreign");
    assert!(confirm(wrong).is_err());
    for (i, field) in [
        (0, "world"),
        (0, "qpc_100ns"),
        (1, "qpc_100ns"),
        (1, "thread"),
        (1, "world"),
    ] {
        let mut wrong = data.clone();
        wrong["events"][i][field] = json!(122);
        assert!(confirm(wrong).is_err());
    }
    let mut wrong = data;
    wrong["events"][0]["details"]["kind"] = json!(gatekit_sdk::WORLD_ENTER);
    assert!(confirm(wrong).is_err());
    Ok(())
}
