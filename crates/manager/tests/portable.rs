//! Exercise the manager CLI from an unrelated working directory. Never run BG3.
use gatekit_game::{digest, installation, profile, profiles, release};
use serde_json::{Value, json};
#[path = "../../game/src/packages/tests/contract_image.rs"]
mod contract_image;
#[path = "portable/relink.rs"]
mod relink;
#[path = "portable/volumes.rs"]
mod volumes;
use std::{
    env, fs, io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn target() -> io::Result<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    profile::resolve(&root.join(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into())))
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> io::Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = target()?.join(format!("portable-{}-{stamp}", std::process::id()));
        fs::create_dir(&root)?;
        let fixture = Self(root);
        for name in [
            "cwd",
            "Temp",
            "Game/bin",
            "Game/Data",
            "Game/GateKit",
            "Detached Ω",
        ] {
            fs::create_dir_all(fixture.0.join(name))?;
        }
        Ok(fixture)
    }

    fn homes(&self) -> [PathBuf; 2] {
        ["Game/GateKit", "Detached Ω"].map(|s| self.0.join(s))
    }

    fn cli(&self, home: &Path, args: &[&str]) -> io::Result<Value> {
        let mut cmd = Command::new(home.join("gatekit.exe"));
        for (key, _) in env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GATEKIT_")
            {
                cmd.env_remove(key);
            }
        }
        let output = cmd
            .current_dir(self.0.join("cwd"))
            .env_remove("BG3_INSTALL")
            .env(
                "PATH",
                PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32"),
            )
            .env("TEMP", self.0.join("Temp"))
            .env("TMP", self.0.join("Temp"))
            .arg("--json")
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "{args:?}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn check_home(&self, home: &Path) -> io::Result<()> {
        assert_eq!(self.cli(home, &["settings"])?["home"], json!(home));
        let tools = self.cli(home, &["tools", "status"])?;
        assert_eq!(tools["installed"], false);
        assert_eq!(tools["path"], json!(home.join("Tools")));
        for name in [
            "Tools",
            "SDK",
            "tadpole.exe",
            "candlekeep.exe",
            "gatekit-dev.exe",
            "gatekit-i18n.exe",
        ] {
            assert!(!home.join(name).try_exists()?);
        }
        assert_eq!(self.cli(home, &["profile", "list"])?["profiles"], json!([]));
        assert!(fs::read_dir(self.0.join("cwd"))?.next().is_none());
        assert!(fs::read_dir(self.0.join("Temp"))?.next().is_none());
        Ok(())
    }

    fn check_package_order(&self, home: &Path, id: &str) -> io::Result<()> {
        #[path = "../../../sdk/tests/samples.rs"]
        mod samples;
        let examples = samples::examples();
        let packages = |args: &[&str]| {
            let mut command = vec!["packages"];
            command.extend_from_slice(args);
            command.extend(["-p", id]);
            self.cli(home, &command)
        };
        for folder in ["data", "resources"] {
            packages(&["install", examples.join(folder).to_str().unwrap()])?;
        }
        let (arcana, palette) = ("gatekit/arcana", "gatekit/palette");
        packages(&["enable", arcana, palette])?;
        let disabled = packages(&["list"])?;
        assert_eq!(disabled["packages"][0]["reason"], "GateKit runtime is off");
        assert_eq!(disabled["packages"][0]["active"], false);
        self.cli(home, &["profile", "set", id, "--vanilla=false"])?;
        let initial = packages(&["list"])?;
        assert_eq!(initial["packages"][0]["id"], arcana);
        assert_eq!(packages(&["operations"])?, initial["contracts"]);
        let empty = packages(&["operations", "example/uninstalled/query"])?;
        assert_eq!(empty["links"], json!([]));
        let (a, b) = ("gatekit:gatekit/arcana", "gatekit:gatekit/palette");
        let reverse = [
            "content",
            "order",
            "-p",
            id,
            "--expected",
            "gatekit:gatekit/arcana,gatekit:gatekit/palette",
            b,
            a,
        ];
        assert_eq!(self.cli(home, &reverse)?["priorities"], json!([b, a]));
        let stale = self.cli(home, &reverse).unwrap_err();
        assert!(
            stale.to_string().contains("Content order changed"),
            "{stale}"
        );
        let reopened = packages(&["list"])?;
        assert_eq!(reopened["packages"][0]["id"], palette);
        assert_eq!(reopened["packages"][1]["position"], 2);
        self.cli(
            home,
            &[
                "content",
                "order",
                "-p",
                id,
                "--expected",
                "gatekit:gatekit/palette,gatekit:gatekit/arcana",
                a,
                b,
            ],
        )?;
        assert_eq!(packages(&["list"])?["packages"][0]["id"], arcana);
        Ok(())
    }

    fn cleanup(&self) -> io::Result<()> {
        Self::remove_test_tree(&self.0, &target()?)
    }

    fn remove_test_tree(folder: &Path, parent: &Path) -> io::Result<()> {
        let root = profile::resolve(folder)?;
        assert_eq!(root, folder);
        assert_eq!(root.parent(), Some(parent));
        // All CLI children have exited. Reject any links and remaining writers.
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            for item in fs::read_dir(dir)? {
                let path = item?.path();
                if gatekit_game::checked(&path)?.is_dir() {
                    pending.push(path);
                } else {
                    let file = fs::File::options()
                        .read(true)
                        .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
                        .open(&path)
                        .map_err(|e| {
                            io::Error::new(e.kind(), format!("{}: {e}", path.display()))
                        })?;
                    gatekit_game::validate_private_handle(&file, &path)?;
                }
            }
        }
        fs::remove_dir_all(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            if std::thread::panicking() {
                eprintln!("Kept {}: {error}", self.0.display());
            } else {
                panic!("Kept {}: {error}", self.0.display());
            }
        }
    }
}

