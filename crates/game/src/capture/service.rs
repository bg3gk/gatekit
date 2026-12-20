//! One worker per process lifetime and pinned session. Blocking paint and
//! WinRT callbacks never execute on a caller's dispatcher or render thread.
use super::*;
use gatekit_session::capture::WINDOW_LIMIT;
use std::sync::{Mutex, Weak};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    System::{StationsAndDesktops::GetThreadDesktop, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::{GetClientRect, GetWindowThreadProcessId, IsIconic},
};

pub(super) struct Window {
    pub target: Target,
    pub desktop: Option<String>,
    pub root: PathBuf,
}

impl Window {
    pub(super) fn ensure_live(&self) -> io::Result<()> {
        if !self.target.is_alive() {
            return Err(io::Error::other("The captured game process has exited"));
        }
        Ok(())
    }

    pub(super) fn open(root: &Path, session: &str, pid: u32) -> io::Result<Self> {
        let target = Target::open(pid, root)?;
        let desktop = target.capture_desktop(session)?;
        Ok(Self {
            target,
            desktop,
            // Match the workspace stored with independent timing reports.
            root: root.canonicalize()?,
        })
    }
    fn verify_desktop(&self) -> io::Result<()> {
        if self.desktop.is_some() {
            // The desktop is borrowed from this worker while inspect_window
            // holds its verified handle. No input desktop is opened.
            let desk = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
            crate::inactive_capture::require_inactive(desk)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Captured {
    pub image: Arc<RgbImage>,
    pub source_size: [i32; 2],
    pub color: Value,
    pub sampled: Instant,
    pub captured_unix_ms: u64,
}

struct Request {
    bounds: Bounds,
    preview: bool,
    schedule: Option<Schedule>,
    accepted: Instant,
    tx: mpsc::SyncSender<io::Result<Captured>>,
}

pub(super) struct Service {
    pub window: Arc<Window>,
    capacity: admission::Capacity,
    pub controls: std::sync::OnceLock<Controls>,
    birth: u64,
    session: String,
    requests: mpsc::SyncSender<Option<Request>>,
}

impl Service {
    pub(super) fn reserve(&self, recording: bool) -> io::Result<admission::Permit> {
        // A client can hold Session past process exit. Recheck the launch
        // after pinning its receipt for the entire output operation.
        self.window.ensure_live()?;
        let permit = self.capacity.reserve(recording)?;
        if self.window.target.capture_desktop(&self.session)? != self.window.desktop {
            return Err(io::Error::other("The capture desktop changed"));
        }
        Ok(permit)
    }

    pub(super) fn identity(&self) -> (&Path, &str, u32) {
        (&self.window.root, &self.session, self.window.target.pid())
    }
    pub(super) fn recording<'a>(
        &'a self,
        opts: &'a Options,
        selection: &'a Selection,
    ) -> impl FnMut(Schedule) -> io::Result<Captured> + 'a {
        struct Stream<'a>(&'a Service);
        impl Drop for Stream<'_> {
            fn drop(&mut self) {
                // The acquisition thread owns any reserved reader mutex.
                // Release it on early exits as well as on the final sample.
                // Never wait on a stalled window reader. A full queue
                // leaves the deadline below responsible for cancellation.
                let _ = self.0.requests.try_send(None);
            }
        }
        let stream = Stream(self);
        move |schedule| {
            let Stream(service) = &stream;
            service.selected(opts, selection, Some(schedule))
        }
    }
    pub(super) fn selected(
        &self,
        opts: &Options,
        selection: &Selection,
        schedule: Option<Schedule>,
    ) -> io::Result<Captured> {
        let frame = self.request(opts, false, schedule)?;
        if selection
            .generation
            .is_some_and(|g| frame.color["surface_generation"] != g)
            || (selection.presented && frame.color["stage"] != "present")
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Requested renderer surface is unavailable",
            ));
        }
        Ok(frame)
    }
    pub(super) fn open(root: &Path, session: &str, pid: u32) -> io::Result<Arc<Self>> {
        Self::start(Window::open(root, session, pid)?, session)
    }

    pub(super) fn start(window: Window, session: &str) -> io::Result<Arc<Self>> {
        static ACTIVE: Mutex<Vec<Weak<Service>>> = Mutex::new(Vec::new());
        let birth = window.target.creation_filetime()?;
        let mut pool = ACTIVE
            .lock()
            .map_err(|_| io::Error::other("Capture service unavailable"))?;
        pool.retain(|weak| weak.strong_count() > 0);
        if let Some(active) = pool.iter().filter_map(Weak::upgrade).find(|s| {
            s.birth == birth
                && s.window.target.pid() == window.target.pid()
                && s.window.root == window.root
                && s.session == session
                && s.window.desktop == window.desktop
        }) {
            return Ok(active);
        }
        let (requests, rx) = mpsc::sync_channel(4);
        let window = Arc::new(window);
        let service = Arc::new(Self {
            window: window.clone(),
            capacity: admission::Capacity::new(&window.root, session),
            controls: Default::default(),
            birth,
            session: session.to_owned(),
            requests,
        });
        let state = Arc::downgrade(&service);
        let (tx, ready) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("game-window".into())
            .spawn(move || {
                let notify = tx.clone();
                let work = move || {
                    let mut reader = color::Reader::default();
                    let mut receiver = None;
                    let mut advance = transport::Advance::default();
                    let _ = notify.send(Ok(()));
                    loop {
                        let first = if let Some(remaining) = advance.expiry() {
                            if remaining.is_zero() {
                                advance.cancel();
                                continue;
                            }
                            match rx.recv_timeout(remaining) {
                                Ok(task) => task,
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    advance.cancel();
                                    continue;
                                }
                            }
                        } else {
                            let Ok(task) = rx.recv() else { break };
                            task
                        };
                        let Some(state) = state.upgrade() else { break };
                        // Keep the same worker discoverable during a blocked call,
                        // even if all waiting consumers have already timed out.
                        let mut pending = Vec::with_capacity(4);
                        for task in std::iter::once(first).chain(rx.try_iter().take(3)) {
                            match task {
                                Some(request) => pending.push(request),
                                None => advance.cancel(),
                            }
                        }
                        pending.sort_by_key(|r| r.preview);
                        while !pending.is_empty() {
                            let bounds = pending[0].bounds;
                            let started = Instant::now();
                            let schedule = pending[0].schedule;
                            let request = if let Some(schedule) = schedule {
                                transport::Read::Series(schedule, &mut advance)
                            } else if pending[0].preview {
                                transport::Read::Preview
                            } else {
                                transport::Read::Shot
                            };
                            let outcome =
                                state.acquire(bounds, &mut reader, &mut receiver, request);
                            if outcome.is_err() && schedule.is_some() {
                                advance.cancel();
                            }
                            pending.retain(|r| {
                                // A prefetched frame can predate a new shot.
                                if r.bounds != bounds
                                    || (r.schedule != schedule
                                        && !outcome
                                            .as_ref()
                                            .is_ok_and(|sample| sample.sampled >= r.accepted))
                                {
                                    return true;
                                }
                                let result = match &outcome {
                                    Ok(sample) => {
                                        let mut sample = sample.clone();
                                        sample.color["queued_us"] = json!(
                                            started
                                                .saturating_duration_since(r.accepted)
                                                .as_micros()
                                        );
                                        Ok(sample)
                                    }
                                    Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
                                };
                                if r.tx.try_send(result).is_err() && schedule.is_some() {
                                    advance.cancel();
                                }
                                false
                            });
                        }
                    }
                    Ok(())
                };
                let result = match &window.desktop {
                    Some(desk) => crate::inactive_capture::inspect_window(desk, true, work),
                    None => work(),
                };
                if let Err(e) = result {
                    let _ = tx.try_send(Err(e));
                }
            })?;
        ready
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| io::Error::other("Could not bind capture worker"))??;
        pool.push(Arc::downgrade(&service));
        Ok(service)
    }

    pub(super) fn sample(&self, options: &Options, preview: bool) -> io::Result<Captured> {
        self.request(options, preview, None)
    }
    pub(super) fn on_event(&self, options: &Options, event: &Event) -> io::Result<Captured> {
        // Keep this single thread-affine lease on the admitted output
        // thread. The ordinary acquisition worker can still use plane 0.
        let work = || {
            self.acquire(
                options.into(),
                &mut color::Reader::default(),
                &mut Some(event.receiver()),
                transport::Read::Event(event),
            )
        };
        match &self.window.desktop {
            Some(desk) => crate::inactive_capture::inspect_window(desk, false, work),
            None => work(),
        }
    }
    fn request(
        &self,
        options: &Options,
        preview: bool,
        schedule: Option<Schedule>,
    ) -> io::Result<Captured> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.requests
            .try_send(Some(Request {
                bounds: options.into(),
                preview,
                schedule,
                accepted: Instant::now(),
                tx,
            }))
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => {
                    io::Error::new(io::ErrorKind::WouldBlock, "Capture queue full")
                }
                mpsc::TrySendError::Disconnected(_) => io::Error::other("Capture worker stopped"),
            })?;
        rx.recv_timeout(WINDOW_LIMIT).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => {
                io::Error::new(io::ErrorKind::TimedOut, "Window acquisition exceeded 5s")
            }
            mpsc::RecvTimeoutError::Disconnected => io::Error::other("Capture worker disconnected"),
        })?
    }

    fn acquire(
        &self,
        bounds: Bounds,
        reader: &mut color::Reader,
        receiver: &mut Option<transport::Receiver>,
        request: transport::Read<'_>,
    ) -> io::Result<Captured> {
        self.window.ensure_live()?;
        self.window.verify_desktop()?;
        let target = &self.window.target;
        let mut reason = None;
        if receiver.is_none() {
            match bridge::connect(&self.window.root, target) {
                Ok(next) => *receiver = next,
                Err(e) => reason = Some(e.to_string()),
            }
        }
        let renderer = receiver.as_ref().filter(|r| r.active());
        if renderer.is_none() && matches!(request, transport::Read::Event(_)) {
            return Err(io::Error::other(
                "Event requires an active renderer surface",
            ));
        }
        if matches!(request, transport::Read::Preview)
            && self.controls.get().is_none()
            && let Some(receiver) = receiver.as_ref()
            && let Ok(controls) = receiver.controls()
        {
            let _ = self.controls.set(controls);
        }
        if renderer.is_none() && matches!(&request,transport::Read::Series(s,_) if s.drain_only) {
            return Err(io::Error::other(
                "Renderer unavailable while draining a scheduled frame",
            ));
        }
        if let Some(r) = receiver.as_ref() {
            reason = r.reason();
        }
        let (mut sample, _) = grab(
            target.pid(),
            Some(target),
            reader,
            bounds,
            renderer,
            request,
        )
        .map_err(|error| match &reason {
            Some(detail) => io::Error::new(error.kind(), format!("{error} ({detail})")),
            None => error,
        })?;
        if let Some(reason) = reason {
            sample.color["renderer_unavailable"] = json!(reason);
        }
        self.window.verify_desktop()?;
        sample.color["process_creation_filetime"] = json!(self.birth);
        sample.color["image_sha256"] = json!(target.image_sha256());
        sample.color["session"] = json!(self.session);
        sample.color["profile"] = json!(self.window.root);
        if sample.color["trigger"].is_object() {
            // Decimal text preserves FILETIME in clients that parse numbers as doubles.
            for field in ["profile_id", "player_session", "image_sha256"] {
                sample.color["trigger"][field] = sample.color[field].clone();
            }
            sample.color["trigger"]["process_creation_filetime"] = json!(self.birth.to_string());
        }
        Ok(sample)
    }
}

