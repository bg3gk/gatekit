//! Read-only diagnostics shared by the desktop and CLI. Eligibility comes
//! from the same resolved catalog as launch, before any package activation.
use super::*;
use pkg::contracts::Status;
use std::collections::{BTreeSet, VecDeque};

/// An old receipt can explain a failure even after a repair. Only mark it
/// current against the same selected payloads and a verified live process.
pub(super) fn activation(root: &Path, cat: &pkg::Catalog, profile: &catalog::Profile) -> Value {
    let Some(record) = profiles::Activation::read(root) else {
        return Value::Null;
    };
    let (same, active) = classify(
        &record,
        cat.build,
        &profile.renderer,
        profile.vanilla,
        cat.packages.iter().map(|p| (&p.manifest.id, &p.sha256)),
        || record.current(root),
    );
    let mut value = json!(record);
    value["same_selection"] = json!(same);
    value["active"] = json!(active);
    value
}

fn classify<'a>(
    record: &'a profiles::Activation,
    build: Option<u32>,
    default_renderer: &str,
    vanilla: bool,
    selection: impl Iterator<Item = (&'a String, &'a String)>,
    confirm: impl FnOnce() -> bool,
) -> (bool, bool) {
    if vanilla
        || build != record.build
        || !record.matches_image(&record.renderer)
        || !selection.eq(record.expected.iter().map(|(id, sha)| (id, sha)))
    {
        return (false, false);
    }
    // Launch once may override the renderer. Only an independently confirmed
    // session and pinned plan can supersede the default for this report.
    let active = record.approved && record.diagnostic.is_none() && confirm();
    (active || record.renderer == default_renderer, active)
}

#[derive(Default)]
pub(super) struct Index {
    requires: BTreeMap<String, Vec<Value>>,
    users: BTreeMap<String, Vec<Value>>,
}

impl Index {
    fn insert(&mut self, link: Value) {
        let id = link["consumer"].as_str().unwrap();
        if let Some(provider) = link["provider"].as_str().filter(|p| *p != id) {
            self.users
                .entry(provider.into())
                .or_default()
                .push(link.clone());
        }
        self.requires.entry(id.into()).or_default().push(link);
    }

    pub(super) fn new(cat: &pkg::Catalog) -> Self {
        let mut index = Self::default();
        let mut packages = BTreeMap::new();
        let mut duplicates = BTreeSet::new();
        for (package, selected, eligible) in cat.packages.iter().map(|p| (p, true, true)).chain(
            cat.disabled
                .iter()
                .filter_map(|d| d.package.as_ref().map(|p| (p, d.selected, false))),
        ) {
            let id = package.manifest.id.as_str();
            if packages
                .insert(id, (&package.manifest, selected, eligible))
                .is_some()
            {
                duplicates.insert(id);
            }
        }
        for (&id, &(manifest, _, eligible)) in &packages {
            for (dep, req) in &manifest.dependencies {
                let provider = packages.get(dep.as_str());
                let status = match provider {
                    None => "missing_package",
                    Some(_) if duplicates.contains(dep.as_str()) => "ambiguous",
                    Some((m, ..)) if !m.supports_build(cat.build) => "unsupported_image",
                    Some((_, false, _)) => "disabled",
                    Some((m, ..))
                        if !semver::VersionReq::parse(req)
                            .unwrap()
                            .matches(&Version::parse(&m.version).unwrap()) =>
                    {
                        "incompatible_version"
                    }
                    Some((_, _, false)) => "blocked",
                    Some(_) => "available",
                };
                index.insert(json!({"consumer":id,"version":manifest.version,"eligible":eligible,
                    "provider":dep,"provider_version":provider.map(|(m,..)|&m.version),"requires":req,"status":status}));
            }
        }
        for link in &cat.contracts.links {
            let mut edge = json!(link);
            edge["eligible"] = json!(
                packages
                    .get(link.consumer.as_str())
                    .is_some_and(|(_, _, live)| *live)
            );
            index.insert(edge);
        }
        index
    }

    pub(super) fn attach(&self, row: &mut Value) {
        let id = row["id"].as_str().unwrap().to_owned();
        row["requires"] = json!(
            self.requires
                .get(&id)
                .map(Vec::as_slice)
                .unwrap_or_default()
        );
        row["required_by"] = json!(self.users.get(&id).map(Vec::as_slice).unwrap_or_default());
    }

    pub(super) fn reverse(&self, id: &str) -> Value {
        let mut result = json!({"id":id});
        self.attach(&mut result);
        result["impact"] = impact(&self.users, &[id.to_string()]);
        result
    }

    pub(super) fn impact(&self, ids: &[String]) -> Value {
        impact(&self.users, ids)
    }
}

/// Walk only currently effective edges. Optional losses do not cascade.
fn impact(users: &BTreeMap<String, Vec<Value>>, ids: &[String]) -> Value {
    let mut unavailable = ids.iter().cloned().collect::<BTreeSet<_>>();
    let mut queue = VecDeque::from(ids.to_owned());
    let mut optional = Vec::new();
    let mut blocked = Vec::new();
    while let Some(provider) = queue.pop_front() {
        for edge in users.get(&provider).into_iter().flatten() {
            let Some(consumer) = edge["consumer"].as_str() else {
                continue;
            };
            if edge["eligible"] != true
                || edge["status"] != "available"
                || unavailable.contains(consumer)
            {
                continue;
            }
            if edge["import"]["optional"] == true {
                optional.push(edge);
            } else {
                unavailable.insert(consumer.to_owned());
                queue.push_back(consumer.to_owned());
                blocked.push(edge);
            }
        }
    }
    optional.retain(|edge| !unavailable.contains(edge["consumer"].as_str().unwrap()));
    json!({"inactive":blocked,"optional":optional})
}

