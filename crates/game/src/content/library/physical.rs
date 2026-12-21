//! A module queue alone cannot identify PAKs without metadata or their
//! position among packages. Persist stable content identities, never paths.
use super::*;
use gatekit_packages::storage::Physical;
use packages::{Catalog, Package};

fn import_digest(files: &Files) -> io::Result<String> {
    // A renamed standalone PAK has identical content. Loose paths and
    // multiple volumes are part of a bundle's identity.
    if files.len() == 1
        && let Some((name, sha)) = files.first_key_value()
        && name.to_ascii_lowercase().ends_with(".pak")
    {
        return Ok(sha.clone());
    }
    Ok(format!(
        "{:x}",
        Sha256::digest(gatekit_packages::cbor::encode(files)?)
    ))
}

fn identity(lib: &Library, b: &Bundle) -> io::Result<String> {
    if b.managed {
        import_digest(&lib.state.imports[&b.id])
    } else {
        digest(&b.path)
    }
}

fn verify(lib: &Library, b: &Bundle) -> io::Result<()> {
    if b.managed {
        let dir = bundle_path(&lib.home, &b.id)?;
        for (name, expected) in &lib.state.imports[&b.id] {
            let path = profile::resolve(&dir.join(name))?;
            if !path.starts_with(&dir) || digest(&path)? != *expected {
                return Err(fail("Modified import"));
            }
        }
    }
    Ok(())
}

fn fixed(lib: &Library) -> io::Result<Vec<String>> {
    // Unmanaged overrides cannot be toggled. They occupy the trailing
    // positions sorted by the same digest provider key as the input queue.
    let mut rows = lib
        .bundles
        .iter()
        .filter(|b| b.enabled && b.modules.is_empty() && (!b.managed || b.kind == "loader"))
        .map(|b| identity(lib, b))
        .collect::<io::Result<Vec<_>>>()?;
    rows.sort_by_cached_key(|sha| Sha256::digest(sha.as_bytes()));
    Ok(rows)
}

/// The logical index covers the payload. The native header also controls
/// mapping and priority, even for an override with no module declaration.
pub(crate) fn physical_package(package: &Package) -> io::Result<Physical> {
    use std::io::{Read, Seek};
    let path = package.source();
    let archive_sha256 = if path.metadata()?.is_dir() {
        None
    } else {
        let mut file = gatekit_session::packages::source::regular(path)?;
        let mut magic = [0; 4];
        file.read_exact(&mut magic)?;
        match &magic {
            b"LSPK" => {
                file.rewind()?;
                let mut hash = Sha256::new();
                io::copy(&mut file, &mut hash)?;
                Some(format!("{:x}", hash.finalize()))
            }
            b"PK\x03\x04" => None,
            _ => return Err(fail("Invalid package header")),
        }
    };
    Ok(Physical::Package {
        id: package.manifest.id.clone(),
        archive_sha256,
    })
}

/// Deployment already verified every managed input. A stopped-profile
/// comparison must independently check the actual files against selection.
pub(crate) fn physical_queue(
    root: &Path,
    active: &[Package],
    check_imports: bool,
) -> io::Result<Vec<Physical>> {
    let lib = Library::snapshot(root, &|_| Ok(()))?;
    let catalog = Catalog {
        packages: active.to_vec(),
        ..Default::default()
    };
    let mut by_key = BTreeMap::new();
    for b in lib.bundles.iter().filter(|b| b.enabled && !b.projected) {
        if check_imports {
            verify(&lib, b)?;
        }
        if b.modules.is_empty() && (!b.managed || b.kind == "loader") {
            continue;
        }
        let sha256 = identity(&lib, b)?;
        if b.modules.is_empty() && b.managed && b.kind != "loader" {
            by_key.insert(
                Identity::Import {
                    import: b.id.clone(),
                },
                Physical::Import { sha256 },
            );
        } else {
            for m in b.modules.iter().filter(|m| m.enabled && !builtin(&m.uuid)) {
                let uuid = m.uuid.clone();
                if by_key
                    .insert(
                        Identity::Module(uuid.clone()),
                        Physical::Module {
                            uuid,
                            sha256: sha256.clone(),
                        },
                    )
                    .is_some()
                {
                    return Err(fail("Ambiguous physical module provider"));
                }
            }
        }
    }
    for p in active {
        by_key.insert(
            Identity::Package {
                package: p.manifest.id.clone(),
            },
            physical_package(p)?,
        );
    }
    let mut result = lib
        .priorities(&catalog)
        .iter()
        .filter_map(|key| by_key.remove(key))
        .collect::<Vec<_>>();
    if !by_key.is_empty() {
        return Err(fail("Physical source missing from content order"));
    }
    result.extend(
        fixed(&lib)?
            .into_iter()
            .map(|sha256| Physical::External { sha256 }),
    );
    Ok(result)
}

