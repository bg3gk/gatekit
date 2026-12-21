//! Keep imported sources in the profile and publish only the enabled selection
//! through the project journal. A project or package may already own a target.
use super::*;
use crate::{
    digest, packages,
    profiles::{self, Access},
    project::{self, component},
    validate_tree,
};
use modules::{Module, builtin};
use serde::{Deserialize, Serialize};

mod installed;
mod native_packages;
mod physical;
pub(crate) use physical::{physical_package, physical_queue};
mod preview;
mod priority;
pub(crate) use preview::compile_content;
pub use priority::{content_list, content_order};
pub(crate) use priority::{forget_package, package_priority, restore_content, stats_inputs};

const HOME: &str = "GateKit/BG3Mods";
const STATE: &str = "selection.json";
const PENDING: &str = "pending.json";
const SETTINGS: &str = "PlayerProfiles/Public/modsettings.lsx";
type Files = BTreeMap<String, String>;

/// The module UUID is already globally unique. Package and import identities
/// carry explicit discriminants so filenames can never shadow either kind.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Identity {
    Module(String),
    Package { package: String },
    Import { import: String },
}

impl Identity {
    fn key(&self) -> String {
        match self {
            Self::Module(id) => format!("bg3:{id}"),
            Self::Package { package } => format!("gatekit:{package}"),
            Self::Import { import } => format!("import:{import}"),
        }
    }
    fn check(&self) -> bool {
        match self {
            Self::Module(id) => valid_uuid(id) && !builtin(id),
            Self::Package { package } => gatekit_sdk::valid_package_id(package),
            Self::Import { import } => component(import).is_ok(),
        }
    }
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    imports: BTreeMap<String, Files>,
    enabled: BTreeSet<String>,
    order: Vec<Identity>,
    disabled: BTreeSet<String>,
}
#[derive(Serialize, Deserialize)]
struct Change {
    id: String,
    files: Files,
}

fn bundle_path(home: &Path, id: &str) -> io::Result<PathBuf> {
    component(id)?;
    Ok(home.join("Imports").join(id))
}
fn verify_paths(files: &Files) -> io::Result<()> {
    for name in files.keys() {
        project::package_target(name)?;
        if name == "modsettings.lsx" {
            return Err(fail("Module settings are managed separately"));
        }
    }
    Ok(())
}
fn scan_import(dir: &Path, files: &Files, step: Step<'_>) -> io::Result<()> {
    verify_paths(files)?;
    if !dir.try_exists()? {
        return Ok(());
    }
    validate_tree(dir, true)?;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        for p in entries(&path)? {
            if checked(&p)?.is_dir() {
                stack.push(p);
                continue;
            }
            let name = p
                .strip_prefix(dir)
                .map_err(io::Error::other)?
                .to_string_lossy()
                .replace('\\', "/");
            if files.get(&name) != Some(&hash(&p, step, &name)?) {
                return Err(fail(&format!(
                    "Preserved modified or unrecognized file: {name}"
                )));
            }
        }
    }
    Ok(())
}
fn recover(home: &Path, state: &Selection) -> io::Result<()> {
    let pending = home.join(PENDING);
    if !pending.try_exists()? {
        return Ok(());
    }
    validate_writable_file(&pending)?;
    let change: Change = serde_json::from_reader(fs::File::open(&pending)?)?;
    let dir = bundle_path(home, &change.id)?;
    if !state.imports.contains_key(&change.id) && dir.try_exists()? {
        scan_import(&dir, &change.files, &|_| Ok(()))?;
        let mut parents = BTreeSet::new();
        for name in change.files.keys() {
            let dst = dir.join(name);
            if dst.try_exists()? {
                fs::remove_file(&dst)?;
            }
            for parent in dst.ancestors().skip(1).take_while(|p| p.starts_with(&dir)) {
                parents.insert(parent.to_owned());
            }
        }
        for p in parents.into_iter().rev() {
            if p.try_exists()? {
                fs::remove_dir(p)?;
            }
        }
    }
    fs::remove_file(pending)
}
impl Selection {
    fn read(home: &Path) -> io::Result<Self> {
        let state = Self::snapshot(home)?;
        recover(home, &state)?;
        Ok(state)
    }
    fn snapshot(home: &Path) -> io::Result<Self> {
        if !home.try_exists()? {
            return Ok(Self::default());
        }
        profile::resolve(home)?;
        let file = home.join(STATE);
        let state: Self = if file.try_exists()? {
            validate_writable_file(&file)?;
            if checked(&file)?.len() > archive::MAX as u64 {
                return Err(fail("Oversized mod selection"));
            }
            serde_json::from_reader(fs::File::open(&file)?)?
        } else {
            Self::default()
        };
        for (id, files) in &state.imports {
            bundle_path(home, id)?;
            verify_paths(files)?;
        }
        if state.order.iter().any(|id| !id.check())
            || state.order.iter().collect::<BTreeSet<_>>().len() != state.order.len()
            || state
                .disabled
                .iter()
                .any(|id| !valid_uuid(id) || builtin(id))
        {
            return Err(fail("Invalid or repeated content identity"));
        }
        Ok(state)
    }
    fn save(&self, home: &Path) -> io::Result<()> {
        let home = ensure_dir(home)?;
        profiles::write_json(&home.join(STATE), self)?;
        recover(&home, self)
    }
    fn active_modules(&self) -> Vec<String> {
        self.order
            .iter()
            .filter_map(|id| match id {
                Identity::Module(uuid) if !self.disabled.contains(uuid) => Some(uuid.clone()),
                _ => None,
            })
            .collect()
    }
    fn remember(&mut self, key: Identity) {
        if !self.order.contains(&key) {
            self.order.push(key);
        }
    }
    fn choose(&mut self, id: &str, enabled: bool) {
        if enabled {
            self.disabled.remove(id);
            self.remember(Identity::Module(id.into()));
        } else {
            self.disabled.insert(id.into());
        }
    }
}

