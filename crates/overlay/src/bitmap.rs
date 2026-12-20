//! Rasterize the opaque console on its worker using the same GPUI scene as the surface.
use crate::{Frame, font, valid};
use anyhow::{Context, Result, bail, ensure};
use gpui::{
    AtlasBackend, AtlasKey, AtlasState, AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds,
    ContentMask, DevicePixels, Hsla, PlatformAtlas, PrimitiveBatch, Rgba, ScaledPixels, Size,
    TileId,
};
use std::{borrow::Cow, cell::RefCell};

// Each texture is one tightly packed glyph. AtlasState deduplicates repeated
// glyphs while building the frame. No references survive the finished bitmap.
#[derive(Default)]
struct MaskStore(Vec<Option<Box<[u8]>>>);

impl MaskStore {
    fn get(&self, texture: AtlasTextureId) -> Option<&[u8]> {
        self.0.get(texture.index as usize)?.as_deref()
    }
}

impl AtlasBackend for MaskStore {
    fn insert(
        &mut self,
        kind: AtlasTextureKind,
        is_image: bool,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> Result<AtlasTile> {
        ensure!(
            kind == AtlasTextureKind::Monochrome && !is_image,
            "Expected a monochrome console glyph"
        );
        let (width, height) = (size.width.0, size.height.0);
        ensure!(
            width > 0
                && height > 0
                && (width as usize).checked_mul(height as usize) == Some(bytes.len()),
            "Invalid glyph mask dimensions"
        );
        let index = u32::try_from(self.0.len())?;
        self.0.push(Some(bytes.into()));
        Ok(AtlasTile {
            texture_id: AtlasTextureId { index, kind },
            tile_id: TileId(0),
            padding: 0,
            bounds: Bounds::new(Default::default(), size),
        })
    }

    fn remove(&mut self, tile: AtlasTile) {
        self.0[tile.texture_id.index as usize] = None;
    }

    fn texture_bytes(&self, texture: AtlasTextureId) -> usize {
        self.get(texture).map_or(0, <[u8]>::len)
    }
}

#[derive(Default)]
struct Atlas(RefCell<AtlasState<MaskStore>>);

impl PlatformAtlas for Atlas {
    fn get_or_insert_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        self.0.borrow_mut().get_or_insert_with(key, build)
    }

    fn remove(&self, key: &AtlasKey) {
        self.0.borrow_mut().remove(key);
    }

    fn remove_where(&self, predicate: &mut dyn FnMut(&AtlasKey) -> bool) {
        self.0.borrow_mut().remove_where(predicate);
    }

    fn texture_bytes(&self, texture: AtlasTextureId) -> usize {
        self.0.borrow().texture_bytes(texture)
    }

    fn take_glyphs_invalidated(&self) -> bool {
        self.0.borrow().glyphs_invalidated_flag().take()
    }
}

fn paint(
    pixels: &mut [[u8; 4]],
    width: usize,
    bounds: Bounds<ScaledPixels>,
    clip: ContentMask<ScaledPixels>,
    color: Hsla,
    mask: Option<&[u8]>,
) {
    // The scene uses integral device pixels. Clipping changes the source
    // offset, but every glyph row still has its original stride.
    let area = bounds.intersect(&clip.bounds);
    let left = area.left().0 as usize;
    let right = (area.right().0 as usize).min(width);
    let top = area.top().0 as usize;
    let bottom = (area.bottom().0 as usize).min(pixels.len() / width);
    if left >= right || top >= bottom {
        return;
    }
    let Rgba { r, g, b, a } = color.into();
    let ink = [r, g, b, a].map(|v| (v * 255.).round() as u8);
    let stride = bounds.size.width.0 as usize;
    let dx = (left as f32 - bounds.left().0) as usize;
    let dy = (top as f32 - bounds.top().0) as usize;
    for y in top..bottom {
        let row = &mut pixels[y * width + left..y * width + right];
        if mask.is_none() && ink[3] == 255 {
            row.fill(ink);
            continue;
        }
        let offset = (dy + y - top) * stride + dx;
        for (x, dst) in row.iter_mut().enumerate() {
            let coverage = mask.map_or(255, |bytes| bytes[offset + x]);
            let alpha = u32::from(ink[3]) * u32::from(coverage);
            const FULL: u32 = 255 * 255;
            for channel in 0..3 {
                let from = u32::from(dst[channel]);
                let to = u32::from(ink[channel]);
                dst[channel] = ((from * (FULL - alpha) + to * alpha + FULL / 2) / FULL) as u8;
            }
            dst[3] = 255;
        }
    }
}

