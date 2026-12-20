use super::super::bridge::{PQ, SDR};
use super::*;

#[test]
fn unscaled_srgb_uses_nearest_encoded_level() {
    let data: Vec<u8> = (0u32..1024)
        .flat_map(|n| (n | (1023 - n) << 10 | (n * 17 % 1024) << 20 | 3 << 30).to_le_bytes())
        .collect();
    let mut out = RgbImage::new(1024, 1);
    for red in [true, false] {
        assert_eq!(
            convert(&data, 1024, 1, red, &SDR, &mut out),
            Stats::default()
        );
        for (n, pixel) in out.pixels().enumerate() {
            let mut codes = [n, 1023 - n, n * 17 % 1024];
            if !red {
                codes.reverse();
            }
            assert_eq!(
                pixel.0,
                codes.map(|value| (value as f64 * 255. / 1023.).round() as u8)
            );
        }
    }
}

#[test]
fn fractional_srgb_matches_double_precision_area_in_linear_light() {
    check_area(&SDR);
    check_area(&super::super::resize::SRGB8);
}

fn check_area<const LEVELS: usize>(tables: &Tables<LEVELS>) {
    let (w, h) = (120usize, 45usize);
    let data: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let n = (i as u32).wrapping_mul(2_654_435_761);
            n.to_le_bytes()
        })
        .collect();
    let decode = |value: u32| {
        let x = (value & (LEVELS as u32 - 1)) as f64 / (LEVELS - 1) as f64;
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    let encode = |x: f64| {
        let y = if x <= 0.0031308 {
            12.92 * x
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        };
        (y * 255.).round() as u8
    };
    let words = data.as_chunks::<4>().0;
    for (ow, oh) in [(120, 45), (80, 30), (40, 15), (32, 12), (104, 39), (43, 16)] {
        let mut out = RgbImage::new(ow as u32, oh as u32);
        let rows = Rows {
            data: &data,
            pitch: w * 4,
            top_down: true,
        };
        convert_rows(rows, w as u32, h as u32, true, tables, &mut out);
        let mut flipped = Vec::new();
        for row in words.chunks_exact(w).rev() {
            flipped.extend_from_slice(row.as_flattened());
            flipped.extend([0xFF; 7]);
        }
        let padded = Rows {
            data: &flipped,
            pitch: w * 4 + 7,
            top_down: false,
        };
        let mut blue = RgbImage::new(ow as u32, oh as u32);
        convert_rows(padded, w as u32, h as u32, false, tables, &mut blue);
        for (a, b) in out.pixels().zip(blue.pixels()) {
            assert_eq!(a.0, [b[2], b[1], b[0]]);
        }
        let bits = LEVELS.ilog2();
        let sx = w as f64 / ow as f64;
        let sy = h as f64 / oh as f64;
        for (x, y, pixel) in out.enumerate_pixels() {
            let (x0, y0) = (x as f64 * sx, y as f64 * sy);
            let (x1, y1) = ((x0 + sx).min(w as f64), (y0 + sy).min(h as f64));
            let mut sum = [0.; 3];
            for j in y0 as usize..y1.ceil() as usize {
                let dy = y1.min((j + 1) as f64) - y0.max(j as f64);
                for i in x0 as usize..x1.ceil() as usize {
                    let dx = x1.min((i + 1) as f64) - x0.max(i as f64);
                    let word = u32::from_le_bytes(words[j * w + i]);
                    for (total, shift) in sum.iter_mut().zip([0, bits, 2 * bits]) {
                        *total += dx * dy * decode(word >> shift);
                    }
                }
            }
            for (v, actual) in sum.into_iter().zip(pixel.0) {
                let expected = encode(v / (sx * sy));
                assert!(
                    expected.abs_diff(actual) <= u8::from((w, h) != (ow, oh)),
                    "{ow}x{oh} at ({x},{y}): {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn packed_rows_preserve_scalar_statistics_and_gamut() {
    let (w, h) = (384usize, 144usize);
    let mut seed = 0x7358bb47u32;
    let words = (0..w * h)
        .map(|i| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = (i as u32) & 1023;
            match i / w {
                0..=2 => n | n << 10 | n << 20,
                3 => 0,
                4 => u32::MAX,
                _ => seed,
            }
            .to_le_bytes()
        })
        .collect::<Vec<_>>();
    for (ow, oh) in [
        (384, 144),
        (192, 72),
        (128, 48),
        (96, 36),
        (256, 96),
        (248, 95),
        (384, 143),
        (8, 1),
        (383, 129),
    ] {
        for tables in [&*PQ, &*SDR] {
            let frame = Image {
                source: Rows {
                    data: words.as_flattened(),
                    pitch: w * 4,
                    top_down: true,
                },
                tables,
                w,
                h,
                ow,
                oh,
            };
            let mut reference = vec![0; ow * oh * 3];
            let mut candidate = reference.clone();
            for red in [true, false] {
                let expected = if red {
                    frame.scalar::<true>(0, &mut reference)
                } else {
                    frame.scalar::<false>(0, &mut reference)
                };
                let mut actual = Stats::default();
                // Thirteen rows force shared boundary samples between strips.
                for (i, rows) in candidate.chunks_mut(ow * 3 * 13).enumerate() {
                    actual.merge(if red {
                        frame.rows::<true>(i * 13, rows)
                    } else {
                        frame.rows::<false>(i * 13, rows)
                    });
                }
                assert_eq!(actual, expected, "{ow}x{oh}, red={red}");
                for (i, (&a, &b)) in candidate.iter().zip(&reference).enumerate() {
                    assert!(
                        a.abs_diff(b) <= 1,
                        "{ow}x{oh} red={red} sample {i}: {a} != {b}"
                    );
                }
            }
        }
    }
}
