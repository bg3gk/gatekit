//! Session-bound anonymous section. A single, immutable descriptor lives in
//! the private Player directory. Pixel data and notifications never use files.
use super::{
    DEFAULT_DURATION, PREVIEW_PERIOD, Request, Schedule, Selection, Ticket, WINDOW_LIMIT,
    counter_time, gif_interval, now_ms, planned_samples,
};
use commands::Event;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr,
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering::*},
    time::{Duration, Instant},
};
#[cfg(test)]
use std::{sync::mpsc, thread};
use windows_sys::Win32::{
    Foundation::*,
    System::{Memory::*, Threading::*},
};

pub mod commands;
pub mod local;
pub mod timing;

pub const PROTOCOL: &str = "gatekit-surface-5";
const MAGIC: u64 = u64::from_le_bytes(*b"GKFRAME5");
const MAX_BYTES: usize = 4096 * 2160 * 4;
const HEADER: usize = 4096;
const START: usize = 256;
const STRIDE: usize = HEADER + MAX_BYTES;
const SECTION_BYTES: usize = STRIDE * 2 + commands::AREA;
const IDLE: u64 = 0;
const READING: u64 = 2;
const COMPLETE: u64 = 3;
const CANCELLED: u64 = 4;
const FAILED: u64 = 5;
// Ordinary requests are absolute eligibility times in QPC 100 ns units.
// CAS on the time itself prevents a delayed claim of a rescheduled slot.
const REQUESTED: u64 = 8;
// Only plane 1 can be armed. A producer can signal a particular ticket
// with a single CAS, without touching the next owner's metadata.
const FIRED: u64 = 1 << 62;
const ARMED: u64 = 1 << 63;
const RESPONSE_LIMIT: Duration = Duration::from_millis(1700);

#[repr(C, align(64))]
struct Slot {
    gate: usize,
    event: usize,
    state: AtomicU64,
    size: AtomicU64,
    serial: AtomicU64,
    length: AtomicU64,
    observed: AtomicU64,
    trigger: AtomicU64,
}
impl Slot {
    fn transition(&self, from: u64, to: u64) -> bool {
        self.state
            .compare_exchange(from, to, AcqRel, Acquire)
            .is_ok()
    }
    fn retire(&self) {
        let mut state = self.state.load(Acquire);
        if state >= ARMED {
            if self.transition(state, IDLE) {
                return;
            }
            // The event may have fired between the load and cancellation.
            state = self.state.load(Acquire);
        }
        if state >= REQUESTED {
            self.transition(state, IDLE);
        }
        // A writer may complete concurrently. Only the writer can turn
        // CANCELLED into IDLE after it has stopped touching the payload.
        self.transition(READING, CANCELLED);
        self.transition(COMPLETE, IDLE);
        self.transition(FAILED, IDLE);
    }
}

#[repr(C, align(64))]
struct Header {
    magic: u64,
    birth: u64,
    session: u128,
    generation: AtomicU64,
    extent: AtomicU64,
    next: AtomicU64,
    unavailable: AtomicU64,
    commands: usize,
    slots: [Slot; 2],
}
const _: () = assert!(size_of::<Header>() <= START);

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // Only fresh non-inheritable handles returned by Win32 reach this path.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

struct View {
    map: MEMORY_MAPPED_VIEW_ADDRESS,
    committed: [std::sync::atomic::AtomicUsize; 2],
}
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.map);
        }
    }
}
// The mapping never moves. One reader mutex per slot protects ownership
// across process death. Only the worker in READING or the reader holding
// that slot in COMPLETE or IDLE can access the corresponding payload.
unsafe impl Send for View {}
unsafe impl Sync for View {}
impl View {
    fn map(section: &OwnedHandle) -> io::Result<Self> {
        let map = unsafe {
            MapViewOfFile(
                section.as_raw_handle(),
                FILE_MAP_WRITE | FILE_MAP_READ,
                0,
                0,
                SECTION_BYTES,
            )
        };
        if map.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        let view = Self {
            map,
            committed: Default::default(),
        };
        view.commit(0, 0)?;
        Ok(view)
    }
    // Only reserve address space initially. Each endpoint commits up to
    // the largest verified extent it actually needs in this slot. Never
    // fault a new pixel plane into memory from the presentation callback.
    fn commit(&self, index: usize, bytes: usize) -> io::Result<()> {
        if bytes > MAX_BYTES {
            return Err(io::Error::other("Renderer frame exceeds slot capacity"));
        }
        let length = HEADER + bytes;
        if self.committed[index].load(Acquire) < length {
            if unsafe { VirtualAlloc(self.at(index, 0).cast(), length, MEM_COMMIT, PAGE_READWRITE) }
                .is_null()
            {
                return Err(io::Error::last_os_error());
            }
            self.committed[index].fetch_max(length, Release);
        }
        Ok(())
    }
    fn header(&self) -> &Header {
        unsafe { &*self.map.Value.cast::<Header>() }
    }
    fn at(&self, index: usize, offset: usize) -> *mut u8 {
        unsafe { self.map.Value.cast::<u8>().add(index * STRIDE + offset) }
    }
}

