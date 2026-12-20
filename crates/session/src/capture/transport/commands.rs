//! The in-game inspector submits bounded requests to the incident observer.
//! Only the observer creates capture files. There are no paths, raw handles
//! or executable operations in the request language.
use super::*;
use serde::Deserialize;
use std::sync::atomic::AtomicU8;
mod event;
pub use event::Event;
pub use event::Trigger;

pub(super) const AREA: usize = 16 * 1024;
const BYTES: usize = 5312;
const FREE: u64 = 0;
const PREPARED: u64 = 1;
const QUEUED: u64 = 2;
const ACTIVE: u64 = 3;
const FINISHED: u64 = 4;
const MASK: u64 = 7;

// The serial and state change in one CAS. Results can be read concurrently
// with slot reuse, so even the bytes are atomic. The reader checks the
// serial a second time before decoding a reply.
#[repr(C)]
struct Command {
    tag: AtomicU64,
    expires: AtomicU64,
    accepted_ms: AtomicU64,
    edge: event::Edge,
    length: AtomicU64,
    bytes: [AtomicU8; BYTES],
}

#[repr(C)]
struct Page {
    serial: AtomicU64,
    observer_until: AtomicU64,
    world: AtomicU64,
    epoch: AtomicU64,
    commands: [Command; 3],
}
const _: () = assert!(size_of::<Page>() <= AREA);

fn unavailable() -> io::Error {
    io::Error::other("Capture observer unavailable")
}

fn clock() -> io::Result<u64> {
    u64::try_from(counter_time()?).map_err(io::Error::other)
}

fn lifetime(time: Duration) -> u64 {
    (time.as_nanos() / 100) as u64
}

