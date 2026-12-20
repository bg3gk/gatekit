//! Decode eight packed samples in linear light. Full square footprints
//! reduce directly in registers. Fractional scales use a separable area
//! filter and retain at most one decoded boundary row between outputs.
use super::super::bridge::{BT709, WHITE};
use super::super::{
    color::{HEADROOM, KNEE, LUMA_709},
    resize::ENCODE,
};
use super::{Image, LUMA, Stats};
use std::arch::x86_64::*;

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

#[target_feature(enable = "avx2")]
fn count(counter: &mut __m256i, value: __m256, threshold: f32, inclusive: bool) {
    let t = _mm256_set1_ps(threshold);
    let mask = if inclusive {
        _mm256_cmp_ps::<_CMP_GE_OQ>(value, t)
    } else {
        _mm256_cmp_ps::<_CMP_GT_OQ>(value, t)
    };
    *counter = _mm256_sub_epi32(*counter, _mm256_castps_si256(mask));
}

type Rgb = [__m256; 3];

struct Counters {
    peak: __m256,
    code: __m256i,
    counts: [__m256i; 5],
}

impl Counters {
    #[target_feature(enable = "avx2")]
    fn new() -> Self {
        Self {
            peak: _mm256_setzero_ps(),
            code: _mm256_setzero_si256(),
            counts: [_mm256_setzero_si256(); 5],
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn decode<const RED: bool, const HDR: bool, const LEVELS: usize>(
        &mut self,
        samples: &[[u8; 4]; 8],
        table: &[f32; LEVELS],
        measure: bool,
    ) -> Rgb {
        let mask = _mm256_set1_epi32(LEVELS as i32 - 1);
        // SAFETY: samples contains 32 bytes. Masking bounds each gather
        // index to the number of entries in this format's lookup table.
        let packed = unsafe { _mm256_loadu_si256(samples.as_ptr().cast()) };
        let low = _mm256_and_si256(packed, mask);
        let (mid, top) = if LEVELS == 256 {
            (
                _mm256_srli_epi32::<8>(packed),
                _mm256_srli_epi32::<16>(packed),
            )
        } else {
            (
                _mm256_srli_epi32::<10>(packed),
                _mm256_srli_epi32::<20>(packed),
            )
        };
        let middle = _mm256_and_si256(mid, mask);
        let high = _mm256_and_si256(top, mask);
        let codes = if RED {
            [low, middle, high]
        } else {
            [high, middle, low]
        };
        let rgb = codes.map(|i| unsafe { _mm256_i32gather_ps::<4>(table.as_ptr(), i) });
        if !HDR {
            return rgb;
        }
        let converted = BT709.map(|row| dot(rgb, row));
        if measure {
            self.code = _mm256_max_epi32(
                self.code,
                _mm256_max_epi32(low, _mm256_max_epi32(middle, high)),
            );
            let [r, g, b] = converted;
            let max = _mm256_max_ps(r, _mm256_max_ps(g, b));
            self.peak = _mm256_max_ps(self.peak, max);
            count(&mut self.counts[4], max, 1., false);
            // Preserve the scalar order of operations at histogram thresholds.
            let white = _mm256_set1_ps(WHITE);
            let [a, b, c] = std::array::from_fn(|i| {
                _mm256_mul_ps(_mm256_mul_ps(rgb[i], _mm256_set1_ps(LUMA[i])), white)
            });
            let level = _mm256_add_ps(_mm256_add_ps(a, b), c);
            for (counter, edge) in self.counts.iter_mut().zip([1., 5., 10., 50.]) {
                count(counter, level, edge, true);
            }
        }
        converted
    }

    fn finish<const HDR: bool>(self, total: usize) -> Stats {
        if !HDR {
            return Stats::default();
        }
        let total = total as u32;
        // Lane totals cannot overflow under the transport byte limit.
        let [a, b, c, d, high] = self.counts.map(|v| {
            unsafe { std::mem::transmute::<__m256i, [u32; 8]>(v) }
                .into_iter()
                .sum::<u32>()
        });
        Stats {
            peak: unsafe { std::mem::transmute::<__m256, [f32; 8]>(self.peak) }
                .into_iter()
                .fold(0., f32::max),
            peak_code: unsafe { std::mem::transmute::<__m256i, [u32; 8]>(self.code) }
                .into_iter()
                .max()
                .unwrap() as usize,
            high,
            luminance: [total - a, a - b, b - c, c - d, d],
        }
    }
}
#[inline]
#[target_feature(enable = "avx2")]
fn tone_map(rgb: Rgb) -> Rgb {
    // Match color::encode_linear for HDR. Limit compression to the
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

#[inline]
#[target_feature(enable = "avx2")]
fn encode<const HDR: bool>(rgb: Rgb, pixels: &mut [u8; 24], encoded: &[u8; 65536]) {
    let channels = if HDR { tone_map(rgb) } else { rgb };
    let zero = _mm256_setzero_ps();
    let last = _mm256_set1_ps(65535.);
    for (channel, v) in channels.into_iter().enumerate() {
        let x = _mm256_add_ps(_mm256_mul_ps(v, last), _mm256_set1_ps(0.5));
        let q = _mm256_cvttps_epi32(_mm256_min_ps(last, _mm256_max_ps(zero, x)));
        let indices = unsafe { std::mem::transmute::<__m256i, [u32; 8]>(q) };
        for (pixel, index) in pixels.as_chunks_mut::<3>().0.iter_mut().zip(indices) {
            pixel[channel] = encoded[index as u16 as usize];
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) fn rows<const RED: bool, const HDR: bool, const LEVELS: usize>(
    image: &Image<'_, LEVELS>,
    first: usize,
    out: &mut [u8],
) -> Stats {
    let encoded: &[u8; 65536] = ENCODE.as_slice().try_into().unwrap();
    if image.w.is_multiple_of(image.ow)
        && image.h.is_multiple_of(image.oh)
        && image.w / image.ow == image.h / image.oh
    {
        match image.w / image.ow {
            1 => return square::<RED, HDR, 1, LEVELS>(image, first, out, encoded),
            2 => return square::<RED, HDR, 2, LEVELS>(image, first, out, encoded),
            3 => return square::<RED, HDR, 3, LEVELS>(image, first, out, encoded),
            4 => return square::<RED, HDR, 4, LEVELS>(image, first, out, encoded),
            _ => {}
        }
    }
    area::<RED, HDR, LEVELS>(image, first, out, encoded)
}

#[target_feature(enable = "avx2")]
fn square<const RED: bool, const HDR: bool, const N: usize, const LEVELS: usize>(
    image: &Image<'_, LEVELS>,
    first: usize,
    out: &mut [u8],
    encoded: &[u8; 65536],
) -> Stats {
    let mut counters = Counters::new();
    let scale = _mm256_set1_ps(1.0 / (N * N) as f32);
    for (y, dest) in out.chunks_exact_mut(image.ow * 3).enumerate() {
        let start = (y + first) * N;
        for (block, pixels) in dest.as_chunks_mut::<24>().0.iter_mut().enumerate() {
            let mut vertical = [[[0f32; 8]; N]; 3];
            let [red, green, blue] = &mut vertical;
            for (i, ((r, g), b)) in red.iter_mut().zip(green).zip(blue).enumerate() {
                let mut column = [_mm256_setzero_ps(); 3];
                for j in 0..N {
                    let pos = (block * N + i) * 8;
                    let words = image.row(start + j)[pos..pos + 8].try_into().unwrap();
                    let rgb =
                        counters.decode::<RED, HDR, LEVELS>(words, &image.tables.linear, true);
                    for (total, channel) in column.iter_mut().zip(rgb) {
                        *total = _mm256_add_ps(*total, channel);
                    }
                }
                [*r, *g, *b] =
                    column.map(|v| unsafe { std::mem::transmute::<__m256, [f32; 8]>(v) });
            }
            let mut rgb = [_mm256_setzero_ps(); 3];
            for channel in 0..3 {
                let summed: [f32; 8] = std::array::from_fn(|i| {
                    vertical[channel].as_flattened()[i * N..(i + 1) * N]
                        .iter()
                        .sum()
                });
                rgb[channel] = _mm256_mul_ps(
                    unsafe { std::mem::transmute::<[f32; 8], __m256>(summed) },
                    scale,
                );
            }
            encode::<HDR>(rgb, pixels, encoded);
        }
    }
    counters.finish::<HDR>(out.len() / 3 * N * N)
}

struct Tap {
    columns: __m256i,
    coverage: __m256,
}

/// Horizontal area weights for eight destination pixels at a time. Compute
/// the exact overlaps as integer numerators once per strip. A short lane
/// reads a valid column with zero weight rather than crossing a row boundary.
fn horizontal(w: usize, ow: usize) -> (Vec<Tap>, usize) {
    let count = (0..ow)
        .map(|x| ((x + 1) * w).div_ceil(ow) - x * w / ow)
        .max()
        .unwrap();
    let mut taps = Vec::with_capacity(ow / 8 * count);
    for start in (0..ow).step_by(8) {
        for tap in 0..count {
            let mut columns = [0i32; 8];
            let mut coverage = [0f32; 8];
            for lane in 0..8 {
                let lo = (start + lane) * w;
                let x = lo / ow + tap;
                if x * ow < lo + w {
                    columns[lane] = x as i32;
                    coverage[lane] = ((lo + w).min((x + 1) * ow) - lo.max(x * ow)) as f32;
                }
            }
            taps.push(Tap {
                columns: unsafe { std::mem::transmute::<[i32; 8], __m256i>(columns) },
                coverage: unsafe { std::mem::transmute::<[f32; 8], __m256>(coverage) },
            });
        }
    }
    (taps, count)
}

#[target_feature(enable = "avx2")]
fn area<const RED: bool, const HDR: bool, const LEVELS: usize>(
    image: &Image<'_, LEVELS>,
    first: usize,
    out: &mut [u8],
    encoded: &[u8; 65536],
) -> Stats {
    let Image {
        w,
        h,
        ow,
        oh,
        tables,
        source: _,
    } = *image;
    let (taps, count) = horizontal(w, ow);
    let scale = _mm256_set1_ps(1. / (w * h) as f32);
    let zero = _mm256_setzero_ps();
    let mut counters = Counters::new();
    let mut boundary = vec![[zero; 3]; w / 8];
    let mut columns = [vec![0f32; w], vec![0f32; w], vec![0f32; w]];
    let start_row = (first * h).div_ceil(oh);
    for (line, dest) in out.chunks_exact_mut(ow * 3).enumerate() {
        let lo = (first + line) * h;
        let hi = lo + h;
        let top = lo / oh;
        for j in top..hi.div_ceil(oh) {
            let weight = _mm256_set1_ps((hi.min((j + 1) * oh) - lo.max(j * oh)) as f32);
            let shared = j * oh < lo;
            let keep = (j + 1) * oh > hi;
            let row = image.row(j).as_chunks::<8>().0;
            for (i, (group, previous)) in row.iter().zip(&mut boundary).enumerate() {
                // Across strips a shared row must be decoded again. Only
                // the strip containing the start of that row counts it.
                let values = if shared && line > 0 {
                    *previous
                } else {
                    counters.decode::<RED, HDR, LEVELS>(group, &tables.linear, j >= start_row)
                };
                if keep {
                    *previous = values;
                }
                for (column, v) in columns.iter_mut().zip(values) {
                    let mut sum = _mm256_mul_ps(v, weight);
                    // SAFETY: both widths are multiples of 8. Each group
                    // addresses exactly eight initialized samples per plane.
                    let p = unsafe { column.as_mut_ptr().add(i * 8) };
                    if j != top {
                        sum = _mm256_add_ps(unsafe { _mm256_loadu_ps(p) }, sum);
                    }
                    unsafe { _mm256_storeu_ps(p, sum) };
                }
            }
        }
        for (pixels, group) in dest
            .as_chunks_mut::<24>()
            .0
            .iter_mut()
            .zip(taps.chunks_exact(count))
        {
            let mut rgb = [zero; 3];
            for tap in group {
                for (sum, column) in rgb.iter_mut().zip(&columns) {
                    // SAFETY: horizontal clamps unused lanes to zero and
                    // intersects all others with the source width.
                    let v = unsafe { _mm256_i32gather_ps::<4>(column.as_ptr(), tap.columns) };
                    *sum = _mm256_add_ps(*sum, _mm256_mul_ps(v, tap.coverage));
                }
            }
            encode::<HDR>(rgb.map(|v| _mm256_mul_ps(v, scale)), pixels, encoded);
        }
    }
    let end_row = ((first + out.len() / (3 * ow)) * h).div_ceil(oh);
    counters.finish::<HDR>((end_row - start_row) * w)
}
