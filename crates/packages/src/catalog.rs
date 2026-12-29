//! Resolve service providers and package dependencies before applying load preferences.
use super::*;
use semver::{Version, VersionReq};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Package {
    pub manifest: Manifest,
    /// Absolute package directory, or the original ZIP path during a preview.
    pub root: PathBuf,
    /// Backing archive when root is a private, partial runtime view.
    #[serde(skip)]
    pub archive: Option<PathBuf>,
    pub sha256: String,
    pub recommended_name: String,
    pub warnings: Vec<String>,
}

impl Package {
    pub fn source(&self) -> &std::path::Path {
        self.archive.as_deref().unwrap_or(&self.root)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Disabled {
    pub root: PathBuf,
    pub package: Option<Package>,
    pub selected: bool,
    pub reason: String,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct Catalog {
    /// Image identity used for this resolution. None leaves only portable packages eligible.
    pub build: Option<u32>,
    /// Enabled, compatible packages, dependencies first.
    pub packages: Vec<Package>,
    pub disabled: Vec<Disabled>,
    pub rules: Vec<RuleStatus>,
    pub contracts: contracts::Report,
}

/// Resolve a pinned set of eligible packages at the runtime boundary.
pub fn operations(packages: &[Package]) -> contracts::Report {
    contracts::inspect(
        &packages
            .iter()
            .map(|p| p.manifest.candidate())
            .collect::<Vec<_>>(),
    )
}

impl Catalog {
    pub fn resolve(
        self,
        graph: BTreeMap<String, Package>,
        libraries: BTreeMap<String, Vec<String>>,
        build: Option<u32>,
        priority: &[String],
    ) -> io::Result<Self> {
        let mut result = self;
        result.build = build;
        result.contracts = inspect_operations(
            &result,
            graph.values().map(|p| p.manifest.candidate()),
            build,
        );
        resolve(&mut result, graph, libraries)?;
        // A version dependency, mixed cycle or conflicting DLL can withdraw
        // a provider after the first pass. Retain the original hard failures.
        let final_report = inspect_operations(
            &result,
            result.packages.iter().map(|p| p.manifest.candidate()),
            build,
        );
        result.contracts.links = final_report.links;
        result.contracts.blocked.extend(final_report.blocked);
        result.rank(priority)?;
        result.disabled.sort_by(|a, b| a.root.cmp(&b.root));
        Ok(result)
    }
}

fn inspect_operations<'a>(
    result: &'a Catalog,
    active: impl Iterator<Item = contracts::Candidate<'a>>,
    build: Option<u32>,
) -> contracts::Report {
    use contracts::State;
    let disabled = result.disabled.iter().filter_map(|d| {
        let m = &d.package.as_ref()?.manifest;
        let mut package = m.candidate();
        package.state = if !m.supports_build(build) {
            State::UnsupportedImage
        } else if !d.selected {
            State::Disabled
        } else {
            State::Blocked(&d.reason)
        };
        Some(package)
    });
    let candidates = active.chain(disabled).collect::<Vec<_>>();
    contracts::inspect(&candidates)
}

impl Catalog {
    pub fn rank(&mut self, priority: &[String]) -> io::Result<()> {
        order::ranked(self, priority)
    }

    pub fn selection_problems(&self, preview: &Self, targets: &[&Package]) -> Vec<String> {
        let mut required = self
            .packages
            .iter()
            .chain(targets.iter().copied())
            .map(|p| &p.manifest.id)
            .collect::<BTreeSet<_>>();
        let mut problems = Vec::new();
        for p in &preview.packages {
            required.remove(&p.manifest.id);
        }
        for blocked in &preview.disabled {
            if let Some(p) = &blocked.package
                && required.remove(&p.manifest.id)
            {
                problems.push(format!("{}: {}", p.manifest.id, blocked.reason));
            }
        }
        problems.extend(
            required
                .into_iter()
                .map(|id| format!("{id}: package disappeared")),
        );
        problems
    }

    pub fn disable(&mut self, package: Package, reason: String, selected: bool) {
        self.disabled.push(Disabled {
            root: package.root.clone(),
            package: Some(package),
            selected,
            reason,
        });
    }
}

// Iterative DFS. A dependency is either already classified, one of the
// ancestors (a cycle), or a fresh visit. No untrusted call stack depth.
fn resolve(
    result: &mut Catalog,
    mut graph: BTreeMap<String, Package>,
    libraries: BTreeMap<String, Vec<String>>,
) -> io::Result<()> {
    let mut ordered = Vec::new();
    let mut blocked = result.contracts.blocked.clone();
    let mut seen = BTreeSet::new();
    for id in graph.keys() {
        let mut stack = vec![(&**id, false)];
        let mut path: Vec<&str> = Vec::new();
        while let Some((node, leaving)) = stack.pop() {
            let manifest = &graph[node].manifest;
            let deps = manifest.required_packages(&result.contracts);
            if leaving {
                path.pop();
                if let Some(dep) = deps.into_iter().find(|dep| blocked.contains_key(*dep)) {
                    blocked
                        .entry(node.to_string())
                        .or_insert_with(|| format!("Blocked dependency {dep}"));
                }
                ordered.push(node.to_string());
                continue;
            }
            if !seen.insert(node) {
                if let Some(i) = path.iter().position(|key| *key == node) {
                    let cycle = if path.len() - i > 8 {
                        format!(
                            "Dependency cycle containing {node} ({} packages)",
                            path.len() - i
                        )
                    } else {
                        format!("Dependency cycle: {} -> {node}", path[i..].join(" -> "))
                    };
                    for key in &path[i..] {
                        blocked.insert((*key).to_string(), cycle.clone());
                    }
                }
                continue;
            }
            path.push(node);
            stack.push((node, true));
            for dep in deps.into_iter().rev() {
                let Some(candidate) = graph.get(dep) else {
                    blocked
                        .entry(node.to_owned())
                        .or_insert_with(|| format!("Missing or disabled dependency {dep}"));
                    continue;
                };
                if let Some(req) = manifest.dependencies.get(dep) {
                    // Both values were validated when reading the manifest.
                    let version =
                        Version::parse(&candidate.manifest.version).map_err(io::Error::other)?;
                    if !VersionReq::parse(req)
                        .map_err(io::Error::other)?
                        .matches(&version)
                    {
                        blocked
                            .entry(node.to_owned())
                            .or_insert_with(|| format!("Requires {dep} {req}, found {version}"));
                    }
                }
                stack.push((dep, false));
            }
        }
    }

    // Never let an already broken package suppress an independent package.
    let mut conflicts = BTreeMap::new();
    for (id, package) in &graph {
        if blocked.contains_key(id) {
            continue;
        }
        for other in &package.manifest.conflicts {
            if graph.contains_key(other) && !blocked.contains_key(other) {
                conflicts.insert(id.clone(), format!("Conflicts with {other}"));
                conflicts.insert(other.clone(), format!("Conflicts with {id}"));
            }
        }
    }
    for (dll, mut owners) in libraries {
        owners.retain(|id| !blocked.contains_key(id));
        if owners.len() > 1 {
            for owner in owners {
                conflicts.insert(owner, format!("Conflicting DLL name: {dll}"));
            }
        }
    }
    blocked.extend(conflicts);
    for id in ordered {
        let package = graph.remove(&id).unwrap();
        if let Some(dep) = package
            .manifest
            .required_packages(&result.contracts)
            .into_iter()
            .find(|dep| blocked.contains_key(*dep))
        {
            blocked
                .entry(id.clone())
                .or_insert_with(|| format!("Blocked dependency {dep}"));
        }
        if let Some(reason) = blocked.get(&id) {
            result.disable(package, reason.clone(), true);
        } else {
            result.packages.push(package);
        }
    }
    Ok(())
}
