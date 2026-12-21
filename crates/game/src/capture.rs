//! Capture the client window of a pinned game session, including on its private desktop.
use crate::{
    Target,
    profile_shot::{drive_path, pin},
};
use clap::{Args, ValueEnum};
use gatekit_session::capture::{
    DEFAULT_DURATION, MAX_SAMPLES, Schedule, gif_interval, now_ms, planned_samples,
};
pub use gatekit_session::capture::{Selection, Size, Ticket, transport};
use image::{ImageFormat, RgbImage, codecs::jpeg::JpegEncoder};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod admission;
mod animation;
mod api;
pub use api::{Request, Session};
pub(super) mod bridge;
pub(super) mod color;
#[cfg(feature = "frame-research")]
pub use color::counter_time;
mod observer;
mod packed;
pub(super) mod paint;
mod resize;
mod service;
use resize::Bounds;
pub(super) use service::window_frame;
use service::{Captured, Service, Window};
use transport::commands::Event;
pub use transport::commands::{Controls, Pending, Trigger};
#[cfg(test)]
mod tests;
pub(crate) use observer::Preview;
pub use observer::{Observer, observe};

#[derive(Debug, Copy, Clone, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Png,
    #[value(alias = "jpg")]
    Jpeg,
}

#[cfg(feature = "frame-research")]
pub fn record_timing(
    root: &Path,
    target: &Target,
    duration_ms: u32,
    pause: bool,
) -> io::Result<transport::timing::Recorder> {
    let receiver = bridge::connect(root, target)?
        .ok_or_else(|| io::Error::other("No active Player renderer"))?;
    transport::timing::Recorder::acquire(&receiver, duration_ms, pause)
}

#[derive(Debug, Default, Args)]
pub struct Options {
    /// Fit within 1080p or 1920x1080, preserving aspect ratio.
    #[arg(long,conflicts_with_all=["width","height"])]
    pub size: Option<Size>,
    /// Maximum output width in pixels. Preserve the window aspect ratio.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=8192))]
    pub width: Option<u32>,
    /// Maximum output height in pixels. Preserve the window aspect ratio.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=8192))]
    pub height: Option<u32>,
    /// Frame format. The default is PNG, or the shot file extension.
    #[arg(long)]
    pub format: Option<Format>,
    /// JPEG or GIF quality (1–100, default 85). Shots use JPEG when set.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
    pub quality: Option<u8>,
    /// New file for a shot or GIF, or a new directory for a series.
    #[arg(long)]
    pub output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct Gif {
    #[command(flatten)]
    pub options: Options,
    /// Recording duration in seconds, or with ms/s units.
    #[arg(long,default_value="5s",value_parser=duration)]
    pub duration: Duration,
    /// Requested samples per second. Playback preserves actual sample times.
    #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u32).range(1..=100))]
    pub fps: u32,
}

#[derive(Debug, Args)]
pub struct Series {
    #[command(flatten)]
    pub options: Options,
    /// Time between samples, e.g. 250ms or 1s.
    #[arg(long, default_value = "500ms", value_parser = duration)]
    pub interval: Duration,
    /// Sampling duration, e.g. 5s. Defaults to 5s unless --count is set.
    #[arg(long, value_parser = duration, conflicts_with = "count")]
    pub duration: Option<Duration>,
    /// Number of frames to collect instead of a duration.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_SAMPLES)))]
    pub count: Option<u32>,
    /// Also create a looping replay.gif from the numbered frames.
    #[arg(long)]
    pub gif: bool,
}

impl Series {
    /// Slots in the half-open sampling window, including the initial frame.
    /// Validate before reserving an output destination or starting a worker.
    pub fn planned_samples(&self) -> io::Result<usize> {
        planned_samples(self.interval, self.duration, self.count)
    }
}

impl Gif {
    /// Use the exact nanosecond cadence passed to the series collector.
    pub fn planned_samples(&self) -> io::Result<usize> {
        planned_samples(gif_interval(self.fps)?, Some(self.duration), None)
    }
}

fn duration(s: &str) -> Result<Duration, String> {
    let (number, scale) = if let Some(ms) = s.strip_suffix("ms") {
        (ms, 0.001)
    } else {
        (s.strip_suffix('s').unwrap_or(s), 1.0)
    };
    number
        .parse::<f64>()
        .ok()
        .and_then(|n| Duration::try_from_secs_f64(n * scale).ok())
        .filter(|d| *d >= Duration::from_millis(1) && *d <= Duration::from_secs(3600))
        .ok_or_else(|| "Expected a duration between 1ms and 3600s".to_owned())
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    pub(crate) fn encode(self, img: &RgbImage, quality: Option<u8>) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        let (w, h) = img.dimensions();
        match self {
            Self::Png => {
                let mut encoder = png::Encoder::new(&mut data, w, h);
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
                encoder.set_compression(png::Compression::Fast);
                let mut writer = encoder.write_header().map_err(io::Error::other)?;
                writer.write_image_data(img).map_err(io::Error::other)?;
                writer.finish().map_err(io::Error::other)?;
            }
            Self::Jpeg => JpegEncoder::new_with_quality(&mut data, quality.unwrap_or(85))
                .encode(img, w, h, image::ExtendedColorType::Rgb8)
                .map_err(io::Error::other)?,
        }
        Ok(data)
    }
}

