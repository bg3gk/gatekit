use super::startup_trace::CapturePolicy;
use std::os::windows::ffi::OsStringExt;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::{System::Com::CoTaskMemFree, UI::Shell::*};

const ACCOUNT_SYNC_ROOTS: [&str; 3] = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"];

fn omit_account_sync_roots(command: &mut Command) {
    for name in ACCOUNT_SYNC_ROOTS {
        command.env_remove(name);
    }
}

fn private_directory(root: &Path, relative: &str) -> io::Result<std::path::PathBuf> {
    let mut path = root.to_owned();
    for component in Path::new(relative).components() {
        path.push(component);
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        if !super::checked(&path)?.is_dir() {
            return Err(io::Error::other(
                "Profile directory is not a private directory",
            ));
        }
    }
    Ok(path)
}

fn environment(cmd: &mut Command, root: &Path) -> io::Result<()> {
    omit_account_sync_roots(cmd);
    super::cloud_guard::private_environment(cmd);
    for name in [
        "GATEKIT_HOME",
        "GATEKIT_PLAN",
        "GATEKIT_SESSION",
        "GATEKIT_PROFILE",
        "SDL_DYNAMIC_API",
    ] {
        cmd.env_remove(name);
    }
    let home = private_directory(root, "Home")?;
    let full = home
        .to_str()
        .ok_or_else(|| io::Error::other("Profile needs a local Unicode path"))?;
    let full = full.strip_prefix(r"\\?\").unwrap_or(full);
    if full.as_bytes().get(1..3) != Some(b":\\") || !full.as_bytes()[0].is_ascii_alphabetic() {
        return Err(io::Error::other("Profile requires a local drive path"));
    }
    cmd.env("HOMEDRIVE", &full[..2])
        .env("HOMEPATH", &full[2..])
        .env("HOME", full);
    let temp = private_directory(root, "Temp")?;
    for (key, path) in [
        ("USERPROFILE", home.clone()),
        (
            "LOCALAPPDATA",
            private_directory(root, "Home/AppData/Local")?,
        ),
        ("APPDATA", private_directory(root, "Home/AppData/Roaming")?),
        ("TEMP", temp.clone()),
        ("TMP", temp),
    ] {
        cmd.env(key, path);
    }
    private_directory(root, "Home/Documents")?;
    private_directory(root, "Home/AppData/LocalLow")?;
    Ok(())
}

// Trace tools run under the researcher's token. Refuse Player storage before
// taking a workspace lock, since recovery itself may change profile files.
pub(super) fn trace_root(path: &Path) -> io::Result<PathBuf> {
    let root = crate::profile::resolve(path)?;
    let invalid = || io::Error::other("Startup traces require a separate research workspace");
    if root.ends_with("GameView/Workspace") {
        return Err(invalid());
    }
    for name in ["AC", "Private"] {
        match fs::symlink_metadata(root.join(name)) {
            Ok(_) => return Err(invalid()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        for ancestor in root.ancestors().filter(|p| p.ends_with(name)) {
            if let Some(owner) = ancestor.parent()
                && owner.join("workspace.id").try_exists()?
            {
                return Err(invalid());
            }
        }
    }
    Ok(root)
}

fn verify_folder(root: &Path, relative: &str, actual: &Path) -> io::Result<()> {
    println!("{relative} resolves to {}", actual.display());
    let expected = crate::profile::resolve(&root.join(relative))?;
    if !expected.is_dir() || crate::profile::resolve(actual)? != expected {
        return Err(io::Error::other(format!(
            "{relative} resolves outside its expected research directory"
        )));
    }
    Ok(())
}

pub(super) fn verify_child(root: &Path) -> io::Result<()> {
    let mut failed = false;
    for name in ACCOUNT_SYNC_ROOTS {
        if env::var_os(name).is_some() {
            return Err(io::Error::other(format!(
                "Private child inherited {name} account root"
            )));
        }
    }
    for (id, relative) in [
        (FOLDERID_LocalAppData, "Home/AppData/Local"),
        (FOLDERID_RoamingAppData, "Home/AppData/Roaming"),
        (FOLDERID_LocalAppDataLow, "Home/AppData/LocalLow"),
        (FOLDERID_Documents, "Home/Documents"),
    ] {
        let mut raw = std::ptr::null_mut();
        // Query this process's token. On success the shell owns a NUL-terminated UTF-16 allocation.
        let value = unsafe {
            let result = SHGetKnownFolderPath(
                &id,
                KF_FLAG_DONT_VERIFY as u32,
                std::ptr::null_mut(),
                &mut raw,
            );
            if result < 0 || raw.is_null() {
                CoTaskMemFree(raw.cast());
                eprintln!("Unavailable: {relative} Known Folder lookup failed ({result:#x})");
                failed = true;
                continue;
            }
            let mut len = 0;
            while *raw.add(len) != 0 {
                len += 1;
            }
            let value = std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, len));
            CoTaskMemFree(raw.cast());
            value
        };
        if let Err(err) = verify_folder(root, relative, Path::new(&value)) {
            eprintln!("Cannot verify {relative}: {err}");
            failed = true;
        }
    }
    if let Err(err) = verify_folder(root, "Temp", &env::temp_dir()) {
        eprintln!("Cannot verify temporary files: {err}");
        failed = true;
    }
    if failed {
        return Err(io::Error::other("Profile path verification failed"));
    }
    Ok(())
}

fn preflight(root: &Path) -> io::Result<()> {
    super::cloud_guard::check(root)?;
    let mut cmd = Command::new(env::current_exe()?);
    environment(&mut cmd, root)?;
    if !cmd.arg("__trace-folders").arg(root).status()?.success() {
        return Err(io::Error::other("Startup trace folder verification failed"));
    }
    // User-seeded mutable data must not alias the player's files or a peer profile.
    for directory in [root.join("Home"), root.join("Temp"), root.join("GateKit")] {
        crate::validate_tree(&directory, true)?;
    }
    let bin = root.join("Game/bin");
    if bin.try_exists()? {
        crate::validate_tree(&bin, true)?;
    }
    Ok(())
}

pub fn launch_inactive_trace(
    root: &Path,
    renderer: &std::ffi::OsStr,
    tools: &Path,
    mode: CapturePolicy,
) -> io::Result<()> {
    let tools = std::path::absolute(tools)?;
    super::profile::verify(root)?;
    if renderer != "dx11" && renderer != "vulkan" {
        return Err(io::Error::other("Choose dx11 or vulkan"));
    }

    // Reject an already active profile before creating worker logs. The worker
    // acquires and holds the authoritative lock before any renderer may start.
    let preparation_lock = super::profile::lock(root)?;
    // Retain the directory handles until after the worker exits. Only its
    // authoritative admission lock permits classifying an earlier session.
    let _records = super::session_record::Records::open(root)?;
    let mut desk = super::inactive::Desktop::create()?;
    desk.diagnostic_stdio = true;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let report = root
        .join("Sessions")
        .join(format!("worker-{nonce}-{}", desk.name()));
    let mut cmd = Command::new(env::current_exe()?);
    cmd.current_dir(root)
        .arg("private-desktop-trace-worker")
        .arg(desk.name())
        .arg(root)
        .arg(renderer)
        .arg(tools);
    if let Some(flag) = mode.flag() {
        cmd.arg(flag);
    }
    omit_account_sync_roots(&mut cmd);
    drop(preparation_lock);
    let mut worker = super::inactive::Renderer::spawn(&mut cmd, Some(&desk), &report)?;
    println!(
        "Worker PID {} on {} in {}",
        worker.id(),
        desk.full_name(),
        root.display()
    );
    let status = worker.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Private worker exited {status}, see {}",
            report.with_extension("stderr").display()
        )))
    }
}

