//! Verified, disposable inputs for the Windows Tools distribution.
use super::*;
use std::process::Stdio;

#[derive(Deserialize)]
struct Asset {
    url: String,
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Manifest {
    frida: Asset,
    gum: Asset,
    clang: Asset,
    jdk: Asset,
    ghidra: Asset,
}

pub(super) struct Sources {
    manifest: Manifest,
    cache: PathBuf,
    stage: PathBuf,
    offline: bool,
}

pub(super) fn with_cache(
    target: &Path,
    offline: bool,
    build: impl FnOnce(&Sources) -> io::Result<()>,
) -> io::Result<()> {
    // Validate the route but keep an ordinary DOS path for clang-sys glob matching.
    profile::resolve(target)?;
    let cache = std::path::absolute(target)?.join("tools-cache");
    fs::create_dir_all(&cache)?;
    checked(&cache)?;
    let path = cache.join(".lock");
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    validate_writable_file(&path)?;
    lock.try_lock()
        .map_err(|_| io::Error::other("Another Tools build owns the cache"))?;
    let stage = cache.join("staging");
    let sources = Sources {
        manifest: serde_json::from_str(include_str!("../../../../../scripts/tools.json"))?,
        cache,
        stage,
        offline,
    };
    fs::create_dir(&sources.stage)
        .map_err(|e| io::Error::other(format!("Cannot create {}: {e}", sources.stage.display())))?;
    let result = build(&sources);
    validate_tree(&sources.stage, true)?;
    fs::remove_dir_all(&sources.stage)?;
    result
}

impl Asset {
    fn verify(&self, path: &Path) -> io::Result<()> {
        if checked(path)?.len() != self.bytes {
            return Err(io::Error::other(format!(
                "Unexpected size for {}",
                path.display()
            )));
        }
        pinned(path, &self.sha256)
    }
}

impl Sources {
    fn archive(&self, asset: &Asset) -> io::Result<PathBuf> {
        let (host, path) = asset
            .url
            .strip_prefix("https://")
            .and_then(|url| url.split_once('/'))
            .ok_or_else(|| io::Error::other("Expected HTTPS archive URL"))?;
        let name = path.rsplit('/').next().unwrap();
        component(name)?;
        let file = self.cache.join(name);
        if file.try_exists()? {
            asset.verify(&file)?;
            println!("Verified cached {name}");
            return Ok(file);
        }
        if self.offline {
            return Err(io::Error::other(format!(
                "Missing offline input: {}",
                file.display()
            )));
        }
        println!("Downloading {name} ({} bytes)", asset.bytes);
        let temp = self.stage.join(name);
        let mut out = File::create_new(&temp)?;
        gatekit_game::release::https(host, &format!("/{path}"), &mut out, asset.bytes)
            .map_err(|e| io::Error::other(format!("Downloading {name}: {e}")))?;
        drop(out);
        asset.verify(&temp)?;
        fs::rename(temp, &file)?;
        Ok(file)
    }

    pub(super) fn devkit(&self, local: Option<&Path>) -> io::Result<PathBuf> {
        self.extract_devkit(local, &self.manifest.frida, "frida-core")
    }

    pub(super) fn gum_devkit(&self, local: Option<&Path>) -> io::Result<PathBuf> {
        self.extract_devkit(local, &self.manifest.gum, "frida-gum")
    }

    // The verified devkits embed upstream notices inside their amalgamated headers.
    pub(super) fn header_notices(
        &self,
        options: &Options,
    ) -> io::Result<BTreeMap<String, Vec<u8>>> {
        let mut output = BTreeMap::new();
        for (stem, local, expected) in [
            ("frida-core", &options.devkit, CORE_HEADER),
            ("frida-gum", &options.gum_devkit, GUM_HEADER),
        ] {
            let dir = local.clone().unwrap_or_else(|| self.stage.join(stem));
            let header = fs::read_to_string(dir.join(format!("{stem}.h")))?;
            if format!("{:x}", Sha256::digest(header.as_bytes())) != expected {
                return Err(io::Error::other("Changed devkit header"));
            }
            let mut count = 0;
            for (offset, _) in header.match_indices("/*") {
                let Some((body, _)) = header[offset..].split_once("*/") else {
                    continue;
                };
                if body.contains("Copyright") || body.contains("SPDX-License-Identifier") {
                    output.insert(
                        format!("{stem}.h byte {offset}"),
                        format!("{body}*/").into_bytes(),
                    );
                    count += body.matches("Copyright").count();
                }
            }
            if count == 0 || count != header.matches("Copyright").count() {
                return Err(io::Error::other(format!("Check notices in {stem}.h")));
            }
        }
        Ok(output)
    }

    fn extract_devkit(
        &self,
        local: Option<&Path>,
        asset: &Asset,
        stem: &str,
    ) -> io::Result<PathBuf> {
        if let Some(path) = local {
            return std::path::absolute(path);
        }
        let archive = self.archive(asset)?;
        let dest = self.stage.join(stem);
        fs::create_dir(&dest)?;
        // Windows libarchive decodes XZ. Only Rust chooses and creates output paths.
        let tar = PathBuf::from(
            env::var_os("SystemRoot").ok_or_else(|| io::Error::other("Missing SystemRoot"))?,
        )
        .join("System32/tar.exe");
        // Bindgen watches the header's mtime. Restaging the same verified
        // archive must not invalidate the native build on every invocation.
        let modified = fs::metadata(&archive)?.modified()?;
        for ext in ["h", "lib"] {
            let name = format!("{stem}.{ext}");
            let file = File::create_new(dest.join(&name))?;
            run(Command::new(&tar)
                .arg("-xOf")
                .arg(&archive)
                .arg(name)
                .stdout(Stdio::from(file.try_clone()?)))?;
            file.set_modified(modified)?;
        }
        Ok(dest)
    }