impl Frame {
    /// Return tightly packed opaque RGBA8 pixels, starting at the top left.
    pub fn rgba(self) -> Result<Vec<u8>> {
        ensure!(valid(self.width, self.height), "Invalid viewport");
        let (width, height) = (self.width as usize, self.height as usize);
        let atlas = Atlas::default();
        let scene = self.scene(&font::face()?, &atlas)?;
        let masks = atlas.0.into_inner().backend;
        let mut pixels = vec![[0; 4]; width * height];
        for batch in scene.batches() {
            match batch {
                PrimitiveBatch::Quads(range) => {
                    for quad in &scene.quads[range] {
                        ensure!(
                            quad.corner_radii == Default::default()
                                && quad.border_widths == Default::default(),
                            "Expected a plain rectangle"
                        );
                        let ink = quad
                            .background
                            .as_solid()
                            .context("Expected a solid fill")?;
                        paint(
                            &mut pixels,
                            width,
                            quad.bounds,
                            quad.content_mask,
                            ink,
                            None,
                        );
                    }
                }
                PrimitiveBatch::MonochromeSprites { texture_id, range } => {
                    let mask = masks.get(texture_id).context("Missing glyph mask")?;
                    for sprite in &scene.monochrome_sprites[range] {
                        let size = sprite.tile.bounds.size;
                        ensure!(
                            sprite.transformation == Default::default()
                                && sprite.bounds.size.width.0 == size.width.0 as f32
                                && sprite.bounds.size.height.0 == size.height.0 as f32,
                            "Expected a glyph at its original size"
                        );
                        paint(
                            &mut pixels,
                            width,
                            sprite.bounds,
                            sprite.content_mask,
                            sprite.color,
                            Some(mask),
                        );
                    }
                }
                other => bail!("Unsupported console batch {}", other.label()),
            }
        }
        Ok(pixels.into_flattened())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounds;

    #[test]
    fn opaque_rows_follow_paint_order_and_clip_to_the_viewport() -> Result<()> {
        assert!(Frame::new(0, 2, 0).rgba().is_err());
        assert!(Frame::new(2, u32::MAX, 0).rgba().is_err());
        let mut frame = Frame::new(3, 2, 0x121820);
        frame.rect(-2, -1, 4, 3, 0xfe0102);
        frame.rect(1, 1, 8, 8, 0x0304fb);
        let red = [254, 1, 2, 255];
        let blue = [3, 4, 251, 255];
        let background = [18, 24, 32, 255];
        assert_eq!(
            frame.rgba()?,
            [red, red, background, red, blue, blue].concat()
        );
        Ok(())
    }

    #[test]
    fn clipped_mask_uses_its_own_stride_and_multiplies_opacity_once() {
        let mut pixels = [[0, 0, 255, 255]; 4];
        paint(
            &mut pixels,
            2,
            bounds(-1, -1, 3, 3),
            ContentMask {
                bounds: bounds(1, 0, 1, 2),
            },
            gpui::rgba(0xff000080).into(),
            Some(&[0, 0, 0, 0, 255, 255, 0, 255, 128]),
        );
        assert_eq!(
            pixels,
            [
                [0, 0, 255, 255],
                [128, 0, 127, 255],
                [0, 0, 255, 255],
                [64, 0, 191, 255],
            ]
        );
    }

    #[test]
    fn text_between_quads_reuses_coverage_and_respects_occlusion() -> Result<()> {
        let mut frame = Frame::new(60, 32, 0);
        frame.text(0, 0, 24., 0xffffff, "Щ");
        frame.text(20, 0, 24., 0xffffff, "Щ");
        frame.text(40, 0, 24., 0xffffff, "Щ");
        frame.rect(20, 0, 20, 32, 0x123456);
        let result = frame.rgba()?;
        let (pixels, remainder) = result.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert!(pixels.iter().all(|p| p[3] == 255));
        assert!(pixels.iter().any(|p| p[0] > 200));
        assert!(
            pixels
                .iter()
                .any(|p| p[0] == p[1] && (1..255).contains(&p[0]))
        );
        for row in pixels.as_chunks::<60>().0 {
            assert_eq!(row[..20], row[40..]);
            assert_eq!(row[20..40], [[0x12, 0x34, 0x56, 255]; 20]);
        }
        Ok(())
    }
}
