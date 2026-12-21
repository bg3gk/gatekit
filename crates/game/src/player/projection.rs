//! The parent owns this view under the profile lock. AppContainer receives
//! read/execute access to Code only. The selected originals keep their ACLs.
use super::{directory, hold_route};
use crate::{
    appcontainer::Container,
    digest, fail,
    packages::{self, Package},
    profile,
    profile_shot::pin,
    validate_private_handle,
};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub(super) struct Projection {
    pub active: Vec<Package>,
    pub runtime: PathBuf,
    pub mods: PathBuf,
    _handles: Vec<File>,
    _packages: Vec<packages::Pinned>,
}

pub(super) fn project(
    container: &Container,
    runtime: &Path,
    active: &[Package],
) -> io::Result<Projection> {
    let _parents = hold_route(container.base())?;
    let code = container.base().join("Code");
    if let Err(e) = container.create_directory(&code, false)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    publish(&profile::resolve(&code)?, runtime, active)
}

fn checked_dll(path: &Path, hash: &str) -> io::Result<File> {
    let file = pin(path, false)?;
    validate_private_handle(&file, path)?;
    if digest(path)? != hash {
        return Err(fail(
            "Projected GateKit.dll changed. Existing files were preserved.",
        ));
    }
    Ok(file)
}

