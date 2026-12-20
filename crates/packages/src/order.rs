//! Hard dependencies have already passed eligibility checks in the catalog.
//! At each softer tier remove every edge inside a cycle introduced by that tier.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub after: String,
}
impl Rule {
    fn check(&self) -> io::Result<()> {
        id(&self.id)?;
        id(&self.after)?;
        if self.id == self.after {
            return Err(invalid("Cannot load a package after itself"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum RuleSource {
    Dependency,
    Author,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RuleState {
    Applied,
    Superseded,
    Inactive,
    Cycle,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleStatus {
    pub rule: Rule,
    pub source: RuleSource,
    pub state: RuleState,
}
impl std::fmt::Display for RuleStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let note = match self.state {
            RuleState::Applied => "applied",
            RuleState::Superseded => "superseded by content priority",
            RuleState::Inactive => "inactive package",
            RuleState::Cycle => "ignored to prevent a cycle",
        };
        write!(
            f,
            "{:?}: {} after {} ({note})",
            self.source, self.rule.id, self.rule.after
        )
    }
}

type Edges = Vec<BTreeSet<usize>>;
// Iterative Kosaraju pass, including long chains from untrusted manifests.
fn components(edges: &Edges) -> Vec<usize> {
    let n = edges.len();
    let mut reverse = vec![Vec::new(); n];
    let mut done = Vec::with_capacity(n);
    let mut seen = vec![false; n];
    for (i, targets) in edges.iter().enumerate() {
        for &j in targets {
            reverse[j].push(i);
        }
        let mut stack = vec![(i, false)];
        while let Some((v, exit)) = stack.pop() {
            if exit {
                done.push(v)
            } else if !std::mem::replace(&mut seen[v], true) {
                stack.push((v, true));
                stack.extend(edges[v].iter().map(|&w| (w, false)));
            }
        }
    }
    let mut group = vec![usize::MAX; n];
    for v in done.into_iter().rev() {
        if group[v] != usize::MAX {
            continue;
        }
        let mut stack = vec![v];
        while let Some(w) = stack.pop() {
            if group[w] == usize::MAX {
                group[w] = v;
                stack.extend(&reverse[w]);
            }
        }
    }
    group
}

pub(super) fn ranked(view: &mut Catalog, priority: &[String]) -> io::Result<()> {
    let mut packages = std::mem::take(&mut view.packages);
    let ranks = priority
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect::<BTreeMap<_, _>>();
    let rank = |p: &Package| {
        ranks
            .get(p.manifest.id.as_str())
            .copied()
            .unwrap_or(usize::MAX)
    };
    packages.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.manifest.id.cmp(&b.manifest.id))
    });
    let index: BTreeMap<_, _> = packages
        .iter()
        .enumerate()
        .map(|(i, p)| (p.manifest.id.as_str(), i))
        .collect();
    let mut edges = vec![BTreeSet::new(); packages.len()];
    let mut hints = BTreeSet::new();
    view.rules.clear();
    for (i, p) in packages.iter().enumerate() {
        let m = &p.manifest;
        for dep in m.required_packages(&view.contracts) {
            let &j = index
                .get(dep)
                .ok_or_else(|| invalid("Missing active dependency"))?;
            edges[j].insert(i);
            view.rules.push(RuleStatus {
                rule: Rule {
                    id: m.id.clone(),
                    after: dep.to_owned(),
                },
                source: RuleSource::Dependency,
                state: RuleState::Applied,
            });
        }
        for after in &m.load_after {
            hints.insert(Rule {
                id: m.id.clone(),
                after: after.clone(),
            });
        }
        for before in &m.load_before {
            hints.insert(Rule {
                id: before.clone(),
                after: m.id.clone(),
            });
        }
    }
    let mut candidate = edges.clone();
    let mut additions = Vec::new();
    for rule in hints {
        rule.check()?;
        let state = if let (Some(&from), Some(&to)) =
            (index.get(rule.after.as_str()), index.get(rule.id.as_str()))
        {
            if from > to
                && ranks.contains_key(rule.after.as_str())
                && ranks.contains_key(rule.id.as_str())
            {
                RuleState::Superseded
            } else {
                candidate[from].insert(to);
                additions.push((from, to, rule));
                continue;
            }
        } else {
            RuleState::Inactive
        };
        view.rules.push(RuleStatus {
            rule,
            source: RuleSource::Author,
            state,
        });
    }
    if !additions.is_empty() {
        let groups = components(&candidate);
        for (from, to, rule) in additions {
            let state = if groups[from] == groups[to] && !edges[from].contains(&to) {
                RuleState::Cycle
            } else {
                edges[from].insert(to);
                RuleState::Applied
            };
            view.rules.push(RuleStatus {
                rule,
                source: RuleSource::Author,
                state,
            });
        }
    }
    // Content priority breaks ties only among packages ready to initialize.
    let mut counts = vec![0usize; packages.len()];
    for &target in edges.iter().flatten() {
        counts[target] += 1;
    }
    let mut ready: BTreeSet<_> = (0..packages.len()).filter(|&i| counts[i] == 0).collect();
    let mut pool: Vec<_> = packages.into_iter().map(Some).collect();
    while let Some(i) = ready.pop_first() {
        view.packages
            .push(pool[i].take().ok_or_else(|| invalid("Repeated package"))?);
        for &next in &edges[i] {
            counts[next] -= 1;
            if counts[next] == 0 {
                ready.insert(next);
            }
        }
    }
    if view.packages.len() != pool.len() {
        return Err(invalid("Unresolved hard dependency cycle"));
    }
    Ok(())
}
