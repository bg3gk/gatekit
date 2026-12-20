//! A private loose destination can have exactly one physical file. Only known
//! asset types participate in the queue. Other collisions stay with the journal.
use super::*;

#[cfg(test)]
mod tests;

const ICON_LIMIT: usize = 32 << 20;
const ICON_BUDGET: usize = 128 << 20;

#[cfg(test)]
use gatekit_packages::changes::compatible;
use gatekit_packages::changes::kind;

struct Provider {
    target: String,
    path: PathBuf,
    source: String,
    position: usize,
    declared: Option<Kind>,
    packed: bool,
}

impl Provider {
    fn gatekit(&self) -> bool {
        self.source.starts_with("gatekit:")
    }
}

fn hud_asset(target: &str) -> bool {
    let Some((_, tail)) = target
        .strip_prefix("data/public/")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    (tail.starts_with("gui/assets/") || tail.starts_with("gui/assetslowres/"))
        && tail.ends_with(".dds")
}

impl Resolution<'_> {
    pub fn has_icons(&self) -> bool {
        self.assets.targets.keys().any(|target| hud_asset(target))
    }

    pub fn incomplete_icons(&mut self, error: &io::Error) {
        self.assets.scan_error = Some(error.to_string());
    }

    pub fn icon_collisions(&self) -> impl Iterator<Item = &str> {
        self.assets
            .targets
            .iter()
            .filter(|(_, steps)| self.assets.scan_error.is_none() && steps.iter().any(|s| s.packed))
            .map(|(target, _)| target.as_str())
    }

    /// Read directories only when the profile actually replaces a HUD icon.
    /// A package archive alone is left to the game.
    pub(in crate::content) fn match_icons(
        &mut self,
        path: &Path,
        owner: impl Fn(&str, &[(String, modules::Module)]) -> Option<(String, usize)>,
    ) -> io::Result<()> {
        let mut archive = Archive::open(path)?;
        let mut matches = Vec::new();
        for member in archive.names() {
            if !member
                .get(..7)
                .is_some_and(|v| v.eq_ignore_ascii_case("Public/"))
            {
                continue;
            }
            let target = format!("Data/{member}");
            let key = target.to_lowercase();
            if hud_asset(&key) && self.assets.targets.contains_key(&key) {
                matches.push((key, target));
            }
        }
        if matches.is_empty() {
            return Ok(());
        }
        let modules = native::owners(&mut archive)?;
        for (key, target) in matches {
            let folder = target.split('/').nth(2).unwrap_or_default();
            let Some((source, position)) = owner(folder, &modules) else {
                continue;
            };
            let steps = self.assets.targets.get_mut(&key).unwrap();
            let at = steps.partition_point(|s| s.position <= position);
            steps.insert(
                at,
                Provider {
                    target,
                    path: path.to_owned(),
                    source,
                    position,
                    declared: Some(Kind::Icon),
                    packed: true,
                },
            );
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Assets {
    targets: BTreeMap<String, Vec<Provider>>,
    scan_error: Option<String>,
}

fn winner(steps: &[Provider]) -> io::Result<&Provider> {
    // Keep duplicate members in the history. A bad destination must not stop
    // discovery of the remaining providers or pick an arbitrary first entry.
    if let Some(pair) = steps
        .windows(2)
        .find(|pair| pair[0].packed && pair[1].packed && pair[0].path == pair[1].path)
    {
        return Err(fail(&format!(
            "Ambiguous icon path in archive: {}",
            pair[0].target
        )));
    }
    // BG3 resolves a loose HUD texture ahead of the same member in a PAK.
    // Only a GateKit contribution opts this destination into mixed ordering.
    if !steps.iter().any(Provider::gatekit) && steps.iter().any(|s| s.packed) {
        let mut loose = steps.iter().filter(|s| !s.packed).rev();
        let last = loose
            .next()
            .ok_or_else(|| fail("Missing loose icon provider"))?;
        if loose.any(|s| s.position == 0 || s.position == last.position || s.target != last.target)
        {
            return Err(fail(&format!(
                "Ambiguous loose asset provider for {}",
                last.target
            )));
        }
        return Ok(last);
    }
    let last = steps.last().unwrap();
    if steps.len() > 1 {
        if steps[0].position == 0 || steps.windows(2).any(|w| w[0].position == w[1].position) {
            return Err(fail(&format!(
                "Ambiguous asset provider for {}",
                last.target
            )));
        }
        if steps.iter().any(|s| s.target != last.target) {
            return Err(fail(&format!(
                "Ambiguous destination spelling for {}",
                last.target
            )));
        }
    }
    Ok(last)
}

impl Assets {
    pub fn insert(
        &mut self,
        target: &str,
        path: PathBuf,
        source: String,
        position: usize,
        declared: Option<Kind>,
    ) {
        let steps = self.targets.entry(target.to_lowercase()).or_default();
        let at = steps.partition_point(|s| s.position <= position);
        steps.insert(
            at,
            Provider {
                target: target.into(),
                path,
                source,
                position,
                declared,
                packed: false,
            },
        );
    }

    fn packed_icons(&self) -> BTreeMap<&Path, Vec<&str>> {
        let mut selected = BTreeMap::<&Path, Vec<&str>>::new();
        for steps in self.targets.values() {
            if let Ok(last) = winner(steps)
                && last.packed
            {
                selected.entry(&last.path).or_default().push(&last.target);
            }
        }
        selected
    }

    // Check the same packed and expanded sizes, in the same order as publish.
    // Reading the archive directory suffices. No DDS data is decoded here.
    fn size_errors(&self) -> BTreeMap<&str, String> {
        let mut errors = BTreeMap::new();
        let mut budget = ICON_BUDGET;
        for (path, targets) in self.packed_icons() {
            let archive = Archive::open(path);
            for target in targets {
                let member = target.strip_prefix("Data/").unwrap();
                let size = match &archive {
                    Ok(a) => a.member_size(member, budget.min(ICON_LIMIT)),
                    Err(e) => Err(fail(&e.to_string())),
                };
                match size {
                    Ok(n) => budget -= n,
                    Err(error) => {
                        errors.insert(target, error.to_string());
                    }
                }
            }
        }
        errors
    }

    pub fn preview(&self) -> impl Iterator<Item = Value> + '_ {
        let errors = self.size_errors();
        self.targets
            .iter()
            .filter(|(key, steps)| {
                steps.len() > 1
                    || steps[0].declared.is_some()
                    || (self.scan_error.is_some() && hud_asset(key))
            })
            .map(move |(key, steps)| {
                let target = &steps[0].target;
                let kind = steps
                    .iter()
                    .rev()
                    .find_map(|s| s.declared)
                    .or_else(|| kind(target));
                let history = steps.iter().map(|step| {
                    json!({
                        "position": step.position, "source": step.source, "operation": "Replace",
                        "value": step.path.file_name().unwrap_or_default().to_string_lossy()
                    })
                }).collect::<Vec<_>>();
                let reason =
                    if steps.iter().any(|s| s.packed) && !steps.iter().any(Provider::gatekit) {
                        "native_loose"
                    } else {
                        "last_replacement"
                    };
                let selected =
                    if let Some(error) = self.scan_error.as_deref().filter(|_| hud_asset(key)) {
                        Err(fail(error))
                    } else {
                        winner(steps).and_then(|last| match errors.get(last.target.as_str()) {
                            Some(error) => Err(fail(error)),
                            None => Ok(last),
                        })
                    };
                match selected {
                    Ok(last) => json!({
                        "key": target, "kind": kind, "status": "override", "history": history,
                        "reason_code": reason, "source": last.source,
                        "result": last.path.file_name().unwrap_or_default().to_string_lossy()
                    }),
                    Err(error) => json!({
                        "key": target, "kind": kind, "status": "conflict", "history": history,
                        "reason_code": "invalid_change", "reason": error.to_string(), "source": ""
                    }),
                }
            })
    }

    pub fn publish(
        self,
        files: &mut crate::project::Collect<'_>,
        imported: &mut BTreeSet<String>,
    ) -> io::Result<()> {
        if let Some(error) = &self.scan_error {
            return Err(fail(error));
        }
        for steps in self.targets.values() {
            let last = winner(steps)?;
            if !last.packed {
                files.file(&last.target, last.path.clone())?;
            }
            if !last.gatekit() {
                imported.insert(last.target.clone());
            }
        }
        let mut budget = ICON_BUDGET;
        for (path, targets) in self.packed_icons() {
            let mut archive = Archive::open(path)?;
            for target in targets {
                let member = target.strip_prefix("Data/").unwrap();
                let bytes = archive.read_bounded(member, budget.min(ICON_LIMIT))?;
                budget -= bytes.len();
                files.generated(target, &bytes)?;
            }
        }
        Ok(())
    }
}
