//! The sidebar stores presentation settings only. A category's members are
//! determined by the profiles, including those attached from another volume.
use crate::catalog::{self, Profile, atomic};
use gatekit_game::{appcontainer::Container, profile, profiles::Access};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Error},
    path::Path,
};

#[derive(
    Default, Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Recent,
    Name,
    Manual,
}
impl Sort {
    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Name => "Name",
            Self::Recent => "Recent",
        }
    }
}

#[derive(clap::Subcommand)]
pub enum Edit {
    Sort {
        mode: Sort,
    },
    Create {
        #[arg(allow_hyphen_values = true)]
        name: String,
    },
    Rename {
        #[arg(allow_hyphen_values = true)]
        name: String,
        #[arg(allow_hyphen_values = true)]
        new_name: String,
    },
    /// Ungroup members without deleting profiles.
    Delete {
        #[arg(allow_hyphen_values = true)]
        name: String,
    },
    Collapse {
        #[arg(allow_hyphen_values = true)]
        name: String,
    },
    Expand {
        #[arg(allow_hyphen_values = true)]
        name: String,
    },
    /// Move a profile ID or @category before or after a destination.
    /// Drop a profile onto @category to append it. @ alone means Ungrouped.
    Move {
        source: String,
        target: String,
        #[arg(long)]
        after: bool,
    },
}

#[derive(Default, Clone, Debug, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub sort: Sort,
    pub groups: Vec<String>,
    pub collapsed: BTreeSet<String>,
    order: Vec<String>,
}

pub(crate) fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.trim() != name
        || name.len() > 512
        || name.chars().any(char::is_control)
    {
        return Err(Error::other(
            "Choose a category name without control characters or surrounding spaces",
        ));
    }
    Ok(())
}

fn id(p: &Value) -> &str {
    p["id"].as_str().unwrap_or_default()
}
fn group(p: &Value) -> &str {
    p["group"].as_str().unwrap_or_default()
}

impl Layout {
    pub fn reconcile(&mut self, profiles: &[Value]) {
        let mut missing: BTreeSet<_> = profiles
            .iter()
            .map(group)
            .filter(|g| !g.is_empty())
            .collect();
        let mut seen = BTreeSet::new();
        self.groups.retain(|g| {
            missing.remove(g.as_str());
            seen.insert(g.clone())
        });
        if !seen.contains("") {
            self.groups.push(String::new())
        }
        let ungrouped = self.groups.iter().position(String::is_empty).unwrap();
        self.groups
            .splice(ungrouped..ungrouped, missing.into_iter().map(str::to_owned));
        self.collapsed.retain(|g| self.groups.contains(g));
        let mut current: BTreeSet<_> = profiles.iter().map(id).collect();
        self.order.retain(|i| current.remove(i.as_str()));
        self.order.extend(
            profiles
                .iter()
                .map(id)
                .filter(|i| current.contains(i))
                .map(str::to_owned),
        );
    }

    /// Each bucket corresponds to the group at the same index.
    pub fn buckets(&self, profiles: &[Value]) -> Vec<Vec<usize>> {
        let rank: HashMap<_, _> = self
            .order
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        let groups: HashMap<_, _> = self
            .groups
            .iter()
            .enumerate()
            .map(|(i, g)| (g.as_str(), i))
            .collect();
        let mut buckets = vec![vec![]; self.groups.len()];
        for (i, p) in profiles.iter().enumerate() {
            if let Some(&key) = groups.get(group(p)) {
                buckets[key].push(i);
            }
        }
        for rows in &mut buckets {
            match self.sort {
                Sort::Manual => {
                    rows.sort_by_key(|&i| rank.get(id(&profiles[i])).copied().unwrap_or(usize::MAX))
                }
                mode => rows.sort_by_cached_key(|&i| {
                    let p = &profiles[i];
                    (
                        !p["favorite"].as_bool().unwrap_or(false),
                        std::cmp::Reverse(if mode == Sort::Recent {
                            p["last_run"].as_u64().unwrap_or_default()
                        } else {
                            0
                        }),
                        p["name"].as_str().unwrap_or_default().to_lowercase(),
                        id(p),
                    )
                }),
            }
        }
        buckets
    }
    fn revision(&self, profiles: &[Value]) -> u64 {
        let mut hash = DefaultHasher::new();
        self.hash(&mut hash);
        for p in profiles {
            (
                id(p),
                group(p),
                &p["workspace"],
                &p["favorite"],
                &p["name"],
                &p["last_run"],
            )
                .hash(&mut hash);
        }
        hash.finish()
    }