#[derive(Serialize)]
struct Bundle {
    id: String,
    path: PathBuf,
    name: String,
    kind: &'static str,
    enabled: bool,
    managed: bool,
    #[serde(skip)]
    projected: bool,
    modules: Vec<Module>,
    #[serde(skip_serializing_if = "Option::is_none")]
    artwork: Option<artwork::Artwork>,
    issues: Vec<String>,
    files: Vec<String>,
}

fn bundle(
    id: String,
    dir: &Path,
    files: Vec<String>,
    managed: bool,
    enabled: bool,
) -> io::Result<Bundle> {
    let mut issues = Vec::new();
    let mut modules = Vec::new();
    let mut path = dir.to_owned();
    let mut kind = "loose";
    for name in &files {
        let src = dir.join(name);
        if !src.try_exists()? {
            issues.push(format!("Missing file: {name}"));
            continue;
        }
        profile::resolve(&src)?;
        validate_writable_file(&src)?;
        if extension(&src, "pak") {
            match modules::inspect(&src, &mut issues) {
                Ok(items) => modules.extend(items),
                Err(e) => issues.push(format!("{name}: {e}")),
            }
            if files.len() == 1 {
                path = src;
                kind = if modules.is_empty() {
                    "override"
                } else {
                    "pak"
                };
            }
        } else if name.starts_with("bin/") {
            kind = "loader"
        }
    }
    let name = if modules.len() == 1 && !modules[0].name.is_empty() {
        modules[0].name.clone()
    } else {
        id.clone()
    };
    Ok(Bundle {
        id,
        path,
        name,
        kind,
        enabled,
        managed,
        projected: false,
        artwork: artwork::loose(dir, &files),
        modules,
        issues,
        files,
    })
}

struct Library {
    home: PathBuf,
    installed: BTreeMap<String, String>,
    state: Selection,
    bundles: Vec<Bundle>,
    order: Vec<String>,
    observed: Option<Vec<String>>,
    issues: Vec<String>,
}

