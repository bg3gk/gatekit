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
pub mod resources {
    use gatekit_game::resources;
    pub use gatekit_game::resources::{
        Action, Decision, Index, Key, Operation, Reason, View, catalog, direct, resolve,
    };
    use std::{io, path::Path};

    pub fn inspect(root: &Path) -> io::Result<View> {
        resources::inspect(root, &crate::catalog::read(root)?.renderer)
    }

    pub fn clear(root: &Path, revision: &str, choice: Decision) -> io::Result<View> {
        resources::clear(
            root,
            &crate::catalog::read(root)?.renderer,
            revision,
            choice,
        )
    }

    pub fn decide(root: &Path, revision: &str, choice: Decision) -> io::Result<View> {
        resources::decide(
            root,
            &crate::catalog::read(root)?.renderer,
            revision,
            choice,
        )
    }
}

/// Disabled packages can be inspected without contributing to resolution.
pub fn inactive_index(root: &std::path::Path, id: &str) -> io::Result<resources::Index> {
    let library = gatekit_game::player::Library::open(
        root.to_str()
            .ok_or_else(|| io::Error::other("Invalid workspace path"))?,
        &gatekit_game::profile::verify(root)?,
    )?;
    let catalog = library.catalog()?;
    let mut matches = catalog
        .disabled
        .iter()
        .filter_map(|d| d.package.as_ref())
        .filter(|p| p.manifest.id == id);
    let package = matches
        .next()
        .ok_or_else(|| io::Error::other("Disabled package is no longer available"))?;
    if matches.next().is_some() || catalog.packages.iter().any(|p| p.manifest.id == id) {
        return Err(io::Error::other("Ambiguous package selection"));
    }
    gatekit_session::packages::index(package)
}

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
