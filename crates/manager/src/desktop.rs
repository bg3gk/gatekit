//! Portable presentation preferences, separate from release and profile settings.
use crate::catalog;
use gatekit_game::{appcontainer, profiles, validate_writable_file};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::PathBuf,
};

pub use gatekit_game::player::manager_shortcut;

pub fn locales() -> io::Result<PathBuf> {
    Ok(catalog::settings()?.join("Locales"))
}

#[derive(Default, Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Typeface {
    #[default]
    NotoSans,
    JetBrainsMono,
}

impl Typeface {
    pub fn family(self) -> &'static str {
        match self {
            Self::JetBrainsMono => "JetBrains Mono",
            Self::NotoSans => "Noto Sans",
        }
    }
}

pub const SCALES: [u16; 6] = [80, 90, 100, 110, 125, 150];
const MAX_SETTINGS: usize = 1 << 20;

#[derive(Default, Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub mode: Mode,
    pub font: Typeface,
    pub accent: u32,
    pub scale: u16,
}
impl Default for Appearance {
    fn default() -> Self {
        Self {
            mode: Mode::Dark,
            font: Typeface::default(),
            accent: 0xa78bfa,
            scale: 100,
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub appearance: Appearance,
    /// Empty follows the Windows UI language.
    pub locale: String,
    pub shortcuts_offered: bool,
    pub last_profile: String,
    pub collapsed: BTreeMap<String, BTreeSet<String>>,
}

pub fn identity() -> io::Result<(String, PathBuf)> {
    Ok((appcontainer::current_user_sid()?, profiles::home()?))
}

impl Preferences {
    pub fn load() -> io::Result<Self> {
        let path = catalog::settings()?.join("desktop.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        validate_writable_file(&path)?;
        use std::io::Read;
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take((MAX_SETTINGS + 1) as u64)
            .read_to_end(&mut bytes)?;
        validate_size(bytes.len())?;
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> io::Result<Self> {
        let mut data: Self = serde_json::from_slice(bytes).map_err(io::Error::other)?;
        if !SCALES.contains(&data.appearance.scale) {
            data.appearance.scale = Appearance::default().scale;
        }
        if data.appearance.accent > 0xffffff {
            data.appearance.accent = Appearance::default().accent;
        }
        Ok(data)
    }

    pub fn save(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        validate_size(bytes.len())?;
        catalog::atomic(&catalog::settings()?.join("desktop.json"), &bytes)
    }
}

fn validate_size(size: usize) -> io::Result<()> {
    if size <= MAX_SETTINGS {
        Ok(())
    } else {
        Err(io::Error::other("Desktop settings exceed 1 MiB"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_preferences_are_independent_of_profile_paths() {
        let mut data = Preferences::parse(
            br#"{"appearance":{"scale":0,"accent":4294967295},"last_profile":"id"}"#,
        )
        .unwrap();
        assert_eq!(data.appearance, Appearance::default());
        data.collapsed
            .entry("id".into())
            .or_default()
            .insert("campaign".into());
        data.appearance.mode = Mode::System;
        data.appearance.scale = 125;
        assert_eq!(
            data,
            Preferences::parse(&serde_json::to_vec(&data).unwrap()).unwrap()
        );
        assert!(Preferences::parse(b"{").is_err());
        assert!(validate_size(MAX_SETTINGS + 1).is_err());
    }
}
