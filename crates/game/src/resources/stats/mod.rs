//! Read immutable inputs in the same order used for module activation.
use super::*;
use crate::content::Archive;
use gatekit_packages::stats::{Catalog, OWNER};
pub use gatekit_packages::stats::{LIST, Plan, Projection, SPELL, key, list_schema, schema};
use std::{collections::BTreeSet, fs, io::Read, path::PathBuf};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug)]
pub struct Input {
    pub provider: String,
    pub path: PathBuf,
    pub variant: String,
}

pub fn stock(data: &Path) -> io::Result<Vec<Input>> {
    let mut paths = Vec::new();
    for name in ["Shared.pak", "Gustav.pak", "GustavX.pak"] {
        let path = data.join(name);
        if path.try_exists()? {
            paths.push(path)
        }
    }
    let mut patches = Vec::new();
    for child in fs::read_dir(data)? {
        let child = child?;
        let name = child.file_name();
        let Some(name) = name.to_str() else { continue };
        if gatekit_session::media::patch(name) {
            let order = name
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|n| n.parse::<u64>().ok())
                .collect::<Vec<_>>();
            patches.push((order, child.path()));
        }
    }
    patches.sort();
    paths.extend(patches.into_iter().map(|(_, path)| path));
    Ok(paths
        .into_iter()
        .map(|path| Input {
            provider: OWNER.into(),
            path,
            variant: String::new(),
        })
        .collect())
}

fn stats(path: &str) -> bool {
    if let Some((root, tail)) = path.split_once('/')
        && root.eq_ignore_ascii_case("Public")
        && tail
            .split_once('/')
            .is_some_and(|(_, rel)| rel.eq_ignore_ascii_case("Lists/SpellLists.lsx"))
    {
        return true;
    }
    let mut parts = path.split('/');
    matches!((parts.next(),parts.next(),parts.next(),parts.next(),parts.next(),parts.next(),parts.next()),
        (Some(root),Some(_),Some(stats),Some(generated),Some(data),Some(file),None)
        if root.eq_ignore_ascii_case("Public") && stats.eq_ignore_ascii_case("Stats")
        && generated.eq_ignore_ascii_case("Generated") && data.eq_ignore_ascii_case("Data") && file.to_ascii_lowercase().ends_with(".txt"))
}

fn add(catalog: &mut Catalog, input: &Input, name: &str, bytes: Vec<u8>) -> io::Result<()> {
    if name.to_ascii_lowercase().ends_with(".lsx") {
        let text = String::from_utf8(bytes).map_err(io::Error::other)?;
        let records =
            crate::content::stats::spell_lists(&text).map_err(|e| fail(&format!("{name}: {e}")))?;
        catalog.add_lists(&input.provider, name, text, records)
    } else {
        catalog.add(&input.provider, name, bytes)
    }
}

fn scan_archive(
    catalog: &mut Catalog,
    input: &Input,
    path: &Path,
    remaining: &mut usize,
) -> io::Result<()> {
    let mut archive = Archive::open(path)?;
    let mut seen = BTreeSet::new();
    for name in archive
        .names()
        .filter(|name| stats(name))
        .map(str::to_owned)
        .collect::<Vec<_>>()
    {
        if !seen.insert(name.to_uppercase()) {
            return Err(fail("Duplicate native Stats path"));
        }
        let bytes = archive.read_bounded(&name, (*remaining).min(16 << 20))?;
        *remaining -= bytes.len();
        add(catalog, input, &name, bytes)?;
    }
    Ok(())
}

fn scan_folder(catalog: &mut Catalog, input: &Input, remaining: &mut usize) -> io::Result<()> {
    let folder = &input.path;
    if folder.join("content.pak").try_exists()? {
        scan_archive(catalog, input, &folder.join("content.pak"), remaining)?;
    }
    loose_files(folder, |path, name| {
        let mut file = gatekit_session::packages::source::regular(path)?;
        let length = file.metadata()?.len();
        if length > (*remaining).min(16 << 20) as u64 {
            return Err(fail("Stats input budget exceeded"));
        }
        let mut bytes = Vec::with_capacity(length as usize);
        file.read_to_end(&mut bytes)?;
        *remaining -= bytes.len();
        add(catalog, input, name, bytes)
    })
}

