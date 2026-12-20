//! Independent reference inputs through the presentation decoder and PNG encoder.
use super::*;
use crate::capture::Format;

const VK: &str = "Vulkan swapchain";
const DX: &str = "DXGI swapchain";

fn roundtrip(image: &RgbImage) {
    let bytes = Format::Png.encode(image, None).unwrap();
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut input = decoder.read_info().unwrap();
    let info = input.info();
    assert_eq!(info.srgb, Some(png::SrgbRenderingIntent::Perceptual));
    assert_eq!(info.color_type, png::ColorType::Rgb);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    assert_eq!((info.width, info.height), image.dimensions());
    let mut decoded = vec![0; input.output_buffer_size().unwrap()];
    input.next_frame(&mut decoded).unwrap();
    assert_eq!(&decoded, image.as_raw());
}

#[test]
fn all_opaque_srgb8_surfaces_roundtrip_exactly() {
    let expected = RgbImage::from_fn(256, 3, |x, y| {
        let n = x as u8;
        image::Rgb([n, n.reverse_bits(), n.wrapping_add((y * 71) as u8)])
    });
    for (source, formats, red) in [
        (VK, &[37, 43][..], true),
        (VK, &[44, 50], false),
        (DX, &[28, 29], true),
        (DX, &[87, 88, 91, 93], false),
    ] {
        let data: Vec<_> = expected
            .pixels()
            .flat_map(|p| {
                let [r, g, b] = p.0;
                // For opaque and X formats the fourth byte carries no coverage.
                if red { [r, g, b, r] } else { [b, g, r, r] }
            })
            .collect();
        for format in formats {
            let meta = json!({"source":source,"format":format,"space":0});
            let (image, report) = decode(&data, 256, 3, meta, Bounds::default()).unwrap();
            assert_eq!(image, expected);
            roundtrip(&image);
            assert_eq!(report["alpha"], "opaque");
            assert_eq!(report["input"], "sRGB");
            assert_eq!(report["curve"], "pass-through");
            assert!(report["sdr_white_nits"].is_null());
            assert_eq!(report["auto_hdr"], "post-presentation processing unknown");
        }
    }
}

// ST 2084 in double precision, followed by a separate matrix and
// equal-luminance gamut reduction. No production table or filter calls.
fn reference(code: [u32; 3]) -> [u8; 3] {
    let [r, g, b] = code.map(|c| {
        let e = (f64::from(c) / 1023.).powf(1. / 78.84375);
        let p = (e - 0.8359375).max(0.) / (18.8515625 - 18.6875 * e);
        10_000. * p.powf(1. / 0.1593017578125) / 203.
    });
    let linear = [
        1.660491 * r - 0.587641 * g - 0.072850 * b,
        -0.124550 * r + 1.132900 * g - 0.008349 * b,
        -0.018151 * r - 0.100579 * g + 1.118730 * b,
    ];
    let y = linear[0] * 0.2126 + linear[1] * 0.7152 + linear[2] * 0.0722;
    if y <= 0. {
        return [0; 3];
    }
    let bias = -linear.into_iter().fold(0., f64::min);
    let gamut = linear.map(|v| (v + bias) * y / (y + bias));
    let peak = gamut.into_iter().fold(0., f64::max);
    let exposure = if peak <= 0.65 {
        1.
    } else {
        (1. - 0.35 * 0.35 / (peak - 0.30)) / peak
    };
    gamut.map(|v| {
        let x = v * exposure;
        let encoded = if x <= 0.0031308 {
            12.92 * x
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        };
        (encoded * 255.).round() as u8
    })
}