impl Options {
    fn encoding(&self, single: bool) -> io::Result<Format> {
        let mut format = self.format;
        if single && let Some(file) = &self.output {
            let suffix = match file
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "png" => Format::Png,
                "jpg" | "jpeg" => Format::Jpeg,
                _ => return Err(io::Error::other("--output expects a new .png or .jpg file")),
            };
            if format.is_some_and(|f| f != suffix) {
                return Err(io::Error::other(
                    "--format conflicts with the output extension",
                ));
            }
            format = Some(suffix);
        }
        if self.quality.is_some() && format == Some(Format::Png) {
            return Err(io::Error::other("--quality applies to JPEG only"));
        }
        if [self.width, self.height]
            .into_iter()
            .flatten()
            .any(|x| !(1..=8192).contains(&x))
            || self.quality.is_some_and(|q| !(1..=100).contains(&q))
        {
            return Err(io::Error::other("Invalid dimensions or JPEG quality"));
        }
        Ok(format.unwrap_or(if self.quality.is_some() {
            Format::Jpeg
        } else {
            Format::Png
        }))
    }

    #[cfg(test)]
    pub(crate) fn resize(&self, frame: crate::Frame) -> io::Result<RgbImage> {
        resize::bgrx(
            frame
                .bmp
                .get(54..)
                .ok_or_else(|| io::Error::other("Truncated window bitmap"))?,
            frame.width as u32,
            frame.height as u32,
            frame.width as usize * 4,
            false,
            self.into(),
        )
    }
}

fn unique() -> String {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ns = crate::profile::unique_stamp(elapsed);
    format!("{ns}-{}", std::process::id())
}

// Keep the output route pinned until the complete file(s) have been published.
fn destination(
    root: &Path,
    session: &str,
    opts: &Options,
    name: String,
) -> io::Result<(PathBuf, Vec<File>)> {
    if let Some(path) = &opts.output {
        let path = drive_path(path)?;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing output directory"))?;
        let held = crate::player::hold_route(parent)?;
        return Ok((path, held));
    }
    let base = crate::player::directory(&drive_path(root)?, "Captures")?;
    let dir = crate::player::directory(&base, session)?;
    let held = crate::player::hold_route(&dir)?;
    Ok((dir.join(name), held))
}

