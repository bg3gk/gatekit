//! The observer samples in a separate process. Its launcher retains two
//! complete frames, so a partial read cannot replace the last good image.
use super::*;
use gatekit_session::capture::PREVIEW_PERIOD as PERIOD;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    os::windows::{
        io::{AsHandle, AsRawHandle},
        process::CommandExt,
    },
    process::{Child, Command, Stdio},
    sync::Mutex,
};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
    System::Threading::CREATE_NO_WINDOW,
};

const WIDTH: u32 = 960;
const HEIGHT: u32 = 540;

#[derive(Clone)]
struct Identity {
    session: String,
    pid: u32,
}

impl Identity {
    fn new(session: &str, pid: u32) -> Self {
        Self {
            session: session.into(),
            pid,
        }
    }

    fn digest(&self, header: &[u8; 16], metadata: &[u8], data: &[u8]) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"gatekit-preview-2")
            .chain_update(self.session.as_bytes())
            .chain_update(self.pid.to_le_bytes())
            .chain_update(header)
            .chain_update(metadata)
            .chain_update(data)
            .finalize()
            .into()
    }

    // The complete header, bounded diagnostics and payload are covered by
    // a digest bound to the launcher's own session and process identity.
    fn send(
        &self,
        out: &mut impl Write,
        time: u64,
        result: io::Result<RgbImage>,
        color: &Value,
    ) -> io::Result<()> {
        let (w, h, data) = match result {
            Ok(image) => (image.width(), image.height(), image.into_raw()),
            Err(err) => {
                let mut bytes = err.to_string().into_bytes();
                bytes.truncate(4096);
                (0, bytes.len() as u32, bytes)
            }
        };
        let metadata = serde_json::to_vec(color)?;
        if metadata.len() > 8192 {
            return Err(io::Error::other("Oversized preview metadata"));
        }
        let mut header = [0u8; 16];
        header[..8].copy_from_slice(&time.to_le_bytes());
        header[8..10].copy_from_slice(&(w as u16).to_le_bytes());
        header[10..12].copy_from_slice(&(h as u16).to_le_bytes());
        header[12..].copy_from_slice(&(metadata.len() as u32).to_le_bytes());
        let digest = self.digest(&header, &metadata, &data);
        out.write_all(&header)?;
        out.write_all(&metadata)?;
        out.write_all(&data)?;
        out.write_all(&digest)?;
        out.flush()
    }

    fn receive(
        &self,
        mut input: impl Read,
        latest: &Mutex<Preview>,
        mut ready: Option<&Path>,
    ) -> io::Result<()> {
        loop {
            let mut header = [0u8; 16];
            input.read_exact(&mut header)?;
            let time = u64::from_le_bytes(header[..8].try_into().unwrap());
            let w = u32::from(u16::from_le_bytes(header[8..10].try_into().unwrap()));
            let h = u32::from(u16::from_le_bytes(header[10..12].try_into().unwrap()));
            let length = u32::from_le_bytes(header[12..].try_into().unwrap()) as usize;
            let size = if w == 0 && h <= 4096 {
                h as usize
            } else if (1..=WIDTH).contains(&w) && (1..=HEIGHT).contains(&h) {
                (w * h * 3) as usize
            } else {
                return Err(io::Error::other("Invalid observer frame size"));
            };
            if length > 8192 || size + length + 48 > 2 * 1024 * 1024 {
                return Err(io::Error::other("Preview exceeds its CPU slot"));
            }
            let mut metadata = vec![0; length];
            let mut pixels = vec![0; size];
            let mut digest = [0; 32];
            input.read_exact(&mut metadata)?;
            input.read_exact(&mut pixels)?;
            input.read_exact(&mut digest)?;
            if digest != self.digest(&header, &metadata, &pixels) {
                return Err(io::Error::other(
                    "Foreign session or damaged observer frame",
                ));
            }
            if w == 0 {
                let mut preview = latest.lock().unwrap();
                if !preview.frozen {
                    preview.error = Some(String::from_utf8_lossy(&pixels).into_owned());
                }
                continue;
            }
            let color: Value = serde_json::from_slice(&metadata)?;
            if color["session"] != self.session {
                return Err(io::Error::other("Preview session mismatch"));
            }
            let image = RgbImage::from_raw(w, h, pixels)
                .ok_or_else(|| io::Error::other("Invalid preview layout"))?;
            let sample = color["sample_qpc_100ns"]
                .as_u64()
                .filter(|&t| t != 0)
                .ok_or_else(|| io::Error::other("Missing preview clock"))?;
            if color.get("source_qpc_100ns").is_some_and(|v| *v != sample) {
                return Err(io::Error::other("Inconsistent preview source clock"));
            }
            let frame = Complete {
                time,
                image: Arc::new(image),
                color,
                sample,
                ready: transport::timing::stamp(),
            };
            if frame.ready < sample {
                return Err(io::Error::other("Invalid preview completion time"));
            }
            let mut preview = latest.lock().unwrap();
            if preview.frozen {
                continue;
            }
            preview.previous = preview.frame.replace(frame);
            preview.identity = Some(self.clone());
            preview.error = None;
            drop(preview);
            if let Some(marker) = ready.take()
                && let Err(e) = File::create_new(marker)
            {
                eprintln!("Cannot publish preview readiness: {e}");
            }
        }
    }
}