fn verify(hwnd: HWND, pid: u32, target: Option<&Target>, w: i32, h: i32) -> io::Result<()> {
    if let Some(target) = target {
        target.check_window(hwnd)?;
    }
    let mut owner = 0;
    let mut rect = RECT::default();
    // USER32 validates the borrowed handle on each side of the readback.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner != pid
            || GetClientRect(hwnd, &mut rect) == 0
            || (rect.right - rect.left, rect.bottom - rect.top) != (w, h)
        {
            return Err(io::Error::other(
                "Window identity or client size changed during capture",
            ));
        }
    }
    Ok(())
}

fn grab(
    pid: u32,
    target: Option<&Target>,
    reader: &mut color::Reader,
    bounds: Bounds,
    renderer: Option<&transport::Receiver>,
    request: transport::Read<'_>,
) -> io::Result<(Captured, String)> {
    let start = Instant::now();
    crate::with_window(pid, |hwnd, rect, title| {
        let client = [rect.right - rect.left, rect.bottom - rect.top];
        let minimized = unsafe { IsIconic(hwnd) } != 0;
        // An iconic renderer can continue presenting at the last known
        // dimensions. Never restore its window or paint an empty client.
        let [w, h] = if minimized && client == [0, 0] {
            renderer
                .ok_or_else(|| io::Error::other("Minimized game has no active renderer surface"))?
                .extent_hint()
                .ok_or_else(|| io::Error::other("Minimized game has no known renderer extent"))?
        } else {
            client
        };
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) {
            return Err(io::Error::other("Invalid capture client size"));
        }
        verify(hwnd, pid, target, client[0], client[1])?;
        let (image, mut color) = if let Some(source) = renderer {
            bridge::read(source, w as u32, h as u32, bounds, request)?
        } else {
            reader.read(hwnd, w, h, bounds)?
        };
        let received = Instant::now();
        let qpc = color::counter_time()?;
        let stamp = color["source_qpc_100ns"].as_i64().unwrap_or_else(|| {
            qpc.saturating_sub(
                (color["conversion_us"].as_i64().unwrap_or_default()).saturating_mul(10),
            )
        });
        let sampled = received
            .checked_sub(Duration::from_nanos(
                qpc.saturating_sub(stamp).max(0) as u64 * 100,
            ))
            .ok_or_else(|| io::Error::other("Invalid source clock"))?;
        color["sample_qpc_100ns"] = json!(stamp);
        let captured_unix_ms = capture_time(&mut color);
        verify(hwnd, pid, target, client[0], client[1])?;
        if (unsafe { IsIconic(hwnd) } != 0) != minimized {
            return Err(io::Error::other("Game window changed state during capture"));
        }
        color["minimized"] = json!(minimized);
        color["client_size"] = json!(client);
        color["acquisition_us"] = json!(received.duration_since(start).as_micros());
        color["source_size"] = json!([w, h]);
        color["client_window"] = json!(hwnd as usize);
        Ok((
            Captured {
                image: Arc::new(image),
                source_size: [w, h],
                color,
                sampled,
                captured_unix_ms,
            },
            title,
        ))
    })
}

// The research readback API retains its BMP wire format at this boundary.
pub(crate) fn window_frame(pid: u32, target: Option<&Target>) -> io::Result<crate::Frame> {
    let (sample, title) = grab(
        pid,
        target,
        &mut color::Reader::default(),
        Bounds::default(),
        None,
        transport::Read::Shot,
    )?;
    let [width, height] = sample.source_size;
    let mut bmp = crate::bitmap(width, height)?;
    for (dst, row) in bmp[54..]
        .rchunks_exact_mut(width as usize * 4)
        .zip(sample.image.chunks_exact(width as usize * 3))
    {
        for (q, p) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(row.as_chunks::<3>().0)
        {
            *q = [p[2], p[1], p[0], 0];
        }
    }
    Ok(crate::Frame {
        bmp,
        width,
        height,
        title,
        color: sample.color,
    })
}
