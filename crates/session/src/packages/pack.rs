//! Package the same open handles the validator inspected.
use super::{Package, Source, invalid, source, verify};
use crate::{resolve, write_new};
use std::{io, path::Path};
use zip::{CompressionMethod, DateTime, ZipWriter, write::SimpleFileOptions};

/// Create a reproducible archive with one recommended top-level directory.
/// Refuse to overwrite an existing destination or write into the input.
pub fn pack(directory: &Path, destination: &Path) -> io::Result<Package> {
    let mut input = Source::folder(directory)?;
    let (package, inventory) = input.checked_package()?;
    let absolute = std::path::absolute(destination)?;
    let filename = absolute
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| invalid("Expected ZIP filename"))?;
    source::component(filename)?;
    if !absolute
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        return Err(invalid("Expected a new .zip archive"));
    }
    let parent = resolve(absolute.parent().unwrap())?;
    if parent.starts_with(&input.root) {
        return Err(invalid("Write the archive outside its source package"));
    }
    let _parent = source::directory(&parent)?;
    let output = parent.join(filename);
    let root = &package.recommended_name;
    write_new(&output, |file| {
        let mut zip = ZipWriter::new(file);
        let base = SimpleFileOptions::default().last_modified_time(DateTime::default());
        let folder = base.compression_method(CompressionMethod::Stored);
        let member = base
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));
        zip.add_directory(format!("{root}/"), folder)?;
        for name in &inventory.directories {
            zip.add_directory(format!("{root}/{name}/"), folder)?;
        }
        for name in inventory.files.keys() {
            zip.start_file(format!("{root}/{name}"), member)?;
            input.copy(name, &mut zip)?;
        }
        zip.finish()?;
        Ok(())
    })?;
    let packed = verify(&output)?;
    if packed.sha256 != package.sha256 || packed.manifest != package.manifest {
        return Err(invalid("Archive contents differ from the source package"));
    }
    Ok(packed)
}
