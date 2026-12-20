//! Join saved capture costs to one validated process window. Never follow
//! paths inside a receipt. Only explicit series decoding opens sibling media.
use super::*;
use crate::performance::{audit, location};
use sha2::{Digest, Sha256};

#[derive(clap::Args)]
pub(crate) struct Options {
    /// A timed series manifest or the JSON returned by shot.
    report: PathBuf,
    /// Overlapping raw performance measurement from this exact launch.
    #[arg(long)]
    timing: Option<PathBuf>,
    /// Decode lossless files and compare any replay GIF.
    #[arg(long)]
    pixels: bool,
    /// Verify encoded media lengths and SHA-256 for archival comparison.
    #[arg(long)]
    media: bool,
    /// Original requested duration if the series has no scheduled timestamps.
    #[arg(long)]
    duration_ms: Option<u64>,
}

fn n(v: &Value, key: &str) -> Result<u64> {
    v[key]
        .as_u64()
        .ok_or_else(|| format!("Missing capture field {key}").into())
}

#[derive(Deserialize)]
struct Shot {
    color: Source,
    session: String,
    renderer: String,
    pid: u32,
    source_size: [u32; 2],
    width: u32,
    height: u32,
    bytes: u64,
    path: PathBuf,
}

fn single(receipt: &Shot) -> Result<Value> {
    let c = &receipt.color;
    let m = &c.meta;
    let eligible = n(m, "eligible_qpc_100ns")?;
    let extension = receipt
        .path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    let ext = extension.as_deref();
    if c.session != receipt.session
        || receipt.pid == 0
        || c.profile.is_empty()
        || c.process_creation_filetime == 0
        || c.frame == 0
        || c.surface_generation == 0
        || !matches!(
            (receipt.renderer.as_str(), m["source"].as_str()),
            ("dx11", Some("DXGI swapchain")) | ("vulkan", Some("Vulkan swapchain"))
        )
        || m["stage"] != "present"
        || m["source_size"] != json!(receipt.source_size)
        || eligible == 0
        || eligible > c.source_qpc_100ns
        || n(m, "sample_qpc_100ns")? != c.source_qpc_100ns
        || n(m, "wait_present_us")? != (c.source_qpc_100ns - eligible) / 10
        || receipt.bytes == 0
        || !matches!(ext, Some("png" | "jpg" | "jpeg"))
        || [receipt.width, receipt.height]
            .into_iter()
            .any(|v| !(1..=8192).contains(&v))
    {
        return Err("Invalid still, renderer identity or capture clock".into());
    }
    let total = n(m, "total_us")?;
    let mut stages = json!({});
    for key in [
        "queued",
        "wait_present",
        "submit",
        "readback",
        "copy",
        "transport_queue",
        "transport",
        "conversion",
        "acquisition",
        "encode",
        "write",
    ] {
        let time = n(m, &format!("{key}_us"))?;
        stages[key] = crate::performance::quantiles(vec![time]);
    }
    if ["acquisition", "encode", "write"]
        .into_iter()
        .try_fold(0u64, |sum, key| {
            sum.checked_add(stages[key]["max"].as_u64()?)
        })
        .is_none_or(|minimum| minimum > total)
    {
        return Err("Still stages exceed acquisition to synced publication time".into());
    }
    Ok(
        json!({"complete":true,"kind":"shot","encoding":ext,"size":[receipt.width,receipt.height],
        "source_size":receipt.source_size,"renderer":receipt.renderer,"session":receipt.session,
        "pid":receipt.pid,"generation":c.surface_generation,"frame":c.frame,
        "image_sha256":c.image_sha256,"process_creation_filetime":c.process_creation_filetime,
        "format":m["format"],"space":m["space"],"source":m["source"],
        "frame_bytes":receipt.bytes,"total_us":total,"timings_us":stages}),
    )
}