struct Signals {
    gate: OwnedHandle,
    event: OwnedHandle,
}
struct Channel {
    view: View,
    local: local::Inbox,
    profile_id: Box<str>,
    signals: [Signals; 2],
    commands: OwnedHandle,
    _section: OwnedHandle,
    timings: Option<timing::Mapping>,
}
impl Channel {
    fn header(&self) -> &Header {
        self.view.header()
    }
    fn slot(&self, i: usize) -> &Slot {
        &self.header().slots[i]
    }
    fn create(session: &str) -> io::Result<Self> {
        let session = u128::from_str_radix(session, 16).map_err(io::Error::other)?;
        unsafe {
            let section = owned(CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                SECTION_BYTES as u32,
                ptr::null(),
            ))?;
            let view = View::map(&section)?;
            let pair = || -> io::Result<Signals> {
                Ok(Signals {
                    gate: owned(CreateMutexW(ptr::null(), 0, ptr::null()))?,
                    event: owned(CreateEventW(ptr::null(), 0, 0, ptr::null()))?,
                })
            };
            let signals = [pair()?, pair()?];
            let commands = owned(CreateEventW(ptr::null(), 0, 0, ptr::null()))?;
            view.map.Value.cast::<Header>().write(Header {
                magic: MAGIC,
                birth: crate::creation_time(GetCurrentProcess())?,
                session,
                generation: AtomicU64::new(0),
                extent: AtomicU64::new(0),
                next: AtomicU64::new(0),
                unavailable: AtomicU64::new(0),
                commands: commands.as_raw_handle() as usize,
                slots: signals.each_ref().map(|s| Slot {
                    gate: s.gate.as_raw_handle() as usize,
                    event: s.event.as_raw_handle() as usize,
                    state: AtomicU64::new(IDLE),
                    size: AtomicU64::new(0),
                    serial: AtomicU64::new(0),
                    length: AtomicU64::new(0),
                    observed: AtomicU64::new(0),
                    trigger: AtomicU64::new(0),
                }),
            });
            Ok(Self {
                view,
                local: Default::default(),
                profile_id: Default::default(),
                signals,
                commands,
                _section: section,
                timings: None,
            })
        }
    }
    fn descriptor(&self, session: &str, renderer: &str) -> Value {
        let mut value = json!({"protocol":PROTOCOL,"session":session,"pid":std::process::id(),"birth":self.header().birth,
            "renderer":renderer,"section":self._section.as_raw_handle() as usize});
        if let Some(mapping) = &self.timings {
            value["timings"] = mapping.descriptor();
        }
        value
    }
    fn connect(
        pid: u32,
        birth: u64,
        session: &str,
        renderer: &str,
        record: &Value,
    ) -> io::Result<Self> {
        if record["pid"] != pid
            || record["birth"] != birth
            || record["session"] != session
            || record["renderer"] != renderer
            || record["protocol"] != PROTOCOL
            || session.len() != 32
        {
            return Err(io::Error::other("Foreign capture descriptor"));
        }
        let identity = u128::from_str_radix(session, 16).map_err(io::Error::other)?;
        // A newly opened process is compared to the already pinned Target
        // before obtaining limited references to the section and slot signals.
        let process = owned(unsafe {
            OpenProcess(
                PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        })?;
        if crate::creation_time(process.as_raw_handle())? != birth {
            return Err(io::Error::other("Renderer lifetime changed"));
        }
        let duplicate = |handle: usize, rights: u32| -> io::Result<OwnedHandle> {
            if handle == 0 || handle > u32::MAX as usize {
                return Err(io::Error::other("Invalid transport handle"));
            }
            let mut copy = ptr::null_mut();
            if unsafe {
                DuplicateHandle(
                    process.as_raw_handle(),
                    handle as HANDLE,
                    GetCurrentProcess(),
                    &mut copy,
                    rights,
                    0,
                    0,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            owned(copy)
        };
        let section = duplicate(
            record["section"].as_u64().unwrap_or_default() as usize,
            SECTION_MAP_READ | SECTION_MAP_WRITE,
        )?;
        let view = View::map(&section)?;
        let h = view.header();
        if h.magic != MAGIC || h.birth != birth || h.session != identity {
            return Err(io::Error::other("Invalid capture section identity"));
        }
        let pair = |i: usize| -> io::Result<Signals> {
            let slot = &h.slots[i];
            Ok(Signals {
                gate: duplicate(slot.gate, SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE)?,
                // The Host connects through its own view even when
                // embedded beside the renderer. It wakes the event reader
                // on a signal or revocation before the next presentation.
                event: duplicate(slot.event, SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE)?,
            })
        };
        let signals = [pair(0)?, pair(1)?];
        let commands = duplicate(h.commands, SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE)?;
        let timings = timing::Mapping::connect(&record["timings"], h, duplicate).ok();
        Ok(Self {
            view,
            local: Default::default(),
            profile_id: Default::default(),
            signals,
            commands,
            _section: section,
            timings,
        })
    }
}

/// Read only the descriptor in the pinned private capture directory.
pub fn descriptor(dir: &Path) -> io::Result<Option<Value>> {
    let path = dir.join("ready.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let (_root, _pins) = crate::pin_profile(dir)?;
    // A reader can overlap the descriptor's initial publication.
    let input = match crate::pin(&path, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(32) => {
            return Ok(None);
        }
        result => result?,
    };
    crate::validate_private_handle(&input, &path)?;
    if input.metadata()?.len() > 4096 {
        return Err(io::Error::other("Oversized renderer identity"));
    }
    let ready: Value = serde_json::from_reader(input)?;
    Ok(Some(ready))
}

/// The publisher lives in the renderer. A successful acquisition transfers
/// exclusive ownership of one CPU response slot to the completion worker.
pub struct Publisher {
    channel: Arc<Channel>,
    _pins: Vec<File>,
}

impl Publisher {
    #[inline]
    fn first_requested(&self) -> Option<(usize, u64)> {
        self.scan_after_first(self.channel.slot(0).state.load(Acquire))
    }
    #[inline]
    fn scan_after_first(&self, first: u64) -> Option<(usize, u64)> {
        let slot = self.channel.slot(1);
        let second = slot.state.load(Acquire);
        if second < REQUESTED {
            return (first >= REQUESTED).then_some((0, first));
        }
        if second >= ARMED {
            // Bound the last opportunity which had no signal. If the
            // producer was preempted after stamping but before its CAS,
            // the next opportunity cannot falsely claim to be first.
            let boundary = timing::stamp();
            slot.observed
                .fetch_max(if boundary == 0 { u64::MAX } else { boundary }, AcqRel);
            return (first >= REQUESTED).then_some((0, first));
        }
        if second >= FIRED {
            return Some((1, second));
        }
        // A reader can publish both requests between the two loads.
        // Acquire the earlier posting after observing a possible successor.
        let first = self.channel.slot(0).state.load(Acquire);
        if first >= REQUESTED && first <= second {
            Some((0, first))
        } else {
            Some((1, second))
        }
    }
    #[cfg(test)]
    fn requested(&self) -> bool {
        self.presentation().requested()
    }
    pub fn open(renderer: &str) -> io::Result<Self> {
        let plan = crate::Plan::read()?;
        let dir = plan.state.join(format!("Capture-{}", plan.session));
        let expected = match renderer {
            "vulkan"
                if std::env::var_os("GATEKIT_CAPTURE_DIR").as_deref() == Some(dir.as_os_str()) =>
            {
                "bg3.exe"
            }
            "dx11" => "bg3_dx11.exe",
            _ => return Err(io::Error::other("Missing private renderer binding")),
        };
        if !plan.exe.ends_with(expected) {
            return Err(io::Error::other("Unexpected renderer executable"));
        }
        let pins = crate::hold_route(&dir)?;
        let mut channel = Channel::create(&plan.session)?;
        channel.profile_id = plan.startup.profile_id.into_boxed_str();
        if plan.startup.developer || plan.startup.frame_timing {
            channel.timings = timing::Mapping::create(channel.header()).ok();
        }
        let channel = Arc::new(channel);
        let record = channel.descriptor(&plan.session, renderer);
        let bytes = serde_json::to_vec(&record)?;
        crate::write_new(&dir.join("ready.json"), |file| file.write_all(&bytes))?;
        local::attach(&channel, renderer == "vulkan");
        Ok(Self {
            channel,
            _pins: pins,
        })
    }

    pub fn withdraw(&self, generation: u64) {
        if self
            .channel
            .header()
            .generation
            .compare_exchange(generation, 0, AcqRel, Acquire)
            .is_ok()
        {
            self.channel.revoke_event();
        }
    }

    pub fn unavailable(&self, format: u32) {
        self.channel
            .header()
            .unavailable
            .store(u64::from(format), Release);
        self.channel.header().generation.store(0, Release);
        self.channel.revoke_event();
    }

    /// Check both shared planes and the local request serial. A future
    /// reservation never consumes an earlier presentation. Each presentation
    /// can fulfill only one request.
    #[inline]
    pub fn presentation(&self) -> Presentation<'_> {
        let local = self.channel.local.pending();
        let request = self.first_requested();
        let mut entry = Presentation {
            channel: &self.channel,
            local,
            request,
            trigger: None,
        };
        if let Some((1, state)) = request
            && state >= FIRED
        {
            entry.request = None;
            entry.trigger = self.take_trigger(state);
        }
        entry
    }

    #[cold]
    fn take_trigger(&self, state: u64) -> Option<u64> {
        let slot = self.channel.slot(1);
        if !slot.transition(state, READING) {
            return None;
        }
        let source = state - FIRED;
        let boundary = timing::stamp();
        if slot.observed.load(Acquire) < source && source < boundary {
            slot.trigger.store(source, Release);
            Some(boundary)
        } else {
            self.channel.signal(1, FAILED);
            None
        }
    }
    #[cfg(any(test, feature = "fixtures"))]
    pub fn claim(&self, generation: u64, frame: u64) -> Option<Transfer> {
        self.presentation().claim(generation, frame, [0; 2])
    }
}

// Snapshot exactly once before staging or copying.
// A signal arriving inside this callback cannot select it retrospectively.
pub struct Presentation<'a> {
    channel: &'a Arc<Channel>,
    local: u64,
    request: Option<(usize, u64)>,
    trigger: Option<u64>,
}

impl Drop for Presentation<'_> {
    #[inline]
    fn drop(&mut self) {
        if self.trigger.is_some() {
            self.channel.signal(1, FAILED);
        }
    }
}

impl Presentation<'_> {
    #[inline]
    pub fn requested(&self) -> bool {
        self.local != 0
            || self.trigger.is_some()
            || self
                .request
                .is_some_and(|(_, due)| counter_time().is_ok_and(|t| t > 0 && due <= t as u64))
    }
    pub fn claim(mut self, generation: u64, frame: u64, size: [u32; 2]) -> Option<Transfer> {
        let h = self.channel.header();
        if h.generation.load(Relaxed) != generation {
            h.generation.store(generation, Release);
            self.channel.revoke_event();
            if self.trigger.is_some() {
                return None;
            }
        }
        let (index, qpc) = if let Some(boundary) = self.trigger.take() {
            (1, boundary as i64)
        } else if self.local != 0
            && self
                .request
                .is_none_or(|(_, due)| counter_time().is_ok_and(|t| t > 0 && due > t as u64))
        {
            // Explicit shared shots and triggered captures retain priority.
            let job = self.channel.local.claim(self.local, generation, size)?;
            return Some(Transfer {
                channel: Some(self.channel.clone()),
                destination: Destination::Local(job),
                size,
                serial: self.local,
                frame,
                generation,
                stamp: now_ms(),
                qpc: counter_time().ok()?,
                start: Instant::now(),
            });
        } else {
            let (index, due) = self.request?;
            let qpc = counter_time().ok()?;
            if qpc < 0 || due > qpc as u64 || !self.channel.slot(index).transition(due, READING) {
                return None;
            }
            (index, qpc)
        };
        let slot = self.channel.slot(index);
        let size = slot.size.load(Acquire);
        Some(Transfer {
            channel: Some(self.channel.clone()),
            destination: Destination::Shared(index),
            size: [(size >> 32) as u32, size as u32],
            serial: slot.serial.load(Acquire),
            frame,
            generation,
            stamp: now_ms(),
            qpc,
            start: Instant::now(),
        })
    }
}

