//! Optional developer telemetry is independent of both pixel planes.
//! The client owns a single expiring request. Only the publisher emits
//! records. Every cell is atomic so reclamation never requires a render wait.
use super::*;
use std::sync::atomic::AtomicBool;

const VERSION: &str = "gatekit-timing-2";
const SIGNATURE: u64 = u64::from_le_bytes(*b"GKTIMES2");
const CAPACITY: usize = 512;
const AREA: usize = 65536;
const CPU: u64 = 1;
const GPU: u64 = 256;
const COPY: u64 = 512;
const WORDS: usize = 8;

#[repr(C)]
struct Ring {
    magic: u64,
    birth: u64,
    session: u128,
    owner: AtomicU64,
    until: AtomicU64,
    pause_until: AtomicU64,
    pause_ack: AtomicU64,
    cursor: AtomicU64,
    missed: AtomicU64,
    rows: [[AtomicU64; WORDS + 1]; CAPACITY],
}
const _: () = assert!(size_of::<Ring>() <= AREA);

pub(super) struct Mapping {
    section: OwnedHandle,
    mutex: OwnedHandle,
    paused: OwnedHandle,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    writing: AtomicBool,
}
// The section owns the fixed address for the mapping lifetime.
// Its identity is immutable after publication, its rows are atomic.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}
impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.view);
        }
    }
}

impl Mapping {
    fn map(section: OwnedHandle, mutex: OwnedHandle, paused: OwnedHandle) -> io::Result<Self> {
        let view = unsafe {
            MapViewOfFile(
                section.as_raw_handle(),
                FILE_MAP_READ | FILE_MAP_WRITE,
                0,
                0,
                AREA,
            )
        };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            section,
            mutex,
            paused,
            view,
            writing: AtomicBool::new(false),
        })
    }
    fn ring(&self) -> &Ring {
        unsafe { &*self.view.Value.cast::<Ring>() }
    }
    pub(super) fn create(h: &Header) -> io::Result<Self> {
        // Anonymous paging-file sections are zero-initialized, including
        // every atomic counter. Write identity before sharing the descriptor.
        unsafe {
            let map = Self::map(
                owned(CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    ptr::null(),
                    PAGE_READWRITE,
                    0,
                    AREA as u32,
                    ptr::null(),
                ))?,
                owned(CreateMutexW(ptr::null(), 0, ptr::null()))?,
                owned(CreateEventW(ptr::null(), 0, 0, ptr::null()))?,
            )?;
            let ring = &mut *map.view.Value.cast::<Ring>();
            ring.magic = SIGNATURE;
            ring.birth = h.birth;
            ring.session = h.session;
            Ok(map)
        }
    }
    pub(super) fn descriptor(&self) -> Value {
        json!({"protocol":VERSION,"section":self.section.as_raw_handle() as usize,"mutex":self.mutex.as_raw_handle() as usize,
            "paused":self.paused.as_raw_handle() as usize})
    }
    pub(super) fn connect(
        record: &Value,
        h: &Header,
        duplicate: impl Fn(usize, u32) -> io::Result<OwnedHandle>,
    ) -> io::Result<Self> {
        if record["protocol"] != VERSION {
            return Err(io::Error::other("No developer timing section"));
        }
        let map = Self::map(
            duplicate(
                record["section"].as_u64().unwrap_or(0) as usize,
                SECTION_MAP_READ | SECTION_MAP_WRITE,
            )?,
            duplicate(
                record["mutex"].as_u64().unwrap_or(0) as usize,
                SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
            )?,
            duplicate(
                record["paused"].as_u64().unwrap_or(0) as usize,
                SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE,
            )?,
        )?;
        let r = map.ring();
        if r.magic != SIGNATURE || r.session != h.session || r.birth != h.birth {
            return Err(io::Error::other("Mismatched developer timing section"));
        }
        Ok(map)
    }
    /// Called only between periodic preview acquisitions. User requests
    /// continue to run on the same worker during the control window.
    pub(super) fn preview_paused(&self) -> bool {
        let r = self.ring();
        let deadline = r.pause_until.load(Acquire);
        if deadline == 0 {
            return false;
        }
        let now = stamp();
        let owner = r.owner.load(Acquire);
        if owner == 0 || now == 0 || now >= deadline || r.pause_until.load(Acquire) != deadline {
            return false;
        }
        if r.pause_ack.swap(owner, AcqRel) != owner {
            unsafe {
                SetEvent(self.paused.as_raw_handle());
            }
        }
        true
    }
    fn push(&self, words: [u64; WORDS]) {
        let r = self.ring();
        if r.owner.load(Acquire) != words[1] || r.until.load(Acquire) == 0 {
            return;
        }
        if self
            .writing
            .compare_exchange(false, true, Acquire, Relaxed)
            .is_err()
        {
            r.missed.fetch_add(1, Relaxed);
            return;
        }
        let n = r.cursor.load(Relaxed);
        let row = &r.rows[n as usize % CAPACITY];
        row[0].store(0, SeqCst);
        for (cell, value) in row[1..].iter().zip(words) {
            cell.store(value, SeqCst);
        }
        row[0].store(n.wrapping_add(1), SeqCst);
        r.cursor.store(n.wrapping_add(1), Release);
        self.writing.store(false, Release);
    }
}

