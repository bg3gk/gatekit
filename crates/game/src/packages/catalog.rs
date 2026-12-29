use super::*;
use std::fs;

pub(super) fn archive_directory(mods: &Path) -> io::Result<Option<PathBuf>> {
    let Some(root) = mods.parent().filter(|_| mods.ends_with("GateKitMods")) else {
        return Ok(None);
    };
    if !root.join("workspace.id").try_exists()? || !root.join("AC").try_exists()? {
        return Ok(None);
    }
    let root = crate::profile::resolve(root)?;
    if fs::read_dir(crate::profile::resolve(&root.join("AC"))?)?
        .next()
        .transpose()?
        .is_none()
    {
        return Ok(None);
    }
    Ok(Some(
        crate::appcontainer::Container::reopen(&root)?
            .player()
            .join("Mods"),
    ))
}

pub(crate) fn discovered(mods: &Path) -> io::Result<Vec<PathBuf>> {
    let Some(dir) = archive_directory(mods)? else {
        return Ok(Vec::new());
    };
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    let dir = crate::profile::resolve(&dir)?;
    let _pins = gatekit_session::hold_route(&dir)?;
    let mut files = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item
            .path()
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gkm"))
            && !item.file_type()?.is_dir()
        {
            files.push(item.path());
        }
    }
    files.sort();
    Ok(files)
}

use gatekit_session::packages::{SELECTION, Selection, claim, folders, projected, selection};

pub(super) fn matches(mods: &Path, id: &str) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for path in folders(mods)?.into_iter().chain(discovered(mods)?) {
        if claim(&path).is_ok_and(|manifest| manifest.id == id) {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// Explicit selection applies to this ID. Each launch pins its current contents.
pub fn set_enabled(mods: &Path, state: &Path, id: &str, enabled: bool) -> io::Result<()> {
    select(mods, state, std::iter::once(id), enabled)
}

/// An archive is selected by default, a loose folder is opt-in. Keep the
/// effective choice when an update switches between those representations.
pub(super) fn retain_default(state: &Path, id: &str, enabled: bool) -> io::Result<()> {
    let state = crate::profile::resolve(state)?;
    let _state = source::directory(&state)?;
    let _writer = transaction::lock(&state)?;
    let mut selected = selection(&state)?;
    if !selected.contains_key(id) {
        selected.insert(id.to_owned(), enabled);
        crate::profiles::write_json(&state.join(SELECTION), &selected)?;
    }
    Ok(())
}

/// Publish a multi-selection only after all incoming payloads have passed
/// validation. Selection is independent of temporary dependency failures.
pub fn select<'a>(
    mods: &Path,
    state: &Path,
    ids: impl IntoIterator<Item = &'a str>,
    enabled: bool,
) -> io::Result<()> {
    let state = crate::profile::resolve(state)?;
    let _state = source::directory(&state)?;
    let _writer = transaction::lock(&state)?;
    let selected = edited_selection(mods, &state, ids, enabled)?;
    crate::profiles::write_json(&state.join(SELECTION), &selected)
}

fn edited_selection<'a>(
    mods: &Path,
    state: &Path,
    ids: impl IntoIterator<Item = &'a str>,
    enabled: bool,
) -> io::Result<Selection> {
    let mut selected = selection(state)?;
    let mut pending = BTreeSet::new();
    for id in ids {
        validate::id(id)?;
        if enabled {
            pending.insert(id);
        } else {
            selected.insert(id.to_owned(), false);
        }
    }
    if !pending.is_empty() {
        let mods = crate::profile::resolve(mods)?;
        let _mods = source::directory(&mods)?;
        let mut claims = BTreeMap::new();
        for path in folders(&mods)?.into_iter().chain(discovered(&mods)?) {
            let Ok(m) = claim(&path) else {
                continue;
            };
            if !pending.contains(m.id.as_str()) {
                continue;
            }
            if claims.insert(m.id.clone(), path).is_some() {
                return Err(invalid(format!("Duplicate package ID: {}", m.id)));
            }
        }
        for id in pending {
            let path = claims
                .remove(id)
                .ok_or_else(|| invalid(format!("Package not installed: {id}")))?;
            let package = Source::open(&path)?.verify()?;
            if package.manifest.id != id {
                return Err(invalid("Package ID changed during selection"));
            }
            selected.insert(id.to_owned(), true);
        }
    }
    if serde_json::to_vec_pretty(&selected)?.len() > 4 << 20 {
        return Err(invalid("Package selection is too large"));
    }
    Ok(selected)
}

/// Resolve against the selected profile's images, including an unknown build.
pub fn profile_catalog(root: &Path) -> io::Result<Catalog> {
    catalog(
        &root.join("GateKitMods"),
        &root.join("GateKit/Player"),
        crate::installation::profile_build(root)?,
    )
}

/// Resolve the selected graph without recovering a pending writer's transaction.
pub fn catalog(mods: &Path, state: &Path, build: impl Into<Option<u32>>) -> io::Result<Catalog> {
    let selected = if state.try_exists()? {
        selection(&crate::profile::resolve(state)?)?
    } else {
        Selection::new()
    };
    projected(
        mods,
        build.into(),
        selected,
        &crate::content::package_priority(state)?,
        None,
        discovered(mods)?,
    )
}