fn reset_hint(public: &Path) -> String {
    let policy_known = config_enabled(public, "WasLarianModPolicyAccepted", false).unwrap_or(false);
    let action = if !policy_known {
        "Open the in-game Mod Manager and review the mod policy and any setup prompts."
    } else if !public.join("profile8.lsf").is_file() {
        "Finish setting up the Public profile in BG3 and check its in-game Mod Manager."
    } else {
        "Check the Installed tab in BG3 for incompatible mods and missing dependencies."
    };
    format!("BG3 reset the module list. {action} GateKit kept your selection for the next launch.")
}

#[test]
#[ignore = "read a reset Public directory in a lab profile with an accepted mod policy"]
fn stock_module_reset_can_follow_policy_acceptance() -> io::Result<()> {
    let public = PathBuf::from(
        std::env::var_os("GATEKIT_TEST_RESET_PUBLIC").ok_or_else(|| fail("Missing lab profile"))?,
    );
    let public = profile::resolve(&public)?;
    let _pins = gatekit_session::hold_route(&public)?;
    assert_eq!(digest(&public.join("modsettings.lsx"))?, RESET_SETTINGS_SHA);
    assert!(config_enabled(
        &public,
        "WasLarianModPolicyAccepted",
        false
    )?);
    Ok(())
}

#[test]
#[ignore = "supply the Public directories of an initial and an initialized lab profile"]
fn reset_diagnosis_checks_the_private_config_only() -> io::Result<()> {
    for (key, policy_hint) in [
        ("GATEKIT_TEST_NEW_PUBLIC", true),
        ("GATEKIT_TEST_SETUP_PUBLIC", false),
    ] {
        let path = PathBuf::from(std::env::var_os(key).ok_or_else(|| fail("Missing lab profile"))?);
        let dir = profile::resolve(&path)?;
        assert_eq!(reset_hint(&dir).contains("mod policy"), policy_hint);
    }
    Ok(())
}

#[test]
fn distinguish_applied_reset_and_manually_changed_orders() -> io::Result<()> {
    super::tests::fixture(|view, root, _| {
        let mut access = Access::lock(root)?;
        let dir = ensure_dir(&view.join("GateKit"))?;
        access.view = Some(view.to_owned());
        let current = access.player.join(SETTINGS);
        let original = dir.join("modsettings.original.lsx");
        fs::write(&original, modules::settings(&original)?)?;
        fs::write(
            &current,
            include_bytes!("../../fixtures/Research-modsettings.lsx"),
        )?;
        let receipt = json!({"modsettings.lsx": {
            "owner": view, "hash": digest(&current)?, "original": digest(&original)?, "local":true
        }});
        fs::write(dir.join("deployment.json"), serde_json::to_vec(&receipt)?)?;
        assert_eq!(Library::read(&access)?.observed, None);
        fs::copy(&original, &current)?;
        let reset = Library::read(&access)?;
        assert_eq!(reset.observed, Some(Vec::new()));
        assert!(reset.issues[0].contains("reset"));
        fs::write(
            &current,
            include_bytes!("../../fixtures/ModDev-modsettings.lsx"),
        )?;
        let changed = Library::read(&access)?;
        assert_eq!(
            changed.json()["observed_order"],
            json!(["49f3fa90-6f58-4091-9a1b-80df6ecbad01"])
        );
        assert!(changed.issues[0].contains("Review"));
        Ok(())
    })
}

