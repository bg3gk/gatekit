//! Installation changes without launching the game. Synthetic images permit selection only.
use super::{Fixture, empty_archive, unknown_game};
use gatekit_game::{appcontainer::Container, digest, profile};
use serde_json::json;
use std::{fs, io, path::Path};

#[test]
fn refresh_retries_same_installation_before_first_launch() -> io::Result<()> {
    use std::{io::Write, os::windows::fs::OpenOptionsExt};
    let fixture = Fixture::new()?;
    let home = &fixture.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let source = fixture.0.join("Game");
    unknown_game(&source)?;
    let path = source.to_str().unwrap();
    let cli = |args: &[&str]| fixture.cli(home, args);
    cli(&["profile", "create", "Probe", "--game", path])?;
    let root = home.join("Profiles/Probe");
    let ac = Container::reopen(&root)?;
    let settings = ac.player().join("graphicSettings.lsx");
    fs::write(&settings, b"private graphics")?;
    let pin = root.join("shared-install.txt");
    let initial = fs::read(&pin)?;
    let refresh = || cli(&["profile", "refresh", "Probe", "--game", path]);
    assert_eq!(refresh()?["game"], json!(source));
    assert_eq!(fs::read(&pin)?, initial);

    // Change the digest while keeping the fixture a readable PE image.
    fs::File::options()
        .append(true)
        .open(source.join("bin/bg3.exe"))?
        .write_all(b"updated")?;
    assert!(profile::verify(&root).is_err());
    let held = fs::File::options().read(true).share_mode(1).open(&pin)?;
    assert!(refresh().is_err());
    drop(held);
    assert_eq!(fs::read(&pin)?, initial);
    assert_eq!(refresh()?["game"], json!(source));
    let updated = fs::read(&pin)?;
    assert_ne!(updated, initial);
    assert_eq!(profile::verify(&root)?, source);
    cli(&["profile", "refresh", "Probe"])?;
    assert_eq!(fs::read(&pin)?, updated);
    assert_eq!(fs::read(&settings)?, b"private graphics");
    assert!(!ac.base().join("GameView/Workspace").try_exists()?);
    Ok(())
}

#[test]
fn relink_missing_game_before_first_launch() -> io::Result<()> {
    let fixture = Fixture::new()?;
    move_game(&fixture, &fixture.0)
}

