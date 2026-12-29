//! Eight- and ten-bit area integration. Each input sample contributes once to the
//! statistics even when a filter boundary crosses the middle of a pixel.
use super::RgbImage;
use gatekit_capture::encode_linear;
use std::thread;

#[cfg(target_arch = "x86_64")]
mod avx2;

const LUMA: [f32; 3] = [0.2627, 0.678, 0.0593];

#[derive(Default, Debug, PartialEq)]
pub(super) struct Stats {
    pub peak: f32,
    pub peak_code: usize,
    pub high: u32,
    pub luminance: [u32; 5],
}

type Point = [f32; 4];
pub(super) struct Tables<const LEVELS: usize = 1024> {
    primary: [[Point; LEVELS]; 3],
    #[cfg(target_arch = "x86_64")]
    linear: [f32; LEVELS],
    hdr: bool,
}

impl<const LEVELS: usize> Tables<LEVELS> {
    pub(super) fn new(
        hdr: bool,
        light: impl Fn(usize) -> f32,
        matrix: impl Fn([f32; 3]) -> [f32; 3],
    ) -> Self {
        // Each table carries one signed matrix column and its contribution
        // to BT.2020 luminance. The latter is in absolute nits.
        const { assert!(LEVELS == 256 || LEVELS == 1024) };
        let linear: [f32; LEVELS] = std::array::from_fn(light);
        let primary = std::array::from_fn(|c| {
            std::array::from_fn(|n| {
                let mut axis = [0.; 3];
                axis[c] = linear[n];
                let [r, g, b] = matrix(axis);
                [r, g, b, axis[c] * LUMA[c] * gatekit_capture::WHITE]
            })
        });
        Self {
            primary,
            #[cfg(target_arch = "x86_64")]
            linear,
            hdr,
        }
    }
}

impl Stats {
    #[inline(always)]
    fn sample<const RED: bool, const LEVELS: usize>(
        &mut self,
        word: [u8; 4],
        tables: &Tables<LEVELS>,
        measure: bool,
    ) -> Point {
        let packed = u32::from_le_bytes(word) as usize;
        let bits = LEVELS.ilog2();
        let r = (packed >> if RED { 0 } else { bits * 2 }) & (LEVELS - 1);
        let g = (packed >> bits) & (LEVELS - 1);
        let b = (packed >> if RED { bits * 2 } else { 0 }) & (LEVELS - 1);
        let [cr, cg, cb] = [
            tables.primary[0][r],
            tables.primary[1][g],
            tables.primary[2][b],
        ];
        let value: Point = std::array::from_fn(|i| cr[i] + cg[i] + cb[i]);
        if measure && tables.hdr {
            self.peak_code = self.peak_code.max(r.max(g).max(b));
            let m = value[0].max(value[1]).max(value[2]);
            self.peak = self.peak.max(m);
            self.high += u32::from(m > 1.);
            let level = value[3];
            let bin = usize::from(level >= 1.)
                + usize::from(level >= 5.)
                + usize::from(level >= 10.)
                + usize::from(level >= 50.);
            self.luminance[bin] += 1;
        }
        value
    }

    fn merge(&mut self, other: Self) {
        self.peak = self.peak.max(other.peak);
        self.peak_code = self.peak_code.max(other.peak_code);
        self.high += other.high;
        for (a, b) in self.luminance.iter_mut().zip(other.luminance) {
            *a += b;
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Rows<'a> {
    pub data: &'a [u8],
    pub pitch: usize,
    pub top_down: bool,
}

struct Image<'a, const LEVELS: usize> {
    source: Rows<'a>,
    tables: &'a Tables<LEVELS>,
    w: usize,
    h: usize,
    ow: usize,
    oh: usize,
}

#[inline(always)]
fn add(dest: &mut Point, value: Point, weight: f32) {
    for i in 0..4 {
        dest[i] += value[i] * weight;
    }
}

impl<const LEVELS: usize> Image<'_, LEVELS> {
    #[inline]
    fn row(&self, y: usize) -> &[[u8; 4]] {
        let source = self.source;
        let start = (if source.top_down { y } else { self.h - 1 - y }) * source.pitch;
        source.data[start..start + self.w * 4].as_chunks::<4>().0
    }

    fn rows<const RED: bool>(&self, first: usize, out: &mut [u8]) -> Stats {
        if !self.tables.hdr && (self.w, self.h) == (self.ow, self.oh) {
            // Without resampling, full-range sRGB only needs a bit-depth
            // conversion. Round encoded values directly, including endpoints.
            let max = LEVELS as u32 - 1;
            let channel = |n: u32| (((n & max) * 255 + max / 2) / max) as u8;
            let bits = LEVELS.ilog2();
            for (y, line) in out.chunks_exact_mut(3 * self.w).enumerate() {
                for (dest, &word) in line
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(self.row(first + y))
                {
                    let p = u32::from_le_bytes(word);
                    let high = p >> (2 * bits);
                    let (r, b) = if RED { (p, high) } else { (high, p) };
                    *dest = [channel(r), channel(p >> bits), channel(b)];
                }
            }
            return Stats::default();
        }
        #[cfg(target_arch = "x86_64")]
        if self.w.is_multiple_of(8) && self.ow.is_multiple_of(8) && is_x86_feature_detected!("avx2")
        {
            // SAFETY: runtime AVX2 check and complete 8-pixel groups in
            // each source and destination row.
            unsafe {
                return if self.tables.hdr {
                    avx2::rows::<RED, true, LEVELS>(self, first, out)
                } else {
                    avx2::rows::<RED, false, LEVELS>(self, first, out)
                };
            }
        }
        self.scalar::<RED>(first, out)
    }