/// A runtime directory is its content address. The sole allowed file must
/// hash to the directory key. An empty directory is a recoverable interruption
/// before a complete write or after removal of an obsolete DLL.
fn runtime(code: &Path, source: &Path, handles: &mut Vec<File>) -> io::Result<PathBuf> {
    let mut input = pin(source, false)?;
    validate_private_handle(&input, source)?;
    let expected = digest(source)?;
    let name = format!("runtime-{expected}");
    let mut old = Vec::new();
    for entry in fs::read_dir(code)? {
        let entry = entry?;
        let leaf = entry.file_name();
        if leaf == "GateKitMods" {
            continue;
        }
        let Some(hash) = leaf
            .to_str()
            .and_then(|s| s.strip_prefix("runtime-"))
            .filter(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
        else {
            return Err(fail("Unknown file in the private Code directory"));
        };
        let dir = entry.path();
        let _route = hold_route(&dir)?;
        for member in fs::read_dir(&dir)? {
            let member = member?;
            if member.file_name() != "GateKit.dll" && member.file_name() != "GateKitMedia.dll" {
                return Err(fail("Unexpected file beside the projected GateKit.dll"));
            }
        }
        if hash != expected {
            old.push((dir, hash.to_owned()));
        }
    }
    // Do not accumulate generations if an old DLL has changed or remains busy.
    for (dir, hash) in old {
        let route = hold_route(&dir)?;
        let obsolete = if dir.join("GateKitMedia.dll").try_exists()? {
            dir.join("GateKitMedia.dll")
        } else {
            dir.join("GateKit.dll")
        };
        if obsolete.try_exists()? {
            checked_dll(&obsolete, &hash)?;
            fs::remove_file(obsolete)?;
        }
        drop(route);
        fs::remove_dir(dir)?;
    }
    let current = directory(code, &name)?;
    handles.extend(hold_route(&current)?);
    let dll = current.join(source.file_name().ok_or_else(|| fail("Missing DLL name"))?);
    if !dll.try_exists()? {
        packages::write_new(&dll, |file| io::copy(&mut input, file).map(|_| ()))?;
    }
    handles.push(checked_dll(&dll, &expected)?);
    Ok(dll)
}

fn publish(code: &Path, source: &Path, active: &[Package]) -> io::Result<Projection> {
    let mut handles = hold_route(code)?;
    let mods = directory(code, "GateKitMods")?;
    handles.extend(hold_route(&mods)?);
    let selected: BTreeMap<_, _> = active.iter().map(|p| (&p.manifest.id, p)).collect();
    if selected.len() != active.len()
        || source.starts_with(code)
        || active
            .iter()
            .any(|p| p.root.starts_with(code) || code.starts_with(&p.root))
    {
        return Err(fail("Duplicate package or overlapping code projection"));
    }
    // The library transaction owns receipt validation, interrupted installs
    // and safe replacement. Never adopt a manual copy into this private view.
    let previous = packages::projected(&mods)?;
    let destination = |p: &Package| {
        if p.root.is_file() {
            mods.join(&p.recommended_name)
        } else {
            mods.join(p.root.file_name().expect("verified package folder"))
        }
    };
    let runtime = runtime(code, source, &mut handles)?;
    // Retire renamed folders first, so two selected packages can exchange names.
    for (id, (root, digest)) in &previous {
        if selected.get(id).is_none_or(|p| destination(p) != *root) {
            packages::uninstall_reviewed(&mods, id, Some(digest))?;
        }
    }
    let mut pins = Vec::with_capacity(active.len());
    let mut views = Vec::with_capacity(active.len());
    for pkg in active {
        let old = previous
            .get(&pkg.manifest.id)
            .filter(|(root, _)| root == &destination(pkg));
        let mut projected = match old {
            Some((root, digest)) if *digest == pkg.sha256 => Package {
                root: root.clone(),
                ..pkg.clone()
            },
            _ => packages::project_reviewed(
                &mods,
                &pkg.root,
                old.is_some(),
                Some(&pkg.sha256),
                old.map(|(_, digest)| digest.as_str()),
            )?,
        };
        // Re-read the published tree with the SDK validator and retain its
        // handles until launch completes, including when the cache was reused.
        if pkg.root.is_file() {
            projected.archive = Some(pkg.root.clone());
        }
        pins.push(packages::pin(&projected)?);
        views.push(projected);
    }
    Ok(Projection {
        active: views,
        runtime,
        mods,
        _handles: handles,
        _packages: pins,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fixture(run: impl FnOnce(&Path, &Path, &Path) -> io::Result<()>) -> io::Result<()> {
        let parent = profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
        let root = parent.join(format!("code-projection-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let code = directory(&root, "Code")?;
        let runtime = root.join("GateKit.dll");
        fs::write(&runtime, b"inert v1")?;
        let source = directory(&root, "Source Ω")?;
        fs::copy(
            crate::project::author::samples::examples().join("data/manifest.toml"),
            source.join("manifest.toml"),
        )?;
        fs::write(directory(&source, "Colors")?.join("color.txt"), b"red")?;
        let result = run(&code, &runtime, &source);
        if profile::resolve(&root)? == root {
            crate::validate_tree(&root, true)?;
            fs::remove_dir_all(&root)?;
        }
        result
    }

    #[test]
    fn archive_keeps_native_data_and_index_in_place() -> io::Result<()> {
        fixture(|code, runtime, source| {
            use gatekit_session::packages::{index, pack};
            let data = directory(source, "Data")?;
            fs::write(directory(&data, "Public")?.join("sample.bin"), [7u8; 8192])?;
            let archive = source.with_file_name("Renamed Ω.gkm");
            let package = pack(source, &archive)?;
            let expected = index(&package)?;
            let first = publish(code, runtime, std::slice::from_ref(&package))?;
            let view = &first.active[0];
            assert_eq!(index(view)?, expected);
            assert_eq!(fs::read(view.root.join("Colors/color.txt"))?, b"red");
            assert!(!view.root.join("Data").try_exists()?);
            assert!(!view.root.join("index.cbor").try_exists()?);
            assert!(File::options().write(true).open(&archive).is_err());
            assert!(
                File::options()
                    .write(true)
                    .open(view.root.join("Colors/color.txt"))
                    .is_err()
            );
            drop(first);
            let next = publish(code, runtime, &[package])?;
            let color = next.active[0].root.join("Colors/color.txt");
            drop(next);
            fs::write(&color, b"foreign")?;
            assert!(publish(code, runtime, &[]).is_err());
            assert_eq!(fs::read(color)?, b"foreign");
            assert!(archive.exists());
            Ok(())
        })
    }

    #[test]
    fn pin_update_remove_and_keep_the_originals() -> io::Result<()> {
        fixture(|code, source, folder| {
            let first = publish(code, source, &[packages::verify(folder)?])?;
            let old_dll = first.runtime.clone();
            let target = first.mods.join(folder.file_name().unwrap());
            let color = target.join("Colors/color.txt");
            assert!(fs::write(&color, b"not allowed").is_err());
            assert!(fs::write(&old_dll, b"not allowed").is_err());
            assert!(!same_file::is_same_file(&old_dll, source)?);
            assert!(!same_file::is_same_file(
                &color,
                folder.join("Colors/color.txt")
            )?);
            drop(first);
            fs::write(source, b"inert v2")?;
            fs::write(folder.join("Colors/color.txt"), b"blue")?;
            let second = publish(code, source, &[packages::verify(folder)?])?;
            assert_eq!(fs::read(&second.runtime)?, b"inert v2");
            assert_eq!(fs::read(&color)?, b"blue");
            assert!(!old_dll.try_exists()?);
            drop(second);
            drop(publish(code, source, &[])?);
            assert!(!target.try_exists()?);
            assert_eq!(fs::read(folder.join("Colors/color.txt"))?, b"blue");
            Ok(())
        })
    }

    #[test]
    fn abandoned_copy_and_changed_occupants() -> io::Result<()> {
        fixture(|code, source, folder| {
            let stage =
                directory(code, &format!("runtime-{}", digest(source)?))?.join("GateKit.dll");
            let interrupted = packages::write_new(&stage, |f| {
                f.write_all(b"incomplete")?;
                Err(io::Error::other("Simulated transfer failure"))
            });
            assert!(interrupted.is_err() && !stage.try_exists()?);
            let projected = publish(code, source, &[packages::verify(folder)?])?;
            let foreign = projected
                .mods
                .join(folder.file_name().unwrap())
                .join("own.dat");
            drop(projected);
            fs::write(&foreign, b"keep")?;
            assert!(publish(code, source, &[]).is_err());
            assert_eq!(fs::read(&foreign)?, b"keep");
            fs::remove_file(&foreign)?;
            fs::write(&stage, b"unknown")?;
            assert!(publish(code, source, &[]).is_err());
            fs::write(source, b"inert v2")?;
            assert!(publish(code, source, &[]).is_err());
            assert!(
                !code
                    .join(format!("runtime-{}", digest(source)?))
                    .try_exists()?
            );
            assert_eq!(fs::read(stage)?, b"unknown");
            Ok(())
        })
    }

    #[test]
    fn no_borrowed_dll_or_unmanaged_mod() -> io::Result<()> {
        fixture(|code, source, folder| {
            let stage =
                directory(code, &format!("runtime-{}", digest(source)?))?.join("GateKit.dll");
            let other = source.with_file_name("Other.dll");
            fs::copy(source, &other)?;
            fs::hard_link(&other, &stage)?;
            let denied = publish(code, source, &[]).is_err();
            fs::remove_file(&stage)?;
            assert!(denied);
            let target = directory(code, "GateKitMods")?.join("Unmanaged");
            fs::rename(folder, &target)?;
            assert!(publish(code, source, &[]).is_err());
            assert_eq!(fs::read(target.join("Colors/color.txt"))?, b"red");
            Ok(())
        })
    }
}