    pub(super) fn clang(&self, local: Option<&Path>) -> io::Result<PathBuf> {
        if let Some(path) = local {
            return std::path::absolute(path);
        }
        let archive = self.archive(&self.manifest.clang)?;
        let mut zip = ZipArchive::new(File::open(archive)?)?;
        let mut entry = zip.by_name("libclang-18.1.1.data/platlib/clang/native/libclang.dll")?;
        let dest = self.stage.join("libclang.dll");
        io::copy(&mut entry, &mut File::create_new(&dest)?)?;
        pinned(
            &dest,
            "b13ec96d9a036d6c6c36dd09e00415ead7acc7fcfd40e721bf33ea86b3490f9d",
        )?;
        Ok(self.stage.clone())
    }

    pub(super) fn bundle(&self, local: Option<&Path>) -> io::Result<(PathBuf, Vec<Entry>)> {
        if let Some(path) = local {
            let dir = profile::resolve(path)?;
            let inventory = dir.join("INTEGRITY.json");
            checked(&inventory)?;
            let data: Bundle = serde_json::from_reader(BufReader::new(File::open(&inventory)?))?;
            return Ok((dir, data.entries));
        }
        let mut entries = Vec::new();
        for (asset, prefix, dest) in [
            (&self.manifest.jdk, "jdk-25.0.5+8/", "tools/jdk"),
            (&self.manifest.ghidra, "ghidra_12.2_PUBLIC/", "tools/ghidra"),
        ] {
            let file = self.archive(asset)?;
            unpack(&file, &self.stage, prefix, dest, &mut entries)?;
        }
        Ok((self.stage.clone(), entries))
    }
}

fn unpack(
    archive: &Path,
    stage: &Path,
    prefix: &str,
    dest: &str,
    entries: &mut Vec<Entry>,
) -> io::Result<()> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(archive)?))?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .strip_prefix(prefix)
            .ok_or_else(|| io::Error::other(format!("Unexpected ZIP member: {}", entry.name())))?;
        let path = format!("{dest}/{name}");
        if !selected(&path)? || entry.is_symlink() {
            return Err(io::Error::other(format!("Invalid ZIP member: {path}")));
        }
        let file = stage.join(&path);
        fs::create_dir_all(file.parent().unwrap())?;
        io::copy(&mut entry, &mut File::create_new(&file)?)?;
        entries.push(Entry {
            path,
            sha256: digest(&file)?,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::fixture;
    use super::*;

    #[test]
    fn local_inventory_uses_evidence_manifest_entries() -> io::Result<()> {
        fixture("inventory", |root, bundle| {
            let path = "tools/jdk/bin/java.exe";
            let sha256 = format!("{:x}", Sha256::digest(b"abc"));
            let inventory = serde_json::json!({
                "entries": [{"path": path, "sha256": sha256, "bytes": 3}],
                "total_bytes": 3,
                "note": "Fixture"
            });
            fs::write(bundle.join("INTEGRITY.json"), inventory.to_string())?;
            with_cache(root, true, |sources| {
                let (_, entries) = sources.bundle(Some(bundle))?;
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].path, path);
                assert_eq!(entries[0].sha256, sha256);
                Ok(())
            })
        })
    }

    #[test]
    fn offline_checks_cache_before_use_and_releases_the_lock() -> io::Result<()> {
        fixture("cache", |root, _| {
            let path = root.join("tools-cache/test.zip");
            let asset = Asset {
                url: "https://example.invalid/test.zip".into(),
                bytes: 3,
                sha256: format!("{:x}", Sha256::digest(b"abc")),
            };
            with_cache(root, true, |s| {
                assert!(
                    s.archive(&asset)
                        .unwrap_err()
                        .to_string()
                        .contains("offline")
                );
                assert!(with_cache(root, true, |_| Ok(())).is_err());
                fs::write(&path, b"ab")?;
                assert!(s.archive(&asset).unwrap_err().to_string().contains("size"));
                fs::write(&path, b"abd")?;
                assert!(
                    s.archive(&asset)
                        .unwrap_err()
                        .to_string()
                        .contains("SHA-256")
                );
                fs::write(&path, b"abc")?;
                assert_eq!(
                    s.archive(&asset)?,
                    std::path::absolute(&s.cache)?.join("test.zip")
                );
                Ok(())
            })?;
            assert!(!root.join("tools-cache/staging").exists());
            with_cache(root, true, |s| s.archive(&asset).map(drop))
        })
    }

    #[test]
    fn extraction_rejects_traversal_and_removes_partial_outputs() -> io::Result<()> {
        fixture("extract", |root, _| {
            let archive = root.join("input.zip");
            let mut zip = ZipWriter::new(File::create_new(&archive)?);
            for name in ["jdk/bin/java.exe", "jdk/../../outside"] {
                zip.start_file(name, SimpleFileOptions::default())?;
                zip.write_all(b"fixture")?;
            }
            zip.finish()?;
            let mut entries = Vec::new();
            let result = with_cache(root, true, |s| {
                unpack(&archive, &s.stage, "jdk/", "tools/jdk", &mut entries)
            });
            assert!(result.is_err());
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].path, "tools/jdk/bin/java.exe");
            assert!(!root.join("tools-cache/staging").exists());
            Ok(())
        })
    }
}
