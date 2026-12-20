//! Derive one palette from the lossless samples, then encode only changed
//! rectangles. Static UI pixels keep the same index across a camera cut.
use super::*;
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use std::{borrow::Cow, collections::HashMap};

#[derive(Default, Clone, Copy)]
struct Bin {
    count: u64,
    sum: [u64; 3],
}

fn key([r, g, b]: [u8; 3], bits: u32) -> usize {
    let q = |v: u8| usize::from(v >> (8 - bits));
    (q(r) << (2 * bits)) | (q(g) << bits) | q(b)
}

impl Bin {
    fn add(&mut self, color: [u8; 3]) {
        self.count += 1;
        for (sum, c) in self.sum.iter_mut().zip(color) {
            *sum += u64::from(c);
        }
    }
    fn merge(&mut self, other: Bin) {
        self.count += other.count;
        for (sum, c) in self.sum.iter_mut().zip(other.sum) {
            *sum += c;
        }
    }
    fn color(self) -> [u8; 3] {
        self.sum.map(|s| ((s + self.count / 2) / self.count) as u8)
    }
}

struct Cluster {
    bins: Vec<Bin>,
    center: [u8; 3],
    axis: usize,
    error: u64,
}

impl Cluster {
    fn new(bins: Vec<Bin>) -> Self {
        let mut total = Bin::default();
        for &bin in &bins {
            total.merge(bin);
        }
        let center = total.color();
        let mut spread = [0u64; 3];
        for &bin in &bins {
            let rgb = bin.color();
            for i in 0..3 {
                spread[i] += u64::from(rgb[i].abs_diff(center[i])).pow(2) * bin.count;
            }
        }
        let axis = (0..3).max_by_key(|&i| spread[i]).unwrap();
        let error = spread[axis];
        Self {
            bins,
            center,
            axis,
            error,
        }
    }
    fn split(mut self) -> (Self, Self) {
        self.bins.sort_unstable_by_key(|b| b.color()[self.axis]);
        let half = self.bins.iter().map(|b| b.count).sum::<u64>().div_ceil(2);
        let mut sum = 0;
        let median = self
            .bins
            .iter()
            .position(|b| {
                sum += b.count;
                sum >= half
            })
            .unwrap();
        let upper = self.bins.split_off((median + 1).min(self.bins.len() - 1));
        (Self::new(self.bins), Self::new(upper))
    }
}

struct Palette {
    colors: Vec<[u8; 3]>,
    exact: Option<HashMap<[u8; 3], u8>>,
    lut: Vec<u8>,
    bits: u32,
}

impl Palette {
    fn learn(samples: &[GifSample], quality: u8) -> io::Result<Self> {
        let bits = if quality >= 50 { 5 } else { 4 };
        let mut bins = vec![Bin::default(); 1 << (3 * bits)];
        let mut exact = Some(HashMap::new());
        for frame in samples {
            let image = frame.rgb()?;
            for &pixel in image.as_chunks::<3>().0 {
                bins[key(pixel, bits)].add(pixel);
                if let Some(map) = &mut exact {
                    let n = map.len();
                    map.entry(pixel).or_insert(n as u8);
                    if map.len() > 256 {
                        exact = None;
                    }
                }
            }
        }
        if let Some(map) = &exact {
            let mut colors = vec![[0; 3]; map.len()];
            for (&rgb, &i) in map {
                colors[i as usize] = rgb;
            }
            return Ok(Self {
                colors,
                exact,
                bits,
                lut: Vec::new(),
            });
        }
        let mut clusters = vec![Cluster::new(
            bins.iter().copied().filter(|b| b.count != 0).collect(),
        )];
        while clusters.len() < 256 {
            let Some((i, _)) = clusters
                .iter()
                .enumerate()
                .filter(|(_, c)| c.bins.len() > 1)
                .max_by_key(|(_, c)| c.error)
            else {
                break;
            };
            let (a, b) = clusters.swap_remove(i).split();
            clusters.extend([a, b]);
        }
        let mut colors: Vec<_> = clusters.into_iter().map(|c| c.center).collect();
        let mut lut = vec![0; bins.len()];
        // Bounded weighted Lloyd iterations improve gradients while keeping
        // the mapping independent of frame order and temporal noise.
        for pass in 0..=quality / 34 {
            let mut groups = vec![Bin::default(); colors.len()];
            for (i, &bin) in bins.iter().enumerate().filter(|(_, b)| b.count != 0) {
                let rgb = bin.color();
                let best = colors
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, c)| {
                        let d = |i: usize| u32::from(rgb[i].abs_diff(c[i])).pow(2);
                        d(0) * 3 + d(1) * 4 + d(2) * 2
                    })
                    .unwrap()
                    .0;
                lut[i] = best as u8;
                groups[best].merge(bin);
            }
            if pass == quality / 34 {
                break;
            }
            for (color, bin) in colors.iter_mut().zip(groups) {
                if bin.count > 0 {
                    *color = bin.color();
                }
            }
        }
        Ok(Self {
            colors,
            exact: None,
            lut,
            bits,
        })
    }

    fn indices(&self, image: &RgbImage) -> Vec<u8> {
        let pixels = image.as_chunks::<3>().0;
        if let Some(map) = &self.exact {
            pixels.iter().map(|p| map[p]).collect()
        } else {
            pixels
                .iter()
                .map(|&p| self.lut[key(p, self.bits)])
                .collect()
        }
    }
}

