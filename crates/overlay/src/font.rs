use super::*;
use gpui::{
    AtlasKey, DevicePixels, FontId, GlyphId, MonochromeSprite, PlatformAtlas, RenderGlyphParams,
    SpriteAnimationId, px,
};
use std::{borrow::Cow, collections::HashSet};
use tiny_skia::{FillRule, Mask, PathBuilder, Transform};
use ttf_parser::{Face, OutlineBuilder};

#[derive(Default)]
struct Outline(PathBuilder);

impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y)
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y)
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.0.quad_to(a, b, x, y)
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.0.cubic_to(a, b, c, d, x, y)
    }
    fn close(&mut self) {
        self.0.close()
    }
}

pub(super) fn face() -> anyhow::Result<Face<'static>> {
    Face::parse(
        include_bytes!("../../desktop/fonts/JetBrainsMono-Regular.ttf"),
        0,
    )
    .map_err(|_| anyhow::anyhow!("Invalid embedded console font"))
}

impl Frame {
    pub(super) fn scene(self, face: &Face<'_>, atlas: &dyn PlatformAtlas) -> anyhow::Result<Scene> {
        let mut scene = Scene::default();
        let clip = self.clip();
        let mut used = HashSet::new();
        for item in self.paint {
            let Paint::Text {
                x,
                y,
                size: em,
                rgb: color,
                text,
            } = item
            else {
                if let Paint::Rect(quad) = item {
                    scene.insert_primitive(quad);
                }
                continue;
            };
            let scale = em / f32::from(face.units_per_em());
            for (i, ch) in text.chars().enumerate() {
                let origin = (x as f32 + i as f32 * em * 0.6).round();
                if origin >= self.width as f32 {
                    break;
                }
                if origin + em < 0. {
                    continue;
                }
                let id = face.glyph_index(ch).unwrap_or(ttf_parser::GlyphId(0));
                let Some(bb) = face.glyph_bounding_box(id) else {
                    continue;
                };
                let left = (f32::from(bb.x_min) * scale).floor();
                let top = (f32::from(bb.y_max) * scale).ceil();
                let width = ((f32::from(bb.x_max) * scale).ceil() - left) as u32;
                let height = (top - (f32::from(bb.y_min) * scale).floor()) as u32;
                let key = AtlasKey::Glyph(RenderGlyphParams {
                    font_id: FontId(0),
                    glyph_id: GlyphId(id.0.into()),
                    font_size: px(em),
                    subpixel_variant: point(0, 0),
                    scale_factor: 1.,
                    is_emoji: false,
                    subpixel_rendering: false,
                    dilation: 0,
                });
                used.insert(key.clone());
                let Some(tile) = atlas.get_or_insert_with(key, &mut || {
                    let mut outline = Outline::default();
                    face.outline_glyph(id, &mut outline);
                    let Some(path) = outline.0.finish() else {
                        return Ok(None);
                    };
                    let Some(mut mask) = Mask::new(width, height) else {
                        return Ok(None);
                    };
                    mask.fill_path(
                        &path,
                        FillRule::Winding,
                        true,
                        Transform::from_row(scale, 0., 0., -scale, -left, top),
                    );
                    Ok(Some((
                        size(DevicePixels(width as i32), DevicePixels(height as i32)),
                        Cow::Owned(mask.data().to_vec()),
                    )))
                })?
                else {
                    continue;
                };
                scene.insert_primitive(MonochromeSprite {
                    order: 0,
                    animation: SpriteAnimationId::NONE,
                    tile,
                    bounds: bounds(
                        (origin + left) as i32,
                        (y as f32 + em - top).round() as i32,
                        width,
                        height,
                    ),
                    content_mask: clip,
                    color: rgb(color).into(),
                    transformation: Default::default(),
                });
            }
        }
        scene.finish();
        atlas.remove_where(&mut |key| !used.contains(key));
        Ok(scene)
    }
}