impl Library {
    fn read(a: &Access) -> io::Result<Self> {
        Self::read_observed(a, &|_| Ok(()))
    }
    fn read_observed(a: &Access, step: Step<'_>) -> io::Result<Self> {
        let home = a.root.join(HOME);
        let state = Selection::read(&home)?;
        Self::collect(home, state, &a.player, a.view.as_deref(), step)
    }
    // Automatic inventory must never recover a journal or win a race against
    // the next launch. Only mutation paths above hold both exclusive leases.
    fn snapshot(root: &Path, step: Step<'_>) -> io::Result<Self> {
        let root = profile::resolve(root)?;
        let view = profiles::existing_view(&root)?;
        let player = crate::appcontainer::Container::reopen(&root)?.player();
        let home = root.join(HOME);
        let state = Selection::snapshot(&home)?;
        Self::collect(home, state, &player, view.as_deref(), step)
    }
    fn collect(
        home: PathBuf,
        state: Selection,
        player: &Path,
        view: Option<&Path>,
        step: Step<'_>,
    ) -> io::Result<Self> {
        let mut bundles = Vec::new();
        for (id, files) in &state.imports {
            step(id)?;
            let dir = bundle_path(&home, id)?;
            bundles.push(bundle(
                id.clone(),
                &dir,
                files.keys().cloned().collect(),
                true,
                state.enabled.contains(id),
            )?);
        }
        let mods = profile::resolve(&player.join("Mods"))?;
        let deployed = if let Some(view) = view {
            project::receipt(view)?
        } else {
            Default::default()
        };
        for path in entries(&mods)? {
            if !extension(&path, "pak") {
                continue;
            }
            let id = path
                .file_name()
                .unwrap()
                .to_str()
                .ok_or_else(|| fail("Invalid PAK name"))?
                .to_owned();
            let file = format!("Mods/{id}");
            if deployed.get(&file).is_some_and(|item| item.local) {
                continue;
            }
            step(&id)?;
            let projected = deployed.contains_key(&file);
            let mut item = bundle(id, player, vec![file], false, false)?;
            item.projected = projected;
            bundles.push(item);
        }
        // A project can temporarily contribute both its PAK and its order.
        // Once retired, an inactive import with that UUID cannot supply it.
        let available = bundles
            .iter()
            .filter(|b| !b.managed || b.enabled)
            .flat_map(|b| b.modules.iter().map(|m| &m.uuid))
            .collect::<BTreeSet<_>>();
        let mut order = state.active_modules();
        order.retain(|id| available.contains(id));
        let mut issues = Vec::new();
        let public = profile::resolve(&player.join("PlayerProfiles/Public"))?;
        let current = public.join("modsettings.lsx");
        let mut observed = None;
        if let Some(item) = deployed.get("modsettings.lsx")
            && current.try_exists()?
        {
            validate_writable_file(&current)?;
            let actual = digest(&current)?;
            if actual != item.hash {
                observed = modules::settings(&current)
                    .and_then(|xml| crate::mods::selected(&xml))
                    .ok()
                    .map(|rows| {
                        rows.into_iter()
                            .map(|p| p.0)
                            .filter(|id| !builtin(id))
                            .collect()
                    });
                let reset = item.original.as_ref() == Some(&actual) || actual == RESET_SETTINGS_SHA;
                let issue = if reset {
                    reset_hint(&public)
                } else {
                    "The deployed module list changed. Review modsettings.lsx before replacing it."
                        .into()
                };
                issues.push(issue);
            }
        }
        let source = match view {
            Some(view)
                if deployed
                    .get("modsettings.lsx")
                    .is_some_and(|item| item.local) =>
            {
                view.join("GateKit/modsettings.original.lsx")
            }
            _ => current,
        };
        match modules::settings(&source).and_then(|xml| crate::mods::selected(&xml)) {
            Ok(rows) => {
                for (id, _) in rows {
                    if !builtin(&id) && valid_uuid(&id) {
                        if !available.contains(&id) {
                            issues.push(format!("Missing module: {id}"));
                        } else if !state.disabled.contains(&id) && !order.contains(&id) {
                            order.push(id);
                        }
                    }
                }
            }
            Err(e) => issues.push(format!("modsettings.lsx: {e}")),
        }
        let selected = order.iter().collect::<BTreeSet<_>>();
        let installed = installed::dependencies(&home, bundles.iter().flat_map(|b| &b.modules))?;
        let mut count = BTreeMap::new();
        for m in bundles.iter().flat_map(|b| &b.modules) {
            *count.entry(m.uuid.clone()).or_insert(0) += 1
        }
        let mut targets = BTreeMap::new();
        for row in &mut bundles {
            for m in &mut row.modules {
                m.enabled = (!row.managed || row.enabled) && selected.contains(&m.uuid);
                if count[&m.uuid] > 1 {
                    row.issues.push(format!("Duplicate module: {}", m.uuid))
                }
                for dep in &m.dependencies {
                    if !builtin(dep) && !selected.contains(dep) && !installed.contains_key(dep) {
                        row.issues.push(format!("Missing dependency: {dep}"))
                    }
                }
                for id in &m.conflicts {
                    if selected.contains(id) {
                        row.issues.push(format!("Conflicts with {id}"))
                    }
                }
            }
            if !row.managed {
                row.enabled = row.modules.is_empty() || row.modules.iter().any(|m| m.enabled);
            }
            if row.enabled {
                for file in &row.files {
                    if !changes::is_asset(file)
                        && let Some(other) = targets.insert(file.to_lowercase(), row.id.clone())
                    {
                        row.issues
                            .push(format!("Conflicting file with {other}: {file}"));
                    }
                }
            }
        }
        Ok(Self {
            home,
            installed,
            state,
            bundles,
            order,
            observed,
            issues,
        })
    }
    fn find(&self, key: &str) -> io::Result<usize> {
        let mut hits = self.bundles.iter().enumerate().filter(|(_, b)| {
            b.id.eq_ignore_ascii_case(key)
                || b.modules.iter().any(|m| m.uuid.eq_ignore_ascii_case(key))
        });
        let (index, _) = hits
            .next()
            .ok_or_else(|| fail(&format!("No mod matches {key}")))?;
        if hits.next().is_some() {
            return Err(fail(
                "Multiple mods match. Choose an unambiguous bundle name.",
            ));
        }
        Ok(index)
    }
    fn json(&self) -> Value {
        json!({"mods":self.bundles,"order":self.order,"observed_order":self.observed,"issues":self.issues,"installed_game_dependencies":self.installed})
    }
    fn save(&mut self) -> io::Result<()> {
        self.state.save(&self.home)
    }
}

