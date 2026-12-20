//! Extract original RGB pixels from one verified numbered sample or shot.
//! Playback supplies its fully composited GIF peer on the same time span.
use super::*;
use gatekit_game::{player::hold_route, profiles::publish_private};
use sha2::{Digest, Sha256};
use std::io::Seek;

#[derive(clap::Args)]
pub(crate) struct Options {
    /// A lossless RGB8 shot or a six-digit series PNG.
    png: PathBuf,
    /// For a series, name the adjacent manifest.json.
    #[arg(long)]
    manifest: Option<PathBuf>,
    /// Top-left origin in the recorded PNG, without scaling.
    #[arg(long, value_name = "X,Y,WIDTH,HEIGHT")]
    region: Region,
    /// A new directory in an existing output folder.
    #[arg(long)]
    output: PathBuf,
}

pub(super) fn digest(input: &mut fs::File) -> Result<String> {
    let mut sha = Sha256::new();
    io::copy(input, &mut sha)?;
    input.rewind()?;
    Ok(format!("{:x}", sha.finalize()))
}

fn crop(input: &RgbImage, region: Region) -> RgbImage {
    let [x, y, w, h] = region.0;
    image::imageops::crop_imm(input, x, y, w, h).to_image()
}

fn store(dir: &Path, name: &str, image: &RgbImage) -> Result<Value> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, image.width(), image.height());
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(image.as_raw())?;
        writer.finish()?;
    }
    publish_private(&dir.join(name), None, &bytes, false, || Ok(()))?;
    Ok(
        json!({"file":name,"sha256":format!("{:x}",Sha256::digest(&bytes)),
        "rgb_sha256":format!("{:x}",Sha256::digest(image.as_raw()))}),
    )
}

fn compare(
    manifest: &Path,
    path: &Path,
    region: Region,
    source: &RgbImage,
    size: (u32, u32),
    report: &mut Value,
) -> Result<Option<RgbImage>> {
    let manifest = std::path::absolute(manifest)?;
    if manifest != path.with_file_name("manifest.json") {
        return Err("Use manifest.json beside the selected numbered PNG".into());
    }
    let dir = manifest.parent().ok_or("Missing series directory")?;
    let (series, bytes) = read_series(&manifest)?;
    validate_sources(&series)?;
    let index = series
        .frames
        .iter()
        .position(|sample| path.file_name() == Some(sample.file.as_ref()))
        .ok_or("No matching sample in this series")?;
    let sample = &series.frames[index];
    if size != (sample.width, sample.height) || series.frame_bytes > 512 << 20 {
        return Err("Selected sample size or series budget mismatch".into());
    }
    if series.duration_ns.is_some() && cadence::audit(&series, None)?["complete"] != true {
        return Err("Incomplete renderer cadence".into());
    }
    report["manifest_sha256"] = json!(format!("{:x}", Sha256::digest(bytes)));
    let c = &sample.color;
    report["sample"] = json!({"number":index+1,"frame":c.frame,"generation":c.surface_generation,
        "source_qpc_100ns":c.source_qpc_100ns,"elapsed_ms":sample.elapsed_ms,
        "session":series.session,"pid":series.pid,"created":c.process_creation_filetime,
        "renderer":series.renderer,"image_sha256":c.image_sha256});
    let replay = dir.join("replay.gif");
    if series.encoded_frames == 0 && series.gif.is_none() && !replay.try_exists()? {
        report["series_pixels"] = cadence::content(&series, dir)?;
        return Ok(None);
    }
    if series.encoded_frames == 0
        || !series
            .gif
            .as_ref()
            .is_some_and(|p| p.file_name() == replay.file_name())
    {
        return Err("Ambiguous replay association".into());
    }
    // Reopen only the fixed sibling while this read-only handle denies
    // replacement. Never follow an output location from the manifest.
    let mut file = open(&replay, 1 << 30)?;
    report["gif_sha256"] = json!(digest(&mut file)?);
    let mut selected = None;
    let comparison = compare_series(dir, &series, vec![region], |i, _, display| {
        if i == index
            && let Some(d) = display
        {
            selected = Some(crop(d.image, region));
            report["playback"] = json!({"first_encoded":d.first,"last_encoded":d.last,
                "start_ms":d.start_ms,"end_ms":d.end_ms});
        }
    })?;
    let peer = selected.ok_or("The chosen sample has zero GIF duration")?;
    let mut errors = Errors::default();
    errors.measure(source, &peer, None);
    report["comparison"] = comparison["regions"][0]["samples"][index].clone();
    report["comparison"]["rms_channel_error"] =
        json!((errors.squares as f64 / (3 * errors.pixels) as f64).sqrt());
    Ok(Some(peer))
}

