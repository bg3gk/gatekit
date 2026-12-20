//! Area filtering in linear light. Rows use physical client coordinates.
//! The source can be a mapped DIB, a padded staging texture or a renderer
//! buffer. No decoded intermediate bitmap is needed.
use super::{Options, RgbImage, packed};
use std::{io, sync::LazyLock};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Bounds {
    width: Option<u32>,
    height: Option<u32>,
}

impl From<&Options> for Bounds {
    fn from(o: &Options) -> Self {
        Self {
            width: o.size.and_then(|s| s.width()).or(o.width),
            height: o.size.map(|s| s.height()).or(o.height),
        }
    }
}

impl Bounds {
    pub(super) fn fit(self, w: u32, h: u32) -> (u32, u32) {
        let width = self.width.unwrap_or(w).clamp(1, w);
        let height = self.height.unwrap_or(h).clamp(1, h);
        if width * h <= height * w {
            (width, ((h * width + w / 2) / w).max(1))
        } else {
            (((w * height + h / 2) / h).max(1), height)
        }
    }
}

fn decode(v: u8) -> f32 {
    decode_srgb(f32::from(v) / 255.0)
}
pub(super) fn decode_srgb(n: f32) -> f32 {
    if n <= 0.04045 {
        n / 12.92
    } else {
        ((n + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) static SRGB8: LazyLock<packed::Tables<256>> =
    LazyLock::new(|| packed::Tables::new(false, |n| decode(n as u8), |v| v));
pub(super) static ENCODE: LazyLock<Vec<u8>> = LazyLock::new(|| {
    (0..=65535)
        .map(|i| super::color::srgb(i as f32 / 65535.0))
        .collect()
});

#[inline(always)]
pub(super) fn encode_unit(x: f32) -> u8 {
    ENCODE[((x * 65535. + 0.5) as usize).min(65535)]
}

pub(super) fn bgrx(
    pixels: &[u8],
    w: u32,
    h: u32,
    pitch: usize,
    top_down: bool,
    bounds: Bounds,
) -> io::Result<RgbImage> {
    packed::<false>(pixels, w, h, pitch, top_down, bounds)
}

pub(super) fn packed<const RGB: bool>(
    pixels: &[u8],
    w: u32,
    h: u32,
    pitch: usize,
    top_down: bool,
    bounds: Bounds,
) -> io::Result<RgbImage> {
    if !(1..=8192).contains(&w)
        || !(1..=8192).contains(&h)
        || pitch < w as usize * 4
        || pitch
            .checked_mul(h as usize)
            .is_none_or(|n| n > pixels.len())
    {
        return Err(io::Error::other("Invalid window frame layout"));
    }
    let (ow, oh) = bounds.fit(w, h);
    let mut result = RgbImage::new(ow, oh);
    let source = packed::Rows {
        data: pixels,
        pitch,
        top_down,
    };
    packed::convert_rows(source, w, h, RGB, &SRGB8, &mut result);
    Ok(result)
}

/// Width and height are divided into equal output intervals using integer
/// numerators. Border samples contribute only their overlapping fraction.
pub(super) fn filter(
    result: &mut RgbImage,
    w: u32,
    h: u32,
    mut pixel: impl FnMut(u32, u32) -> [f32; 3],
    mut output: impl FnMut([f32; 3]) -> [u8; 3],
) {
    let (ow, oh) = result.dimensions();
    let weight = 1.0 / (w * h) as f32;
    for (x, y, out) in result.enumerate_pixels_mut() {
        let (x0, x1) = (x * w, (x + 1) * w);
        let (y0, y1) = (y * h, (y + 1) * h);
        let mut sum = [0f32; 3];
        for j in y0 / oh..y1.div_ceil(oh) {
            let dy = (y1.min((j + 1) * oh) - y0.max(j * oh)) as f32;
            for i in x0 / ow..x1.div_ceil(ow) {
                let dx = (x1.min((i + 1) * ow) - x0.max(i * ow)) as f32;
                let color = pixel(i, j);
                for c in 0..3 {
                    sum[c] += color[c] * dx * dy;
                }
            }
        }
        out.0 = output(sum.map(|v| v * weight));
    }
}