#[test]
fn init_without_cargo_leaves_project_retryable() -> io::Result<()> {
    use std::io::Write;

    let test = Fixture::new()?;
    let home = &test.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let archive = test.0.join("local SDK.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create_new(&archive)?);
    let options = zip::write::SimpleFileOptions::default();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for name in [
        "Cargo.toml",
        "LICENSE",
        "rust-toolchain.toml",
        "sdk/rust/Cargo.toml",
        "sdk/template/Cargo.toml",
        "sdk/template/gatekit.toml",
        "sdk/template/lib.rs",
    ] {
        zip.start_file(name, options)?;
        zip.write_all(&fs::read(root.join(name))?)?;
    }
    zip.start_file("gatekit-validate.exe", options)?;
    zip.write_all(b"unused")?;
    drop(zip.finish()?);
    let hash = digest(&archive)?;
    let args = [
        "init",
        "--sdk-archive",
        archive.to_str().unwrap(),
        "--sha256",
        &hash,
    ];
    for _ in 0..2 {
        let error = test.cli(home, &args).unwrap_err();
        assert!(error.to_string().contains("gatekit setup"), "{error}");
        for entry in fs::read_dir(test.0.join("cwd"))? {
            assert_eq!(entry?.file_name(), ".gatekit");
        }
    }
    Ok(())
}

#[test]
fn malformed_update_never_schedules_an_installer() -> io::Result<()> {
    let test = Fixture::new()?;
    let archive = test.0.join("local update.zip");
    fs::write(&archive, b"PK\x03\x04cut short")?;
    for home in test.homes() {
        let cli = home.join("gatekit.exe");
        fs::copy(env!("CARGO_BIN_EXE_gatekit"), &cli)?;
        let original = digest(&cli)?;
        let error = test
            .cli(&home, &["update", "--from", archive.to_str().unwrap()])
            .unwrap_err();
        assert!(error.to_string().to_lowercase().contains("zip"), "{error}");
        assert!(!home.join("Temp").try_exists()?);
        assert_eq!(digest(&cli)?, original);
        assert_eq!(fs::read(&archive)?, b"PK\x03\x04cut short");
    }
    Ok(())
}

fn empty_archive() -> [u8; 49] {
    let mut bytes = [0; 49];
    bytes[..8].copy_from_slice(b"LSPK\x12\0\0\0");
    bytes[8] = 40;
    bytes[16] = 9;
    bytes[38] = 1;
    bytes[44] = 1;
    bytes
}

fn unknown_game(game: &Path) -> io::Result<()> {
    for file in ["bin/bg3.exe", "bin/bg3_dx11.exe", "bin/SDL2.dll"] {
        fs::copy(env!("CARGO_BIN_EXE_gatekit"), game.join(file))?;
    }
    fs::write(game.join("Data/Game.pak"), empty_archive())
}

#[test]
#[ignore = "requires a visual-tests desktop executable in GATEKIT_VISUAL_MANAGER"]
fn desktop_selects_an_unknown_installation() -> io::Result<()> {
    let test = Fixture::new()?;
    let game = test.0.join("Игра Ω");
    fs::rename(test.0.join("Game"), &game)?;
    unknown_game(&game)?;
    let home = &test.homes()[1];
    let output = Command::new(env::var_os("GATEKIT_VISUAL_MANAGER").unwrap())
        .env("GATEKIT_HOME", home)
        .env("GATEKIT_TEST_GAME", game)
        .env("GATEKIT_PREVIEW", "selection")
        .env("GATEKIT_PREVIEW_LOCALE", "ru")
        .current_dir(test.0.join("cwd"))
        .output()?;
    let log = String::from_utf8_lossy(&output.stderr);
    eprintln!("{log}");
    assert!(output.status.success() && log.contains("GPUI game selection passed"));
    assert!(home.join("Settings/game.json").is_file());
    Ok(())
}

#[test]
fn cli_settings_follow_the_executable() -> io::Result<()> {
    let test = Fixture::new()?;
    let game = test.0.join("Game");
    unknown_game(&game)?;
    let [inside, separate] = test.homes();
    for home in [&inside, &separate] {
        fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
        let missing = test.cli(home, &["status", "-p", "Missing"]).unwrap_err();
        assert!(
            missing.to_string().contains("Unknown profile Missing"),
            "{missing}"
        );
        assert!(!home.join("Settings").try_exists()?);
        test.check_home(home)?;
        assert!(!home.join("Settings/game.json").exists());
        let selected = test.cli(home, &["game", "set", game.to_str().unwrap()])?;
        assert!(selected["warning"].as_str().unwrap().contains("bg3.exe"));
        assert_eq!(selected["build"], Value::Null);
        assert_eq!(selected["capabilities"]["isolated_launch"], false);
        let info = test.cli(home, &["game", "info"])?;
        assert_eq!(info["source"], json!(game));
        assert!(info.get("warning").is_none());
        assert_eq!(info["limitations"], selected["warning"]);
        assert!(home.join("Settings/game.json").is_file());
    }
    assert!(!same_file::is_same_file(
        inside.join("Settings/game.json"),
        separate.join("Settings/game.json")
    )?);
    Ok(())
}

/// A private filesystem layout with no game binaries or live registration.
fn synthetic_profile(root: &Path, pin: &[u8], index: usize, vanilla: bool) -> io::Result<()> {
    use gatekit_game::appcontainer::Container;
    fs::create_dir(root)?;
    for dir in ["AC", "GateKit", "Sessions"] {
        fs::create_dir(root.join(dir))?;
    }
    fs::write(root.join("shared-install.txt"), pin)?;
    fs::write(root.join("session.lock"), [])?;
    fs::write(root.join("workspace.id"), format!("{index:x}-1"))?;
    let _lock = profile::lock(root)?;
    let _container = Container::open(root)?;
    fs::write(
        root.join("profile.toml"),
        format!(
            r#"
id = "{index:032x}"
name = "Player {index:04}"
group = ""
notes = ""
favorite = false
seed = 0
custom_icon = false
vanilla = {vanilla}
renderer = "dx11"
hidden = false
sound = true
skip_intro = true
achievements = true
gamepad = false
continue = false
save = ""
level = ""
"#
        ),
    )?;
    Ok(())
}

#[test]
fn fresh_managers_distinguish_simultaneous_launches_from_stale_markers() -> io::Result<()> {
    let fixture = Fixture::new()?;
    independent_profiles(&fixture, &fixture.0)
}

#[test]
fn launch_and_deploy_recheck_profile_after_progress_callbacks() -> io::Result<()> {
    // Run the embedding API in its own Manager home. An absent worker keeps
    // this test independent of any installed runtime or game.
    let fixture = Fixture::new()?;
    if env::var_os("GK_PROGRESS_CHILD").is_none() {
        let output = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "launch_and_deploy_recheck_profile_after_progress_callbacks",
            ])
            .current_dir(fixture.0.join("cwd"))
            .env("GK_PROGRESS_CHILD", "1")
            .env("GATEKIT_HOME", &fixture.homes()[1])
            .env("GATEKIT_EXE", fixture.0.join("absent.exe"))
            .env("CARGO_TARGET_DIR", target()?)
            .output()?;
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return Ok(());
    }
    let home = &fixture.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let game = fixture.0.join("Game");
    for name in ["bin/bg3.exe", "bin/bg3_dx11.exe"] {
        fs::write(game.join(name), name)?;
    }
    let prototype = fixture.0.join("Prototype");
    profile::create(&game, &prototype)?;
    let root = fixture.0.join("Probe");
    synthetic_profile(
        &root,
        &fs::read(prototype.join("shared-install.txt"))?,
        12,
        false,
    )?;
    let path = root.to_str().unwrap();
    let run = |command: &str, options: &[&str], edit: &[&str]| {
        let args = [command, "-p", path]
            .into_iter()
            .chain(options.iter().copied())
            .map(String::from)
            .collect();
        let changes = ["profile", "set", path]
            .into_iter()
            .chain(edit.iter().copied())
            .collect::<Vec<_>>();
        let edited = std::cell::Cell::new(false);
        let error = gatekit_manager::execute_observed(
            args,
            |step| {
                if step == "Preparing private game files" {
                    assert!(!edited.replace(true));
                    fixture.cli(home, &changes).unwrap();
                }
            },
            &gatekit_manager::Cancellation::default(),
        )
        .unwrap_err();
        assert!(edited.get(), "{error}");
        assert!(!root.join("GateKit/launching").exists());
        assert!(!root.join("GateKit/profile.ico").exists());
        error.to_string()
    };
    for edit in [
        ["--vanilla", "true"],
        ["--renderer", "vulkan"],
        ["--save", "QuickSave_2"],
        ["--achievements", "false"],
    ] {
        let error = run("run", &[], &edit);
        assert!(error.contains("Profile changed while preparing"), "{error}");
    }
    // An explicit override or a note edit cannot change the requested launch.
    for edit in [
        ["--renderer", "dx11"],
        ["--save", "QuickSave_1"],
        ["--sound", "false"],
        ["--notes", "updated"],
    ] {
        let error = run("run", &["--renderer", "vulkan", "--menu", "--mute"], &edit);
        assert!(error.contains("Set GATEKIT_EXE"), "{error}");
    }
    let project = fixture.0.join("gatekit.toml");
    fs::write(&project, "")?;
    let error = run(
        "deploy",
        &["--project", project.to_str().unwrap()],
        &["--vanilla", "false"],
    );
    assert!(error.contains("Profile changed while preparing"), "{error}");
    assert!(!root.join("GateKitMods").try_exists()?);
    assert!(!root.join("GateKit/Player").try_exists()?);
    Ok(())
}

