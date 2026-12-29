use super::*;
use clap::Parser;
use image::{AnimationDecoder, codecs::gif::GifDecoder};
use std::io::BufReader;

pub(super) fn fixture(test: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let parent = std::env::current_exe()?.parent().unwrap().canonicalize()?;
    let path = parent.join(format!("gatekit-capture-{}", unique()));
    fs::create_dir(&path)?;
    let result = test(&path);
    if path.canonicalize()?.parent() != Some(parent.as_path())
        || path.symlink_metadata()?.file_type().is_symlink()
    {
        return Err(io::Error::other("Redirected capture fixture directory"));
    }
    fs::remove_dir_all(path)?;
    result
}

fn frame() -> crate::Frame {
    // Same bottom-up 32-bit BI_RGB layout as screenshot(). Top row red,
    // bottom row blue, including non-alpha bytes in the high channel.
    let mut bmp = vec![0; 54];
    bmp[..2].copy_from_slice(b"BM");
    bmp[2] = 86;
    bmp[10] = 54;
    bmp[14] = 40;
    bmp[18] = 4;
    bmp[22] = 2;
    bmp[26] = 1;
    bmp[28] = 32;
    bmp.extend([255, 0, 0, 0].repeat(4));
    bmp.extend([0, 0, 255, 23].repeat(4));
    crate::Frame {
        color: Value::Null,
        bmp,
        width: 4,
        height: 2,
        title: String::new(),
    }
}

fn sample(opts: &Options) -> io::Result<Captured> {
    Ok(Captured {
        image: Arc::new(opts.resize(frame())?),
        source_size: [4, 2],
        color: json!({"source":"fixture"}),
        sampled: Instant::now(),
        captured_unix_ms: now_ms(),
    })
}

#[test]
fn failed_publication_leaves_only_completed_files_under_a_pinned_route() -> io::Result<()> {
    fixture(|root| {
        let _held = crate::player::hold_route(root)?;
        let previous = root.join("000001.png");
        publish_bytes(&previous, b"published")?;
        for name in ["000002.png", "replay.gif", "manifest.json"] {
            let path = root.join(name);
            let error = publish(&path, |file| {
                file.write_all(b"incomplete")?;
                assert!(!path.try_exists()?);
                Err(io::Error::other("encoder stopped"))
            })
            .unwrap_err();
            assert!(error.to_string().contains("encoder stopped"));
            assert!(!path.try_exists()?);
        }
        assert_eq!(fs::read(previous)?, b"published");
        assert_eq!(fs::read_dir(root)?.count(), 1);
        Ok(())
    })
}

#[test]
fn publication_preserves_racing_destinations_and_unrelated_stages() -> io::Result<()> {
    fixture(|root| {
        let sentinel = root.join(".gatekit-other.tmp");
        fs::write(&sentinel, b"unrelated")?;
        let path = root.join("frame.png");
        let failed = publish(&path, |file| {
            file.write_all(b"staged")?;
            publish_bytes(&path, b"won race")
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&path)?, b"won race");
        assert_eq!(
            publish(&path, |_| panic!(
                "existing names are rejected before encoding"
            ))
            .unwrap_err()
            .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(sentinel)?, b"unrelated");
        assert_eq!(fs::read_dir(root)?.count(), 2);
        Ok(())
    })
}