enum Destination {
    Shared(usize),
    Local(local::Job),
}

pub struct Transfer {
    channel: Option<Arc<Channel>>,
    destination: Destination,
    pub size: [u32; 2],
    pub generation: u64,
    pub frame: u64,
    serial: u64,
    stamp: u64,
    qpc: i64,
    start: Instant,
}

impl Channel {
    fn wake(&self, index: usize) {
        unsafe {
            SetEvent(self.signals[index].event.as_raw_handle());
        }
    }
    fn revoke_event(&self) {
        let slot = self.slot(1);
        // The waiter rechecks the generation and epoch. Never chase a CAS
        // failure into a subsequent reservation by the same reader.
        let before = slot.state.load(Acquire);
        if before >= FIRED {
            slot.transition(before, FAILED);
            self.wake(1);
        } else if before == READING {
            self.wake(1);
        }
    }
    fn signal(&self, index: usize, status: u64) {
        let slot = self.slot(index);
        if slot.transition(READING, status) {
            self.wake(index);
        } else {
            slot.length.store(0, Release);
            slot.transition(CANCELLED, IDLE);
        }
    }
}

impl Transfer {
    /// Return the measured surface extent only on a failed request. The writer
    /// owns the slot until the release transition, just as for a complete image.
    pub fn decline_extent(mut self, [width, height]: [u32; 2]) {
        if let Destination::Shared(index) = self.destination
            && let Some(channel) = self.channel.as_ref()
        {
            channel
                .slot(index)
                .size
                .store((u64::from(width) << 32) | u64::from(height), Relaxed);
        }
        self.signal(FAILED);
    }

    #[cfg(test)]
    fn shared_index(&self) -> usize {
        match self.destination {
            Destination::Shared(index) => index,
            Destination::Local(_) => panic!("Expected a shared transfer"),
        }
    }

    fn signal(&mut self, status: u64) {
        if let Destination::Shared(index) = self.destination
            && let Some(channel) = self.channel.take()
        {
            channel.signal(index, status);
        }
    }

    /// The release store makes both the descriptor and the complete pixels
    /// visible together. A timed-out receiver can never reassign a live slot.
    pub fn finish(self, header: Value, pixels: &[u8]) -> io::Result<()> {
        if let Destination::Local(job) = &self.destination {
            let [w, h] = self.size;
            let stride = w as usize * 4;
            if stride * h as usize != pixels.len() {
                return Err(io::Error::other("Invalid local surface length"));
            }
            return job.finish(&self, &header, |row| &pixels[row * stride..][..stride]);
        }
        self.write(header, pixels.len(), |dst| unsafe {
            ptr::copy_nonoverlapping(pixels.as_ptr(), dst, pixels.len());
        })
    }

    /// Publish pixels from a mapped texture, skipping row padding.
    ///
    /// # Safety
    /// The mapping must stay readable for every row of the claimed extent
    /// until this call returns. It must not overlap the response plane.
    pub unsafe fn finish_pitched(
        self,
        header: Value,
        pixels: *const u8,
        pitch: usize,
    ) -> io::Result<()> {
        let [w, h] = self.size;
        let bytes = w as usize * 4;
        if pixels.is_null() || pitch < bytes || pitch > 1024 * 1024 || h > 8192 {
            return Err(io::Error::other("Invalid mapped texture stride"));
        }
        if let Destination::Local(job) = &self.destination {
            // The mapping contract covers each row, excluding any padding.
            return job.finish(&self, &header, |row| unsafe {
                std::slice::from_raw_parts(pixels.add(row * pitch), bytes)
            });
        }
        self.write(header, bytes * h as usize, |dst| unsafe {
            for y in 0..h as usize {
                ptr::copy_nonoverlapping(pixels.add(y * pitch), dst.add(y * bytes), bytes);
            }
        })
    }

    fn write(
        mut self,
        mut header: Value,
        length: usize,
        copy: impl FnOnce(*mut u8),
    ) -> io::Result<()> {
        let channel = self.channel.as_ref().unwrap();
        let h = channel.header();
        let Destination::Shared(index) = self.destination else {
            return Err(io::Error::other("Expected a shared capture slot"));
        };
        let slot = channel.slot(index);
        if slot.state.load(Acquire) != READING
            || h.generation.load(Acquire) != self.generation
            || self.qpc <= 0
        {
            return Err(io::Error::other("Retired renderer sample"));
        }
        if self.size.iter().any(|n| !(1..=8192).contains(n)) {
            return Err(io::Error::other("Invalid transfer dimensions"));
        }
        let count = self.size[0] as usize * self.size[1] as usize;
        if length > MAX_BYTES || count * 4 != length {
            return Err(io::Error::other("Invalid renderer payload length"));
        }
        header["size"] = json!(self.size);
        header["serial"] = json!(self.serial);
        header["surface_generation"] = json!(self.generation);
        header["frame"] = json!(self.frame);
        header["player_session"] = json!(format!("{:032x}", h.session));
        header["profile_id"] = json!(channel.profile_id);
        header["source_unix_ms"] = json!(self.stamp);
        header["source_qpc_100ns"] = json!(self.qpc);
        header["readback_us"] = json!(self.start.elapsed().as_micros());
        header["stage"] = json!("present");
        header["layers"] = json!("final game surface with UI");
        channel.view.commit(index, length)?;
        let copy_start = Instant::now();
        copy(channel.view.at(index, HEADER));
        header["copy_us"] = json!(copy_start.elapsed().as_micros());
        let metadata = serde_json::to_vec(&header)?;
        if metadata.len() > HEADER - START {
            return Err(io::Error::other("Oversized renderer metadata"));
        }
        // The reader owns neither region until the release transition below.
        unsafe {
            ptr::copy_nonoverlapping(
                metadata.as_ptr(),
                channel.view.at(index, START),
                metadata.len(),
            );
        }
        slot.length
            .store(((metadata.len() as u64) << 32) | length as u64, Relaxed);
        self.signal(COMPLETE);
        Ok(())
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        self.signal(FAILED);
    }
}

#[derive(Default)]
struct Preview {
    pixels: Vec<u8>,
    last_sample: i64,
}

pub struct Receiver(Arc<Channel>, std::sync::Mutex<Preview>);

// A Win32 mutex is owned by the thread that acquired it. Keep the next
// reader lease on the same capture worker through delivery or cancellation.
struct Lease {
    channel: Arc<Channel>,
    index: usize,
    _affinity: std::marker::PhantomData<*mut ()>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.slot().retire();
        unsafe {
            ReleaseMutex(self.signals().gate.as_raw_handle());
        }
    }
}