    fn index(&self, name: &str) -> io::Result<usize> {
        self.groups
            .iter()
            .position(|g| g == name)
            .ok_or_else(|| Error::other("Unknown category. Refresh the profile list."))
    }
    fn available(&self, name: &str) -> io::Result<()> {
        check_name(name)?;
        if self.groups.iter().any(|g| g == name) {
            return Err(Error::other("A category with that name already exists"));
        }
        Ok(())
    }
    fn edit(&mut self, rows: &mut [Value], edit: Edit) -> io::Result<()> {
        use Edit::*;
        match edit {
            Sort { mode } => self.sort = mode,
            Create { name } => {
                self.available(&name)?;
                self.groups.insert(self.index("")?, name);
            }
            Collapse { name } => {
                self.index(&name)?;
                self.collapsed.insert(name);
            }
            Expand { name } => {
                self.index(&name)?;
                self.collapsed.remove(&name);
            }
            Rename { name, new_name } => {
                self.available(&new_name)?;
                self.replace(rows, &name, &new_name)?;
            }
            Delete { name } => self.replace(rows, &name, "")?,
            Move {
                source,
                target,
                after,
            } if source != target => {
                if let Some(from) = source.strip_prefix('@') {
                    let to = target
                        .strip_prefix('@')
                        .ok_or_else(|| Error::other("Move categories onto category headers"))?;
                    let pos = self.index(from)?;
                    let item = self.groups.remove(pos);
                    self.groups
                        .insert(self.index(to)? + usize::from(after), item);
                } else {
                    let find = |key: &str| {
                        rows.iter().position(|p| id(p) == key).ok_or_else(|| {
                            Error::other("Profile not found. Refresh the profile list.")
                        })
                    };
                    let moved = find(&source)?;
                    let mut buckets = self.buckets(rows);
                    let from = self.index(group(&rows[moved]))?;
                    buckets[from].retain(|i| *i != moved);
                    let (to, pos) = if let Some(g) = target.strip_prefix('@') {
                        let to = self.index(g)?;
                        (to, buckets[to].len())
                    } else {
                        let dest = find(&target)?;
                        let to = self.index(group(&rows[dest]))?;
                        let pos = buckets[to]
                            .iter()
                            .position(|i| *i == dest)
                            .ok_or_else(|| Error::other("Profile order changed"))?;
                        (to, pos + usize::from(after))
                    };
                    buckets[to].insert(pos, moved);
                    rows[moved]["group"] = json!(self.groups[to]);
                    self.collapsed.remove(&self.groups[to]);
                    let mut sorted = buckets
                        .into_iter()
                        .flatten()
                        .map(|i| id(&rows[i]).to_owned());
                    // Preserve positions reserved for disconnected profiles.
                    let available: BTreeSet<_> = rows.iter().map(id).collect();
                    for slot in &mut self.order {
                        if available.contains(slot.as_str()) {
                            *slot = sorted
                                .next()
                                .ok_or_else(|| Error::other("Profile order changed"))?;
                        }
                    }
                    self.sort = crate::layout::Sort::Manual;
                }
            }
            Move { .. } => {}
        }
        Ok(())
    }

