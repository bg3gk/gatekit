//! Resolve BG3 module providers at the owner's existing queue position.
//! A mounted archive exposes all sibling modules, even disabled ones.
use super::*;

pub(super) fn modules(package: &packages::Package) -> io::Result<Vec<Module>> {
    if !package.source().is_file() {
        return Ok(Vec::new());
    }
    modules::projected(package.source()).map_err(|e| fail(&format!("{}: {e}", package.manifest.id)))
}

#[derive(Default)]
pub(super) struct Providers(BTreeMap<String, Vec<Module>>);

impl Providers {
    pub(super) fn selected(
        packages: &[packages::Package],
        pins: &mut Vec<fs::File>,
    ) -> io::Result<Self> {
        let mut result = Self::default();
        for p in packages {
            if p.source().is_file() {
                pins.push(gatekit_session::packages::source::regular(p.source())?);
                result.add(p)?;
            }
        }
        Ok(result)
    }

    fn add(&mut self, p: &packages::Package) -> io::Result<()> {
        let group = modules(p)?;
        if !group.is_empty() {
            self.0.insert(p.manifest.id.clone(), group);
        }
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Expand each selected package at its resolved content position.
    pub(super) fn combine(
        &self,
        home: &Path,
        state: &Selection,
        ordinary: &[String],
        packages: &[packages::Package],
        mounted: &mut BTreeMap<String, Module>,
    ) -> io::Result<(Vec<String>, BTreeSet<String>)> {
        let mut disabled = state.disabled.clone();
        let mut owners = BTreeMap::new();
        for (id, group) in &self.0 {
            for m in group {
                let uuid = &m.uuid;
                if builtin(uuid) {
                    return Err(fail(&format!("{id} declares a built-in BG3 module {uuid}")));
                }
                if let Some(previous) = mounted.insert(uuid.clone(), m.clone()) {
                    let provider = owners.get(uuid).copied().unwrap_or("mounted PAK");
                    return Err(fail(&format!(
                        "Module {uuid} is provided by {provider} ({}) and {id} ({}). Choose one provider. Check package dependencies and save requirements before switching.",
                        previous.name, m.name
                    )));
                }
                // A disabled PAK variant does not disable a selected GKM.
                disabled.remove(uuid);
                owners.insert(uuid.clone(), id.as_str());
            }
        }
        let available = ordinary
            .iter()
            .filter(|id| !builtin(id) && !disabled.contains(*id) && !owners.contains_key(*id))
            .cloned()
            .map(Identity::Module)
            .chain(packages.iter().map(|p| Identity::Package {
                package: p.manifest.id.clone(),
            }))
            .collect();
        let mut order = Vec::new();
        for key in priority::queue(state, ordinary, packages, available) {
            match key {
                Identity::Module(uuid) => order.push(uuid),
                Identity::Package { package } => {
                    if let Some(group) = self.0.get(&package) {
                        order.extend(group.iter().map(|m| m.uuid.clone()));
                    }
                }
                _ => {}
            }
        }
        let installed = installed::dependencies(home, self.0.values().flatten())?;
        let ordered = dependencies(order, mounted, &owners, &installed)?;
        Ok((ordered, disabled))
    }
}

// Preserve the player's rank among ready modules. Never infer dependency
// satisfaction from a stale modsettings.lsx row without a mounted provider.
fn dependencies(
    order: Vec<String>,
    mounted: &BTreeMap<String, Module>,
    owners: &BTreeMap<String, &str>,
    installed: &BTreeMap<String, String>,
) -> io::Result<Vec<String>> {
    let positions = order
        .iter()
        .enumerate()
        .map(|(i, id)| (id, i))
        .collect::<BTreeMap<_, _>>();
    let mut edges = vec![Vec::new(); order.len()];
    let mut remaining = vec![0usize; order.len()];
    for (index, id) in order.iter().enumerate() {
        let Some(module) = mounted.get(id) else {
            continue;
        };
        for dep in module.dependencies.iter().filter(|d| !builtin(d)) {
            let Some(&provider) = positions.get(dep).filter(|_| mounted.contains_key(dep)) else {
                if owners.contains_key(id) && !installed.contains_key(dep) {
                    return Err(fail(&format!(
                        "{} ({id}) requires missing or disabled BG3 module {dep}",
                        owners[id]
                    )));
                }
                continue;
            };
            edges[provider].push(index);
            remaining[index] += 1;
        }
        for conflict in &module.conflicts {
            if positions.contains_key(conflict)
                && (owners.contains_key(id) || owners.contains_key(conflict))
            {
                return Err(fail(&format!(
                    "Conflicting BG3 modules {id} and {conflict}"
                )));
            }
        }
    }
    let mut ready = (0..order.len())
        .filter(|&i| remaining[i] == 0)
        .collect::<BTreeSet<_>>();
    let mut result = Vec::with_capacity(order.len());
    while let Some(i) = ready.pop_first() {
        result.push(order[i].clone());
        for &child in &edges[i] {
            remaining[child] -= 1;
            if remaining[child] == 0 {
                ready.insert(child);
            }
        }
    }
    if result.len() != order.len() {
        let affected = order
            .into_iter()
            .enumerate()
            .filter(|(i, _)| remaining[*i] > 0)
            .map(|(_, id)| id)
            .collect::<Vec<_>>();
        return Err(fail(&format!(
            "BG3 module dependency cycle affects {}",
            affected.join(", ")
        )));
    }
    Ok(result)
}

pub(super) fn inspect(
    lib: &Library,
    cat: &packages::Catalog,
    result: &mut Value,
    issues: &mut BTreeSet<String>,
) {
    let mut active = Providers::default();
    let mut variants: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut mounted = BTreeMap::new();
    for b in &lib.bundles {
        for m in &b.modules {
            let physical = !b.managed || b.enabled;
            if physical {
                mounted.insert(m.uuid.clone(), m.clone());
            }
            variants.entry(m.uuid.clone()).or_default().push(json!({
                "kind":"pak","provider":b.id,"mounted":physical,"managed":b.managed,"module":m
            }));
        }
    }
    let runtime_enabled = result["runtime_enabled"] != false;
    for (p, enabled) in cat.packages.iter().map(|p| (p, runtime_enabled)).chain(
        cat.disabled
            .iter()
            .filter_map(|d| d.package.as_ref().map(|p| (p, false))),
    ) {
        match modules(p) {
            Ok(mut group) if !group.is_empty() => {
                for m in &mut group {
                    m.enabled = enabled;
                    variants.entry(m.uuid.clone()).or_default().push(json!({
                        "kind":"gkm","provider":p.manifest.id,"mounted":enabled,"module":m,
                        "dependencies":p.manifest.dependencies,
                    }));
                }
                if enabled {
                    active.0.insert(p.manifest.id.clone(), group);
                }
            }
            Err(e) => {
                issues.insert(e.to_string());
            }
            _ => {}
        }
    }
    if !active.is_empty() {
        match active.combine(
            &lib.home,
            &lib.state,
            &lib.order,
            &cat.packages,
            &mut mounted,
        ) {
            Ok((order, _)) => result["order"] = json!(order),
            Err(e) => {
                issues.insert(e.to_string());
            }
        }
    }
    variants.retain(|_, items| items.iter().any(|i| i["kind"] == "gkm"));
    result["native_providers"] = json!(variants);
}
