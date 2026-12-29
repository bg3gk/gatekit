use super::{Assets, R};
use image::RgbaImage;
fn d(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
}
fn s(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap()) as usize
}
pub fn extract(dir: &Assets, key: &str) -> R<[RgbaImage; 3]> {
    let mut layers = Vec::new();
    assert_eq!(key.len(), 32);
    for name in dir.paths_with_extension("gts") {
        let g = dir.read_range(name, 0, 204)?;
        assert!(d(&g, 144) <= 64 << 20);
        let meta = dir.read_range(name, d(&g, 148) as u64, d(&g, 144))?;
        {
            let pattern = key
                .as_bytes()
                .iter()
                .flat_map(|&c| [c, 0])
                .collect::<Vec<_>>();
            let Some(pos) = (0..meta.len().saturating_sub(64))
                .step_by(2)
                .find(|&x| meta[x] == pattern[0] && meta[x..x + 64] == pattern)
            else {
                continue;
            };
            let w = d(&meta, pos + 76);
            let h = d(&meta, pos + 88);
            let ox = d(&meta, pos + 100);
            let oy = d(&meta, pos + 112);
            assert!(w > 0 && h > 0 && w <= 16384 && h <= 16384);
            let align = |a: usize| assert_eq!(a % 128, 0);
            for a in [w, h, ox, oy] {
                align(a);
            }
            let read = |at: usize, len| {
                assert!(len <= 64 << 20);
                dir.read_range(name, at as u64, len).unwrap()
            };
            assert_eq!((d(&g, 4), d(&g, 28), d(&g, 52), d(&g, 60)), (5, 3, 144, 8));

            let flat = read(d(&g, 72), 12 * d(&g, 68));
            let pages = read(d(&g, 136), 536 * d(&g, 132));
            let entries = read(d(&g, 160), d(&g, 156) * 20);
            let hdrs = dir
                .paths_with_extension("gtp")
                .map(|p| (p.rsplit('/').next().unwrap(), p))
                .collect::<std::collections::BTreeMap<_, _>>();

            let page = d(&g, 128);
            for layer in 0..3 {
                let start = (0..4).find(|&i| (w.max(h) >> i) <= 1024).unwrap_or(3);
                let mip = (0..=start)
                    .rev()
                    .chain(start + 1..4)
                    .find(|&mip| {
                        let (w, h, ox, oy) = (w >> mip, h >> mip, ox >> mip, oy >> mip);
                        if w < 128 || h < 128 || [w, h, ox, oy].iter().any(|n| n % 128 != 0) {
                            return false;
                        }
                        let levels = read(d(&g, 44) + 16 * mip, 16);
                        (0..h / 128).all(|ty| {
                            let row = read(
                                d(&levels, 8) + 12 * ((ty + oy / 128) * d(&levels, 0) + ox / 128),
                                12 * w / 128,
                            );
                            (0..w / 128).all(|tx| d(&row, tx * 12 + 4 * layer) < d(&g, 68))
                        })
                    })
                    .ok_or_else(|| format!("missing VT {key}, layer {layer}"))?;
                let (w, h, ox, oy) = (w >> mip, h >> mip, ox >> mip, oy >> mip);
                let levels = read(d(&g, 44) + 16 * mip, 16);
                assert!(w <= 8192 && h <= 8192);
                dir.charge(w * h * 4)?;
                let mut out = vec![0u8; w * h * 4];
                for ty in 0..h / 128 {
                    let row = read(
                        d(&levels, 8) + 12 * ((ty + oy / 128) * d(&levels, 0) + ox / 128),
                        12 * w / 128,
                    );
                    for tx in 0..w / 128 {
                        let t = d(&row, tx * 12 + 4 * layer);
                        if t >= d(&g, 68) {
                            panic!("missing {tx} {ty} {layer}");
                        }
                        let info = &flat[t * 12..];
                        let file = String::from_utf16(
                            &pages[536 * s(info, 0)..][..512]
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|v| s(v, 0) as u16)
                                .take_while(|v| *v != 0)
                                .collect::<Vec<_>>(),
                        )?;
                        let j = hdrs[file.to_ascii_lowercase().as_str()];
                        let pg = s(info, 2);
                        let ix = s(info, 4);
                        let addr = |n: usize, len: usize| {
                            assert!(len <= 1 << 20);
                            dir.read_range(j, (pg * page + n) as u64, len).unwrap()
                        };
                        let off = d(&addr(if pg == 0 { 28 + 4 * ix } else { 4 + 4 * ix }, 4), 0);
                        let head = addr(off, 12);
                        let chunk = addr(off + 12, d(&head, 8));
                        let mut tile = vec![0; 144 * 144 * 4];
                        if d(&head, 0) == 0 {
                            for p in tile.as_chunks_mut::<4>().0 {
                                p.copy_from_slice(&chunk[..4]);
                            }
                        } else {
                            assert_eq!(d(&head, 0), 9);
                            let param = entries
                                .as_chunks::<20>()
                                .0
                                .iter()
                                .find(|e| d(*e, 0) == d(&head, 4))
                                .unwrap();
                            let codec = read(d(param, 12) + 2, 16);
                            let raw = if codec.starts_with(b"lz4\0") {
                                lz4_flex::block::decompress(&chunk, 25920)?
                            } else if codec.starts_with(b"raw\0") {
                                chunk
                            } else if codec.starts_with(b"lz77\0") {
                                fast(&chunk)
                            } else {
                                panic!("{codec:?}")
                            };
                            for by in 2..34 {
                                for bx in 2..34 {
                                    bcdec_rs::bc3(
                                        &raw[(by * 36 + bx) * 16..],
                                        &mut tile[4 * (144 * by + bx) * 4..],
                                        144 * 4,
                                    );
                                }
                            }
                        }
                        for y in 0..128 {
                            let src = 4 * ((y + 8) * 144 + 8);
                            let dst = 4 * ((ty * 128 + y) * w + tx * 128);
                            out[dst..dst + 512].copy_from_slice(&tile[src..src + 512]);
                        }
                    }
                }
                layers.push(
                    RgbaImage::from_raw(w as u32, h as u32, out)
                        .ok_or("invalid virtual texture")?,
                );
            }
            return layers.try_into().map_err(|_| "missing layers".into());
        }
    }
    Err(format!("missing texture {key}").into())
}
fn fast(src: &[u8]) -> Vec<u8> {
    let lvl = 1 + (src[0] >> 5);
    assert!(lvl <= 2);
    let mut i = 0;
    let mut out = Vec::with_capacity(25920);
    while i < src.len() {
        let c = if i == 0 { src[i] & 31 } else { src[i] };
        i += 1;
        if c < 32 {
            let n = c as usize + 1;
            out.extend_from_slice(&src[i..i + n]);
            i += n;
        } else {
            let mut n = (c >> 5) as usize + 2;
            if n == 9 {
                loop {
                    let e = src[i];
                    i += 1;
                    n += e as usize;
                    if lvl == 1 || e != 255 {
                        break;
                    }
                }
            }
            let mut dist = 1 + (((c & 31) as usize) << 8) + src[i] as usize;
            i += 1;
            if lvl == 2 && dist == 8192 {
                dist += u16::from_be_bytes([src[i], src[i + 1]]) as usize;
                i += 2;
            }
            assert!(n <= 25920);
            for _ in 0..n {
                out.push(out[out.len() - dist]);
            }
        }
        assert!(out.len() <= 25920);
    }
    assert!(out.len() >= 20736);
    out
}
