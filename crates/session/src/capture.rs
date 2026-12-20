//! Frame requests shared by the renderer, Host and the out-of-process observer.
//! The observer alone chooses file destinations and runs encoders.
use serde_json::Value;
use std::{
    io,
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub mod transport;

pub const PREVIEW_PERIOD: Duration = Duration::from_millis(500);
pub const WINDOW_LIMIT: Duration = Duration::from_secs(5);
pub const DEFAULT_DURATION: Duration = Duration::from_secs(5);
pub const MAX_SAMPLES: u32 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size(Option<u32>, u32);

impl Size {
    pub const GIF: Self = Self(Some(1280), 720);

    pub fn width(self) -> Option<u32> {
        self.0
    }

    pub fn height(self) -> u32 {
        self.1
    }
}

impl std::str::FromStr for Size {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let dimension = |raw: &str| {
            raw.parse::<u32>()
                .ok()
                .filter(|v| (1..=8192).contains(v))
                .ok_or("Dimensions must be between 1 and 8192 pixels")
        };
        if let Some(h) = s.strip_suffix(['p', 'P']) {
            return Ok(Self(None, dimension(h)?));
        }
        let (w, h) = s
            .split_once(['x', 'X'])
            .ok_or("Expected a height such as 720p or bounds such as 1280x720")?;
        Ok(Self(Some(dimension(w)?), dimension(h)?))
    }
}

/// Internal capture commands cannot select a path, file format or encoder.
#[derive(Debug)]
pub enum Request {
    Shot(Option<Size>),
    Gif {
        size: Option<Size>,
        duration: Duration,
        fps: u32,
    },
    Series {
        size: Option<Size>,
        interval: Duration,
        duration: Option<Duration>,
        count: Option<u32>,
        gif: bool,
    },
}

#[derive(Debug, Default, Clone)]
pub struct Selection {
    pub generation: Option<u64>,
    pub presented: bool,
    pub event: Option<String>,
    pub layers: Vec<String>,
}

pub struct Ticket {
    pub id: String,
    pub accepted_unix_ms: u64,
    result: mpsc::Receiver<io::Result<Value>>,
}

impl Ticket {
    pub fn accepted(id: String, result: mpsc::Receiver<io::Result<Value>>) -> Self {
        Self {
            id,
            accepted_unix_ms: now_ms(),
            result,
        }
    }

    pub fn wait(self) -> io::Result<Value> {
        self.result
            .recv()
            .map_err(|_| io::Error::other("Capture task disconnected"))?
    }
    pub fn try_result(&self) -> io::Result<Option<Value>> {
        match self.result.try_recv() {
            Ok(result) => result.map(Some),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(io::Error::other("Capture task disconnected"))
            }
        }
    }
}

/// Validate the half-open sample window before reserving worker capacity.
pub fn planned_samples(
    interval: Duration,
    duration: Option<Duration>,
    count: Option<u32>,
) -> io::Result<usize> {
    let duration = duration.unwrap_or(DEFAULT_DURATION);
    let limit = count
        .map(u128::from)
        .unwrap_or_else(|| duration.as_nanos().div_ceil(interval.as_nanos().max(1)));
    if interval.is_zero()
        || !(1..=u128::from(MAX_SAMPLES)).contains(&limit)
        || duration > Duration::from_secs(3600)
        || interval > Duration::from_secs(3600)
    {
        return Err(io::Error::other(format!(
            "A series must contain 1..{MAX_SAMPLES} samples"
        )));
    }
    Ok(limit as usize)
}

pub fn gif_interval(fps: u32) -> io::Result<Duration> {
    if !(1..=100).contains(&fps) {
        return Err(io::Error::other("Use 1–100 samples per second"));
    }
    Ok(Duration::from_nanos(
        1_000_000_000u64.div_ceil(u64::from(fps)),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    pub when: Instant,
    pub next: Option<Instant>,
    pub drain_only: bool,
    pub bounds: Option<(Duration, Instant)>,
}

impl Schedule {
    pub fn closes(self, due: Instant) -> Option<Instant> {
        self.bounds.map(|(period, end)| (due + period).min(end))
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn counter_time() -> io::Result<i64> {
    counter_stamp().ok_or_else(|| io::Error::other("Performance counter unavailable"))
}

/// The exception filter also reads this clock. Never allocate on failure.
pub fn counter_stamp() -> Option<i64> {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    let (mut value, mut freq) = (0, 0);
    // Both functions write a single LARGE_INTEGER to caller-owned storage.
    if unsafe {
        QueryPerformanceCounter(&mut value) == 0 || QueryPerformanceFrequency(&mut freq) == 0
    } || freq <= 0
    {
        return None;
    }
    i64::try_from(value as i128 * 10_000_000 / freq as i128).ok()
}
