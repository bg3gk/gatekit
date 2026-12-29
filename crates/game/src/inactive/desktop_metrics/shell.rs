//! Probe real non-client button messages and secondary launches on a verified
//! non-input desktop. Use a separate portable home for each test.
use super::*;
use std::{fs, path::Path};

struct Manager<'a> {
    desktop: &'a Desktop,
    child: Renderer,
    hwnd: usize,
}

fn launch(exe: &Path, home: &Path, desktop: &Desktop) -> io::Result<Renderer> {
    let mut command = Command::new(exe);
    command
        .current_dir(home)
        .env("GATEKIT_HOME", home)
        .env_remove("GATEKIT_PREVIEW");
    Renderer::spawn(&mut command, Some(desktop), home)
}

fn exited(child: &mut Renderer) -> io::Result<()> {
    let status = unsafe { WaitForSingleObject(child.as_raw_handle(), 20_000) };
    assert_eq!(status, WAIT_OBJECT_0, "Manager {} did not exit", child.id());
    assert!(child.wait()?.success());
    Ok(())
}

impl<'a> Manager<'a> {
    fn open(exe: &Path, home: &Path, desktop: &'a Desktop) -> io::Result<Self> {
        let child = launch(exe, home, desktop)?;
        let hwnd = responsive_window(desktop, child.id(), Instant::now())?;
        Ok(Self {
            desktop,
            child,
            hwnd,
        })
    }

    fn inspect<T: Send>(&self, check: impl FnOnce(HWND) -> io::Result<T> + Send) -> io::Result<T> {
        let raw = self.hwnd;
        let pid = self.child.id();
        self.desktop.on_thread(move || {
            let hwnd = raw as HWND;
            let mut owner = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut owner);
            }
            if pid != owner {
                return Err(io::Error::other("Manager window disappeared"));
            }
            check(hwnd)
        })
    }

    fn press(&self, button: u32) -> io::Result<()> {
        self.inspect(move |hwnd| {
            for message in [WM_NCLBUTTONDOWN, WM_NCLBUTTONUP] {
                if unsafe { PostMessageW(hwnd, message, button as usize, 0) } == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        })
    }

    fn wait_state(&self, minimized: bool, maximized: bool) -> io::Result<()> {
        self.inspect(move |hwnd| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                if unsafe { IsIconic(hwnd) != 0 } == minimized
                    && unsafe { IsZoomed(hwnd) != 0 } == maximized
                {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(io::Error::other(format!(
                "Expected minimized={minimized}, maximized={maximized}"
            )))
        })
    }

    fn close(mut self) -> io::Result<()> {
        self.press(HTCLOSE)?;
        exited(&mut self.child)
    }
}

impl Drop for Manager<'_> {
    fn drop(&mut self) {
        if self.child.try_wait().is_ok_and(|state| state.is_none()) {
            let _ = self.inspect(|hwnd| {
                unsafe {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                Ok(())
            });
        }
    }
}

#[test]
#[ignore = "requires a disposable Manager installation with a running profile"]
fn reopen_manager_during_game() -> io::Result<()> {
    let home = PathBuf::from(env::var_os("GATEKIT_TEST_LIVE_HOME").expect("Set disposable home"))
        .canonicalize()?;
    let profile = env::var_os("GATEKIT_TEST_LIVE_PROFILE").expect("Set running profile");
    let status = || -> io::Result<_> {
        let output = Command::new(home.join("gatekit.exe"))
            .env("GATEKIT_HOME", &home)
            .args(["status", "--json", "-p"])
            .arg(&profile)
            .output()?;
        assert!(output.status.success(), "{:?}", output.stderr);
        let row: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let pid = row["pid"].as_u64().unwrap();
        let session = row["session"].as_str().unwrap().to_owned();
        let window = row["window"].as_u64().unwrap();
        assert!(pid != 0 && window != 0 && !session.is_empty());
        Ok((pid, session, window, row["hidden"].as_bool().unwrap()))
    };
    let baseline = status()?;
    let private = Desktop::create()?;
    for _ in 0..2 {
        let manager = Manager::open(&home.join("GateKit Manager.exe"), &home, &private)?;
        println!("Manager {} with game {baseline:?}", manager.child.id());
        assert_eq!(status()?, baseline);
        manager.inspect(|hwnd| {
            if unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })?;
        let mut manager = manager;
        exited(&mut manager.child)?;
        assert_eq!(status()?, baseline);
    }
    Ok(())
}