pub fn list_mods(root: &Path) -> io::Result<Value> {
    list_mods_observed(root, &|_| Ok(()))
}

/// A candidate is still outside the profile. Read its reviewed source,
/// preserving the proposed catalog's selection and package position.
pub fn native_preview(
    root: &Path,
    proposed: &packages::Catalog,
    candidates: &[&packages::Package],
    result: &mut Value,
) -> io::Result<()> {
    if !candidates.iter().any(|p| p.source().is_file())
        && !proposed.packages.iter().any(|p| p.source().is_file())
    {
        return Ok(());
    }
    let mut catalog = proposed.clone();
    for item in catalog.packages.iter_mut().chain(
        catalog
            .disabled
            .iter_mut()
            .filter_map(|d| d.package.as_mut()),
    ) {
        if let Some(p) = candidates
            .iter()
            .find(|p| p.manifest.id == item.manifest.id && p.sha256 == item.sha256)
        {
            item.root = p.source().to_owned();
            item.archive = None;
        }
    }
    let lib = Library::snapshot(root, &|_| Ok(()))?;
    let mut issues = BTreeSet::new();
    native_packages::inspect(&lib, &catalog, result, &mut issues);
    if !issues.is_empty() {
        result["compatible"] = json!(false);
        if !result["problems"].is_array() {
            result["problems"] = json!([]);
        }
        result["problems"]
            .as_array_mut()
            .unwrap()
            .extend(issues.into_iter().map(Value::String));
    }
    Ok(())
}

pub fn list_mods_observed(root: &Path, step: Step<'_>) -> io::Result<Value> {
    Ok(Library::snapshot(root, step)?.json())
}