pub(super) fn launch_trace(
    root: &Path,
    renderer: &str,
    options: &[std::ffi::OsString],
    desktop: Option<&super::inactive::Desktop>,
    tools: &Path,
    mode: CapturePolicy,
) -> io::Result<()> {
    let executable = match renderer {
        "dx11" => "bg3_dx11.exe",
        "vulkan" => "bg3.exe",
        _ => return Err(io::Error::other("Choose dx11 or vulkan")),
    };
    // --save requires the managed player's startup plan.
    if matches!(options, [.., flag, _] if flag == "--save") {
        return Err(io::Error::other(
            "Use --load-save SLOT for a native startup trace",
        ));
    }
    let source = crate::profile::verify(root)?;
    let _lease = crate::profile::lock(root)?;
    let (args, _) = game_arguments(root, options)?;
    if !crate::binaries::Binaries::from_profile(root)?.is_empty() {
        return Err(io::Error::other(
            "Trace launches require an unmodified private bin",
        ));
    }
    preflight(root)?;
    crate::project::sync_resources(root, &[], None)?;
    let pins = super::game_view::protect(root)?;
    let game = super::game_view::prepare(&source, root)?;
    let bin = game.join("bin");
    let mut cmd = Command::new(bin.join(executable));
    environment(&mut cmd, root)?;
    super::process_job::bind_launcher(root, &pins)?;
    cmd.args(&args).current_dir(&bin);
    let records = super::session_record::Records::open(root)?;
    records.report_interrupted()?;
    let build = super::digest(&bin.join(executable))?;
    // Staging can take time. Check again just before process creation.
    super::cloud_guard::check(root)?;
    let _players = crate::launch::players::prepare(root)?;
    super::startup_trace::run(root, &cmd, renderer, &build, desktop, tools, mode)
}