fn classify(r: &Value) -> Value {
    let full_hd = json!([1920, 1080]);
    let uhd = json!([3840, 2160]);
    let (pixel, limits) = if r["kind"] == "shot"
        && r["source_size"] == full_hd
        && r["size"] == full_hd
        && r["encoding"] == "png"
    {
        (
            "png-1080p",
            json!({"publication_us":r["total_us"],"target_p95_us":500_000}),
        )
    } else if r["kind"] == "gif"
        && (r["source_size"] == uhd || r["source_size"] == full_hd)
        && r["size"] == json!([1280, 720])
        && r["duration_ns"] == 5_000_000_000u64
        && r["interval_ns"] == 100_000_000
        && r["requested"] == 50
    {
        ("gif-720p-10hz", json!({"target_fresh":50}))
    } else if r["kind"] == "series"
        && r["source_size"] == uhd
        && r["size"] == uhd
        && r["duration_ns"] == 4_000_000_000u64
        && r["interval_ns"] == 250_000_000
        && r["requested"] == 16
    {
        let reference = r["renderer"] == "vulkan";
        (
            if reference {
                "vulkan-4k-4hz"
            } else {
                "dx11-4k-4hz"
            },
            json!({"target_fresh":16,"reference_renderer":reference}),
        )
    } else {
        return Value::Null;
    };
    let mut result = json!({"workload":pixel,"limits":limits});
    if !limits["target_fresh"].is_null() {
        result["fresh_target_met"] =
            json!(r["fresh"] == limits["target_fresh"] && r["missed"] == 0);
    }
    result
}

fn attach(r: &mut Value, samples: &[&Source], window: &Value) -> Result<()> {
    let (Some(&first), Some(&last)) = (samples.first(), samples.last()) else {
        return Err("No capture samples".into());
    };
    correlate::match_launch(
        window,
        u32::try_from(n(r, "pid")?)?,
        r["session"].as_str().ok_or("Missing session")?,
        r["renderer"].as_str().ok_or("Missing renderer")?,
        first,
    )?;
    let (start, end) = (
        n(window, "first_qpc_100ns")?,
        n(window, "scheduled_end_qpc_100ns")?,
    );
    let (lo, hi) = if r["kind"] == "shot" {
        (n(&first.meta, "eligible_qpc_100ns")?, last.source_qpc_100ns)
    } else {
        let origin = &r["origin_qpc_100ns"];
        let latest = origin[1].as_u64().ok_or("No last origin")?;
        let finish = latest
            .checked_add(n(r, "duration_ns")?.div_ceil(100))
            .ok_or("Invalid duration")?;
        (
            origin[0].as_u64().ok_or("No first origin")?,
            finish.max(last.source_qpc_100ns),
        )
    };
    if start > lo || end < hi || end <= last.source_qpc_100ns || window["complete"] != true {
        return Err("The full capture schedule and its samples must lie inside one complete performance window".into());
    }
    if let Some(activity) = window.get("activity") {
        let observed = &activity["sample"];
        if observed["sha256"] != r["sha256"]
            || ["kind", "size", "source_size", "interval_ns", "duration_ns"]
                .iter()
                .any(|&field| activity[field] != r[field])
            || n(observed, "begin_qpc_100ns")? > first.source_qpc_100ns
            || n(observed, "published_observed_qpc_100ns")? < last.source_qpc_100ns
        {
            return Err("Receipt does not match the recorded capture request".into());
        }
        r["observed_total_us"] = observed["observed_total_us"].clone();
    }
    let mut matched = json!({"sha256":window["sha256"],"preview_paused":window["preview_pause_acknowledged"],
        "schedule_start_margin_100ns":lo-start,"schedule_end_margin_100ns":end-hi,
        "peak_private_bytes":window["peak_private_bytes"],"peak_working_set_bytes":window["peak_working_set_bytes"],
        "adapters":window["gpu_intervals"].as_array().map(|adapters|
            adapters.iter().map(|a|json!({"dedicated":a["dedicated"],"shared":a["shared"]})).collect::<Vec<_>>())});
    if window.get("frames").is_some() {
        let costs = correlate::Callbacks::sampled_costs(window, samples)?;
        matched["sampled_before_present_ns"] = costs;
        let selected = samples
            .iter()
            .map(|s| ((s.surface_generation, s.frame), s.source_qpc_100ns))
            .collect();
        matched["copy_deadline"] = crate::performance::copy_deadline(
            &window["frames"],
            r["renderer"] == "vulkan",
            Some(&selected),
        )?;
        matched["kind"] = json!("markers");
    } else {
        matched["kind"] = json!("passive");
    }
    r["measurement"] = matched;
    Ok(())
}

fn describe(r: &mut Value, c: &Source, window: Option<&Value>, samples: &[&Source]) -> Result<()> {
    let renderer = r["renderer"].as_str().ok_or("Missing capture renderer")?;
    location(renderer, &c.image_sha256)?;
    let size: [u32; 2] = serde_json::from_value(r["source_size"].clone())?;
    if size.contains(&0) || !c.session.starts_with("gatekit-run-") || c.source_qpc_100ns == 0 {
        return Err("Missing source dimensions, launch or QPC".into());
    }
    r["budget"] = classify(r);
    r["color"] = json!({"input":c.meta["input"],"output":c.meta["output"],"curve":c.meta["curve"],
        "sdr_white_nits":c.meta["sdr_white_nits"],"warning":c.meta["warning"]});
    r["first_source_qpc_100ns"] = json!(c.source_qpc_100ns);
    if let Some(measured) = window {
        attach(r, samples, measured)?;
    }
    Ok(())
}