fn loose_files(
    folder: &Path,
    mut visit: impl FnMut(&Path, &str) -> io::Result<()>,
) -> io::Result<()> {
    for root in [folder.to_owned(), folder.join("Data")] {
        let public = root.join("Public");
        if !public.try_exists()? {
            continue;
        }
        let _pin = gatekit_session::hold_route(&public)?;
        for module in fs::read_dir(public)? {
            let module = module?;
            if !crate::checked(&module.path())?.is_dir() {
                continue;
            }
            for subdir in ["Stats/Generated/Data", "Lists"] {
                let dir = module.path().join(subdir);
                if !dir.try_exists()? {
                    continue;
                }
                let _route = gatekit_session::hold_route(&dir)?;
                for file in fs::read_dir(dir)? {
                    let path = file?.path();
                    let name = path
                        .strip_prefix(&root)
                        .map_err(io::Error::other)?
                        .to_str()
                        .ok_or_else(|| fail("Invalid Stats path"))?
                        .replace('\\', "/");
                    if !stats(&name) {
                        continue;
                    }
                    visit(&path, &name)?;
                }
            }
        }
    }
    Ok(())
}

/// Physical inventory always sees every selected source. A profile needs
/// the stock Stats graph only when a provider, decision or guest uses it.
pub(super) fn needed<'a>(
    inputs: &[Input],
    indexes: &[Index],
    choices: &[Decision],
    mut generators: impl Iterator<Item = &'a gatekit_packages::Generator>,
) -> io::Result<bool> {
    let native = |schema: &str| matches!(schema, SPELL | LIST);
    if generators.any(|g| g.reads.iter().chain(&g.writes).any(|k| native(&k.schema)))
        || choices.iter().any(|c| native(&c.record.schema))
        || indexes.iter().any(|i| {
            i.requires.keys().any(|k| native(k))
                || i.operations.iter().any(|op| native(&op.record.schema))
                || i.files.iter().any(|f| f.path.as_deref().is_some_and(stats))
        })
    {
        return Ok(true);
    }
    for input in inputs {
        if indexes
            .iter()
            .any(|i| i.package == input.provider && !i.files.iter().any(|f| f.role == "pak"))
        {
            continue;
        }
        let path = if crate::checked(&input.path)?.is_dir() {
            let mut found = false;
            loose_files(&input.path, |_, _| {
                found = true;
                Ok(())
            })?;
            if found {
                return Ok(true);
            }
            let path = input.path.join("content.pak");
            if !path.try_exists()? {
                continue;
            }
            path
        } else {
            input.path.clone()
        };
        if Archive::open(&path)?.names().any(stats) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn scan(inputs: &[Input], indexes: &[Index], choices: &[Decision]) -> io::Result<Plan> {
    let (indexes, projection) = compile(inputs, indexes)?;
    projection.finish(indexes, choices)
}

pub(super) fn compile(inputs: &[Input], indexes: &[Index]) -> io::Result<(Vec<Index>, Projection)> {
    let mut catalog = Catalog::default();
    let mut order = vec![Index {
        package: OWNER.into(),
        ..Default::default()
    }];
    let mut seen = BTreeSet::from([OWNER.to_owned()]);
    let mut remaining = 256usize << 20;
    for input in inputs {
        let id = &input.provider;
        if seen.insert(id.clone()) {
            order.push(
                indexes
                    .iter()
                    .find(|i| i.package == *id)
                    .cloned()
                    .unwrap_or_else(|| Index {
                        package: id.clone(),
                        variant: input.variant.clone(),
                        ..Default::default()
                    }),
            );
        } else if order.last().unwrap().package != *id {
            return Err(fail("Noncontiguous Stats provider"));
        }
        let is_dir = crate::checked(&input.path)?.is_dir();
        if is_dir {
            scan_folder(&mut catalog, input, &mut remaining)?;
        } else if !indexes.iter().any(|i| {
            i.package == *id && !i.files.iter().any(|f| f.role == "pak" || f.path.is_some())
        }) {
            scan_archive(&mut catalog, input, &input.path, &mut remaining)?;
        }
    }
    for index in indexes {
        if index.package == OWNER {
            return Err(fail("Reserved stock resource provider"));
        }
        if seen.insert(index.package.clone()) {
            order.push(index.clone())
        }
    }
    catalog.compile(order)
}