pub(crate) fn run(opts: Options) -> Result<Value> {
    let path = std::path::absolute(&opts.png)?;
    let output = std::path::absolute(&opts.output)?;
    let _inputs = hold_route(path.parent().ok_or("Missing input directory")?)?;
    let _parent = hold_route(output.parent().ok_or("Missing output parent")?)?;
    if output.try_exists()? {
        return Err("Fragment output already exists".into());
    }
    if path
        .extension()
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("png"))
    {
        return Err("Expected a PNG source".into());
    }
    let stem = path
        .file_stem()
        .and_then(|v| v.to_str())
        .ok_or("Invalid source name")?;
    if opts.manifest.is_none() && stem.len() == 6 && stem.bytes().all(|b| b.is_ascii_digit()) {
        return Err("A numbered sample requires --manifest".into());
    }
    let mut file = open(&path, 512 << 20)?;
    let sha = digest(&mut file)?;
    let decoder = image::codecs::png::PngDecoder::new(io::BufReader::new(&file))?;
    let size = decoder.dimensions();
    if !(1..=8192).contains(&size.0)
        || !(1..=8192).contains(&size.1)
        || size.0 * size.1 > 33_177_600
        || decoder.color_type() != image::ColorType::Rgb8
    {
        return Err("Expected a bounded RGB8 PNG".into());
    }
    opts.region.check(size)?;
    let source = crop(
        &image::DynamicImage::from_decoder(decoder)?.into_rgb8(),
        opts.region,
    );
    let mut report = json!({"complete":true,"input":path.file_name().and_then(|n|n.to_str()),"input_sha256":sha,
        "input_size":size,"xywh":opts.region.0});
    let peer = if let Some(manifest) = &opts.manifest {
        compare(manifest, &path, opts.region, &source, size, &mut report)?
    } else {
        None
    };
    fs::create_dir(&output)?;
    let _held = hold_route(&output)?;
    report["source"] = store(&output, "source.png", &source)?;
    if let Some(peer) = peer {
        report["gif"] = store(&output, "gif.png", &peer)?;
    }
    // Publish the receipt last. Only a directory with a complete receipt
    // can be used as evidence if an interrupted write leaves an image.
    publish_private(
        &output.join("fragment.json"),
        None,
        &serde_json::to_vec_pretty(&report)?,
        false,
        || Ok(()),
    )?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scratch(label: &str) -> Result<Scratch> {
        let root = env::current_exe()?.parent().unwrap().canonicalize()?;
        let dir = root.join(format!("fragment-{label}-{}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Scratch(dir))
    }
    #[test]
    fn lower_right_uhd_pixels_survive_export_without_a_resize() -> Result<()> {
        let dir = scratch("edge")?;
        let png = dir.0.join("shot.png");
        let mut full = RgbImage::new(3840, 2160);
        full.put_pixel(3838, 2159, image::Rgb([1, 2, 3]));
        full.put_pixel(3839, 2159, image::Rgb([255, 80, 9]));
        full.save(&png)?;
        let output = dir.0.join("out");
        let opts = |xywh| Options {
            png: png.clone(),
            manifest: None,
            region: Region(xywh),
            output: output.clone(),
        };
        assert!(run(opts([3839, 2159, 2, 1])).is_err());
        assert!(!output.exists());
        let report = run(opts([3838, 2159, 2, 1]))?;
        let fragment = output.join("source.png");
        assert_eq!(
            image::open(&fragment)?.into_rgb8().into_raw(),
            [1, 2, 3, 255, 80, 9]
        );
        assert_eq!(report["input_sha256"], gatekit_game::digest(&png)?);
        assert_eq!(report["source"]["sha256"], gatekit_game::digest(&fragment)?);
        assert!(!output.join("gif.png").exists());
        assert!(run(opts([0, 0, 2, 1])).is_err());
        assert_eq!(
            report,
            serde_json::from_slice::<Value>(&fs::read(output.join("fragment.json"))?)?
        );
        Ok(())
    }

    #[test]
    fn a_coalesced_gif_uses_the_sample_time_and_preserves_dirty_neighbors() -> Result<()> {
        use std::borrow::Cow;
        let dir = scratch("series")?;
        let manifest = dir.0.join("manifest.json");
        let mut s = cadence::tests::fixture()?;
        let mut third: Sample = serde_json::from_value(serde_json::to_value(&s.frames[1])?)?;
        third.file = "000003.png".into();
        third.elapsed_ms += 50;
        third.color.source_qpc_100ns += 500_000;
        third.color.meta["sample_qpc_100ns"] = json!(third.color.source_qpc_100ns);
        third.color.frame += 1;
        s.frames.push(third);
        s.duration_ns = None;
        s.count = 3;
        s.frame_bytes = 0;
        for (i, sample) in s.frames.iter().enumerate() {
            let path = dir.0.join(&sample.file);
            let mut image = RgbImage::from_pixel(2, 1, image::Rgb([10, 20, 30]));
            if i == 2 {
                image.put_pixel(1, 0, image::Rgb([255, 255, 255]));
            }
            image.save(&path)?;
            s.frame_bytes += path.metadata()?.len();
        }
        let opts = |number, output: &str| Options {
            png: dir.0.join(format!("{number:06}.png")),
            manifest: Some(manifest.clone()),
            region: Region([0, 0, 2, 1]),
            output: dir.0.join(output),
        };
        fs::write(&manifest, serde_json::to_vec(&s)?)?;
        assert!(run(opts(1, "png"))?.get("gif").is_none());
        let mut gif = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut gif, 2, 1, &[10, 20, 30, 255, 255, 255])?;
            encoder.set_repeat(gif::Repeat::Infinite)?;
            for (left, delay, indices) in [(0, 25, vec![0, 0]), (1, 5, vec![1])] {
                encoder.write_frame(&gif::Frame {
                    left,
                    width: 2 - left,
                    height: 1,
                    delay,
                    dispose: gif::DisposalMethod::Keep,
                    buffer: Cow::Owned(indices),
                    ..Default::default()
                })?;
            }
        }
        fs::write(dir.0.join("replay.gif"), gif)?;
        assert!(run(opts(2, "stray")).is_err());
        s.encoded_frames = 2;
        s.gif = Some("replay.gif".into());
        fs::write(&manifest, serde_json::to_vec(&s)?)?;
        let merged = run(opts(2, "merged"))?;
        assert_eq!(
            merged["playback"],
            json!({"first_encoded":1,"last_encoded":1,"start_ms":200,"end_ms":250})
        );
        let last = run(opts(3, "changed"))?;
        assert_eq!(last["playback"]["first_encoded"], 2);
        assert_eq!(last["comparison"]["max_channel_error"], 0);
        assert_eq!(
            image::open(dir.0.join("changed/gif.png"))?
                .into_rgb8()
                .into_raw(),
            [10, 20, 30, 255, 255, 255]
        );
        s.frames[1].elapsed_ms = s.frames[0].elapsed_ms + 1;
        s.frames[1].color.source_qpc_100ns = s.frames[0].color.source_qpc_100ns + 10_000;
        s.frames[1].color.meta["sample_qpc_100ns"] = json!(s.frames[1].color.source_qpc_100ns);
        fs::write(&manifest, serde_json::to_vec(&s)?)?;
        assert!(
            run(opts(1, "empty"))
                .unwrap_err()
                .to_string()
                .contains("zero GIF duration")
        );
        assert!(!dir.0.join("empty").exists());
        s.frames[1].file = s.frames[0].file.clone();
        fs::write(&manifest, serde_json::to_vec(&s)?)?;
        assert!(run(opts(1, "ambiguous")).is_err());
        Ok(())
    }
}