#[derive(Clone, Copy)]
pub struct Mark {
    owner: u64,
    start: u64,
}
impl Publisher {
    pub fn timings_enabled(&self) -> bool {
        self.channel.timings.is_some()
    }
    pub fn timing(&self) -> Option<Mark> {
        let r = self.channel.timings.as_ref()?.ring();
        let owner = r.owner.load(Acquire);
        let until = r.until.load(Acquire);
        if until == 0 {
            return None;
        }
        let start = stamp();
        if start == 0 || start >= until {
            let _ = r.until.compare_exchange(until, 0, AcqRel, Acquire);
            return None;
        }
        (r.owner.load(Acquire) == owner).then_some(Mark { owner, start })
    }
}
pub fn stamp() -> u64 {
    counter_time()
        .ok()
        .and_then(|t| t.try_into().ok())
        .unwrap_or(0)
}
impl Mark {
    pub fn lease(self) -> u64 {
        self.owner
    }
    pub fn finish(
        self,
        publisher: &Publisher,
        generation: u64,
        frame: u64,
        call: u64,
        copied: bool,
        success: bool,
    ) {
        let end = stamp();
        if let Some(m) = &publisher.channel.timings {
            m.push([
                CPU,
                self.owner,
                generation,
                frame,
                self.start,
                call,
                end,
                u64::from(copied) | u64::from(success) << 1,
            ]);
        }
    }
    pub fn ready(self, publisher: &Publisher, sample: GpuPoint) {
        if let Some(m) = &publisher.channel.timings {
            m.push([
                GPU + u64::from(sample.bits),
                self.owner,
                sample.generation,
                sample.frame,
                sample.ticks,
                sample.period_ns.to_bits(),
                sample.observed,
                sample.stream,
            ]);
        }
    }
    pub fn copy_ready(self, transfer: &Transfer, ticks: [u64; 2], bits: u8, period_ns: f64) {
        if let Some(m) = transfer
            .channel
            .as_ref()
            .and_then(|channel| channel.timings.as_ref())
        {
            m.push([
                COPY + u64::from(bits),
                self.owner,
                transfer.generation,
                transfer.frame,
                ticks[0],
                ticks[1],
                period_ns.to_bits(),
                stamp(),
            ]);
        }
    }
}
pub struct GpuPoint {
    pub generation: u64,
    pub frame: u64,
    pub ticks: u64,
    pub bits: u8,
    pub period_ns: f64,
    pub observed: u64,
    pub stream: u64,
}

#[cfg(any(test, feature = "frame-research", feature = "fixtures"))]
mod client {
    use super::*;
    use std::marker::PhantomData;

    fn remaining_ms(start: u64, limit: u64, now: u64) -> io::Result<u32> {
        if now < start || now >= limit {
            return Err(io::Error::other("Invalid or expired preview pause clock"));
        }
        Ok((limit - now).div_ceil(10_000) as u32)
    }

    #[test]
    fn a_missing_or_reversed_clock_cannot_extend_the_preview_wait() {
        let start = 123_456_789_000;
        let limit = start + RESPONSE_LIMIT.as_millis() as u64 * 10_000;
        for invalid in [0, start - 1, limit, limit + 1] {
            assert!(remaining_ms(start, limit, invalid).is_err());
        }
        assert_eq!(remaining_ms(start, limit, limit - 1).unwrap(), 1);
        assert_eq!(
            remaining_ms(start, limit, start).unwrap(),
            RESPONSE_LIMIT.as_millis() as u32
        );
    }