#[test]
fn a_replaced_stage_is_neither_published_nor_deleted() -> io::Result<()> {
    fixture(|root| {
        let path = root.join("frame.png");
        let stage = root.join("staging.tmp");
        let moved = root.join("moved.tmp");
        let result = crate::profiles::publish_private_with(
            &path,
            Some("staging.tmp"),
            false,
            || Ok(()),
            |file| {
                file.write_all(b"encoded")?;
                fs::rename(&stage, &moved)?;
                fs::write(&stage, b"other owner")
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read(stage)?, b"other owner");
        assert!(!moved.try_exists()?);
        assert!(!path.try_exists()?);
        Ok(())
    })
}

#[test]
fn private_records_can_still_publish_under_a_strict_directory_pin() -> io::Result<()> {
    fixture(|root| {
        let _held = pin(root, true)?;
        let path = root.join("ready.json");
        save(&path, b"{}")?;
        assert!(save(&path, b"new").is_err());
        assert_eq!(fs::read(path)?, b"{}");
        Ok(())
    })
}

#[test]
fn trigger_digest_covers_exactly_the_published_bytes() -> io::Result<()> {
    fixture(|root| {
        let frame = sample(&Options::default())?;
        let mut ordinary = frame.color;
        let plain = encode_still(&frame.image, Format::Png, None, &mut ordinary)?;
        assert!(ordinary.get("trigger").is_none());
        let mut event = json!({"trigger":{"event":"world.leave"}});
        let bytes = encode_still(&frame.image, Format::Png, None, &mut event)?;
        assert_eq!(plain, bytes);
        let file = root.join("one.png");
        publish_bytes(&file, &bytes)?;
        assert_eq!(event["trigger"]["png_sha256"], crate::digest(&file)?);
        assert_eq!(fs::read_dir(root)?.count(), 1);
        assert!(encode_still(&frame.image, Format::Jpeg, None, &mut event).is_err());
        Ok(())
    })
}

#[derive(Parser)]
struct Args {
    #[command(flatten)]
    series: Series,
}

#[derive(Parser)]
struct Animation {
    #[command(flatten)]
    gif: Gif,
}

#[test]
fn simple_dimensions_and_color_preserving_animation() -> io::Result<()> {
    let gif =
        Animation::parse_from(["gif", "--size", "720p", "--fps", "12", "--quality", "95"]).gif;
    assert_eq!(gif.options.size.map(Size::width), Some(None));
    assert_eq!(gif.options.size.map(Size::height), Some(720));
    assert_eq!(gif.fps, 12);
    assert!(Animation::try_parse_from(["gif", "--capture-color", "auto"]).is_err());
    assert!(Animation::try_parse_from(["gif", "--capture-bridge", "tmp"]).is_err());
    assert_eq!(gif.options.resize(frame())?.dimensions(), (4, 2));
    assert!(Animation::try_parse_from(["gif", "--fps", "0"]).is_err());
    assert!(Animation::try_parse_from(["gif", "--size", "540p", "--height", "2"]).is_err());
    assert!(Animation::try_parse_from(["gif", "--size", "1280x0"]).is_err());
    let mut series = Args::parse_from([
        "series",
        "--count",
        "3",
        "--interval",
        "10ms",
        "--size",
        "2x2",
        "--gif",
    ])
    .series;
    let mut batch = Batch::default();
    collect_frames(&series, None, &mut batch, |_| sample(&series.options))?;
    assert_eq!(batch.frames.len(), 3);
    assert!(batch.images.iter().all(|v| matches!(v, GifSample::Rgb(_))));
    assert_eq!(
        batch.retained,
        batch.images.iter().map(|v| v.bytes()).sum::<usize>()
    );
    fixture(|root| {
        let path = root.join("out.gif");
        publish(&path, |f| {
            assert_eq!(animation::encode(f, &batch, 95)?, 1);
            Ok(())
        })?;
        let frames = GifDecoder::new(BufReader::new(File::open(&path)?))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(frames.len(), 1);
        let (n, d) = frames[0].delay().numer_denom_ms();
        assert!(batch.play_ms.abs_diff(u64::from(n / d)) <= 5);
        assert_eq!(frames[0].buffer().dimensions(), (2, 1));
        assert_eq!(fs::read_dir(root)?.count(), 1);
        Ok(())
    })?;
    series.count = Some(2);
    let mut index = 0;
    let mut batch = Batch::default();
    let changed = collect_frames(&series, None, &mut batch, |_| {
        index += 1;
        Ok(Captured {
            color: json!({"source":index}),
            ..sample(&series.options)?
        })
    });
    assert!(
        changed
            .unwrap_err()
            .to_string()
            .contains("pipeline changed")
    );
    Ok(())
}

#[test]
fn black_is_valid_and_device_loss_ends_a_sequence() -> io::Result<()> {
    let opts = Args::parse_from(["series", "--count", "3", "--interval", "5ms", "--gif"]).series;
    let mut batch = Batch::default();
    let mut calls = 0;
    let failure = collect_frames(&opts, None, &mut batch, |_| {
        calls += 1;
        let mut capture = sample(&opts.options)?;
        if calls > 1 {
            capture.image = Arc::new(RgbImage::new(4, 2));
        }
        capture.color["surface_generation"] = json!(if calls < 3 { 1 } else { 2 });
        Ok(capture)
    })
    .unwrap_err();
    assert!(failure.to_string().contains("surface_generation"));
    assert_eq!(calls, 3);
    assert_eq!(batch.images.len(), 2);
    assert!(batch.images[1].rgb()?.iter().all(|&v| v == 0));
    Ok(())
}

#[test]
fn gif_samples_preserve_pixels_and_count_retained_capacity() -> io::Result<()> {
    let mut pixels = Vec::with_capacity(4096);
    pixels.extend([255, 0, 0, 0, 0, 255]);
    let image = RgbImage::from_raw(2, 1, pixels).unwrap();
    let capacity = image.as_raw().capacity();
    assert!(capacity > image.as_raw().len());
    let compressed = GifSample::buffer(image, 2, capacity * 2 - 1)?;
    assert!(matches!(compressed, GifSample::Png(_)));
    assert!(compressed.bytes() < capacity);
    let raw = GifSample::buffer(
        RgbImage::from_raw(2, 1, vec![255, 0, 0, 0, 0, 255]).unwrap(),
        2,
        12,
    )?;
    assert_eq!(raw.bytes(), 6);
    assert_eq!(raw.rgb()?, compressed.rgb()?);
    let overflow = GifSample::buffer(RgbImage::new(2, 1), usize::MAX, FRAME_BUDGET)?;
    assert!(matches!(overflow, GifSample::Png(_)));
    assert!(GifSample::buffer(RgbImage::new(2, 1), 1, 5).is_err());
    Ok(())
}

#[test]
fn gif_buffer_budget_covers_the_default_clip_and_compresses_longer_runs() -> io::Result<()> {
    let default_clip = GifSample::buffer(RgbImage::new(1280, 720), 50, FRAME_BUDGET)?;
    assert!(matches!(default_clip, GifSample::Rgb(_)));
    assert_eq!(default_clip.bytes() * 50, 138_240_000);
    let long_clip = GifSample::buffer(RgbImage::new(1280, 720), 300, FRAME_BUDGET)?;
    assert!(matches!(long_clip, GifSample::Png(_)));
    assert_eq!(long_clip.rgb()?, default_clip.rgb()?);
    Ok(())
}

#[test]
#[ignore = "Timing fixture. Run in release mode with --ignored --nocapture"]
fn gif_sample_cost() -> io::Result<()> {
    // Measure sample retention and lossless retrieval separately.
    // Keep only one sample per iteration and vary the content each time.
    use std::hint::black_box;
    for remaining in [50, 300] {
        let mut capture = Vec::new();
        let mut replay = Vec::new();
        for frame in 0..21 {
            let image = RgbImage::from_fn(1280, 720, |x, y| {
                image::Rgb([(x + frame) as u8, y as u8, (x * y + frame) as u8])
            });
            let start = Instant::now();
            let sample = black_box(GifSample::buffer(
                black_box(image),
                remaining,
                FRAME_BUDGET,
            )?);
            let stored = start.elapsed();
            let start = Instant::now();
            let rgb = black_box(sample.rgb()?);
            let converted = start.elapsed();
            assert_eq!(rgb.dimensions(), (1280, 720));
            if frame > 0 {
                capture.push(stored);
                replay.push(converted);
            }
        }
        capture.sort_unstable();
        replay.sort_unstable();
        println!(
            "remaining={remaining} sample p50={:?} p95={:?}, replay p50={:?} p95={:?}",
            capture[9], capture[18], replay[9], replay[18]
        );
    }
    Ok(())
}

#[test]
fn sampling_arguments_are_bounded() {
    let args = Args::parse_from([
        "series",
        "--duration",
        "1.2s",
        "--interval",
        "100ms",
        "--format",
        "jpg",
        "--quality",
        "75",
    ]);
    assert_eq!(args.series.duration, Some(Duration::from_millis(1200)));
    assert_eq!(args.series.interval, Duration::from_millis(100));
    assert_eq!(args.series.options.encoding(false).unwrap(), Format::Jpeg);
    assert!(Args::try_parse_from(["series", "--count", "2", "--duration", "1s"]).is_err());
    assert!(Args::try_parse_from(["series", "--width", "0"]).is_err());
    assert!(Args::try_parse_from(["series", "--quality", "101"]).is_err());
    assert!(Args::try_parse_from(["series", "--interval", "0"]).is_err());
    assert!(Args::try_parse_from(["series", "--count", "1001"]).is_err());
    let invalid = Options {
        quality: Some(70),
        output: Some("test.png".into()),
        ..Options::default()
    };
    assert!(invalid.encoding(true).is_err());
}

#[test]
fn png_preserves_orientation_and_jpeg_fits_bounds() -> io::Result<()> {
    let opts = Options::default();
    let img = opts.resize(frame())?;
    let png = opts.encoding(true)?.encode(&img, None)?;
    let reader = png::Decoder::new(std::io::Cursor::new(&png))
        .read_info()
        .unwrap();
    assert_eq!(
        reader.info().srgb,
        Some(png::SrgbRenderingIntent::Perceptual)
    );
    let loaded = image::load_from_memory(&png).unwrap().into_rgb8();
    assert_eq!(loaded.get_pixel(0, 0).0, [255, 0, 0]);
    assert_eq!(loaded.get_pixel(0, 1).0, [0, 0, 255]);
    assert_eq!(loaded.dimensions(), (4, 2));
    let opts = Options {
        width: Some(2),
        height: Some(2),
        quality: Some(65),
        output: Some("out.jpg".into()),
        ..opts
    };
    let jpeg = opts
        .encoding(true)?
        .encode(&opts.resize(frame())?, opts.quality)?;
    assert_eq!(image::guess_format(&jpeg).unwrap(), ImageFormat::Jpeg);
    assert_eq!(
        image::load_from_memory(&jpeg)
            .unwrap()
            .into_rgb8()
            .dimensions(),
        (2, 1)
    );
    Ok(())
}

#[test]
fn numbered_frames_replay_and_partial_failure() -> io::Result<()> {
    fixture(|root| {
        let opts =
            Args::parse_from(["series", "--count", "3", "--interval", "10ms", "--gif"]).series;
        let dir = root.join("frames");
        let report = record(&dir, &opts, Format::Png, Recording::default(), |_| {
            sample(&opts.options)
        })?;
        assert_eq!(report.count, 3);
        let manifest: Value = serde_json::from_slice(&fs::read(dir.join("manifest.json"))?)?;
        assert_eq!(manifest["frames"][1]["file"], "000002.png");
        assert_eq!(manifest["interval_ns"], 10_000_000);
        assert!(manifest.get("duration_ns").is_none());
        let mut last = None;
        for frame in manifest["frames"].as_array().unwrap() {
            let timing = &frame["color"]["schedule"];
            let deadline = timing["scheduled_ns"].as_u64().unwrap();
            assert!(last.is_none_or(|v| deadline > v));
            assert_eq!(deadline % 10_000_000, 0);
            assert!(timing["dispatch_ns"].as_u64().unwrap() >= deadline);
            assert_eq!(timing["epoch_ns"], 0);
            assert_eq!(
                timing["sampled_ns"].as_u64().unwrap() / 1_000_000,
                frame["elapsed_ms"].as_u64().unwrap()
            );
            last = Some(deadline);
        }
        let path = dir.join("000001.png");
        let original = fs::read(&path)?;
        assert!(publish_bytes(&path, b"no replacement").is_err());
        assert_eq!(original, fs::read(path)?);
        assert_eq!(fs::read_dir(&dir)?.count(), 5);
        let gif = File::open(dir.join("replay.gif"))?;
        let decoded = GifDecoder::new(BufReader::new(gif))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(report.encoded_frames, 1);
        assert_eq!(decoded[0].buffer().dimensions(), (4, 2));
        let partial = root.join("partial");
        let mut first = true;
        assert!(
            record(&partial, &opts, Format::Jpeg, Recording::default(), |_| {
                if std::mem::take(&mut first) {
                    sample(&opts.options)
                } else {
                    Err(io::Error::other("fixture window disappeared"))
                }
            })
            .is_err()
        );
        let manifest: Value = serde_json::from_slice(&fs::read(partial.join("manifest.json"))?)?;
        assert_eq!(manifest["complete"], false);
        assert_eq!(manifest["count"], 1);
        assert!(partial.join("000001.jpg").is_file());
        assert!(!partial.join("replay.gif").exists());
        Ok(())
    })
}

#[test]
fn manifest_preserves_the_requested_window_and_fractional_interval() -> io::Result<()> {
    fixture(|root| {
        let opts =
            Args::parse_from(["series", "--duration", "1.5ms", "--interval", "2.5ms"]).series;
        let dir = root.join("timed");
        record(&dir, &opts, Format::Png, Recording::default(), |_| {
            sample(&opts.options)
        })?;
        let report: Value = serde_json::from_slice(&fs::read(dir.join("manifest.json"))?)?;
        assert_eq!(report["duration_ns"], 1_500_000);
        assert_eq!(report["interval_ns"], 2_500_000);
        assert_eq!(report["frames"][0]["color"]["schedule"]["scheduled_ns"], 0);
        Ok(())
    })
}

#[test]
fn source_clock_drives_replay_and_cannot_change_in_flight() -> io::Result<()> {
    fixture(|root| {
        let opts = Args::parse_from(["series", "--count", "3", "--interval", "1ms"]).series;
        let mut tick = 0;
        let source = now_ms() + 100;
        let started = Instant::now() + Duration::from_secs(1);
        let mut sample = |_| {
            tick += 1;
            let mut f = sample(&opts.options)?;
            f.color = json!({"frame":tick.min(2),"source":"Vulkan swapchain","source_unix_ms":source+tick*150});
            f.captured_unix_ms = capture_time(&mut f.color);
            f.sampled = started + Duration::from_millis(tick * 150);
            Ok(f)
        };
        let dir = root.join("clock");
        let e = record(&dir, &opts, Format::Png, Recording::default(), &mut sample).unwrap_err();
        assert!(e.to_string().contains("Non-monotonic"));
        let report: Value = serde_json::from_slice(&fs::read(dir.join("manifest.json"))?)?;
        let a = &report["frames"][0];
        let b = &report["frames"][1];
        assert_eq!(report["count"], 2);
        assert_eq!(a["captured_unix_ms"], source + 150);
        assert_eq!(
            b["elapsed_ms"].as_u64().unwrap() - a["elapsed_ms"].as_u64().unwrap(),
            150
        );
        assert!(b["color"]["received_unix_ms"].is_u64());
        Ok(())
    })
}

#[test]
fn gif_uses_cumulative_timestamps() -> io::Result<()> {
    fixture(|root| {
        let times = [92, 285, 442, 620, 822, 983, 1188, 1343];
        let mut batch = Batch {
            play_ms: times.last().unwrap() - times[0] + 180,
            ..Default::default()
        };
        for (i, &elapsed_ms) in times.iter().enumerate() {
            let img = RgbImage::from_pixel(2, 2, image::Rgb([(i * 24) as u8; 3]));
            batch.images.push(GifSample::Rgb(Arc::new(img)));
            batch.frames.push(Sample {
                file: String::new(),
                elapsed_ms,
                captured_unix_ms: elapsed_ms,
                color: Value::Null,
                width: 2,
                height: 2,
            });
        }
        let path = root.join("timed.gif");
        publish(&path, |f| animation::encode(f, &batch, 85).map(|_| ()))?;
        let decoded = GifDecoder::new(BufReader::new(File::open(path)?))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(decoded.len(), times.len());
        let mut total = 0u64;
        for (frame, expected) in decoded.iter().zip(times) {
            assert!(total.abs_diff(expected - times[0]) <= 5);
            let (n, d) = frame.delay().numer_denom_ms();
            total += u64::from(n / d);
        }
        assert_eq!(total, 1430);
        Ok(())
    })
}

#[test]
fn a_reserved_image_does_not_consume_an_unexpired_sampling_interval() {
    let ms = Duration::from_millis;
    let slot = |due, elapsed, reserved| due_slots(ms(due), ms(elapsed), ms(100), true, reserved);
    // A slow camera cut can leave two consecutive frames already claimed
    // when acquisition resumes. Only the elapsed 3000 ms slot was lost.
    assert_eq!(slot(2900, 3195, true), (ms(2900), ms(3100), 1));
    assert_eq!(slot(3300, 3468, true), (ms(3300), ms(3400), 0));
    assert_eq!(slot(3500, 3637, true), (ms(3500), ms(3600), 0));
    assert_eq!(slot(2900, 3195, false), (ms(3100), ms(3200), 2));
    assert_eq!(slot(2900, 3200, false), (ms(3200), ms(3300), 3));
    assert_eq!(slot(3100, 3199, true), (ms(3100), ms(3200), 0));
    assert_eq!(
        due_slots(ms(2900), ms(3195), ms(100), false, true),
        (ms(2900), ms(3200), 2)
    );
}

#[test]
fn slow_sampling_reports_missed_intervals() -> io::Result<()> {
    fixture(|root| {
        let opts = Args::parse_from(["series", "--count", "2", "--interval", "5ms"]).series;
        let result = record(
            &root.join("slow"),
            &opts,
            Format::Png,
            Recording::default(),
            |_| {
                thread::sleep(Duration::from_millis(25));
                sample(&opts.options)
            },
        )?;
        assert_eq!(result.count, 2);
        assert!(result.missed_intervals >= 3);
        Ok(())
    })
}

#[test]
fn capture_output_rejects_a_redirected_directory() -> io::Result<()> {
    fixture(|root| {
        let canonical = fs::canonicalize(root)?;
        assert_eq!(drive_path(&canonical)?, drive_path(root)?);
        let other = root.join("unrelated");
        fs::create_dir(&other)?;
        let redirect = root.join("Captures");
        junction::create(&other, &redirect)?;
        let result = destination(
            &canonical,
            "gatekit-run-fixture",
            &Options::default(),
            "shot.png".into(),
        );
        junction::delete(&redirect)?;
        assert!(result.is_err());
        assert_eq!(fs::read_dir(other)?.count(), 0);
        Ok(())
    })
}

#[test]
fn padded_ramp_and_fractional_filter_match_linear_reference() -> io::Result<()> {
    let mut data = Vec::new();
    for v in 0..=255u8 {
        data.extend([255 - v, v, v, 23]);
    }
    data.extend([0x55; 8]);
    let image = resize::bgrx(&data, 256, 1, 1032, true, Bounds::default())?;
    let png = Format::Png.encode(&image, None)?;
    let decoded = image::load_from_memory(&png).unwrap().into_rgb8();
    for v in 0..=255u8 {
        assert_eq!(decoded.get_pixel(v as u32, 0).0, [v, v, 255 - v]);
    }
    let bounds = Bounds::from(&Options {
        width: Some(2),
        ..Options::default()
    });
    let data = [
        0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 1, 0x55, 0x55, 0x55, 0x55,
    ];
    let image = resize::bgrx(&data, 3, 1, 16, true, bounds)?;
    // A half white pixel and a whole black pixel carry 1/3 linear light.
    let expected = ((1.055 * (1.0_f64 / 3.0).powf(1. / 2.4) - 0.055) * 255.).round() as u8;
    assert_eq!(image.as_raw(), &[expected; 6]);
    assert!(resize::bgrx(&data, 3, 2, 16, true, bounds).is_err());
    let bounds = Bounds::from(&Options {
        width: Some(1),
        ..Options::default()
    });
    let half = resize::bgrx(&data, 2, 1, 8, true, bounds)?;
    assert_eq!(half.as_raw(), &[188; 3]);
    Ok(())
}

fn decoded_gif(path: &Path) -> io::Result<Vec<image::Frame>> {
    GifDecoder::new(BufReader::new(File::open(path)?))
        .map_err(io::Error::other)?
        .into_frames()
        .collect_frames()
        .map_err(io::Error::other)
}

#[test]
fn jpeg_series_animation_uses_lossless_input_and_keeps_dirty_rectangles() -> io::Result<()> {
    fixture(|root| {
        let opts = Args::parse_from([
            "series",
            "--gif",
            "--count",
            "4",
            "--interval",
            "10ms",
            "--quality",
            "1",
        ])
        .series;
        let mut i = 0;
        let mut expected = Vec::new();
        let dir = root.join("jpeg");
        let report = record(&dir, &opts, Format::Jpeg, Recording::default(), |slot| {
            let mut image = RgbImage::from_pixel(13, 9, image::Rgb([5, 6, 7]));
            image.put_pixel(0, 0, image::Rgb([255, 255, 255]));
            image.put_pixel(
                8,
                3,
                image::Rgb(if i == 1 || i == 2 {
                    [255, 0, 0]
                } else {
                    [5, 6, 7]
                }),
            );
            if i != 2 {
                expected.push(image.clone());
            }
            i += 1;
            Ok(Captured {
                image: Arc::new(image),
                source_size: [13, 9],
                // Keep distinct GIF ticks even when the sampler wakes up late.
                sampled: slot.when,
                ..sample(&opts.options)?
            })
        })?;
        let path = report.gif.unwrap();
        assert_eq!((report.count, report.encoded_frames), (4, 3));
        let decoded = decoded_gif(&path)?;
        assert_eq!(decoded.len(), 3);
        for (image, original) in decoded.iter().zip(&expected) {
            for (pixel, source) in image.buffer().pixels().zip(original.pixels()) {
                assert_eq!(pixel.0[..3], source.0);
            }
        }
        let jpeg = image::open(dir.join("000002.jpg")).unwrap().into_rgb8();
        assert_ne!(jpeg, expected[1]);
        let mut gif = gif::DecodeOptions::new()
            .read_info(File::open(path)?)
            .map_err(io::Error::other)?;
        assert_eq!(gif.repeat(), gif::Repeat::Infinite);
        assert!(gif.global_palette().is_some());
        for i in 0..3 {
            let frame = gif.read_next_frame().map_err(io::Error::other)?.unwrap();
            assert_eq!(frame.dispose, gif::DisposalMethod::Keep);
            assert!(frame.palette.is_none());
            if i != 0 {
                assert_eq!(
                    (frame.left, frame.top, frame.width, frame.height),
                    (8, 3, 1, 1)
                );
            }
        }
        Ok(())
    })
}

#[test]
fn a_full_palette_preserves_every_channel_and_drops_sub_tick_rectangles() -> io::Result<()> {
    fixture(|root| {
        let mut batch = Batch {
            play_ms: 220,
            ..Default::default()
        };
        // Durations below a centisecond can round to zero. The other
        // pairs hold the same image across a nonzero source boundary.
        for (i, (elapsed_ms, shift)) in
            [(0, 7), (1, 0), (7, 1), (40, 1), (80, 9), (81, 2), (150, 2)]
                .into_iter()
                .enumerate()
        {
            let image = RgbImage::from_fn(256, 1, |x, _| {
                let n = (x as u8).wrapping_add(shift);
                image::Rgb([n, 255 - n, n ^ 85])
            });
            batch.images.push(if i % 2 == 0 {
                GifSample::Rgb(Arc::new(image))
            } else {
                GifSample::Png(Format::Png.encode(&image, None)?.into_boxed_slice())
            });
            batch.frames.push(Sample {
                elapsed_ms,
                captured_unix_ms: elapsed_ms,
                width: 256,
                height: 1,
                file: String::new(),
                color: Value::Null,
            });
        }
        let path = root.join("palette.gif");
        publish(&path, |file| {
            assert_eq!(animation::encode(file, &batch, 85)?, 3);
            Ok(())
        })?;
        let frames = decoded_gif(&path)?;
        assert_eq!(frames.len(), 3);
        for (decoded, (index, delay)) in frames.iter().zip([(1, 10), (2, 70), (5, 140)]) {
            let expected = batch.images[index].rgb()?;
            let (n, d) = decoded.delay().numer_denom_ms();
            assert_eq!(n / d, delay);
            for (source, actual) in expected.pixels().zip(decoded.buffer().pixels()) {
                assert_eq!(actual.0, [source[0], source[1], source[2], 255]);
            }
        }
        Ok(())
    })
}

#[test]
fn static_hud_survives_flash_camera_cut_and_fade_in_global_palette() -> io::Result<()> {
    fixture(|root| {
        let times = [0, 113, 249, 398, 411, 511];
        let mut batch = Batch {
            play_ms: 616,
            ..Default::default()
        };
        for (i, elapsed_ms) in times.into_iter().enumerate() {
            let image = RgbImage::from_fn(128, 48, |x, y| {
                let shade = (x * 143 + y * 53) as u8;
                image::Rgb(if y < 4 && i != 5 {
                    [248, 235, 123]
                } else {
                    match i {
                        0 => [shade / 9, y as u8 / 2, shade / 5],
                        1 => [255, 244, 226],
                        2 => [x as u8 * 2, y as u8 * 5, shade],
                        3 => [shade / 2, shade / 3, shade / 6],
                        4 => [shade / 18, shade / 15, shade / 20],
                        _ => [0; 3],
                    }
                })
            });
            batch.images.push(GifSample::Rgb(Arc::new(image)));
            batch.frames.push(Sample {
                file: String::new(),
                elapsed_ms,
                captured_unix_ms: elapsed_ms,
                color: Value::Null,
                width: 128,
                height: 48,
            });
        }
        let path = root.join("palette.gif");
        publish(&path, |f| animation::encode(f, &batch, 85).map(|_| ()))?;
        let decoded = decoded_gif(&path)?;
        assert_eq!(decoded.len(), times.len());
        let marker = decoded[0].buffer().get_pixel(1, 1);
        let mut elapsed = 0u64;
        for (i, frame) in decoded.iter().enumerate() {
            assert!(elapsed.abs_diff(times[i]) <= 5);
            if i != 5 {
                assert_eq!(frame.buffer().get_pixel(1, 1), marker);
            }
            let (n, d) = frame.delay().numer_denom_ms();
            elapsed += u64::from(n / d);
            let source = batch.images[i].rgb()?;
            let mut error = 0u64;
            for (a, b) in frame.buffer().pixels().zip(source.pixels()) {
                for c in 0..3 {
                    error += u64::from(a[c].abs_diff(b[c]));
                }
            }
            assert!(
                error < 3 * 128 * 48 * 14,
                "excessive palette error in frame {i}"
            );
        }
        assert!(elapsed.abs_diff(batch.play_ms) <= 5);
        assert!(
            decoded
                .last()
                .unwrap()
                .buffer()
                .pixels()
                .all(|p| p[0] <= 4 && p[1] <= 4 && p[2] <= 4)
        );
        Ok(())
    })
}

#[test]
fn long_holds_split_without_truncating_elapsed_time() -> io::Result<()> {
    fixture(|root| {
        let mut batch = Batch {
            play_ms: 700_010,
            ..Default::default()
        };
        for elapsed_ms in [0, 580_000] {
            batch
                .images
                .push(GifSample::Rgb(Arc::new(RgbImage::new(2, 1))));
            batch.frames.push(Sample {
                file: String::new(),
                elapsed_ms,
                captured_unix_ms: elapsed_ms,
                color: Value::Null,
                width: 2,
                height: 1,
            });
        }
        let path = root.join("hold.gif");
        publish(&path, |f| animation::encode(f, &batch, 85).map(|_| ()))?;
        let frames = decoded_gif(&path)?;
        assert_eq!(frames.len(), 2);
        let ms = frames
            .iter()
            .map(|f| {
                let (n, d) = f.delay().numer_denom_ms();
                n / d
            })
            .sum::<u32>();
        assert_eq!(ms, 700_010);
        Ok(())
    })
}
#[test]
fn observer_preserves_frame_requests_and_owns_output_paths() {
    use gatekit_session::capture::Request as Frame;

    let size = Some("320x180".parse().unwrap());
    let interval = Duration::from_millis(83);
    let duration = Duration::from_secs(3);
    let Request::Shot(shot) = Frame::Shot(size).into() else {
        panic!("Expected a still");
    };
    let Request::Gif(animation) = Frame::Gif {
        size,
        duration,
        fps: 19,
    }
    .into() else {
        panic!("Expected a GIF");
    };
    let Request::Series(series) = Frame::Series {
        size,
        interval,
        duration: None,
        count: Some(7),
        gif: true,
    }
    .into() else {
        panic!("Expected a series");
    };
    for options in [&shot, &animation.options, &series.options] {
        assert_eq!(options.size, size);
        assert!(options.output.is_none());
        assert!(options.format.is_none() && options.quality.is_none());
    }
    assert_eq!(animation.fps, 19);
    assert_eq!(animation.duration, duration);
    assert!(series.gif);
    assert_eq!(series.count, Some(7));
    assert!(series.duration.is_none());
    assert_eq!(series.interval, interval);
}
