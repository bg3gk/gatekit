//! Optional read-only inventory experiment. The input set is compiled in.
//! Never transfer a borrowed engine string or an item instance across events.
use super::*;
use crate::kit::ITEMS;

pub(super) const EXPERIMENT: &[u8] = include_bytes!("../../fixtures/basic-level.json");

pub(super) fn admit(
    config: &Value,
    mapped: bool,
    generation: u64,
    host: &CStr,
    report: &Value,
) -> Result<()> {
    if generation != 1 {
        return Err("first mapping only");
    }
    identity(config, mapped, host, report)
}

fn identity(config: &Value, mapped: bool, host: &CStr, report: &Value) -> Result<()> {
    if !mapped {
        return Err("missing inventory mappings");
    }
    if config["build"] != crate::identity::BUILD
        || config["users"] != 1
        || config["is_player"] != 1
        || config["region"].as_str().is_none_or(str::is_empty)
        || config["host"] != guid(host)?
        || report["GetHostCharacter"] != config["host"]
        || report["GetUserCount"] != config["users"]
        || report["GetRegion"] != config["region"]
        || report["IsPlayer"] != config["is_player"]
    {
        return Err("outside inventory experiment");
    }
    Ok(())
}

#[cfg(any(
    feature = "equipment",
    feature = "actor-experiment",
    feature = "volo-check"
))]
pub(super) fn baseline<'a>(
    config: &'a Value,
    report: &Value,
    mut must_be_empty: impl FnMut(crate::kit::Item) -> bool,
) -> Result<&'a str> {
    let actor = config["host"].as_str().ok_or("missing actor")?;
    let ids = config["initial_inventory"]
        .as_object()
        .ok_or("missing original inventory")?;
    let rows = report["inventory"]["items"]
        .as_array()
        .ok_or("missing inventory rows")?;
    if rows.len() != ITEMS.len() || report["inventory"]["completed"] != true || ids.is_empty() {
        return Err("incomplete baseline");
    }
    let mut present = 0;
    for (role, row) in ITEMS.into_iter().zip(rows) {
        let name = format!("{role:?}");
        if row["template"] != role.root() || row["role"] != name {
            return Err("wrong baseline item");
        }
        if let Some(id) = ids.get(&name) {
            if must_be_empty(role)
                || !id.is_string()
                || row["count"] != 1
                || row["owner"] != actor
                || row["actual"] != role.root()
                || row["instance"] != *id
            {
                return Err("wrong initial instance or owner");
            }
            present += 1;
        } else if row["count"] != 0 {
            return Err("unexpected initial item");
        }
    }
    if ids.len() != present {
        return Err("unrecognized initial item");
    }
    Ok(actor)
}

pub(super) fn sample(
    mapped: bool,
    generation: u64,
    methods: &Methods,
    current: impl Fn() -> Result<()>,
    host: &CStr,
    report: &mut Value,
) {
    let mut inventory = json!({"completed":false,"items":[]});
    let status = (|| {
        let config: Value =
            serde_json::from_slice(EXPERIMENT).map_err(|_| "invalid inventory experiment")?;
        #[cfg(feature = "camp-check")]
        let config = json!({"name":"Wilderness","host":crate::camp::HERO,"region":crate::camp::REGION,
            "build":config["build"],"users":1,"is_player":1});
        inventory["experiment"] = config["name"].clone();
        if cfg!(any(
            feature = "scrolls",
            feature = "volo-check",
            feature = "paired-daggers"
        )) && generation == 2
        {
            identity(&config, mapped, host, report)?;
        } else {
            admit(&config, mapped, generation, host, report)?;
        }
        scan(methods, &current, host, &mut inventory)
    })();
    match status {
        Ok(()) => inventory["completed"] = json!(true),
        Err(reason) => inventory["error"] = json!(reason),
    }
    report["inventory"] = inventory;
}

fn scan(
    methods: &Methods,
    current: &impl Fn() -> Result<()>,
    host: &CStr,
    report: &mut Value,
) -> Result<()> {
    let mut instances = std::collections::BTreeSet::new();
    for role in ITEMS {
        let key = role.root();
        let template = CString::new(key).map_err(|_| "invalid template")?;
        let inputs = [template.as_c_str(), host];
        report["template"] = json!(key);
        report["step"] = json!(Read::Count.name());
        current()?;
        let count = Arguments::new(methods).read(Read::Count, &inputs)?[2].value as i32;
        current()?;
        if count < 0 {
            return Err("negative item count");
        }
        let mut item = json!({"role":format!("{role:?}"),"template":key,"count":count});
        if count > 0 {
            let mut read_id = |op: Read, args: &[&CStr]| {
                report["step"] = json!(op.name());
                current()?;
                let mut chain = Arguments::new(methods);
                let r = chain.read(op, args)?;
                current()?;
                let id = text(r.last().ok_or("missing output")?)?;
                guid(&id)?;
                Ok::<_, &'static str>(id)
            };
            let id = read_id(Read::FindItem, &inputs)?;
            let instance = guid(&id)?;
            if instance == key || !instances.insert(instance.to_owned()) {
                return Err("invalid item instance");
            }
            let actual = read_id(Read::Template, &[&id])?;
            if guid(&actual)? != key {
                return Err("item template mismatch");
            }
            let owner = read_id(Read::Owner, &[&id])?;
            if guid(&owner)? != guid(host)? {
                return Err("item owner mismatch");
            }
            item["instance"] = json!(instance);
            item["owner"] = json!(guid(&owner)?);
            item["actual"] = json!(guid(&actual)?);
        }
        report["items"]
            .as_array_mut()
            .ok_or("missing inventory rows")?
            .push(item);
    }
    current()
}

#[cfg(test)]
mod native;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_requires_one_local_player_exact_region_first_mapping_and_owner() {
        let config: Value = serde_json::from_slice(EXPERIMENT).unwrap();
        let host = CString::new(config["host"].as_str().unwrap()).unwrap();
        let report = json!({"GetHostCharacter":config["host"],"GetRegion":config["region"],"GetUserCount":1,"IsPlayer":1});
        assert!(admit(&config, true, 1, &host, &report).is_ok());
        assert!(admit(&config, false, 1, &host, &report).is_err());
        assert!(admit(&config, true, 2, &host, &report).is_err());
        assert!(
            admit(
                &config,
                true,
                1,
                c"11111111-2222-3333-4444-555555555555",
                &report
            )
            .is_err()
        );
        for field in ["GetHostCharacter", "GetRegion", "GetUserCount", "IsPlayer"] {
            let mut wrong = report.clone();
            wrong[field] = json!(2);
            assert!(admit(&config, true, 1, &host, &wrong).is_err(), "{field}");
        }
    }
}