#[derive(Clone)]
struct Complete {
    time: u64,
    image: Arc<RgbImage>,
    color: Value,
    sample: u64,
    ready: u64,
}

#[derive(Default, Clone)]
pub(crate) struct Preview {
    previous: Option<Complete>,
    frame: Option<Complete>,
    identity: Option<Identity>,
    frozen: bool,
    pub(crate) error: Option<String>,
}

/// Private child command. The worker retains frames and owns the renderer.
pub fn observe(root: &Path, session: &str, pid: u32) -> io::Result<()> {
    let stdout = io::stdout();
    // The handle is borrowed from stdout and valid throughout this check.
    if unsafe { GetFileType(stdout.as_raw_handle()) } != FILE_TYPE_PIPE {
        return Err(io::Error::other("Observer requires a launcher pipe"));
    }
    let mut out = File::from(stdout.as_handle().try_clone_to_owned()?);
    let window = match Window::open(root, session, pid) {
        Ok(w) => w,
        Err(e) => {
            return Identity::new(session, pid).send(&mut out, now_ms(), Err(e), &Value::Null);
        }
    };
    stream(window, session, out)
}

fn stream(window: Window, session: &str, mut out: impl Write) -> io::Result<()> {
    let options = Options {
        width: Some(WIDTH),
        height: Some(HEIGHT),
        ..Options::default()
    };
    let identity = Identity::new(session, window.target.pid());
    let service = Service::start(window, session)?;
    let mut commands = None;
    let mut disabled = false;
    while service.window.target.is_alive() {
        let start = Instant::now();
        if disabled || !service.controls.get().is_some_and(Controls::preview_paused) {
            match service.sample(&options, true) {
                Ok(frame) => identity.send(
                    &mut out,
                    frame.captured_unix_ms,
                    Ok(Arc::unwrap_or_clone(frame.image)),
                    &frame.color,
                )?,
                Err(e) => identity.send(&mut out, now_ms(), Err(e), &Value::Null)?,
            }
        }
        if !disabled && let Some(controls) = service.controls.get() {
            let queue = commands
                .get_or_insert_with(|| transport::commands::ObserverQueue::new(controls.clone()));
            let session = Session(service.clone());
            if queue
                .serve(start + PERIOD, |request, selection, event| {
                    session.submit_observed(request.into(), selection, event)
                })
                .is_ok()
            {
                continue;
            }
            // An unavailable control path must not stop incident previews.
            commands = None;
            disabled = true;
        }
        thread::sleep(PERIOD.saturating_sub(start.elapsed()));
    }
    Ok(())
}

pub struct Observer {
    child: Child,
    reader: Option<thread::JoinHandle<()>>,
    latest: Arc<Mutex<Preview>>,
}

impl Observer {
    pub fn start(root: &Path, session: &str, pid: u32) -> io::Result<Self> {
        if !session.starts_with("gatekit-run-")
            || session.len() > 96
            || !session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(io::Error::other("Invalid observer session"));
        }
        let root = drive_path(root)?;
        let child = Command::new(std::env::current_exe()?)
            .arg("__observe")
            .arg(&root)
            .arg(session)
            .arg(pid.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let latest = Arc::new(Mutex::new(Preview::default()));
        let mut observer = Self {
            child,
            reader: None,
            latest: latest.clone(),
        };
        let pipe = observer.child.stdout.take().unwrap();
        let marker = root.join("Sessions").join(session).with_extension("frame");
        let identity = Identity::new(session, pid);
        observer.reader = Some(thread::Builder::new().name("preview-reader".into()).spawn(
            move || {
                if let Err(e) = identity.receive(pipe, &latest, Some(&marker))
                    && e.kind() != io::ErrorKind::UnexpectedEof
                {
                    latest.lock().unwrap().error = Some(e.to_string());
                }
            },
        )?);
        Ok(observer)
    }