    /// Mutex ownership cannot move between threads.
    pub struct Recorder {
        channel: Arc<Channel>,
        owner: u64,
        until: u64,
        pause: bool,
        cursor: u64,
        missed: u64,
        overwritten: u64,
        records: Vec<[u64; WORDS]>,
        thread: PhantomData<*mut ()>,
    }
    impl Recorder {
        #[cfg(test)]
        pub(super) fn open(receiver: &Receiver, duration_ms: u32) -> io::Result<Self> {
            Self::acquire(receiver, duration_ms, false)
        }
        pub fn acquire(receiver: &Receiver, duration_ms: u32, pause: bool) -> io::Result<Self> {
            let mapping = receiver
                .0
                .timings
                .as_ref()
                .ok_or_else(|| io::Error::other("Developer timing is unavailable"))?;
            let r = mapping.ring();
            let now = stamp();
            if now == 0 || !(1..=60_000).contains(&duration_ms) {
                return Err(io::Error::other("Invalid timing window"));
            }
            match unsafe { WaitForSingleObject(mapping.mutex.as_raw_handle(), 0) } {
                WAIT_OBJECT_0 if r.until.load(Acquire) > now => {
                    unsafe {
                        ReleaseMutex(mapping.mutex.as_raw_handle());
                    }
                    return Err(io::Error::other("Nested timing recorder"));
                }
                WAIT_OBJECT_0 | WAIT_ABANDONED => {}
                WAIT_TIMEOUT => return Err(io::Error::other("Timing recorder busy")),
                _ => return Err(io::Error::last_os_error()),
            }
            r.until.store(0, Release);
            r.pause_until.store(0, Release);
            let owner = r.owner.fetch_add(1, AcqRel).wrapping_add(1);
            let mut recorder = Self {
                channel: receiver.0.clone(),
                owner,
                until: 0,
                pause,
                cursor: r.cursor.load(Acquire),
                missed: r.missed.load(Acquire),
                overwritten: 0,
                records: Vec::new(),
                thread: PhantomData,
            };
            if pause {
                // Ownership is exclusive before the first timestamp. Ignore
                // a late notification from an interrupted calibration.
                let event = mapping.paused.as_raw_handle();
                if unsafe { ResetEvent(event) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                let limit = now + RESPONSE_LIMIT.as_millis() as u64 * 10_000;
                r.pause_until.store(limit, Release);
                if unsafe { SetEvent(receiver.0.commands.as_raw_handle()) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                while r.pause_ack.load(Acquire) != owner {
                    let left = remaining_ms(now, limit, stamp())?;
                    if unsafe { WaitForSingleObject(event, left) } != WAIT_OBJECT_0 {
                        return Err(io::Error::other(
                            "Incident observer did not confirm a preview pause",
                        ));
                    }
                }
                remaining_ms(now, limit, stamp())?;
            }
            let now = stamp();
            if now == 0 {
                return Err(io::Error::other("Missing measurement clock"));
            }
            recorder.until = now + u64::from(duration_ms) * 10_000;
            let pulse = recorder.until.min(now + 5_000_000);
            if pause {
                r.pause_until.store(pulse, Release);
            }
            r.until.store(pulse, Release);
            Ok(recorder)
        }
        pub fn poll(&mut self) -> io::Result<()> {
            let r = self.channel.timings.as_ref().unwrap().ring();
            let now = stamp();
            if r.owner.load(Acquire) != self.owner || now == 0 {
                return Err(io::Error::other("Timing lease lost"));
            }
            if now < self.until {
                let deadline = r.until.load(Acquire);
                if self.pause {
                    if r.pause_ack.load(Acquire) != self.owner || r.pause_until.load(Acquire) <= now
                    {
                        return Err(io::Error::other("Incident preview pause expired"));
                    }
                    r.pause_until
                        .store(self.until.min(now + 5_000_000), Release);
                }
                if now >= deadline
                    || r.until
                        .compare_exchange(
                            deadline,
                            self.until.min(now + 5_000_000),
                            AcqRel,
                            Acquire,
                        )
                        .is_err()
                {
                    return Err(io::Error::other("Timing lease expired"));
                }
            }
            let end = r.cursor.load(Acquire);
            let oldest = end.saturating_sub(CAPACITY as u64);
            self.overwritten += oldest.saturating_sub(self.cursor);
            for n in self.cursor.max(oldest)..end {
                let row = &r.rows[n as usize % CAPACITY];
                let a = row[0].load(SeqCst);
                let words: [u64; WORDS] = std::array::from_fn(|i| row[i + 1].load(SeqCst));
                if a != n + 1 || a != row[0].load(SeqCst) {
                    self.overwritten += 1;
                } else if words[1] == self.owner {
                    self.records.push(words);
                }
            }
            self.cursor = end;
            Ok(())
        }
        pub fn finish(mut self) -> io::Result<Recording> {
            self.poll()?;
            let r = self.channel.timings.as_ref().unwrap().ring();
            r.until.store(0, Release);
            Ok(Recording {
                owner: self.owner,
                overwritten: self.overwritten,
                contended: r.missed.load(Acquire).wrapping_sub(self.missed),
                rows: std::mem::take(&mut self.records),
            })
        }
    }
    impl Drop for Recorder {
        fn drop(&mut self) {
            let mapping = self.channel.timings.as_ref().unwrap();
            if mapping.ring().owner.load(Acquire) == self.owner {
                mapping.ring().until.store(0, Release);
                mapping.ring().pause_until.store(0, Release);
            }
            unsafe {
                ReleaseMutex(mapping.mutex.as_raw_handle());
            }
        }
    }
    pub struct Recording {
        pub owner: u64,
        pub overwritten: u64,
        pub contended: u64,
        /// CPU: 1, owner, generation, frame, start, call, end, flags.
        /// GPU: 256 + valid bits, owner, generation, frame, ticks, period, observed, stream.
        /// Copy: 512 + valid bits, owner, generation, frame, begin, end, period, ready QPC.
        pub rows: Vec<[u64; WORDS]>,
    }
}

#[cfg(any(test, feature = "frame-research", feature = "fixtures"))]
pub use client::{Recorder, Recording};

#[cfg(any(test, feature = "fixtures"))]
pub fn fixture() -> io::Result<(Publisher, Receiver)> {
    const ID: &str = "11111111111111111111111111111111";
    let mut channel = Channel::create(ID)?;
    let ordinary = channel.descriptor(ID, "dx11");
    assert!(ordinary.get("timings").is_none());
    channel.timings = Some(Mapping::create(channel.header())?);
    let connected = Channel::connect(
        std::process::id(),
        channel.header().birth,
        ID,
        "dx11",
        &channel.descriptor(ID, "dx11"),
    )?;
    Ok((
        Publisher {
            channel: Arc::new(channel),
            _pins: vec![],
        },
        Receiver(Arc::new(connected), Default::default()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_pause_requires_ack_and_releases_on_drop_or_expiry() -> io::Result<()> {
        let (p, r) = fixture()?;
        let mapping = p.channel.timings.as_ref().unwrap();
        assert!(!mapping.preview_paused());
        for expire in [false, true] {
            thread::scope(|scope| -> io::Result<()> {
                let observer = scope.spawn(|| {
                    let signal =
                        unsafe { WaitForSingleObject(p.channel.commands.as_raw_handle(), 2000) };
                    assert_eq!(signal, WAIT_OBJECT_0);
                    assert!(mapping.preview_paused());
                });
                let recorder = Recorder::acquire(&r, 5000, true)?;
                observer.join().unwrap();
                assert!(mapping.preview_paused());
                if expire {
                    mapping.ring().pause_until.store(1, Release);
                    assert!(!mapping.preview_paused());
                }
                drop(recorder);
                assert!(!mapping.preview_paused());
                let active = Recorder::open(&r, 5000)?;
                assert!(!mapping.preview_paused());
                drop(active);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn expiration_and_late_completion_cannot_publish_in_the_next_request() -> io::Result<()> {
        let (p, r) = fixture()?;
        assert!(p.timing().is_none());
        let first = Recorder::open(&r, 5000)?;
        let mark = p.timing().unwrap();
        assert!(Recorder::open(&r, 5000).is_err());
        p.channel
            .timings
            .as_ref()
            .unwrap()
            .ring()
            .until
            .store(1, Release);
        assert!(p.timing().is_none());
        drop(first);
        let second = Recorder::open(&r, 5000)?;
        let current = p.timing().unwrap();
        mark.finish(&p, 1, 1, stamp(), false, true);
        mark.ready(
            &p,
            GpuPoint {
                generation: 1,
                frame: 1,
                ticks: 8,
                bits: 32,
                period_ns: 1.,
                observed: 2,
                stream: 1,
            },
        );
        current.finish(&p, 1, 1, stamp(), true, true);
        let result = second.finish()?;
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0][1], current.lease());
        assert_eq!(result.rows[0][7], 3);
        assert!(p.timing().is_none());
        Ok(())
    }

    #[test]
    fn abandoned_reader_and_wrapping_ring_report_the_exact_gap() -> io::Result<()> {
        let (p, r) = fixture()?;
        std::thread::scope(|s| {
            s.spawn(|| {
                let mapping = r.0.timings.as_ref().unwrap();
                assert_eq!(
                    unsafe { WaitForSingleObject(mapping.mutex.as_raw_handle(), 0) },
                    WAIT_OBJECT_0
                );
                mapping.ring().until.store(stamp() + 5_000_000, Release);
            })
            .join()
            .unwrap();
        });
        let active = Recorder::open(&r, 5000)?;
        let m = p.timing().unwrap();
        for n in 0..CAPACITY + 7 {
            m.finish(&p, 3, n as u64, stamp(), false, true);
        }
        let result = active.finish()?;
        assert_eq!(result.overwritten, 7);
        assert_eq!(result.rows.len(), CAPACITY);
        assert_eq!(result.rows[0][3], 7);
        Ok(())
    }
}