    fn replace(&mut self, rows: &mut [Value], old: &str, new: &str) -> io::Result<()> {
        check_name(old)?;
        let pos = self.index(old)?;
        if new.is_empty() {
            self.groups.remove(pos);
            self.collapsed.remove("");
        } else {
            self.groups[pos] = new.to_owned();
        }
        if self.collapsed.remove(old) && !new.is_empty() {
            self.collapsed.insert(new.to_owned());
        }
        for row in rows {
            if group(row) == old {
                row["group"] = json!(new)
            }
        }
        Ok(())
    }
}

// A group rename can touch several volumes. Preflight all profiles before
// publishing intent, then finish interrupted writes by identity. Never store
// profile paths or copies of unrelated profile settings in the journal.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    layout: Layout,
    pending: BTreeMap<String, Change>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    workspace: String,
    from: String,
    to: String,
}

impl Settings {
    const LIMIT: u64 = 16 << 20;

    fn load(path: &Path) -> io::Result<Self> {
        match catalog::read_settings(path, Self::LIMIT) {
            Ok(data) => Ok(serde_json::from_str(&data)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        let data = serde_json::to_vec_pretty(self)?;
        if data.len() as u64 > Self::LIMIT {
            return Err(Error::other("Sidebar settings too large"));
        }
        atomic(path, &data)
    }
}

fn targets(settings: &Settings) -> io::Result<Vec<(Access, Profile)>> {
    let registry = catalog::Registry::load()?;
    let mut paths = BTreeMap::new();
    for root in registry.roots()? {
        let Ok(path) = profile::resolve(&root) else {
            continue;
        };
        let Ok(p) = registry.checked(&path) else {
            continue;
        };
        if settings.pending.contains_key(&p.id) && paths.insert(p.id, path).is_some() {
            return Err(Error::other(
                "More than one profile matches a pending category change",
            ));
        }
    }
    let mut result = vec![];
    for (id, change) in &settings.pending {
        let path = paths.get(id).ok_or_else(|| {
            Error::other("Reconnect the affected profile before finishing category changes")
        })?;
        if !change.to.is_empty() {
            check_name(&change.to)?;
        }
        let workspace = Container::reopen(path)?;
        if workspace.name() != change.workspace {
            return Err(Error::other(
                "Restore the original profile workspace before finishing category changes",
            ));
        }
        let guard = Access::lock(path)?;
        let mut current = registry.checked(path)?;
        if &current.id != id
            || (current.group != change.from && current.group != change.to)
            || Container::reopen(path)?.name() != change.workspace
        {
            return Err(Error::other(
                "Category changed outside this operation. Review the affected profile.",
            ));
        }
        if current.group != change.to {
            current.group.clone_from(&change.to);
            result.push((guard, current));
        }
    }
    Ok(result)
}
fn commit(path: &Path, settings: &mut Settings) -> io::Result<()> {
    if !settings.pending.is_empty() {
        let locked = targets(settings)?;
        settings.save(path)?;
        for (access, p) in &locked {
            p.write(&access.root)?;
        }
        settings.pending.clear();
    }
    settings.save(path)
}

pub(crate) fn catalog(
    change: Option<(Option<u64>, Edit)>,
    quick: bool,
    job: &crate::Job,
) -> io::Result<Value> {
    let dir = catalog::settings()?;
    let path = dir.join("sidebar.json");
    // Read a published snapshot without waiting for another client. A damaged
    // layout cannot hide active games or justify overwriting user settings.
    let mut state = Settings::default();
    let mut _guard = None;
    let loaded = (|| -> io::Result<()> {
        if change.is_none() {
            state = Settings::load(&path)?;
            if state.pending.is_empty() {
                return Ok(());
            }
        }
        _guard = Some(catalog::settings_lock("sidebar.lock")?);
        state = Settings::load(&path)?;
        if !state.pending.is_empty() {
            commit(&path, &mut state)?;
        }
        Ok(())
    })();
    let mut warning = None;
    if let Err(e) = loaded {
        if change.is_some() {
            return Err(e);
        }
        warning = Some(format!("Could not restore sidebar settings: {e}"));
    }
    let mut result = catalog::list(change.is_some(), quick, job)?;
    if let Some(message) = warning {
        result["issues"]
            .as_array_mut()
            .unwrap()
            .push(json!(message));
    }
    let issues = !result["issues"].as_array().is_none_or(Vec::is_empty);
    let unavailable = result["offline"].as_array().unwrap().clone();
    let rows = result["profiles"].as_array_mut().unwrap();
    let available = rows.len();
    rows.extend(unavailable);
    state.layout.reconcile(rows);
    rows.truncate(available);
    if let Some((expect, edit)) = change {
        if expect.is_some_and(|value| value != state.layout.revision(rows)) {
            return Err(Error::other(
                "The profile list changed. Review the new order and try again.",
            ));
        }
        if issues && matches!(edit, Edit::Rename { .. } | Edit::Delete { .. }) {
            return Err(Error::other(
                "Resolve unavailable profiles before editing this category",
            ));
        }
        let original: BTreeMap<_, _> = rows
            .iter()
            .map(|p| (id(p).to_owned(), group(p).to_owned()))
            .collect();
        if original.len() != rows.len() {
            return Err(Error::other(
                "Duplicate profile IDs. Resolve them before organizing profiles.",
            ));
        }
        state.layout.edit(rows, edit)?;
        for p in rows.iter() {
            let old = &original[id(p)];
            if old != group(p) {
                state.pending.insert(
                    id(p).into(),
                    Change {
                        workspace: p["workspace"].as_str().unwrap().into(),
                        from: old.clone(),
                        to: group(p).into(),
                    },
                );
            }
        }
        commit(&path, &mut state)?;
    }
    let revision = state.layout.revision(rows);
    result["layout"] = json!(state.layout);
    result["revision"] = json!(revision);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordering_online_profiles_preserves_disconnected_slots() -> io::Result<()> {
        let mut rows = vec![json!({"id":"a"}), json!({"id":"b"}), json!({"id":"c"})];
        let mut layout = Layout::default();
        layout.reconcile(&rows);
        rows.remove(1);
        layout.edit(
            &mut rows,
            Edit::Move {
                source: "c".into(),
                target: "a".into(),
                after: false,
            },
        )?;
        assert_eq!(layout.order, ["c", "b", "a"]);
        Ok(())
    }

    #[test]
    fn manual_order_preserves_automatic_order_and_moves_groups() -> io::Result<()> {
        let mut rows = vec![
            json!({"id":"a", "name":"Z", "group":"One"}),
            json!({"id":"b", "name":"X", "group":"One", "favorite":true}),
            json!({"id":"c", "name":"Y", "group":"Two"}),
        ];
        let mut layout = Layout::default();
        layout.reconcile(&rows);
        assert_eq!(layout.buckets(&rows)[0], [1, 0]);
        layout.edit(&mut rows, Edit::Collapse { name: "One".into() })?;
        layout.edit(
            &mut rows,
            Edit::Move {
                source: "c".into(),
                target: "b".into(),
                after: true,
            },
        )?;
        assert_eq!(layout.sort, Sort::Manual);
        assert_eq!(layout.buckets(&rows)[0], [1, 2, 0]);
        assert!(layout.collapsed.is_empty());
        layout.edit(
            &mut rows,
            Edit::Move {
                source: "@One".into(),
                target: "@Two".into(),
                after: true,
            },
        )?;
        layout.edit(
            &mut rows,
            Edit::Rename {
                name: "One".into(),
                new_name: "Campaigns".into(),
            },
        )?;
        assert_eq!(layout.groups, ["Two", "Campaigns", ""]);
        let mut restored: Layout = serde_json::from_value(json!(layout))?;
        restored.reconcile(&rows);
        assert_eq!(restored.buckets(&rows)[1], [1, 2, 0]);
        restored.edit(
            &mut rows,
            Edit::Delete {
                name: "Campaigns".into(),
            },
        )?;
        assert!(rows.iter().all(|p| group(p).is_empty()));
        assert_eq!(restored.buckets(&rows)[1], [1, 2, 0]);
        Ok(())
    }
}
