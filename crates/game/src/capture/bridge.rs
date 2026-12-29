//! A private Player session publishes a descriptor once. Raw frames arrive
//! through a bounded anonymous section, with color tied to the surface.
use super::{
    Bounds, RgbImage, Target, packed, pin, resize, save,
    transport::{Receiver, descriptor},
};
use serde_json::{Value, json};
use std::{fs, io, path::Path, sync::LazyLock, time::Instant};

use gatekit_capture::{LIGHT, WHITE, pq_nits, rec709};
const LAYER: &str = "VK_LAYER_GATEKIT_capture";

/// Use one loader manifest for the selected renderer, never machine-wide
/// layer registration. This directory is unique to the pinned Player plan.
pub(crate) fn configure(
    command: &mut std::process::Command,
    plan: &crate::player::Plan,
    dll: &Path,
) -> io::Result<fs::File> {
    let dir = plan.state.join(format!("Capture-{}", plan.session));
    fs::create_dir(&dir)?;
    if plan.exe.ends_with("bg3_dx11.exe") {
        let file = dir.join("dx11.json");
        save(
            &file,
            &serde_json::to_vec(&json!({"session":plan.session,"renderer":"dx11"}))?,
        )?;
        return pin(&file, false);
    }
    let file = dir.join("layer.json");
    let manifest = json!({
        "file_format_version":"1.2.0",
        "layer":{"name":LAYER,"type":"GLOBAL",
          "library_path":crate::profile_shot::drive_path(dll)?,
          "api_version":"1.4.0","implementation_version":"1",
          "description":"GateKit session capture"}
    });
    save(&file, &serde_json::to_vec(&manifest)?)?;
    command
        .env("GATEKIT_CAPTURE_DIR", &dir)
        .env("VK_LAYER_PATH", crate::profile_shot::drive_path(&dir)?)
        .env("VK_LOADER_LAYERS_ENABLE", LAYER);
    pin(&file, false)
}

/// Called only under an idle view lease. Keep every unrecognized file.
pub(crate) fn retire(state: &Path) -> io::Result<()> {
    for entry in fs::read_dir(state)? {
        let dir = entry?.path();
        let Some(id) = dir
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("Capture-"))
        else {
            continue;
        };
        if id.len() != 32
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
            || !crate::checked(&dir)?.is_dir()
        {
            continue;
        }
        let dx11 = dir.join("dx11.json");
        let manifest = if dx11.try_exists()? {
            dx11
        } else {
            dir.join("layer.json")
        };
        if !manifest.try_exists()? {
            continue;
        }
        crate::validate_writable_file(&manifest)?;
        if fs::metadata(&manifest)?.len() > 4096 {
            continue;
        }
        let record: Value = serde_json::from_slice(&fs::read(&manifest)?)?;
        if !(record["layer"]["name"] == LAYER
            || (record["renderer"] == "dx11" && record["session"] == id))
        {
            continue;
        }
        let marker = dir.join("ready.json");
        if marker.try_exists()? {
            crate::validate_writable_file(&marker)?;
            if fs::metadata(&marker)?.len() > 4096 {
                continue;
            }
            let msg: Value = serde_json::from_slice(&fs::read(&marker)?)?;
            if msg["session"] != id || msg["protocol"] != super::transport::PROTOCOL {
                continue;
            }
            fs::remove_file(marker)?;
        }
        if fs::read_dir(&dir)?.count() == 1 {
            fs::remove_file(manifest)?;
            fs::remove_dir(dir)?;
        }
    }
    Ok(())
}

pub(super) fn connect(root: &Path, target: &Target) -> io::Result<Option<Receiver>> {
    if !root.ends_with("GameView/Workspace") {
        return Ok(None);
    }
    let active = crate::launch::status(root)?;
    if active["pid"] != target.pid() || active["renderer"] != target.renderer() {
        return Ok(None);
    }
    let Some(id) = active["player_session"]
        .as_str()
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return Ok(None);
    };
    let dir = root.join(format!("GateKit/Player/Capture-{id}"));
    let Some(ready) = descriptor(&dir)? else {
        return Ok(None);
    };
    Receiver::open(
        target.pid(),
        target.creation_filetime()?,
        id,
        target.renderer(),
        &ready,
    )
    .map(Some)
}