pub(super) fn move_game(fixture: &Fixture, destination: &Path) -> io::Result<()> {
    let home = &fixture.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let cli = |args: &[&str]| fixture.cli(home, args);
    let old = fixture.0.join("Game");
    unknown_game(&old)?;
    let name = "Кампания Ω";
    let created = cli(&["profile", "create", name, "--game", old.to_str().unwrap()])?;
    let id = created["id"].as_str().unwrap();
    let root = home.join("Profiles").join(name);
    let ac = Container::reopen(&root)?;
    let base = ac.base().to_owned();
    let player = ac.player();
    drop(ac);

    // Two portable data packages with an explicit, non-default order.
    for label in ["first", "second"] {
        let folder = root.join("GateKitMods").join(label);
        fs::create_dir(&folder)?;
        fs::write(
            folder.join("manifest.toml"),
            format!(
                "id='demo/{label}'\ntitle='{label}'\ndescription='Example'\nauthor='GateKit'\n\
                 version='1.0.0'\napi=2\nside='client'\n[resources]\nrules='rules.txt'\n"
            ),
        )?;
        fs::write(folder.join("rules.txt"), label)?;
    }
    cli(&["packages", "enable", "-p", id, "demo/first", "demo/second"])?;
    cli(&[
        "content",
        "order",
        "-p",
        id,
        "--expected",
        "gatekit:demo/first,gatekit:demo/second",
        "gatekit:demo/second",
        "gatekit:demo/first",
    ])?;
    let packages = cli(&["packages", "list", "-p", id])?;
    assert_eq!(packages["packages"][0]["id"], "demo/second");
    assert_eq!(packages["packages"][1]["id"], "demo/first");

    let slot = player.join("PlayerProfiles/Public/Savegames/Story/Slot");
    fs::create_dir(&slot)?;
    fs::write(slot.join("Slot.lsv"), b"private save")?;
    fs::write(player.join("graphicSettings.lsx"), b"private graphics")?;
    fs::write(player.join("Mods/Example.pak"), empty_archive())?;
    fs::write(root.join("Заметки.txt"), b"personal notes")?;
    let personal = [
        home.join("Settings/profiles.json"),
        root.join("workspace.id"),
        root.join("profile.toml"),
        base.join("owner.txt"),
        root.join("GateKit/Player/packages.json"),
        root.join("GateKit/BG3Mods/selection.json"),
        player.join("Mods/Example.pak"),
        player.join("graphicSettings.lsx"),
        slot.join("Slot.lsv"),
        root.join("Заметки.txt"),
    ];
    let before = personal
        .iter()
        .map(|p| digest(p))
        .collect::<io::Result<Vec<_>>>()?;
    let check_personal = || -> io::Result<()> {
        for (path, hash) in personal.iter().zip(&before) {
            assert_eq!(&digest(path)?, hash, "{}", path.display());
        }
        Ok(())
    };
    let pin = root.join("shared-install.txt");
    let initial = fs::read(&pin)?;
    let relink = |path: &Path| cli(&["profile", "relink", name, "--game", path.to_str().unwrap()]);

    // A valid game layout must still be rejected inside a profile.
    let nested = root.join("Nested");
    fs::rename(&old, &nested)?;
    assert!(relink(&nested).is_err());
    assert_eq!(fs::read(&pin)?, initial);
    let other = fixture.0.join("Other installation");
    fs::rename(&nested, &other)?;
    cli(&["game", "set", other.to_str().unwrap()])?;
    assert_eq!(fs::read(&pin)?, initial);
    assert_eq!(
        cli(&["profile", "list", "--quick"])?["profiles"][0]["id"],
        id
    );
    let offline = cli(&["profile", "info", id])?;
    assert_eq!(offline["game"], json!(old));
    assert!(offline["installation"]["error"].is_string());

    let new = destination.join("Новая игра Ω");
    for dir in ["bin", "Data"] {
        fs::create_dir_all(new.join(dir))?;
    }
    unknown_game(&new)?;
    let archive = new.join("Data/Game.pak");
    fs::write(&archive, b"truncated")?;
    assert!(relink(&new).is_err());
    fs::write(&archive, empty_archive())?;
    let path = new.to_str().unwrap();
    assert!(cli(&["profile", "refresh", name, "--game", path]).is_err());
    let lease = profile::lock(&root)?;
    assert!(relink(&new).is_err());
    drop(lease);
    assert_eq!(fs::read(&pin)?, initial);
    check_personal()?;

    let receipt = relink(&new)?;
    assert_eq!(receipt["game"], json!(new));
    assert!(receipt["warning"].is_string());
    assert_eq!(profile::verify(&root)?, new);
    assert_eq!(cli(&["game", "info"])?["source"], json!(other));
    let reopened = cli(&["profile", "summary", id])?;
    assert_eq!(reopened["game"], json!(new));
    assert_eq!(reopened["workspace"], created["workspace"]);
    assert_eq!(reopened["player"], json!(player));
    assert_eq!(reopened["installation"]["capabilities"]["host"], false);
    assert_eq!(
        cli(&["packages", "list", "-p", id])?["packages"],
        packages["packages"]
    );
    check_personal()?;
    for (file, digest) in personal.iter().zip(before) {
        println!(
            "Unchanged SHA-256 {digest}  {}",
            file.strip_prefix(home).unwrap().display()
        );
    }
    assert!(!old.try_exists()?);
    assert!(!base.join("GameView/Workspace").try_exists()?);
    Ok(())
}

