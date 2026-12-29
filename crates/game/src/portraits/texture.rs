use super::{Assets, R, get};
use crate::content::portraits::dds::blocks;
use image::RgbaImage;

pub(super) fn load(c: &Assets, id: &str) -> R<RgbaImage> {
    let tex = c.item(id).ok_or_else(|| format!("missing texture {id}"))?;
    let path = get(&tex.a, "SourceFile");
    dds(c, &c.read(path)?.1).map_err(|e| format!("{path}: {e}").into())
}

pub(super) fn dds(c: &Assets, data: &[u8]) -> Result<RgbaImage, String> {
    blocks(data, 8192, None, 8192, |n| c.charge(n)).map_err(|e| e.to_string())
}

/// Use an authored mip for densely tiled detail rather than undersampling
/// the full-resolution map at portrait scale.
pub(super) fn mip(c: &Assets, id: &str, side: u32) -> R<RgbaImage> {
    let tex = c.item(id).ok_or_else(|| format!("missing texture {id}"))?;
    let path = get(&tex.a, "SourceFile");
    blocks(&c.read(path)?.1, 8192, None, side, |n| c.charge(n))
        .map_err(|e| format!("{path}: {e}").into())
}

/// The shader addresses one cell of the 4×4 atlas. Keep the original UV
/// space and decode only touched block rows and columns, including the
/// next block at a rounded UV boundary (wrapping the last row/column).
pub(super) fn atlas(c: &Assets, data: &[u8], tile: u32) -> Result<RgbaImage, String> {
    blocks(data, 8192, Some(tile), 8192, |n| c.charge(n)).map_err(|e| e.to_string())
}
#[test]
fn atlas_decodes_the_selected_cell_and_wrapped_edge() {
    let mut raw = vec![0; 128];
    raw[..4].copy_from_slice(b"DDS ");
    raw[4] = 124;
    raw[12] = 32;
    raw[16] = 32;
    raw[84..88].copy_from_slice(b"DXT1");
    for i in 0..64 {
        raw.extend_from_slice(&[i + 1, 0, 0, 0, 0, 0, 0, 0]);
    }
    let catalog = super::Catalog::default();
    let assets = catalog.assets();
    let full = dds(&assets, &raw).unwrap();
    for tile in 0..16 {
        let selected = atlas(&assets, &raw, tile).unwrap();
        for dx in 31..=40 {
            for dy in 31..=40 {
                let x = (8 * (tile % 4) + dx) % 32;
                let y = (8 * (tile / 4) + dy) % 32;
                assert_eq!(selected.get_pixel(x, y), full.get_pixel(x, y));
            }
        }
    }
    assert!(atlas(&assets, &raw, 16).is_err());
    assert!(atlas(&assets, &raw[..raw.len() - 1], 0).is_err());
}
