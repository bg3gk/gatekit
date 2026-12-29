//! GPUI scenes for embedded views.
//! Start with a [`Surface`] and pass its [`Frame`] to the presentation owner.
//! Host retains input routing and session state.
mod bitmap;
mod font;
mod surface;
use gpui::{Bounds, ContentMask, Quad, ScaledPixels, Scene, point, rgb, size};
pub use surface::Surface;

fn valid(w: u32, h: u32) -> bool {
    (1..=16384).contains(&w) && (1..=16384).contains(&h)
}

pub struct Frame {
    width: u32,
    height: u32,
    paint: Vec<Paint>,
}

enum Paint {
    Rect(Quad),
    Text {
        x: i32,
        y: i32,
        size: f32,
        rgb: u32,
        text: String,
    },
}

fn bounds(x: i32, y: i32, w: u32, h: u32) -> Bounds<ScaledPixels> {
    Bounds::new(
        point(ScaledPixels(x as f32), ScaledPixels(y as f32)),
        size(ScaledPixels(w as f32), ScaledPixels(h as f32)),
    )
}

impl Frame {
    pub fn new(width: u32, height: u32, background: u32) -> Self {
        let mut frame = Self {
            width,
            height,
            paint: Vec::new(),
        };
        frame.rect(0, 0, width, height, background);
        frame
    }
    fn clip(&self) -> ContentMask<ScaledPixels> {
        ContentMask {
            bounds: bounds(0, 0, self.width, self.height),
        }
    }
    pub fn rect(&mut self, x: i32, y: i32, w: u32, h: u32, color: u32) {
        self.paint.push(Paint::Rect(Quad {
            bounds: bounds(x, y, w, h),
            content_mask: self.clip(),
            background: rgb(color).into(),
            ..Default::default()
        }));
    }
    pub fn text(&mut self, x: i32, y: i32, size: f32, rgb: u32, text: impl Into<String>) {
        if size.is_finite() && (6.0..=96.0).contains(&size) {
            self.paint.push(Paint::Text {
                x,
                y,
                size,
                rgb,
                text: text.into(),
            });
        }
    }
}