pub(crate) fn game_arguments(
    root: &Path,
    options: &[std::ffi::OsString],
) -> io::Result<(Vec<std::ffi::OsString>, Option<&'static str>)> {
    player_arguments(&root.join(crate::project::PLAYER), options)
}

pub(crate) fn player_arguments(
    player: &Path,
    options: &[std::ffi::OsString],
) -> io::Result<(Vec<std::ffi::OsString>, Option<&'static str>)> {
    let mut args = vec![std::ffi::OsString::from("--skip-launcher")];
    // Both qualified images contain this startup flag. Actual mode requires
    // a separate observation from the game after launch.
    let (options, requested_layout) = match options {
        [flag, mode, rest @ ..] if flag == "--initial-layout" && mode == "gamepad" => {
            (rest, Some("gamepad"))
        }
        [flag, ..] if flag == "--initial-layout" => {
            return Err(io::Error::other("Expected --initial-layout gamepad"));
        }
        _ => (options, None),
    };
    if requested_layout.is_some() {
        args.push("-startInControllerMode".into());
    }
    match options {
        [mode] if mode == "--continue" => args.push("-continueGame".into()),
        [mode, spec] if mode == "--level" => {
            let level = spec
                .to_str()
                .ok_or_else(|| io::Error::other("Expected Unicode MODULE:LEVEL"))?;
            let valid = |name: &str| {
                !name.starts_with('-')
                    && name.chars().any(char::is_alphanumeric)
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
            };
            if !level
                .split_once(':')
                .is_some_and(|(module, level)| valid(module) && valid(level))
            {
                return Err(io::Error::other(
                    "Expected MODULE:LEVEL, for example GustavX:Basic_Level_A",
                ));
            }
            args.extend(["-testLoadLevel".into(), spec.clone()]);
        }
        [mode, slot] if mode == "--save" || mode == "--load-save" => {
            crate::project::component(
                slot.to_str()
                    .ok_or_else(|| io::Error::other("Expected Unicode save slot"))?,
            )?;
            if Path::new(slot).file_name() != Some(slot.as_os_str()) {
                return Err(io::Error::other(
                    "Specify a save directory name from this profile",
                ));
            }
            let save = player
                .join("PlayerProfiles/Public/Savegames/Story")
                .join(slot);
            if !super::checked(&save)?.is_dir() || !contains_save_file(&save)? {
                return Err(io::Error::other("No save file in that profile slot"));
            }
            if mode == "--load-save" {
                // Preserve the low-level native command for trace reproduction.
                args.extend(["-loadSaveGame".into(), slot.clone()]);
            }
        }
        [] => {}
        _ => {
            return Err(io::Error::other(
                "Expected optional --initial-layout gamepad followed by --continue, --level MODULE:LEVEL or --save SLOT",
            ));
        }
    }
    Ok((args, requested_layout))
}

