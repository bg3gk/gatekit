//! One pre-window observation of the launcher's pinned selection. A declaration
//! can establish service eligibility. It cannot establish callback execution.
use super::*;
use gatekit_game::{content, packages::contracts, player, profiles};
use gatekit_tadpole::memory::Module;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{io::Read, os::windows::fs::MetadataExt};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Package {
    id: String,
    version: String,
    sha256: String,
    engine_provider: bool,
    contracts: contracts::Requirements,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    receipt: profiles::Activation,
    destination: String,
    requested_gamepad: bool,
    process_creation_filetime: u64,
    destination_ready_filetime: u64,
    plan_sha256: String,
    save_sha256: Option<String>,
    runtime: String,
    runtime_sha256: String,
    startup: player::Startup,
    locale: String,
    priority: Vec<String>,
    packages: Vec<Package>,
}

// The launcher publishes an immutable .game record before it waits for BG3.
// The .ready marker follows both destination and adapter confirmation.
fn destination(view: &Path, receipt: &profiles::Activation) -> Result<(String, bool, u64, u64)> {
    use std::collections::BTreeMap;
    let sessions = view.join("Sessions");
    let _route = player::hold_route(&sessions)?;
    let file = sessions.join(&receipt.launch);
    let mut text = String::new();
    replay::open(&file.with_extension("game"), 16384)?.read_to_string(&mut text)?;
    let mut fields = BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line.split_once('=').ok_or("Malformed launch field")?;
        if fields.insert(key, value).is_some() {
            return Err("Duplicate launch field".into());
        }
    }
    let field = |k| fields.get(k).copied();
    if !text.ends_with("record_complete=true\n")
        || field("session") != Some(&receipt.launch)
        || field("player_session") != Some(&receipt.ready.session)
        || field("game_pid").and_then(|s| s.parse::<u32>().ok()) != Some(receipt.ready.pid)
        || field("renderer") != Some(&receipt.renderer)
        || field("executable_sha256") != Some(&receipt.image)
    {
        return Err("Launch record changed after activation verification".into());
    }
    let layout = match field("requested_initial_layout") {
        Some("gamepad") => true,
        None => false,
        _ => return Err("Unknown launch layout".into()),
    };
    let entry = field("destination")
        .ok_or("Missing destination")?
        .to_owned();
    let created = field("process_creation_filetime")
        .ok_or("Missing process creation")?
        .parse()?;
    let ready = replay::open(&file.with_extension("ready"), 0)?
        .metadata()?
        .creation_time();
    Ok((entry, layout, created, ready))
}

pub(super) fn digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