fn publish(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    // Reject an occupied name before collecting a clip. The final
    // non-replacing move also rejects another publisher winning the race.
    match fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Capture output already exists: {}", path.display()),
            ));
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        Err(_) => {}
    }
    crate::profiles::publish_private_with(path, None, false, || Ok(()), write)
        .map_err(|e| io::Error::new(e.kind(), format!("Cannot publish {}: {e}", path.display())))
}

fn publish_bytes(path: &Path, data: &[u8]) -> io::Result<()> {
    publish(path, |file| file.write_all(data))
}

// Incident folders and private renderer descriptors hold directory pins
// that deny rename. Their internal records use exclusive handle publication.
pub(crate) fn save(path: &Path, data: &[u8]) -> io::Result<()> {
    crate::packages::write_new(path, |file| file.write_all(data))
        .map_err(|e| io::Error::new(e.kind(), format!("Cannot publish {}: {e}", path.display())))
}

#[derive(Debug, serde::Serialize)]
pub struct Shot {
    pub session: String,
    pub pid: u32,
    pub renderer: String,
    pub captured_unix_ms: u64,
    pub source_size: [i32; 2],
    pub color: Value,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub path: PathBuf,
}

pub fn shot(root: &Path, session: &str, pid: u32, opts: &Options) -> io::Result<Shot> {
    Session::open(root, session, pid)?.shot(opts)
}

fn encode_still(
    image: &RgbImage,
    format: Format,
    quality: Option<u8>,
    color: &mut Value,
) -> io::Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let encode = Instant::now();
    let bytes = format.encode(image, quality)?;
    color["encode_us"] = json!(encode.elapsed().as_micros());
    if let Some(trigger) = color.get_mut("trigger") {
        if format != Format::Png || !trigger.is_object() {
            return Err(io::Error::other("Invalid triggered still"));
        }
        // Hash the same buffer sent to atomic publication on this output
        // worker. No reread of the destination or render-thread work.
        let start = Instant::now();
        trigger["png_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
        trigger["digest_us"] = json!(start.elapsed().as_micros());
    }
    Ok(bytes)
}

fn single(
    window: &Service,
    opts: &Options,
    selection: &Selection,
    event: Option<Event>,
) -> io::Result<Shot> {
    let (root, session, pid) = window.identity();
    let format = opts.encoding(true)?;
    let started = Instant::now();
    let frame = if let Some(edge) = event {
        window.on_event(opts, &edge)?
    } else {
        window.selected(opts, selection, None)?
    };
    let image = frame.image;
    let mut color = frame.color;
    let bytes = encode_still(&image, format, opts.quality, &mut color)?;
    let write = Instant::now();
    let (path, _held) = destination(
        root,
        session,
        opts,
        format!("shot-{}.{}", unique(), format.extension()),
    )?;
    publish_bytes(&path, &bytes)?;
    color["write_us"] = json!(write.elapsed().as_micros());
    color["total_us"] = json!(started.elapsed().as_micros());
    Ok(Shot {
        session: session.to_owned(),
        pid,
        renderer: window.window.target.renderer().to_owned(),
        captured_unix_ms: frame.captured_unix_ms,
        source_size: frame.source_size,
        color,
        width: image.width(),
        height: image.height(),
        bytes: bytes.len(),
        path,
    })
}

