use super::{checked, digest, fail};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Deterministic read-only inventory of a quiescent state tree. The caller
/// owns the output path and can compare manifests with a normal file hash.
pub fn record(root: &Path, output: &Path) -> io::Result<()> {
    let root = fs::canonicalize(root)?;
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    for ancestor in fs::canonicalize(parent)?.ancestors() {
        if same_file::is_same_file(ancestor, &root)? {
            return Err(fail("Inventory output must be outside the observed tree"));
        }
    }
    let mut pending = vec![PathBuf::new()];
    let mut rows = Vec::new();
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(root.join(&relative))? {
            let relative = relative.join(entry?.file_name());
            let path = root.join(&relative);
            let before = checked(&path)?;
            if before.is_dir() {
                rows.push(format!("directory\t{relative:?}"));
                pending.push(relative);
            } else {
                let hash = digest(&path)?;
                let after = checked(&path)?;
                if (before.len(), before.last_write_time())
                    != (after.len(), after.last_write_time())
                {
                    return Err(fail("State changed during inventory"));
                }
                rows.push(format!(
                    "file\t{relative:?}\t{}\t{}\t{hash}",
                    before.len(),
                    before.last_write_time()
                ));
            }
        }
    }
    rows.sort_unstable();
    let mut file = File::create_new(output)?;
    writeln!(file, "gatekit-inventory-v1\t{root:?}")?;
    for row in rows {
        writeln!(file, "{row}")?;
    }
    file.sync_all()?;
    println!("{}", digest(output)?);
    Ok(())
}