fn check_media(dir: &Path, series: &Series, report: &mut Value, pixels: bool) -> Result<()> {
    let mut held = Vec::new();
    let mut lengths = 0;
    for frame in &series.frames {
        // inspect() has checked all file names against the numbered sequence.
        let mut file = open(&dir.join(&frame.file), series.frame_bytes - lengths)?;
        let bytes = file.metadata()?.len();
        if bytes == 0 {
            return Err("Empty capture file".into());
        }
        lengths += bytes;
        report["media"][&frame.file] = json!({"bytes":bytes,"sha256":fragment::digest(&mut file)?});
        held.push(file);
    }
    if lengths != series.frame_bytes {
        return Err("Capture lengths differ from manifest".into());
    }
    if series.gif.is_some() {
        let mut gif = open(&dir.join("replay.gif"), u64::MAX)?;
        let bytes = gif.metadata()?.len();
        if bytes == 0 {
            return Err("Empty replay".into());
        }
        report["media"]["replay.gif"] = json!({"bytes":bytes,"sha256":fragment::digest(&mut gif)?});
        report["gif_bytes"] = json!(bytes);
        held.push(gif);
    }
    // Deny write and delete sharing until the independent decoders finish.
    if pixels {
        report["pixels"] = if series.gif.is_some() {
            let quality = compare_series(dir, series, vec![], |_, _, _| {})?;
            report["complete"] = json!(report["complete"] == true && quality["complete"] == true);
            quality
        } else {
            cadence::content(series, dir)?
        };
    }
    Ok(())
}

fn check_still(dir: &Path, receipt: &Shot, r: &mut Value, pixels: bool) -> Result<()> {
    let name = receipt
        .path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("Invalid shot name")?;
    gatekit_game::project::component(name)?;
    let mut input = open(&dir.join(name), 512 * 1024 * 1024)?;
    if input.metadata()?.len() != receipt.bytes {
        return Err("Shot length mismatch".into());
    }
    let digest = fragment::digest(&mut input)?;
    if let Some(expected) = receipt.color.meta["trigger"].get("png_sha256")
        && *expected != digest
    {
        return Err("Triggered PNG digest mismatch".into());
    }
    r["media"][name] = json!({"sha256":digest,"bytes":receipt.bytes});
    if pixels {
        if r["encoding"] != "png" {
            return Err("Pixel checks require PNG files".into());
        }
        let decoder = image::codecs::png::PngDecoder::new(io::BufReader::new(input))?;
        if decoder.dimensions() != (receipt.width, receipt.height)
            || decoder.color_type() != image::ColorType::Rgb8
            || receipt.width * receipt.height > 4096 * 2160
        {
            return Err("Unexpected shot dimensions or encoding".into());
        }
        let rgb = image::DynamicImage::from_decoder(decoder)?.into_rgb8();
        r["pixels"] = json!({"rgb_sha256":format!("{:x}",Sha256::digest(rgb.as_raw()))});
    }
    Ok(())
}

