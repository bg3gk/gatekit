use super::*;

#[path = "effects.rs"]
mod effects;

const PLAN: &str = r#"
environment="One boot and driver, fixed profile copy"
coverage_floor=0.9
[[group]]
name="passive"
route="Warmed menu"
renderer="dx11"
source_size=[1920,1080]
mode="passive"
unit="process"
control={configuration="stock",reports="a-{n}.json"}
trial={configuration="host",reports="b-{n}.json"}

[[group]]
name="capture"
route="Warmed menu"
renderer="dx11"
source_size=[1920,1080]
mode="markers"
unit="window"
control={configuration="idle",reports="c-{n}.json",preview_paused=false}
trial={configuration="still",reports="d-{n}.json",capture="shot-{n}.json",preview_paused=false}
"#;

fn fixture(process: u64, index: u64, markers: bool, copy: bool) -> Result<(Value, Value)> {
    let (_, image) = image("dx11")?;
    let (_, rva) = location("dx11", image["sha256"].as_str().unwrap())?;
    let t = index * 3_000_000;
    let span = 2_500_000;
    let session = format!("gatekit-run-{process}");
    let stamp = t + 4 * 160_000 + 20;
    let mut timeline = Timeline::default();
    let mut rows = Vec::new();
    for i in 0..16 {
        let at = t + i * 160_000;
        timeline.updates.push((
            at as i64,
            Clock {
                counter: i as u32,
                delta: 0.016,
                seconds: (i as f64) * 0.016,
            },
        ));
        rows.push([
            1,
            2,
            3,
            i + 1,
            at,
            at + 30,
            at + 40,
            2 + u64::from(copy && (i == 4 || i == 9)),
        ]);
        // A verified shot and an unrelated preview without a copy query.
        if copy && i == 4 {
            rows.push([576, 2, 3, 5, 100, 140, 1f64.to_bits(), at + 160_015]);
        }
        if i != 15 {
            rows.push([320, 2, 3, i + 1, at * 100, 1f64.to_bits(), i + 2, 1]);
        }
    }
    let stats = [0, span].map(|offset| Stats {
        begin_qpc_100ns: (t + offset - if offset == 0 { 100 } else { 0 }) as i64,
        end_qpc_100ns: (t + offset + if offset == 0 { 0 } else { 100 }) as i64,
        process_cpu_100ns: offset * 2,
        observer_cpu_100ns: offset / 40,
        working_set_bytes: 500,
        private_bytes: 600 + index as usize,
        adapters: vec![gpu::Sample {
            dedicated_bytes: Some(gpu::Usage {
                committed: offset,
                resident: 500,
            }),
            shared_bytes: None,
            engine_total_us: vec![Some(offset / 40), None],
        }],
    });
    let mut report = timeline.summary();
    let fields = json!({
        "updates":timeline.updates,"period_ms":4,"duration_ms":250,"requested_polls":63,"missed_polls":0,
        "first_qpc_100ns":t,"scheduled_end_qpc_100ns":t+span,
        "clock_pair_read_ns":quantiles(vec![1400;63]),"counter_cost_ns":quantiles(vec![10000,10000]),
        "process_cpu_100ns":span*2,"observer_cpu_100ns":span/40,"peak_working_set_bytes":500,
        "peak_private_bytes":600+index,"adapters":[{"luid":"fixture","engines":["render",null]}],
        "counters":stats,"gpu_intervals":[gpu::summary(stats.iter().map(|v|&v.adapters[0]))],
        "identity":{"image":image,"clock_rva":rva,"session":session,"workspace":"D:/Test/GameView/Workspace",
            "pid":process,"created_filetime":process+1}
    });
    report
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    if markers {
        report["frames"] = frames::summarize(
            gatekit_game::capture::transport::timing::Recording {
                rows,
                owner: 2,
                overwritten: 0,
                contended: 0,
            },
            false,
        );
        report["preview_pause_acknowledged"] = json!(false);
    }
    let shot = json!({"session":session,"pid":process,"renderer":"dx11","source_size":[1920,1080],
        "path":"still.png","width":1920,"height":1080,"bytes":10,"color":{
        "session":session,"profile":r"\\?\D:\Test\GameView\Workspace","image_sha256":image["sha256"],
        "process_creation_filetime":process+1,"source_qpc_100ns":stamp,"sample_qpc_100ns":stamp,
        "surface_generation":3,"frame":5,"eligible_qpc_100ns":stamp-100,"stage":"present",
        "source":"DXGI swapchain","source_size":[1920,1080],"wait_present_us":10,
        "queued_us":0,"submit_us":2,"readback_us":100,"copy_us":14,"transport_queue_us":0,
        "transport_us":12,"conversion_us":15,"acquisition_us":140,"encode_us":1000,"write_us":800,
        "total_us":2000}});
    if copy {
        let sha = format!("{:x}", Sha256::digest(serde_json::to_vec(&shot)?));
        report["activity"] = json!({"kind":"shot","size":[1920,1080],"source_size":[1920,1080],
            "sample":{"sha256":sha,"begin_qpc_100ns":stamp-200,"published_observed_qpc_100ns":stamp+180800,"observed_total_us":18100},
            "warmup":{"sha256":"be".repeat(32),"begin_qpc_100ns":t-100000,"published_observed_qpc_100ns":t-10000,"observed_total_us":9000}});
    }
    Ok((report, shot))
}

