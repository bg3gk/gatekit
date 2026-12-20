//! Read-only NTFS default-stream allocation. No data reads, path disclosure,
//! traversal of reparse points, or dependence on Git ignore rules.
use super::*;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
};
use windows_sys::Win32::Storage::FileSystem::*;

type Id = (u64, [u8; 16]);

fn identity(file: &File) -> io::Result<Id> {
    let mut info = FILE_ID_INFO::default();
    // Both queries use the original open handle and a matching fixed-size buffer.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn standard(file: &File) -> io::Result<FILE_STANDARD_INFO> {
    let mut info = FILE_STANDARD_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if info.Directory
        || info.DeletePending
        || info.NumberOfLinks == 0
        || info.EndOfFile < 0
        || info.AllocationSize < 0
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(info)
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Totals {
    directories: u64,
    skipped_reparse_points: u64,
    files: u64,
    logical_bytes: u64,
    unique_files: u64,
    unique_logical_bytes: u64,
    allocated_bytes: u64,
    hard_links: HardLinks,
    errors: BTreeMap<String, u64>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct HardLinks {
    // Includes every identity with multiple NTFS names, even when only one
    // of those names lies within the measured trees.
    files: u64,
    paths: u64,
    allocated_bytes: u64,
    external_files: u64,
    external_links: u64,
    external_allocated_bytes: u64,
}

struct Link {
    logical: u64,
    allocated: u64,
    expected: u32,
    seen: u32,
}
#[derive(Default)]
struct Scan {
    stats: Totals,
    // Single-link files require no identity cache. Only aliases are retained.
    linked: HashMap<Id, Link>,
}
impl Scan {
    fn error(&mut self, operation: &str, e: io::Error) {
        let code = e
            .raw_os_error()
            .map_or_else(|| format!("{:?}", e.kind()), |n| n.to_string());
        *self
            .stats
            .errors
            .entry(format!("{operation}/{code}"))
            .or_default() += 1;
    }
    fn opened(&mut self, path: &Path, dir: bool) -> io::Result<Option<File>> {
        // Pin directory components against rename while enumerating descendants.
        // No content access is required, even for open renderer binaries.
        let file = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(
                FILE_SHARE_READ | FILE_SHARE_WRITE | if dir { 0 } else { FILE_SHARE_DELETE },
            )
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = file.metadata()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            self.stats.skipped_reparse_points += 1;
            return Ok(None);
        }
        if meta.is_dir() != dir {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(file))
    }
    fn directory(
        &mut self,
        path: &Path,
        seen: &mut HashSet<Id>,
    ) -> io::Result<Option<(File, fs::ReadDir)>> {
        let Some(dir) = self.opened(path, true)? else {
            return Ok(None);
        };
        if !seen.insert(identity(&dir)?) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        self.stats.directories += 1;
        Ok(Some((dir, fs::read_dir(path)?)))
    }
    fn walk(&mut self, root: &Path, seen: &mut HashSet<Id>, all: &mut Scan) -> io::Result<()> {
        let root = std::path::absolute(root)?;
        let mut parents = Vec::new();
        for path in root
            .ancestors()
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let Some(dir) = self.opened(path, true)? else {
                return Ok(());
            };
            parents.push(dir);
        }
        let Some(start) = self.directory(&root, seen)? else {
            return Ok(());
        };
        let mut stack = vec![start];
        while let Some((_, entries)) = stack.last_mut() {
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            let (path, meta) = match entry.and_then(|e| Ok((e.path(), e.metadata()?))) {
                Ok(v) => v,
                Err(e) => {
                    self.error("enumerate", e);
                    continue;
                }
            };
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                self.stats.skipped_reparse_points += 1;
            } else if meta.is_dir() {
                match self.directory(&path, seen) {
                    Ok(Some(dir)) => stack.push(dir),
                    Ok(None) => {}
                    Err(e) => self.error("directory", e),
                }
            } else if let Err(e) = self.file(&path, all) {
                self.error("file", e)
            }
        }
        Ok(())
    }
    fn file(&mut self, path: &Path, all: &mut Scan) -> io::Result<()> {
        let Some(file) = self.opened(path, false)? else {
            return Ok(());
        };
        let info = standard(&file)?;
        let id = (info.NumberOfLinks > 1)
            .then(|| identity(&file))
            .transpose()?;
        let logical = info.EndOfFile as u64;
        let allocated = info.AllocationSize as u64;
        let mut changed = false;
        for scan in [&mut *self, all] {
            scan.stats.files += 1;
            scan.stats.logical_bytes += logical;
            if let Some(key) = id {
                let link = scan.linked.entry(key).or_insert(Link {
                    logical,
                    allocated,
                    expected: info.NumberOfLinks,
                    seen: 0,
                });
                link.seen += 1;
                if (link.logical, link.allocated, link.expected)
                    != (logical, allocated, info.NumberOfLinks)
                    || link.seen > link.expected
                {
                    changed = true;
                }
            } else {
                scan.stats.unique_files += 1;
                scan.stats.unique_logical_bytes += logical;
                scan.stats.allocated_bytes += allocated;
            }
        }
        if changed {
            self.error("changedLink", io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
    fn finish(mut self) -> Totals {
        let h = &mut self.stats.hard_links;
        for link in self.linked.into_values() {
            self.stats.unique_files += 1;
            self.stats.unique_logical_bytes += link.logical;
            self.stats.allocated_bytes += link.allocated;
            h.files += 1;
            h.paths += u64::from(link.seen);
            h.allocated_bytes += link.allocated;
            if link.expected > link.seen {
                h.external_files += 1;
                h.external_links += u64::from(link.expected - link.seen);
                h.external_allocated_bytes += link.allocated;
            }
        }
        self.stats
    }
}

pub(super) fn measure(roots: &[PathBuf]) -> Result<Value> {
    let mut all = Scan::default();
    let mut seen = HashSet::new();
    let mut reports = Vec::new();
    for path in roots {
        let mut scan = Scan::default();
        if let Err(e) = scan.walk(path, &mut seen, &mut all) {
            scan.error("root", e);
        }
        let stats = scan.finish();
        all.stats.directories += stats.directories;
        all.stats.skipped_reparse_points += stats.skipped_reparse_points;
        for (key, count) in &stats.errors {
            *all.stats.errors.entry(key.clone()).or_default() += count;
        }
        reports.push(stats);
    }
    Ok(json!({"complete":all.stats.errors.is_empty(),"roots":reports,"combined":all.finish()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_names_and_allocations_without_following_junctions() -> Result<()> {
        let scratch = Scratch::create()?;
        let [a, b, outside] = ["a", "b", "outside"].map(|p| scratch.0.join(p));
        for dir in [&a, &b, &outside] {
            fs::create_dir(dir)?
        }
        let source = a.join("source");
        fs::write(&source, [3; 8193])?;
        fs::write(a.join(".ignored"), [7; 4096])?;
        fs::write(outside.join("secret"), [0; 1024])?;
        let allocation = standard(&File::open(&source)?)?.AllocationSize as u64;
        let second = standard(&File::open(a.join(".ignored"))?)?.AllocationSize as u64;
        assert!(allocation >= 8193);
        let links = [a.join("other"), b.join("shared"), outside.join("external")];
        for link in &links {
            fs::hard_link(&source, link)?
        }
        let skip = a.join("skip");
        junction::create(&outside, &skip)?;
        let report = measure(&[a.clone(), b])?;
        let ignored = measure(&[skip.join("secret")])?;
        fs::remove_dir(&skip)?;
        for link in links {
            fs::remove_file(link)?
        }

        assert_eq!(report["complete"], true);
        assert_eq!(report["combined"]["files"], 4);
        assert_eq!(report["combined"]["logicalBytes"], 3 * 8193 + 4096);
        assert_eq!(report["combined"]["uniqueFiles"], 2);
        assert_eq!(report["combined"]["uniqueLogicalBytes"], 8193 + 4096);
        assert_eq!(report["combined"]["allocatedBytes"], allocation + second);
        assert_eq!(report["combined"]["skippedReparsePoints"], 1);
        assert_eq!(report["combined"]["hardLinks"]["files"], 1);
        assert_eq!(report["combined"]["hardLinks"]["paths"], 3);
        assert_eq!(report["combined"]["hardLinks"]["externalLinks"], 1);
        assert_eq!(
            report["combined"]["hardLinks"]["externalAllocatedBytes"],
            allocation
        );
        assert_eq!(report["roots"][0]["hardLinks"]["externalLinks"], 2);
        assert_eq!(report["roots"][1]["hardLinks"]["externalLinks"], 3);
        assert_eq!(ignored["combined"]["skippedReparsePoints"], 1);
        assert_eq!(ignored["combined"]["files"], 0);
        assert!(!report.to_string().contains("secret"));
        let missing = measure(&[a.join("private-name")])?;
        assert_eq!(missing["complete"], false);
        assert!(!missing.to_string().contains("private-name"));
        let overlap = measure(&[a.clone(), a])?;
        assert_eq!(overlap["complete"], false);
        assert_eq!(overlap["combined"]["files"], 2);
        Ok(())
    }
}