fn changed(previous: &[u8], pixels: &[u8], width: usize) -> Option<Frame<'static>> {
    let height = pixels.len() / width;
    let (mut left, mut right, mut top, mut bottom) = (0, width, 0, height);
    if !previous.is_empty() {
        left = width;
        right = 0;
        top = height;
        bottom = 0;
        for (y, (a, b)) in previous
            .chunks_exact(width)
            .zip(pixels.chunks_exact(width))
            .enumerate()
        {
            if a == b {
                continue;
            }
            let differs = |(p, q): (&u8, &u8)| p != q;
            left = left.min(a.iter().zip(b).position(differs).unwrap());
            right = right.max(a.iter().zip(b).rposition(differs).unwrap() + 1);
            top = top.min(y);
            bottom = y + 1;
        }
        if right == 0 {
            return None;
        }
    }
    let mut data = Vec::with_capacity((right - left) * (bottom - top));
    for y in top..bottom {
        data.extend_from_slice(&pixels[y * width + left..y * width + right]);
    }
    Some(Frame {
        left: left as u16,
        top: top as u16,
        width: (right - left) as u16,
        height: (bottom - top) as u16,
        dispose: DisposalMethod::Keep,
        buffer: Cow::Owned(data),
        ..Default::default()
    })
}

pub(super) fn encode(out: &mut File, batch: &Batch, quality: u8) -> io::Result<usize> {
    let first = batch
        .frames
        .first()
        .ok_or_else(|| io::Error::other("No GIF samples"))?;
    if batch.frames.len() != batch.images.len() {
        return Err(io::Error::other("Missing GIF samples"));
    }
    let palette = Palette::learn(&batch.images, quality)?;
    let mut encoder = Encoder::new(
        out,
        first.width as u16,
        first.height as u16,
        palette.colors.as_flattened(),
    )
    .map_err(io::Error::other)?;
    encoder
        .set_repeat(Repeat::Infinite)
        .map_err(io::Error::other)?;
    let mut prior = Vec::new();
    let mut pending = None;
    let mut ticks = 0;
    let mut count = 0;
    let mut emit = |frame: &mut Frame<'_>, end: u64| -> io::Result<()> {
        while ticks < end {
            frame.delay = (end - ticks).min(u16::MAX as u64) as u16;
            ticks += u64::from(frame.delay);
            encoder.write_frame(frame).map_err(io::Error::other)?;
            count += 1;
        }
        Ok(())
    };
    for (i, sample) in batch.frames.iter().enumerate() {
        let image = batch.images[i].rgb()?;
        if image.dimensions() != (first.width, first.height) {
            return Err(io::Error::other("Inconsistent GIF dimensions"));
        }
        let start = sample
            .elapsed_ms
            .saturating_sub(first.elapsed_ms)
            .saturating_add(5)
            / 10;
        let end = batch
            .frames
            .get(i + 1)
            .map_or(batch.play_ms, |s| {
                s.elapsed_ms.saturating_sub(first.elapsed_ms)
            })
            .saturating_add(5)
            / 10;
        if start == end && i + 1 < batch.frames.len() {
            continue;
        }
        let indices = palette.indices(&image);
        if let Some(frame) = changed(&prior, &indices, first.width as usize) {
            if let Some(mut old) = pending.replace(frame) {
                emit(&mut old, start)?;
            }
            prior = indices;
        }
    }
    if let Some(mut frame) = pending {
        emit(&mut frame, (batch.play_ms.saturating_add(5) / 10).max(1))?;
    }
    encoder.into_inner().map_err(io::Error::other)?;
    Ok(count)
}
