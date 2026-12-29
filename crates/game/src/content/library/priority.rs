//! One persisted sequence. Initialization, resource lookup and the active
//! module list are projections, never separately writable rankings.
use super::*;
use packages::{Catalog, Package};

#[cfg(any(test, feature = "portraits"))]
pub(crate) fn portrait_inputs(
    root: &Path,
    packages: &[Package],
) -> io::Result<Vec<crate::resources::stats::Input>> {
    let lib = Library::snapshot(root, &|_| Ok(()))?;
    if lib.observed.as_ref().is_some_and(|o| o != &lib.order)
        || lib.issues.iter().any(|s| !s.starts_with("Missing module:"))
    {
        return Err(fail("Unconfirmed BG3 module order. Check modsettings.lsx."));
    }
    let mut pins = Vec::new();
    let native = native_packages::Providers::selected(packages, &mut pins)?;
    let mut mounted = BTreeMap::new();
    for m in lib
        .bundles
        .iter()
        .filter(|b| !b.managed || b.enabled)
        .flat_map(|b| &b.modules)
        .filter(|m| m.enabled || !native.is_empty())
    {
        if mounted.insert(m.uuid.clone(), m.clone()).is_some() {
            return Err(fail(&format!("Duplicate module: {}", m.uuid)));
        }
    }
    // As at launch, a selected native GKM competes with every declaration
    // in mounted PAKs. Asset priority still follows the physical queue.
    if !native.is_empty() {
        native.combine(&lib.home, &lib.state, &lib.order, packages, &mut mounted)?;
    }
    ranked_inputs(&lib, packages)
}

pub(crate) fn stats_inputs(
    root: &Path,
    packages: &[Package],
) -> io::Result<Vec<crate::resources::stats::Input>> {
    let lib = Library::snapshot(root, &|_| Ok(()))?;
    ranked_inputs(&lib, packages)
}

fn ranked_inputs(
    lib: &Library,
    packages: &[Package],
) -> io::Result<Vec<crate::resources::stats::Input>> {
    use crate::resources::stats::Input;
    let catalog = Catalog {
        packages: packages.to_vec(),
        ..Default::default()
    };
    let ranks = lib
        .priorities(&catalog)
        .into_iter()
        .enumerate()
        .map(|(i, k)| (k, i))
        .collect::<BTreeMap<_, _>>();
    let mut rows = Vec::new();
    for bundle in lib.bundles.iter().filter(|b| b.enabled && !b.projected) {
        let modules = bundle
            .modules
            .iter()
            .filter(|m| m.enabled)
            .collect::<Vec<_>>();
        if modules.is_empty() && !bundle.modules.is_empty() {
            continue;
        }
        let identity = modules
            .iter()
            .map(|m| Identity::Module(m.uuid.clone()))
            .min_by_key(|m| ranks.get(m).copied().unwrap_or(usize::MAX))
            .unwrap_or_else(|| Identity::Import {
                import: bundle.id.clone(),
            });
        let rank = ranks.get(&identity).copied().unwrap_or(usize::MAX);
        let mut paths = Vec::new();
        if bundle.managed {
            let folder = bundle_path(&lib.home, &bundle.id)?;
            for file in &bundle.files {
                if file.to_ascii_lowercase().ends_with(".pak") {
                    paths.push(folder.join(file));
                }
            }
            if bundle
                .files
                .iter()
                .any(|f| f.to_ascii_lowercase().starts_with("data/"))
            {
                paths.push(folder);
            }
        } else if extension(&bundle.path, "pak") {
            paths.push(bundle.path.clone());
        }
        if paths.is_empty() {
            continue;
        }
        let provider = match identity {
            Identity::Module(uuid) => format!("bg3/module-{uuid}"),
            _ => {
                let mut hash = Sha256::new();
                if let Some(files) = lib.state.imports.get(&bundle.id) {
                    for digest in files.values() {
                        hash.update(digest.as_bytes());
                    }
                } else {
                    hash.update(digest(&bundle.path)?.as_bytes());
                }
                format!("bg3/content-{:x}", hash.finalize())
            }
        };
        for path in paths {
            rows.push((
                rank,
                Input {
                    provider: provider.clone(),
                    path,
                    variant: bundle.kind.to_owned(),
                },
            ));
        }
    }
    for package in packages {
        let provider = package.manifest.id.clone();
        let rank = ranks[&Identity::Package {
            package: provider.clone(),
        }];
        rows.push((
            rank,
            Input {
                provider,
                path: package.source().to_owned(),
                variant: String::new(),
            },
        ));
    }
    rows.sort_by(|(a, x), (b, y)| a.cmp(b).then(x.provider.cmp(&y.provider)));
    Ok(rows.into_iter().map(|(_, input)| input).collect())
}