impl Command {
    fn replace(&self, before: u64, after: u64) -> bool {
        self.tag
            .compare_exchange(before, after, AcqRel, Acquire)
            .is_ok()
    }
    fn store(&self, bytes: &[u8]) {
        assert!(bytes.len() <= BYTES);
        for (to, byte) in self.bytes.iter().zip(bytes) {
            to.store(*byte, Relaxed);
        }
        self.length.store(bytes.len() as u64, Relaxed);
    }
    fn load(&self, tag: u64) -> io::Result<Value> {
        let len = self.length.load(Relaxed) as usize;
        let bytes: Vec<_> = self
            .bytes
            .iter()
            .take(len)
            .map(|b| b.load(Relaxed))
            .collect();
        if len > BYTES || self.tag.load(Acquire) != tag {
            return Err(io::Error::other("Capture ticket expired"));
        }
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }
    fn finish(&self, serial: u64, result: io::Result<Value>) {
        let value = match result {
            Ok(mut data) => {
                // Keep detailed timestamps in the ordinary manifest. A GIF
                // carries its per-sample diagnostics inline in CLI output.
                let info = data["color"].clone();
                let warning = info["warning"].clone();
                if let Some(obj) = data.as_object_mut() {
                    obj.remove("samples");
                    obj.remove("color");
                    if !warning.is_null() {
                        obj.insert("warning".into(), warning);
                    }
                    for name in [
                        "frame",
                        "source",
                        "surface_generation",
                        "source_qpc_100ns",
                        "stage",
                        "total_us",
                        "trigger",
                    ] {
                        if let Some(value) = info.get(name) {
                            obj.insert(name.into(), value.clone());
                        }
                    }
                    // Omit empty CLI fields from the bounded control receipt.
                    obj.retain(|_, value| !value.is_null());
                }
                json!({"state":"published","result":data})
            }
            Err(e) => json!({"state":"failed","error":e.to_string()}),
        };
        let bytes = serde_json::to_vec(&value).expect("JSON value");
        if bytes.len() <= BYTES {
            self.store(&bytes);
        } else if value["state"] == "published" {
            self.store(br#"{"state":"published","warning":"Receipt exceeds the command limit. See the session Captures directory."}"#);
        } else {
            self.store(br#"{"state":"failed","error":"Capture error exceeded the command limit"}"#);
        }
        self.tag.store(serial | FINISHED, Release);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionsRequest {
    kind: String,
    size: Option<String>,
    duration_ms: Option<u32>,
    fps: Option<u32>,
    interval_ms: Option<u32>,
    count: Option<u32>,
    gif: Option<bool>,
    generation: Option<u64>,
    presented: Option<bool>,
    event: Option<Trigger>,
    deadline_ms: Option<u32>,
}

fn parse(mut spec: Value) -> io::Result<(Request, Selection, Option<event::Spec>)> {
    if spec.is_string() {
        spec = json!({"kind":spec});
    }
    let p: OptionsRequest = serde_json::from_value(spec).map_err(io::Error::other)?;
    let size = p
        .size
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(io::Error::other)?;
    let selection = Selection {
        generation: p.generation,
        presented: p.presented.unwrap_or(false),
        event: p.event.map(|kind| kind.name().into()),
        ..Default::default()
    };
    if p.generation == Some(0)
        || p.duration_ms.is_some_and(|n| !(1..=60_000).contains(&n))
        || p.interval_ms.is_some_and(|n| !(1..=60_000).contains(&n))
        || p.fps.is_some_and(|n| !(1..=100).contains(&n))
        || (p.duration_ms.is_some() && p.count.is_some())
    {
        return Err(io::Error::other("Invalid capture schedule or generation"));
    }
    let ms = |n: u32| Duration::from_millis(n.into());
    let simple = p.interval_ms.is_none() && p.count.is_none() && p.gif.is_none();
    let rate = p.fps.unwrap_or(10);
    let interval = p.interval_ms.unwrap_or(500);
    let request = match p.kind.as_str() {
        "shot" if simple && p.duration_ms.is_none() && p.fps.is_none() => Request::Shot(size),
        "gif" if simple => {
            let duration = p.duration_ms.map(ms).unwrap_or(DEFAULT_DURATION);
            planned_samples(gif_interval(rate)?, Some(duration), None)?;
            Request::Gif {
                size,
                duration,
                fps: rate,
            }
        }
        "series" if p.fps.is_none() => {
            if p.count
                .is_some_and(|count| u64::from(count) * u64::from(interval) > 60_000)
            {
                return Err(io::Error::other("Use a schedule within one minute"));
            }
            let interval = ms(interval);
            let duration = p.duration_ms.map(ms);
            planned_samples(interval, duration, p.count)?;
            Request::Series {
                size,
                interval,
                duration,
                count: p.count,
                gif: p.gif.unwrap_or(false),
            }
        }
        _ => {
            return Err(io::Error::other(
                "Expected shot, gif or series with matching options",
            ));
        }
    };
    let event = event::Spec::parse(p.event, p.deadline_ms, &request, p.presented)?;
    Ok((request, selection, event))
}

#[derive(Clone)]
pub struct Controls(Arc<Channel>);

impl Receiver {
    pub fn controls(&self) -> io::Result<Controls> {
        Controls::new(self.0.clone())
    }
}

impl Controls {
    pub fn preview_paused(&self) -> bool {
        self.0.timings.as_ref().is_some_and(|t| t.preview_paused())
    }
    fn new(channel: Arc<Channel>) -> io::Result<Self> {
        // The two pixel planes have page-aligned strides. The separate
        // tail starts zeroed, independent of how much of each plane is used.
        if unsafe {
            VirtualAlloc(
                channel.view.at(2, 0).cast(),
                AREA,
                MEM_COMMIT,
                PAGE_READWRITE,
            )
        }
        .is_null()
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(channel))
    }
    pub fn connect(plan: &crate::Plan) -> io::Result<Self> {
        let renderer = match plan.exe.file_name().and_then(|n| n.to_str()) {
            Some("bg3_dx11.exe") => "dx11",
            Some("bg3.exe") => "vulkan",
            _ => return Err(unavailable()),
        };
        let dir = plan.state.join(format!("Capture-{}", plan.session));
        let ready = descriptor(&dir)?.ok_or_else(unavailable)?;
        let birth = crate::creation_time(unsafe { GetCurrentProcess() })?;
        let channel = Channel::connect(std::process::id(), birth, &plan.session, renderer, &ready)?;
        Self::new(Arc::new(channel))
    }
    fn page(&self) -> &Page {
        // Controls::new committed this page. The Arc keeps it mapped.
        unsafe { &*self.0.view.at(2, 0).cast::<Page>() }
    }
    fn online(&self) -> io::Result<()> {
        if self.page().observer_until.load(Acquire) <= clock()? {
            return Err(unavailable());
        }
        Ok(())
    }
    pub fn prepare(&self, spec: Value) -> io::Result<Pending> {
        self.prepare_for(spec, 0)
    }
    pub fn prepare_for(&self, spec: Value, world: u64) -> io::Result<Pending> {
        let serialized = serde_json::to_vec(&spec)?;
        if serialized.len() > 1024 {
            return Err(io::Error::other("Capture options exceed 1 KiB"));
        }
        let (request, selection, event) = parse(spec)?;
        self.online()?;
        let page = self.page();
        let range = if matches!(request, Request::Shot(_)) {
            0..2
        } else {
            2..3
        };
        let serial = page
            .serial
            .try_update(Relaxed, Relaxed, |n| (n < FIRED - 8).then(|| n + 8))
            .map_err(|_| io::Error::other("Capture ticket range exhausted"))?
            + 8;
        let mut available = range
            .map(|index| (page.commands[index].tag.load(Acquire), index))
            .filter(|(tag, _)| matches!(*tag & MASK, FREE | FINISHED))
            .collect::<Vec<_>>();
        available.sort_unstable();
        for (prior, index) in available {
            let slot = &page.commands[index];
            if !slot.replace(prior, serial | PREPARED) {
                continue;
            }
            let pending = Pending {
                controls: self.clone(),
                index,
                serial,
            };
            slot.edge
                .prepare(self, event, selection.generation, world)?;
            slot.store(&serialized);
            slot.accepted_ms.store(0, Relaxed);
            return Ok(pending);
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Capture publication queue full",
        ))
    }
    pub fn status(&self, ticket: &str) -> io::Result<Value> {
        let expired = || io::Error::other("Capture ticket expired");
        let (prefix, id) = ticket.split_once('.').ok_or_else(expired)?;
        if prefix != format!("{:032x}", self.0.header().session) || id.len() != 16 {
            return Err(expired());
        }
        let serial = u64::from_str_radix(id, 16).map_err(|_| expired())?;
        for slot in &self.page().commands {
            let tag = slot.tag.load(Acquire);
            if serial == 0 || tag & !MASK != serial {
                continue;
            }
            let mut status = match tag & MASK {
                FINISHED => slot.load(tag)?,
                PREPARED => json!({"state":"prepared"}),
                QUEUED | ACTIVE => {
                    self.online()?;
                    if tag & MASK == QUEUED && clock()? > slot.expires.load(Acquire) {
                        return Err(expired());
                    }
                    json!({"state":if slot.accepted_ms.load(Acquire)==0 {"queued"}else{"accepted"}})
                }
                _ => return Err(expired()),
            };
            let accepted = slot.accepted_ms.load(Acquire);
            if accepted != 0 {
                status["accepted_unix_ms"] = json!(accepted);
                if tag & MASK == ACTIVE {
                    slot.edge.status(self, serial, &mut status);
                }
            }
            if slot.tag.load(Acquire) & !MASK != serial {
                return Err(expired());
            }
            status["ticket"] = json!(ticket);
            return Ok(status);
        }
        Err(expired())
    }
}

/// A failed console evaluation drops this reservation without a request.
pub struct Pending {
    controls: Controls,
    index: usize,
    serial: u64,
}
impl Pending {
    pub fn ticket(&self) -> String {
        format!(
            "{:032x}.{:016x}",
            self.controls.0.header().session,
            self.serial
        )
    }
    pub fn submit(self) -> io::Result<()> {
        self.controls.online()?;
        let slot = &self.controls.page().commands[self.index];
        let submitted = clock()?;
        slot.edge.submitted.store(submitted, Relaxed);
        slot.expires
            .store(submitted.saturating_add(lifetime(RESPONSE_LIMIT)), Relaxed);
        if !slot.replace(self.serial | PREPARED, self.serial | QUEUED) {
            return Err(unavailable());
        }
        if unsafe { SetEvent(self.controls.0.commands.as_raw_handle()) } == 0
            && slot.replace(self.serial | QUEUED, FREE)
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.controls.page().commands[self.index].replace(self.serial | PREPARED, FREE);
    }
}

pub struct ObserverQueue {
    controls: Controls,
    active: [Option<(u64, Ticket)>; 3],
}

impl ObserverQueue {
    pub fn new(controls: Controls) -> Self {
        Self {
            controls,
            active: Default::default(),
        }
    }

    fn pump(
        &mut self,
        mut submit: impl FnMut(Request, Selection, Option<Event>) -> io::Result<Ticket>,
    ) -> io::Result<()> {
        let page = self.controls.page();
        let now = clock()?;
        self.controls.preview_paused();
        // The acquisition deadline bounds a preview call. A dead observer
        // cannot acknowledge new work indefinitely through a stale page.
        page.observer_until.store(
            now.saturating_add(lifetime(WINDOW_LIMIT + PREVIEW_PERIOD)),
            Release,
        );
        for (index, (slot, client)) in page.commands.iter().zip(self.active.iter_mut()).enumerate()
        {
            if let Some((serial, ticket)) = client {
                let result = ticket.try_result();
                if let Some(result) = result.transpose() {
                    slot.finish(*serial, result);
                    *client = None;
                }
            }
            let tag = slot.tag.load(Acquire);
            if tag & MASK != QUEUED || !slot.replace(tag, (tag & !MASK) | ACTIVE) {
                continue;
            }
            let serial = tag & !MASK;
            let result = if now > slot.expires.load(Acquire) {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Capture request expired before admission",
                ))
            } else {
                slot.load(serial | ACTIVE)
                    .and_then(parse)
                    .and_then(|(request, selection, spec)| {
                        let event = spec
                            .map(|spec| Event::new(&self.controls, index, serial, spec))
                            .transpose()?;
                        submit(request, selection, event)
                    })
            };
            match result {
                Ok(ticket) => {
                    slot.accepted_ms.store(ticket.accepted_unix_ms, Release);
                    *client = Some((serial, ticket));
                }
                Err(e) => slot.finish(serial, Err(e)),
            }
        }
        Ok(())
    }

    pub fn serve(
        &mut self,
        deadline: Instant,
        mut submit: impl FnMut(Request, Selection, Option<Event>) -> io::Result<Ticket>,
    ) -> io::Result<()> {
        loop {
            self.pump(&mut submit)?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            let wait = unsafe {
                WaitForSingleObject(
                    self.controls.0.commands.as_raw_handle(),
                    remaining.as_millis().max(1) as u32,
                )
            };
            match wait {
                WAIT_OBJECT_0 => continue,
                WAIT_TIMEOUT => return Ok(()),
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }
}
impl Drop for ObserverQueue {
    fn drop(&mut self) {
        self.controls.page().observer_until.store(0, Release);
        self.controls.revoke();
    }
}

#[cfg(test)]
mod tests;
