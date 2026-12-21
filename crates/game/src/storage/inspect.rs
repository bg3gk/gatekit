use super::*;
use gatekit_packages::storage::{Activation, Physical, Snapshot};
use std::collections::BTreeMap;

fn unavailable(error: io::Error) -> Value {
    let state = match error.kind() {
        io::ErrorKind::Unsupported => "unsupported",
        io::ErrorKind::InvalidData => "corrupt",
        _ => "unavailable",
    };
    json!({"state":state,"reason":error.to_string()})
}

fn differences(root: &Path, snapshot: &Snapshot) -> io::Result<Value> {
    let Some(saved) = &snapshot.packages else {
        return Ok(json!({"state":"unconfirmed"}));
    };
    let catalog = crate::packages::catalog(
        &root.join("GateKitMods"),
        &root.join("GateKit/Player"),
        gatekit_session::BUILD,
    )?;
    let choices = gatekit_session::packages::choices(&root.join("GateKit/Player"))?;
    let saved_choices: Vec<_> = snapshot.decisions.iter().map(|d| &d.choice).collect();
    let mut current = BTreeMap::new();
    let mut order = Vec::new();
    let requirements = gatekit_packages::operations(&catalog.packages);
    for package in &catalog.packages {
        let index = gatekit_session::packages::index(package)?;
        let variant = if index.variant.is_empty() {
            "default"
        } else {
            index.variant.as_str()
        };
        let id = package.manifest.id.as_str();
        order.push(id);
        let schemas = index
            .schemas
            .iter()
            .map(|schema| Ok((schema.id.clone(), schema.digest()?)))
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        let options = requirements.options(id, |_| true);
        current.insert(id,json!({"id":id,"version":package.manifest.version,"variant":variant,"sha256":package.sha256,"schemas":schemas,"options":options}));
    }
    let mut rows = vec![];
    let physical = crate::content::physical_queue(root, &catalog.packages, true)?;
    let changed_projection = |id: &str| {
        snapshot.physical.as_ref().is_some_and(|sources| {
            physical.iter().any(|entry| {
                matches!(entry, Physical::Package { id: current, .. } if current == id)
                    && !sources.contains(entry)
            })
        })
    };
    let mut expected = vec![];
    for package in saved {
        if package.activation != Activation::Active {
            continue;
        }
        expected.push(package.id.as_str());
        let selected = current.remove(package.id.as_str());
        let status = match &selected {
            Some(value) if value["variant"] != package.variant => "variant-changed",
            Some(value)
                if value["sha256"] != package.sha256
                    || value["version"] != package.version
                    || changed_projection(&package.id) =>
            {
                "build-changed"
            }
            Some(value) if value["schemas"] != json!(package.schemas) => "schema-changed",
            Some(value) if value["options"] != json!(package.options) => "options-changed",
            Some(_) => "matching",
            None if catalog.disabled.iter().any(|d| {
                d.package
                    .as_ref()
                    .is_some_and(|p| p.manifest.id == package.id)
            }) =>
            {
                "disabled"
            }
            None => "missing",
        };
        rows.push(json!({"id":package.id,"status":status,"current":selected}));
    }
    for (id, package) in current {
        rows.push(json!({"id":id,"status":"additional","current":package}));
    }
    Ok(
        json!({"state":"preview","packages":rows,"expected":expected,"selected":order,"same_order":expected==order,"same_choices":saved_choices.into_iter().eq(choices.iter()),"current_choices":choices,
        "physical":physical,"same_physical_order":snapshot.physical.as_ref().map(|expected|*expected==physical),
        "build_matches":snapshot.build==gatekit_session::BUILD.to_string()}),
    )
}

// Literal names can prove presence in this byte stream, never execution,
// quest progression or which module supplied the corresponding rules.
fn story_names(bytes: &[u8]) -> Value {
    let mut counts = BTreeMap::new();
    let mut truncated = false;
    for token in bytes.split(|b| !b.is_ascii_alphanumeric() && *b != b'_') {
        if !(4..=192).contains(&token.len())
            || ![&b"DB_"[..], b"PROC_", b"QRY_"]
                .iter()
                .any(|prefix| token.starts_with(prefix))
        {
            continue;
        }
        let name = std::str::from_utf8(token).unwrap();
        if counts.len() >= 4096 && !counts.contains_key(name) {
            truncated = true;
            continue;
        }
        *counts.entry(name).or_insert(0u64) += 1;
    }
    json!({"names":counts,"truncated":truncated})
}