impl Library {
    pub(super) fn rank(&mut self, priority: Vec<Identity>) {
        let active = self.order.iter().collect::<BTreeSet<_>>();
        for id in &priority {
            if let Identity::Module(uuid) = id
                && !active.contains(uuid)
            {
                self.state.disabled.insert(uuid.clone());
            }
        }
        self.state.order = priority;
    }
    pub(super) fn priorities(&self, packages: &Catalog) -> Vec<Identity> {
        let mut available = BTreeSet::new();
        for b in &self.bundles {
            if b.managed && b.modules.is_empty() && b.kind != "loader" {
                available.insert(Identity::Import {
                    import: b.id.clone(),
                });
            }
            for m in &b.modules {
                if !builtin(&m.uuid) {
                    available.insert(Identity::Module(m.uuid.clone()));
                }
            }
        }
        for p in packages
            .packages
            .iter()
            .chain(packages.disabled.iter().filter_map(|d| d.package.as_ref()))
        {
            available.insert(Identity::Package {
                package: p.manifest.id.clone(),
            });
        }
        queue(&self.state, &self.order, &packages.packages, available)
    }
}

pub(super) fn queue(
    state: &Selection,
    ordinary: &[String],
    packages: &[Package],
    mut available: BTreeSet<Identity>,
) -> Vec<Identity> {
    let mut result = Vec::with_capacity(available.len());
    for id in state
        .order
        .iter()
        .cloned()
        .chain(ordinary.iter().cloned().map(Identity::Module))
    {
        if available.remove(&id) {
            result.push(id);
        }
    }
    result.extend(available);
    // The catalog has already applied hard dependencies and compatible
    // hints. Keep native and disabled positions while filling active
    // package slots in that exact order.
    let active = packages
        .iter()
        .map(|p| &p.manifest.id)
        .collect::<BTreeSet<_>>();
    let mut ranked = packages.iter();
    for item in &mut result {
        if let Identity::Package { package } = item
            && active.contains(package)
        {
            package.clone_from(
                &ranked
                    .next()
                    .expect("one slot per active package")
                    .manifest
                    .id,
            );
        }
    }
    result
}

fn arrange(
    current: Vec<Identity>,
    ids: &[String],
    expected: &[String],
) -> io::Result<Vec<Identity>> {
    if !current
        .iter()
        .map(Identity::key)
        .eq(expected.iter().cloned())
    {
        return Err(fail("Content order changed. Refresh and retry the move."));
    }
    let mut entries = current
        .into_iter()
        .map(|id| (id.key(), id))
        .collect::<BTreeMap<_, _>>();
    if entries.len() != ids.len() {
        return Err(fail(
            "Supply the complete content order including disabled mods",
        ));
    }
    ids.iter()
        .map(|key| {
            entries
                .remove(key)
                .ok_or_else(|| fail(&format!("Unknown or repeated content identity: {key}")))
        })
        .collect()
}

pub fn content_order(root: &Path, ids: &[String], expected: &[String]) -> io::Result<Value> {
    let a = Access::lock(root)?;
    let mut lib = Library::read(&a)?;
    let cat = packages::profile_catalog(&a.root)?;
    // A newly ranked inactive module stays inactive even when its bundle
    // includes another module that is already enabled.
    lib.rank(arrange(lib.priorities(&cat), ids, expected)?);
    lib.save()?;
    Ok(json!({"priorities":ids, "order": lib.state.active_modules()}))
}

pub fn content_list(
    root: &Path,
    cat: &Catalog,
    locale: &str,
    runtime_enabled: bool,
    step: Step<'_>,
) -> io::Result<Value> {
    let lib = Library::snapshot(root, step)?;
    let mut result = lib.json();
    let priorities = lib
        .priorities(cat)
        .iter()
        .map(Identity::key)
        .collect::<Vec<_>>();
    result["priorities"] = json!(priorities);
    result["runtime_enabled"] = json!(runtime_enabled);
    super::preview::inspect(&mut result, &lib, cat, &priorities, locale, step)?;
    Ok(result)
}

