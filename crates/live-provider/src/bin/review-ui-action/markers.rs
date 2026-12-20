//! Read the marker encoded into the diagnostic panel in a captured bitmap.
use super::Result;
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) const RESULT_KEY: &str = "GateKitResearchResult";

pub(super) fn read_image(mut source: impl Read) -> Result<Vec<u8>> {
    const MAX: u64 = 54 + 8192 * 8192 * 4;
    let mut data = Vec::new();
    source.by_ref().take(MAX + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX {
        return Err("Capture exceeds the size limit".into());
    }
    Ok(data)
}

type Color = [u8; 3];
const FIRST: Color = [20, 213, 183];
const LAST: Color = [242, 83, 50];
pub(super) fn colors(key: &str) -> [Color; 18] {
    let digest = Sha256::digest(key.as_bytes());
    let mut cells = [[0; 3]; 18];
    cells[0] = FIRST;
    cells[17] = LAST;
    for (i, cell) in cells[1..17].iter_mut().enumerate() {
        let byte = digest[i / 2];
        let nibble = if i % 2 == 0 { byte >> 4 } else { byte & 15 };
        *cell = [40 + (nibble >> 2) * 56, 40 + (nibble & 3) * 56, 145];
    }
    cells
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Rect {
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) width: usize,
    pub(super) height: usize,
}

fn near(pixel: &[u8], color: Color) -> bool {
    pixel[0].abs_diff(color[2]) <= 12
        && pixel[1].abs_diff(color[1]) <= 12
        && pixel[2].abs_diff(color[0]) <= 12
}

pub(super) fn scan_row(row: &[u8], palette: &[Color; 18]) -> Vec<(usize, usize)> {
    let width = row.len() / 4;
    let pixel = |x: usize| &row[x * 4..x * 4 + 3];
    let mut hits = Vec::new();
    let mut x = 0;
    while x < width {
        if !near(pixel(x), FIRST) {
            x += 1;
            continue;
        }
        let start = x;
        while x < width && near(pixel(x), FIRST) {
            x += 1;
        }
        let run = x - start;
        if !(2..=128).contains(&run) {
            continue;
        }
        // Fractional DPI scaling and edge pixels can shorten the first run.
        // Locate the last cell, then check the centers of all sixteen data cells.
        let low = start + 17 * run.saturating_sub(2).max(2);
        let high = width.min(start + 18 * (run + 2) + 1);
        for end in low..high {
            if !near(pixel(end), LAST) || end > 0 && near(pixel(end - 1), LAST) {
                continue;
            }
            let mut next = end + 1;
            while next < width && near(pixel(next), LAST) {
                next += 1;
            }
            let length = next - start;
            if !(2 * 18..=128 * 18).contains(&length) || (next - end).abs_diff(run) > 2 {
                continue;
            }
            if palette
                .iter()
                .enumerate()
                .all(|(i, c)| near(pixel(start + (i * 2 + 1) * length / 36), *c))
            {
                hits.push((start, length));
                x = next;
                break;
            }
        }
    }
    hits
}

pub(super) fn locate(bmp: &[u8], key: &str) -> Result<Vec<Rect>> {
    if bmp.len() < 54 || &bmp[..2] != b"BM" {
        return Err("Expected a captured BMP".into());
    }
    let word = |i| u32::from_le_bytes(bmp[i..i + 4].try_into().unwrap()) as usize;
    let (width, height) = (word(18), word(22));
    if !(1..=8192).contains(&width)
        || !(1..=8192).contains(&height)
        || word(2) != bmp.len()
        || word(10) != 54
        || word(14) != 40
        || word(26) != 0x0020_0001
        || word(30) != 0
        || bmp.len() != 54 + 4 * width * height
    {
        return Err("Unexpected capture dimensions or pixel format".into());
    }
    let palette = colors(key);
    let mut found = Vec::new();
    let mut last: Vec<Rect> = Vec::new();
    for (y, row) in bmp[54..].rchunks_exact(width * 4).enumerate() {
        let mut next = Vec::new();
        for (x, width) in scan_row(row, &palette) {
            let rect = if let Some(i) = last.iter().position(|r| r.x == x && r.width == width) {
                let mut rect = last.swap_remove(i);
                rect.height += 1;
                rect
            } else {
                Rect {
                    x,
                    y,
                    width,
                    height: 1,
                }
            };
            next.push(rect);
        }
        found.extend(last.drain(..).filter(|r| r.height >= 2));
        last = next;
    }
    found.extend(last.into_iter().filter(|r| r.height >= 2));
    Ok(found)
}