fn story(source: &mut Archive) -> io::Result<Value> {
    if !source
        .names()
        .any(|n| n.eq_ignore_ascii_case("StorySave.bin"))
    {
        return Ok(json!({"state":"absent"}));
    }
    let bytes = source.read_bounded("StorySave.bin", 96 << 20)?;
    Ok(
        json!({"state":"opaque","length":bytes.len(),"literals":story_names(&bytes),"sha256":format!("{:x}",Sha256::digest(&bytes))}),
    )
}

fn observations(raw: &[u8]) -> Value {
    match lsf::observations::inspect(raw) {
        Ok(data) => json!(data),
        Err(e) => unavailable(e),
    }
}

fn levels(source: &mut Archive) -> Vec<Value> {
    let names: Vec<_> = source
        .names()
        .filter(|n| {
            n.to_ascii_lowercase().starts_with("levelcache/")
                && n.to_ascii_lowercase().ends_with(".lsf")
        })
        .map(str::to_owned)
        .collect();
    let mut budget = 256 << 20;
    let mut out = Vec::new();
    for name in names {
        let facts = match source.read_bounded(&name, budget.min(128 << 20)) {
            Ok(raw) => {
                budget -= raw.len();
                observations(&raw)
            }
            Err(e) => unavailable(e),
        };
        out.push(json!({"member":name,"observations":facts}));
    }
    out
}

/// Inspect one stopped profile under both leases. Module names, observed
/// fields, activation and retained records answer distinct questions.
pub fn inspect(root: &Path, slot: &str) -> io::Result<Value> {
    mods::inspect(root, |root, player| {
        archive(player, slot, |source, nodes, digest| {
            let meta = saves::metadata(nodes)?;
            let saved_modules = mods::saved_modules(nodes);
            let mut comparison_error = saved_modules.as_ref().err().map(ToString::to_string);
            let modules = saved_modules
                .as_ref()
                .ok()
                .and_then(|m| m.as_deref())
                .map(
                    |saved| match crate::content::module_comparison(root, saved) {
                        Ok(rows) => Value::Array(rows),
                        Err(e) => {
                            comparison_error = Some(e.to_string());
                            json!(saved)
                        }
                    },
                );
            let story = story(source).unwrap_or_else(unavailable);
            let (gatekit, globals) = match source.read_bounded("Globals.lsf", 64 << 20) {
                Ok(raw) => {
                    let facts = match envelope(&raw) {
                        Err(e) => unavailable(e),
                        Ok(None) => json!({"state":"absent"}),
                        Ok(Some(saved)) => {
                            let observed =
                                saved_modules.map(|m| m.as_deref().map(saves::modules::observed));
                            let declarations = saves::modules::compare_result(
                                saved.snapshot.modules.as_deref(),
                                &observed,
                            );
                            let diff =
                                differences(root, &saved.snapshot).unwrap_or_else(unavailable);
                            json!({"state":"present","snapshot":saved.snapshot,"records":metadata(&saved.frames)?,"differences":diff,
                            "module_declarations":declarations,
                            "warning":super::SAVE_WARNING})
                        }
                    };
                    (facts, observations(&raw))
                }
                Err(e) => (unavailable(e), Value::Null),
            };
            Ok(
                json!({"slot":slot,"sha256":digest,"modules":modules,"module_comparison_error":comparison_error,
            "world":{"campaign":saves::campaign(meta),
            "game":meta.get("GameID"),"time":meta.get("SaveTime"),"level":meta.get("Level"),"subregion":meta.get("CurrentSubRegion")},
            "story":story,"globals":globals,"levels":levels(source),"gatekit":gatekit}),
            )
        })
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn story_tokens_require_distinct_boundaries() {
        let observed = super::story_names(b"DB_One\0DB_One\0NotDB_Two\0PROC_Three\0");
        assert_eq!(observed["names"]["DB_One"], 2);
        assert_eq!(observed["names"]["PROC_Three"], 1);
        assert!(observed["names"]["DB_Two"].is_null());
    }
}