pub(super) static PQ: LazyLock<packed::Tables> =
    LazyLock::new(|| packed::Tables::new(true, |n| LIGHT[n], rec709));
pub(super) static SDR: LazyLock<packed::Tables> =
    LazyLock::new(|| packed::Tables::new(false, |n| resize::decode_srgb(n as f32 / 1023.), |v| v));

pub(super) fn read(
    receiver: &Receiver,
    w: u32,
    h: u32,
    bounds: Bounds,
    request: super::transport::Read<'_>,
) -> io::Result<(RgbImage, Value)> {
    receiver.with_pixels(w, h, request, |data, header| {
        decode(data, w, h, header, bounds)
    })
}

fn decode(
    data: &[u8],
    w: u32,
    h: u32,
    mut meta: Value,
    bounds: Bounds,
) -> io::Result<(RgbImage, Value)> {
    let start = Instant::now();
    let (Some(source), Some(fmt), Some(space)) = (
        meta["source"].as_str(),
        meta["format"].as_i64(),
        meta["space"].as_i64(),
    ) else {
        return Err(io::Error::other("Missing swapchain format"));
    };
    if !(1..=8192).contains(&w)
        || !(1..=8192).contains(&h)
        || data.len() != w as usize * h as usize * 4
    {
        return Err(io::Error::other("Invalid swapchain payload length"));
    }
    // Native HDR10 and SDR ten-bit have identical storage. Select the
    // transfer from a declared color space on this surface generation.
    use gatekit_capture::surface::Format;
    let layout = match source {
        "Vulkan swapchain" => Format::vulkan(fmt, space),
        "DXGI swapchain" => Format::dxgi(fmt, space),
        _ => None,
    }
    .ok_or_else(|| io::Error::other("Unsupported surface format or color space"))?;
    let (hdr, ten, red_first) = (layout.hdr(), layout.ten(), layout.red_first());
    let image = if ten {
        let (ow, oh) = bounds.fit(w, h);
        let mut out = RgbImage::new(ow, oh);
        let lut = if hdr { &*PQ } else { &*SDR };
        let stats = packed::convert(data, w, h, red_first, lut, &mut out);
        if hdr {
            meta["sdr_white_nits"] = json!(WHITE);
            meta["reference"] = json!("203 nit diffuse white default");
            meta["above_white"] = json!(stats.high);
            meta["input_luminance"] = json!({"edges_nits":[1,5,10,50],"pixels":stats.luminance});
            meta["peak_bt2020_channel_nits"] = json!(pq_nits(stats.peak_code));
            meta["peak_linear_bt709_channel_nits"] = json!(stats.peak * WHITE);
            meta["warning"] = json!("HDR highlights and BT.2020 gamut mapped to SDR");
        }
        out
    } else if red_first {
        resize::packed::<true>(data, w, h, w as usize * 4, true, bounds)?
    } else {
        resize::bgrx(data, w, h, w as usize * 4, true, bounds)?
    };
    meta["auto_hdr"] = json!("post-presentation processing unknown");
    meta["input"] = json!(if hdr { "HDR10 ST2084 BT.2020" } else { "sRGB" });
    meta["curve"] = json!(if hdr {
        "PQ to linear / 203, BT.709, shoulder-0.65"
    } else {
        "pass-through"
    });
    meta["alpha"] = json!("opaque");
    meta["orientation"] = json!("top-down");
    meta["output"] = json!("sRGB");
    meta["conversion_us"] = json!(start.elapsed().as_micros());
    Ok((image, meta))
}

