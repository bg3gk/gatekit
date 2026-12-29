use gatekit_packages::archive::u32le;
use image::RgbaImage;
use std::io;

pub(crate) fn decode(data: &[u8], limit: u32) -> io::Result<RgbaImage> {
    blocks(data, limit, None, limit, |_| Ok(()))
}

pub(crate) fn blocks(
    data: &[u8],
    limit: u32,
    cell: Option<u32>,
    side: u32,
    charge: impl Fn(usize) -> io::Result<()>,
) -> io::Result<RgbaImage> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid or unsupported DDS");
    if !data.starts_with(b"DDS ") || u32le(data, 4)? != 124 || data.len() < 128 {
        return Err(invalid());
    }
    let (mut w, mut h) = (u32le(data, 16)?, u32le(data, 12)?);
    if !(1..=limit).contains(&w) || !(1..=limit).contains(&h) || cell.is_some_and(|t| t >= 16) {
        return Err(invalid());
    }
    if u32le(data, 80)? == 65
        && u32le(data, 88)? == 32
        && u32le(data, 92)? == 0xff0000
        && u32le(data, 96)? == 0xff00
        && u32le(data, 100)? == 255
        && u32le(data, 104)? == 0xff000000
        && u32le(data, 20)? == w * 4
    {
        let raw = data
            .get(128..128 + (w * h * 4) as usize)
            .ok_or_else(invalid)?;
        charge(raw.len())?;
        let mut out = raw.to_vec();
        for p in out.as_chunks_mut::<4>().0 {
            p.swap(0, 2)
        }
        return RgbaImage::from_raw(w, h, out).ok_or_else(invalid);
    }
    type Decoder = fn(&[u8], &mut [u8], usize);
    let (mut at, size, decode): (usize, usize, Decoder) = match &data[84..88] {
        b"DXT1" => (128, 8, bcdec_rs::bc1),
        b"DXT5" => (128, 16, bcdec_rs::bc3),
        b"DX10" if matches!(u32le(data, 128)?, 98 | 99) => (148, 16, bcdec_rs::bc7),
        b"BC4U" | b"ATI1" => (128, 8, |b, t, _| {
            let mut v = [0; 16];
            bcdec_rs::bc4(b, &mut v, 4, false);
            for (p, x) in t.as_chunks_mut::<4>().0.iter_mut().zip(v) {
                p.copy_from_slice(&[x, x, x, 255]);
            }
        }),
        b"BC5U" | b"ATI2" => (128, 16, |b, t, _| {
            let mut v = [0; 32];
            bcdec_rs::bc5(b, &mut v, 8, false);
            for (p, x) in t
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(v.as_chunks::<2>().0)
            {
                p.copy_from_slice(&[x[0], x[1], 0, 255]);
            }
        }),
        _ => return Err(invalid()),
    };
    if w.max(h) > side {
        for _ in 1..u32le(data, 28)? {
            if w.max(h) <= side.max(1) {
                break;
            }
            at += size * w.div_ceil(4) as usize * h.div_ceil(4) as usize;
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
    }
    let blocks = w.div_ceil(4) as usize;
    let raw = data
        .get(at..at + size * blocks * h.div_ceil(4) as usize)
        .ok_or_else(invalid)?;
    charge((w * h * 4) as usize)?;
    let mut out = RgbaImage::new(w, h);
    let rows = h.div_ceil(4) as usize;
    let (left, top, nx, ny) = match cell {
        Some(t) if w % 16 == 0 && h % 16 == 0 => {
            let (x, y) = (blocks / 4, rows / 4);
            // Bilinear filtering straddles both cell boundaries, including wrap.
            (
                t as usize % 4 * x + blocks - 1,
                t as usize / 4 * y + rows - 1,
                x + 2,
                y + 2,
            )
        }
        _ => (0, 0, blocks, rows),
    };
    let mut pixels = [0; 64];
    let mut last = &[][..];
    for row in top..top + ny {
        let by = row % rows;
        for column in left..left + nx {
            let bx = column % blocks;
            let i = by * blocks + bx;
            let block = &raw[i * size..(i + 1) * size];
            if last != block {
                decode(block, &mut pixels, 16);
                last = block;
            }
            let (x, y) = (bx * 4, by * 4);
            let n = 4 * (w as usize - x).min(4);
            for j in 0..4.min(h as usize - y) {
                let start = 4 * ((y + j) * w as usize + x);
                out.as_mut()[start..start + n].copy_from_slice(&pixels[16 * j..16 * j + n]);
            }
        }
    }
    Ok(out)
}

#[test]
fn selects_authored_mips_and_rejects_a_truncated_level() {
    let mut raw = vec![0; 128];
    raw[..4].copy_from_slice(b"DDS ");
    raw[4] = 124;
    raw[12] = 4;
    raw[16] = 8;
    raw[28] = 3;
    raw[84..88].copy_from_slice(b"DXT1");
    for value in [1, 1, 15, 31] {
        raw.extend_from_slice(&[value, 0, 0, 0, 0, 0, 0, 0]);
    }
    let full = decode(&raw, 8192).unwrap();
    assert_eq!(full.get_pixel(0, 0), full.get_pixel(7, 3));
    let small = blocks(&raw, 8192, None, 2, |_| Ok(())).unwrap();
    assert_eq!(small.dimensions(), (2, 1));
    assert_eq!(small.get_pixel(0, 0).0, [0, 0, 255, 255]);
    assert!(blocks(&raw[..raw.len() - 1], 8192, None, 2, |_| Ok(())).is_err());
}