pub(crate) fn inspect(
    path: &Path,
    duration_ms: Option<u64>,
    pixels: bool,
    media: bool,
    window: Option<&Value>,
) -> Result<Value> {
    let mut bytes = vec![];
    let mut input = open(path, 32 * 1024 * 1024)?;
    input.read_to_end(&mut bytes)?;
    #[derive(Deserialize)]
    struct Kind {
        color: Option<serde::de::IgnoredAny>,
    }
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let report = if serde_json::from_slice::<Kind>(&bytes)?.color.is_some() {
        if duration_ms.is_some() {
            return Err("Use --duration-ms only with a series manifest".into());
        }
        let receipt: Shot = serde_json::from_slice(&bytes)?;
        let mut shot = single(&receipt)?;
        shot["sha256"] = json!(hash);
        describe(&mut shot, &receipt.color, window, &[&receipt.color])?;
        if pixels || media {
            check_still(
                path.parent().ok_or("Missing output directory")?,
                &receipt,
                &mut shot,
                pixels,
            )?;
        }
        shot
    } else {
        let series = decode_series(&bytes)?;
        let mut r = cadence::audit(&series, duration_ms)?;
        r["sha256"] = json!(hash);
        let gif = series.gif.is_some();
        let png = series
            .frames
            .iter()
            .enumerate()
            .all(|(i, f)| f.file == format!("{:06}.png", i + 1));
        let jpg = series
            .frames
            .iter()
            .enumerate()
            .all(|(i, f)| f.file == format!("{:06}.jpg", i + 1));
        if !(png || jpg)
            || series.frame_bytes == 0
            || gif != (series.encoded_frames != 0)
            || series.gif_encode_us.is_none()
        {
            return Err(
                "Expected numbered PNG or JPEG frames and consistent GIF publication data".into(),
            );
        }
        r["kind"] = json!(if gif { "gif" } else { "series" });
        r["encoding"] = json!(if png { "png" } else { "jpg" });
        r["gif_encode_publish_us"] = json!(if gif { series.gif_encode_us } else { None });
        r["frame_bytes"] = json!(series.frame_bytes);
        let colors: Vec<_> = series.frames.iter().map(|f| &f.color).collect();
        describe(&mut r, colors[0], window, &colors)?;
        r.as_object_mut().unwrap().remove("positions");
        if pixels || media {
            check_media(
                path.parent().ok_or("Missing capture directory")?,
                &series,
                &mut r,
                pixels,
            )?;
        }
        r
    };
    Ok(report)
}

pub(crate) fn run(options: Options) -> Result<Value> {
    let window = options
        .timing
        .as_ref()
        .map(|f| audit::inspect(f, true))
        .transpose()?;
    inspect(
        &options.report,
        options.duration_ms,
        options.pixels,
        options.media,
        window.as_ref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_targets_use_original_slots_and_source_dimensions() {
        let mut r = json!({"kind":"gif","renderer":"dx11","size":[1280,720],"source_size":[3840,2160],
            "duration_ns":5_000_000_000u64,"interval_ns":100_000_000,"requested":50,
            "fresh":50,"missed":0,"encoded_frames":1});
        assert_eq!(classify(&r)["fresh_target_met"], true);
        r["fresh"] = json!(49);
        r["missed"] = json!(1);
        assert_eq!(classify(&r)["fresh_target_met"], false);
        r["source_size"] = json!([1280, 720]);
        assert!(classify(&r).is_null());
        let mut series = json!({"kind":"series","renderer":"vulkan","size":[3840,2160],"source_size":[3840,2160],
            "duration_ns":4_000_000_000u64,"interval_ns":250_000_000,"requested":16,"fresh":16,"missed":0});
        assert_eq!(classify(&series)["limits"]["reference_renderer"], true);
        series["renderer"] = json!("dx11");
        assert_eq!(classify(&series)["limits"]["reference_renderer"], false);
        series["size"] = json!([1920, 1080]);
        assert!(classify(&series).is_null());
    }

    #[test]
    fn moving_a_series_preserves_proof_while_same_length_changes_are_visible() -> Result<()> {
        let dir = env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("archive-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let root = Scratch(dir);
        let mut series = cadence::tests::fixture()?;
        let (_, image) = crate::performance::image("vulkan")?;
        series.session = "gatekit-run-test".into();
        series.gif_encode_us = Some(0);
        series.frame_bytes = 0;
        for sample in &mut series.frames {
            sample.color.session = series.session.clone();
            sample.color.image_sha256 = image["sha256"].as_str().unwrap().to_owned();
            let path = root.0.join(&sample.file);
            RgbImage::from_pixel(2, 1, image::Rgb([1, 2, 3])).save(&path)?;
            series.frame_bytes += path.metadata()?.len();
        }
        let file = root.0.join("manifest.json");
        fs::write(&file, serde_json::to_vec(&series)?)?;
        let report = inspect(&file, None, true, true, None)?;
        assert_eq!(report["pixels"]["unique_rgb"], 1);
        assert_eq!(report["fresh"], 2);
        let archived = root.0.join("archived");
        fs::create_dir(&archived)?;
        for file in ["manifest.json", "000001.png", "000002.png"] {
            fs::copy(root.0.join(file), archived.join(file))?;
        }
        let moved = archived.join("manifest.json");
        assert_eq!(inspect(&moved, None, true, true, None)?, report);
        let altered = archived.join("000001.png");
        let mut bytes = fs::read(&altered)?;
        bytes[0] ^= 1;
        fs::write(altered, bytes)?;
        assert_ne!(
            inspect(&moved, None, false, true, None)?["media"],
            report["media"]
        );
        assert!(inspect(&moved, None, true, true, None).is_err());
        Ok(())
    }
}
