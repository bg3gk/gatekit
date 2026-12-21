//! Test the public CLI and lower-level deployment checks without starting BG3.
use gatekit_game::{installation, profile, profiles, project};
use std::{env, fs, io, path::Path, process::Command};

fn exercise(install: Option<&Path>) -> io::Result<()> {
    // Keep deployment fixtures separate from the source installation.
    if let Some(source) = install
        && source.join("bin/GateKit.dll").try_exists()?
    {
        return Err(io::Error::other(
            "Use a stock test installation without GateKit.dll",
        ));
    }
    let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = parent.join(format!("gatekit-deployment-{}-{stamp}", std::process::id()));
    fs::create_dir(&dir)?;
    let game = dir.join("fixture");
    if install.is_none() {
        fs::create_dir_all(game.join("bin"))?;
        fs::create_dir_all(game.join("Data"))?;
        for file in ["bin/bg3.exe", "bin/bg3_dx11.exe", "Data/Game.pak"] {
            fs::write(game.join(file), file)?;
        }
    }
    let source = install.unwrap_or(&game);
    let home = dir.join("home");
    let workspace_root = home.join("Profiles/inert");
    let mut cli = Path::new(env!("CARGO_BIN_EXE_gatekit")).to_owned();
    if install.is_some() {
        // Deploy projects the runtime beside the CLI without loading it.
        // Keep this inert fixture out of the shared Cargo output directory.
        let local = dir.join("gatekit.exe");
        fs::copy(&cli, &local)?;
        cli = local;
        fs::create_dir(dir.join("Runtime"))?;
        fs::write(dir.join("Runtime/GateKit.dll"), b"inert runtime")?;
    }
    let workspace = || {
        let mut cmd = Command::new(&cli);
        cmd.current_dir(&dir)
            .env("GATEKIT_HOME", &home)
            .arg("--json");
        cmd
    };
    let mut set = workspace();
    set.args(["game", "set"]).arg(source);
    if install.is_none() {
        assert!(!set.output()?.status.success());
        set.arg("--trust-local");
    }
    let selection = set.output()?;
    let info: serde_json::Value = serde_json::from_slice(&selection.stdout)?;
    assert!(selection.status.success(), "{info}");
    assert_eq!(info["capabilities"]["private_profiles"], install.is_some());
    if install.is_none() {
        let image = source.join("bin/bg3.exe");
        fs::write(&image, b"unexpected new edition")?;
        let changed = workspace().args(["profile", "create", "inert"]).output()?;
        assert_eq!(changed.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&changed.stdout).contains("Trusted game files changed"));
        assert!(!workspace_root.exists());
        fs::write(&image, b"bin/bg3.exe")?;
    }
    let absolute = dir.join("Absolute profile");
    for selector in [Path::new("inert"), &absolute] {
        let created = workspace()
            .args(["profile", "create"])
            .arg(selector)
            .output()?;
        let report: serde_json::Value = serde_json::from_slice(&created.stdout)?;
        if install.is_some() {
            assert!(created.status.success(), "{report}");
            let root = if selector.is_absolute() {
                selector
            } else {
                &workspace_root
            };
            let player = Path::new(report["player"].as_str().unwrap());
            assert!(player.starts_with(root.join("AC")) && player.is_dir());
            assert!(!root.join("Game").exists());
            let status = workspace().args(["status", "-p"]).arg(selector).output()?;
            assert!(
                status.status.success(),
                "{}",
                String::from_utf8_lossy(&status.stdout)
            );
            let state: serde_json::Value = serde_json::from_slice(&status.stdout)?;
            assert_eq!(state["state"], "stopped");
        } else {
            assert_eq!(created.status.code(), Some(1), "{report}");
            assert!(
                report["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("stock")),
                "{report}"
            );
            assert!(!workspace_root.exists() && !absolute.exists());
        }
    }
    let profile = if install.is_some() {
        fs::write(dir.join("gatekit.toml"), "profile='inert'\n")?;
        let initial = workspace().arg("deploy").output()?;
        assert!(
            initial.status.success(),
            "{}",
            String::from_utf8_lossy(&initial.stdout)
        );
        profiles::view(&workspace_root)?
    } else {
        // Explicitly trusted research images can exercise deployment internals.
        // The resulting raw workspace must never pass as a managed profile.
        assert!(!home.join("Profiles").try_exists()?);
        fs::create_dir(home.join("Profiles"))?;
        installation::create(source, &workspace_root, true)?;
        for selector in [Path::new("inert"), &workspace_root] {
            let status = workspace().args(["status", "-p"]).arg(selector).output()?;
            assert_eq!(status.status.code(), Some(1));
            // Even an invalid timeout must never reach worker validation on a raw workspace.
            let rejected = workspace()
                .args(["run", "--hidden", "--mute", "--timeout", "0", "-p"])
                .arg(selector)
                .output()?;
            assert_eq!(rejected.status.code(), Some(1));
            assert_eq!(rejected.stdout, status.stdout);
        }
        assert!(profiles::open(workspace_root.to_str().unwrap()).is_err());
        workspace_root.clone()
    };
    let bin = profile.join("Game/bin");
    assert_eq!(
        fs::read_dir(&bin)?.count(),
        if install.is_some() { 15 } else { 2 }
    );
    for image in ["bg3.exe", "bg3_dx11.exe"] {
        if install.is_some() {
            assert!(!bin.join(image).try_exists()?);
            continue;
        }
        assert!(!same_file::is_same_file(
            bin.join(image),
            source.join("bin").join(image)
        )?);
    }
    let assets = installation::data(&profile)?;
    let same = same_file::is_same_file(assets.join("Game.pak"), source.join("Data/Game.pak"))?;
    assert_eq!(same, install.is_none());
    if install.is_some() {
        assert_eq!(fs::metadata(assets.join("Game.pak"))?.len(), 0);
    }
    let project = dir.join("gatekit.toml");
    let bundle = dir.join("payload");
    fs::create_dir_all(bundle.join("NativeMods"))?;
    for path in ["version.dll", "DWrite.dll", "NativeMods/TestLibrary.dll"] {
        fs::write(bundle.join(path), b"inert content")?;
    }
    let config = "profile='inert'\n[[files]]\nsource='payload'\ntarget='bin'\n";
    fs::write(&project, config)?;
    if install.is_none() {
        let rejected = workspace().arg("deploy").output()?;
        assert_eq!(rejected.status.code(), Some(1));
        assert!(!bin.join("version.dll").exists());
    }
    let deploy = || -> io::Result<serde_json::Value> {
        if install.is_none() {
            return project::deploy(&profile, &project);
        }
        let reply = workspace().arg("deploy").output()?;
        let value = serde_json::from_slice(&reply.stdout)?;
        if !reply.status.success() {
            return Err(io::Error::other(format!("Deploy failed: {value}")));
        }
        Ok(value)
    };
    let first = deploy()?;
    if install.is_some() {
        assert_eq!(first["view"], serde_json::json!(profile));
    } else {
        assert_eq!(first["changed"], 3);
    }
    for file in ["version.dll", "DWrite.dll", "NativeMods/TestLibrary.dll"] {
        assert_eq!(fs::read(bin.join(file))?, b"inert content");
    }
    let library = bin.join("NativeMods/TestLibrary.dll");
    fs::write(&library, b"user change")?;
    assert!(deploy().is_err());
    assert_eq!(fs::read(&library)?, b"user change");
    fs::write(&library, b"inert content")?;
    let foreign = bin.join("Unknown.dll");
    fs::write(&foreign, b"not declared")?;
    assert!(deploy().is_err());
    assert_eq!(fs::read(&foreign)?, b"not declared");
    fs::remove_file(foreign)?;
    fs::write(&project, "profile='inert'\n")?;
    deploy()?;
    assert!(!library.exists());
    let lock = profile::lock(&profile)?;
    installation::remove_data(&profile)?;
    drop(lock);
    assert_eq!(profile::resolve(&dir)?, dir);
    assert_eq!(dir.parent(), Some(parent.as_path()));
    gatekit_game::validate_tree(&dir, true)?;
    fs::remove_dir_all(dir)
}

#[test]
fn private_bin_follows_project_receipts() -> io::Result<()> {
    exercise(None)
}

#[test]
#[ignore = "requires BG3_INSTALL pointing to a local Steam installation"]
fn stock_and_pinned_dll_profile() -> io::Result<()> {
    exercise(Some(&fs::canonicalize(
        env::var_os("BG3_INSTALL").expect("BG3_INSTALL"),
    )?))
}