#[test]
fn five_alternating_pairs_from_raw_files_distinguish_restarts_and_marker_windows() -> Result<()> {
    let dir = env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("study-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let root = Scratch(dir);
    let path = root.0.join("study.toml");
    fs::write(&path, PLAN)?;
    for i in 1..=5 {
        for (arm, process, index) in [
            ("a", 2 * i - 1, 2 * i - 1),
            ("b", 2 * i, 2 * i),
            ("c", 20, 2 * i + 9),
            ("d", 20, 2 * i + 10),
        ] {
            let (raw, shot) = fixture(process, index, index > 10, arm == "d")?;
            fs::write(
                root.0.join(format!("{arm}-{i}.json")),
                serde_json::to_vec(&raw)?,
            )?;
            if arm == "d" {
                fs::write(
                    root.0.join(format!("shot-{i}.json")),
                    serde_json::to_vec(&shot)?,
                )?;
            }
        }
    }
    let result = run(&path, false)?;
    assert_eq!(result["complete"], true);
    assert_eq!(result["distinct_processes"], 11);
    let p = &result["groups"]["passive"];
    assert_eq!(p["independent_launch_pairs"], 5);
    assert_eq!(p["differences"]["/peak_private_bytes"]["median"], 1);
    assert_eq!(p["differences"]["/engine_running_ppm/0/0"]["median"], 0);
    assert!(p["differences"].get("/engine_running_ppm/0/1").is_none());
    let rates = &p["estimated_mean_per_update_ns"];
    assert_eq!(rates["process_cpu"]["control"][0], 31_997_440);
    assert_eq!(rates["adapter_0_engine_0"]["trial"][1], 3_999_680);
    assert_eq!(rates["adapter_0_engine_1"]["comparable"], 0);
    assert!(rates["adapter_0_engine_1"]["median"].is_null());
    let mut damaged = p["control"]["reports"].as_array().unwrap().clone();
    let trial = p["trial"]["reports"].as_array().unwrap();
    damaged[1]["application_elapsed_ns"]["n"] = json!(14);
    damaged[2]["window"]["counter_sample_fraction"] = json!(0.9);
    damaged[4]["gpu_intervals"][0]["engines"][0]["usable"] = json!(0);
    let rates = estimates::compare(&damaged, trial)?;
    assert_eq!(rates["process_cpu"]["comparable"], 3);
    assert_eq!(rates["adapter_0_engine_0"]["comparable"], 2);
    assert!(rates["process_cpu"]["median"].is_null());
    let m = &result["groups"]["capture"];
    assert_eq!(m["independent_launch_pairs"], 0);
    assert_eq!(m["distinct_processes"], 1);
    assert_eq!(m["trial"]["captures"]["publication_target_met"], true);
    assert!(p["control"]["reports"][0].get("copy_deadline").is_none());
    let all = &m["trial"]["reports"][0]["copy_deadline"];
    assert_eq!(all["submitted"], 2);
    assert_eq!(all["unknown_reasons"]["missing_copy_pair"], 1);
    assert!(all["all_confirmed"].is_null());
    let sampled = &m["trial"]["captures"]["copy_deadline"];
    assert_eq!(sampled["confirmed"], 5);
    assert_eq!(sampled["all_confirmed"], true);
    assert_eq!(
        m["trial"]["reports"][0]["capture"]["measurement"]["sampled_before_present_ns"]["p95"],
        3000
    );
    fs::write(&path, PLAN.replace("0.9", "0.99"))?;
    let insufficient = run(&path, false)?;
    assert_eq!(insufficient["complete"], false);
    assert!(insufficient["groups"]["capture"]["differences"].is_null());
    assert!(insufficient["groups"]["capture"]["estimated_mean_per_update_ns"].is_null());
    for change in [
        PLAN.replace("window", "process"),
        PLAN.replace("preview_paused=false", "preview_paused=true"),
        PLAN.replace("1920", "3840"),
        PLAN.replace("c-{n}", "a-{n}"),
        PLAN.replace("dx11", "vulkan"),
    ] {
        fs::write(&path, change)?;
        assert!(run(&path, false).is_err());
    }
    fs::write(&path, PLAN)?;
    let (mut bad, mut shot) = fixture(20, 20, true, true)?;
    let png = root.0.join("still.png");
    image::RgbImage::from_pixel(2, 1, image::Rgb([4, 7, 10])).save(&png)?;
    shot["path"] = json!("D:/old-route/still.png");
    shot["width"] = json!(2);
    shot["height"] = json!(1);
    shot["bytes"] = json!(png.metadata()?.len());
    let receipt = root.0.join("receipt.json");
    fs::write(&receipt, serde_json::to_vec(&shot)?)?;
    let checked = replay::overhead::inspect(&receipt, None, true, true, None)?;
    assert_eq!(
        checked["media"]["still.png"]["sha256"],
        gatekit_game::digest(&png)?
    );
    assert!(checked["budget"].is_null());
    shot["color"]["trigger"] = json!({"png_sha256":"aa".repeat(32)});
    fs::write(&receipt, serde_json::to_vec(&shot)?)?;
    assert!(replay::overhead::inspect(&receipt, None, true, true, None).is_err());
    let (_, mut shot) = fixture(20, 20, true, true)?;
    shot["color"]["surface_generation"] = json!(1);
    bad["activity"]["sample"]["sha256"] =
        json!(format!("{:x}", Sha256::digest(serde_json::to_vec(&shot)?)));
    fs::write(root.0.join("d-5.json"), serde_json::to_vec(&bad)?)?;
    fs::write(root.0.join("shot-5.json"), serde_json::to_vec(&shot)?)?;
    assert!(run(&path, false).is_err());
    bad["gpu_frame_ns"] = json!(200);
    fs::write(root.0.join("d-5.json"), serde_json::to_vec(&bad)?)?;
    assert!(audit::inspect(&root.0.join("d-5.json"), false).is_err());
    Ok(())
}

#[test]
fn inconsistent_launch_identity_or_reused_measurement_is_rejected() -> Result<()> {
    let mut evidence = Evidence::default();
    let mut r = json!({"window_start":100,"window_end":200,"identity":{
        "session":"gatekit-run-1","pid":8,"workspace":"a","created_filetime":19}});
    evidence.record(&r)?;
    assert!(evidence.record(&r).is_err());
    r["window_start"] = json!(300);
    r["window_end"] = json!(400);
    r["identity"]["session"] = json!("gatekit-run-2");
    assert!(evidence.record(&r).is_err());
    r["window_start"] = json!(500);
    r["window_end"] = json!(600);
    r["identity"]["session"] = json!("gatekit-run-1");
    r["identity"]["created_filetime"] = json!(20);
    assert!(evidence.record(&r).is_err());
    Ok(())
}