#[cfg(test)]
mod references;

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(w: u32, h: u32) -> Vec<u8> {
        (0..w * h)
            .flat_map(|i| {
                let a = (i % w * 997 / w) & 1023;
                let b = (i / w * 773 / h) & 1023;
                let c = (a * 5 + b * 17) & 1023;
                (a | (b << 10) | (c << 20)).to_le_bytes()
            })
            .collect()
    }

    #[test]
    fn native_rgba_and_presented_rgb_agree_at_full_size() {
        for width in [16, 19] {
            let data: Vec<_> = (0..width * 3)
                .flat_map(|i: u32| i.wrapping_mul(2654435761).to_le_bytes())
                .collect();
            let (image, _) = raw(&data, width, 3, 64, 1000104008).unwrap();
            let mut rgba = data.clone();
            assert!(gatekit_capture::convert(
                &mut rgba,
                width as usize,
                3,
                width as usize * 4
            ));
            for ((src, dst), rgb) in data
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgba.as_chunks::<4>().0)
                .zip(image.pixels())
            {
                assert_eq!(dst[..3], rgb.0);
                assert_eq!(dst[3], (src[3] >> 6) * 85);
            }
        }
    }

    #[test]
    fn reduced_frames_match_signed_linear_area_reference() {
        let w = 96;
        let h = 72;
        let data = pattern(w, h);
        let words = data.as_chunks::<4>().0;
        for (ow, oh) in [
            (96, 72),
            (64, 48),
            (48, 36),
            (32, 24),
            (24, 18),
            (40, 27),
            (17, 13),
            (1, 1),
        ] {
            let mut out = RgbImage::new(ow, oh);
            let stats = packed::convert(&data, w, h, true, &PQ, &mut out);
            assert_eq!(stats.luminance.iter().sum::<u32>(), w * h);
            let mut reference = RgbImage::new(ow, oh);
            resize::filter(
                &mut reference,
                w,
                h,
                |x, y| {
                    let v = u32::from_le_bytes(words[(x + y * w) as usize]);
                    rec709([0u32, 10, 20].map(|s| pq_nits(((v >> s) & 1023) as usize) / WHITE))
                },
                |rgb| gatekit_capture::encode_linear(rgb, true),
            );
            for (&a, &b) in out.iter().zip(reference.iter()) {
                assert!(a.abs_diff(b) <= 1);
            }
        }
    }

    #[test]
    #[ignore = "Release-mode packed CPU conversion fixture"]
    fn packed_scaling() {
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let data = pattern(w, h);
            let mut sizes = vec![(1280, 720), (w, h)];
            if w == 3840 {
                sizes.extend([(1024, 576), (960, 540)]);
            }
            for (ow, oh) in sizes {
                let dims = (w, h, ow, oh);
                measure(&data, dims, "SDR8", &resize::SRGB8);
                measure(&data, dims, "SDR10", &SDR);
                measure(&data, dims, "HDR10", &PQ);
            }
        }
        fn measure<const LEVELS: usize>(
            data: &[u8],
            (w, h, ow, oh): (u32, u32, u32, u32),
            signal: &str,
            lut: &packed::Tables<LEVELS>,
        ) {
            const PAIRS: usize = 20;
            let mut samples = [[0u128; PAIRS]; 2];
            let mut images = [RgbImage::new(ow, oh), RgbImage::new(ow, oh)];
            for pair in 0..=PAIRS {
                let mut results = [packed::Stats::default(), packed::Stats::default()];
                for lane in [pair % 2, 1 - pair % 2] {
                    let start = Instant::now();
                    results[lane] = if lane == 0 {
                        packed::scalar(data, w, h, lut, &mut images[lane])
                    } else {
                        packed::convert(data, w, h, true, lut, &mut images[lane])
                    };
                    let elapsed = start.elapsed();
                    std::hint::black_box(&images[lane]);
                    if pair > 0 {
                        samples[lane][pair - 1] = elapsed.as_micros();
                    }
                }
                assert_eq!(results[0], results[1]);
            }
            let max_error = images[0]
                .iter()
                .zip(images[1].iter())
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(max_error <= 1, "{signal} {w}x{h} to {ow}x{oh}: {max_error}");
            for (mode, mut times) in ["scalar", "auto"].into_iter().zip(samples) {
                times.sort_unstable();
                println!(
                    "{signal} {w}x{h} -> {ow}x{oh} {mode} max_error={max_error} p50/p95/max={}/{}/{} us",
                    times[9], times[18], times[19]
                );
            }
        }
    }
    fn raw(data: &[u8], w: u32, h: u32, fmt: i32, space: i32) -> io::Result<(RgbImage, Value)> {
        decode(
            data,
            w,
            h,
            json!({"source":"Vulkan swapchain","format":fmt,"space":space}),
            Bounds::default(),
        )
    }

    #[test]
    fn luminance_uses_linear_source_before_tone_mapping() {
        let pixels = [0u32, 520, 769]
            .map(|v| (v | v << 10 | v << 20).to_le_bytes())
            .concat();
        let (_, meta) = raw(&pixels, 3, 1, 64, 1000104008).unwrap();
        assert_eq!(meta["input_luminance"]["pixels"], json!([1, 0, 0, 0, 2]));
        assert_eq!(meta["above_white"], 1);
    }
    #[test]
    fn pq_reference_codes_and_gamut() {
        assert_eq!(pq_nits(0), 0.);
        assert!((pq_nits(520) - 100.).abs() < 1.);
        assert!((pq_nits(769) - 1000.).abs() < 5.);
        assert!((pq_nits(1023) - 10000.).abs() < 0.01);
        for channel in rec709([1.; 3]) {
            assert!((channel - 1.).abs() < 0.00001);
        }
        assert!(rec709([0., 1., 0.])[0] < 0.);
    }
    #[test]
    fn both_packed_orders_preserve_red_and_top_down_rows() {
        let mut samples = Vec::new();
        for (fmt, r) in [(64, 520u32), (58, 520u32 << 20)] {
            let data = [r, 0].map(u32::to_le_bytes).concat();
            let (img, meta) = raw(&data, 1, 2, fmt, 1000104008).unwrap();
            assert_eq!(meta["above_white"], 0);
            assert_eq!(img.get_pixel(0, 1).0, [0; 3]);
            let [r, g, b] = img.get_pixel(0, 0).0;
            assert!(r > 180 && g == 0 && b < 60);
            samples.push(img);
            let (sdr, _) = raw(&data, 1, 2, fmt, 0).unwrap();
            assert_eq!(sdr.get_pixel(0, 0).0, [130, 0, 0]);
        }
        assert_eq!(samples[0], samples[1]);
        for (fmt, rgba) in [(37, [80, 40, 10, 255]), (50, [10, 40, 80, 255])] {
            assert_eq!(raw(&rgba, 1, 1, fmt, 0).unwrap().0.as_raw(), &[80, 40, 10]);
        }
    }
    #[test]
    fn bright_steps_remain_distinct_and_exposure_does_not_pump() {
        let words = [0u32, 400, 520, 594, 660, 769]
            .map(|n| (n | n << 10 | n << 20).to_le_bytes())
            .concat();
        let (img, _) = raw(&words, 6, 1, 64, 1000104008).unwrap();
        let shades = img.pixels().map(|p| p[0]).collect::<Vec<_>>();
        assert!(shades.windows(2).all(|s| s[1] > s[0]));
        let (other, _) = raw(&words[..12], 3, 1, 64, 1000104008).unwrap();
        assert_eq!(other.as_raw(), &img.as_raw()[..9]);
        assert!(raw(&words[..12], 6, 1, 64, 1000104008).is_err());
        assert!(raw(&words[..12], 3, 1, 64, 1).is_err());
        let dx = json!({"source":"DXGI swapchain","format":24,"space":12});
        assert_eq!(decode(&words, 6, 1, dx, Bounds::default()).unwrap().0, img);
        let bounds = Bounds::from(&super::super::Options {
            width: Some(1),
            ..Default::default()
        });
        let b = [0u32, 0x3fff_ffff].map(u32::to_le_bytes).concat();
        assert_eq!(
            decode(
                &b,
                2,
                1,
                json!({"source":"DXGI swapchain","format":24,"space":0}),
                bounds
            )
            .unwrap()
            .0
            .as_raw(),
            &[188; 3]
        );
    }
}
