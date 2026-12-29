//! Launch notifications are hints to recheck a specific worker or file.
use super::*;
use std::{
    os::windows::ffi::OsStrExt,
    ptr::null,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
    Storage::FileSystem::*,
};

/// One cancellation request covers the entire operation, including work
/// performed before the launch worker is started.
#[derive(Default)]
pub struct Cancellation {
    cancelled: AtomicBool,
    wake: Mutex<Option<Arc<OwnedHandle>>>,
}

impl Cancellation {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(wake) = self.wake.lock().unwrap().as_ref() {
            // The mutex protects the event during concurrent registration.
            unsafe { SetEvent(wake.as_raw_handle()) };
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(super) fn listen(&self) -> io::Result<Arc<OwnedHandle>> {
        let mut slot = self.wake.lock().unwrap();
        if let Some(wake) = slot.as_ref() {
            return Ok(wake.clone());
        }
        // Passive catalog reads never need a kernel event. A launch acquires
        // a manual-reset event before it could miss concurrent cancellation.
        let raw = unsafe { CreateEventW(null(), 1, self.is_cancelled().into(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let wake = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw) });
        *slot = Some(wake.clone());
        Ok(wake)
    }
}

pub(crate) struct Directory(HANDLE);

impl Directory {
    pub(crate) fn watch(path: &Path, writes: bool) -> io::Result<Self> {
        let name = path
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        let mut filter = FILE_NOTIFY_CHANGE_FILE_NAME;
        if writes {
            filter |= FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        }
        let raw = unsafe { FindFirstChangeNotificationW(name.as_ptr(), 0, filter) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }

    pub(super) fn handle(&self) -> HANDLE {
        self.0
    }

    /// Rearm before inspecting files so an update concurrent with the read
    /// remains signalled for the next wait.
    pub(super) fn changed(&self) -> io::Result<bool> {
        match unsafe { WaitForSingleObject(self.0, 0) } {
            WAIT_TIMEOUT => Ok(false),
            WAIT_OBJECT_0 if unsafe { FindNextChangeNotification(self.0) } != 0 => Ok(true),
            _ => Err(io::Error::last_os_error()),
        }
    }

    #[cfg(test)]
    pub(super) fn until_removed(&self, path: &Path) -> io::Result<()> {
        // A pending DeleteFile can deny a new open before the final handle
        // closes. Only a directory without the name confirms consumption.
        self.until(|| {
            for entry in fs::read_dir(path.parent().unwrap())? {
                if entry?.file_name() == path.file_name().unwrap() {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }

    #[cfg(test)]
    pub(crate) fn until(&self, ready: impl Fn() -> io::Result<bool>) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            self.changed()?;
            if ready()? {
                return Ok(());
            }
            let ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            if ms == 0 || unsafe { WaitForSingleObject(self.handle(), ms) } != WAIT_OBJECT_0 {
                return Err(fail("Fixture did not acknowledge the command"));
            }
        }
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

impl Request {
    pub(super) fn verify(
        &self,
        view: &Path,
        owner: (u32, u64),
        result: &Session,
    ) -> io::Result<()> {
        let live = active(view)?.ok_or_else(|| fail("Game exited during startup"))?;
        if live.launcher != Some(owner)
            || live.id != result.session
            || live.pid != result.pid
            || live.info["network"] != result.network
            || live.info["renderer"] != result.renderer
            || result.renderer != self.opts.backend()
            || result.startup_path != self.opts.startup_path()
            || live.info["hidden"] != self.opts.inactive
            || result.hidden != (self.opts.inactive || self.opts.hidden)
            || live.info["state"] != result.state
            || result.state != if self.opts.menu() { "menu" } else { "running" }
            || !self.opts.menu() && result.level.as_deref().is_none_or(str::is_empty)
            || self.opts.save.is_some() && self.opts.save != result.save
            || self.opts.continue_game && result.save.as_deref().is_none_or(str::is_empty)
            || self.opts.level.as_deref().is_some_and(|level| {
                level.split_once(':').map(|(_, name)| name) != result.level.as_deref()
            })
        {
            return Err(fail("Launch reply does not match the active game session"));
        }
        Ok(())
    }

    pub(super) fn launch(
        &self,
        root: &Path,
        command: &mut Command,
        cancel: &Cancellation,
    ) -> io::Result<Session> {
        let report = self.report(root);
        let cancellation = cancel.listen()?;
        if cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Launch cancelled",
            ));
        }
        let (reply, sender) = reply::Inbox::new(&self.ticket, &cancellation)?;
        command.arg(serde_json::to_string(&sender.route())?);
        let mut host = inactive::Renderer::host(command, &report, sender.handles())?;
        drop(sender);
        self.wait_reply(root, &mut host, reply)
    }

    fn wait_reply(
        &self,
        root: &Path,
        host: &mut inactive::Renderer,
        reply: reply::Inbox,
    ) -> io::Result<Session> {
        let report = self.report(root);
        let owner = (host.id(), creation_time(host.as_raw_handle())?);
        let handles = [host.as_raw_handle(), reply.event()];
        // Includes preparation time before the game-specific readiness clock starts.
        let ms = ((self.opts.timeout + 120) * 1000) as u32;
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) } {
            WAIT_TIMEOUT => {
                return Err(fail(
                    "Launcher has not reported readiness. Check status before retrying.",
                ));
            }
            v if v < WAIT_OBJECT_0 + 2 => {}
            _ => return Err(io::Error::last_os_error()),
        }
        let exit = host.try_wait()?;
        match reply.receive(&self.ticket, owner)? {
            Some(Reply::Error { error }) => Err(fail(&error)),
            Some(Reply::Ready(_)) if exit.is_some() => Err(fail("Game exited during startup")),
            Some(Reply::Ready(mut session)) => {
                self.verify(&crate::profiles::view(root)?, owner, &session)?;
                // Authenticate the worker's original launch request first.
                // A second controller may have changed visibility during loading.
                if !self.opts.inactive {
                    let current = crate::session_window::status(session.pid, false);
                    if !current["window"].is_null() || current["hidden"] == true {
                        session.hidden = current["hidden"] == true;
                    }
                }
                if host.try_wait()?.is_some() {
                    return Err(fail("Launcher exited during startup"));
                }
                Ok(*session)
            }
            None => match exit {
                Some(code) => Err(fail(&format!(
                    "Launcher exited {code}. See {}",
                    report.with_extension("log").display()
                ))),
                None => Err(fail("Missing launch reply")),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_stops_wait_for_consumption_before_reusing_the_command() -> io::Result<()> {
        let parent = profile::resolve(env::current_exe()?.parent().unwrap())?;
        let root = parent.join(format!("gatekit-command-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let stop = root.join("session.stop");
        let changes = Directory::watch(&root, false)?;
        thread::scope(|scope| -> io::Result<()> {
            let worker = scope.spawn(|| -> io::Result<()> {
                let commands = Directory::watch(&root, false)?;
                for _ in 0..256 {
                    commands.until(|| stop.try_exists()).expect("pending");
                    fs::remove_file(&stop).expect("consume");
                }
                Ok(())
            });
            for _ in 0..256 {
                File::create_new(&stop).expect("post");
                changes.until_removed(&stop).expect("confirm");
            }
            worker.join().unwrap()
        })?;
        drop(changes);
        fs::remove_dir(root)
    }

    #[test]
    #[ignore = "Inert launcher process for worker notification tests"]
    fn worker() -> io::Result<()> {
        let root = env::current_dir()?;
        let request: Request = serde_json::from_str(&env::var("GK_TEST_REQUEST").unwrap())?;
        let route = serde_json::from_str(&env::var("GK_TEST_ROUTE").unwrap())?;
        let sender = reply::Sender::inherited(&request.ticket, route)?;
        for handle in sender.handles() {
            let mut flags = 0;
            assert_ne!(
                unsafe {
                    windows_sys::Win32::Foundation::GetHandleInformation(
                        handle.as_raw_handle(),
                        &mut flags,
                    )
                },
                0
            );
            assert_eq!(
                flags & windows_sys::Win32::Foundation::HANDLE_FLAG_INHERIT,
                0
            );
        }
        assert_eq!(unsafe { SetEvent(sender.cancel_event()) }, 0);
        request.channel.replace(Some(sender));
        let _records = Records::open(&root)?;
        match env::var("GK_TEST_OUTCOME").unwrap().as_str() {
            "cancel" => {
                let sessions = root.join("Sessions");
                File::create_new(sessions.join("waiting"))?;
                assert_eq!(
                    unsafe { WaitForSingleObject(request.cancel_event().unwrap(), 8000) },
                    WAIT_OBJECT_0
                );
                let error = request.check_cancelled().unwrap_err();
                request.reply(Reply::Error {
                    error: error.to_string(),
                })
            }
            "interrupted" => std::process::exit(91),
            "error" => request.reply(Reply::Error {
                error: "fixture failure".into(),
            }),
            _ => unreachable!(),
        }
    }

    #[test]
    fn worker_exit_error_and_cancellation_wake_the_waiter() -> io::Result<()> {
        for outcome in ["cancel", "interrupted", "error"] {
            let root = env::temp_dir().join(format!("gatekit-launch-{}", profile::unique()?));
            let sessions = root.join("Sessions");
            fs::create_dir_all(&sessions)?;
            {
                let _records = Records::open(&root)?;
                let request = Request::local(&Options::default())?;
                let cancel = Cancellation::default();
                let event = cancel.listen()?;
                let (reply, sender) = reply::Inbox::new(&request.ticket, &event)?;
                let mut command = Command::new(env::current_exe()?);
                command
                    .current_dir(&root)
                    .args(["--ignored", "--exact", "launch::signals::tests::worker"])
                    .env("GK_TEST_REQUEST", serde_json::to_string(&request)?)
                    .env("GK_TEST_OUTCOME", outcome)
                    .env("GK_TEST_ROUTE", serde_json::to_string(&sender.route())?);
                let report = request.report(&root);
                let mut host = inactive::Renderer::host(&command, &report, sender.handles())?;
                drop(sender);
                let error = thread::scope(|scope| {
                    if outcome == "cancel" {
                        scope.spawn(|| {
                            Directory::watch(&sessions, false)
                                .unwrap()
                                .until(|| sessions.join("waiting").try_exists())
                                .unwrap();
                            cancel.cancel();
                        });
                    }
                    request.wait_reply(&root, &mut host, reply).unwrap_err()
                });
                let status = host.wait()?;
                match outcome {
                    "cancel" => assert_eq!(error.to_string(), "Launch cancelled"),
                    "interrupted" => {
                        assert_eq!(status.code(), Some(91));
                        assert!(error.to_string().contains("Launcher exited"), "{error}");
                    }
                    _ => assert_eq!(error.to_string(), "fixture failure"),
                }
                assert_eq!(status.success(), outcome != "interrupted");
            }
            crate::validate_tree(&root, true)?;
            fs::remove_dir_all(&root)?;
        }
        Ok(())
    }

    #[test]
    fn cancellation_before_registration_prevents_worker_creation() -> io::Result<()> {
        let cancel = Cancellation::default();
        cancel.cancel();
        let event = cancel.listen()?;
        assert_eq!(
            unsafe { WaitForSingleObject(event.as_raw_handle(), 0) },
            WAIT_OBJECT_0
        );
        let root = env::temp_dir().join(format!("gatekit-before-{}", profile::unique()?));
        fs::create_dir_all(root.join("Sessions"))?;
        let request = Request::local(&Options::default())?;
        let error = request
            .launch(&root, &mut Command::new("missing"), &cancel)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        fs::remove_dir_all(&root)
    }
}