fn capture_time(color: &mut Value) -> u64 {
    let received = now_ms();
    if let Some(stamp) = color["source_unix_ms"].as_u64() {
        color["received_unix_ms"] = json!(received);
        stamp
    } else {
        received
    }
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Recording {
    pub session: String,
    pub pid: u32,
    pub renderer: String,
    pub path: PathBuf,
    pub manifest: PathBuf,
    pub count: usize,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub interval_ms: u64,
    pub missed_intervals: u64,
    pub frame_bytes: u64,
    pub complete: bool,
    pub encoded_frames: usize,
    pub playback_ms: u64,
    pub peak_queue: usize,
    pub gif_encode_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gif: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn series(root: &Path, session: &str, pid: u32, opts: &Series) -> io::Result<Recording> {
    Session::open(root, session, pid)?.series(opts)
}
fn sequence(service: &Service, opts: &Series, selection: &Selection) -> io::Result<Recording> {
    opts.planned_samples()?;
    service.window.ensure_live()?;
    let (root, session, pid) = service.identity();
    let format = opts.options.encoding(false)?;
    let (dir, _held) = destination(root, session, &opts.options, format!("series-{}", unique()))?;
    record(
        &dir,
        opts,
        format,
        Recording {
            session: session.to_owned(),
            pid,
            renderer: service.window.target.renderer().to_owned(),
            ..Default::default()
        },
        service.recording(&opts.options, selection),
    )
}

pub fn gif(root: &Path, session: &str, pid: u32, opts: Gif) -> io::Result<Value> {
    Session::open(root, session, pid)?.gif(opts)
}
fn clip(service: &Service, mut opts: Gif, selection: &Selection) -> io::Result<Value> {
    opts.planned_samples()?;
    service.window.ensure_live()?;
    let interval = gif_interval(opts.fps)?;
    let (root, session, pid) = service.identity();
    let quality = opts.options.quality.take().unwrap_or(85);
    if opts.options.format.is_some()
        || !(1..=100).contains(&quality)
        || opts
            .options
            .output
            .as_ref()
            .is_some_and(|p| !p.extension().is_some_and(|v| v.eq_ignore_ascii_case("gif")))
    {
        return Err(io::Error::other(
            "Use a .gif output file, 1–100 fps and 1–100 quality. Frame format applies to shots and series.",
        ));
    }
    if opts.options.size.is_none() && opts.options.width.is_none() && opts.options.height.is_none()
    {
        opts.options.size = Some(Size::GIF);
    }
    let (path, _held) = destination(
        root,
        session,
        &opts.options,
        format!("clip-{}.gif", unique()),
    )?;
    let started = Instant::now();
    let settings = Series {
        options: opts.options,
        interval,
        duration: Some(opts.duration),
        count: None,
        gif: true,
    };
    let mut batch = Batch::default();
    let mut encoded_frames = 0;
    let mut issue = None;
    let mut encode_us = 0;
    publish(&path, |out| {
        let result = collect_frames(
            &settings,
            None,
            &mut batch,
            service.recording(&settings.options, selection),
        );
        if let Err(e) = result {
            if batch.frames.is_empty() {
                return Err(e);
            }
            issue = Some(e.to_string());
        }
        let encode = Instant::now();
        encoded_frames = animation::encode(out, &batch, quality)?;
        encode_us = encode.elapsed().as_micros();
        Ok(())
    })?;
    let first = &batch.frames[0];
    Ok(json!({
        "path":path,"session":session,"pid":pid,"renderer":service.window.target.renderer(),
        "width":first.width,"height":first.height,"frames":batch.frames.len(),
        "encoded_frames":encoded_frames,"playback_ms":batch.play_ms,"complete":issue.is_none(),
        "missed_intervals":batch.missed,"quality":quality,"color":first.color,
        "peak_queue":batch.peak_queue,"retained_bytes":batch.retained,"gif_encode_us":encode_us,
        "total_us":started.elapsed().as_micros(),"error":issue,
        "samples":batch.frames
    }))
}

#[derive(serde::Serialize)]
struct Sample {
    file: String,
    color: Value,
    elapsed_ms: u64,
    captured_unix_ms: u64,
    width: u32,
    height: u32,
}

#[derive(Default)]
struct Batch {
    frames: Vec<Sample>,
    images: Vec<GifSample>,
    retained: usize,
    bytes: u64,
    missed: u64,
    peak_queue: usize,
    play_ms: u64,
}

const FRAME_BUDGET: usize = 512 * 1024 * 1024;

enum GifSample {
    Rgb(Arc<RgbImage>),
    Png(Box<[u8]>),
}

impl GifSample {
    fn buffer(
        image: impl Into<Arc<RgbImage>>,
        remaining: usize,
        available: usize,
    ) -> io::Result<Self> {
        let image = image.into();
        // Count the actual retained allocation, including unused capacity.
        if image
            .as_raw()
            .capacity()
            .checked_mul(remaining)
            .is_some_and(|n| n <= available)
        {
            return Ok(Self::Rgb(image));
        }
        let data = Format::Png.encode(&image, None)?;
        if data.len() > available {
            return Err(frame_budget_error());
        }
        Ok(Self::Png(data.into_boxed_slice()))
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Rgb(image) => image.as_raw().capacity(),
            Self::Png(data) => data.len(),
        }
    }

    fn rgb(&self) -> io::Result<Arc<RgbImage>> {
        match self {
            Self::Rgb(image) => Ok(image.clone()),
            Self::Png(bytes) => Ok(Arc::new(
                image::load_from_memory_with_format(bytes, ImageFormat::Png)
                    .map_err(io::Error::other)?
                    .into_rgb8(),
            )),
        }
    }
}

fn frame_budget_error() -> io::Error {
    io::Error::other("Series exceeds the 512 MiB frame budget")
}

struct Job {
    frame: Captured,
    elapsed_ms: u64,
    sent: Instant,
}

impl Batch {
    fn store(
        &mut self,
        job: Job,
        files: Option<(&Path, Format)>,
        opts: &Series,
        limit: usize,
    ) -> io::Result<()> {
        let Captured {
            image,
            mut color,
            captured_unix_ms,
            ..
        } = job.frame;
        let (width, height) = image.dimensions();
        let index = self.frames.len() + 1;
        color["encoder_queue_us"] = json!(job.sent.elapsed().as_micros());
        let start = Instant::now();
        // Both consumers start with the exact same sRGB pixels. A JPEG is
        // never decoded to obtain its companion animation.
        let sample = if opts.gif {
            Some(GifSample::buffer(
                image.clone(),
                limit - index + 1,
                FRAME_BUDGET
                    .checked_sub(self.retained)
                    .ok_or_else(frame_budget_error)?,
            )?)
        } else {
            None
        };
        let mut file = String::new();
        if let Some((dir, format)) = files {
            let data = format.encode(&image, opts.options.quality)?;
            if self.bytes + data.len() as u64 > FRAME_BUDGET as u64 {
                return Err(frame_budget_error());
            }
            file = format!("{index:06}.{}", format.extension());
            color["encode_us"] = json!(start.elapsed().as_micros());
            let write = Instant::now();
            publish_bytes(&dir.join(&file), &data)?;
            color["write_us"] = json!(write.elapsed().as_micros());
            self.bytes += data.len() as u64;
        } else {
            color["buffer_us"] = json!(start.elapsed().as_micros());
        }
        if let Some(sample) = sample {
            self.retained += sample.bytes();
            self.images.push(sample);
        }
        self.frames.push(Sample {
            file,
            color,
            elapsed_ms: job.elapsed_ms,
            captured_unix_ms,
            width,
            height,
        });
        Ok(())
    }
}

fn continuous(prev: &Value, next: &Value) -> io::Result<()> {
    for key in [
        "source",
        "source_size",
        "surface_generation",
        "client_window",
        "display",
        "profile",
        "profile_id",
        "player_session",
        "session",
        "process_creation_filetime",
        "image_sha256",
        "curve",
        "reference",
        "scrgb_white",
        "sdr_white_nits",
        "layers",
        "format",
        "space",
        "input",
        "output",
        "alpha",
        "orientation",
        "auto_hdr",
    ] {
        if prev[key] != next[key] {
            return Err(io::Error::other(format!(
                "Capture color pipeline changed during series ({key})"
            )));
        }
    }
    for key in ["frame", "source_qpc_100ns"] {
        if (prev[key].is_u64() || next[key].is_u64())
            && (prev[key].as_u64().is_none() || next[key].as_u64() <= prev[key].as_u64())
        {
            return Err(io::Error::other("Non-monotonic capture source"));
        }
    }
    Ok(())
}

// A booked image belongs to the slot that requested it. Collecting it
// late does not spend the *current* interval. Without a reservation only
// a still-open slot can receive a new request.
fn due_slots(
    due: Duration,
    elapsed: Duration,
    interval: Duration,
    timed: bool,
    reserved: bool,
) -> (Duration, Duration, u64) {
    let overdue = elapsed.saturating_sub(due).as_nanos() / interval.as_nanos();
    let current = due + interval.saturating_mul(overdue.min(u32::MAX as u128) as u32);
    if !timed {
        return (due, current + interval, overdue as u64);
    }
    if reserved && overdue > 0 {
        (due, current, overdue as u64 - 1)
    } else {
        (current, current + interval, overdue as u64)
    }
}

fn collect_frames(
    opts: &Series,
    files: Option<(&Path, Format)>,
    batch: &mut Batch,
    mut read: impl FnMut(Schedule) -> io::Result<Captured>,
) -> io::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let duration = opts.duration.unwrap_or(DEFAULT_DURATION);
    let limit = opts.planned_samples()?;
    let queued = AtomicUsize::new(0);
    let mut missed = 0;
    let mut peak = 0;
    let result = thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel::<Job>(2);
        let backlog = &queued;
        let sink = &mut *batch;
        let worker = scope.spawn(move || -> io::Result<()> {
            while let Ok(job) = rx.recv() {
                backlog.fetch_sub(1, Relaxed);
                sink.store(job, files, opts, limit)?;
            }
            Ok(())
        });
        let mut acquire = || -> io::Result<()> {
            // Encoder setup can outlast a short sampling window.
            let start = Instant::now();
            let mut epoch = start;
            let mut next = Duration::ZERO;
            let mut reservation = None;
            let mut previous: Option<Value> = None;
            let mut blocked = None;
            for sample in 0..limit {
                if opts.count.is_none() && next >= duration {
                    break;
                }
                let reserved = reservation.take() == Some(epoch + next);
                if let Some(wait) = next.checked_sub(epoch.elapsed())
                    && !wait.is_zero()
                {
                    thread::sleep(wait);
                }
                let elapsed = epoch.elapsed();
                let timed = opts.count.is_none();
                let drain_only = timed && elapsed >= duration;
                if drain_only && !reserved {
                    break;
                }
                let (scheduled, successor, skipped) =
                    due_slots(next, elapsed, opts.interval, timed, reserved);
                next = successor;
                missed += skipped;
                if queued.load(Relaxed) >= 2 && opts.count.is_none() {
                    blocked = Some(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "Encoder queue full",
                    ));
                    continue;
                }
                let schedule = Schedule {
                    when: epoch + scheduled,
                    drain_only,
                    bounds: timed.then_some((opts.interval, epoch + duration)),
                    next: (!drain_only
                        && sample + 1 < limit
                        && (opts.count.is_some() || next < duration))
                        .then_some(epoch + next),
                };
                let mut frame = match read(schedule) {
                    Ok(frame) => frame,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock && opts.count.is_none() => {
                        blocked = Some(e);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                // The recording worker can collect an already prefetched
                // presentation. Its dispatch time is neither the scheduled
                // deadline nor the timestamp of that presentation.
                let sampled = frame.sampled.saturating_duration_since(start);
                if frame.color["next_reserved"] == true {
                    reservation = schedule.next;
                }
                frame.color["schedule"] = json!({
                    "scheduled_ns":scheduled.as_nanos(),
                    "dispatch_ns":elapsed.as_nanos(),
                    "epoch_ns":epoch.duration_since(start).as_nanos(),
                    "sampled_ns":sampled.as_nanos(),
                });
                if let Some(prev) = &previous {
                    continuous(prev, &frame.color)?;
                } else if let Some(setup) = frame.color["setup_us"].as_u64() {
                    // Device negotiation precedes the sampling window. Keep
                    // it in wall time and sample diagnostics. Never subtract
                    // readback, conversion, queue pressure or later stalls.
                    epoch += Duration::from_micros(setup).min(start.elapsed());
                }
                previous = Some(frame.color.clone());
                let elapsed_ms = sampled.as_millis() as u64;
                peak = peak.max((queued.fetch_add(1, Relaxed) + 1).min(2));
                tx.send(Job {
                    frame,
                    elapsed_ms,
                    sent: Instant::now(),
                })
                .map_err(|_| io::Error::other("Capture encoder stopped"))?;
            }
            if previous.is_none() {
                return Err(blocked.unwrap_or_else(|| io::Error::other("No eligible samples")));
            }
            Ok(())
        };
        let result = acquire();
        drop(tx);
        worker
            .join()
            .map_err(|_| io::Error::other("Capture encoder panicked"))??;
        result
    });
    batch.peak_queue = peak;
    batch.missed = if opts.count.is_none() {
        limit as u64 - batch.frames.len() as u64
    } else {
        missed
    };
    if let (Some(first), Some(last)) = (batch.frames.first(), batch.frames.last()) {
        let span = last.elapsed_ms.saturating_sub(first.elapsed_ms);
        batch.play_ms = if result.is_ok() && opts.count.is_none() {
            (duration.as_millis() as u64).max(span + 1)
        } else {
            span + opts.interval.as_millis() as u64
        };
    }
    result
}