#[test]
fn packed_hdr_neutrals_and_saturated_primaries_match_absolute_light() {
    let input: Vec<_> = (0..1024)
        .flat_map(|n| {
            [
                [n, n, n],
                [n, 0, 0],
                [0, n, 0],
                [0, 0, n],
                [n, 1023 - n, n / 2],
            ]
        })
        .collect();
    let expected: Vec<_> = input.iter().copied().flat_map(reference).collect();
    for (source, format, space, red) in [
        (VK, 58, 1000104008, false),
        (VK, 64, 1000104008, true),
        (DX, 24, 12, true),
    ] {
        let data: Vec<_> = input
            .iter()
            .copied()
            .enumerate()
            .flat_map(|(i, [r, g, b])| {
                let [low, high] = if red { [r, b] } else { [b, r] };
                (low | g << 10 | high << 20 | (i as u32) << 30).to_le_bytes()
            })
            .collect();
        let header = json!({"source":source,"format":format,"space":space});
        let (image, report) = decode(&data, 1024, 5, header, Bounds::default()).unwrap();
        for (&a, &b) in expected.iter().zip(image.as_raw()) {
            assert!(
                a.abs_diff(b) <= 1,
                "{source} {format}: expected {a}, observed {b}"
            );
        }
        roundtrip(&image);
        assert_eq!(report["input"], "HDR10 ST2084 BT.2020");
        assert_eq!(report["sdr_white_nits"], 203.);
        assert!(report["warning"].is_string());
        assert_eq!(
            report["input_luminance"]["pixels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_u64().unwrap())
                .sum::<u64>(),
            input.len() as u64
        );
    }
}

#[test]
fn contradictory_hdr_declarations_cannot_select_a_transform() {
    for (source, format, space) in [
        (DX, 87, 12),
        (DX, 24, 1000104008),
        (DX, 24, 1),
        (VK, 44, 1000104008),
        (VK, 58, 12),
        (VK, 64, 1000104002),
        (VK, 24, 0),
        ("unverified", 24, 12),
    ] {
        let meta = json!({"source":source,"format":format,"space":space});
        assert!(decode(&[255; 4], 1, 1, meta, Bounds::default()).is_err());
    }
}

#[test]
fn pq_flash_and_stationary_reference_reach_png_and_gif_from_the_same_samples() -> io::Result<()> {
    use crate::capture::{self, Captured, Recording, Series};
    use image::{AnimationDecoder, codecs::gif::GifDecoder};
    use std::{fs::File, io::BufReader, sync::Arc, time::Duration};

    let opts = Series {
        options: Default::default(),
        interval: Duration::from_millis(20),
        duration: None,
        count: Some(3),
        gif: true,
    };
    capture::tests::fixture(|root| {
        for (source, format, space, red) in [
            (VK, 58, 1000104008, false),
            (VK, 64, 1000104008, true),
            (DX, 24, 12, true),
        ] {
            let output = root.join(format!("pq-{format}"));
            let mut inputs = Vec::new();
            let report = capture::record(
                &output,
                &opts,
                Format::Png,
                Recording::default(),
                |schedule| {
                    let bright = inputs.len() == 1;
                    let codes = [
                        [594; 3],
                        [0; 3],
                        [48; 3],
                        [550, 177, 299],
                        if bright { [1023; 3] } else { [62; 3] },
                        if bright { [768, 12, 300] } else { [120; 3] },
                        [400, 0, 0],
                        [0, 0, 384],
                    ];
                    let words: Vec<_> = codes
                        .into_iter()
                        .flat_map(|[r, g, b]| {
                            let [lo, hi] = if red { [r, b] } else { [b, r] };
                            (lo | (g << 10) | (hi << 20) | 0xc000_0000u32).to_le_bytes()
                        })
                        .collect();
                    let n = inputs.len() + 1;
                    let meta = json!({"source":source,"format":format,"space":space,"frame":n,
                    "surface_generation":1,"source_qpc_100ns":n*200_000});
                    let (image, color) = decode(&words, 4, 2, meta, Bounds::default())?;
                    let expected = codes.into_iter().flat_map(reference).collect::<Vec<_>>();
                    for (&actual, &linear_reference) in image.as_raw().iter().zip(&expected) {
                        assert!(actual.abs_diff(linear_reference) <= 1);
                    }
                    inputs.push(image.clone());
                    Ok(Captured {
                        image: Arc::new(image),
                        source_size: [4, 2],
                        color,
                        sampled: schedule.when,
                        captured_unix_ms: 100 + n as u64 * 20,
                    })
                },
            )?;
            assert!(report.complete && report.warning.is_some());
            assert_eq!((report.count, report.encoded_frames), (3, 3));
            assert_eq!(inputs[0], inputs[2]);
            assert_ne!(inputs[0], inputs[1]);
            let gif = GifDecoder::new(BufReader::new(File::open(report.gif.unwrap())?))
                .map_err(io::Error::other)?
                .into_frames()
                .collect_frames()
                .map_err(io::Error::other)?;
            assert_eq!(gif.len(), 3);
            for (i, frame) in gif.iter().enumerate() {
                let png = image::open(output.join(format!("{:06}.png", i + 1)))
                    .map_err(io::Error::other)?
                    .into_rgb8();
                assert_eq!(png, inputs[i]);
                assert_eq!(png.get_pixel(0, 0), inputs[0].get_pixel(0, 0));
                for (pixel, expected) in frame.buffer().pixels().zip(png.pixels()) {
                    assert_eq!(pixel.0[..3], expected.0);
                    assert_eq!(pixel.0[3], 255);
                }
            }
        }
        Ok(())
    })
}
