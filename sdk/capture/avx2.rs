use super::{BT709, ENCODE, HEADROOM, KNEE, LIGHT, LUMA_709};
use std::arch::x86_64::*;
type Rgb = [__m256; 3];
#[target_feature(enable = "avx2")]
fn dot([r, g, b]: [__m256; 3], [x, y, z]: [f32; 3]) -> __m256 {
    _mm256_add_ps(
        _mm256_add_ps(
            _mm256_mul_ps(r, _mm256_set1_ps(x)),
            _mm256_mul_ps(g, _mm256_set1_ps(y)),
        ),
        _mm256_mul_ps(b, _mm256_set1_ps(z)),
    )
}
/// Transform eight linear BT.2020 samples to signed BT.709.
///
/// # Safety
/// The CPU must support AVX2.
#[inline]
#[target_feature(enable = "avx2")]
pub fn rec709(rgb: Rgb) -> Rgb {
    BT709.map(|m| dot(rgb, m))
}

/// Apply the HDR gamut and shoulder mapping before encoding.
///
/// # Safety
/// The CPU must support AVX2.
#[inline]
#[target_feature(enable = "avx2")]
pub fn tone_map(rgb: Rgb) -> Rgb {
    // Match encode_linear for HDR. Limit compression to the
    // negative part of the gamut. Zero luminance maps to black.
    let [r, g, b] = rgb;
    let zero = _mm256_setzero_ps();
    let y = _mm256_max_ps(zero, dot(rgb, LUMA_709));
    let low = _mm256_min_ps(zero, _mm256_min_ps(r, _mm256_min_ps(g, b)));
    let denominator = _mm256_max_ps(_mm256_sub_ps(y, low), _mm256_set1_ps(f32::MIN_POSITIVE));
    let factor = _mm256_div_ps(y, denominator);
    let mut channels = rgb;
    for v in &mut channels {
        *v = _mm256_add_ps(y, _mm256_mul_ps(_mm256_sub_ps(*v, y), factor));
    }
    // The shoulder has gain 1 at its knee. Clamping the peak there
    // keeps the lower segment unchanged without dividing by zero.
    let knee = _mm256_set1_ps(KNEE);
    let headroom = _mm256_set1_ps(HEADROOM);
    let [r, g, b] = channels;
    let m = _mm256_max_ps(knee, _mm256_max_ps(r, _mm256_max_ps(g, b)));
    let delta = _mm256_sub_ps(m, knee);
    let compressed = _mm256_add_ps(
        knee,
        _mm256_div_ps(
            _mm256_mul_ps(headroom, delta),
            _mm256_add_ps(headroom, delta),
        ),
    );
    let gain = _mm256_div_ps(compressed, m);
    channels.map(|v| _mm256_mul_ps(v, gain))
}

/// Quantize eight linear values to indices in the sRGB table.
///
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub fn encode_index(channel: __m256) -> __m256i {
    let last = _mm256_set1_ps(65535.);
    let x = _mm256_add_ps(_mm256_mul_ps(channel, last), _mm256_set1_ps(0.5));
    _mm256_cvttps_epi32(_mm256_min_ps(last, _mm256_max_ps(_mm256_setzero_ps(), x)))
}

#[target_feature(enable = "avx2")]
pub(super) fn row(bytes: &mut [u8]) {
    let light = LIGHT.as_ptr();
    let encoded = ENCODE.as_ptr();
    let (groups, tail) = bytes.as_chunks_mut::<32>();
    let mask = _mm256_set1_epi32(1023);
    for group in groups {
        // Exactly eight packed pixels, potentially unaligned. A ten-bit
        // index cannot leave the 1024-entry ST 2084 table.
        let word = unsafe { _mm256_loadu_si256(group.as_ptr().cast()) };
        let rgb = [
            word,
            _mm256_srli_epi32::<10>(word),
            _mm256_srli_epi32::<20>(word),
        ]
        .map(|x| unsafe { _mm256_i32gather_ps::<4>(light, _mm256_and_si256(x, mask)) });
        let linear = rec709(rgb);
        let mapped = tone_map(linear);
        let alpha = _mm256_srli_epi32::<30>(word);
        let mut out = _mm256_mullo_epi32(alpha, _mm256_set1_epi32(0x55000000));
        for (c, channel) in mapped.into_iter().enumerate() {
            let ix = encode_index(channel);
            // Read four bytes ending no later than the final table entry.
            let start = _mm256_min_epi32(ix, _mm256_set1_epi32(65532));
            let shift = _mm256_slli_epi32::<3>(_mm256_sub_epi32(ix, start));
            let block = unsafe { _mm256_i32gather_epi32::<1>(encoded.cast(), start) };
            let byte = _mm256_and_si256(_mm256_srlv_epi32(block, shift), _mm256_set1_epi32(255));
            out = _mm256_or_si256(
                out,
                _mm256_sllv_epi32(byte, _mm256_set1_epi32(c as i32 * 8)),
            );
        }
        unsafe { _mm256_storeu_si256(group.as_mut_ptr().cast(), out) };
    }
    super::scalar(tail);
}

#[test]
fn matches_scalar_including_alpha_and_tail() {
    if !is_x86_feature_detected!("avx2") {
        return;
    }
    let mut bytes: Vec<u8> = (0u32..65539)
        .flat_map(|v| v.wrapping_mul(2654435761).to_le_bytes())
        .collect();
    let mut expected = bytes.clone();
    super::scalar(&mut expected);
    unsafe { row(&mut bytes) };
    assert_eq!(bytes.iter().zip(&expected).position(|(a, b)| a != b), None);
}
