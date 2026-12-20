//! Normally only the launch worker posts WM_CLOSE. If it has exited, verify
//! the surviving renderer against the same job, build, receipt and desktop.
use super::*;
use crate::{Target, process_job, profile_shot::pin};
use std::io::Read;
use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};

pub(crate) fn controller((pid, created): (u32, u64)) -> io::Result<Option<OwnedHandle>> {
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    // The lease holder retains a handle to a dead worker until the last
    // renderer exits. OpenProcess can still succeed for that worker.
    match unsafe { WaitForSingleObject(raw, 0) } {
        WAIT_OBJECT_0 => Ok(None),
        WAIT_TIMEOUT => Ok((creation_time(raw)? == created).then_some(handle)),
        _ => Err(io::Error::last_os_error()),
    }
}

fn direct(root: &Path, id: &str, pid: u32, process: &OwnedHandle, record: &str) -> io::Result<()> {
    if !process_job::member(root, process)? {
        return Err(fail("Renderer is not a member of the selected profile job"));
    }
    let path = root.join("Sessions").join(id);
    let receipt = pin(&path.with_extension("game"), false)?;
    let start = pin(&path.with_extension("start"), false)?;
    let mut original = String::new();
    (&start).take(16385).read_to_string(&mut original)?;
    let mut current = String::new();
    (&receipt).take(16385).read_to_string(&mut current)?;
    if current != record
        || !original
            .strip_suffix("record_complete=true\n")
            .is_some_and(|prefix| {
                record
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with("game_pid="))
            })
        || path.with_extension("exit").try_exists()?
    {
        return Err(fail("Session changed during close recovery"));
    }
    let target = Target::open(pid, root)?;
    let mut child = inactive::Renderer::Private {
        pid,
        process: process.try_clone()?,
    };
    let mut close = || close_check(&mut child);
    match target.capture_desktop(id)? {
        Some(name) => crate::inactive_capture::inspect(&name, close),
        None => close(),
    }
}

fn wait(handles: &[HANDLE], deadline: Instant) -> io::Result<usize> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    // All handles refer to pinned processes. The renderer is first so that
    // a simultaneous exit never results in another close request.
    match unsafe {
        WaitForMultipleObjects(
            handles.len() as u32,
            handles.as_ptr(),
            0,
            remaining.as_millis() as u32,
        )
    } {
        WAIT_TIMEOUT => Err(fail(
            "The game is still closing. Check its window for a prompt before retrying.",
        )),
        value if value < WAIT_OBJECT_0 + handles.len() as u32 => Ok(value as usize),
        _ => Err(io::Error::last_os_error()),
    }
}

fn released(
    root: &Path,
    owner: Option<&OwnedHandle>,
    keeper: Option<&OwnedHandle>,
) -> io::Result<File> {
    let deadline = Instant::now() + Duration::from_secs(30);
    if keeper.is_some() {
        process_job::recheck(root)?;
    }
    for process in [owner, keeper].into_iter().flatten() {
        let raw = process.as_raw_handle();
        // A local observer can also run inside the calling executable.
        if unsafe { GetProcessId(raw) } == std::process::id() {
            continue;
        }
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u32;
        match unsafe { WaitForSingleObject(raw, ms) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => {
                return Err(fail("The renderer exited but its session is still closing"));
            }
            _ => return Err(io::Error::last_os_error()),
        }
    }
    // Process exit alone does not authorize recovery. A surviving writer
    // or a new launch can still own the selected profile.
    if process_job::occupied(root)? {
        return Err(fail("The renderer exited but the profile is still in use"));
    }
    crate::appcontainer::recover_lease(root)?;
    profile::lock(root)
}

pub(super) fn request(root: &Path) -> io::Result<Value> {
    observe(root, |_| Ok(()))
}