    fn scalar<const RED: bool>(&self, first: usize, out: &mut [u8]) -> Stats {
        let Self {
            source: _,
            tables,
            w,
            h,
            ow,
            oh,
        } = *self;
        let mut stats = Stats::default();
        let mut sums = vec![[0.; 4]; ow];
        let integral = w.is_multiple_of(ow) && h.is_multiple_of(oh);
        let sx = w / ow;
        let sy = h / oh;
        let scale = if integral {
            1. / (sx * sy) as f32
        } else {
            1. / (w * h) as f32
        };
        let mut horizontal = vec![[0.; 4]; ow];
        let mut cached = None;
        for (line, dest) in out.chunks_exact_mut(ow * 3).enumerate() {
            let y = line + first;
            sums.fill([0.; 4]);
            if integral {
                for j in y * sy..(y + 1) * sy {
                    let source = self.row(j);
                    for (sum, pixels) in sums.iter_mut().zip(source.chunks_exact(sx)) {
                        for &p in pixels {
                            add(sum, stats.sample::<RED, LEVELS>(p, tables, true), 1.);
                        }
                    }
                }
            } else {
                let (lo, hi) = (y * h, (y + 1) * h);
                for j in lo / oh..hi.div_ceil(oh) {
                    if cached != Some(j) {
                        horizontal.fill([0.; 4]);
                        let measure = j * oh >= first * h;
                        let mut col = 0;
                        let mut remain = w;
                        for &word in self.row(j) {
                            let p = stats.sample::<RED, LEVELS>(word, tables, measure);
                            let take = remain.min(ow);
                            add(&mut horizontal[col], p, take as f32);
                            remain -= take;
                            if remain == 0 {
                                remain = w;
                                col += 1;
                                if take < ow {
                                    remain -= ow - take;
                                    add(&mut horizontal[col], p, (ow - take) as f32);
                                }
                            }
                        }
                        cached = Some(j);
                    }
                    let coverage = (hi.min((j + 1) * oh) - lo.max(j * oh)) as f32;
                    for (sum, &p) in sums.iter_mut().zip(&horizontal) {
                        add(sum, p, coverage);
                    }
                }
            }
            for (pixel, &[r, g, b, _]) in dest.as_chunks_mut::<3>().0.iter_mut().zip(&sums) {
                *pixel = encode_linear([r * scale, g * scale, b * scale], tables.hdr);
            }
        }
        stats
    }
}

pub(super) fn convert<const LEVELS: usize>(
    data: &[u8],
    w: u32,
    h: u32,
    red: bool,
    tables: &Tables<LEVELS>,
    out: &mut RgbImage,
) -> Stats {
    convert_rows(
        Rows {
            data,
            pitch: w as usize * 4,
            top_down: true,
        },
        w,
        h,
        red,
        tables,
        out,
    )
}

pub(super) fn convert_rows<const LEVELS: usize>(
    rows: Rows<'_>,
    w: u32,
    h: u32,
    red: bool,
    tables: &Tables<LEVELS>,
    out: &mut RgbImage,
) -> Stats {
    let (ow, oh) = (out.width() as usize, out.height() as usize);
    let source = Image {
        source: rows,
        tables,
        w: w as usize,
        h: h as usize,
        ow,
        oh,
    };
    strips(w, h, out, |first, pixels| {
        if red {
            source.rows::<true>(first, pixels)
        } else {
            source.rows::<false>(first, pixels)
        }
    })
}

#[cfg(test)]
pub(super) fn scalar<const LEVELS: usize>(
    data: &[u8],
    w: u32,
    h: u32,
    tables: &Tables<LEVELS>,
    out: &mut RgbImage,
) -> Stats {
    let source = Image {
        source: Rows {
            data,
            pitch: w as usize * 4,
            top_down: true,
        },
        tables,
        w: w as usize,
        h: h as usize,
        ow: out.width() as usize,
        oh: out.height() as usize,
    };
    strips(w, h, out, |first, pixels| {
        source.scalar::<true>(first, pixels)
    })
}

fn strips(
    w: u32,
    h: u32,
    out: &mut RgbImage,
    convert: impl Fn(usize, &mut [u8]) -> Stats + Copy + Send,
) -> Stats {
    let (ow, oh) = (out.width() as usize, out.height() as usize);
    if w * h < 640 * 480 || oh < 8 {
        return convert(0, out);
    }
    // Disjoint output rows, bounded to four lanes. The window worker
    // participates and retains ownership of the single source allocation.
    thread::scope(|scope| {
        let lines = oh.div_ceil(4);
        let mut strips = out.chunks_mut(lines * ow * 3);
        let first = strips.next().unwrap();
        let workers = strips
            .enumerate()
            .map(|(i, strip)| scope.spawn(move || convert((i + 1) * lines, strip)))
            .collect::<Vec<_>>();
        let mut stats = convert(0, first);
        for worker in workers {
            stats.merge(worker.join().unwrap());
        }
        stats
    })
}

#[cfg(test)]
mod tests;