/// The caller locks both profiles. Recreate generated files through normal
/// deployment on the clone, preserving only independently owned player data.
pub fn clone_sources(root: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let ac = crate::appcontainer::Container::reopen(root)?;
    let view = ac.base().join("GameView/Workspace");
    let receipt = if view.try_exists()? {
        project::receipt(&profile::resolve(&view)?)?
    } else {
        Default::default()
    };
    let mut sources = Vec::new();
    for path in entries(&profile::resolve(&ac.player().join("Mods"))?)? {
        let name = path
            .file_name()
            .unwrap()
            .to_str()
            .ok_or_else(|| fail("Invalid mod path"))?;
        let target = format!("Mods/{name}");
        if !receipt.contains_key(&target) {
            sources.push((profile::resolve(&path)?, target.into()))
        }
    }
    let settings = if receipt.contains_key("modsettings.lsx") {
        view.join("GateKit/modsettings.original.lsx")
    } else {
        ac.player().join(SETTINGS)
    };
    if settings.try_exists()? {
        sources.push((profile::resolve(&settings)?, SETTINGS.into()))
    }
    Ok(sources)
}
pub(super) fn available(root: &Path, step: Step<'_>) -> io::Result<BTreeMap<String, Module>> {
    let mut result = BTreeMap::<String, Module>::new();
    let mut mounted = BTreeSet::new();
    let mut add = |mut module: Module, physical: bool| {
        if physical && !mounted.insert(module.uuid.clone()) {
            module.ambiguous = true;
        }
        if module.ambiguous || module.enabled || !result.contains_key(&module.uuid) {
            result.insert(module.uuid.clone(), module);
        }
    };
    for bundle in Library::snapshot(root, step)?.bundles {
        for m in bundle.modules {
            add(m, !bundle.managed || bundle.enabled);
        }
    }
    if !packages::discovered(&root.join("GateKitMods"))?.is_empty() {
        let cat = packages::catalog(
            &root.join("GateKitMods"),
            &root.join("GateKit/Player"),
            crate::player::BUILD,
        )?;
        for (package, enabled) in cat.packages.iter().map(|p| (p, true)).chain(
            cat.disabled
                .iter()
                .filter_map(|d| d.package.as_ref().map(|p| (p, false))),
        ) {
            step(&package.manifest.id)?;
            let Ok(modules) = native_packages::modules(package) else {
                // A malformed provider is diagnosed in the content view.
                // It must not prevent access to unrelated save slots.
                continue;
            };
            for mut m in modules {
                m.enabled = enabled;
                add(m, enabled);
            }
        }
    }
    Ok(result)
}

pub fn install(root: &Path, path: &Path, step: Step<'_>) -> io::Result<Value> {
    let a = Access::lock(root)?;
    let path = profile::resolve(path)?;
    let mut lib = Library::read_observed(&a, step)?;
    let home = ensure_dir(&lib.home)?;
    let id = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| fail("Invalid import name"))?;
    let dir = bundle_path(&home, id)?;
    if lib.bundles.iter().any(|b| b.id.eq_ignore_ascii_case(id)) || dir.try_exists()? {
        return Err(fail("An import with this name already exists"));
    }
    let contents = project::Collect::local_bundle(&a.root, &path, step)?;
    let files = contents
        .items
        .iter()
        .map(|(key, (_, hash))| (key.clone(), hash.clone()))
        .collect::<Files>();
    profiles::write_json(
        &home.join(PENDING),
        &Change {
            id: id.into(),
            files: files.clone(),
        },
    )?;
    let result = (|| {
        for (key, (src, hash)) in &contents.items {
            let dest = dir.join(key);
            ensure_dir(dest.parent().unwrap())?;
            let source = fs::File::open(src)?;
            verified_copy(source, &dest, hash, step, &format!("Importing {key}"))?;
            if extension(&dest, "dll") {
                packages::validate_loader(&dest)?;
            }
            if extension(&dest, "pak") {
                archive::Archive::open(&dest)?;
            }
        }
        let row = bundle(
            id.into(),
            &dir,
            files.keys().cloned().collect(),
            true,
            false,
        )?;
        step("Saving mod selection")?;
        lib.state.imports.insert(id.into(), files);
        lib.state.save(&home)?;
        Ok(json!(row))
    })();
    if result.is_err() {
        Selection::read(&home)?;
    }
    result
}