fn independent_profiles(fixture: &Fixture, second: &Path) -> io::Result<()> {
    let home = &fixture.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let game = fixture.0.join("Game");
    for file in ["bin/bg3.exe", "bin/bg3_dx11.exe"] {
        fs::write(game.join(file), file)?;
    }
    let prototype = fixture.0.join("Prototype");
    profile::create(&game, &prototype)?;
    let pin = fs::read(prototype.join("shared-install.txt"))?;
    let roots = [home.join("Profiles/First"), second.join("Second")];
    fs::create_dir(home.join("Profiles"))?;
    let cli = |args: &[&str]| fixture.cli(home, args);
    let ids = [21, 22].map(|index| format!("{index:032x}"));
    for (i, root) in roots.iter().enumerate() {
        synthetic_profile(root, &pin, i + 21, true)?;
        let row = cli(&["profile", "attach", root.to_str().unwrap()])?;
        assert_eq!(row["id"], ids[i]);
        assert_eq!(row["root"], json!(root));
        profiles::write_private(&root.join("GateKit/private"), ids[i].as_bytes())?;
    }
    // Keep the two independent lifetime handles across Manager process exits.
    let launching = |root: &Path| -> io::Result<_> {
        let workspace = profile::lock(root)?;
        let launch = profile::lease_file(&root.join("GateKit/launching"), true, true)?;
        launch.try_lock().unwrap();
        Ok((workspace, launch))
    };
    let state = |id: &str| cli(&["status", "-p", id]).map(|v| v["state"].clone());
    for [a, b] in [[0, 1], [1, 0]] {
        let original = fs::read(roots[a].join("profile.toml"))?;
        let first = launching(&roots[a])?;
        assert_eq!(state(&ids[a])?, "starting");
        assert_eq!(state(&ids[b])?, "stopped");
        assert_eq!(
            profile::lock(&roots[a]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(cli(&["profile", "set", &ids[a], "--notes", "blocked"]).is_err());
        cli(&["profile", "set", &ids[b], "--notes", "available"])?;
        let second = launching(&roots[b])?;
        assert_eq!(state(&ids[a])?, "starting");
        assert_eq!(state(&ids[b])?, "starting");
        let rows = cli(&["profile", "list", "--quick"])?;
        assert_eq!(rows["profiles"].as_array().unwrap().len(), 2);
        drop(first);
        assert_eq!(state(&ids[a])?, "stopped");
        assert_eq!(state(&ids[b])?, "starting");
        assert_eq!(fs::read(roots[a].join("profile.toml"))?, original);
        drop(second);
        assert_eq!(state(&ids[b])?, "stopped");
    }
    // A disconnected folder must preserve its ID mapping and must not
    // interfere with recovery of a different, still-leased workspace.
    let registered = home.join("Settings/profiles.json");
    let mapping = fs::read(&registered)?;
    let hidden = second.join("Disconnected");
    let running = launching(&roots[0])?;
    fs::rename(&roots[1], &hidden)?;
    let offline = cli(&["profile", "list", "--quick"])?;
    assert_eq!(offline["offline"][0]["id"], ids[1]);
    assert_eq!(offline["offline"][0]["root"], json!(roots[1]));
    assert_eq!(offline["profiles"][0]["id"], ids[0]);
    assert_eq!(state(&ids[0])?, "starting");
    assert!(state(&ids[1]).is_err());
    assert!(cli(&["profile", "set", &ids[1], "--notes", "blocked"]).is_err());
    assert!(!roots[1].try_exists()?);
    drop(running);
    cli(&["profile", "set", &ids[0], "--notes", "still available"])?;
    fs::rename(hidden, &roots[1])?;
    for (id, root) in ids.iter().zip(&roots) {
        assert_eq!(state(id)?, "stopped");
        assert_eq!(cli(&["profile", "summary", id])?["root"], json!(root));
        assert_eq!(fs::read(root.join("GateKit/private"))?, id.as_bytes());
    }
    assert_eq!(fs::read(registered)?, mapping);
    Ok(())
}

#[test]
fn registered_profile_cannot_be_replaced_by_a_copy_or_reused_path() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let home = &fixture.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let game = fixture.0.join("Game");
    for file in ["bin/bg3.exe", "bin/bg3_dx11.exe"] {
        fs::write(game.join(file), file)?;
    }
    let prototype = fixture.0.join("Prototype");
    profile::create(&game, &prototype)?;
    let pin = fs::read(prototype.join("shared-install.txt"))?;
    let root = fixture.0.join("Original");
    let path = root.to_str().unwrap();
    let clone = home.join("Profiles/Copy");
    fs::create_dir(clone.parent().unwrap())?;
    synthetic_profile(&root, &pin, 10, true)?;
    let cli = |args: &[&str]| fixture.cli(home, args);
    let id = format!("{:032x}", 10);
    let replacement = format!("{:032x}", 11);
    assert_eq!(
        cli(&["profile", "command", path])?["command"],
        format!("gatekit run -p \"{path}\"")
    );
    let original = cli(&["profile", "attach", path])?;
    assert_eq!(original["id"], id);
    let project = fixture.0.join("cwd/gatekit.toml");
    let generated = cli(&["init", "-p", "Player 0010"])?;
    assert_eq!(generated["profile"], id);
    assert_eq!(
        gatekit_game::project::Project::read(&project)?
            .profile
            .as_deref(),
        Some(id.as_str())
    );
    assert_eq!(
        cli(&["profile", "command", path])?["command"],
        format!("gatekit run -p \"{id}\"")
    );
    cli(&["profile", "rename", &id, "Renamed"])?;
    assert_eq!(cli(&["profile", "summary", "Renamed"])?["id"], id);
    assert_eq!(cli(&["status"])?["state"], "stopped");
    fs::remove_file(&project)?;
    assert_eq!(
        cli(&["status", "-p", &id.to_ascii_uppercase()])?["state"],
        "stopped"
    );
    let index = home.join("Settings/profiles.json");
    let registered = fs::read(&index)?;
    let sidebar = home.join("Settings/sidebar.json");
    let catalog = cli(&["profile", "list", "--quick"])?;
    fs::write(&sidebar, b"{")?;
    let damaged = cli(&["profile", "list", "--quick"])?;
    assert_eq!(damaged["profiles"], catalog["profiles"]);
    assert!(!damaged["issues"].as_array().unwrap().is_empty());
    assert!(cli(&["profile", "layout", "create", "Example"]).is_err());
    assert_eq!(fs::read(&sidebar)?, b"{");
    fs::remove_file(&sidebar)?;
    let lock = profile::lease_file(&home.join("Settings/sidebar.lock"), true, true)?;
    lock.try_lock().unwrap();
    assert!(cli(&["profile", "layout", "create", "Example"]).is_err());
    assert_eq!(
        cli(&["profile", "list", "--quick"])?["profiles"],
        catalog["profiles"]
    );
    drop(lock);
    let revision = catalog["revision"].to_string();
    cli(&[
        "profile", "layout", "--expect", &revision, "create", "Campaign",
    ])?;
    assert!(
        cli(&[
            "profile", "layout", "--expect", &revision, "create", "Other"
        ])
        .is_err()
    );
    let mut layout = catalog["layout"].clone();
    layout["groups"] = json!(["Campaign", ""]);
    let intent = json!({
        "layout":layout,
        "pending":{&id:{"workspace":original["workspace"],"from":"","to":"Campaign"}}
    });
    fs::write(&sidebar, serde_json::to_vec(&intent)?)?;
    let hidden = fixture.0.join("Disconnected");
    fs::rename(&root, &hidden)?;
    synthetic_profile(&clone, &pin, 10, true)?;
    let copy_before = fs::read(clone.join("profile.toml"))?;
    let offline = cli(&["profile", "list", "--quick"])?;
    assert_eq!(offline["profiles"], json!([]));
    assert_eq!(offline["offline"][0]["id"], id);
    assert_eq!(offline["offline"][0]["root"], json!(root));
    assert!(cli(&["profile", "rename", &id, "Mistake"]).is_err());
    assert!(cli(&["status", "-p", "Player 0010"]).is_err());
    assert!(cli(&["status", "-p", clone.to_str().unwrap()]).is_err());
    synthetic_profile(&root, &pin, 11, true)?;
    let foreign = fs::read(root.join("profile.toml"))?;
    for selector in [&id, &replacement, path, "Player 0011"] {
        assert!(cli(&["profile", "rename", selector, "Mistake"]).is_err());
    }
    assert!(cli(&["profile", "attach", path]).is_err());
    let unavailable = cli(&["profile", "list", "--quick"])?;
    assert_eq!(unavailable["profiles"], json!([]));
    assert_eq!(unavailable["offline"][0]["id"], id);
    assert_eq!(fs::read(root.join("profile.toml"))?, foreign);
    assert_eq!(fs::read(&index)?, registered);

    // Even a reused metadata ID is insufficient to resume a pending change.
    fs::write(root.join("profile.toml"), &copy_before)?;
    let blocked = cli(&["profile", "list", "--quick"])?;
    assert!(
        blocked["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap().contains("original profile workspace"))
    );
    assert_eq!(fs::read(root.join("profile.toml"))?, copy_before);
    assert_eq!(fs::read(clone.join("profile.toml"))?, copy_before);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&sidebar)?)?,
        intent
    );
    fs::rename(&root, fixture.0.join("Replacement"))?;
    fs::rename(hidden, &root)?;
    let restored = cli(&["profile", "list", "--quick"])?;
    assert_eq!(restored["profiles"][0]["group"], "Campaign");
    assert_eq!(restored["profiles"][0]["root"], json!(root));
    assert_eq!(fs::read(clone.join("profile.toml"))?, copy_before);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&sidebar)?)?["pending"],
        json!({})
    );

    // Corruption must never silently enable discovery at a stale location.
    let escaped = serde_json::to_string(&root)?;
    fs::write(&index, format!(r#"{{"{id}":{escaped},"{id}":{escaped}}}"#))?;
    assert!(cli(&["status", "-p", path]).is_err());
    fs::write(&index, registered)?;
    let lock = home.join("Settings/profiles.lock");
    let busy = fs::File::options().read(true).write(true).open(&lock)?;
    busy.try_lock().unwrap();
    assert!(cli(&["profile", "attach", path]).is_err());
    assert_eq!(cli(&["status", "-p", &id])?["state"], "stopped");
    drop(busy);
    fs::write(&lock, b"foreign")?;
    assert!(cli(&["profile", "attach", path]).is_err());
    assert_eq!(fs::read(lock)?, b"foreign");
    Ok(())
}

fn compatibility_scenario(consumer: &[u8]) -> io::Result<()> {
    const PROVIDER: &str = "gatekit/first";
    const USER: &str = "gatekit/second";
    const OPERATION: &str = "gatekit/first/lamp.adjust";
    let fixture = Fixture::new()?;
    let home = &fixture.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let game = fixture.0.join("Game");
    for file in ["bin/bg3.exe", "bin/bg3_dx11.exe"] {
        fs::write(game.join(file), file)?;
    }
    let prototype = fixture.0.join("Prototype");
    profile::create(&game, &prototype)?;
    let root = fixture.0.join("Private");
    synthetic_profile(
        &root,
        &fs::read(prototype.join("shared-install.txt"))?,
        1,
        false,
    )?;
    let install = |args: &[&str]| {
        let mut command = vec!["-p", root.to_str().unwrap(), "packages"];
        command.extend_from_slice(args);
        fixture.cli(home, &command)
    };
    let package = |folder: &str,
                   id: &str,
                   version: &str,
                   extra: &str,
                   file: &str,
                   bytes: &[u8]|
     -> io::Result<String> {
        let path = fixture.0.join(folder);
        fs::create_dir(&path)?;
        fs::write(
            path.join("manifest.toml"),
            format!(
                r#"
id = "{id}"
title = "{folder}"
description = "Compatibility test"
author = "GateKit"
version = "{version}"
api = 2
side = "client"
{extra}
"#
            ),
        )?;
        fs::write(path.join(file), bytes)?;
        Ok(path.to_string_lossy().into_owned())
    };
    let lamp = |folder, version, generation| {
        package(
            folder,
            PROVIDER,
            version,
            &format!(
                "entry='lamp.dll'\n[[contracts.exports]]\noperation='{OPERATION}'\ngeneration={generation}"
            ),
            "lamp.dll",
            &contract_image::dll(),
        )
    };
    let first = lamp("First", "1.0.0", 1)?;
    let second = package(
        "Second",
        USER,
        "1.0.0",
        "entry='observer.dll'",
        "observer.dll",
        consumer,
    )?;
    let more = package(
        "Dependent",
        "demo/extension",
        "1.0.0",
        "[dependencies]\n'gatekit/second'='^1'\n[resources]\nrules='rules.txt'",
        "rules.txt",
        b"configuration",
    )?;
    let extra = package(
        "Optional",
        "demo/optional",
        "1.0.0",
        &format!(
            "entry='color.dll'\n[[contracts.imports]]\noperation='{OPERATION}'\ngeneration=1\noptional=true\nfeature='Color'"
        ),
        "color.dll",
        &contract_image::dll(),
    )?;
    let preview = install(&["install", &second, "--preview"])?;
    assert_eq!(preview["requires"][0]["status"], "missing_package");
    assert_eq!(preview["compatible"], false);
    assert!(!root.join("GateKitMods").try_exists()?);
    for path in [&first, &second, &more, &extra] {
        install(&["install", path])?;
    }
    let selected = root.join("GateKit/Player/packages.json");
    let initial = fs::read(&selected).ok();
    let blocked = install(&["enable", "--preview", "--", USER, "demo/extension"])?;
    assert_eq!(blocked["compatible"], false);
    assert_eq!(blocked["members"][0]["requires"][0]["status"], "disabled");
    assert_eq!(blocked["problems"].as_array().unwrap().len(), 2);
    let group = install(&[
        "enable",
        "--preview",
        "--",
        USER,
        PROVIDER,
        "demo/extension",
        USER,
    ])?;
    assert_eq!(group["compatible"], true);
    assert_eq!(group["runtime_enabled"], true);
    assert_eq!(group["members"].as_array().unwrap().len(), 3);
    assert_eq!(group["members"][0]["requires"][0]["status"], "available");
    assert_eq!(group["members"][1]["id"], PROVIDER);
    assert_eq!(group["restored"], json!([]));
    assert!(install(&["enable", PROVIDER, "demo/missing", "--preview"]).is_err());
    assert_eq!(fs::read(&selected).ok(), initial);
    let settings = install(&["settings", USER])?;
    assert_eq!(settings, json!({"id":USER, "available":false, "path":null}));
    assert!(install(&["settings", "demo/not-installed"]).is_err());
    assert!(install(&["settings", "../other"]).is_err());
    assert!(!root.join("GateKit/Player/Mods").try_exists()?);
    install(&["enable", USER, "demo/extension", "demo/optional"])?;
    assert_eq!(
        install(&["operations", OPERATION])?["links"][0]["status"],
        "disabled"
    );
    let before = fs::read(&selected)?;
    let restored = install(&["enable", PROVIDER, "--preview"])?;
    assert_eq!(restored["compatible"], true, "{restored}");
    assert_eq!(restored["restored"], json!(["demo/extension", USER]));
    assert_eq!(
        restored["optional_restored"][0]["import"]["feature"],
        "Color"
    );
    assert_eq!(restored["optional_restored"][0]["status"], "available");
    assert_eq!(fs::read(&selected)?, before);
    install(&["enable", PROVIDER])?;
    let reverse = install(&["dependents", PROVIDER])?;
    assert_eq!(reverse["required_by"].as_array().unwrap().len(), 2);
    assert_eq!(reverse["impact"]["inactive"][0]["consumer"], USER);
    assert_eq!(
        reverse["impact"]["inactive"][1]["consumer"],
        "demo/extension"
    );
    assert_eq!(
        reverse["impact"]["optional"][0]["consumer"],
        "demo/optional"
    );
    let saved = fs::read(&selected)?;
    let old = install(&["list"])?;
    for (source, reason, candidate) in [
        (&first, "requires a newer version", PROVIDER),
        (&second, "Package ID mismatch", USER),
    ] {
        let error = install(&["update", PROVIDER, "--from", source, "--preview"])
            .unwrap_err()
            .to_string();
        for expected in [
            reason,
            "Installed gatekit/first 1.0.0",
            &format!("Candidate {candidate} 1.0.0"),
        ] {
            assert!(error.contains(expected), "{error}");
        }
    }
    let new = lamp("V2", "2.0.0", 2)?;
    for (source, reason) in [(&new, "same version"), (&second, "Package ID mismatch")] {
        let error = install(&["redeploy", PROVIDER, "--from", source])
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason), "{error}");
    }
    let broken = lamp("Broken", "1.0.0", 2)?;
    let check = install(&["redeploy", PROVIDER, "--from", &broken, "--preview"])?;
    assert_eq!(check["compatible"], false);
    assert_eq!(
        check["inactive"],
        json!(["demo/extension", "gatekit/second"])
    );
    assert!(install(&["redeploy", PROVIDER, "--from", &broken]).is_err());
    let revision = lamp("Revision", "1.0.0", 1)?;
    let archive = fixture.0.join("Revision.gkm");
    let revised = gatekit_session::packages::pack(Path::new(&revision), &archive)?;
    let zip = archive.to_str().unwrap();
    let check = install(&["redeploy", PROVIDER, "--from", zip, "--preview"])?;
    assert_eq!(check["compatible"], true);
    assert_eq!(check["sha256"], revised.sha256);
    assert_eq!(install(&["list"])?, old);
    let redeployed = install(&["redeploy", PROVIDER, "--from", zip])?;
    assert_eq!(redeployed["sha256"], revised.sha256);
    assert_eq!(fs::read(&selected)?, saved);
    assert_eq!(install(&["dependents", PROVIDER])?, reverse);
    let rebuilt = install(&["list"])?;
    assert!(
        rebuilt["packages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["active"] == true)
    );
    assert_ne!(rebuilt, old);
    install(&["redeploy", PROVIDER, "--from", &first])?;
    assert_eq!(install(&["list"])?, old);
    let proposal = install(&["update", PROVIDER, "--from", &new, "--preview"])?;
    assert_eq!(proposal["compatible"], false);
    assert_eq!(
        proposal["inactive"],
        json!(["demo/extension", "gatekit/second"])
    );
    assert_eq!(proposal["optional"][0]["import"]["feature"], "Color");
    let edge = proposal["required_by"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["consumer"] == USER)
        .unwrap();
    assert_eq!(edge["version"], "1.0.0");
    assert_eq!(edge["status"], "incompatible_generation");
    assert_eq!(edge["import"]["operation"], OPERATION);
    assert_eq!(edge["import"]["generation"], 1);
    assert_eq!(edge["import"]["feature"], "Startup brightness");
    assert!(
        edge["import"]["source"]
            .as_str()
            .unwrap()
            .starts_with("second:")
    );
    assert_eq!(edge["provided"], json!([2]));
    assert!(install(&["update", PROVIDER, "--from", &new]).is_err());
    assert_eq!(fs::read(&selected)?, saved);
    assert_eq!(install(&["list"])?, old);
    let disabled = install(&["disable", PROVIDER])?;
    assert_eq!(disabled["impact"], reverse["impact"]);
    let active = |view: &Value, id: &str| {
        view["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()["active"]
            .as_bool()
            .unwrap()
    };
    let view = install(&["list"])?;
    assert!(active(&view, "demo/optional"));
    assert!(!active(&view, USER));
    assert!(!active(&view, "demo/extension"));
    install(&["enable", PROVIDER])?;
    assert_eq!(install(&["list"])?, old);
    install(&["remove", PROVIDER, "--confirm"])?;
    assert_eq!(
        install(&["operations", OPERATION])?["links"][0]["status"],
        "missing_package"
    );
    let missing = install(&["dependents", PROVIDER])?;
    assert_eq!(missing["required_by"].as_array().unwrap().len(), 2);
    assert_eq!(missing["impact"]["inactive"], json!([]));
    let restore = install(&["install", &first, "--preview"])?;
    assert_eq!(
        restore["restored"],
        json!(["demo/extension", "gatekit/second"])
    );
    install(&["install", &first])?;
    install(&["enable", PROVIDER])?;
    assert_eq!(install(&["list"])?, old);
    assert_eq!(
        fs::read(root.join("GateKitMods/Second/observer.dll"))?,
        consumer
    );
    let rows = old["packages"].as_array().unwrap();
    let expected = rows
        .iter()
        .map(|p| (&p["id"], &p["sha256"]))
        .collect::<Vec<_>>();
    assert!(old["build"].is_null());
    // A historical verified launch cannot confirm the current fixture images.
    let mut record = json!({
        "profile_id":"1-1","launch":"gatekit-run-old","session":"old-token","pid":123,
        "build":gatekit_session::BUILD,"renderer":"dx11","image":installation::stock_images()["bg3_dx11.exe"],
        "expected":expected,"approved":true,"achievements_status":"",
        "loaded":expected.iter().map(|e|e.0).collect::<Vec<_>>(),
        "sha256":expected.iter().map(|e|e.1).collect::<Vec<_>>(),"errors":[]
    });
    let history = |record: &Value| -> io::Result<Value> {
        fs::write(
            root.join("GateKit/Player/last-run.json"),
            serde_json::to_vec(record)?,
        )?;
        Ok(install(&["list"])?["last_activation"].take())
    };
    let previous = history(&record)?;
    assert_eq!(previous["same_selection"], false);
    assert_eq!(previous["active"], false);
    let settings_path = root.join("profile.toml");
    let defaults = fs::read_to_string(&settings_path)?;
    fs::write(&settings_path, defaults.replace("dx11", "vulkan"))?;
    assert_eq!(history(&record)?["same_selection"], false);
    fs::write(
        &settings_path,
        defaults.replace("vanilla = false", "vanilla = true"),
    )?;
    assert_eq!(history(&record)?["same_selection"], false);
    assert_eq!(
        install(&["enable", PROVIDER, "--preview"])?["runtime_enabled"],
        false
    );
    fs::write(&settings_path, defaults)?;
    install(&["disable", PROVIDER])?;
    assert_eq!(history(&record)?["same_selection"], false);
    install(&["enable", PROVIDER])?;
    record["approved"] = json!(false);
    record["diagnostic"] = json!("Provider failed");
    let rejected = history(&record)?;
    assert_eq!(rejected["same_selection"], false);
    assert_eq!(rejected["active"], false);
    assert_eq!(rejected["diagnostic"], "Provider failed");
    record["image"] = json!(installation::stock_images()["bg3.exe"]);
    assert_eq!(history(&record)?["same_selection"], false);
    record["profile_id"] = json!("1-2");
    assert!(history(&record)?.is_null());
    let owner = gatekit_game::appcontainer::Container::reopen(&root)?;
    owner.create_directory(&owner.base().join("GameView"), true)?;
    let view = owner.base().join("GameView/Workspace");
    fs::write(game.join("Data/Game.pak"), b"fixture")?;
    installation::create(&game, &view, true)?;
    // This fixture owns both copies. Keep its normal cleanup rule that every
    // remaining file must have exactly one name and no active readers.
    let media = view.join("Game/Data/Game.pak");
    let source = game.join("Data/Game.pak");
    if same_file::is_same_file(&source, &media)? {
        drop(fs::File::options().read(true).share_mode(0).open(&media)?);
        fs::remove_file(&media)?;
        fs::copy(&source, &media)?;
    }
    let preferences = view.join("GateKit/Player/Mods/gatekit/second");
    fs::create_dir_all(&preferences)?;
    fs::write(preferences.join("custom.dat"), b"keep")?;
    assert_eq!(
        install(&["settings", USER])?,
        json!({"id":USER, "available":true, "path":preferences})
    );
    assert_eq!(install(&["settings", PROVIDER])?["available"], false);
    assert_eq!(fs::read(preferences.join("custom.dat"))?, b"keep");
    drop(owner);
    let other = package(
        "Exclusive",
        "demo/exclusive",
        "1.0.0",
        "conflicts=['gatekit/first']\n[resources]\nrules='rules.txt'",
        "rules.txt",
        b"configuration",
    )?;
    install(&["install", &other])?;
    let before = install(&["list"])?;
    let conflict = install(&["enable", "--preview", "demo/exclusive", USER])?;
    assert_eq!(conflict["compatible"], false);
    assert_eq!(
        conflict["inactive"],
        json!(["demo/extension", PROVIDER, USER])
    );
    assert_eq!(conflict["optional"][0]["import"]["feature"], "Color");
    assert_eq!(install(&["list"])?, before);
    record["profile_id"] = json!("1-1");
    record["approved"] = json!(true);
    record["diagnostic"] = Value::Null;
    record["image"] = json!(installation::stock_images()["bg3_dx11.exe"]);
    assert_eq!(history(&record)?["same_selection"], false);
    let next = lamp("Minor", "1.1.0", 1)?;
    install(&["update", PROVIDER, "--from", &next])?;
    assert_eq!(history(&record)?["same_selection"], false);
    let foreign = root.join("GateKitMods/First/user.txt");
    fs::write(&foreign, b"preserve")?;
    assert!(install(&["redeploy", PROVIDER, "--from", &next]).is_err());
    assert_eq!(fs::read(foreign)?, b"preserve");
    // Even an incomplete second copy claims the ID. Preview and activation
    // must both refuse that ambiguity before changing the saved selection.
    let duplicate = root.join("GateKitMods/Partial");
    fs::create_dir(&duplicate)?;
    fs::copy(
        Path::new(&next).join("manifest.toml"),
        duplicate.join("manifest.toml"),
    )?;
    let saved = fs::read(&selected)?;
    for args in [
        &["enable", "--preview", PROVIDER][..],
        &["enable", PROVIDER],
    ] {
        let error = install(args).unwrap_err().to_string();
        assert!(error.contains("Duplicate package ID"), "{error}");
    }
    assert_eq!(fs::read(&selected)?, saved);
    Ok(())
}

#[test]
fn portable_package_compatibility_and_selection_recovery() -> io::Result<()> {
    compatibility_scenario(&contract_image::dll_with_contracts(
        b"GK1\trequired\tgatekit/first/lamp.adjust\t1\tStartup brightness\tsecond:12\n",
    ))
}

#[test]
#[ignore = "set GATEKIT_NATIVE_SAMPLES to a directory with the compiled SDK second.dll"]
fn portable_prebuilt_consumer_compatibility_without_sdk() -> io::Result<()> {
    let samples =
        PathBuf::from(env::var_os("GATEKIT_NATIVE_SAMPLES").expect("Set GATEKIT_NATIVE_SAMPLES"));
    compatibility_scenario(&fs::read(samples.join("second.dll"))?)
}

#[test]
#[ignore = "provisions 2,000 private filesystem layouts without launching the game"]
fn large_quick_catalog() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let home = &fixture.homes()[1];
    fs::copy(env!("CARGO_BIN_EXE_gatekit"), home.join("gatekit.exe"))?;
    let game = fixture.0.join("Game");
    for file in ["bin/bg3.exe", "bin/bg3_dx11.exe"] {
        fs::write(game.join(file), file)?;
    }
    // Only the manifest and private per-profile storage are needed. No game
    // deployment, Windows registrations, copied assets or shared writable data.
    let prototype = fixture.0.join("prototype");
    profile::create(&game, &prototype)?;
    let pin = fs::read(prototype.join("shared-install.txt"))?;
    let profiles = home.join("Profiles");
    fs::create_dir(&profiles)?;
    for index in 0..2_000 {
        let root = profiles.join(format!("Player {index:04}"));
        synthetic_profile(&root, &pin, index, true)?;
    }
    for _ in 0..3 {
        let start = std::time::Instant::now();
        let catalog = fixture.cli(home, &["profile", "list", "--quick"])?;
        eprintln!("2000 profiles · CLI and JSON read in {:?}", start.elapsed());
        assert_eq!(catalog["issues"], json!([]));
        let rows = catalog["profiles"].as_array().unwrap();
        assert_eq!(rows.len(), 2_000);
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row["id"], format!("{index:032x}"));
            assert!(row["session"].is_null());
            assert!(row.get("usage").is_none());
        }
    }
    Ok(())
}

