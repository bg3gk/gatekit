//! Compare packaged UI resources and reviewed observations without publishing a claim.
use gatekit_candlekeep::research::Operation;
use gatekit_host::ui::{ActionRequest, Selector, State};
use gatekit_live_provider::decoder::{Decoder, digest, locked};
use gatekit_live_provider::frame_files::{lock_frame, private, text};
use gatekit_live_provider::review::{
    PAUSE_SAVES, Reviews,
    frame::{Frame, OPEN_RESEARCH_PANEL, OPEN_SAVES},
};
use std::{
    env,
    error::Error,
    fs,
    path::Path,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
#[path = "review-ui-action/cycle.rs"]
mod cycle;
#[path = "review-ui-action/markers.rs"]
mod markers;
#[path = "review-ui-action/panel.rs"]
mod panel;

#[path = "review-ui-action/evidence.rs"]
mod evidence;
use evidence::{check_pair, report_binding, verify_frames};

const MODULE_ID: &str = "8b264254-c193-47d5-ae34-c92cb18817e1";

fn check_request(request: &ActionRequest, panel: bool) -> Result<()> {
    let (target, result, state) = if panel {
        (
            Selector {
                role: Some("LSToggleButton".into()),
                key: Some("GateKitResearchDetails".into()),
                ..Default::default()
            },
            markers::RESULT_KEY,
            State::Visible(true),
        )
    } else {
        (
            Selector {
                role: Some("LSButton".into()),
                key: Some("LoadGameButton".into()),
                command: Some("{Binding OpenLoadGameDialog}".into()),
                ..Default::default()
            },
            "LoadGame",
            State::Present,
        )
    };
    let expected = Selector {
        key: Some(result.into()),
        ..Default::default()
    };
    if request.action != "activate"
        || request.target != target
        || request.expected.selector != expected
        || request.expected.state != state
        || request.frames == 0
    {
        return Err(
            "The request does not identify the reviewed control and expected outcome".into(),
        );
    }
    Ok(())
}

fn module_frames(pause: &Frame, dialog: &Frame, samples: &[Frame]) -> Result<()> {
    let [unchecked, checked, unchanged, hud, rest @ ..] = samples else {
        return Err("Missing module controls".into());
    };
    for [a, z] in [
        [unchecked, checked],
        [checked, unchanged],
        [unchanged, hud],
        [hud, pause],
        [pause, dialog],
    ] {
        check_pair(a, z)?;
    }
    if !unchecked.observed.contains("unchecked box")
        || !checked.observed.contains("green checked box")
        || !unchanged.observed.contains("no Load Game list")
        || !hud.observed.contains("Basic_Level_A world HUD")
        || !pause
            .observed
            .contains("GateKit-prefixed labels including Load Game")
        || !dialog.observed.contains("Load Game dialog displays")
        || !dialog.observed.contains("Basic_Level_A")
    {
        return Err("Incomplete module selection, world, Pause or Load Game observation".into());
    }
    if rest.len() > 1
        || matches!(rest, [hot] if hot.session == pause.session
            || hot.pid == pause.pid
            || hot.build != pause.build
            || hot.renderer != pause.renderer
            || hot.timestamp >= unchecked.timestamp || !hot.observed.contains("Installed list has no entries"))
    {
        return Err("Expected an earlier independent discovery control".into());
    }
    Ok(())
}

fn check_module(db: &Reviews, pause: &Frame, modules: &str, origin: &str) -> Result<()> {
    let archive = modules
        .strip_prefix(&format!(
            "save-modules-v1-{}-{}-",
            pause.renderer, pause.build
        ))
        .ok_or("Module read belongs to another image")?;
    let list = db
        .verified_save_modules(&pause.renderer, &pause.build, archive)?
        .ok_or("Missing or withdrawn saved module list")?;
    let joined = db
        .session_receipt(&pause.renderer, &pause.build, origin)?
        .ok_or("Missing or withdrawn session correlation")?;
    check_save_receipts(pause, modules, list, origin, joined)?;
    println!("Module list {modules}\nSave session {origin}");
    Ok(())
}

/// Both observations must refer to the same LSV. A separately verified
/// module list alone does not identify the session that wrote the save.
fn check_save_receipts(
    pause: &Frame,
    modules: &str,
    list: &str,
    origin: &str,
    joined: &str,
) -> Result<()> {
    let prefix = format!("save-modules-v1-{}-{}-", pause.renderer, pause.build);
    let hash = modules
        .strip_prefix(&prefix)
        .ok_or("Module receipt has a different image")?;
    if hash.len() != 64
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
        || origin != format!("save-session-v1-{}", digest(joined.as_bytes())?)
    {
        return Err("Invalid archive or session receipt digest".into());
    }
    for (body, label, value) in [
        (list, "Trace ", modules),
        (list, "LSV SHA-256 ", hash),
        (list, "Image SHA-256 ", pause.build.as_str()),
        (joined, "Archive ", hash),
        (joined, "Session ", pause.session.as_str()),
        (joined, "PID ", &pause.pid.to_string()),
        (joined, "Renderer ", pause.renderer.as_str()),
        (joined, "Build ", pause.build.as_str()),
        (joined, "Module receipt ", modules),
    ] {
        let mut values = body.lines().filter_map(|line| line.strip_prefix(label));
        if values.next() != Some(value) || values.next().is_some() {
            return Err(format!(
                "Missing, conflicting or ambiguous {} in save receipt",
                label.trim()
            )
            .into());
        }
    }
    let (_, rows) = list
        .split_once("UUID\tVersion64\tFolder\tName\n")
        .ok_or("Missing save module table")?;
    let mut rows = rows
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(uuid, fields)| (uuid == MODULE_ID).then_some(fields));
    let mut fields = rows
        .next()
        .ok_or("Selected module missing from save")?
        .split('\t');
    if rows.next().is_some()
        || !fields
            .next()
            .is_some_and(|version| version.parse::<i64>().is_ok())
        || fields.next() != Some("GateKitEffect")
        || fields.next() != Some("GateKit Timed Markers")
        || fields.next().is_some()
    {
        return Err("Ambiguous or inconsistent module in save".into());
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.first().is_some_and(|s| s == "override-cycle") {
        return cycle::review(&args[1..]);
    }
    let [
        profile,
        before,
        after,
        package,
        request,
        stage_report,
        mode,
        tools,
        output,
        extra @ ..,
    ] = args.as_slice()
    else {
        return Err("Expected PROFILE BEFORE_FRAME AFTER_FRAME PAK REQUEST_JSON COMPILER_REPORT STAGING_METHOD DIVINE_DIR EVIDENCE_DIR [RESEARCH_PANEL_XAML | MODULE_CONTROLS...]".into());
    };
    let world_keys = if mode == "prospective-module-enable" {
        if !matches!(extra.len(), 6 | 7) {
            return Err("Module enable review expects unchecked, checked, unchanged menu and HUD frame keys, module and session receipts, and optionally a separate hot-staged empty Installed frame".into());
        }
        Some(extra)
    } else {
        None
    };
    let panel_path = match extra {
        _ if world_keys.is_some() => None,
        [] => None,
        [panel] => Some(Path::new(panel)),
        _ => return Err("Expected one panel path".into()),
    };
    let string = |v: &std::ffi::OsString| {
        v.clone()
            .into_string()
            .map_err(|_| "Expected Unicode identifiers")
    };
    let (before, after, mode) = (string(before)?, string(after)?, string(mode)?);
    let root = gatekit_live_provider::recording::view(Path::new(profile))?;
    let db = Reviews::open(&root)?;
    let (a, z) = (db.reviewed_frame(&before)?, db.reviewed_frame(&after)?);
    check_pair(&a, &z)?;
    if a.observed == z.observed {
        return Err("No observed menu transition".into());
    }
    if panel_path.is_some() {
        panel::check_observations(&a, &z, &mode)?;
    }
    let _captures = [lock_frame(&root, &a)?, lock_frame(&root, &z)?];
    let mut other_frames = Vec::new();
    if let Some(extra) = world_keys {
        for key in extra[..4].iter().chain(extra.get(6)) {
            other_frames.push(db.reviewed_frame(&string(key)?)?);
        }
        module_frames(&a, &z, &other_frames)?;
    }
    let _additional_captures = other_frames
        .iter()
        .map(|f| lock_frame(&root, f))
        .collect::<Result<Vec<_>>>()?;
    let source = Path::new(package).canonicalize()?;
    let pak = locked(&source)?;
    let request = Path::new(request).canonicalize()?;
    let declaration = locked(&request)?;
    let contents = text(&request, ActionRequest::MAX_BYTES as u64)?;
    check_request(
        &ActionRequest::from_json(contents.as_bytes())?,
        panel_path.is_some(),
    )?;
    let report_path = Path::new(stage_report).canonicalize()?;
    let report = text(&report_path, 32 * 1024)?;
    let session =
        gatekit_live_provider::recording::frame_session(&root, other_frames.first().unwrap_or(&a))?;
    let start =
        gatekit_live_provider::recording::field(&session, "started_unix_ns")?.parse::<u128>()?;
    if mode == "prospective-declaration" || mode == "prospective-module-enable" {
        for p in [&source, &request, &report_path] {
            if fs::metadata(p)?
                .modified()?
                .duration_since(UNIX_EPOCH)?
                .as_nanos()
                >= start
            {
                return Err("Prospective staging artifact postdates game start".into());
            }
        }
    } else if mode != "retrospective-equivalence" {
        return Err("Unknown staging method".into());
    }
    let work = Path::new(output).canonicalize()?.join(format!(
        "review-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&work)?;
    let decoder = Decoder::open(Path::new(tools))?;
    let stock = work.join("MainMenu.xaml");
    let asset = root.join("Game/Data/Game.pak");
    let shared = text(&private(&root, "shared-install.txt")?, 16 * 1024)?;
    let mut pin = shared.lines();
    if pin.next() != Some(gatekit_game::profile::INSTALL_MARKER) {
        return Err("Unknown shared-install manifest".into());
    }
    let installed =
        Path::new(pin.next().ok_or("Missing shared installation")?).join("Data/Game.pak");
    if asset.canonicalize()? != installed.canonicalize()? {
        return Err("Unexpected stock asset source".into());
    }
    // Keep the shared installation read-only. Only the reviewed keyboard resource is selected.
    let _stock_file = locked(&asset)?;
    decoder.extract(&asset, "Mods/MainUI/GUI/Pages/MainMenu.xaml", &stock)?;
    let compiler = env::current_exe()?.with_file_name("ui-asset.exe");
    let frame_tool = compiler.with_file_name("ui-frame.exe");
    let panel_evidence = if let Some(panel) = panel_path {
        Some(panel::verify(
            &work,
            &stock,
            panel,
            &compiler,
            &frame_tool,
            &a,
            &z,
        )?)
    } else {
        None
    };
    let extracted = work.join("ArchiveResources.xaml");
    let member = if panel_evidence.is_some() {
        "Mods/MainUI/GUI/Pages/MainMenu.xaml"
    } else {
        "Mods/GateKitEffect/GUI/Resources/Resources.xaml"
    };
    decoder.extract(&source, member, &extracted)?;
    let meta = work.join("meta.lsx");
    decoder.extract(&source, "Mods/GateKitEffect/meta.lsx", &meta)?;
    let metadata = text(&meta, 1024 * 1024)?;
    let doc = roxmltree::Document::parse(&metadata)?;
    let module = doc
        .descendants()
        .find(|n| n.has_tag_name("node") && n.attribute("id") == Some("ModuleInfo"))
        .ok_or("ModuleInfo missing")?;
    let field = |id| {
        module
            .children()
            .find(|n| n.has_tag_name("attribute") && n.attribute("id") == Some(id))
            .and_then(|n| n.attribute("value"))
    };
    if field("Folder") != Some("GateKitEffect") {
        return Err("Unexpected module folder".into());
    }
    let uuid = field("UUID").ok_or("Module UUID missing")?;
    if uuid != MODULE_ID {
        return Err("The package does not identify the selected GateKitEffect module".into());
    }
    let compiled = work.join("CompiledResources.xaml");
    let (input, flag) = match &panel_evidence {
        Some(p) => (&p.composed, "--emit-loaded-press"),
        None => (&stock, "--emit-style-action"),
    };
    let run = Command::new(&compiler)
        .arg(input)
        .arg("--request")
        .arg(&request)
        .arg(flag)
        .arg(&compiled)
        .output()?;
    if !run.status.success() {
        return Err(format!("ui-asset failed: {}", String::from_utf8_lossy(&run.stderr)).into());
    }
    let replay = String::from_utf8(run.stdout)?;
    let normalize = |s: &str| {
        s.trim_start_matches('\u{feff}')
            .trim()
            .replace("\r\n", "\n")
    };
    if normalize(&report) != normalize(&replay) {
        return Err(
            "Compiler replay disagrees with retained request or expected semantic target".into(),
        );
    }
    let actual = text(&extracted, 1024 * 1024)?;
    if actual != text(&compiled, 1024 * 1024)? {
        return Err("Packaged resource differs from the declaration".into());
    }
    let xml = roxmltree::Document::parse(&actual)?;
    let commands: Vec<_> = xml
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "InvokeCommandAction")
        .collect();
    if panel_evidence.is_none()
        && (commands.len() != 1
            || commands[0].attribute("Command") != Some("{Binding OpenLoadGameDialog}"))
    {
        return Err("Unexpected native command".into());
    }
    let package_hash = digest(&pak)?;
    let request_hash = digest(&declaration)?;
    let resource_hash = digest(locked(&extracted)?)?;
    let input_hash = digest(locked(input)?)?;
    let mut inputs = other_frames
        .iter()
        .chain([&a, &z])
        .map(|frame| frame.key.as_str())
        .collect::<Vec<_>>();
    inputs.extend([resource_hash.as_str(), input_hash.as_str()]);
    let subject = if let Some(extra) = world_keys {
        if package_hash != "16a4bf3b8d1ab89be027226c1225bd99ca6c9c084e65bf540ca5ef3e66d3b8c8"
            || resource_hash != "081b3b2043005b5b31ddc99bb4c241c3f0c3beabbe09ee0500d31ab439f72a7c"
        {
            return Err("Unexpected selectable package or Pause resource".into());
        }
        let modules = extra[4].to_str().ok_or("Expected module receipt")?;
        let origin = extra[5].to_str().ok_or("Expected session receipt")?;
        check_module(&db, &a, modules, origin)?;
        inputs.extend([modules, origin]);
        PAUSE_SAVES
    } else if let Some(panel) = &panel_evidence {
        inputs.push(&panel.instrumented);
        println!("Instrumented panel {}", panel.instrumented);
        OPEN_RESEARCH_PANEL
    } else {
        OPEN_SAVES
    };
    verify_frames(&db, other_frames.iter().chain([&a, &z]))?;
    report_binding(&db, subject, Operation::Action, &a, &package_hash, inputs)?;
    println!(
        "PAK {package_hash}\nModule {uuid}\nRequest {request_hash}\nInput XAML {input_hash}\nResource {resource_hash}\nStaging {mode}\nResource bytes agree. Live dispatch and frame deadlines require independent observation."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_requires_an_ordered_world_observation_and_independent_discovery_control() {
        use evidence::sample;
        let mut frames = [
            sample(1, "unchecked box"),
            sample(2, "green checked box"),
            sample(3, "no Load Game list"),
            sample(4, "Basic_Level_A world HUD"),
            sample(0, "Installed list has no entries"),
        ];
        let pause = sample(5, "GateKit-prefixed labels including Load Game");
        let list = sample(6, "Load Game dialog displays Basic_Level_A");
        module_frames(&pause, &list, &frames[..4]).unwrap();
        assert!(module_frames(&pause, &list, &frames).is_err());
        frames[4].pid += 1;
        frames[4].session.push('1');
        module_frames(&pause, &list, &frames).unwrap();
        assert!(module_frames(&pause, &sample(6, "Load Game dialog displays"), &frames).is_err());
        frames[2].observed.clear();
        assert!(module_frames(&pause, &list, &frames).is_err());
    }

    #[test]
    fn the_save_and_origin_must_identify_a_single_archive_and_module() {
        let pause = evidence::sample(1, "Pause");
        let hash = "8".repeat(64);
        let modules = format!("save-modules-v1-{}-{}-{hash}", pause.renderer, pause.build);
        let entry =
            format!("{MODULE_ID}\t9223372036854775807\tGateKitEffect\tGateKit Timed Markers\n");
        let list = format!(
            "Trace {modules}\nLSV SHA-256 {hash}\nImage SHA-256 {}\nUUID\tVersion64\tFolder\tName\n{entry}",
            pause.build
        );
        let joined = format!(
            "Session {}\nPID {}\nRenderer {}\nBuild {}\nArchive {hash}\nModule receipt {modules}\n",
            pause.session, pause.pid, pause.renderer, pause.build
        );
        let key = |record: &str| format!("save-session-v1-{}", digest(record.as_bytes()).unwrap());
        check_save_receipts(&pause, &modules, &list, &key(&joined), &joined).unwrap();
        assert!(
            check_save_receipts(
                &pause,
                &modules,
                &format!("{list}{entry}"),
                &key(&joined),
                &joined
            )
            .is_err()
        );
        assert!(check_save_receipts(&pause, &modules, &list, &key(&list), &joined).is_err());
        for invalid in [
            joined.replace(&format!("Archive {hash}"), "Archive other"),
            joined.replace("PID 4", "PID 7"),
            format!("{joined}Session other\n"),
        ] {
            assert!(
                check_save_receipts(&pause, &modules, &list, &key(&invalid), &invalid).is_err()
            );
        }
    }

    #[test]
    fn review_requires_exact_controls_and_postconditions() {
        for (request, panel) in [
            (
                include_bytes!("../../ui-main-menu/open-saves.json").as_slice(),
                false,
            ),
            (
                include_bytes!("../../ui-main-menu/research-panel/open-details.json").as_slice(),
                true,
            ),
        ] {
            let mut request = ActionRequest::from_json(request).unwrap();
            check_request(&request, panel).unwrap();
            assert!(check_request(&request, !panel).is_err());
            request.expected.selector.parent = Some(1);
            assert!(check_request(&request, panel).is_err());
            request.expected.selector.parent = None;
            request.expected.state = State::Absent;
            assert!(check_request(&request, panel).is_err());
        }
    }
}