fn record(
    dir: &Path,
    opts: &Series,
    format: Format,
    mut report: Recording,
    read: impl FnMut(Schedule) -> io::Result<Captured>,
) -> io::Result<Recording> {
    fs::create_dir(dir)?;
    let _held = crate::player::hold_route(dir)
        .map_err(|e| io::Error::other(format!("Cannot pin {}: {e}", dir.display())))?;
    let mut batch = Batch::default();
    let result = collect_frames(opts, Some((dir, format)), &mut batch, read).and_then(|()| {
        if opts.gif {
            let gif = dir.join("replay.gif");
            let started = Instant::now();
            publish(&gif, |f| {
                report.encoded_frames =
                    animation::encode(f, &batch, opts.options.quality.unwrap_or(85))?;
                Ok(())
            })?;
            report.gif_encode_us = started.elapsed().as_micros() as u64;
            report.gif = Some(gif);
        }
        Ok(())
    });
    let manifest = dir.join("manifest.json");
    report.path = dir.to_owned();
    report.manifest = manifest.clone();
    report.count = batch.frames.len();
    if let Some(first) = batch.frames.first() {
        report.width = first.width;
        report.height = first.height;
    }
    report.warning = batch
        .frames
        .iter()
        .find_map(|s| s.color["warning"].as_str().map(str::to_owned));
    report.interval_ms = opts.interval.as_millis() as u64;
    report.playback_ms = batch.play_ms;
    report.missed_intervals = batch.missed;
    report.peak_queue = batch.peak_queue;
    report.frame_bytes = batch.bytes;
    report.complete = result.is_ok();
    if let Err(e) = &result {
        report.error = Some(e.to_string());
    }
    let mut details = serde_json::to_value(&report)?;
    details["interval_ns"] = json!(opts.interval.as_nanos());
    if opts.count.is_none() {
        details["duration_ns"] = json!(opts.duration.unwrap_or(DEFAULT_DURATION).as_nanos());
    }
    details["frames"] = json!(batch.frames);
    publish_bytes(&manifest, &serde_json::to_vec_pretty(&details)?)?;
    result.map_err(|e| io::Error::other(format!("{e}. Partial series: {}", manifest.display())))?;
    Ok(report)
}