/// The real binaries are copied once. PAK names suffice for profile creation
/// and deployment. This fixture is deliberately unsuitable for game launch.
fn stock_layout(game: &Path) -> io::Result<()> {
    let source = profile::resolve(
        &PathBuf::from(env::var_os("BG3_INSTALL").expect("BG3_INSTALL")).join("bin"),
    )?;
    for (name, hash) in installation::stock_images() {
        let input = profile::resolve(&source.join(&name))?;
        let copy = game.join("bin").join(&name);
        fs::copy(&input, &copy)?;
        assert_eq!(digest(&copy)?, hash, "Stock binary required: {name}");
        assert!(!same_file::is_same_file(input, copy)?);
    }
    for name in include_str!("../../session/fixtures/stock-data.txt").lines() {
        let path = game.join("Data").join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        if name == "Game.pak" {
            fs::write(path, empty_archive())?;
        } else {
            fs::write(path, name)?;
        }
    }
    Ok(())
}

fn manager_archive() -> io::Result<PathBuf> {
    let archive = profile::resolve(&target()?.join("dist/GateKit-Manager.zip"))?;
    let hash = digest(&archive)?;
    let checksums = fs::read_to_string(archive.with_file_name("GateKit-Bundles.sha256"))?;
    assert!(
        checksums
            .lines()
            .any(|s| s == format!("{hash}  GateKit-Manager.zip"))
    );
    eprintln!("GateKit-Manager.zip SHA-256 {hash}");
    Ok(archive)
}

