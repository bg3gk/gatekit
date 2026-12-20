//! Explicit patches to package-authored resources. A PAK or an arbitrary
//! loose file never implies an edit to fields or list members.
use super::*;
use crate::packages::Package;
#[cfg(test)]
use gatekit_packages::changes::{Change, Operation};
use gatekit_packages::changes::{Kind, parse};

mod assets;
pub(crate) use gatekit_packages::changes::is_asset;

struct State {
    target: String,
    native: Option<stats::Target>,
    kind: Kind,
    value: Value,
    history: Vec<Value>,
    error: Option<String>,
}
pub(crate) struct Resolution<'a> {
    root: &'a Path,
    states: BTreeMap<String, State>,
    database: Option<stats::Database>,
    assets: assets::Assets,
}

impl<'a> Resolution<'a> {
    pub fn new(root: &'a Path) -> Self {
        Self {
            root,
            states: BTreeMap::new(),
            database: None,
            assets: assets::Assets::default(),
        }
    }
    pub fn loose(&mut self, target: &str, path: PathBuf, source: String, position: usize) {
        self.assets.insert(target, path, source, position, None)
    }
    pub fn add(&mut self, p: &Package, position: usize) -> io::Result<()> {
        let source = format!("gatekit:{}", p.manifest.id);
        let input_path = |name: &str| -> io::Result<PathBuf> {
            let path = profile::resolve(&p.root.join(name))?;
            if !path.starts_with(&p.root) {
                return Err(fail("Replacement escaped the package"));
            }
            validate_writable_file(&path)?;
            Ok(path)
        };
        for (target, name) in &p.manifest.deploy {
            if is_asset(target) {
                self.loose(target, input_path(name)?, source.clone(), position);
            }
        }
        let Some(changes) = p.manifest.resources.get("changes") else {
            return Ok(());
        };
        let path = profile::resolve(&p.root.join(changes))?;
        if !path.starts_with(&p.root) || checked(&path)?.len() > 1 << 20 {
            return Err(fail("Invalid resource declaration"));
        }
        for change in parse(&fs::read(path)?)? {
            if let Some(input) = change.file() {
                self.assets.insert(
                    &change.target,
                    input_path(input)?,
                    source.clone(),
                    position,
                    Some(change.kind),
                );
                continue;
            }
            let key = change.target.to_lowercase();
            if !self.states.contains_key(&key) {
                let native = stats::Target::parse(&change.target)?;
                let mut state = State {
                    target: change.target.clone(),
                    native,
                    kind: change.kind,
                    value: Value::Null,
                    history: vec![],
                    error: None,
                };
                if let Some(target) = &state.native {
                    if self.database.is_none() {
                        self.database = Some(stats::Database::open(
                            &profile::verify(self.root)?.join("Data"),
                        )?);
                    }
                    match self.database.as_ref().unwrap().base(target) {
                        Ok(base) => {
                            state.history.push(json!({"source":"bg3","position":0,"operation":"Replace","value":base.to_string()}));
                            state.value = base;
                        }
                        Err(e) => state.error = Some(e.to_string()),
                    }
                }
                self.states.insert(key.clone(), state);
            }
            let state = self.states.get_mut(&key).unwrap();
            state.history.push(
                json!({"source":source,"position":position,"operation":change.operation,
                "value":change.value.to_string(),"field":change.field,"anchor":change.anchor}),
            );
            if state.error.is_some() {
                continue;
            }
            if state.kind != change.kind || state.target != change.target {
                state.error = Some(format!(
                    "Conflicting resource types or spelling for {}",
                    state.target
                ));
            } else if let Err(e) = change.apply(&mut state.value) {
                state.error = Some(format!("{source} → {}: {e}", state.target));
            } else if let Some(target) = &state.native
                && let Err(e) = self
                    .database
                    .as_ref()
                    .unwrap()
                    .validate_change(target, &state.value)
            {
                state.error = Some(format!("{source} → {}: {e}", state.target));
            }
        }
        Ok(())
    }
    fn native(&self) -> Result<stats::Plan<'_>, stats::Problems> {
        let Some(db) = &self.database else {
            return Ok(stats::Plan::default());
        };
        db.prepare(
            self.states
                .values()
                .filter_map(|s| s.native.as_ref().map(|target| (target, &s.value))),
        )
    }
    pub fn preview(&self) -> impl Iterator<Item = Value> + '_ {
        let errors = self.native().err().unwrap_or_default();
        self.states
            .values()
            .map(move |state| {
                let last = state.history.last().unwrap();
                let error = state
                    .error
                    .as_ref()
                    .or_else(|| state.native.as_ref().and_then(|target| errors.get(target)));
                let (status, code, reason, source) = if let Some(error) = error {
                    ("conflict", "invalid_change", error.as_str(), "")
                } else if last["operation"] == "Replace" {
                    (
                        "override",
                        "last_replacement",
                        "Last complete replacement",
                        last["source"].as_str().unwrap(),
                    )
                } else {
                    (
                        "merged",
                        "sequential",
                        "Changes applied in content order",
                        last["source"].as_str().unwrap(),
                    )
                };
                json!({
                    "key": state.target, "kind": state.kind, "status": status,
                    "reason_code": code, "reason": reason, "source": source,
                    "history": state.history, "result": state.value
                })
            })
            .chain(self.assets.preview())
    }
    pub fn publish(
        self,
        files: &mut crate::project::Collect<'_>,
        imported: &mut BTreeSet<String>,
    ) -> io::Result<()> {
        if let Some(error) = self.states.values().find_map(|s| s.error.as_deref()) {
            return Err(fail(error));
        }
        let plan = self
            .native()
            .map_err(|errors| fail(errors.values().next().unwrap()))?;
        for (name, bytes) in plan.files() {
            files.generated(&name, &bytes)?;
        }
        for state in self.states.into_values() {
            if state.native.is_some() {
                continue;
            }
            files.generated(&state.target, &serde_json::to_vec_pretty(&state.value)?)?;
        }
        self.assets.publish(files, imported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Requires installed BG3 stock archives under BG3_INSTALL"]
    fn retail_sdk_edits_share_the_final_reference_check() -> io::Result<()> {
        let data = PathBuf::from(std::env::var_os("BG3_INSTALL").unwrap()).join("Data");
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/examples");
        let mut resolution = Resolution::new(&data);
        resolution.database = Some(stats::Database::open(&data)?);
        for (index, name) in ["resources", "overrides"].iter().enumerate() {
            let package = crate::packages::verify(&examples.join(name))?;
            resolution.add(&package, index + 1)?;
        }
        let rows = resolution
            .preview()
            .map(|row| (row["key"].as_str().unwrap().to_owned(), row))
            .collect::<BTreeMap<_, _>>();
        let spell = "SpellData/Projectile_MagicMissile";
        let scrolls = "SpellList/0e33c4d4-d784-4cfb-852e-e510dd100ef2";
        let wizard = "Progression/92744093-a9b4-4df1-9e84-9d0b1dfea91d";
        assert_eq!(rows[spell]["result"]["TargetRadius"], 21);
        assert_eq!(rows[scrolls]["result"].as_array().unwrap().len(), 57);
        assert_eq!(rows[wizard]["result"]["SelectSpells[2].Count"], 7);
        assert!(rows.values().all(|row| row["status"] != "conflict"));
        let plan = resolution.native().map_err(|e| fail(&format!("{e:?}")))?;
        assert_eq!(plan.files().count(), 3);

        // Simulate a later contributor replacing the referenced list with
        // fewer options. The independent spell edit remains diagnosable.
        resolution
            .states
            .get_mut(&wizard.to_lowercase())
            .unwrap()
            .value["SelectSpells[2].SpellList"] =
            json!(scrolls.strip_prefix("SpellList/").unwrap());
        resolution
            .states
            .get_mut(&scrolls.to_lowercase())
            .unwrap()
            .value = json!(["Projectile_MagicMissile"]);
        assert!(resolution.native().is_err());
        let conflicts = resolution
            .preview()
            .filter(|row| row["status"] == "conflict")
            .collect::<Vec<_>>();
        assert_eq!(conflicts.len(), 2);
        assert_eq!(conflicts[0]["reason"], conflicts[1]["reason"]);
        for name in [wizard, scrolls] {
            assert!(
                conflicts
                    .iter()
                    .any(|row| row["key"] == name && row["history"] == rows[name]["history"])
            );
        }
        Ok(())
    }

    fn list(op: Operation, value: Value, anchor: Option<&str>) -> Change {
        Change {
            target: "Data/Public/Test/Spells.json".into(),
            kind: Kind::List,
            operation: op,
            value,
            field: None,
            anchor: anchor.map(str::to_owned),
        }
    }
    #[test]
    fn late_replacement_discards_earlier_list_changes() -> io::Result<()> {
        use Operation::*;
        let mut v = json!(["Fireball", "Magic Missile"]);
        for c in [
            list(Add, json!("Ice Spear"), None),
            list(Add, json!("Ice Spear"), None),
            list(Append, json!("Lightning Storm"), None),
            list(Remove, json!("Magic Missile"), None),
        ] {
            c.check()?;
            c.apply(&mut v)?;
        }
        assert_eq!(v, json!(["Fireball", "Ice Spear", "Lightning Storm"]));
        list(Replace, json!(["Fireball"]), None).apply(&mut v)?;
        list(InsertAfter, json!("Ice"), Some("Fireball")).apply(&mut v)?;
        list(InsertBefore, json!("Bolt"), Some("Ice")).apply(&mut v)?;
        assert_eq!(v, json!(["Fireball", "Bolt", "Ice"]));
        assert!(
            list(InsertBefore, json!("Bad"), Some("Missing"))
                .apply(&mut v)
                .is_err()
        );
        assert!(list(Merge, json!({}), None).check().is_err());
        Ok(())
    }
    #[test]
    fn merge_checks_nested_fields_atomically() {
        let mut v = json!({"damage":1,"fx":{"size":3}});
        let original = v.clone();
        let edit = Change {
            kind: Kind::Record,
            ..list(
                Operation::Merge,
                json!({"damage":2,"fx":{"size":"wrong"}}),
                None,
            )
        };
        assert!(edit.apply(&mut v).is_err());
        assert_eq!(v, original);
    }
}