impl Lease {
    fn slot(&self) -> &Slot {
        self.channel.slot(self.index)
    }
    fn signals(&self) -> &Signals {
        &self.channel.signals[self.index]
    }
    fn acquire(channel: &Arc<Channel>, index: usize, timeout: u32) -> io::Result<Self> {
        let wait =
            unsafe { WaitForSingleObject(channel.signals[index].gate.as_raw_handle(), timeout) };
        Self::from_wait(channel, index, wait)
    }
    fn from_wait(channel: &Arc<Channel>, index: usize, wait: u32) -> io::Result<Self> {
        if !matches!(wait, WAIT_OBJECT_0 | WAIT_ABANDONED) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Renderer capture slot in use",
            ));
        }
        if wait == WAIT_ABANDONED {
            channel.slot(index).retire();
        }
        if channel.slot(index).state.load(Acquire) != IDLE {
            // Win32 can grant a recursive acquisition. The earlier lease
            // still owns that request and must not be retired here.
            unsafe {
                ReleaseMutex(channel.signals[index].gate.as_raw_handle());
            }
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Previous transfer has not retired",
            ));
        }
        Ok(Self {
            channel: channel.clone(),
            index,
            _affinity: std::marker::PhantomData,
        })
    }
    fn request(&self, extent: u64, due: i64) -> u64 {
        let header = self.channel.header();
        let serial = header.next.fetch_add(1, AcqRel).wrapping_add(1);
        let slot = self.slot();
        header.extent.store(extent, Release);
        slot.serial.store(serial, Relaxed);
        slot.length.store(0, Relaxed);
        slot.size.store(extent, Relaxed);
        slot.state.store((due as u64).max(REQUESTED), Release);
        serial
    }
    fn wait(&self, next: &mut Reservation, until: Instant) -> io::Result<()> {
        let event = self.signals().event.as_raw_handle();
        loop {
            match self.slot().state.load(Acquire) {
                COMPLETE => return Ok(()),
                FAILED => {
                    return Err(io::Error::other(
                        "Renderer declined or lost the requested image",
                    ));
                }
                _ => {}
            }
            let remaining = until.saturating_duration_since(Instant::now()).as_millis() as u32;
            let status = if remaining == 0 {
                WAIT_TIMEOUT
            } else if let Reservation::Pending(plan) = *next {
                // Wait only while the current transfer is outstanding. With
                // bWaitAll=false the first signalled handle wins a tie. An
                // auto-reset event left over from an earlier transfer only
                // causes the state check above to run again.
                let handles = [event, self.other_gate()];
                match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, remaining) } {
                    w if w == WAIT_OBJECT_0 + 1 || w == WAIT_ABANDONED + 1 => {
                        *next = plan.granted(self, w - 1, "reader_released");
                        continue;
                    }
                    WAIT_FAILED => {
                        *next = Reservation::Skip("invalid_gate");
                        continue;
                    }
                    status => status,
                }
            } else {
                unsafe { WaitForSingleObject(event, remaining) }
            };
            if status != WAIT_OBJECT_0 {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "No eligible renderer frame",
                ));
            }
        }
    }
    fn other_gate(&self) -> HANDLE {
        self.channel.signals[1 - self.index].gate.as_raw_handle()
    }
    // No writer may touch a completed or idle plane under this lease.
    // Tie the pixel slice to the lease, including scoped decoder workers.
    fn sample(
        &self,
        serial: u64,
        earliest: i64,
        now: i64,
        generation: u64,
        size: [u32; 2],
    ) -> io::Result<(Value, &[u8])> {
        let length = self.slot().length.load(Acquire);
        let (metadata, count) = ((length >> 32) as usize, length as u32 as usize);
        let [w, h] = size;
        if metadata > HEADER - START || count > MAX_BYTES || w as usize * h as usize * 4 != count {
            return Err(io::Error::other("Invalid shared frame bounds"));
        }
        let view = &self.channel.view;
        view.commit(self.index, count)?;
        let info: Value = serde_json::from_slice(unsafe {
            std::slice::from_raw_parts(view.at(self.index, START), metadata)
        })?;
        if info["serial"] != serial
            || info["size"] != json!(size)
            || info["surface_generation"] != generation
            || self.channel.header().generation.load(Acquire) != generation
            || info["frame"].as_u64().unwrap_or_default() == 0
            || info["source_qpc_100ns"]
                .as_i64()
                .is_none_or(|q| q < earliest || q > now)
        {
            return Err(io::Error::other("Stale or foreign renderer response"));
        }
        let pixels = unsafe { std::slice::from_raw_parts(view.at(self.index, HEADER), count) };
        Ok((info, pixels))
    }
}

struct Reserved {
    lease: Lease,
    when: Instant,
    earliest: i64,
    generation: u64,
    serial: u64,
}