pub(super) fn module_matches(lib: &Library, b: &Bundle, uuid: &str, saved: &[Physical]) -> bool {
    let Some(expected) = saved.iter().find_map(|item| match item {
        Physical::Module { uuid: id, sha256 } if id == uuid => Some(sha256),
        _ => None,
    }) else {
        return false;
    };
    identity(lib, b).is_ok_and(|actual| actual == *expected) && verify(lib, b).is_ok()
}

/// Restore only identified data imports. External overrides and loader
/// bundles remain under their owner's control. Never use a name from the save.
pub(super) fn restore(
    lib: &mut Library,
    saved: &[Physical],
    modules: &[String],
    packages: &[String],
    order: &mut [Identity],
    issues: &mut Vec<String>,
) -> io::Result<()> {
    let mut desired = Vec::new();
    let mut imports = BTreeSet::new();
    let mut external = Vec::new();
    let mut matching = BTreeMap::<_, Vec<_>>::new();
    let mut occurrences = BTreeMap::new();
    for source in saved {
        if let Physical::Import { sha256 } = source {
            *occurrences.entry(sha256).or_insert(0usize) += 1;
        }
    }
    for b in lib
        .bundles
        .iter()
        .filter(|b| b.modules.is_empty() && b.managed && b.kind != "loader")
    {
        matching.entry(identity(lib, b)?).or_default().push(b);
    }
    for row in saved {
        let key = match row {
            Physical::Package { id, .. } if packages.contains(id) => Identity::Package {
                package: id.clone(),
            },
            Physical::Module { uuid, .. } if modules.contains(uuid) => {
                Identity::Module(uuid.clone())
            }
            Physical::External { sha256 } => {
                external.push(sha256.clone());
                continue;
            }
            Physical::Import { sha256 } => {
                let Some([b]) = matching.get(sha256).map(Vec::as_slice) else {
                    issues.push(format!("Missing or ambiguous physical import {sha256}"));
                    continue;
                };
                if occurrences[sha256] != 1 || verify(lib, b).is_err() {
                    issues.push(format!("Repeated or modified physical import {sha256}"));
                    continue;
                }
                imports.insert(b.id.clone());
                Identity::Import {
                    import: b.id.clone(),
                }
            }
            _ => {
                issues.push("Unresolved physical package or module".into());
                continue;
            }
        };
        if order.contains(&key) {
            desired.push(key)
        } else {
            issues.push(format!("Unavailable queue entry {}", key.key()))
        }
    }
    if fixed(lib)? != external {
        issues.push("External PAKs or loader bundles differ. Review them manually.".into());
    }
    if !desired
        .iter()
        .filter_map(|id| {
            if let Identity::Package { package } = id {
                Some(package)
            } else {
                None
            }
        })
        .eq(packages)
        || !desired
            .iter()
            .filter_map(|id| {
                if let Identity::Module(uuid) = id {
                    Some(uuid)
                } else {
                    None
                }
            })
            .eq(modules)
    {
        issues.push("Physical order differs from package or module declarations".into());
    }
    lib.state.enabled.extend(imports.iter().cloned());
    if issues.is_empty() {
        for b in &lib.bundles {
            if b.managed && b.modules.is_empty() && b.kind != "loader" && !imports.contains(&b.id) {
                lib.state.enabled.remove(&b.id);
            }
        }
        // Leave inactive slots in place, replacing only participating entries.
        let active = desired.iter().collect::<BTreeSet<_>>();
        let mut keys = desired.iter();
        for key in order {
            if active.contains(key) {
                *key = keys.next().unwrap().clone()
            }
        }
    }
    Ok(())
}