#[test]
#[ignore = "requires packaged Manager, pinned Rust, Cargo and Wasm target"]
fn packaged_doctor_uses_the_bundled_toolchain() -> io::Result<()> {
    let test = Fixture::new()?;
    let home = &test.homes()[1];
    release::apply_bundle(home, Some(&manager_archive()?), true, |_| {})?;
    let game = test.0.join("Game");
    unknown_game(&game)?;
    test.cli(home, &["game", "set", game.to_str().unwrap()])?;
    let foreign = test.0.join("Чужой проект");
    fs::create_dir(&foreign)?;
    fs::write(
        foreign.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = 'stable'\n",
    )?;
    let doctor = |cwd: &Path, empty: bool| -> io::Result<Value> {
        let mut cmd = Command::new(home.join("gatekit.exe"));
        cmd.current_dir(cwd)
            .env_remove("GATEKIT_HOME")
            .args(["--json", "doctor"]);
        if empty {
            cmd.env("RUSTUP_HOME", test.0.join("empty-rustup"));
        }
        let result = cmd.output()?;
        assert!(result.status.success());
        let data: Value = serde_json::from_slice(&result.stdout)?;
        assert_eq!(data["game"]["source"], json!(game));
        assert_eq!(data["ready"], false);
        Ok(data["development"].clone())
    };
    let baseline = doctor(home, false)?;
    let pin: toml::Table = include_str!("../../../rust-toolchain.toml")
        .parse()
        .unwrap();
    assert_eq!(
        baseline["channel"],
        pin["toolchain"]["channel"].as_str().unwrap()
    );
    assert_eq!(doctor(&foreign, false)?, baseline);
    for key in ["rust", "cargo", "wasm_target", "wasm_ready"] {
        assert_eq!(baseline[key], true, "{baseline}");
    }
    let empty = doctor(&foreign, true)?;
    for key in [
        "ready",
        "native_ready",
        "wasm_ready",
        "rust",
        "cargo",
        "wasm_target",
    ] {
        assert_eq!(empty[key], false, "{empty}");
    }
    assert_eq!(baseline["channel"], empty["channel"]);
    eprintln!(
        "Pinned {} · native {} · Wasm {} · empty rustup detected",
        baseline["channel"], baseline["native_ready"], baseline["wasm_ready"]
    );
    Ok(())
}