#[test]
#[ignore = "requires stock BG3_INSTALL binaries; uses empty fixture PAKs and never launches"]
fn relink_prepared_after_failed_workspace_publication() -> io::Result<()> {
    use gatekit_game::{installation, profiles};
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new()?;
    let home = &fixture.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let cli = |args: &[&str]| fixture.cli(home, args);
    let source = fixture.0.join("Game");
    super::stock_layout(&source)?;
    fs::create_dir(home.join("Runtime"))?;
    fs::write(home.join("Runtime/GateKitMedia.dll"), b"deployment only")?;
    let project = fixture.0.join("gatekit.toml");
    fs::write(&project, "profile='Probe'\n")?;
    cli(&[
        "profile",
        "create",
        "Probe",
        "--vanilla",
        "--game",
        source.to_str().unwrap(),
    ])?;
    cli(&["--project", project.to_str().unwrap(), "deploy"])?;
    let root = home.join("Profiles/Probe");
    let view = profiles::view(&root)?;
    let pin = root.join("shared-install.txt");
    let inner = view.join("shared-install.txt");
    let original = fs::read(&pin)?;
    let note = view.join("Game/bin/Заметки.txt");
    fs::write(&note, b"keep this")?;
    // A verified loader deployment is a private modification. The fixture
    // never executes this placeholder or starts a game.
    let loader = view.join("Game/bin/bink2w64.dll");
    let backup = view.join("Game/bin/bink2w64_original.dll");
    let stock = digest(&loader)?;
    fs::rename(&loader, &backup)?;
    fs::write(&loader, b"inert loader")?;
    let owner = view.join("GateKit/package-resources");
    fs::write(
        view.join("GateKit/deployment.json"),
        serde_json::to_vec(&json!({
            "bin/bink2w64.dll":{"hash":digest(&loader)?,"original":stock,"owner":owner},
            "bin/bink2w64_original.dll":{"hash":stock,"owner":owner}
        }))?,
    )?;
    let next = fixture.0.join("Перенос Ω");
    fs::rename(&source, &next)?;
    let relink = || {
        cli(&[
            "profile",
            "relink",
            "Probe",
            "--game",
            next.to_str().unwrap(),
        ])
    };
    let offline = cli(&["profile", "info", "Probe"])?;
    assert_eq!(offline["game"], json!(source));
    assert!(offline["installation"]["error"].is_string());
    let busy = profile::lock(&view)?;
    assert!(relink().is_err());
    drop(busy);
    let foreign = String::from_utf8_lossy(&original)
        .replace(&*source.to_string_lossy(), &next.to_string_lossy());
    fs::write(&inner, foreign)?;
    assert!(relink().is_err());
    fs::write(&inner, b"invalid")?;
    assert!(relink().is_err());
    fs::write(&inner, &original)?;
    fs::write(&loader, b"foreign edit")?;
    assert!(relink().is_err());
    assert_eq!(fs::read(&loader)?, b"foreign edit");
    fs::write(&loader, b"inert loader")?;
    assert_eq!(fs::read(&pin)?, original);
    // Deny the final replacement only. A different CLI process must resume
    // from the committed private view without accepting unrelated changes.
    let held = fs::File::options().read(true).share_mode(1).open(&pin)?;
    let error = relink().unwrap_err();
    drop(held);
    eprintln!("Interrupted workspace publication: {error}");
    assert_eq!(fs::read(&pin)?, original);
    assert_eq!(profile::verify(&view)?, next);
    assert!(profiles::Access::lock(&root).is_err());
    assert_eq!(
        cli(&["profile", "list", "--quick"])?["profiles"][0]["relink_pending"],
        true
    );
    fs::write(&note, b"edited after failure")?;
    assert!(relink().is_err());
    assert_eq!(fs::read(&note)?, b"edited after failure");
    fs::write(&note, b"keep this")?;
    relink()?;
    assert!(!root.join("GateKit/relink.json").try_exists()?);
    assert_eq!(profile::verify(&root)?, next);
    assert_eq!(profile::verify(&view)?, next);
    assert_eq!(installation::source(&view)?, next);
    assert_eq!(fs::read(&loader)?, b"inert loader");
    assert_eq!(digest(&backup)?, stock);
    assert_eq!(fs::read(&note)?, b"keep this");
    assert_eq!(cli(&["profile", "info", "Probe"])?["game"], json!(next));
    assert_eq!(fs::metadata(view.join("Game/Data/Game.pak"))?.len(), 0);
    Ok(())
}