pub(crate) fn forget_package(root: &Path, id: &str) -> io::Result<()> {
    let home = root.join(HOME);
    let mut state = Selection::read(&home)?;
    let count = state.order.len();
    state
        .order
        .retain(|key| !matches!(key, Identity::Package{package} if package==id));
    if count != state.order.len() {
        state.save(&home)?;
    }
    Ok(())
}

pub(crate) fn package_priority(state: &Path) -> io::Result<Vec<String>> {
    if !state.ends_with("GateKit/Player") {
        return Ok(Vec::new());
    }
    let home = state.with_file_name("BG3Mods");
    Ok(Selection::snapshot(&home)?
        .order
        .into_iter()
        .filter_map(|id| match id {
            Identity::Package { package } => Some(package),
            _ => None,
        })
        .collect())
}

pub(crate) struct RestoredContent {
    pub modules: Vec<String>,
    library: Library,
}

impl RestoredContent {
    pub fn same_selection(&self, other: &Self) -> bool {
        self.library.state == other.library.state
    }

    pub fn document(&self) -> io::Result<String> {
        Ok(serde_json::to_string_pretty(&self.library.state)?)
    }

    pub fn inputs(
        &mut self,
        packages: &[Package],
    ) -> io::Result<Vec<crate::resources::stats::Input>> {
        // Snapshot flags describe the old selection. Resolve decisions against
        // the proposed module and import order before publishing any files.
        let lib = &mut self.library;
        lib.order = lib.state.active_modules();
        let selected = lib.order.iter().collect::<BTreeSet<_>>();
        for bundle in &mut lib.bundles {
            let enabled = !bundle.managed || lib.state.enabled.contains(&bundle.id);
            for module in &mut bundle.modules {
                module.enabled = enabled && selected.contains(&module.uuid);
            }
            bundle.enabled =
                enabled && (bundle.modules.is_empty() || bundle.modules.iter().any(|m| m.enabled));
        }
        ranked_inputs(lib, packages)
    }
}