#[test]
#[ignore = "requires BG3_INSTALL and packaged Manager"]
fn packaged_game_selection_rechecks_each_image() -> io::Result<()> {
    let test = Fixture::new()?;
    let home = &test.homes()[1];
    release::apply_bundle(home, Some(&manager_archive()?), true, |_| {})?;
    let game = test.0.join("Игра Ω");
    fs::create_dir_all(game.join("bin"))?;
    stock_layout(&game)?;
    let path = game.to_str().unwrap();
    let run = |args: &[&str]| test.cli(home, args);
    let select = || run(&["game", "set", path]);
    let info = || run(&["game", "info"]);
    let stock = select()?;
    assert_eq!(stock["build"], gatekit_session::BUILD);
    assert_eq!(stock["capabilities"]["isolated_launch"], true);
    assert!(stock.get("warning").is_none());
    assert!(run(&["game", "set", home.to_str().unwrap()]).is_err());
    assert_eq!(info()?, stock);
    let bin = game.join("bin");
    for (file, capability) in [
        ("SDL2.dll", "sdl_verified"),
        ("bg3.exe", "vulkan_verified"),
        ("bg3_dx11.exe", "dx11_verified"),
    ] {
        let image = bin.join(file);
        let saved = test.0.join(file);
        fs::rename(&image, &saved)?;
        assert!(select().is_err());
        fs::write(&image, b"truncated")?;
        assert!(info().is_err());
        fs::copy(home.join("gatekit.exe"), &image)?;
        let changed = info()?;
        assert_eq!(changed["source"], json!(game));
        assert_eq!(changed["store"], stock["store"]);
        assert_eq!(changed["mismatched_images"], json!([file]));
        assert_eq!(changed["unavailable_images"], json!([file]));
        assert_eq!(changed["capabilities"][capability], false);
        assert_eq!(changed["capabilities"]["isolated_launch"], true);
        assert_eq!(changed["capabilities"]["host"], false);
        assert_eq!(changed["capabilities"]["deployment"], false);
        assert_eq!(changed["build"].is_null(), file != "SDL2.dll");
        assert!(changed.get("warning").is_none());
        assert!(select()?["warning"].as_str().unwrap().contains(file));
        if file == "bg3.exe" {
            let created = run(&["profile", "create", "Проба", "--vanilla"])?;
            assert!(created["build"].is_null());
            let root = home.join("Profiles/Проба");
            let error = run(&["run", "-p", "Проба", "--continue"]).unwrap_err();
            assert!(error.to_string().contains("Direct save loading"), "{error}");
            assert!(error.to_string().contains("may crash"), "{error}");
            assert!(!root.join("AC/GameView/Workspace/Game").exists());
            fs::copy(home.join("GateKit Manager.exe"), &image)?;
            run(&["profile", "refresh", "Проба"])?;
            let summary = run(&["profile", "summary", "Проба"])?;
            assert_eq!(summary["installation"]["unavailable_images"], json!([file]));
        }
        fs::remove_file(&image)?;
        fs::rename(&saved, &image)?;
        assert_eq!(info()?, stock);
        eprintln!("{file} replacement detected, restored and reverified");
    }
    fs::remove_file(game.join("Data/Game.pak"))?;
    assert!(select().is_err());
    Ok(())
}

