//! Exercise Player data routing without Steam, a game process or user profiles.
use gatekit_game::{packages, player};
use std::{fs, io, path::PathBuf, time::SystemTime};

fn fixture() -> io::Result<PathBuf> {
    let id = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()?
        .join(format!("player-route-{}-{id}", std::process::id()));
    fs::create_dir(&root)?;
    Ok(root)
}

#[test]
fn rejecting_a_redirected_player_state_must_not_write_to_the_peer() -> io::Result<()> {
    let root = fixture()?;
    let a = root.join("A");
    let b = root.join("B/GateKit");
    fs::create_dir(&a)?;
    fs::create_dir_all(&b)?;
    let redirect = a.join("GateKit");
    if let Err(error) = junction::create(&b, &redirect) {
        fs::remove_dir_all(&root)?;
        return Err(error);
    }
    let player = player::directory(&redirect, "Player");
    let peer_changed = b.join("Player").try_exists()?;
    fs::create_dir_all(b.join("Player"))?;
    let prepare = |state, mods| player::prepare(root.join("inert"), state, mods, &[]);
    let redirected_state_rejected = prepare(redirect.join("Player"), a.clone()).is_err();
    let redirected_mods_rejected = prepare(a.clone(), redirect.join("Player")).is_err();
    let plan_created = fs::read_dir(b.join("Player"))?.next().is_some();
    junction::delete(redirect)?;
    fs::remove_dir_all(root)?;
    assert!(!peer_changed, "opening A created Player in B");
    assert!(player.is_err(), "a redirected state root was accepted");
    assert!(!plan_created, "preparing A created a plan in B");
    assert!(redirected_state_rejected && redirected_mods_rejected);
    Ok(())
}

#[test]
fn plan_keeps_both_routes_stable_until_drop() -> io::Result<()> {
    let root = fixture()?;
    let a = root.join("A/GateKit");
    let mods = root.join("Game/GateKitMods");
    fs::create_dir_all(&a)?;
    fs::create_dir_all(&mods)?;
    let state = player::directory(&a, "Player")?;
    let plan = player::prepare(root.join("inert"), state.clone(), mods.clone(), &[])?;
    for dir in [&state, &a, &mods] {
        assert!(fs::rename(dir, root.join("Moved")).is_err());
    }
    drop(plan);
    fs::rename(a, root.join("Moved"))?;
    fs::remove_dir_all(root)
}

#[cfg(debug_assertions)]
#[test]
fn private_handoff_binds_the_profile_and_binary_directory() -> io::Result<()> {
    use std::{env, process::Command};
    const MARKER: &str = "GATEKIT_TEST_PRIVATE_HANDOFF";
    if let Ok(case) = env::var(MARKER) {
        let result = player::Plan::read();
        assert_eq!(result.is_ok(), case == "valid", "{case}: {result:?}");
        return Ok(());
    }
    let root = fixture()?;
    let a = root.join("Profile A");
    let b = root.join("Profile B");
    let state = a.join("GateKit/Player");
    let mods = root.join("GateKitMods");
    let exe = a.join("Game/bin/gatekit-sdl-lab.exe");
    let other = b.join("Game/bin/gatekit-sdl-lab.exe");
    fs::create_dir_all(&state)?;
    fs::create_dir_all(&mods)?;
    fs::create_dir_all(a.join("Game/bin"))?;
    fs::create_dir_all(b.join("Game/bin"))?;
    fs::copy(env::current_exe()?, &exe)?;
    if let Err(error) = fs::hard_link(&exe, &other) {
        fs::remove_dir_all(&root)?;
        return Err(error);
    }
    let plan = player::prepare(exe.clone(), state, mods, &[])?;
    let mut failed = Vec::new();
    for (case, binary, profile) in [
        ("valid", &exe, Some(&a)),
        ("wrong-profile", &exe, Some(&b)),
        ("missing-profile", &exe, None),
        ("same-image-wrong-directory", &other, Some(&a)),
    ] {
        let mut cmd = Command::new(binary);
        cmd.args([
            "--exact",
            "private_handoff_binds_the_profile_and_binary_directory",
        ])
        .env(MARKER, case)
        .env("GATEKIT_PLAN", plan.file())
        .env("GATEKIT_SESSION", &plan.session)
        .env_remove("GATEKIT_PROFILE");
        if let Some(profile) = profile {
            cmd.env("GATEKIT_PROFILE", profile);
        }
        if !cmd.status()?.success() {
            failed.push(case);
        }
    }
    drop(plan);
    fs::remove_dir_all(root)?;
    assert!(
        failed.is_empty(),
        "unexpected handoff results for {failed:?}"
    );
    Ok(())
}

#[test]
fn profile_selection_and_launch_snapshot_are_independent() -> io::Result<()> {
    let root = fixture()?;
    let a = root.join("A");
    let b = root.join("B");
    let mods = root.join("GateKitMods");
    let data = mods.join("Rules");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    fs::create_dir_all(data.join("ItemLabels"))?;
    fs::write(
        data.join("manifest.toml"),
        r#"id = "fixture/rules"
title = "Rules"
author = "Fixture"
version = "1.0.0"
description = "Profile-specific data"
api = 2
side = "client"
[resources]
item_labels = "ItemLabels"
"#,
    )?;
    fs::write(data.join("ItemLabels/example.toml"), b"marker = 1")?;
    packages::set_enabled(&mods, &a, "fixture/rules", true)?;
    let enabled = packages::catalog(&mods, &a, player::BUILD)?.packages;
    assert_eq!(enabled.len(), 1);
    assert!(
        packages::catalog(&mods, &b, player::BUILD)?
            .packages
            .is_empty()
    );
    let plan = player::prepare(root.join("inert"), a.clone(), mods.clone(), &enabled)?;
    assert_eq!(plan.runtime_build(), None);
    let mut forged = serde_json::to_value(&plan)?;
    forged["runtime_build"] = serde_json::json!(player::BUILD);
    assert!(serde_json::from_value::<player::Plan>(forged).is_err());
    packages::set_enabled(&mods, &b, "fixture/rules", true)?;
    assert_eq!(gatekit_session::packages::resolve(&plan)?.len(), 1);
    packages::set_enabled(&mods, &a, "fixture/rules", false)?;
    assert!(gatekit_session::packages::resolve(&plan).is_err());
    assert_eq!(
        packages::catalog(&mods, &b, player::BUILD)?.packages.len(),
        1
    );
    drop(plan);
    fs::remove_dir_all(root)
}