/// Apply the whole selection in memory, including conflicts between
/// requested packages. A first preview need not create the state folder.
pub fn preview_enable(
    mods: &Path,
    state: &Path,
    build: impl Into<Option<u32>>,
    targets: &[&Package],
) -> io::Result<Catalog> {
    let state = if state.try_exists()? {
        crate::profile::resolve(state)?
    } else {
        std::path::absolute(state)?
    };
    let _state = state
        .try_exists()?
        .then(|| source::directory(&state))
        .transpose()?;
    let ids = targets.iter().map(|p| p.manifest.id.as_str());
    let selected = edited_selection(mods, &state, ids, true)?;
    let preview = projected(
        mods,
        build.into(),
        selected,
        &crate::content::package_priority(&state)?,
        None,
        discovered(mods)?,
    )?;
    let mut expected = targets
        .iter()
        .map(|p| (&p.manifest.id, &p.sha256))
        .collect::<BTreeMap<_, _>>();
    for p in preview
        .packages
        .iter()
        .chain(preview.disabled.iter().filter_map(|d| d.package.as_ref()))
    {
        if let Some(sha) = expected.remove(&p.manifest.id)
            && sha != &p.sha256
        {
            return Err(invalid("Installed package changed since review"));
        }
    }
    if !expected.is_empty() {
        return Err(invalid("Installed package disappeared during review"));
    }
    Ok(preview)
}

/// Evaluate a verified ZIP or folder as if enabled. A disabled provider
/// can restore a selected consumer, so rebuild the entire launch graph.
pub fn preview(
    mods: &Path,
    state: &Path,
    build: impl Into<Option<u32>>,
    old: Option<&Package>,
    next: &Package,
) -> io::Result<Catalog> {
    let mut selected = if state.try_exists()? {
        selection(&crate::profile::resolve(state)?)?
    } else {
        Selection::new()
    };
    selected.insert(next.manifest.id.clone(), true);
    let target = if next.root.is_file() {
        archive_directory(mods)?.map(|dir| dir.join(format!("{}.gkm", next.recommended_name)))
    } else {
        None
    };
    projected(
        mods,
        build.into(),
        selected,
        &crate::content::package_priority(state)?,
        Some((old, next, target.as_deref())),
        discovered(mods)?,
    )
}

/// Resolve the proposed package in the same graph used at launch. The
/// installed files and selection stay untouched if any active mod breaks.
pub fn check_update(
    current: &Catalog,
    state: &Path,
    old: &Package,
    next: &Package,
) -> io::Result<()> {
    let id = &old.manifest.id;
    if next.manifest.id != *id {
        return Err(invalid("Package update changed identity"));
    }
    let selected = selection(&crate::profile::resolve(state)?)?;
    if !selected
        .get(id)
        .copied()
        .unwrap_or_else(|| old.root.is_file())
    {
        return Ok(());
    }
    let mods = if old.root.is_file() {
        state
            .parent()
            .and_then(Path::parent)
            .filter(|_| state.ends_with("GateKit/Player"))
            .ok_or_else(|| invalid("Missing library owner"))?
            .join("GateKitMods")
    } else {
        old.root
            .parent()
            .ok_or_else(|| invalid("Missing library parent"))?
            .to_owned()
    };
    let preview = preview(&mods, state, current.build, Some(old), next)?;
    let problems = current.selection_problems(&preview, &[next]);
    if !problems.is_empty() {
        return Err(invalid(format!(
            "Package update would disable mods. {}",
            problems.join(". ")
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        packages::tests::{Fixture, data},
        player::BUILD,
    };

    #[test]
    fn update_resolves_the_proposed_graph_before_replacing_active_packages() -> io::Result<()> {
        let fixture = Fixture::new()?;
        let mods = fixture.0.join("GateKitMods");
        let state = fixture.0.join("state");
        fs::create_dir(&mods)?;
        fs::create_dir(&state)?;
        for (folder, id, extra) in [
            ("Core", "demo/core", ""),
            ("Addon", "demo/addon", "[dependencies]\n'demo/core'='^1'"),
            (
                "Extension",
                "demo/extension",
                "[dependencies]\n'demo/addon'='^1'",
            ),
        ] {
            data(&mods.join(folder), id, extra)?;
            set_enabled(&mods, &state, id, true)?;
        }
        let current = catalog(&mods, &state, BUILD)?;
        let old = &current.packages[0];
        assert_eq!(old.manifest.id, "demo/core");
        let before = fs::read(state.join(SELECTION))?;
        let candidate = |name: &str, version: &str, extra: &str| -> io::Result<Package> {
            let path = fixture.0.join(name);
            data(&path, "demo/core", extra)?;
            let manifest = path.join("manifest.toml");
            fs::write(
                &manifest,
                fs::read_to_string(&manifest)?.replace("1.2.0", version),
            )?;
            verify(&path)
        };
        for (name, version, extra, reason) in [
            (
                "Circular",
                "1.3.0",
                "[dependencies]\n'demo/extension'='^1'",
                "Dependency cycle",
            ),
            (
                "Conflict",
                "1.3.0",
                "conflicts=['demo/extension']",
                "Conflicts with",
            ),
            ("Breaking", "2.0.0", "", "Requires demo/core"),
            (
                "Missing",
                "1.3.0",
                "[dependencies]\n'demo/missing'='^1'",
                "Missing or disabled dependency",
            ),
        ] {
            let next = candidate(name, version, extra)?;
            let error = check_update(&current, &state, old, &next).unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
        }
        let compatible = candidate("Compatible", "1.3.0", "load_after=['demo/extension']")?;
        check_update(&current, &state, old, &compatible)?;
        assert_eq!(before, fs::read(state.join(SELECTION))?);
        assert_eq!(verify(&old.root)?.sha256, old.sha256);
        assert_eq!(catalog(&mods, &state, BUILD)?.packages.len(), 3);
        Ok(())
    }
}