#[test]
#[ignore = "requires dist/GateKit-Manager.zip and GateKit-Bundles.sha256 under the Cargo target directory"]
fn packaged_manager_repairs_and_retires_its_update_without_game_files() -> io::Result<()> {
    let test = Fixture::new()?;
    fs::write(
        test.0.join("Game/bin/bg3.exe"),
        b"synthetic installation marker",
    )?;
    let archive = manager_archive()?;
    for home in test.homes() {
        release::apply_bundle(&home, Some(&archive), true, |_| {})?;
        test.check_home(&home)?;
        let media = home.join("Runtime/GateKitMedia.dll");
        let media_digest = digest(&media)?;
        fs::remove_file(&media)?;
        assert_eq!(release::bundle_info(&home, true)?["ready"], false);
        for path in ["Tools/keep", "Profiles/keep", "Settings/keep"] {
            let sentinel = home.join(path);
            fs::create_dir_all(sentinel.parent().unwrap())?;
            fs::write(sentinel, path)?;
        }
        let pending = test.cli(&home, &["update", "--from", archive.to_str().unwrap()])?;
        assert_eq!(pending["pending"], true);
        let worker: release::UpdateOwner = serde_json::from_value(pending["worker"].clone())?;
        worker.wait()?;
        let report: Value =
            serde_json::from_slice(&fs::read(home.join("Temp/update-result.json"))?)?;
        assert_eq!(report["worker"], pending["worker"]);
        let cleanup: release::UpdateOwner = serde_json::from_value(report["cleanup"].clone())?;
        cleanup.wait()?;
        assert_eq!(report["result"]["version"], pending["version"], "{report}");
        assert_eq!(report["result"]["changed"], 1);
        assert_eq!(test.cli(&home, &["settings"])?["last_update"], report);
        assert_eq!(fs::read_dir(home.join("Temp"))?.count(), 1);
        assert_eq!(digest(&media)?, media_digest);
        assert_eq!(release::bundle_info(&home, true)?["verified"], true);
        assert_eq!(
            release::apply_bundle(&home, None, true, |_| {})?["uninstalled"],
            true
        );
        for path in ["Tools/keep", "Profiles/keep", "Settings/keep"] {
            assert_eq!(fs::read_to_string(home.join(path))?, path);
        }
        assert!(!home.join("gatekit.exe").exists());
    }
    Ok(())
}