pub fn toggle(root: &Path, ids: &[String], enabled: bool) -> io::Result<Value> {
    let a = Access::lock(root)?;
    let mut lib = Library::read(&a)?;
    // Toggling an ordinary module cannot turn implicit package positions
    // into user choices that suppress the author's initialization hints.
    let mut priority = lib.state.order.clone();
    let existing = priority.iter().cloned().collect::<BTreeSet<_>>();
    priority.extend(
        lib.priorities(&packages::Catalog::default())
            .into_iter()
            .filter(|id| matches!(id, Identity::Module(_)) && !existing.contains(id)),
    );
    lib.rank(priority);
    for id in ids {
        // Bundle names are single path components. Qualifying a UUID allows
        // disabling one imported copy when another copy has the same UUID.
        let (bundle, module) = match id.split_once('/') {
            Some((name, uuid)) => (name, Some(uuid)),
            None => (id.as_str(), None),
        };
        let idx = lib.find(bundle)?;
        let row = &lib.bundles[idx];
        if let Some(uuid) = module
            && (!row.id.eq_ignore_ascii_case(bundle)
                || row
                    .modules
                    .iter()
                    .filter(|m| m.uuid.eq_ignore_ascii_case(uuid))
                    .count()
                    != 1)
        {
            return Err(fail("Missing or ambiguous module in this bundle"));
        }
        if !enabled && row.managed && !lib.state.enabled.contains(&row.id) {
            continue;
        }
        if !row.managed && row.modules.is_empty() {
            return Err(fail(
                "Move this manual override out of Mods and import it for reversible management",
            ));
        }
        let all = module.is_none() && id.eq_ignore_ascii_case(&row.id);
        // The game sees every meta.lsx in a mounted PAK, including siblings
        // of the selected module. Check physical providers before choosing.
        if enabled {
            let mut seen = BTreeSet::new();
            for m in &row.modules {
                if !seen.insert(&m.uuid) {
                    return Err(fail(&format!("Duplicate module {} in {}", m.uuid, row.id)));
                }
                if let Some((_, other)) = lib.bundles.iter().enumerate().find(|(i, b)| {
                    *i != idx
                        && (!b.managed || lib.state.enabled.contains(&b.id))
                        && b.modules.iter().any(|v| v.uuid == m.uuid)
                }) {
                    return Err(fail(&format!(
                        "Module {} occurs in {} and {}. Disable one import first.",
                        m.uuid, row.id, other.id
                    )));
                }
            }
        }
        for m in &row.modules {
            if !(all || m.uuid.eq_ignore_ascii_case(module.unwrap_or(id))) {
                continue;
            }
            if builtin(&m.uuid) {
                return Err(fail("This built-in module is managed by BG3"));
            }
            lib.state.choose(&m.uuid, enabled);
        }
        if row.managed {
            if enabled {
                lib.state.enabled.insert(row.id.clone());
            } else if all
                || !row.modules.iter().any(|m| {
                    !lib.state.disabled.contains(&m.uuid)
                        && lib.state.order.contains(&Identity::Module(m.uuid.clone()))
                })
            {
                lib.state.enabled.remove(&row.id);
            }
        }
    }
    lib.save()?;
    Ok(Library::read(&a)?.json())
}

pub fn remove(root: &Path, ids: &[String], confirm: bool, step: Step<'_>) -> io::Result<Value> {
    let a = Access::lock(root)?;
    let mut lib = Library::read(&a)?;
    let indices = ids
        .iter()
        .map(|id| lib.find(id))
        .collect::<io::Result<BTreeSet<_>>>()?;
    let names = indices
        .iter()
        .map(|i| lib.bundles[*i].id.clone())
        .collect::<Vec<_>>();
    if !confirm {
        return Ok(json!({"imports":names,"removed":false}));
    }
    for i in &indices {
        let row = &lib.bundles[*i];
        if !row.managed {
            return Err(fail(
                "This file is managed outside the import library. Remove it at its source.",
            ));
        }
        scan_import(
            &bundle_path(&lib.home, &row.id)?,
            &lib.state.imports[&row.id],
            step,
        )?;
    }
    step("Removing reviewed imports")?;
    for i in indices {
        let row = &lib.bundles[i];
        let change = Change {
            id: row.id.clone(),
            files: lib.state.imports.remove(&row.id).unwrap(),
        };
        lib.state
            .order
            .retain(|id| !matches!(id,Identity::Import{import} if import == &row.id));
        let was_enabled = lib.state.enabled.remove(&row.id);
        for m in &row.modules {
            let mut remaining = lib
                .bundles
                .iter()
                .filter(|b| {
                    (!b.managed || lib.state.imports.contains_key(&b.id))
                        && b.modules.iter().any(|other| other.uuid == m.uuid)
                })
                .peekable();
            if remaining.peek().is_none() {
                lib.state
                    .order
                    .retain(|id| !matches!(id,Identity::Module(uuid) if uuid == &m.uuid));
                lib.state.disabled.remove(&m.uuid);
            } else if was_enabled
                && !remaining.any(|b| !b.managed || lib.state.enabled.contains(&b.id))
            {
                lib.state.disabled.insert(m.uuid.clone());
            }
        }
        profiles::write_json(&lib.home.join(PENDING), &change)?;
        lib.save()?;
    }
    Ok(json!({"imports":names,"removed":true}))
}

