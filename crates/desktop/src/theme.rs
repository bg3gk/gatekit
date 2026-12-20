use gatekit_manager::desktop::{Appearance, Mode};
use gpui::{Pixels, WindowAppearance, px};
use std::cell::Cell;

pub const BASE: f32 = 13.;
pub const NOTE: f32 = 12.;
pub const BADGE: f32 = 10.;
pub const HEADING: f32 = 15.;
pub const TITLE: f32 = 20.;

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: u32,
    pub panel: u32,
    pub bar: u32,
    pub well: u32,
    pub button: u32,
    pub hover: u32,
    pub line: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub selected: u32,
    pub outline: u32,
    pub error: u32,
    pub warning: u32,
    pub green: u32,
    pub secondary: u32,
    pub light: bool,
    scale: f32,
}

pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    [0, 8, 16].into_iter().fold(0, |rgb, shift| {
        let component = |v: u32| ((v >> shift) & 255u32) as f32;
        let channel = component(a) * (1. - t) + component(b) * t;
        rgb | ((channel.round() as u32) << shift)
    })
}

fn luminance(rgb: u32) -> f32 {
    [16u32, 8, 0]
        .into_iter()
        .zip([0.2126, 0.7152, 0.0722])
        .map(|(shift, weight)| {
            let x = ((rgb >> shift) & 255) as f32 / 255.;
            weight
                * if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
        })
        .sum()
}

fn contrast(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

impl Palette {
    fn new(theme: Appearance, system_light: bool) -> Self {
        let light =
            matches!(theme.mode, Mode::Light) || (theme.mode == Mode::System && system_light);
        let choose = |dark, pale| if light { pale } else { dark };
        let bg = choose(0x181a1e, 0xf0f1f5);
        let panel = choose(0x202329, 0xffffff);
        let text = choose(0xf2f2f6, 0x191a23);
        let ink = choose(0xffffff, 0);
        let mut accent = theme.accent;
        // Adjust a swatch only as far as needed for labels on the tinted selection.
        for step in 0..=32 {
            accent = mix(theme.accent, ink, step as f32 / 32.);
            if contrast(accent, mix(panel, accent, 0.11)) >= 4.5 && contrast(accent, bg) >= 4.5 {
                break;
            }
        }
        Self {
            bg,
            panel,
            text,
            accent,
            light,
            bar: choose(0x1c1f24, 0xf8f8fb),
            well: choose(0x141619, 0xedeef3),
            button: choose(0x2b3037, 0xf0f0f6),
            hover: choose(0x353942, 0xe3e4ed),
            line: choose(0x3e424a, 0xcfd1da),
            muted: choose(0xb0b5bf, 0x505568),
            on_accent: choose(0x101118, 0xffffff),
            selected: mix(panel, accent, 0.11),
            outline: mix(panel, accent, 0.44),
            error: choose(0xffac99, 0xb11d31),
            warning: choose(0xfbc777, 0x855000),
            green: choose(0x95dcc0, 0x006143),
            secondary: choose(0xc5d3ec, 0x40527a),
            scale: f32::from(theme.scale) / 100.,
        }
    }
}

// One independent UI thread per portable Manager. Child renderers, popovers
// and hit testing use the same scale without changing the monitor's DPI.
thread_local! {
    static ACTIVE: Cell<(Appearance, bool, Palette)> = Cell::new((
        Appearance::default(), false, Palette::new(Appearance::default(), false)
    ));
}
pub fn colors() -> Palette {
    ACTIVE.get().2
}
pub fn apply(theme: Appearance, system: WindowAppearance) {
    let light = matches!(
        system,
        WindowAppearance::Light | WindowAppearance::VibrantLight
    );
    let (current, last, _) = ACTIVE.get();
    if current != theme || last != light {
        ACTIVE.set((theme, light, Palette::new(theme, light)));
    }
}
pub fn unit(value: f32) -> Pixels {
    px(value * colors().scale)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn even_extreme_swatches_keep_labels_readable() {
        for mode in [Mode::Dark, Mode::Light, Mode::System] {
            for accent in [
                0, 0x888888, 0xff0000, 0x00ff00, 0x0000ff, 0xffffff, 0xa78bfa,
            ] {
                let p = Palette::new(
                    Appearance {
                        mode,
                        accent,
                        scale: 125,
                        ..Default::default()
                    },
                    true,
                );
                assert!(contrast(p.selected, p.accent) >= 4.5);
                assert!(contrast(p.accent, p.on_accent) >= 4.5);
                for ink in [p.muted, p.warning, p.error, p.green] {
                    assert!(contrast(p.panel, ink) >= 4.5);
                }
            }
        }
        assert_eq!(Palette::new(Appearance::default(), false).accent, 0xa78bfa);
    }
}