#[derive(Clone, Copy)]
struct Plan {
    extent: u64,
    when: Instant,
    closes: Option<Instant>,
    due: i64,
    generation: u64,
}
enum Reservation {
    Skip(&'static str),
    Pending(Plan),
    Booked(Reserved, &'static str),
}
impl Plan {
    fn post(
        lease: &Lease,
        when: Option<Instant>,
        closes: Option<Instant>,
        earliest: i64,
        extent: u64,
        generation: u64,
    ) -> Reservation {
        let Some(when) = when else {
            return Reservation::Skip("no_successor");
        };
        if closes.is_some_and(|deadline| Instant::now() >= deadline) {
            return Reservation::Skip("expired_successor");
        }
        let delta = when.saturating_duration_since(Instant::now());
        if delta > PREVIEW_PERIOD {
            return Reservation::Skip("outside_horizon");
        }
        let Some(due) = counter_time()
            .ok()
            .and_then(|qpc| qpc.checked_add(delta.as_nanos().div_ceil(100) as i64))
        else {
            return Reservation::Skip("clock_unavailable");
        };
        let plan = Self {
            extent,
            when,
            closes,
            due: due.max(earliest.saturating_add(1)),
            generation,
        };
        match unsafe { WaitForSingleObject(lease.other_gate(), 0) } {
            WAIT_TIMEOUT => Reservation::Pending(plan),
            w => plan.granted(lease, w, "immediate"),
        }
    }
    fn granted(self, current: &Lease, wait: u32, reason: &'static str) -> Reservation {
        if !matches!(wait, WAIT_OBJECT_0 | WAIT_ABANDONED) {
            return Reservation::Skip("invalid_gate");
        }
        let Ok(lease) = Lease::from_wait(&current.channel, 1 - current.index, wait) else {
            return Reservation::Skip("transfer_retiring");
        };
        // A delayed grant still owns the mutex (possibly abandoned).
        // Release that ownership even when its target slot just elapsed.
        if self.closes.is_some_and(|end| Instant::now() >= end) {
            return Reservation::Skip("expired_successor");
        }
        let serial = lease.request(self.extent, self.due);
        Reservation::Booked(
            Reserved {
                lease,
                when: self.when,
                generation: self.generation,
                earliest: self.due,
                serial,
            },
            if wait == WAIT_ABANDONED {
                "abandoned_reader"
            } else {
                reason
            },
        )
    }
}
impl Reservation {
    fn outcome(self) -> (Option<Reserved>, &'static str) {
        match self {
            Self::Skip(reason) => (None, reason),
            Self::Pending(_) => (None, "reader_busy"),
            Self::Booked(lease, reason) => (Some(lease), reason),
        }
    }
}

#[derive(Default)]
pub struct Advance(Option<Reserved>);
impl Advance {
    pub fn cancel(&mut self) {
        self.0 = None;
    }

    pub fn expiry(&self) -> Option<Duration> {
        self.0
            .as_ref()
            .map(|r| (r.when + RESPONSE_LIMIT).saturating_duration_since(Instant::now()))
    }
}

pub enum Read<'a> {
    Shot,
    Event(&'a Event),
    Preview,
    Series(Schedule, &'a mut Advance),
}

impl Receiver {
    /// The last requested dimensions are a hint only. A producer must
    /// still match both dimensions against the current presentation.
    pub fn extent_hint(&self) -> Option<[i32; 2]> {
        let size = self.0.header().extent.load(Acquire);
        let (w, h) = ((size >> 32) as u32, size as u32);
        ((1..=8192).contains(&w)
            && (1..=8192).contains(&h)
            && w as usize * h as usize <= MAX_BYTES / 4)
            .then_some([w as i32, h as i32])
    }

    pub fn reason(&self) -> Option<String> {
        let format = self.0.header().unavailable.load(Acquire);
        (format != 0 && !self.active())
            .then(|| format!("Unverified DXGI surface format {format} or color space"))
    }
    /// The process ID, creation time and renderer come from the caller's
    /// independently verified process handle, never the descriptor itself.
    pub fn open(
        pid: u32,
        created: u64,
        session: &str,
        renderer: &str,
        record: &Value,
    ) -> io::Result<Self> {
        Channel::connect(pid, created, session, renderer, record)
            .map(|channel| Self(Arc::new(channel), Default::default()))
    }
    pub fn active(&self) -> bool {
        self.0.header().generation.load(Acquire) != 0
    }

    pub fn with_pixels<T>(
        &self,
        w: u32,
        h: u32,
        mut read: Read<'_>,
        convert: impl FnOnce(&[u8], Value) -> io::Result<T>,
    ) -> io::Result<T> {
        if !(1..=8192).contains(&w)
            || !(1..=8192).contains(&h)
            || w as usize * h as usize > MAX_BYTES / 4
        {
            return Err(io::Error::other("Invalid renderer request dimensions"));
        }
        if let Read::Event(event) = read {
            return event.pixels(self, w, h, convert);
        }
        let mut buffer = self
            .1
            .try_lock()
            .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "Capture decoder busy"))?;
        let waiting = Instant::now();
        let c = &self.0;
        let header = c.header();
        let period = PREVIEW_PERIOD;
        let preview = matches!(read, Read::Preview);
        let reserved = match &mut read {
            Read::Series(schedule, advance) => advance
                .0
                .take()
                .filter(|r| r.when == schedule.when && Arc::ptr_eq(c, &r.lease.channel)),
            _ => None,
        };
        let prefetched = reserved.is_some();
        // A timed sequence may finish while the previous copy is still
        // in flight. Drain an already claimed last slot, never request a
        // new presentation for a sampling interval that has ended.
        if matches!(&read, Read::Series(s,_) if s.drain_only)
            && reserved
                .as_ref()
                .is_none_or(|r| r.lease.slot().state.load(Acquire) >= REQUESTED)
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Scheduled interval ended before presentation",
            ));
        }
        let (lease, previous) = if let Some(r) = reserved {
            (r.lease, Some((r.generation, r.serial, r.earliest)))
        } else if matches!(read, Read::Shot) {
            // A parked recording or a preview on another client must not
            // monopolize both planes when a user needs a fresh shot.
            (
                Lease::acquire(c, 0, 0)
                    .or_else(|_| Lease::acquire(c, 1, 0))
                    .or_else(|_| Lease::acquire(c, 0, 1000))?,
                None,
            )
        } else {
            (
                Lease::acquire(
                    c,
                    0,
                    if preview {
                        period.as_millis() as u32
                    } else {
                        1000
                    },
                )?,
                None,
            )
        };
        let generation = header.generation.load(Acquire);
        if generation == 0 {
            return Err(io::Error::other("Renderer surface unavailable"));
        }
        let after = counter_time()?;
        let queued = waiting.elapsed();
        let slot = lease.slot();
        let recent = if preview && slot.length.load(Acquire) != 0 {
            // Only the incident observer can reuse an earlier, fresh frame.
            let since = (after - (period.as_nanos() / 100) as i64)
                .max(buffer.last_sample.saturating_add(1));
            lease
                .sample(slot.serial.load(Acquire), since, after, generation, [w, h])
                .ok()
        } else {
            None
        };
        let reused = recent.is_some();
        let (mut info, pixels) = if let Some(sample) = recent {
            sample
        } else {
            let extent = (u64::from(w) << 32) | u64::from(h);
            let (serial, earliest) = if let Some((expected, serial, earliest)) = previous {
                if generation != expected || slot.size.load(Acquire) != extent {
                    return Err(io::Error::other(
                        "Renderer changed during scheduled readback",
                    ));
                }
                (serial, earliest)
            } else {
                if let Read::Series(schedule, _) = &read
                    && schedule
                        .closes(schedule.when)
                        .is_some_and(|end| Instant::now() >= end)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "Capture slot elapsed while waiting for a reader",
                    ));
                }
                (lease.request(extent, after), after)
            };
            // The incident observer may be copying the preceding frame
            // under the other mutex. Its release can overlap this read.
            let until = Instant::now() + RESPONSE_LIMIT;
            let (when, closes) = match &read {
                Read::Series(schedule, _) => (
                    schedule.next,
                    schedule.next.and_then(|next| schedule.closes(next)),
                ),
                _ => (None, None),
            };
            let mut next = Plan::post(&lease, when, closes, earliest, extent, generation);
            if let Err(error) = lease.wait(&mut next, until) {
                if slot.state.load(Acquire) == FAILED {
                    let observed = slot.size.load(Acquire);
                    if observed != extent {
                        return Err(io::Error::other(format!(
                            "Renderer surface {}x{} differs from requested {}x{}",
                            observed >> 32,
                            observed as u32,
                            w,
                            h
                        )));
                    }
                }
                return Err(error);
            }
            let (mut info, pixels) =
                lease.sample(serial, earliest, counter_time()?, generation, [w, h])?;
            info["eligible_qpc_100ns"] = json!(earliest);
            info["wait_present_us"] =
                json!((info["source_qpc_100ns"].as_i64().unwrap() - earliest) / 10);
            if let Read::Series(_, advance) = read {
                let (next, reason) = next.outcome();
                info["next_reserved"] = json!(next.is_some());
                info["reservation_reason"] = json!(reason);
                advance.0 = next;
            }
            (info, pixels)
        };
        info["transport_slot"] = json!(lease.index);
        info["prefetched"] = json!(prefetched);
        info["transport_queue_us"] = json!(queued.as_micros());
        info["transport_us"] = json!(waiting.elapsed().as_micros());
        if preview {
            let copying = Instant::now();
            buffer.pixels.clear();
            buffer.pixels.extend_from_slice(pixels);
            buffer.last_sample = info["source_qpc_100ns"].as_i64().unwrap();
            info["shared_sample"] = json!(reused);
            drop(lease);
            info["consumer_copy_us"] = json!(copying.elapsed().as_micros());
            convert(&buffer.pixels, info)
        } else {
            info["consumer_copy_us"] = json!(0);
            convert(pixels, info)
        }
    }
    #[cfg(any(test, feature = "fixtures"))]
    pub fn read(&self, w: u32, h: u32, preview: bool) -> io::Result<(Vec<u8>, Value)> {
        self.with_pixels(
            w,
            h,
            if preview { Read::Preview } else { Read::Shot },
            |data, info| Ok((data.to_vec(), info)),
        )
    }
}