#[test]
#[ignore = "requires GateKit Manager built with the current shell"]
fn native_window_and_single_instance() -> io::Result<()> {
    let exe = PathBuf::from(env::var_os("GATEKIT_TEST_MANAGER").expect("Set GATEKIT_TEST_MANAGER"))
        .canonicalize()?;
    let private = Desktop::create()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
        .join(private.name());
    fs::create_dir(&root)?;
    let a = root.join("First");
    let b = root.join("Second");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    fs::create_dir(b.join("Settings"))?;
    fs::write(
        b.join("Settings/desktop.json"),
        br#"{"appearance":{"scale":125,"mode":"light","accent":3368652}}"#,
    )?;
    let first = Manager::open(&exe, &a, &private)?;
    first.press(HTMAXBUTTON)?;
    first.wait_state(false, true)?;
    first.press(HTMAXBUTTON)?;
    first.wait_state(false, false)?;
    first.press(HTMINBUTTON)?;
    first.wait_state(true, false)?;
    println!(
        "Manager {} maximized, restored and minimized on a non-input desktop",
        first.child.id()
    );
    let mut others = (0..4)
        .map(|_| launch(&exe, &a, &private))
        .collect::<io::Result<Vec<_>>>()?;
    for child in &mut others {
        exited(child)?;
    }
    first.wait_state(false, false)?;
    let second = Manager::open(&exe, &b, &private)?;
    assert_ne!(first.hwnd, second.hwnd);
    println!(
        "Four launches restored the first window. A second home opened independently as PID {}",
        second.child.id()
    );
    first.close()?;
    second.close()?;
    for (home, accent, scale) in [(a, 0xa78bfa, 100), (b, 3368652, 125)] {
        let file = home.join("Settings/desktop.json");
        let data: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
        assert_eq!(data["shortcuts_offered"], true);
        assert_eq!(data["appearance"]["accent"], accent);
        assert_eq!(data["appearance"]["scale"], scale);
        assert_eq!(data["last_profile"], "");
        crate::validate_writable_file(&file)?;
        fs::remove_file(file)?;
        let lock = home.join("Settings/sidebar.lock");
        if lock.try_exists()? {
            crate::validate_writable_file(&lock)?;
            assert_eq!(fs::metadata(&lock)?.len(), 0);
            fs::remove_file(lock)?;
        }
        fs::remove_dir(home.join("Settings"))?;
        if home.join("Profiles").try_exists()? {
            fs::remove_dir(home.join("Profiles"))?;
        }
        fs::remove_dir(home)?;
    }
    fs::remove_dir(root)?;
    println!(
        "Both native close buttons retained the theme and saved first-launch state in their own home."
    );
    private.verify()
}

#[test]
#[ignore = "requires an extracted Manager and adjacent CLI"]
fn installed_manager_reopens_with_an_unknown_game() -> io::Result<()> {
    let exe = PathBuf::from(env::var_os("GATEKIT_TEST_MANAGER").unwrap()).canonicalize()?;
    let cli = exe.with_file_name("gatekit.exe");
    let private = Desktop::create()?;
    let root = env::current_exe()?.with_file_name(private.name());
    fs::create_dir(&root)?;
    let home = root.join("Менеджер Ω");
    let game = root.join("Игра Ω");
    fs::create_dir(&home)?;
    fs::create_dir_all(game.join("bin"))?;
    fs::create_dir(game.join("Data"))?;
    for name in ["bg3.exe", "bg3_dx11.exe", "SDL2.dll"] {
        fs::write(game.join("bin").join(name), crate::packages::tests::dll())?;
    }
    fs::write(
        game.join("Data/Game.pak"),
        crate::content::tests::pack(&[("test", b"local")]),
    )?;
    let command = |args: &[&str]| -> io::Result<serde_json::Value> {
        let result = Command::new(&cli)
            .current_dir(&root)
            .env("GATEKIT_HOME", &home)
            .args(["--json", "game"])
            .args(args)
            .output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        Ok(serde_json::from_slice(&result.stdout)?)
    };
    let first = command(&["set", game.to_str().unwrap()])?;
    assert!(first["warning"].is_string());
    Manager::open(&exe, &home, &private)?.close()?;
    fs::copy(&cli, game.join("bin/bg3.exe"))?;
    Manager::open(&exe, &home, &private)?.close()?;
    let reopened = command(&["info"])?;
    assert_eq!(first["source"], reopened["source"]);
    assert_eq!(reopened["verification"], "unknown");
    assert_ne!(first["bin"]["bg3.exe"], reopened["bin"]["bg3.exe"]);
    assert!(reopened.get("warning").is_none());
    assert!(home.join("Settings/desktop.json").is_file());
    private.verify()?;
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}
