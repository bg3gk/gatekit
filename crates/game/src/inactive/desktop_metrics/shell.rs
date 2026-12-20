//! Probe real non-client button messages and secondary launches on a verified
//! non-input desktop. Each window has a fresh, empty portable home.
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
#[ignore = "requires GateKit Manager built with the current shell"]
fn native_window_and_single_instance() -> io::Result<()> {
    let exe = PathBuf::from(env::var_os("GATEKIT_TEST_MANAGER").expect("Set GATEKIT_TEST_MANAGER"))
        .canonicalize()?;
    let private = Desktop::create()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join("target")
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
