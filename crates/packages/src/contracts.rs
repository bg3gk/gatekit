//! Shared package and operation resolution. Inspection only consumes metadata,
//! including when the caller supplies live probe results for specific exports.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Export {
    pub operation: String,
    pub generation: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub operation: String,
    pub generation: u32,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub feature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl Import {
    pub fn contract(&self) -> Export {
        Export {
            operation: self.operation.clone(),
            generation: self.generation,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    #[serde(default)]
    pub imports: Vec<Import>,
    #[serde(default)]
    pub exports: Vec<Export>,
}

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

fn namespace(operation: &str) -> io::Result<&str> {
    let valid = |part: &str| {
        part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && part
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
    };
    if operation.len() <= 256
        && let Some((owner, name)) = operation.rsplit_once('/')
        && (owner == "gatekit" || gatekit_sdk::valid_package_id(owner))
        && name.split('.').all(valid)
    {
        Ok(owner)
    } else {
        Err(invalid(format!("Invalid operation {operation:?}")))
    }
}

impl Requirements {
    pub fn is_empty(&self) -> bool {
        self.imports.is_empty() && self.exports.is_empty()
    }

    /// Recorded references augment dynamic declarations. An optional
    /// reference cannot weaken a required use of the same generation.
    pub fn merge(&mut self, generated: Self) {
        if generated.is_empty() {
            return;
        }
        let mut imports = BTreeMap::<Export, Import>::new();
        for item in self.imports.drain(..).chain(generated.imports) {
            use std::collections::btree_map::Entry;
            match imports.entry(item.contract()) {
                Entry::Vacant(entry) => {
                    entry.insert(item);
                }
                Entry::Occupied(mut entry) => {
                    let current = entry.get_mut();
                    if current.optional && !item.optional {
                        *current = item;
                    } else if current.optional == item.optional {
                        if current.feature.is_empty() {
                            current.feature = item.feature;
                        }
                        if current.source.is_none() {
                            current.source = item.source;
                        }
                    }
                }
            }
        }
        self.imports.extend(imports.into_values());
        self.exports.extend(generated.exports);
        self.exports.sort();
        self.exports.dedup();
    }

    pub fn validate(&self, id: &str) -> io::Result<()> {
        if !gatekit_sdk::valid_package_id(id) {
            return Err(invalid(format!("Invalid package ID {id:?}")));
        }
        let mut exports = BTreeSet::new();
        for export in &self.exports {
            let owner = namespace(&export.operation)?;
            if owner != "gatekit" && owner != id {
                return Err(invalid(format!("{id} cannot export {}", export.operation)));
            }
            if export.generation == 0 || !exports.insert(export) {
                return Err(invalid(format!("Invalid or duplicate export {export:?}")));
            }
        }
        let mut imports = BTreeSet::new();
        for import in &self.imports {
            namespace(&import.operation)?;
            if import.generation == 0
                || !imports.insert((&import.operation, import.generation))
                || import.feature.len() > 256
                || import.feature.chars().any(char::is_control)
                || import.source.as_ref().is_some_and(|path| {
                    path.is_empty() || path.len() > 512 || path.chars().any(char::is_control)
                })
            {
                return Err(invalid(format!(
                    "Invalid or duplicate import {}",
                    import.operation
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum State<'a> {
    Ready,
    Disabled,
    UnsupportedImage,
    Blocked(&'a str),
}

/// Pass one candidate per installed package. Use the package eligibility
/// decision made by the caller before resolving its operation dependencies.
#[derive(Debug, Clone)]
pub struct Candidate<'a> {
    pub id: &'a str,
    pub version: &'a str,
    pub contracts: &'a Requirements,
    pub state: State<'a>,
    failures: BTreeMap<Export, String>,
}

impl<'a> Candidate<'a> {
    pub fn new(id: &'a str, version: &'a str, contracts: &'a Requirements) -> Self {
        Self {
            id,
            version,
            contracts,
            state: State::Ready,
            failures: BTreeMap::new(),
        }
    }

    pub fn probe_failed(&mut self, export: &Export, reason: &str) {
        self.failures.insert(export.clone(), reason.to_owned());
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Available,
    MissingPackage,
    MissingOperation,
    IncompatibleGeneration,
    Disabled,
    UnsupportedImage,
    ProbeFailed,
    Ambiguous,
    Blocked,
    Cycle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Link {
    pub consumer: String,
    pub version: String,
    pub import: Import,
    pub provider: Option<String>,
    pub provider_version: Option<String>,
    /// Generations actually declared by this provider for this operation.
    pub provided: BTreeSet<u32>,
    pub status: Status,
    pub detail: String,
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let need = if self.import.optional {
            "optionally uses"
        } else {
            "requires"
        };
        write!(
            f,
            "{} {need} {} v{}",
            self.consumer, self.import.operation, self.import.generation
        )?;
        if !self.import.feature.is_empty() {
            write!(f, " for {}", self.import.feature)?;
        }
        if let Some(source) = &self.import.source {
            write!(f, " ({source})")?;
        }
        if let (Some(provider), Some(version)) = (&self.provider, &self.provider_version) {
            write!(f, ". Provider {provider} {version}")?;
        }
        write!(f, ". {}", self.detail)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub links: Vec<Link>,
    pub blocked: BTreeMap<String, String>,
}

impl Report {
    /// Save the provider selected for each optional operation. The Host
    /// additionally excludes providers whose initialization failed.
    /// Source paths and free-form diagnostics stay local.
    pub fn options(&self, id: &str, active: impl Fn(&str) -> bool) -> BTreeMap<String, String> {
        let first = self
            .links
            .partition_point(|link| link.consumer.as_str() < id);
        self.links[first..]
            .iter()
            .take_while(|link| link.consumer == id)
            .filter(|link| link.import.optional)
            .map(|link| {
                let key = format!("{}@{}", link.import.operation, link.import.generation);
                let provider = link
                    .provider
                    .as_deref()
                    .filter(|p| link.status == Status::Available && active(p))
                    .unwrap_or("unavailable");
                (key, provider.to_owned())
            })
            .collect()
    }

    pub fn reverse(&self, operation: &str) -> impl Iterator<Item = &Link> {
        self.links
            .iter()
            .filter(move |link| link.import.operation == operation)
    }

    pub fn dependencies(&self, id: &str) -> impl Iterator<Item = &str> {
        // inspect emits contiguous consumer groups in permanent ID order.
        let first = self
            .links
            .partition_point(|link| link.consumer.as_str() < id);
        let active = !self.blocked.contains_key(id);
        self.links[first..]
            .iter()
            .take_while(move |link| link.consumer == id)
            .filter_map(move |link| {
                let provider = link.provider.as_deref()?;
                (active
                    && !link.import.optional
                    && link.status == Status::Available
                    && provider != id)
                    .then_some(provider)
            })
    }
}

/// Resolve required imports before initialization. Optional imports do not
/// force installation, change startup order or disable an independent feature.
/// Ambiguous common providers must be selected explicitly by the caller.
pub fn inspect(packages: &[Candidate<'_>]) -> Report {
    let mut report = Report::default();
    let mut installed = BTreeMap::new();
    for package in packages {
        if installed.insert(package.id, package).is_some() {
            report
                .blocked
                .insert(package.id.to_owned(), "Duplicate package ID".into());
        } else if let Err(error) = package.contracts.validate(package.id) {
            report
                .blocked
                .insert(package.id.to_owned(), error.to_string());
        }
    }
    let mut providers: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for package in installed.values() {
        if !report.blocked.contains_key(package.id) {
            for export in &package.contracts.exports {
                providers
                    .entry(&export.operation)
                    .or_default()
                    .push((*package, export));
            }
        }
    }

    let mut waiting = BTreeMap::<&str, usize>::new();
    let mut dependents = BTreeMap::<&str, Vec<usize>>::new();
    for &package in installed.values() {
        if report.blocked.contains_key(package.id) {
            continue;
        }
        let active = package.state == State::Ready;
        if active {
            waiting.insert(package.id, 0);
        }
        for import in &package.contracts.imports {
            let options = providers
                .get(import.operation.as_str())
                .map_or(&[][..], Vec::as_slice);
            let owner_id = namespace(&import.operation)
                .ok()
                .filter(|id| *id != "gatekit");
            let owner = owner_id.and_then(|id| installed.get(id).copied());
            // Owning a common contract or resolving proposed values does not
            // establish that the Host can supply the underlying observations.
            let (provider, status, detail) = resolve(import, options, owner);
            let provided = options
                .iter()
                .filter(|(p, _)| provider.is_some_and(|owner| p.id == owner.id))
                .map(|(_, export)| export.generation)
                .collect();
            let link = Link {
                consumer: package.id.to_owned(),
                version: package.version.to_owned(),
                import: import.clone(),
                // A package-qualified operation still names its owner after
                // uninstall. Keep reverse lookup available during repair.
                provider: provider.map(|p| p.id).or(owner_id).map(str::to_owned),
                provider_version: provider.map(|p| p.version.to_owned()),
                provided,
                status,
                detail,
            };
            if active && !import.optional && status != Status::Available {
                report
                    .blocked
                    .entry(package.id.to_owned())
                    .or_insert_with(|| link.to_string());
            }
            if status == Status::Available
                && let Some(provider) = provider
                && provider.id != package.id
            {
                dependents
                    .entry(provider.id)
                    .or_default()
                    .push(report.links.len());
                if active && !import.optional {
                    *waiting.entry(package.id).or_default() += 1;
                }
            }
            report.links.push(link);
        }
    }

    // Resolve from leaves without recursing on untrusted package graphs.
    // Nodes left waiting are either in a cycle or require one.
    let mut ready = waiting
        .iter()
        .filter_map(|(&id, &n)| (n == 0).then_some(id))
        .collect::<Vec<_>>();
    while let Some(id) = ready.pop() {
        waiting.remove(id);
        for &i in dependents.get(id).into_iter().flatten() {
            let link = &mut report.links[i];
            if report.blocked.contains_key(id) {
                link.status = Status::Blocked;
                link.detail = "Provider has an unsatisfied requirement".into();
            }
            if link.import.optional {
                continue;
            }
            if let Some((&consumer, _)) = waiting.get_key_value(link.consumer.as_str()) {
                if link.status != Status::Available {
                    report
                        .blocked
                        .entry(consumer.to_owned())
                        .or_insert_with(|| link.to_string());
                }
                let count = waiting.get_mut(consumer).unwrap();
                *count -= 1;
                if *count == 0 {
                    ready.push(consumer);
                }
            }
        }
    }
    for id in waiting.keys() {
        for &i in dependents.get(id).into_iter().flatten() {
            let link = &mut report.links[i];
            link.status = Status::Cycle;
            link.detail = "Provider requires a dependency cycle".into();
            if waiting.contains_key(link.consumer.as_str()) && !link.import.optional {
                report
                    .blocked
                    .entry(link.consumer.clone())
                    .or_insert_with(|| link.to_string());
            }
        }
    }
    report
}

fn resolve<'a>(
    import: &Import,
    options: &[(&'a Candidate<'a>, &Export)],
    owner: Option<&'a Candidate<'a>>,
) -> (Option<&'a Candidate<'a>>, Status, String) {
    use Status::*;
    let mut matching = options
        .iter()
        .copied()
        .filter(|(_, e)| e.generation == import.generation);
    let mut eligible = matching
        .clone()
        .filter(|(p, e)| p.state == State::Ready && !p.failures.contains_key(e));
    if let Some((p, _)) = eligible.next() {
        if let Some((other, _)) = eligible.next() {
            return (
                None,
                Ambiguous,
                format!(
                    "Multiple providers include {} and {}. Select one",
                    p.id, other.id
                ),
            );
        }
        return (Some(p), Available, "Available".into());
    }
    if let Some((p, e)) = matching.next() {
        let (status, reason) = match p.state {
            State::Ready => (ProbeFailed, p.failures[e].clone()),
            State::UnsupportedImage => (UnsupportedImage, "Unsupported game image".into()),
            State::Disabled => (Disabled, "Disabled in this profile".into()),
            State::Blocked(reason) => (Blocked, reason.to_owned()),
        };
        return (Some(p), status, reason);
    }
    if let Some((provider, export)) = options.first() {
        return (
            Some(provider),
            IncompatibleGeneration,
            format!("Provides v{} instead", export.generation),
        );
    }
    if owner.is_none() && namespace(&import.operation).is_ok_and(|ns| ns != "gatekit") {
        return (None, MissingPackage, "Package is absent".into());
    }
    (owner, MissingOperation, "Operation is unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADJUST: &str = "fixture/test-provider/value.adjust";
    const VISIBILITY: &str = "gatekit/equipment.visibility";
    const PROVIDER: &str = "fixture/test-provider";
    const CONSUMER: &str = "example/transform";

    fn declarations(provides: &[&str], needs: &[&str]) -> Requirements {
        Requirements {
            exports: provides
                .iter()
                .map(|name| Export {
                    operation: (*name).into(),
                    generation: 1,
                })
                .collect(),
            imports: needs
                .iter()
                .map(|name| Import {
                    operation: (*name).into(),
                    generation: 1,
                    optional: false,
                    feature: String::new(),
                    source: None,
                })
                .collect(),
        }
    }

    #[test]
    fn optional_routes_exclude_failed_providers_and_private_metadata() {
        let mut consumer = declarations(&[], &[ADJUST]);
        consumer.imports[0].optional = true;
        consumer.imports[0].source = Some("private/source.rs".into());
        let provider = declarations(&[ADJUST], &[]);
        let report = inspect(&[
            Candidate::new(CONSUMER, "1", &consumer),
            Candidate::new(PROVIDER, "1", &provider),
        ]);
        let key = format!("{ADJUST}@1");
        assert_eq!(
            report.options(CONSUMER, |_| true),
            BTreeMap::from([(key.clone(), PROVIDER.into())])
        );
        assert_eq!(report.options(CONSUMER, |_| false)[&key], "unavailable");
        assert!(report.options(PROVIDER, |_| true).is_empty());
    }

    #[test]
    fn generated_metadata_checks_namespaces_and_generation() {
        let imported: Requirements = toml::from_str(
            r#"
            [[imports]]
            operation = "fixture/test-provider/value.adjust"
            generation = 1
            feature = "Adjust value"
            source = "src/lib.rs:3"
        "#,
        )
        .unwrap();
        imported.validate(CONSUMER).unwrap();
        let mut provider = declarations(&[ADJUST], &[]);
        provider.validate(PROVIDER).unwrap();
        assert!(provider.validate("fixture/test-provider-extra").is_err());
        provider.exports[0].generation = 0;
        assert!(provider.validate(PROVIDER).is_err());
        provider.exports[0].generation = 2;
        let report = inspect(&[
            Candidate::new(CONSUMER, "1.2.0", &imported),
            Candidate::new(PROVIDER, "1.0.1", &provider),
        ]);
        let message = &report.blocked[CONSUMER];
        for expected in [CONSUMER, ADJUST, "v1", "v2", "Adjust value", "src/lib.rs:3"] {
            assert!(message.contains(expected), "{message}");
        }
        assert_eq!(
            report.reverse(ADJUST).next().unwrap().status,
            Status::IncompatibleGeneration
        );
        assert_eq!(report.reverse(ADJUST).count(), 1);
        for bad in [
            "other",
            "gatekit/...",
            "publisher/mod/../name",
            "gatekit/bad path",
            "gatekit//x",
        ] {
            assert!(declarations(&[], &[bad]).validate(CONSUMER).is_err());
        }
        assert!(
            declarations(&[ADJUST, ADJUST], &[])
                .validate(PROVIDER)
                .is_err()
        );
        assert!(
            declarations(&[], &[ADJUST, ADJUST])
                .validate(CONSUMER)
                .is_err()
        );
    }

    #[test]
    fn disabled_missing_and_failed_probes_do_not_conflate() {
        let provider = declarations(&[ADJUST, VISIBILITY], &[]);
        let consumer = declarations(&[], &[ADJUST]);
        let consumer = Candidate::new(CONSUMER, "2", &consumer);
        let mut candidate = Candidate::new(PROVIDER, "1", &provider);
        let missing = inspect(std::slice::from_ref(&consumer));
        assert_eq!(missing.links[0].status, Status::MissingPackage);
        assert_eq!(missing.links[0].provider.as_deref(), Some(PROVIDER));
        assert!(missing.links[0].provider_version.is_none());
        for (state, status) in [
            (State::Disabled, Status::Disabled),
            (State::UnsupportedImage, Status::UnsupportedImage),
            (State::Ready, Status::Available),
        ] {
            candidate.state = state;
            assert_eq!(
                inspect(&[consumer.clone(), candidate.clone()]).links[0].status,
                status
            );
        }
        let other = declarations(&[], &[VISIBILITY]);
        let gear = Candidate::new("example/dialogue-bow", "1", &other);
        candidate.probe_failed(&provider.exports[0], "Changed bytes");
        let report = inspect(&[consumer, candidate, gear]);
        assert_eq!(report.blocked.len(), 1);
        assert!(report.blocked[CONSUMER].contains("Changed bytes"));
        assert_eq!(
            report.reverse(ADJUST).next().unwrap().status,
            Status::ProbeFailed
        );
        assert_eq!(
            report
                .dependencies("example/dialogue-bow")
                .collect::<Vec<_>>(),
            [PROVIDER]
        );
    }

    #[test]
    fn provider_selection_is_independent_of_discovery_order() {
        let service = declarations(&[VISIBILITY], &[]);
        let a = Candidate::new("example/a", "1", &service);
        let mut b = Candidate::new("example/b", "3", &service);
        let consumer = declarations(&[], &[VISIBILITY]);
        let gear = Candidate::new("example/dialogue-bow", "1", &consumer);
        let first = inspect(&[a.clone(), b.clone(), gear.clone()]);
        assert_eq!(first, inspect(&[gear.clone(), b.clone(), a.clone()]));
        assert_eq!(first.links[0].status, Status::Ambiguous);
        b.probe_failed(&service.exports[0], "Unverified");
        let report = inspect(&[b, a, gear]);
        assert!(report.blocked.is_empty());
        assert_eq!(report.links[0].provider.as_deref(), Some("example/a"));
    }

    #[test]
    fn required_cycles_and_transitive_losses_leave_optional_services_independent() {
        let mut a = declarations(&["example/a/query"], &["example/b/query"]);
        let b = declarations(&["example/b/query"], &["example/a/query"]);
        let c = declarations(&[], &["example/b/query"]);
        let mut optional = c.clone();
        optional.imports[0].optional = true;
        let run = |a: &Requirements| {
            inspect(&[
                Candidate::new("example/a", "1", a),
                Candidate::new("example/b", "1", &b),
                Candidate::new("example/c", "1", &c),
                Candidate::new("example/d", "1", &optional),
            ])
        };
        let report = run(&a);
        assert_eq!(report.blocked.len(), 3);
        assert!(!report.blocked.contains_key("example/d"));
        assert!(report.links.iter().all(|l| l.status == Status::Cycle));
        a.imports[0].operation = VISIBILITY.to_owned();
        let report = run(&a);
        assert_eq!(report.blocked.len(), 3);
        assert_eq!(report.links[0].status, Status::MissingOperation);
        assert_eq!(report.links[3].status, Status::Blocked);
        a.imports[0].optional = true;
        assert!(run(&a).blocked.is_empty());
    }
}
