//! GateKit translation catalogs and BG3 localization resources.
//! Read a [`Source`] into a [`Catalog`]. Use [`loca`] and [`xml`] for
//! BG3 formats and [`Formatter`] for custom formatting.
mod bindings;
mod cache;
mod catalog;
pub use cache::native_entries;
mod game;
pub mod loca;
mod runtime;
mod source;
mod template;
pub mod xml;

pub use catalog::{Catalog, Contribution, LiteralPreview};
pub use game::*;
pub use runtime::{FormatRequest, Formatter};
pub use source::{ParameterType, SOURCE_LIMIT, Source, validate_card};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

fn canonical(tag: &str) -> Result<String, String> {
    if tag.contains('_') {
        return Err(format!("Expected a BCP 47 language tag, found {tag}"));
    }
    tag.parse::<icu_locale_core::Locale>()
        .map(|tag| tag.to_string())
        .map_err(|e| format!("{tag}: {e}"))
}

fn regular(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !metadata.is_symlink()
}

pub fn locale_files(dir: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    let inspect = || -> Result<_, String> {
        let meta = dir.symlink_metadata().map_err(|e| e.to_string())?;
        if !regular(&meta) || !meta.is_dir() {
            return Err("Expected a physical locale directory".into());
        }
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let Some(tag) = Source::language(&path)? else {
                continue;
            };
            let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
            if !regular(&meta) || !meta.is_file() || meta.len() > SOURCE_LIMIT as u64 {
                return Err(format!("Invalid or oversized catalog for {tag}"));
            }
            if files.insert(tag.clone(), path).is_some() {
                return Err(format!("Duplicate catalog for {tag}"));
            }
        }
        Ok(files)
    };
    inspect().map_err(|e| format!("{}: {e}", dir.display()))
}