/// Plan against a stopped profile. Keep unrelated imports and disabled
/// positions intact and reorder only the participants observed in the save.
pub(crate) fn restore_content(
    root: &Path,
    catalog: &Catalog,
    saved: Option<&[crate::mods::SavedModule<'_>]>,
    physical: Option<&[gatekit_packages::storage::Physical]>,
    packages: &[String],
    issues: &mut Vec<String>,
) -> io::Result<RestoredContent> {
    let mut lib = Library::snapshot(root, &|_| Ok(()))?;
    if lib.home.join(PENDING).try_exists()? {
        return Err(fail("Pending import requires recovery before restoration"));
    }
    let mut order = lib.priorities(catalog);
    let mut modules = Vec::new();
    let mut packaged = BTreeMap::<String, Vec<_>>::new();
    for package in catalog
        .packages
        .iter()
        .chain(catalog.disabled.iter().filter_map(|d| d.package.as_ref()))
        .filter(|p| packages.contains(&p.manifest.id))
    {
        for module in native_packages::modules(package)? {
            packaged
                .entry(module.uuid)
                .or_default()
                .push(module.version64);
        }
    }
    for row in saved.into_iter().flatten() {
        if builtin(&row.uuid) {
            continue;
        }
        if let Some(versions) = packaged.get(&row.uuid) {
            if versions.len() != 1 {
                issues.push(format!(
                    "Ambiguous package providers for module {}",
                    row.uuid
                ));
            } else if versions[0] != row.version64 {
                issues.push(format!(
                    "Packaged module {} has a different version",
                    row.uuid
                ));
            }
            continue;
        }
        let mut matches = lib
            .bundles
            .iter()
            .flat_map(|b| b.modules.iter().map(move |m| (b, m)))
            .filter(|(_, m)| m.uuid == row.uuid);
        let Some((bundle, module)) = matches.next() else {
            issues.push(format!("Missing module {}", row.uuid));
            continue;
        };
        if matches.next().is_some() || bundle.projected {
            issues.push(format!("Ambiguous or generated module {}", row.uuid));
            continue;
        }
        if module.version64 != row.version64 {
            issues.push(format!("Module {} has a different version", row.uuid));
            continue;
        }
        if physical.is_some_and(|queue| !physical::module_matches(&lib, bundle, &row.uuid, queue)) {
            issues.push(format!("Different physical source for module {}", row.uuid));
            continue;
        }
        if bundle.modules.iter().any(|m| {
            lib.bundles
                .iter()
                .any(|b| b.id != bundle.id && b.modules.iter().any(|other| m.uuid == other.uuid))
        }) {
            issues.push(format!("Conflicting bundle for module {}", row.uuid));
            continue;
        }
        if bundle.managed {
            lib.state.enabled.insert(bundle.id.clone());
        }
        modules.push(row.uuid.clone());
    }
    let mut ranked = modules.iter().cloned().map(Identity::Module);
    let desired = packages
        .iter()
        .filter_map(|id| {
            let key = Identity::Package {
                package: id.clone(),
            };
            order.contains(&key).then_some(key)
        })
        .collect::<Vec<_>>();
    let mut package_order = desired.iter();
    for key in &mut order {
        match key {
            Identity::Module(id) if modules.contains(id) => *key = ranked.next().unwrap(),
            Identity::Package { package } if packages.contains(package) => {
                *key = package_order.next().unwrap().clone()
            }
            _ => {}
        }
    }
    if let Some(queue) = physical {
        physical::restore(&mut lib, queue, &modules, packages, &mut order, issues)?;
    } else {
        issues.push("No physical source order was captured. Kept current overrides.".into());
    }
    lib.rank(order);
    for uuid in &modules {
        lib.state.choose(uuid, true);
    }
    if saved.is_some() && issues.is_empty() {
        for uuid in &lib.order {
            if !modules.contains(uuid) {
                lib.state.choose(uuid, false);
            }
        }
        for bundle in &lib.bundles {
            if bundle.managed
                && bundle.modules.iter().any(|m| !builtin(&m.uuid))
                && !bundle.modules.iter().any(|m| modules.contains(&m.uuid))
            {
                lib.state.enabled.remove(&bundle.id);
            }
        }
    }
    Ok(RestoredContent {
        modules,
        library: lib,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patches_keep_their_owner_ahead_of_them_across_native_and_disabled_slots() {
        let package = |id: &str| {
            let mut manifest =
                crate::packages::verify(&crate::project::author::samples::examples().join("data"))
                    .unwrap()
                    .manifest;
            manifest.id = id.into();
            Package {
                manifest,
                root: PathBuf::new(),
                archive: None,
                sha256: String::new(),
                recommended_name: String::new(),
                warnings: vec![],
            }
        };
        let slot = |id: &str| Identity::Package { package: id.into() };
        let native = Identity::Module("e064a7aa-de19-4c89-8857-9dc98bb109b4".into());
        let state = Selection {
            order: vec![
                slot("a/patch"),
                native.clone(),
                slot("d/off"),
                slot("z/owner"),
            ],
            ..Default::default()
        };
        let active = [package("z/owner"), package("a/patch")];
        let available = state.order.iter().cloned().collect();
        assert_eq!(
            queue(&state, &[], &active, available),
            [slot("z/owner"), native, slot("d/off"), slot("a/patch")]
        );
        assert_eq!(
            queue(
                &Selection::default(),
                &[],
                &active,
                BTreeSet::from([slot("z/owner"), slot("a/patch")])
            ),
            [slot("z/owner"), slot("a/patch")]
        );
    }
    #[test]
    fn exact_permutation_or_no_change() {
        let current = vec![
            Identity::Package {
                package: "a/b".into(),
            },
            Identity::Import {
                import: "a,b.pak".into(),
            },
        ];
        let expected = current.iter().map(Identity::key).collect::<Vec<_>>();
        let mut swapped = expected.clone();
        swapped.reverse();
        assert!(arrange(current.clone(), &swapped, &swapped).is_err());
        assert!(
            arrange(
                current.clone(),
                &[expected[0].clone(), expected[0].clone()],
                &expected
            )
            .is_err()
        );
        assert!(arrange(current.clone(), &swapped[..1], &expected).is_err());
        assert_eq!(
            arrange(current.clone(), &swapped, &expected).unwrap(),
            current.into_iter().rev().collect::<Vec<_>>()
        );
    }
}
