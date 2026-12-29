//! Apply a stopped profile's save selection without replacing personal data.
//! The workspace and view leases cover planning, publication and recovery.
use super::*;
use gatekit_packages::storage::{Activation, Adoption};
use gatekit_session::{
    packages as pkg,
    publication::{closed_artifact, publish_private, remove_artifact},
};
use serde::{Deserialize, Serialize};
use std::{fs::File, path::PathBuf};

const JOURNAL: &str = "GateKit/restore.pending";
const MAX_DOCUMENT: u64 = 16 << 20;
const MAX_JOURNAL: u64 = 96 << 20;
type Documents = [Option<String>; 3];

fn paths(root: &Path) -> [PathBuf; 3] {
    let state = root.join("GateKit/Player");
    [
        state.join(pkg::SELECTION),
        state.join(pkg::CHOICES),
        root.join("GateKit/BG3Mods/selection.json"),
    ]
}

fn read_text(file: &mut File, limit: u64) -> io::Result<String> {
    if file.metadata()?.len() > limit {
        return Err(fail("Restore document exceeds its budget"));
    }
    let mut text = String::new();
    file.take(limit).read_to_string(&mut text)?;
    Ok(text)
}

fn current(path: &Path) -> io::Result<Option<String>> {
    let dir = path
        .parent()
        .ok_or_else(|| fail("Missing selection folder"))?;
    if !dir.try_exists()? {
        return Ok(None);
    }
    let _hold = hold_route(dir)?;
    let mut file = match pin(path, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    validate_private_handle(&file, path)?;
    read_text(&mut file, MAX_DOCUMENT).map(Some)
}

fn documents(root: &Path) -> io::Result<Documents> {
    let [a, b, c] = paths(root);
    Ok([current(&a)?, current(&b)?, current(&c)?])
}

fn hashes(data: &Documents) -> Documents {
    data.each_ref().map(|s| {
        s.as_ref()
            .map(|s| format!("{:x}", Sha256::digest(s.as_bytes())))
    })
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Journal {
    profile: String,
    before: Documents,
    after_hashes: Documents,
}

fn publish(path: &Path, before: &Option<String>, next: &Option<String>) -> io::Result<()> {
    if before == next {
        return Ok(());
    }
    if let Some(value) = next {
        publish_private(path, None, value.as_bytes(), before.is_some(), || {
            if &current(path)? != before {
                return Err(fail("Configuration changed during restoration"));
            }
            Ok(())
        })
    } else {
        let mut file =
            closed_artifact(path).ok_or_else(|| fail("Cannot retire staged settings"))?;
        if Some(read_text(&mut file, MAX_DOCUMENT)?) != *before {
            return Err(fail("Configuration changed during recovery"));
        }
        remove_artifact(file).map(drop)
    }
}

/// Called under exclusive profile leases. Only undo an interrupted group
/// whose documents all still match either the original or staged bytes.
pub(crate) fn recover(root: &Path) -> io::Result<()> {
    finish(root, None)
}

fn finish(root: &Path, expected: Option<&Journal>) -> io::Result<()> {
    let path = root.join(JOURNAL);
    if !path.try_exists()? {
        if expected.is_some() {
            return Err(fail("Restore journal disappeared before verification"));
        }
        return Ok(());
    }
    let _hold = hold_route(&root.join("GateKit"))?;
    let mut file =
        closed_artifact(&path).ok_or_else(|| fail("Restore journal is busy or unsafe"))?;
    let journal: Journal = serde_json::from_str(&read_text(&mut file, MAX_JOURNAL)?)?;
    if journal.profile != gatekit_session::inspector_profile_id(root)? {
        return Err(fail("Restore journal belongs to a different workspace"));
    }
    if expected.is_some_and(|intent| intent != &journal) {
        return Err(fail("Restore journal changed before verification"));
    }
    let _player = hold_route(&root.join("GateKit/Player"))?;
    let _mods = hold_route(&root.join("GateKit/BG3Mods"))?;
    let now = documents(root)?;
    let actual = hashes(&now);
    if actual != journal.after_hashes {
        for i in 0..3 {
            if now[i] != journal.before[i] && actual[i] != journal.after_hashes[i] {
                return Err(fail(
                    "Configuration changed outside the interrupted restoration",
                ));
            }
        }
        for (i, path) in paths(root).iter().enumerate().rev() {
            publish(path, &now[i], &journal.before[i])?;
        }
    }
    remove_artifact(file)?;
    if expected.is_some() && actual != journal.after_hashes {
        return Err(fail(
            "Configuration changed and restoration was rolled back",
        ));
    }
    Ok(())
}

fn commit(root: &Path, before: Documents, next: Documents) -> io::Result<()> {
    if next == before {
        return Ok(());
    }
    for (i, text) in next.iter().enumerate() {
        let limit = if i < 2 {
            4 << 20
        } else {
            MAX_DOCUMENT as usize
        };
        if text.as_ref().is_some_and(|s| s.len() > limit) {
            return Err(fail("Restored configuration exceeds its budget"));
        }
    }
    let home = pkg::directory(root, "GateKit")?;
    let _player = hold_route(&pkg::directory(&home, "Player")?)?;
    let _mods = hold_route(&pkg::directory(&home, "BG3Mods")?)?;
    let journal = Journal {
        profile: gatekit_session::inspector_profile_id(root)?,
        before,
        after_hashes: hashes(&next),
    };
    let bytes = serde_json::to_vec(&journal)?;
    if bytes.len() as u64 > MAX_JOURNAL {
        return Err(fail("Restore journal exceeds its budget"));
    }
    publish_private(&root.join(JOURNAL), None, &bytes, false, || Ok(()))?;
    for (i, path) in paths(root).iter().enumerate() {
        if let Err(e) = publish(path, &journal.before[i], &next[i]) {
            recover(root)?;
            return Err(e);
        }
    }
    finish(root, Some(&journal))
}

fn plan(
    root: &Path,
    player: &Path,
    slot: &str,
    expected: Option<&str>,
    apply: bool,
    build: Option<u32>,
) -> io::Result<Value> {
    if root.join(JOURNAL).try_exists()? {
        return Err(fail(
            "Interrupted restoration needs an exclusive profile lease",
        ));
    }
    archive(player, slot, |source, nodes, sha| {
        if expected.is_some_and(|s| s != sha) {
            return Err(fail("Save revision changed since preview"));
        }
        let before = documents(root)?;
        let mut next = before.clone();
        let modules = mods::saved_modules(nodes)?;
        let saved = envelope(&source.read_bounded("Globals.lsf", 64 << 20)?)?;
        let snapshot = saved.as_ref().map(|e| &e.snapshot);
        let packages = snapshot.and_then(|s| s.packages.as_deref());
        let mods = root.join("GateKitMods");
        let state = root.join("GateKit/Player");
        let catalog = crate::packages::catalog(&mods, &state, build)?;
        let original = pkg::selection(&state)?;
        let mut selection = original.clone();
        let original_choices = pkg::choices(&state)?;
        let mut choices = Vec::new();
        let mut issues = Vec::new();
        let mut wanted = Vec::new();
        if let Some(snapshot) = snapshot {
            for (schema, adoption) in &snapshot.reloads {
                if *adoption == Adoption::Unknown {
                    issues.push(format!("Resource reload was not confirmed for {schema}"));
                }
            }
        }
        if modules.is_none() {
            issues.push("No native module list was recorded".to_string());
        } else if let Some(declared) = snapshot.and_then(|s| s.modules.as_deref()) {
            let recorded = modules.as_deref().map(saves::modules::observed);
            if let saves::modules::Comparison::Different { index } =
                saves::modules::compare(Some(declared), recorded.as_deref())
            {
                issues.push(format!(
                    "Host and BG3 module declarations differ at position {}. Using the archive's native requirements.",
                    index + 1
                ));
            }
        }
        if let Some(packages) = packages {
            if let Some(snapshot) = snapshot {
                match build {
                    None => {
                        issues.push("Cannot compare the save with an unknown game build".into())
                    }
                    Some(id) if snapshot.build != id.to_string() => {
                        issues.push("The game build differs".into())
                    }
                    _ => {}
                }
            }
            for item in packages {
                if item.activation != Activation::Active {
                    issues.push(format!("{} was not confirmed active", item.id));
                    continue;
                }
                let mut matches = catalog
                    .packages
                    .iter()
                    .chain(catalog.disabled.iter().filter_map(|d| d.package.as_ref()))
                    .filter(|p| p.manifest.id == item.id);
                let Some(package) = matches.next() else {
                    issues.push(format!("Missing package {}", item.id));
                    continue;
                };
                if matches.next().is_some() {
                    issues.push(format!("Duplicate package {}", item.id));
                    continue;
                }
                let index = pkg::index(package)?;
                let variant = if index.variant.is_empty() {
                    "default"
                } else {
                    &index.variant
                };
                if variant != item.variant {
                    issues.push(format!("Different variant for {}", item.id));
                    continue;
                }
                if package.sha256 != item.sha256 || package.manifest.version != item.version {
                    issues.push(format!("Different build for {}", item.id));
                    continue;
                }
                if let Some(physical) = snapshot.and_then(|s| s.physical.as_deref())
                    && !physical.contains(&crate::content::physical_package(package)?)
                {
                    issues.push(format!("Different native projection for {}", item.id));
                    continue;
                }
                let schemas = index
                    .schemas
                    .iter()
                    .map(|s| Ok((s.id.clone(), s.digest()?)))
                    .collect::<io::Result<std::collections::BTreeMap<_, _>>>()?;
                if schemas != item.schemas {
                    issues.push(format!("Different schemas for {}", item.id));
                    continue;
                }
                if !item.options.is_empty() {
                    issues.push(format!("Verify options for {}", item.id));
                }
                selection.insert(item.id.clone(), true);
                wanted.push(item.id.clone());
            }
            if issues.is_empty() {
                for active in &catalog.packages {
                    if !wanted.contains(&active.manifest.id) {
                        selection.insert(active.manifest.id.clone(), false);
                    }
                }
            }
        } else {
            issues.push("No confirmed package selection. Kept current packages.".into());
        }
        let proposed = pkg::projected(
            &mods,
            build,
            selection.clone(),
            &wanted,
            None,
            crate::packages::discovered(&mods)?,
        )?;
        let mut restored = Vec::new();
        for id in &wanted {
            if proposed.packages.iter().any(|p| &p.manifest.id == id) {
                restored.push(id.clone());
            } else {
                issues.push(format!("Package {id} has unresolved requirements"));
            }
        }
        if !proposed
            .packages
            .iter()
            .map(|p| &p.manifest.id)
            .eq(&restored)
        {
            issues.push("Resolved package order differs from the saved selection".into());
        }
        let physical = snapshot.and_then(|s| s.physical.as_deref());
        let project = |issues: &mut Vec<String>| {
            crate::content::restore_content(
                root,
                &catalog,
                modules.as_deref(),
                physical,
                &restored,
                issues,
            )
        };
        let mut content = project(&mut issues)?;
        let full_queue = issues.is_empty();
        if let Some(snapshot) = snapshot
            && !snapshot.decisions.is_empty()
        {
            let indexes = proposed
                .packages
                .iter()
                .map(pkg::index)
                .collect::<io::Result<Vec<_>>>()?;
            let decisions = snapshot
                .decisions
                .iter()
                .filter(|d| {
                    snapshot.reloads.get(&d.choice.record.schema) != Some(&Adoption::Unknown)
                })
                .collect::<Vec<_>>();
            let candidates = decisions
                .iter()
                .map(|d| d.choice.clone())
                .collect::<Vec<_>>();
            let resolve = || {
                let inputs = content.inputs(&proposed.packages)?;
                let (indexes, projection) = crate::resources::static_inputs(
                    root,
                    inputs,
                    &proposed.packages,
                    indexes,
                    &candidates,
                )?;
                match projection {
                    Some(native) => Ok(native.finish(indexes, &candidates)?.resolution),
                    None => gatekit_packages::resources::resolve(&indexes, &candidates),
                }
            };
            match resolve() {
                Ok(resolution) => {
                    for (d, saved) in candidates.into_iter().zip(decisions) {
                        if resolution.stale.contains(&d) {
                            issues.push(format!("Stale field choice for {}", d.record.id));
                            continue;
                        }
                        let result = resolution.explain(&d.record, &d.path)?.result;
                        if serde_json::to_string(&result)? != saved.result {
                            issues.push(format!("Field result changed for {}", d.record.id));
                            continue;
                        }
                        choices.push(d);
                    }
                }
                Err(e) => issues.push(format!("Resource choices unavailable. {e}")),
            }
        }
        // Native requirements and field comparisons can reveal a partial
        // restore after package resolution. Keep unrelated profile choices
        // in every partial case, including explicitly disabled packages.
        let mut applied_choices = choices.len();
        if !issues.is_empty() {
            // A newly rejected decision makes the restore partial. Replan
            // without disabling unrelated imports or replacing their order.
            let changed_queue = if full_queue {
                let partial = project(&mut issues)?;
                let changed = !partial.same_selection(&content);
                content = partial;
                changed
            } else {
                false
            };
            let mut partial = original.clone();
            for id in &restored {
                partial.insert(id.clone(), true);
            }
            if (changed_queue || partial != selection) && applied_choices > 0 {
                issues.push(
                    "Retained other packages. Review field choices in the resulting queue.".into(),
                );
                applied_choices = 0;
                choices.clear();
            }
            let mut retained = original_choices.clone();
            for d in choices {
                retained.retain(|c| c.record != d.record || c.path != d.path);
                retained.push(d);
            }
            choices = retained;
            selection = partial;
        }
        if selection != original {
            next[0] = Some(serde_json::to_string_pretty(&selection)?);
        }
        // A complete restore also replaces an obsolete choice with no choice.
        if choices != original_choices {
            next[1] = Some(serde_json::to_string_pretty(&choices)?);
        }
        if modules.is_some() || !restored.is_empty() || physical.is_some() {
            next[2] = Some(content.document()?);
        }
        if apply {
            commit(root, before, next)?;
        }
        Ok(
            json!({"slot":slot,"sha256":sha,"target":root,"applied":apply,"partial":!issues.is_empty(),"issues":issues,
            "packages":restored,"modules":content.modules,"physical":physical,"decisions":applied_choices,"backup":null,
            "warning":"Restoring installed content cannot recreate objects already lost from a save."}),
        )
    })
}

pub fn preview(root: &Path, slot: &str) -> io::Result<Value> {
    mods::inspect(root, |root, player| {
        plan(
            root,
            player,
            slot,
            None,
            false,
            crate::installation::profile_build(root)?,
        )
    })
}

/// An explicit apply may need to recover a prior transaction before
/// validating the source for a backup or a new destination.
pub fn prepare(root: &Path, slot: &str) -> io::Result<Value> {
    let access = profiles::Access::lock(root)?;
    plan(
        &access.root,
        &access.player,
        slot,
        None,
        false,
        crate::installation::profile_build(&access.root)?,
    )
}

/// Creating the destination can take long enough for the source slot to
/// change. Keep the reviewed archive and its route pinned through transfer.
pub fn copy(
    root: &Path,
    slot: &str,
    destination: &Path,
    revision: &str,
    step: crate::content::Step<'_>,
) -> io::Result<Value> {
    let _source = mods::inspect(root, |_, player| {
        let folder = saves::SaveSource::new(player)?.slot(slot)?;
        let route = hold_route(&folder)?;
        let path = saves::archive_path(&folder)?;
        let mut file = pin(&path, false)?;
        validate_private_handle(&file, &path)?;
        if format!("{:x}", saves::archive_digest(&mut file)?) != revision {
            return Err(fail("Save revision changed since preview"));
        }
        Ok((route, file))
    })?;
    crate::content::copy(root, slot, destination, step)
}

pub fn apply(root: &Path, slot: &str, revision: &str) -> io::Result<Value> {
    let access = profiles::Access::lock(root)?;
    plan(
        &access.root,
        &access.player,
        slot,
        Some(revision),
        true,
        crate::installation::profile_build(&access.root)?,
    )
}

/// Exercise full restoration with a synthetic build on the inert content fixture.
#[cfg(test)]
pub(crate) mod fixture {
    pub(crate) use super::copy;
    use super::*;

    pub(crate) fn preview(root: &Path, slot: &str) -> io::Result<Value> {
        mods::inspect(root, |root, player| {
            plan(
                root,
                player,
                slot,
                None,
                false,
                Some(gatekit_session::BUILD),
            )
        })
    }

    pub(crate) fn apply(root: &Path, slot: &str, revision: &str) -> io::Result<Value> {
        let access = profiles::Access::lock(root)?;
        plan(
            &access.root,
            &access.player,
            slot,
            Some(revision),
            true,
            Some(gatekit_session::BUILD),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_retry_recovers_before_planning_but_preview_never_writes() -> io::Result<()> {
        crate::content::tests::fixture(|_, root, _| {
            std::fs::create_dir_all(root.join("GateKit/Player"))?;
            std::fs::create_dir_all(root.join("GateKit/BG3Mods"))?;
            let before = documents(root)?;
            let next = [
                Some(r#"{"vendor/package":true}"#.into()),
                Some("[]".into()),
                None,
            ];
            let journal = Journal {
                profile: gatekit_session::inspector_profile_id(root)?,
                before: before.clone(),
                after_hashes: hashes(&next),
            };
            gatekit_session::publication::write_json(&root.join(JOURNAL), &journal)?;
            std::fs::write(&paths(root)[0], next[0].as_ref().unwrap())?;
            assert!(preview(root, "Missing").is_err());
            assert!(root.join(JOURNAL).try_exists()?);
            assert_eq!(documents(root)?[0], next[0]);
            // Even a vanished slot must not strand the previous transaction.
            assert!(prepare(root, "Missing").is_err());
            if root.join(JOURNAL).try_exists()? || documents(root)? != before {
                return Err(fail("Apply retry did not recover the previous transaction"));
            }
            Ok(())
        })
    }

    #[test]
    fn interrupted_restore_recovers_only_known_selection_bytes() -> io::Result<()> {
        let target = std::env::current_exe()?;
        let parent = target.parent().unwrap();
        let root = parent.join(gatekit_session::publication::unique()?);
        std::fs::create_dir(&root)?;
        let test = (|| {
            std::fs::write(root.join("workspace.id"), "abcd-1234")?;
            std::fs::create_dir_all(root.join("GateKit/Player"))?;
            std::fs::create_dir_all(root.join("GateKit/BG3Mods"))?;
            let before: Documents = [Some("{}".into()), None, None];
            let next: Documents = [
                Some(r#"{"vendor/package":true}"#.into()),
                Some("[]".into()),
                None,
            ];
            let [first, second, _] = paths(&root);
            let journal = Journal {
                profile: "abcd-1234".into(),
                before: before.clone(),
                after_hashes: hashes(&next),
            };
            let stage = || gatekit_session::publication::write_json(&root.join(JOURNAL), &journal);
            stage()?;
            std::fs::write(&first, next[0].as_ref().unwrap())?;
            assert!(finish(&root, Some(&journal)).is_err());
            assert_eq!(documents(&root)?, before);
            assert!(!root.join(JOURNAL).try_exists()?);
            assert!(finish(&root, Some(&journal)).is_err());
            stage()?;
            std::fs::write(&first, next[0].as_ref().unwrap())?;
            recover(&root)?;
            assert_eq!(documents(&root)?, before);
            stage()?;
            std::fs::write(&first, next[0].as_ref().unwrap())?;
            std::fs::write(&second, "external")?;
            assert!(recover(&root).is_err());
            assert_eq!(std::fs::read_to_string(&second)?, "external");
            std::fs::write(&second, next[1].as_ref().unwrap())?;
            finish(&root, Some(&journal))?;
            assert_eq!(documents(&root)?, next);
            assert!(!root.join(JOURNAL).try_exists()?);
            Ok(())
        })();
        crate::validate_tree(&root, true)?;
        assert_eq!(
            root.canonicalize()?.parent(),
            Some(parent.canonicalize()?.as_path())
        );
        std::fs::remove_dir_all(root)?;
        test
    }
}
