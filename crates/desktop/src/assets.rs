//! A closed inventory keeps icons typed and limits the embedded SVG set.
use gatekit_manager::desktop::Typeface;
use gpui::{App, AssetSource, Font, FontFallbacks, SharedString, Styled, Svg, svg};
use std::borrow::Cow;

pub struct Assets;

macro_rules! symbols {
    ($($name:ident => $path:literal),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub enum Symbol { $($name),+ }

        impl Symbol {
            fn file(self) -> &'static str {
                match self { $(Self::$name => concat!($path, ".svg")),+ }
            }
        }

        const ICONS: &[(&str, &[u8])] = &[$(
            (concat!($path, ".svg"), include_bytes!(concat!("../icons/", $path, ".svg"))),
        )+];
    }
}
symbols! {
    Profiles => "account_circle",
    Add => "add",
    Check => "check",
    Checked => "check_box",
    Unchecked => "check_box_outline_blank",
    Next => "chevron_right",
    Close => "close",
    Maximize => "crop_square",
    Dashboard => "dashboard",
    Description => "description",
    Up => "expand_less",
    Down => "expand_more",
    Extension => "extension",
    Restore => "filter_none",
    Menu => "menu",
    More => "more_vert",
    Play => "play_arrow",
    Minimize => "remove",
    Save => "save",
    Settings => "settings",
    Sort => "sort",
    Star => "star",
    Favorite => "star_filled",
    Tools => "terminal",
    Warning => "warning",
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }
    fn list(&self, prefix: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(prefix))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}

pub fn glyph(symbol: Symbol) -> Svg {
    svg()
        .path(symbol.file())
        .text_color(gpui::rgb(crate::colors().muted))
        .flex_none()
        .size(crate::unit(17.))
}

pub fn register(cx: &App) -> anyhow::Result<()> {
    macro_rules! faces {
        ($($name:literal),+ $(,)?) => {
            vec![$(Cow::Borrowed(include_bytes!(concat!("../fonts/", $name, ".ttf")).as_slice())),+]
        }
    }
    cx.text_system().add_fonts(faces![
        "JetBrainsMono-Regular",
        "JetBrainsMono-Medium",
        "JetBrainsMono-SemiBold",
        "JetBrainsMono-Bold",
        "NotoSans-Regular",
        "NotoSans-Medium",
        "NotoSans-SemiBold",
        "NotoSans-Bold",
    ])
}

pub fn mono() -> Font {
    ui_font(Typeface::JetBrainsMono)
}

pub fn ui_font(face: Typeface) -> Font {
    let mut font = gpui::font(face.family());
    if face != Typeface::NotoSans {
        font.fallbacks = Some(FontFallbacks::from_fonts(vec![
            Typeface::NotoSans.family().into(),
        ]));
    }
    font
}