pub(crate) struct Deployment {
    pub pins: Vec<fs::File>,
    pub files: BTreeMap<String, PathBuf>,
    pub assets: Vec<(String, String, PathBuf)>,
    pub settings: Option<String>,
}
pub(crate) fn deployment(
    root: &Path,
    settings: &Path,
    other: &[PathBuf],
    packages: &[packages::Package],
) -> io::Result<Deployment> {
    let home = root.join(HOME);
    let mut pins = Vec::new();
    if home.join(STATE).try_exists()? {
        pins.push(crate::profile_shot::pin(&home.join(STATE), false)?);
    }
    let state = Selection::read(&home)?;
    let mut files = BTreeMap::new();
    let mut assets = Vec::new();
    let mut active = BTreeMap::new();
    for id in &state.enabled {
        let dir = bundle_path(&home, id)?;
        let items = state
            .imports
            .get(id)
            .ok_or_else(|| fail("Selected mod is missing"))?;
        for (name, expected) in items {
            let path = profile::resolve(&dir.join(name))?;
            // Keep the exact bytes verified here stable while the compiler
            // reopens individual archive members and the journal stages them.
            pins.push(crate::profile_shot::pin(&path, false)?);
            validate_writable_file(&path)?;
            if digest(&path)? != *expected {
                return Err(fail(&format!("Changed import: {name}")));
            }
            if changes::is_asset(name) {
                assets.push((id.clone(), name.clone(), path));
                continue;
            }
            if extension(&path, "pak") {
                for m in modules::inspect(&path, &mut Vec::new())? {
                    if active.insert(m.uuid.clone(), m).is_some() {
                        return Err(fail("Duplicate selected module UUID"));
                    }
                }
            }
            if files.insert(name.clone(), path).is_some() {
                return Err(fail(&format!("Conflicting target: {name}")));
            }
        }
    }
    let mut order = state.active_modules();
    let native = native_packages::Providers::selected(packages, &mut pins)?;
    let settings = if order.is_empty() && state.disabled.is_empty() && native.is_empty() {
        None
    } else {
        let source = modules::settings(settings)?;
        let retained = crate::mods::selected(&source)?;
        for path in other {
            if let Ok(items) = modules::inspect(path, &mut Vec::new()) {
                for m in items {
                    if (!native.is_empty()
                        || order.contains(&m.uuid)
                        || retained.iter().any(|p| p.0 == m.uuid))
                        && active.insert(m.uuid.clone(), m).is_some()
                    {
                        return Err(fail("Duplicate selected module UUID"));
                    }
                }
            }
        }
        order.retain(|id| active.contains_key(id) || retained.iter().any(|r| &r.0 == id));
        if !native.is_empty() {
            order.extend(retained.iter().map(|(id, _)| id.clone()));
            let (order, disabled) = native.combine(&home, &state, &order, packages, &mut active)?;
            Some(modules::compose(&source, &order, &disabled, &active)?)
        } else if order.is_empty() && !retained.iter().any(|(id, _)| state.disabled.contains(id)) {
            None
        } else {
            Some(modules::compose(&source, &order, &state.disabled, &active)?)
        }
    };
    Ok(Deployment {
        pins,
        files,
        settings,
        assets,
    })
}