#[test]
#[ignore = "requires BG3_INSTALL and dist/GateKit-Manager.zip in the selected Cargo target directory"]
fn packaged_profiles_deploy_inside_game_and_separately() -> io::Result<()> {
    let test = Fixture::new()?;
    let game = test.0.join("Game");
    stock_layout(&game)?;
    let archive = manager_archive()?;
    let project = test.0.join("gatekit.toml");
    fs::write(&project, "profile='Probe'\n")?;
    let [inside, separate] = test.homes();
    let mut ids = Vec::new();
    for home in [&inside, &separate] {
        release::apply_bundle(home, Some(&archive), true, |_| {})?;
        assert_eq!(release::bundle_info(home, true)?["ready"], true);
        test.check_home(home)?;
        if home == &separate {
            test.cli(home, &["game", "set", game.to_str().unwrap()])?;
        }
        let info = test.cli(home, &["game", "info"])?;
        assert_eq!(info["source"], json!(game));
        assert_eq!(info["verification"], "stock-bin");
        assert_eq!(home.join("Settings/game.json").exists(), home == &separate);
        if home == &inside {
            // Only the manager's Profiles subtree is reserved inside the game.
            let forbidden = game.join("Data/Probe");
            let error = test
                .cli(home, &["profile", "create", forbidden.to_str().unwrap()])
                .unwrap_err();
            assert!(
                error.to_string().contains("overlaps the game installation"),
                "{error}"
            );
            assert!(!forbidden.try_exists()?);
        }
        let created = test.cli(home, &["profile", "create", "Probe", "--vanilla"])?;
        let root = home.join("Profiles/Probe");
        assert_eq!(created["root"], json!(root));
        assert_eq!(created["game"], json!(game));
        assert_eq!(created["vanilla"], true);
        assert!(root.join("profile.toml").is_file());
        assert!(root.join("GateKit/profile.ico").is_file());
        let id = created["id"].as_str().unwrap();
        let quick = test.cli(home, &["profile", "list", "--quick"])?;
        assert!(quick["profiles"][0].get("badges").is_none());
        assert_eq!(quick["profiles"][0]["id"], id);
        let summary = test.cli(home, &["profile", "summary", id])?;
        assert!(summary["badges"].is_array());
        assert!(summary.get("usage").is_none());
        assert_eq!(
            test.cli(home, &["saves", "latest", "-p", id])?["saves"],
            json!([])
        );
        gatekit_manager::check_profile(&root, id)?;
        assert!(gatekit_manager::check_profile(&root, "replacement").is_err());
        {
            let _writing = fs::File::options()
                .read(true)
                .share_mode(0)
                .open(root.join("profile.toml"))?;
            let blocked = test.cli(home, &["profile", "list", "--quick"])?;
            assert_eq!(blocked["unavailable"], json!([root]));
        }
        let resumed = test.cli(home, &["profile", "list", "--quick"])?;
        assert_eq!(resumed["profiles"], quick["profiles"]);
        let deployed = test.cli(home, &["--project", project.to_str().unwrap(), "deploy"])?;
        let view = profiles::view(&root)?;
        assert_eq!(deployed["view"], json!(view));
        assert!(view.starts_with(root.join("AC")) && view.ends_with("GameView/Workspace"));
        assert_eq!(profile::verify(&view)?, game);
        let media = installation::data(&view)?.join("Game.pak");
        assert_eq!(fs::metadata(&media)?.len(), 0);
        assert!(!same_file::is_same_file(media, game.join("Data/Game.pak"))?);
        let dll = view.join("Game/bin/SDL2.dll");
        assert!(!same_file::is_same_file(&dll, game.join("bin/SDL2.dll"))?);
        assert!(!view.join("Game/bin/GateKit.dll").exists());
        assert_eq!(test.cli(home, &["status", "-p", id])?["state"], "stopped");
        let list = test.cli(home, &["profile", "list"])?;
        assert_eq!(list["profiles"].as_array().unwrap().len(), 1);
        assert_eq!(list["profiles"][0]["id"], id);
        test.check_package_order(home, id)?;
        ids.push(id.to_owned());
        assert_eq!(release::bundle_info(home, true)?["ready"], true);
        eprintln!(
            "{}: build {} with {} fixture PAKs, independent profile and private media index",
            home.file_name().unwrap().to_string_lossy(),
            info["build"],
            info["archives"]
        );
    }
    assert_ne!(ids[0], ids[1]);
    assert_eq!(fs::read(game.join("Data/Game.pak"))?, empty_archive());
    assert!(fs::read_dir(test.0.join("cwd"))?.next().is_none());
    assert!(fs::read_dir(test.0.join("Temp"))?.next().is_none());
    Ok(())
}
