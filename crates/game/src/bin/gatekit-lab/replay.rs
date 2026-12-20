//! Inspect the actual files, independently of the capture resampler and encoder.
use super::*;
use image::{ImageDecoder, RgbImage};
use serde::Deserialize;
use std::{collections::HashSet, io::Read, os::windows::fs::OpenOptionsExt};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

#[path = "cadence.rs"]
pub(super) mod cadence;
#[path = "correlate.rs"]
pub(super) mod correlate;
#[path = "fragment.rs"]
pub(super) mod fragment;
#[cfg(feature = "frame-research")]
#[path = "overhead.rs"]
pub(super) mod overhead;
#[path = "regions.rs"]
mod regions;
pub(super) use regions::Region;

#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
struct Series {
    complete: bool,
    session: String,
    count: usize,
    encoded_frames: usize,
    gif: Option<PathBuf>,
    #[cfg(feature = "frame-research")]
    gif_encode_us: Option<u64>,
    playback_ms: u64,
    missed_intervals: u64,
    frames: Vec<Sample>,
    renderer: String,
    pid: u32,
    interval_ms: u64,
    interval_ns: Option<u64>,
    duration_ns: Option<u64>,
    peak_queue: usize,
    frame_bytes: u64,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
struct Sample {
    file: String,
    elapsed_ms: u64,
    width: u32,
    height: u32,
    color: Source,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
struct Source {
    session: String,
    profile: String,
    image_sha256: String,
    process_creation_filetime: u64,
    source_qpc_100ns: u64,
    surface_generation: u64,
    frame: u64,
    #[serde(flatten)]
    meta: Value,
}

pub(super) fn open(path: &Path, limit: u64) -> Result<fs::File> {
    let file = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    gatekit_game::validate_private_handle(&file, path)?;
    if file.metadata()?.len() > limit {
        return Err(format!("File exceeds {limit} bytes: {}", path.display()).into());
    }
    Ok(file)
}

fn read_series(manifest: &Path) -> Result<(Series, Vec<u8>)> {
    let mut bytes = Vec::new();
    open(manifest, 32 * 1024 * 1024)?.read_to_end(&mut bytes)?;
    Ok((decode_series(&bytes)?, bytes))
}

fn decode_series(bytes: &[u8]) -> Result<Series> {
    let series: Series = serde_json::from_slice(bytes)?;
    if !series.complete
        || series.frames.is_empty()
        || series.frames.len() != series.count
        || series.count > 1000
    {
        return Err("Invalid or incomplete series".into());
    }
    Ok(series)
}

#[derive(Default)]
struct Errors {
    absolute: u64,
    squares: u64,
    worst: u8,
    stationary: u64,
    flicker: u64,
    pixels: u64,
}

impl Errors {
    fn measure(
        &mut self,
        source: &RgbImage,
        decoded: &RgbImage,
        prior: Option<&(RgbImage, RgbImage)>,
    ) {
        for (&a, &b) in source.as_raw().iter().zip(decoded.as_raw()) {
            let diff = a.abs_diff(b);
            self.absolute += u64::from(diff);
            self.squares += u64::from(diff).pow(2);
            self.worst = self.worst.max(diff);
        }
        self.pixels += u64::from(source.width()) * u64::from(source.height());
        if let Some((png, gif)) = prior {
            for ((a, b), (c, d)) in png
                .pixels()
                .zip(source.pixels())
                .zip(gif.pixels().zip(decoded.pixels()))
            {
                if a == b {
                    self.stationary += 1;
                    self.flicker += u64::from(c != d);
                }
            }
        }
    }
}

fn composite(
    image: &mut RgbImage,
    palette: &[u8],
    frame: &gif::Frame<'_>,
    first: bool,
    hold: bool,
) -> Result<()> {
    let (x, y, w, h) = (
        u32::from(frame.left),
        u32::from(frame.top),
        u32::from(frame.width),
        u32::from(frame.height),
    );
    if frame.dispose != gif::DisposalMethod::Keep
        || frame.palette.is_some()
        || frame.transparent.is_some()
        || w == 0
        || h == 0
        || x + w > image.width()
        || y + h > image.height()
        || (first && (w, h) != image.dimensions())
        || frame.buffer.len() != (w * h) as usize
    {
        return Err("Expected opaque, in-bounds GIF rectangles with one retained palette".into());
    }
    let colors = palette.as_chunks::<3>().0;
    let stride = image.width() as usize * 3;
    let buffer: &mut [u8] = image;
    for (i, row) in frame.buffer.chunks_exact(w as usize).enumerate() {
        let start = (y as usize + i) * stride + x as usize * 3;
        for (dest, &index) in buffer[start..start + row.len() * 3]
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(row)
        {
            let color = colors.get(index as usize).ok_or("Invalid GIF index")?;
            if hold && dest != color {
                return Err("GIF pixels changed during a split hold".into());
            }
            *dest = *color;
        }
    }
    Ok(())
}

fn open_source(
    dir: &Path,
    index: usize,
    sample: &Sample,
    size: (u32, u32),
) -> Result<(RgbImage, u64)> {
    // A manifest may have been moved. Only read its own numbered PNGs.
    let name = format!("{:06}.png", index + 1);
    if sample.file != name || (sample.width, sample.height) != size {
        return Err("Expected a matching lossless PNG series".into());
    }
    let input = open(&dir.join(name), 512 * 1024 * 1024)?;
    let bytes = input.metadata()?.len();
    let decoder = image::codecs::png::PngDecoder::new(io::BufReader::new(input))?;
    if decoder.dimensions() != size || decoder.color_type() != image::ColorType::Rgb8 {
        return Err("Unexpected PNG layout".into());
    }
    Ok((
        image::DynamicImage::from_decoder(decoder)?.into_rgb8(),
        bytes,
    ))
}

fn ticks(ms: u64) -> u64 {
    ms / 10 + u64::from(ms % 10 >= 5)
}

#[derive(Default)]
struct Playback {
    until: u64,
    encoded: usize,
    last_delay: u16,
}
impl Playback {
    fn advance(
        &mut self,
        reader: &mut gif::Decoder<impl Read>,
        image: &mut RgbImage,
        palette: &[u8],
        start: u64,
        end: u64,
    ) -> Result<()> {
        // Several samples may share one rectangle. Its delay is limited
        // to 65535 ticks, so a long hold may need identical continuations
        // inside a sample, even when the source never changes.
        while self.until < end {
            let hold = self.until > start;
            if self.until < start || (hold && self.last_delay != u16::MAX) {
                return Err("GIF delay disagrees with the sample clock".into());
            }
            let frame = reader.read_next_frame()?.ok_or("Truncated GIF timeline")?;
            if frame.delay == 0 {
                return Err("Zero GIF delay".into());
            }
            composite(image, palette, frame, self.encoded == 0, hold)?;
            self.encoded += 1;
            self.last_delay = frame.delay;
            self.until += u64::from(frame.delay);
            // The terminator may be in the next sub-block after exactly
            // filling the rectangle. Drain it while decoding is still active.
            if reader.fill_buffer(&mut [0])? {
                return Err("Excess GIF pixels".into());
            }
        }
        Ok(())
    }
}

fn decoder() -> gif::DecodeOptions {
    let mut options = gif::DecodeOptions::new();
    options.check_frame_consistency(true);
    options.check_lzw_end_code(true);
    options
}

pub(super) fn compare(manifest: &Path, regions: Vec<Region>) -> Result<Value> {
    let dir = manifest.parent().ok_or("Missing series directory")?;
    let (series, _) = read_series(manifest)?;
    compare_series(dir, &series, regions, |_, _, _| {})
}

fn validate_sources(series: &Series) -> Result<()> {
    let first = &series.frames[0];
    cadence::origin(series)?;
    let mut previous = None;
    for (i, sample) in series.frames.iter().enumerate() {
        let c = &sample.color;
        if c.session != series.session
            || c.profile != first.color.profile
            || c.image_sha256 != first.color.image_sha256
            || c.process_creation_filetime != first.color.process_creation_filetime
            || c.surface_generation != first.color.surface_generation
            || [
                "player_session",
                "profile_id",
                "source",
                "client_window",
                "stage",
                "layers",
                "format",
                "space",
                "curve",
                "output",
            ]
            .iter()
            .any(|k| c.meta.get(k) != first.color.meta.get(k))
            || c.frame == 0
            || c.source_qpc_100ns == 0
            || c.meta
                .get("sample_qpc_100ns")
                .is_some_and(|v| *v != c.source_qpc_100ns)
            || sample.file != format!("{:06}.png", i + 1)
            || (sample.width, sample.height) != (first.width, first.height)
            || previous.is_some_and(|(frame, t, elapsed)| {
                c.frame <= frame || c.source_qpc_100ns <= t || sample.elapsed_ms < elapsed
            })
        {
            return Err(format!(
                "Changed source identity, PNG order or invalid sample clock at frame {}",
                i + 1
            )
            .into());
        }
        previous = Some((c.frame, c.source_qpc_100ns, sample.elapsed_ms));
    }
    Ok(())
}

struct Displayed<'a> {
    image: &'a RgbImage,
    first: usize,
    last: usize,
    start_ms: u64,
    end_ms: u64,
}

fn compare_series(
    dir: &Path,
    series: &Series,
    regions: Vec<Region>,
    mut observe: impl FnMut(usize, &RgbImage, Option<Displayed<'_>>),
) -> Result<Value> {
    validate_sources(series)?;
    let frames = &series.frames;
    let first = &frames[0];
    let mut reader =
        decoder().read_info(io::BufReader::new(open(&dir.join("replay.gif"), u64::MAX)?))?;
    let size = (u32::from(reader.width()), u32::from(reader.height()));
    if size.0 == 0 || size.1 == 0 || size.0 * size.1 > 33_177_600 {
        return Err("Invalid GIF dimensions".into());
    }
    let palette = reader.global_palette().ok_or("No global palette")?.to_vec();
    let mut image = RgbImage::new(size.0, size.1);
    let mut traces = regions::profiles(regions, size)?;
    let mut omitted = Vec::new();
    let mut prior = None;
    let mut measured = Errors::default();
    let mut fresh = HashSet::new();
    let mut playback = Playback::default();
    let mut bytes = 0u64;
    let mut compared = 0;
    let duration = ticks(series.playback_ms).max(1);
    for (i, sample) in frames.iter().enumerate() {
        let c = &sample.color;
        fresh.insert((c.surface_generation, c.frame));
        let delta = sample
            .elapsed_ms
            .checked_sub(first.elapsed_ms)
            .ok_or("Invalid sample time")?;
        let start = ticks(delta);
        let end_ms = if let Some(next) = frames.get(i + 1) {
            if next.elapsed_ms < sample.elapsed_ms {
                return Err("Reversed sample order".into());
            }
            next.elapsed_ms - first.elapsed_ms
        } else {
            series.playback_ms
        };
        let end = if i + 1 == frames.len() {
            duration
        } else {
            ticks(end_ms)
        };
        if delta > end_ms || start > end || end > duration || end > u64::MAX / 10 {
            return Err("Sample outside playback".into());
        }
        let (png, len) = open_source(dir, i, sample, size)?;
        bytes += len;
        if start < end {
            let first = playback.encoded + usize::from(playback.until == start);
            playback.advance(&mut reader, &mut image, &palette, start, end)?;
            observe(
                i,
                &png,
                Some(Displayed {
                    image: &image,
                    first,
                    last: playback.encoded,
                    start_ms: start * 10,
                    end_ms: end * 10,
                }),
            );
        } else {
            omitted.push(i + 1);
            observe(i, &png, None);
        }
        for trace in &mut traces {
            trace.observe(
                sample,
                &png,
                (start != end).then_some(&image),
                prior.as_ref(),
                delta..end_ms,
                start * 10..end * 10,
            );
        }
        if start == end {
            continue;
        }
        measured.measure(&png, &image, prior.as_ref());
        prior = Some((png, image.clone()));
        compared += 1;
    }
    let Playback { until, encoded, .. } = playback;
    if reader.read_next_frame()?.is_some()
        || reader.repeat() != gif::Repeat::Infinite
        || until != duration
        || encoded != series.encoded_frames
        || compared == 0
        || bytes != series.frame_bytes
    {
        return Err("PNG byte count, loop, frame count or final hold does not match".into());
    }
    let channels = (measured.pixels * 3) as f64;
    Ok(json!({
        "complete": measured.flicker==0 && fresh.len()==series.count,
        "size":size,"samples":series.count,"fresh":fresh.len(),"compared":compared,
        "encoded":encoded,"playback_ms":until*10,"missed_intervals":series.missed_intervals,
        "zero_delay_samples":omitted,"regions":traces.into_iter().map(regions::Profile::report).collect::<Vec<_>>(),
        "stationary_pixel_pairs":measured.stationary,"flickering_pixel_pairs":measured.flicker,
        "mean_absolute_channel_error":measured.absolute as f64/channels,
        "rms_channel_error":(measured.squares as f64/channels).sqrt(),
        "max_channel_error":measured.worst
    }))
}

#[test]
fn a_full_pixel_count_does_not_validate_an_unterminated_lzw_stream() -> Result<()> {
    let header = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x01\0\x01\0\0\x02";
    // LSB-first three-bit codes: clear (4), pixel (0), end (5).
    for data in [&[2, 0x44, 0x01, 0, 0x3b][..], &[1, 0x44, 1, 0x01, 0, 0x3b]] {
        let complete = [header.as_slice(), data].concat();
        let mut good = decoder().read_info(complete.as_slice())?;
        assert_eq!(good.read_next_frame()?.unwrap().buffer.as_ref(), &[0]);
        assert!(!good.fill_buffer(&mut [0])?);
        assert!(good.read_next_frame()?.is_none());
    }
    let incomplete = [header.as_slice(), &[1, 0x04, 0, 0x3b]].concat();
    let mut bad = decoder().read_info(incomplete.as_slice())?;
    assert!(bad.read_next_frame().is_err() || bad.fill_buffer(&mut [0]).is_err());
    Ok(())
}

#[test]
fn split_holds_require_a_full_delay_and_an_unchanged_rectangle() -> Result<()> {
    let palette = [0, 0, 0, 10, 20, 30];
    for (delay, next, valid) in [(u16::MAX, 0, true), (u16::MAX, 1, false), (60000, 0, false)] {
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, 1, 1, &palette)?;
            for (delay, index) in [(delay, 0), (4466, next)] {
                encoder.write_frame(&gif::Frame {
                    width: 1,
                    height: 1,
                    delay,
                    dispose: gif::DisposalMethod::Keep,
                    buffer: std::borrow::Cow::Owned(vec![index]),
                    ..Default::default()
                })?;
            }
        }
        let mut decoder = decoder().read_info(bytes.as_slice())?;
        let mut image = RgbImage::new(1, 1);
        let mut playback = Playback::default();
        playback.advance(&mut decoder, &mut image, &palette, 0, 58_000)?;
        let result = playback.advance(&mut decoder, &mut image, &palette, 58_000, 70_001);
        assert_eq!(result.is_ok(), valid);
        if valid {
            assert_eq!((playback.encoded, playback.until), (2, 70_001));
            assert!(decoder.read_next_frame()?.is_none());
        }
    }
    Ok(())
}

#[test]
fn identical_sources_must_retain_their_decoded_colors() {
    let a = RgbImage::new(2, 1);
    let mut b = a.clone();
    b.put_pixel(1, 0, image::Rgb([30, 10, 20]));
    let mut errors = Errors::default();
    errors.measure(&a, &b, Some(&(a.clone(), a.clone())));
    assert_eq!(
        (errors.stationary, errors.flicker, errors.worst),
        (2, 1, 30)
    );
    errors.measure(&b, &a, Some(&(a.clone(), a.clone())));
    assert_eq!((errors.stationary, errors.flicker), (3, 1));
    assert_eq!([4, 5, 14, 15, 999].map(ticks), [0, 1, 1, 2, 100]);
}