// Only read files under the verified projection. A comma or non-ASCII path
// or one exceeding the SDL length limit can require a local copy.
fn runtime(view: &Path, code: &Path, modules: &[Module]) -> Result<(String, String)> {
    let mut matches = modules.iter().filter_map(|m| {
        ["GateKit.dll", "GateKitMedia.dll"]
            .into_iter()
            .find(|f| m.name.eq_ignore_ascii_case(f))
            .map(|name| (m, name))
    });
    let (module, name) = matches.next().ok_or("Missing Player or Media adapter")?;
    if matches.next().is_some() {
        return Err("Multiple Player or Media adapters".into());
    }
    let path = Path::new(&module.path);
    let parent = path.parent().ok_or("Missing runtime directory")?;
    let projected = parent
        .file_name()
        .and_then(|f| f.to_str())
        .and_then(|s| s.strip_prefix("runtime-"))
        .filter(|s| digest(s));
    let root = match projected {
        Some(hash) => code.join(format!("runtime-{hash}")),
        None => view.join("Game/bin"),
    };
    let expected = root.join(name);
    let full = expected.to_str().ok_or("Non-Unicode runtime path")?;
    if !full
        .strip_prefix(r"\\?\")
        .unwrap_or(full)
        .eq_ignore_ascii_case(module.path.strip_prefix(r"\\?\").unwrap_or(&module.path))
    {
        return Err("Runtime is outside the launch projection".into());
    }
    let _pins = player::hold_route(&root)?;
    let mut file = replay::open(&expected, 512 << 20)?;
    let mut sha = Sha256::new();
    io::copy(&mut file, &mut sha)?;
    let sha = format!("{:x}", sha.finalize());
    if projected.is_some_and(|expected| expected != sha) {
        return Err("Projected runtime digest changed".into());
    }
    Ok((name.into(), sha))
}

pub(super) fn collect(
    view: &Path,
    opts: &Options,
    modules: &[Module],
) -> Result<(Value, Option<content::StudySave>)> {
    let base = view.ancestors().nth(2).ok_or("Missing private container")?;
    let root = base.ancestors().nth(2).ok_or("Missing Manager profile")?;
    if view != base.join("GameView/Workspace")
        || base.parent() != Some(root.join("AC").as_path())
        || profiles::view(root)? != view
    {
        return Err("Expected the verified Manager view for this launch".into());
    }
    let receipt = profiles::Activation::read(root).ok_or("Missing Manager activation")?;
    if receipt.launch != opts.session || receipt.ready.pid != opts.pid || !receipt.current(root) {
        return Err("Unconfirmed Manager activation for this launch".into());
    }
    let (destination, requested_gamepad, process_creation_filetime, destination_ready_filetime) =
        destination(view, &receipt)?;
    let state = view.join("GateKit/Player");
    let code = base.join("Code");
    let _state = player::hold_route(&state)?;
    let mut bytes = Vec::new();
    replay::open(
        &state.join(format!("{}.plan", receipt.ready.session)),
        4 << 20,
    )?
    .read_to_end(&mut bytes)?;
    let mut plan: player::Plan = serde_json::from_slice(&bytes)?;
    let mods = code.join("GateKitMods");
    let bin = view.join("Game/bin");
    if plan.state != state
        || plan.mods != mods
        || plan.exe.parent() != Some(bin.as_path())
        || player::renderer_digest(&plan.exe)? != receipt.image
        || plan.session != receipt.ready.session
        || plan.selected != receipt.expected
        || plan.startup.profile_id != receipt.profile_id
    {
        return Err("Projection or selection differs from the current activation".into());
    }
    let _mods = player::hold_route(&mods)?;
    let _bin = player::hold_route(&bin)?;
    let _renderer = gatekit_session::pin(&plan.exe, false)?;
    let _sdl = gatekit_session::pin(&bin.join("SDL2.dll"), false)?;
    let (runtime, runtime_sha256) = runtime(view, &code, modules)?;
    // Resolve once, including generated imports that are absent from a handwritten
    // manifest. Do not inspect code, settings or metadata inside the timed loop.
    plan.verify_image()?;
    if plan.runtime_build() != Some(receipt.build) {
        return Err("Renderer build differs from the current activation".into());
    }
    let packages = gatekit_session::packages::resolve(&plan)?
        .into_iter()
        .map(|pkg| Package {
            id: pkg.manifest.id,
            version: pkg.manifest.version,
            sha256: pkg.sha256,
            engine_provider: pkg.manifest.engine_provider,
            contracts: pkg.manifest.contracts,
        })
        .collect();
    let priority =
        serde_json::from_value(serde_json::from_slice::<Value>(&bytes)?["priority"].take())?;
    let archive = plan
        .startup
        .save
        .as_deref()
        .map(|name| content::slot_digest(root, name))
        .transpose()?;
    // This is an initial slot selector, never a digest of save file contents.
    plan.startup.save = plan
        .startup
        .save
        .map(|name| format!("{:x}", Sha256::digest(name.as_bytes())));
    Ok((
        serde_json::to_value(Proof {
            receipt,
            destination,
            requested_gamepad,
            process_creation_filetime,
            destination_ready_filetime,
            plan_sha256: format!("{:x}", Sha256::digest(&bytes)),
            save_sha256: archive.as_ref().map(|save| save.sha256.clone()),
            runtime,
            runtime_sha256,
            startup: plan.startup,
            locale: plan.locale,
            priority,
            packages,
        })?,
        archive,
    ))
}

pub(super) fn validate(data: &Value) -> Result<Value> {
    let p: Proof = serde_json::from_value(data["launch"].clone())?;
    let record = &p.receipt;
    let ready = &record.ready;
    let id = &data["identity"];
    let startup = &p.startup;
    let media = p.runtime == "GateKitMedia.dll";
    let token = &ready.session;
    if !record.approved
        || record.diagnostic.is_some()
        || !ready.errors.is_empty()
        || ready.startup_error.is_some()
        || ready.pid != id["pid"]
        || p.process_creation_filetime != id["created_filetime"]
        || p.destination_ready_filetime <= p.process_creation_filetime
        || !matches!(p.destination.as_str(), "menu" | "running")
        || p.destination == "menu" && startup.save.is_some()
        || record.launch != id["session"]
        || record.image != id["image"]["sha256"]
        || !record.matches_image(id["image"]["variant"].as_str().unwrap_or_default())
        || token.len() != 32
        || !token.bytes().all(|c| c.is_ascii_hexdigit())
        || record.profile_id != startup.profile_id
        || record.profile_id.is_empty()
        || !digest(&p.plan_sha256)
        || !digest(&p.runtime_sha256)
        || !media && p.runtime != "GateKit.dll"
        || p.locale.is_empty()
        || startup.save.as_deref().is_some_and(|s| !digest(s))
        || p.save_sha256
            .as_deref()
            .is_some_and(|s| !digest(s) || startup.save.is_none())
        || startup.hidden && startup.inactive
        || media && (!p.packages.is_empty() || startup.developer || startup.frame_timing)
        || data.get("frames").is_some() && !startup.developer && !startup.frame_timing
    {
        return Err("Invalid or inconsistent launch receipt, runtime or startup mode".into());
    }
    let selection = p.packages.iter().map(|pkg| (&pkg.id, &pkg.sha256));
    if ready.loaded.len() != ready.sha256.len()
        || !selection.clone().eq(ready.loaded.iter().zip(&ready.sha256))
        || !selection.eq(record.expected.iter().map(|(id, hash)| (id, hash)))
        || p.packages.iter().any(|pkg| {
            !gatekit_sdk::valid_package_id(&pkg.id)
                || !digest(&pkg.sha256)
                || semver::Version::parse(&pkg.version).is_err()
        })
    {
        return Err("Package order, digest or identity disagrees with activation".into());
    }
    let graph = contracts::inspect(
        &p.packages
            .iter()
            .map(|pkg| contracts::Candidate::new(&pkg.id, &pkg.version, &pkg.contracts))
            .collect::<Vec<_>>(),
    );
    if !graph.blocked.is_empty() {
        return Err("Package contracts do not admit the observed selection".into());
    }
    Ok(
        json!({"runtime":p.runtime,"runtime_sha256":p.runtime_sha256,"startup":startup,
        "destination":p.destination,"requested_gamepad":p.requested_gamepad,"save_sha256":p.save_sha256,
        "priority":p.priority,"locale":p.locale,"achievements":ready.achievements_status,
        "packages":p.packages,"declared_links":graph.links}),
    )
}

/// All configurations within each arm have already been checked for exact
/// equality by the pair auditor. Enforce a single change between the arms.
pub(super) fn effect(name: &str, control: &[Value], trial: &[Value]) -> Result<Value> {
    let mut tokens = BTreeSet::new();
    for run in control.iter().chain(trial) {
        let token = run["launch"]["receipt"]["session"]
            .as_str()
            .ok_or("An effect requires --launch-evidence in every run")?;
        if !tokens.insert(token)
            || run["identity"]["workspace"] != control[0]["identity"]["workspace"]
            || run["configuration"]["startup"]["developer"] != false
            || run["preview_pause_acknowledged"] != control[0]["preview_pause_acknowledged"]
            || run.get("capture").is_some()
            || run.get("activity").is_some()
        {
            return Err("Use distinct launches in one workspace without developer reloads, preview changes or capture workloads".into());
        }
    }
    let a = &control[0]["configuration"];
    let b = &trial[0]["configuration"];
    if [
        "startup",
        "destination",
        "requested_gamepad",
        "save_sha256",
        "locale",
        "priority",
    ]
    .iter()
    .any(|&k| a[k] != b[k])
        || b["runtime"] != "GateKit.dll"
    {
        return Err(
            "The Host trial must preserve control startup settings, priority and locale".into(),
        );
    }
    let before = a["packages"].as_array().ok_or("Missing control packages")?;
    let after = b["packages"].as_array().ok_or("Missing trial packages")?;
    if name == "host" {
        if a["runtime"] != "GateKitMedia.dll" || !before.is_empty() || !after.is_empty() {
            return Err("Expected a Media-only control and an empty Host trial".into());
        }
        return Ok(json!({"control":"media","trial":"empty_host","scope":"process"}));
    }
    if !gatekit_sdk::valid_package_id(name)
        || ["runtime", "runtime_sha256", "achievements"]
            .iter()
            .any(|&k| a[k] != b[k])
        || after.len() != before.len() + 1
        || !after.iter().filter(|p| p["id"] != name).eq(before.iter())
    {
        return Err("The trial must add only the named package and preserve Host, package hashes and relative order".into());
    }
    let added = after
        .iter()
        .find(|p| p["id"] == name)
        .ok_or("Missing package")?;
    let existing = |c: &Value| {
        c["declared_links"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|link| link["consumer"] != name)
            .cloned()
            .collect::<Vec<_>>()
    };
    let (old, new) = (existing(a), existing(b));
    let changed: Vec<_> = old
        .iter()
        .zip(&new)
        .filter(|(left, right)| left != right)
        .map(|(left, right)| json!({"control":left,"trial":right}))
        .collect();
    Ok(
        json!({"added":added,"scope":"process_including_dependency_effects",
        "changed_declared_links":changed}),
    )
}

#[test]
fn evidence_binds_session_marker_and_loaded_image_to_one_projection() -> Result<()> {
    let dir = env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("binding-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let root = Scratch(dir);
    let view = root.0.join("GameView/Workspace");
    let code = root.0.join("Code");
    let sessions = view.join("Sessions");
    fs::create_dir_all(&sessions)?;
    let launch = "gatekit-run-1-2";
    let token = "ab".repeat(16);
    let hash = "cd".repeat(32);
    let receipt: profiles::Activation = serde_json::from_value(json!({
        "profile_id":"abc-def","launch":launch,"build":player::BUILD,"renderer":"dx11",
        "image":hash,"expected":[],"approved":true,"session":token,"pid":4,
        "achievements_status":"Controlled","loaded":[],"sha256":[],"errors":[]
    }))?;
    let body = format!(
        "session={launch}\nplayer_session={token}\ngame_pid=4\nrenderer=dx11\nexecutable_sha256={hash}\nprocess_creation_filetime=100\ndestination=running\nrequested_initial_layout=gamepad\nrecord_complete=true\n"
    );
    let path = sessions.join(launch);
    let game = path.with_extension("game");
    fs::write(&game, &body)?;
    assert!(destination(&view, &receipt).is_err());
    fs::File::create_new(path.with_extension("ready"))?;
    let (target, pad, created, ready) = destination(&view, &receipt)?;
    assert_eq!(target, "running");
    assert!(pad && created == 100 && ready > created);
    for changed in [
        body.replace("game_pid=4", "game_pid=5"),
        body.replace("running", "running\ndestination=menu"),
        body.replace("true", "false"),
    ] {
        fs::write(&game, changed)?;
        assert!(destination(&view, &receipt).is_err());
    }
    let bytes = b"projection fixture";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let parent = code.join(format!("runtime-{digest}"));
    fs::create_dir_all(&parent)?;
    let dll = parent.join("GateKit.dll");
    fs::write(&dll, bytes)?;
    let module = |path: &Path| Module {
        name: "GateKit.dll".into(),
        path: path.display().to_string(),
        base: 1,
        size: 1,
    };
    assert_eq!(runtime(&view, &code, &[module(&dll)])?.1, digest);
    assert!(runtime(&view, &code, &[module(&dll), module(&dll)]).is_err());
    assert!(runtime(&view, &code, &[module(&code.join("GateKit.dll"))]).is_err());
    fs::write(&dll, b"replaced")?;
    assert!(runtime(&view, &code, &[module(&dll)]).is_err());
    Ok(())
}