    fn stop(&mut self) {
        // This handle is the observer we created. No PID-based termination.
        if let Ok(Some(status)) = self.child.try_wait() {
            if !status.success() {
                self.latest.lock().unwrap().error =
                    Some(format!("Preview observer exited with {status}"));
            }
        } else {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }

    pub(crate) fn snapshot(&self) -> Preview {
        self.latest.lock().unwrap().clone()
    }

    pub(crate) fn freeze(&self) {
        self.latest.lock().unwrap().frozen = true;
    }

    pub(crate) fn finish(mut self) -> Preview {
        self.stop();
        std::mem::take(&mut *self.latest.lock().unwrap())
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Preview {
    pub(crate) fn save(
        &self,
        folder: &Path,
        report: &mut Value,
        incident: Option<u64>,
    ) -> io::Result<()> {
        let now = transport::timing::stamp();
        let incident = incident.filter(|&t| t > 0 && t <= now);
        report["reported_unix_ms"] = json!(now_ms());
        report["reported_qpc_100ns"] = json!(now);
        report["incident_qpc_100ns"] = json!(incident);
        report["report_delay_ms"] = json!(incident.map(|t| (now - t) / 10_000));
        report["last_error"] = json!(self.error);
        report["image"] = Value::Null;
        let Some(last) = &self.frame else {
            report["reason"] = json!("before-first-frame");
            return Ok(());
        };
        let identity = self
            .identity
            .as_ref()
            .ok_or_else(|| io::Error::other("Missing preview identity"))?;
        if report["session"] != identity.session || report["pid"] != identity.pid {
            return Err(io::Error::other("Preview and incident identities differ"));
        }
        let Some(at) = incident else {
            report["reason"] = json!("missing-incident-clock");
            return Ok(());
        };
        // The filter can run between acquisition and the launcher's
        // digest check. Equal readings cannot establish a prior frame.
        let sample = if last.ready < at {
            report["preview_slot"] = json!("latest");
            report["previous_unix_ms"] = json!(self.previous.as_ref().map(|p| p.time));
            last
        } else if let Some(prior) = self.previous.as_ref().filter(|p| p.ready < at) {
            report["preview_slot"] = json!("previous");
            prior
        } else {
            report["reason"] = json!("no-complete-preview-before-incident");
            return Ok(());
        };
        let data = Format::Jpeg.encode(&sample.image, Some(82))?;
        save(&folder.join("last-frame.jpg"), &data)?;
        report["image"] = json!("last-frame.jpg");
        report["image_bytes"] = json!(data.len());
        report["image_sha256"] = json!(format!("{:x}", Sha256::digest(&data)));
        report["capture"] = sample.color.clone();
        report["captured_unix_ms"] = json!(sample.time);
        report["sample_clock"] = json!(if sample.color.get("source_qpc_100ns").is_some() {
            "source"
        } else {
            "readback_estimate"
        });
        report["preview_ready_qpc_100ns"] = json!(sample.ready);
        report["age_ms"] = json!((at - sample.sample) / 10_000);
        report["width"] = json!(sample.image.width());
        report["height"] = json!(sample.image.height());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Only a child on the fixture's verified private desktop"]
    fn inert_window_exit() -> io::Result<()> {
        use std::ptr::null_mut;
        use windows_sys::Win32::{
            Foundation::HWND,
            Graphics::Gdi::{PatBlt, WHITENESS},
            UI::WindowsAndMessaging::*,
        };

        // An inactive desktop may have no compositor. Give PrintWindow a
        // real client painting path on the fixture's own SDL window.
        unsafe extern "system" fn paint(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
            if matches!(msg, WM_PRINT | WM_PRINTCLIENT | WM_ERASEBKGND) {
                return unsafe { PatBlt(w as _, 0, 0, 160, 90, WHITENESS) } as isize;
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }

        let desk = std::env::var("GATEKIT_WINDOW_FIXTURE").map_err(io::Error::other)?;
        let _private = crate::inactive::Desktop::from_current_worker(&desk)?;
        let _pixels = crate::session_window::Pixels::enter();
        crate::session_window::sdl::on_current_desktop(&desk, |class| {
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    class.lpszClassName,
                    windows_sys::core::w!("Baldur capture fixture"),
                    WS_POPUP | WS_VISIBLE,
                    0,
                    0,
                    160,
                    90,
                    null_mut(),
                    null_mut(),
                    class.hInstance,
                    null_mut(),
                )
            };
            if hwnd.is_null()
                || unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, paint as *const () as isize) }
                    == 0
            {
                return Err(io::Error::last_os_error());
            }

            // Only the reader's first verified frame may trigger exit 23.
            // The bounded directory watch also ends the child on failure,
            // independently of the window's message pump.
            let root = std::env::current_dir()?;
            thread::Builder::new().spawn(move || {
                let marker = root.join("fixture.frame");
                let ready = crate::launch::TestDirectory::watch(&root, false)
                    .and_then(|dir| dir.until(|| marker.try_exists()));
                std::process::exit(if ready.is_ok() { 23 } else { 24 });
            })?;
            let mut msg = MSG::default();
            while unsafe { GetMessageW(&mut msg, hwnd, 0, 0) } > 0 {
                unsafe { DispatchMessageW(&msg) };
            }
            Err(io::Error::other("Fixture window stopped before readiness"))
        })
    }

    #[test]
    fn private_window_abnormal_exit_keeps_image_after_process_death() -> io::Result<()> {
        use crate::inactive::{Desktop, Renderer};
        super::super::tests::fixture(|root| {
            let desk = Desktop::create()?;
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.current_dir(root)
                .env("GATEKIT_WINDOW_FIXTURE", desk.name())
                .args([
                    "--ignored",
                    "--exact",
                    "capture::observer::tests::inert_window_exit",
                ]);
            let mut child = Renderer::spawn(&mut cmd, Some(&desk), &root.join("fixture"))?;
            let Renderer::Private { pid, process } = &child else {
                unreachable!()
            };
            let window = Window {
                target: crate::profile_shot::tests::inert_window(*pid, process)?,
                desktop: Some(desk.name().to_owned()),
                root: root.to_owned(),
            };
            let (read, write) = io::pipe()?;
            let latest = Arc::new(Mutex::new(Preview::default()));
            let target = latest.clone();
            let marker = root.join("fixture.frame");
            let ready = marker.clone();
            let identity = Identity::new("gatekit-run-18500-1", *pid);
            let reader = thread::spawn(move || identity.receive(read, &target, Some(&ready)));
            let observer = thread::spawn(move || stream(window, "gatekit-run-18500-1", write));
            let exit = child.wait()?;
            observer.join().unwrap()?;
            assert_eq!(
                reader.join().unwrap().unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
            desk.verify()?;
            let preview = latest.lock().unwrap();
            assert!(
                preview.frame.is_some(),
                "No fixture frame: {:?}",
                preview.error
            );
            assert!(
                marker.exists(),
                "Missing readiness marker: {:?}",
                preview.error
            );
            assert_eq!(exit.code(), Some(23));
            let id = "gatekit-run-18500-1";
            fs::create_dir(root.join("Incidents"))?;
            let mut evidence = crate::incidents::Evidence::default();
            evidence.observed_exit();
            evidence.preview = preview.clone();
            let record = format!("session={id}\ngame_pid={}\nexit_code=23\n", child.id());
            evidence.publish(root, id, &record, evidence.outcome(exit))?;
            let metadata = crate::incidents::read(root, id)?;
            assert_eq!(metadata["kind"], "abnormal_exit");
            assert_eq!(
                image::image_dimensions(metadata["image"].as_str().unwrap()).unwrap(),
                (160, 90)
            );
            assert_eq!(metadata["pid"], child.id());
            assert_eq!(metadata["age_reference"], "exit_observed");
            assert!(metadata["age_ms"].is_number());
            let path = Path::new(metadata["image"].as_str().unwrap());
            let mut corrupted = fs::read(path)?;
            corrupted[0] ^= 1;
            fs::write(path, corrupted)?;
            let changed = crate::incidents::read(root, id)?;
            assert!(changed["image"].is_null());
            assert_eq!(changed["kind"], "abnormal_exit");
            Ok(())
        })
    }

    #[test]
    fn foreign_or_corrupt_preview_is_rejected_before_publication() -> io::Result<()> {
        let id = Identity::new("gatekit-run-7-2", 7);
        let color = json!({"session":id.session});
        let mut bytes = Vec::new();
        id.send(&mut bytes, 1, Ok(RgbImage::new(8, 4)), &color)?;
        let latest = Mutex::new(Preview::default());
        for other in [
            Identity::new("gatekit-run-7-3", 7),
            Identity::new(&id.session, 8),
        ] {
            assert!(
                other
                    .receive(&bytes[..], &latest, None)
                    .unwrap_err()
                    .to_string()
                    .contains("Foreign session")
            );
        }
        let at = bytes.len() - 33;
        bytes[at] ^= 1;
        assert!(
            id.receive(&bytes[..], &latest, None)
                .unwrap_err()
                .to_string()
                .contains("damaged")
        );
        assert!(latest.lock().unwrap().frame.is_none());
        Ok(())
    }

    #[test]
    fn only_a_verified_image_completed_before_the_boundary_can_be_published() -> io::Result<()> {
        super::super::tests::fixture(|root| {
            let id = Identity::new("gatekit-run-4-2", 7);
            let at = transport::timing::stamp() - 10_000;
            let last = at - 7_000_000;
            let mut bytes = Vec::new();
            for (w, stamp) in [(8, last), (16, at - 1)] {
                let color = json!({"session":id.session,"frame":w,"sample_qpc_100ns":stamp,"source_qpc_100ns":stamp});
                id.send(&mut bytes, 9000 - w as u64, Ok(RgbImage::new(w, 4)), &color)?;
            }
            let latest = Mutex::new(Preview::default());
            assert_eq!(
                id.receive(&bytes[..], &latest, None).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
            let mut preview = latest.into_inner().unwrap();
            preview.previous.as_mut().unwrap().ready = at - 1;
            preview.frame.as_mut().unwrap().ready = at;
            let report = || json!({"session":id.session,"pid":id.pid});
            let mut selected = report();
            preview.save(root, &mut selected, Some(at))?;
            assert_eq!(selected["preview_slot"], "previous");
            assert_eq!(selected["captured_unix_ms"], 8992);
            assert_eq!(selected["capture"]["frame"], 8);
            assert_eq!(selected["age_ms"], 700);
            assert_eq!(selected["sample_clock"], "source");
            assert_eq!(
                image::image_dimensions(root.join("last-frame.jpg")).unwrap(),
                (8, 4)
            );
            for (marker, reason) in [
                (None, "missing-incident-clock"),
                (Some(0), "missing-incident-clock"),
                (Some(u64::MAX), "missing-incident-clock"),
                (Some(at - 1), "no-complete-preview-before-incident"),
            ] {
                let mut withheld = report();
                preview.save(root, &mut withheld, marker)?;
                assert_eq!(withheld["reason"], reason);
                assert!(withheld["image"].is_null() && withheld.get("age_ms").is_none());
            }
            let frozen = Mutex::new(Preview {
                frozen: true,
                ..preview
            });
            let mut extra = Vec::new();
            id.send(
                &mut extra,
                10000,
                Ok(RgbImage::new(32, 4)),
                &json!({"session":id.session,"sample_qpc_100ns":at+1}),
            )?;
            assert_eq!(
                id.receive(&extra[..], &frozen, None).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
            let after = frozen.into_inner().unwrap();
            assert_eq!(after.frame.unwrap().image.width(), 16);
            assert_eq!(after.previous.unwrap().image.width(), 8);
            Ok(())
        })
    }

    #[test]
    fn interrupted_frame_preserves_the_last_complete_preview() -> io::Result<()> {
        super::super::tests::fixture(|root| {
            let mut bytes = Vec::new();
            let last = now_ms() - 700;
            let id = Identity::new("gatekit-run-1-2", 7);
            let qpc = transport::timing::stamp() - 7_000_000;
            let color = json!({"session":id.session,"sample_qpc_100ns":qpc});
            id.send(&mut bytes, last - 500, Ok(RgbImage::new(16, 8)), &color)?;
            id.send(&mut bytes, last, Ok(RgbImage::new(32, 16)), &color)?;
            id.send(
                &mut bytes,
                last + 200,
                Err(io::Error::other("window closed")),
                &color,
            )?;
            id.send(&mut bytes, last + 500, Ok(RgbImage::new(64, 32)), &color)?;
            bytes.pop();
            let latest = Mutex::new(Preview::default());
            assert_eq!(
                id.receive(&bytes[..], &latest, None).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
            let mut metadata = json!({"session":id.session,"pid":id.pid});
            let incident = Some(transport::timing::stamp());
            latest.lock().unwrap().save(root, &mut metadata, incident)?;
            assert_eq!(metadata["captured_unix_ms"], last);
            assert_eq!(metadata["previous_unix_ms"], last - 500);
            assert_eq!(metadata["sample_clock"], "readback_estimate");
            assert!(metadata["age_ms"].as_u64().unwrap() >= 700);
            assert_eq!(metadata["last_error"], "window closed");
            assert_eq!(
                image::image_dimensions(root.join("last-frame.jpg")).unwrap(),
                (32, 16)
            );
            let mut metadata = json!({});
            Preview::default().save(&root.join("early"), &mut metadata, incident)?;
            assert_eq!(metadata["reason"], "before-first-frame");
            assert!(metadata["image"].is_null());
            Ok(())
        })
    }
}
