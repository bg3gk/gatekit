//! One persisted sequence. Initialization, resource lookup and the active
//! module list are projections, never separately writable rankings.
use super::*;
use packages::{Catalog, Package};

fn positional(p: &Package) -> bool {
    let m = &p.manifest;
    m.entry.is_some() || !m.resources.is_empty() || m.deploy.keys().any(|k| !k.starts_with("bin/"))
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
            if positional(p) {
                available.insert(Identity::Package {
                    package: p.manifest.id.clone(),
                });
            }
        }
        let mut result = Vec::with_capacity(available.len());
        for id in self
            .state
            .order
            .iter()
            .cloned()
            .chain(self.order.iter().cloned().map(Identity::Module))
        {
            if available.remove(&id) {
                result.push(id);
            }
        }
        result.extend(available);
        result
    }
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
    let cat = packages::catalog(
        &a.root.join("GateKitMods"),
        &a.root.join("GateKit/Player"),
        crate::player::BUILD,
    )?;
    // A newly ranked inactive module stays inactive even when its bundle
    // includes another module that is already enabled.
    lib.rank(arrange(lib.priorities(&cat), ids, expected)?);
    lib.save()?;
    Ok(json!({"priorities":ids, "order": lib.state.active_modules()}))
}

pub fn content_list(root: &Path, cat: &Catalog, locale: &str, step: Step<'_>) -> io::Result<Value> {
    let lib = Library::snapshot(root, step)?;
    let mut result = lib.json();
    let priorities = lib
        .priorities(cat)
        .iter()
        .map(Identity::key)
        .collect::<Vec<_>>();
    result["priorities"] = json!(priorities);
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

pub(crate) use gatekit_packages::content_packages;

#[cfg(test)]
mod tests {
    use super::*;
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