pub(crate) fn contains_save_file(slot: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(slot)? {
        let entry = entry?;
        if entry
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lsv"))
            && entry.file_type()?.is_file()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod argument_tests {
    use super::*;
    #[test]
    #[ignore = "Inspect the environment supplied by the parent profile fixture"]
    fn account_root_child() {
        for name in ACCOUNT_SYNC_ROOTS {
            assert!(env::var_os(name).is_none(), "{name}");
        }
    }

    #[test]
    fn profile_environment_removes_account_roots_only_for_its_child() -> io::Result<()> {
        let ambient = ACCOUNT_SYNC_ROOTS.map(env::var_os);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .canonicalize()?
            .join(format!("private-sync-test-{stamp}"));
        fs::create_dir(&root)?;
        let mut child = Command::new(env::current_exe()?);
        child.args([
            "--exact",
            "portable::argument_tests::account_root_child",
            "--ignored",
        ]);
        for name in ACCOUNT_SYNC_ROOTS {
            child.env(name, r"C:\fixture\account-root");
        }
        environment(&mut child, &root)?;
        assert!(child.status()?.success());
        assert_eq!(ambient, ACCOUNT_SYNC_ROOTS.map(env::var_os));
        fs::remove_dir_all(root)
    }
    #[test]
    fn trace_rejects_a_locallow_mismatch_and_player_workspaces() -> io::Result<()> {
        let parent =
            crate::profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
        let root = parent.join(format!("trace-folders-{}", crate::profile::unique()?));
        fs::create_dir(&root)?;
        let relative = "Home/AppData/LocalLow";
        let local = private_directory(&root, relative)?;
        let peer = private_directory(&root, "Peer")?;
        assert_eq!(trace_root(&root)?, root);
        verify_folder(&root, relative, &local)?;
        assert!(verify_folder(&root, relative, &peer).is_err());
        let view = private_directory(&root, "AC/id/GameView/Workspace")?;
        fs::write(root.join("workspace.id"), "fixture")?;
        assert!(trace_root(&root).is_err());
        assert!(trace_root(&view).is_err());
        assert!(trace_root(view.parent().unwrap()).is_err());
        for command in ["run-manual-trace", "run-inactive-trace"] {
            for path in [&root, &view] {
                let mut args = vec![command.into(), path.as_os_str().to_owned()];
                if command == "run-inactive-trace" {
                    args.push("dx11".into());
                }
                args.push("tools".into());
                let error = crate::internal(&args).unwrap_err();
                assert!(error.to_string().contains("separate research workspace"));
                assert!(!path.join("Sessions").try_exists()?);
            }
        }
        assert_eq!(crate::profile::resolve(&root)?, root);
        crate::validate_tree(&root, true)?;
        fs::remove_dir_all(root)
    }
    #[test]
    fn save_slot_requires_a_regular_lsv_file() -> io::Result<()> {
        let slot = env::temp_dir().join(format!("gatekit-save-slot-{}", std::process::id()));
        fs::create_dir(&slot)?;
        let directory = slot.join("preview.lsv");
        let save = slot.join("QuickSave.LSV");
        fs::create_dir(&directory)?;
        assert!(!contains_save_file(&slot)?);
        fs::File::create_new(&save)?;
        assert!(contains_save_file(&slot)?);
        fs::remove_file(save)?;
        fs::remove_dir(directory)?;
        fs::remove_dir(slot)
    }

    #[test]
    fn normal_save_launch_uses_a_validated_slot_and_continuation() -> io::Result<()> {
        let root = env::temp_dir().join(format!("gatekit-args-{}", crate::profile::unique()?));
        let slot = "Astarion Ω-26281260100__QuickSave 0";
        let dir = root
            .join(crate::project::PLAYER)
            .join("PlayerProfiles/Public/Savegames/Story")
            .join(slot);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("QuickSave.lsv"), b"inert")?;
        let (args, _) = game_arguments(&root, &["--save".into(), slot.into()])?;
        assert_eq!(args, ["--skip-launcher"]);
        let (trace, _) = game_arguments(&root, &["--load-save".into(), slot.into()])?;
        assert_eq!(trace, ["--skip-launcher", "-loadSaveGame", slot]);
        let error = launch_trace(
            &root,
            "dx11",
            &["--save".into(), slot.into()],
            None,
            &root,
            CapturePolicy::Manual,
        )
        .unwrap_err();
        assert!(error.to_string().contains("--load-save SLOT"));
        for bad in ["../Public", "missing", "..", "ALIAS:stream"] {
            assert!(game_arguments(&root, &["--save".into(), bad.into()]).is_err());
        }
        for bad in ["A", ":A", "A:B:C", "A:..", "A:../B", "-bad:A", "A:"] {
            assert!(game_arguments(&root, &["--level".into(), bad.into()]).is_err());
        }
        fs::remove_dir_all(root)
    }

    #[test]
    fn initial_gamepad_layout_is_explicit_and_composes_with_level_selection() {
        let root = Path::new(".");
        let (ordinary, layout) = game_arguments(root, &[]).unwrap();
        assert_eq!(ordinary, ["--skip-launcher"]);
        assert_eq!(layout, None);
        let selected = game_arguments(
            root,
            &[
                "--initial-layout".into(),
                "gamepad".into(),
                "--level".into(),
                "GustavX:Basic_Level_A".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            selected.0,
            [
                "--skip-launcher",
                "-startInControllerMode",
                "-testLoadLevel",
                "GustavX:Basic_Level_A"
            ]
        );
        assert_eq!(selected.1, Some("gamepad"));
        for bad in [
            "--initial-layout",
            "--initial-layout auto",
            "--probe-controller-start",
            "--initial-layout gamepad --initial-layout gamepad",
            "--continue --initial-layout gamepad",
            "--initial-layout gamepad extra",
        ] {
            let options: Vec<_> = bad
                .split_ascii_whitespace()
                .map(std::ffi::OsString::from)
                .collect();
            assert!(game_arguments(root, &options).is_err(), "{bad}");
        }
    }
}