pub(super) fn observe(
    root: &Path,
    requested: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<Value> {
    let root = &profile::resolve(root)?;
    let _route = crate::player::hold_route(&root.join("Sessions"))?;
    let live = active(root)?.ok_or_else(|| fail("No active session for this profile"))?;
    let id = &live.id;
    let pid = live.pid;
    let identity = live
        .launcher
        .ok_or_else(|| fail("Missing launch worker identity"))?;
    let owner = controller(identity)?;
    let keeper = live.keeper.map(controller).transpose()?.flatten();
    let path = root.join("Sessions").join(id);
    let stop = path.with_extension("stop");
    let game = live.process.as_raw_handle();
    // The renderer can take tens of seconds to release a loaded world.
    let deadline = Instant::now() + Duration::from_secs(60);
    let lost = if let Some(owner) = &owner {
        match File::create_new(&stop) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        requested(&stop)?;
        wait(&[game, owner.as_raw_handle()], deadline)? == 1
    } else {
        true
    };
    if lost && unsafe { WaitForSingleObject(game, 0) } == WAIT_TIMEOUT {
        // An acknowledged request may already have opened a save prompt.
        if (owner.is_none() || stop.try_exists()?)
            && let Err(error) = direct(root, id, pid, &live.process, &live.record)
            && unsafe { WaitForSingleObject(game, 0) } != WAIT_OBJECT_0
        {
            return Err(error);
        }
        wait(&[game], deadline)?;
    }
    let mut child = inactive::Renderer::Private {
        pid,
        process: live.process,
    };
    let status = child.wait()?;
    // The worker can only finish its report and release private files after BG3 exits.
    let _lease = released(root, owner.as_ref(), keeper.as_ref())?;
    let exit = path.with_extension("exit");
    if !exit.try_exists()? {
        if let Some(owner) = owner
            && unsafe { WaitForSingleObject(owner.as_raw_handle(), 0) } != WAIT_OBJECT_0
        {
            return Err(fail("The launch worker has not published its exit record"));
        }
        Records::open(root)?.recover_exit(id, &live.record, &child, status)?;
    }
    crate::session_record::verify_exit(&exit, &live.record, status)?;
    Ok(json!({"state":"stopped","session":id,"pid":pid}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    #[test]
    #[ignore = "Inert renderer on a disposable private desktop"]
    fn window() -> io::Result<()> {
        let event = env::var("GATEKIT_TEST_READY").map_err(io::Error::other)?;
        let name = event.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let ready = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if ready.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ready = unsafe { OwnedHandle::from_raw_handle(ready) };
        let desktop = env::var("GATEKIT_TEST_DESKTOP").map_err(io::Error::other)?;
        crate::session_window::sdl::on_current_desktop(&desktop, |class| {
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class.lpszClassName,
                    windows_sys::core::w!("Baldur test window"),
                    WS_VISIBLE | WS_POPUP,
                    0,
                    0,
                    32,
                    32,
                    null_mut(),
                    null_mut(),
                    class.hInstance,
                    null(),
                )
            };
            if hwnd.is_null() || unsafe { SetEvent(ready.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if unsafe { PeekMessageW(&mut MSG::default(), hwnd, WM_CLOSE, WM_CLOSE, PM_REMOVE) }
                    != 0
                {
                    unsafe { DestroyWindow(hwnd) };
                    return Ok(());
                }
                let timeout = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u32;
                if timeout == 0
                    || unsafe { MsgWaitForMultipleObjects(0, null(), 0, timeout, QS_POSTMESSAGE) }
                        != WAIT_OBJECT_0
                {
                    return Err(fail("Fixture did not receive WM_CLOSE"));
                }
            }
        })
    }

    #[test]
    #[ignore = "Launch the test harness once and release its controller"]
    fn controller_fixture() -> io::Result<()> {
        let root = PathBuf::from(env::var_os("GATEKIT_TEST_ROOT").unwrap());
        let exe = root.join("Game/bin/bg3_dx11.exe");
        assert_eq!(crate::digest(&exe)?, crate::digest(&env::current_exe()?)?);
        let _lock = profile::lock(&root)?;
        let mut desktop = inactive::Desktop::create()?;
        desktop.diagnostic_stdio = true;
        let event = format!("Local\\GateKit.TestReady.{}", profile::unique()?);
        let name = event.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let ready = unsafe { CreateEventW(null(), 1, 0, name.as_ptr()) };
        if ready.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ready = unsafe { OwnedHandle::from_raw_handle(ready) };
        process_job::bind_launcher(&root, &[])?;
        let mut run = crate::session_record::PlayerRun::start(
            &root,
            &exe,
            None,
            Some(&desktop),
            None,
            &Default::default(),
        )?;
        let mut command = Command::new(&exe);
        command
            .current_dir(exe.parent().unwrap())
            .env("GATEKIT_TEST_READY", &event)
            .env("GATEKIT_TEST_DESKTOP", desktop.name())
            .args(["--ignored", "--exact", "launch::shutdown::tests::window"]);
        let child = run.spawned(inactive::Renderer::spawn(
            &mut command,
            Some(&desktop),
            &root.join("fixture"),
        ))?;
        let index = wait(
            &[ready.as_raw_handle(), child.as_raw_handle()],
            Instant::now() + Duration::from_secs(10),
        )?;
        assert_eq!(index, 0, "Window fixture exited before readiness");
        // Return without running a monitor or writing an exit record.
        Ok(())
    }

    #[test]
    fn stop_recovers_the_pinned_renderer_after_controller_loss() -> io::Result<()> {
        let parent = profile::resolve(env::current_exe()?.parent().unwrap())?;
        let nonce = profile::unique()?;
        let root = parent.join(format!("gatekit-recovery-{nonce}"));
        let source = root.join("Source");
        let view = root.join("View");
        fs::create_dir(&root)?;
        fs::create_dir_all(source.join("bin"))?;
        fs::create_dir(source.join("Data"))?;
        fs::write(source.join("Data/Game.pak"), b"fixture")?;
        fs::write(source.join("bin/bg3.exe"), b"fixture")?;
        fs::copy(env::current_exe()?, source.join("bin/bg3_dx11.exe"))?;
        crate::installation::create(&source, &view, true)?;
        let launcher = Command::new(env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "launch::shutdown::tests::controller_fixture",
                "--nocapture",
            ])
            .env("GATEKIT_TEST_ROOT", &view)
            .status()?;
        assert!(launcher.success());
        let live = active(&view)?.unwrap();
        let keeper = live.keeper.expect("missing lease keeper identity");
        let handle = controller(keeper)?.expect("lease keeper exited before renderer");
        assert!(controller((keeper.0, keeper.1 + 1))?.is_none());
        assert!(process_job::member(&view, &live.process)?);
        fs::write(source.join("workspace.id"), profile::unique()?)?;
        assert!(!process_job::member(&source, &live.process)?);
        let id = live.id.as_str();
        let session = view.join("Sessions").join(id);
        let start = session.with_extension("start");
        let original = fs::read(&start)?;
        fs::write(&start, b"record_complete=true\n")?;
        assert!(super::super::stop(&view).is_err());
        fs::write(&start, original)?;
        assert!(!session.with_extension("exit").exists());
        let stopped = super::super::stop(&view)?;
        assert_eq!(
            unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) },
            WAIT_OBJECT_0
        );
        assert!(!process_job::occupied(&view)?);
        assert_eq!(stopped["state"], "stopped");
        assert_eq!(stopped["pid"], live.info["pid"]);
        assert_eq!(stopped["session"], id);
        drop(live);
        let exit = fs::read_to_string(session.with_extension("exit"))?;
        assert!(exit.contains("recovered=true\n") && exit.contains("exit_code=0\n"));
        assert!(!session.with_extension("stop").exists());
        assert_eq!(status(&view)?["state"], "stopped");
        assert_eq!(profile::resolve(&root)?, root);
        crate::validate_tree(&root, false)?;
        fs::remove_dir_all(root)
    }
}
