//! Colour conversion for linear BT.709 and packed HDR10 sources.
//! Start with [`surface`] for frame layout. See [`pq_nits`] for the HDR10 transfer.
//! Select a transfer for the actual source before converting its pixels.
#[cfg(all(feature = "scene", windows, target_arch = "x86_64"))]
pub mod scene;
pub mod surface;
use std::sync::LazyLock;
pub const WHITE: f32 = 203.0;
// SMPTE ST 2084 EOTF input is full-range normalized PQ. Output in cd/m².
pub fn pq_nits(code: usize) -> f32 {
    let n = (code as f64 / 1023.).powf(32. / 2523.);
    let y = ((n - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * n)).powf(16384. / 2610.);
    (10000. * y) as f32
}
const BT709: [[f32; 3]; 3] = [
    [1.660491, -0.587641, -0.072850],
    [-0.124550, 1.1329, -0.008350],
    [-0.018151, -0.100579, 1.11873],
];
pub fn rec709([r, g, b]: [f32; 3]) -> [f32; 3] {
    BT709.map(|[x, y, z]| r * x + g * y + b * z)
}
fn srgb(x: f32) -> u8 {
    let y = if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (y * 255.0 + 0.5) as u8
}
fn gain(m: f32) -> f32 {
    if m <= KNEE {
        1.0
    } else {
        (KNEE + HEADROOM * (m - KNEE) / (m - KNEE + HEADROOM)) / m
    }
}
/// Compress extended linear BT.709 around the equal-luminance neutral.
/// SDR white and in-gamut SDR UI pass through with no shoulder.
#[inline(always)]
pub fn encode_linear(rgb: [f32; 3], hdr: bool) -> [u8; 3] {
    let [r, g, b] = LUMA_709;
    let y = r * rgb[0] + g * rgb[1] + b * rgb[2];
    if y <= 0.0 {
        return [0; 3];
    }
    let mut factor = 1f32;
    let low = rgb[0].min(rgb[1]).min(rgb[2]);
    if low < 0. {
        factor = y / (y - low);
    }
    let high = rgb[0].max(rgb[1]).max(rgb[2]);
    if !hdr && high > 1. {
        if y >= 1. {
            return [255; 3];
        }
        factor = factor.min((1. - y) / (high - y));
    }
    let scale = if hdr {
        gain(y + (high - y) * factor)
    } else {
        1.
    };
    rgb.map(|v| encode_unit((y + (v - y) * factor) * scale))
}

const LUMA_709: [f32; 3] = [0.2126, 0.7152, 0.0722];
const KNEE: f32 = 0.65;
const HEADROOM: f32 = 0.35;
pub static ENCODE: LazyLock<Vec<u8>> =
    LazyLock::new(|| (0..=65535).map(|i| srgb(i as f32 / 65535.0)).collect());

#[inline(always)]
fn encode_unit(x: f32) -> u8 {
    ENCODE[((x * 65535. + 0.5) as usize).min(65535)]
}
pub static LIGHT: LazyLock<[f32; 1024]> =
    LazyLock::new(|| std::array::from_fn(|i| pq_nits(i) / WHITE));

#[inline]
fn decode(word: u32) -> [u8; 4] {
    let linear = [0, 10, 20].map(|s| LIGHT[((word >> s) & 1023u32) as usize]);
    let [r, g, b] = encode_linear(rec709(linear), true);
    [r, g, b, ((word >> 30) * 85) as u8]
}

/// Convert full-range R10G10B10A2 PQ/BT.2020 to RGBA8 sRGB in place.
/// Expand alpha exactly and leave row padding untouched. Invalid dimensions
/// or an incomplete pitched buffer return false before the first write.
pub fn convert(pixels: &mut [u8], width: usize, height: usize, pitch: usize) -> bool {
    let Some(row) = width.checked_mul(4) else {
        return false;
    };
    if row == 0
        || height == 0
        || pitch < row
        || pitch.checked_mul(height).is_none_or(|n| n > pixels.len())
    {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    let vector = is_x86_feature_detected!("avx2");
    for line in pixels.chunks_exact_mut(pitch).take(height) {
        #[cfg(target_arch = "x86_64")]
        if vector {
            unsafe { avx2::row(&mut line[..row]) }
            continue;
        }
        scalar(&mut line[..row]);
    }
    true
}

#[cfg(target_arch = "x86_64")]
pub mod avx2;
fn scalar(line: &mut [u8]) {
    for pixel in line.as_chunks_mut::<4>().0 {
        *pixel = decode(u32::from_le_bytes(*pixel));
    }
}