/// The desktop receives exactly the same direct edges as packages list.
pub fn package_impact(rows: &[Value], ids: &[String]) -> Value {
    let users = rows
        .iter()
        .filter_map(|row| {
            Some((
                row["id"].as_str()?.to_owned(),
                row["required_by"].as_array()?.clone(),
            ))
        })
        .collect();
    impact(&users, ids)
}

pub(super) fn preview(
    current: &pkg::Catalog,
    proposed: &pkg::Catalog,
    targets: &[&Package],
    profile: &catalog::Profile,
) -> Value {
    let index = Index::new(proposed);
    let describe = |p: &Package| {
        let mut item = json!({"id":p.manifest.id,"version":p.manifest.version,"sha256":p.sha256,
            "api":p.manifest.api,"builds":p.manifest.builds,
            "exports":p.manifest.contracts.exports});
        index.attach(&mut item);
        item
    };
    let mut result = if let [one] = targets {
        describe(one)
    } else {
        json!({"members":targets.iter().map(|p| describe(p)).collect::<Vec<_>>()})
    };
    result["preview"] = json!(true);
    result["profile_id"] = json!(profile.id);
    result["runtime_enabled"] = json!(!profile.vanilla);
    result["build"] = json!(proposed.build);
    let requested = targets
        .iter()
        .map(|p| p.manifest.id.as_str())
        .collect::<BTreeSet<_>>();
    let before = current
        .packages
        .iter()
        .map(|p| p.manifest.id.as_str())
        .collect::<BTreeSet<_>>();
    let after = proposed
        .packages
        .iter()
        .map(|p| p.manifest.id.as_str())
        .collect::<BTreeSet<_>>();
    let previous = current
        .contracts
        .links
        .iter()
        .filter(|link| link.import.optional && before.contains(link.consumer.as_str()))
        .map(|link| ((&link.consumer, link.import.contract()), link.status))
        .collect::<BTreeMap<_, _>>();
    let mut lost = Vec::new();
    let mut recovered = Vec::new();
    for link in &proposed.contracts.links {
        if link.import.optional
            && after.contains(link.consumer.as_str())
            && let Some(status) = previous.get(&(&link.consumer, link.import.contract()))
        {
            match (
                *status == Status::Available,
                link.status == Status::Available,
            ) {
                (true, false) => lost.push(link),
                (false, true) => recovered.push(link),
                _ => {}
            }
        }
    }
    result["problems"] = json!(current.selection_problems(proposed, targets));
    result["compatible"] = json!(result["problems"].as_array().unwrap().is_empty());
    result["inactive"] = json!(before.difference(&after).collect::<Vec<_>>());
    result["restored"] = json!(
        after
            .difference(&before)
            .copied()
            .filter(|k| !requested.contains(k))
            .collect::<Vec<_>>()
    );
    result["optional"] = json!(lost);
    result["optional_restored"] = json!(recovered);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renderer_override_is_valid_only_during_the_verified_launch() {
        let primary = ("demo/provider".to_owned(), "ab".repeat(32));
        let user = ("demo/user".to_owned(), "cd".repeat(32));
        let selected = [primary.clone(), user.clone()];
        let mut record: profiles::Activation = serde_json::from_value(json!({
            "profile_id":"1-1", "launch":"run", "session":"session", "pid":123,
            "build": gatekit_session::BUILD, "renderer":"vulkan",
            "image":gatekit_game::installation::stock_images()["bg3.exe"],
            "expected":selected, "approved":true, "achievements_status":"",
            "loaded":[primary.0, user.0], "sha256":[primary.1, user.1], "errors":[]
        }))
        .unwrap();
        let status = |receipt: &profiles::Activation,
                      renderer: &str,
                      vanilla,
                      selected: &[(String, String)],
                      confirmed| {
            classify(
                receipt,
                Some(gatekit_session::BUILD),
                renderer,
                vanilla,
                selected.iter().map(|(id, hash)| (id, hash)),
                || confirmed,
            )
        };
        assert_eq!(
            status(&record, "dx11", false, &selected, true),
            (true, true)
        );
        assert_eq!(
            classify(
                &record,
                None,
                "vulkan",
                false,
                selected.iter().map(|(id, hash)| (id, hash)),
                || panic!("An unknown image cannot match a previous activation"),
            ),
            (false, false)
        );
        assert_eq!(
            status(&record, "dx11", false, &selected, false),
            (false, false)
        );
        assert_eq!(
            status(&record, "vulkan", false, &selected, false),
            (true, false)
        );
        assert_eq!(
            status(&record, "dx11", true, &selected, true),
            (false, false)
        );
        for changed in [
            vec![primary.clone()],
            vec![user.clone(), primary.clone()],
            vec![primary, (user.0, "ef".repeat(32))],
        ] {
            assert_eq!(
                status(&record, "dx11", false, &changed, true),
                (false, false)
            );
        }
        record.approved = false;
        assert_eq!(
            status(&record, "dx11", false, &selected, true),
            (false, false)
        );
        record.approved = true;
        record.image = "ff".repeat(32);
        assert_eq!(
            status(&record, "dx11", false, &selected, true),
            (false, false)
        );
    }
}