#[cfg(test)]
pub(super) fn test_pair() -> io::Result<(Publisher, Receiver)> {
    let id = "0123456789abcdef0123456789abcdef";
    let mut channel = Channel::create(id)?;
    channel.profile_id = "aa-bb".into();
    let channel = Arc::new(channel);
    let receiver = Receiver(
        Arc::new(Channel::connect(
            std::process::id(),
            channel.header().birth,
            id,
            "dx11",
            &channel.descriptor(id, "dx11"),
        )?),
        Default::default(),
    );
    Ok((
        Publisher {
            channel,
            _pins: Vec::new(),
        },
        receiver,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn claim(publisher: &Publisher, frame: u64) -> Transfer {
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(value) = publisher.claim(1, frame) {
                return value;
            }
            assert!(Instant::now() < until, "No reservation for frame {frame}");
            thread::yield_now();
        }
    }

    #[test]
    fn a_declined_extent_reports_both_sizes_without_reusing_the_failed_slot() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        thread::scope(|scope| {
            scope.spawn(|| {
                claim(&publisher, 2).decline_extent([3840, 2160]);
                claim(&publisher, 3).finish(json!({}), &[9; 8]).unwrap();
            });
            let error = reader.read(1942, 1136, false).unwrap_err();
            assert_eq!(
                error.to_string(),
                "Renderer surface 3840x2160 differs from requested 1942x1136"
            );
            assert_eq!(reader.read(2, 1, false)?.0, [9; 8]);
            Ok(())
        })
    }

    #[test]
    fn two_requests_posted_mid_scan_cannot_reverse_delivery_order() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        let first = Lease::acquire(&reader.0, 0, 0)?;
        let second = Lease::acquire(&reader.0, 1, 0)?;
        let extent = (2u64 << 32) | 1;
        let prior = publisher.channel.slot(0).state.load(Acquire);
        assert_eq!(prior, IDLE);
        first.request(extent, 123);
        second.request(extent, 124);
        assert_eq!(publisher.scan_after_first(prior), Some((0, 123)));
        let current = claim(&publisher, 2);
        assert_eq!(current.shared_index(), 0);
        assert_eq!(publisher.first_requested(), Some((1, 124)));
        current.finish(json!({}), &[2; 8])?;
        Ok(())
    }

    #[test]
    fn expired_backlog_releases_the_reader_without_requesting_a_late_image() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        let current = Lease::acquire(&reader.0, 1, 0)?;
        let extent = (2u64 << 32) | 1;
        let closed = Instant::now();
        let due = counter_time()?;
        let plan = Plan {
            extent,
            when: closed,
            closes: Some(closed),
            due,
            generation: 1,
        };
        assert_eq!(
            Plan::post(&current, Some(closed), Some(closed), due, extent, 1)
                .outcome()
                .1,
            "expired_successor"
        );
        let acquired = unsafe { WaitForSingleObject(current.other_gate(), 0) };
        assert_eq!(acquired, WAIT_OBJECT_0);
        assert_eq!(
            plan.granted(&current, acquired, "reader_released")
                .outcome()
                .1,
            "expired_successor"
        );
        drop(current);
        // A second thread would fail to acquire the gate if the delayed
        // grant leaked a recursive mutex acquisition on this thread.
        thread::scope(|scope| {
            scope
                .spawn(|| Lease::acquire(&reader.0, 0, 0).map(drop))
                .join()
                .unwrap()
        })?;
        let mut advance = Advance::default();
        let schedule = Schedule {
            when: closed,
            next: None,
            drain_only: false,
            bounds: Some((Duration::from_secs(1), closed)),
        };
        let error = reader
            .with_pixels(2, 1, Read::Series(schedule, &mut advance), |_, _| Ok(()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(publisher.first_requested().is_none());
        Ok(())
    }
    #[test]
    fn reader_release_or_abandonment_during_readback_grants_a_successor() -> io::Result<()> {
        for abandon in [false, true] {
            let (publisher, reader) = test_pair()?;
            assert!(publisher.claim(1, 1).is_none());
            let extent = (2u64 << 32) | 1;
            let current = Lease::acquire(&reader.0, 1, 0)?;
            let earliest = counter_time()?;
            current.request(extent, earliest);
            let transfer = claim(&publisher, 2);
            let barrier = std::sync::Barrier::new(2);
            let next = thread::scope(|scope| {
                let observer = scope.spawn(|| {
                    let lease = Lease::acquire(&reader.0, 0, 0).unwrap();
                    barrier.wait();
                    barrier.wait();
                    if abandon {
                        lease.request(extent, i64::MAX);
                        std::mem::forget(lease);
                    }
                });
                barrier.wait();
                let mut pending =
                    Plan::post(&current, Some(Instant::now()), None, earliest, extent, 1);
                barrier.wait();
                observer.join().unwrap();
                assert!(matches!(pending, Reservation::Pending(_)));
                // Neither transfer can finish unless the signal on
                // the other plane is handled during the current wait.
                scope.spawn(|| {
                    let second = claim(&publisher, 3);
                    second.finish(json!({}), &[3; 8]).unwrap();
                    transfer.finish(json!({}), &[2; 8]).unwrap();
                });
                current.wait(&mut pending, Instant::now() + RESPONSE_LIMIT)?;
                Ok::<_, io::Error>(pending)
            })?;
            let (slot, reason) = next.outcome();
            assert_eq!(
                reason,
                if abandon {
                    "abandoned_reader"
                } else {
                    "reader_released"
                }
            );
            let reserved = slot.unwrap();
            assert_eq!(reserved.lease.index, 0);
            assert_eq!(
                reserved
                    .lease
                    .sample(
                        reserved.serial,
                        reserved.earliest,
                        counter_time()?,
                        1,
                        [2, 1]
                    )?
                    .1,
                &[3; 8]
            );
            drop(reserved);
            drop(current);
            for i in 0..2 {
                assert_eq!(reader.0.slot(i).state.load(Acquire), IDLE);
                drop(Lease::acquire(&reader.0, i, 0)?);
            }
        }
        Ok(())
    }

    #[test]
    fn completion_and_deadline_take_priority_over_the_other_gate() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        let extent = (2u64 << 32) | 1;
        for complete in [true, false] {
            let lease = Lease::acquire(&reader.0, 0, 0)?;
            let due = counter_time()?;
            lease.request(extent, due);
            let transfer = claim(&publisher, 2);
            let mut next = Reservation::Pending(Plan {
                extent,
                when: Instant::now(),
                closes: None,
                due,
                generation: 1,
            });
            if complete {
                // Both handles are signalled. A ready frame leaves the
                // released plane available to another waiting reader.
                transfer.finish(json!({}), &[1; 8])?;
                lease.wait(&mut next, Instant::now() + RESPONSE_LIMIT)?;
                drop(lease);
            } else {
                let error = lease.wait(&mut next, Instant::now()).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                drop(lease);
                assert_eq!(reader.0.slot(0).state.load(Acquire), CANCELLED);
                assert!(transfer.finish(json!({}), &[2; 8]).is_err());
            }
            assert_eq!(next.outcome().1, "reader_busy");
            assert_eq!(reader.0.slot(0).state.load(Acquire), IDLE);
            assert_eq!(reader.0.slot(1).state.load(Acquire), IDLE);
            assert!(publisher.claim(1, 3).is_none());
        }
        Ok(())
    }
    #[test]
    fn a_shared_preview_can_decode_while_a_still_and_a_series_use_both_planes() -> io::Result<()> {
        let (publisher, series) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        let descriptor = publisher.channel.descriptor(ID, "dx11");
        let connect = || -> io::Result<Receiver> {
            let channel = Channel::connect(
                std::process::id(),
                publisher.channel.header().birth,
                ID,
                "dx11",
                &descriptor,
            )?;
            Ok(Receiver(Arc::new(channel), Default::default()))
        };
        let observer = connect()?;
        let still = connect()?;
        let when = Instant::now();
        let mut next = Advance::default();
        let second = thread::scope(|scope| {
            let owner = scope.spawn(|| {
                let first = claim(&publisher, 2);
                let second = claim(&publisher, 3);
                first.finish(json!({}), &[2; 8]).unwrap();
                second
            });
            series.with_pixels(
                2,
                1,
                Read::Series(
                    Schedule {
                        when,
                        next: Some(when),
                        drain_only: false,
                        bounds: None,
                    },
                    &mut next,
                ),
                |_, header| {
                    assert_eq!(header["reservation_reason"], "immediate");
                    Ok(())
                },
            )?;
            Ok::<_, io::Error>(owner.join().unwrap())
        })?;
        assert_eq!(second.shared_index(), 1);
        observer.with_pixels(2, 1, Read::Preview, |preview, header| {
            assert_eq!(header["frame"], 2);
            assert_eq!(header["shared_sample"], true);
            thread::scope(|scope| {
                let shot = scope.spawn(|| still.read(2, 1, false));
                let third = claim(&publisher, 4);
                assert_eq!(third.shared_index(), 0);
                third.finish(json!({}), &[4; 8])?;
                let (pixels, meta) = shot.join().unwrap()?;
                assert_eq!(meta["frame"], 4);
                assert_eq!(pixels, [4; 8]);
                Ok::<_, io::Error>(())
            })?;
            // The overwritten plane cannot alter the preview in progress.
            assert_eq!(preview, &[2; 8]);
            second.finish(json!({}), &[3; 8])
        })?;
        series.with_pixels(
            2,
            1,
            Read::Series(
                Schedule {
                    when,
                    next: None,
                    drain_only: true,
                    bounds: None,
                },
                &mut next,
            ),
            |pixels, header| {
                assert_eq!(pixels, &[3; 8]);
                assert_eq!(header["frame"], 3);
                assert_eq!(header["reservation_reason"], "no_successor");
                Ok(())
            },
        )?;
        assert!(next.0.is_none());
        assert!(!publisher.requested());
        Ok(())
    }

    #[test]
    fn a_second_process_reads_both_planes_and_abandons_a_claimed_request() -> io::Result<()> {
        use std::{
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };
        const CHILD: &str = "GATEKIT_CAPTURE_READER_TEST";
        if std::env::var_os(CHILD).is_some() {
            // The parent supplies only its test descriptor on a private pipe.
            let desc: Value = serde_json::from_reader(std::io::stdin().lock())?;
            let channel = Channel::connect(
                desc["pid"].as_u64().unwrap() as u32,
                desc["birth"].as_u64().unwrap(),
                ID,
                "dx11",
                &desc,
            )?;
            let reader = Receiver(Arc::new(channel), Default::default());
            let mut advance = Advance::default();
            let when = Instant::now();
            for number in 2..=3 {
                let schedule = Schedule {
                    when,
                    next: Some(when),
                    drain_only: false,
                    bounds: None,
                };
                reader.with_pixels(
                    2,
                    1,
                    Read::Series(schedule, &mut advance),
                    |pixels, info| {
                        assert_eq!(info["frame"], number);
                        assert_eq!(pixels, &[number as u8; 8]);
                        Ok(())
                    },
                )?;
            }
            let end = Instant::now() + Duration::from_secs(2);
            while reader.0.slot(0).state.load(Acquire) != READING {
                assert!(
                    Instant::now() < end,
                    "Parent never claimed the last reservation"
                );
                thread::yield_now();
            }
            // Simulate a disappearing reader. Process teardown closes its
            // handles without a successful ReleaseMutex on this thread.
            std::mem::forget(advance);
            return Ok(());
        }
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        let mut child=Command::new(std::env::current_exe()?)
            .env(CHILD,"1")
            .stdin(Stdio::piped())
            .creation_flags(0x08000000)
            .args(["--exact","capture::transport::tests::a_second_process_reads_both_planes_and_abandons_a_claimed_request","--nocapture"])
            .spawn()?;
        serde_json::to_writer(
            child.stdin.take().unwrap(),
            &publisher.channel.descriptor(ID, "dx11"),
        )?;
        let first = claim(&publisher, 2);
        let second = claim(&publisher, 3);
        second.finish(json!({}), &[3; 8])?;
        first.finish(json!({}), &[2; 8])?;
        let orphan = claim(&publisher, 4);
        assert!(child.wait()?.success());
        assert_eq!(orphan.shared_index(), 0);
        assert_eq!(reader.0.slot(0).state.load(Acquire), READING);
        assert!(Lease::acquire(&reader.0, 0, 0).is_err());
        assert_eq!(reader.0.slot(0).state.load(Acquire), CANCELLED);
        assert!(orphan.finish(json!({}), &[4; 8]).is_err());
        assert_eq!(reader.0.slot(0).state.load(Acquire), IDLE);
        drop(Lease::acquire(&reader.0, 0, 0)?);
        Ok(())
    }

    #[test]
    fn a_scheduled_successor_can_complete_before_the_previous_readback() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        thread::scope(|scope| {
            scope.spawn(|| {
                let one = claim(&publisher, 2);
                // The first request has not published anything. A serial
                // transport could never accept the next presentation here.
                let two = claim(&publisher, 3);
                assert_ne!(one.shared_index(), two.shared_index());
                assert!(two.serial > one.serial);
                assert!(publisher.claim(1, 4).is_none());
                two.finish(json!({}), &[22; 8]).unwrap();
                one.finish(json!({}), &[11; 8]).unwrap();
            });
            let mut advance = Advance::default();
            let when = Instant::now();
            for (index, first) in [true, false].into_iter().enumerate() {
                let request = Read::Series(
                    Schedule {
                        when,
                        drain_only: !first,
                        next: first.then_some(when),
                        bounds: None,
                    },
                    &mut advance,
                );
                reader.with_pixels(2, 1, request, |pixels, meta| {
                    assert_eq!(pixels, if first { &[11; 8] } else { &[22; 8] });
                    assert_eq!(meta["transport_slot"], index);
                    assert_eq!(meta["prefetched"], !first);
                    assert_eq!(meta["frame"], 2 + index);
                    assert_eq!(meta["profile_id"], "aa-bb");
                    assert_eq!(meta["player_session"], ID);
                    assert!(
                        meta["source_qpc_100ns"].as_u64() >= meta["eligible_qpc_100ns"].as_u64()
                    );
                    Ok(())
                })?;
            }
            assert!(advance.0.is_none());
            Ok::<_, io::Error>(())
        })?;
        for slot in &publisher.channel.header().slots {
            assert_eq!(slot.state.load(Acquire), IDLE);
        }
        Ok(())
    }

    #[test]
    fn a_future_reservation_never_claims_an_early_frame_or_blocks_a_shot() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        let lease = Lease::acquire(&reader.0, 0, 0)?;
        lease.request(2u64 << 32 | 1, i64::MAX);
        assert!(!publisher.requested());
        assert!(publisher.claim(1, 2).is_none());
        thread::scope(|scope| {
            let shot = scope.spawn(|| reader.read(2, 1, false));
            let transfer = claim(&publisher, 3);
            assert_eq!(transfer.shared_index(), 1);
            transfer.finish(json!({}), &[55; 8])?;
            let (pixels, meta) = shot.join().unwrap()?;
            assert_eq!(meta["frame"], 3);
            assert_eq!(pixels, [55; 8]);
            Ok::<_, io::Error>(())
        })?;
        assert_eq!(lease.slot().state.load(Acquire), i64::MAX as u64);
        drop(lease);
        assert_eq!(reader.0.slot(0).state.load(Acquire), IDLE);
        Ok(())
    }

    #[test]
    fn cancellation_does_not_make_a_second_plane_writable_while_its_transfer_is_live()
    -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        let mut advance = Advance::default();
        let when = Instant::now();
        let outstanding = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let one = claim(&publisher, 2);
                let two = claim(&publisher, 3);
                one.finish(json!({}), &[3; 8]).unwrap();
                two
            });
            reader.with_pixels(
                2,
                1,
                Read::Series(
                    Schedule {
                        when,
                        drain_only: false,
                        next: Some(when),
                        bounds: None,
                    },
                    &mut advance,
                ),
                |_, _| Ok(()),
            )?;
            Ok::<_, io::Error>(worker.join().unwrap())
        })?;
        assert_eq!(outstanding.shared_index(), 1);
        let second = reader.0.slot(1);
        assert_eq!(second.state.load(Acquire), READING);
        assert!(Lease::acquire(&reader.0, 1, 0).is_err());
        assert_eq!(second.state.load(Acquire), READING);
        advance.cancel();
        assert_eq!(second.state.load(Acquire), CANCELLED);
        assert!(Lease::acquire(&reader.0, 1, 0).is_err());
        assert!(outstanding.finish(json!({}), &[3; 8]).is_err());
        assert_eq!(second.state.load(Acquire), IDLE);
        assert_eq!(second.length.load(Acquire), 0);
        Ok(())
    }

    #[test]
    fn withdrawal_invalidates_a_fully_written_lookahead_sample() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        let mut advance = Advance::default();
        let when = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                let one = claim(&publisher, 2);
                let two = claim(&publisher, 3);
                one.finish(json!({}), &[1; 8]).unwrap();
                two.finish(json!({}), &[2; 8]).unwrap();
            });
            reader.with_pixels(
                2,
                1,
                Read::Series(
                    Schedule {
                        when,
                        drain_only: false,
                        next: Some(when),
                        bounds: None,
                    },
                    &mut advance,
                ),
                |_, _| Ok(()),
            )
        })?;
        publisher.withdraw(1);
        assert!(publisher.claim(2, 4).is_none());
        let request = Read::Series(
            Schedule {
                when,
                next: None,
                drain_only: false,
                bounds: None,
            },
            &mut advance,
        );
        let error = reader
            .with_pixels(2, 1, request, |_, _| -> io::Result<()> {
                panic!("Retired sample decoded")
            })
            .unwrap_err();
        assert!(error.to_string().contains("Renderer changed"));
        assert!(advance.0.is_none());
        assert_eq!(reader.0.slot(1).state.load(Acquire), IDLE);
        Ok(())
    }

    #[test]
    #[ignore = "release-only idle and 4K IPC timing, no GPU or presentation"]
    fn idle_and_4k_transfer_cost() -> io::Result<()> {
        use std::hint::black_box;
        let (publisher, reader) = test_pair()?;
        assert!(publisher.claim(1, 1).is_none());
        let mut dx = Vec::new();
        let mut vk = Vec::new();
        let loops = 1_000_000;
        for repeat in 0..=20 {
            for poll in [repeat % 2 == 0, repeat % 2 != 0] {
                let start = Instant::now();
                if poll {
                    for _ in 0..loops {
                        black_box(publisher.requested());
                    }
                } else {
                    for frame in 1..=loops {
                        black_box(publisher.claim(1, frame));
                    }
                }
                let elapsed = start.elapsed().as_nanos() as f64 / loops as f64;
                if repeat != 0 {
                    if poll {
                        dx.push(elapsed)
                    } else {
                        vk.push(elapsed)
                    }
                }
            }
        }
        for (label, mut values) in [("DX11 request test", dx), ("Vulkan idle claim", vk)] {
            values.sort_by(f64::total_cmp);
            println!(
                "{label} ns/call p50 {:.3} p95 {:.3} max {:.3}",
                values[9], values[18], values[19]
            );
        }
        let pixels = vec![128; 3840 * 2160 * 4];
        let mut samples = Vec::new();
        let mut advance = Advance::default();
        let when = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                for frame in 1..=22 {
                    claim(&publisher, frame).finish(json!({}), &pixels).unwrap();
                }
            });
            for i in 1..=22 {
                let schedule = Schedule {
                    when,
                    next: (i != 22).then_some(when),
                    drain_only: false,
                    bounds: None,
                };
                reader.with_pixels(
                    3840,
                    2160,
                    Read::Series(schedule, &mut advance),
                    |data, meta| {
                        assert_eq!(meta["frame"], i);
                        assert_eq!(meta["transport_slot"], (i - 1) % 2);
                        assert_eq!(data.len(), pixels.len());
                        assert_eq!(data.last(), pixels.last());
                        samples.push(meta["copy_us"].as_u64().unwrap());
                        Ok(())
                    },
                )?;
            }
            Ok::<_, io::Error>(())
        })?;
        println!(
            "First 4K IPC copies per slot in us {} {}",
            samples[0], samples[1]
        );
        samples[2..].sort_unstable();
        println!(
            "Warm 4K IPC copy us p50 {} p95 {} max {}",
            samples[11], samples[20], samples[21]
        );
        Ok(())
    }

    #[test]
    fn idle_and_first_still_commit_only_the_required_pages() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        let view = &publisher.channel.view;
        let state = |index| {
            let mut page = MEMORY_BASIC_INFORMATION::default();
            let len = size_of_val(&page);
            assert_eq!(
                unsafe { VirtualQuery(view.at(index, HEADER).cast(), &mut page, len) },
                len
            );
            page.State
        };
        assert_eq!(state(0), MEM_RESERVE);
        assert_eq!(state(1), MEM_RESERVE);
        assert_eq!(state(2), MEM_RESERVE);
        let slot = publisher.channel.slot(1);
        for frame in 1..=256 {
            assert!(publisher.claim(1, frame).is_none());
            assert!(!publisher.presentation().requested());
        }
        assert_eq!(slot.observed.load(Acquire), 0);
        assert_eq!(slot.trigger.load(Acquire), 0);
        assert_eq!(state(2), MEM_RESERVE);
        assert_eq!(view.committed[0].load(Acquire), HEADER);
        assert_eq!(view.committed[1].load(Acquire), 0);
        thread::scope(|scope| {
            scope.spawn(|| claim(&publisher, 257).finish(json!({}), &[0; 8]).unwrap());
            reader.read(2, 1, false)
        })?;
        assert_eq!(state(0), MEM_COMMIT);
        assert_eq!(state(1), MEM_RESERVE);
        assert_eq!(view.committed[0].load(Acquire), HEADER + 8);
        assert_eq!(view.committed[1].load(Acquire), 0);
        assert!(view.commit(1, MAX_BYTES + 1).is_err());
        Ok(())
    }

    #[test]
    fn preview_rejects_stale_or_retired_pixels_and_user_shots_always_advance() -> io::Result<()> {
        let (publisher, reader) = test_pair()?;
        let channel = &publisher.channel;
        let header = channel.slot(0);
        for (case, preview) in [(0, true), (1, true), (2, false)] {
            // Seed the idle slot left after another client consumes an image.
            header.size.store((2 << 32) | 1, Release);
            header.serial.fetch_add(1, AcqRel);
            assert!(channel.slot(0).transition(IDLE, REQUESTED));
            let mut transfer = publisher.claim(7, 10).unwrap();
            if case == 0 {
                transfer.qpc -= (PREVIEW_PERIOD.as_nanos() / 100) as i64 + 1;
            }
            transfer.finish(json!({}), &[1; 8])?;
            assert!(channel.slot(0).transition(COMPLETE, IDLE));
            let generation = if case == 1 { 8 } else { 7 };
            assert!(publisher.claim(generation, 11).is_none());
            let (pixels, info) = thread::scope(|scope| {
                scope.spawn(|| {
                    let until = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < until {
                        if let Some(frame) = publisher.claim(generation, 12) {
                            frame.finish(json!({}), &[2; 8]).unwrap();
                            return;
                        }
                        thread::yield_now();
                    }
                    panic!("Reader reused an ineligible sample");
                });
                reader.read(2, 1, preview)
            })?;
            assert_eq!(pixels, [2; 8]);
            assert_eq!(info["frame"], 12);
            if preview {
                assert_eq!(info["shared_sample"], false);
            }
        }
        // Simulate a timeout after copying began but before notification.
        assert!(channel.slot(0).transition(IDLE, REQUESTED));
        let transfer = publisher.claim(7, 13).unwrap();
        transfer.write(json!({}), 8, |_| {
            assert!(channel.slot(0).transition(READING, CANCELLED));
        })?;
        assert_eq!(header.state.load(Acquire), IDLE);
        assert_eq!(header.length.load(Acquire), 0);
        Ok(())
    }

    #[test]
    fn iconic_renderers_require_a_bounded_extent_hint() -> io::Result<()> {
        let (publisher, receiver) = test_pair()?;
        let size = &publisher.channel.header().extent;
        for (width, height) in [(0u64, 0u64), (1, 0), (0, 1), (8193, 1), (8192, 8192)] {
            size.store(width << 32 | height, Release);
            assert_eq!(receiver.extent_hint(), None);
        }
        size.store(3840 << 32 | 2160, Release);
        assert_eq!(receiver.extent_hint(), Some([3840, 2160]));
        Ok(())
    }

    #[test]
    fn identity_generation_and_transfer_ownership() -> io::Result<()> {
        let publisher = Publisher {
            channel: Arc::new(Channel::create(ID)?),
            _pins: Vec::new(),
        };
        let desc = publisher.channel.descriptor(ID, "vulkan");
        let connect = |d: &Value| {
            Channel::connect(
                std::process::id(),
                publisher.channel.header().birth,
                ID,
                "vulkan",
                d,
            )
        };
        for key in ["session", "pid", "birth", "protocol", "renderer", "section"] {
            let mut altered = desc.clone();
            altered[key] = Value::Null;
            assert!(connect(&altered).is_err());
        }
        let receiver = Receiver(Arc::new(connect(&desc)?), Default::default());
        let observer = Receiver(Arc::new(connect(&desc)?), Default::default());
        assert!(!receiver.active());
        assert!(publisher.claim(3, 1).is_none());
        assert!(receiver.active());
        let publish = |success: bool| {
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(transfer) = publisher.claim(3, 2) {
                    assert_eq!(transfer.size, [2, 1]);
                    if success {
                        transfer
                            .finish(json!({"format":44,"space":0}), &[1; 8])
                            .unwrap();
                    }
                    break;
                }
                assert!(Instant::now() < until);
                thread::yield_now();
            }
        };
        let ((pixels, meta), (shared, preview)) = thread::scope(|scope| {
            scope.spawn(|| publish(true));
            // A separate reader joins while the user owns the completed
            // image. Exactly one presentation is available to both.
            let (send, begin) = std::sync::mpsc::sync_channel(0);
            let reader = &observer;
            let pending = scope.spawn(move || {
                begin.recv().map_err(io::Error::other)?;
                reader.read(2, 1, true)
            });
            let shot = receiver.with_pixels(2, 1, Read::Shot, move |pixels, meta| {
                send.send(()).map_err(io::Error::other)?;
                Ok((pixels.to_vec(), meta))
            })?;
            Ok::<_, io::Error>((shot, pending.join().unwrap()?))
        })?;
        assert_eq!(pixels, [1; 8]);
        assert_eq!(meta["frame"], 2);
        assert_eq!(meta["stage"], "present");
        assert_eq!(pixels, shared);
        assert_eq!(meta["serial"], preview["serial"]);
        assert_eq!(preview["shared_sample"], true);
        assert_eq!(meta["source_qpc_100ns"], preview["source_qpc_100ns"]);
        // This same frame no longer counts as a fresh preview.
        thread::scope(|scope| {
            scope.spawn(|| publish(false));
            assert!(observer.read(2, 1, true).is_err());
        });
        let c = &publisher.channel;
        assert!(c.slot(0).transition(IDLE, REQUESTED));
        let transfer = publisher.claim(3, 3).unwrap();
        assert!(c.slot(0).transition(READING, CANCELLED));
        assert!(!c.slot(0).transition(IDLE, REQUESTED));
        assert!(transfer.finish(json!({}), &[2; 8]).is_err());
        assert_eq!(c.slot(0).state.load(Acquire), IDLE);
        publisher.withdraw(2);
        assert!(receiver.active());
        publisher.withdraw(3);
        assert!(!receiver.active());
        Ok(())
    }
}
