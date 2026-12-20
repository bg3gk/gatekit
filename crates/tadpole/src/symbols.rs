//! Batch symbol resolution. Exact names by default; build checks are cached by file metadata.
use crate::{
    Result,
    analysis::{Knowledge, Symbol, file_sha256},
    error,
    memory::{Module, Process},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::SystemTime};
pub type HashCache = BTreeMap<String, (u64, Option<SystemTime>, String)>;

pub fn module_digest(module: &Module, cache: &mut HashCache) -> Result<String> {
    let path = std::path::Path::new(&module.path);
    let metadata = std::fs::metadata(path)?;
    let identity = (metadata.len(), metadata.modified().ok());
    if let Some((len, modified, digest)) = cache.get(&module.path)
        && (*len, *modified) == identity
    {
        return Ok(digest.clone());
    }
    let digest = file_sha256(path)?;
    let current = std::fs::metadata(path)?;
    if (current.len(), current.modified().ok()) != identity {
        return Err(error(format!(
            "module file changed while hashing: {}",
            module.path
        )));
    }
    cache.insert(
        module.path.clone(),
        (identity.0, identity.1, digest.clone()),
    );
    Ok(digest)
}
struct Entry {
    module: Module,
    names: BTreeMap<u64, Vec<Symbol>>,
    digest: std::result::Result<Option<String>, String>,
}
pub struct Resolver {
    entries: Vec<Entry>,
}
impl Resolver {
    pub fn new(process: &Process, knowledge: &Knowledge, cache: &mut HashCache) -> Result<Self> {
        let mut entries = vec![];
        for module in process.modules()? {
            let mut names: BTreeMap<u64, Vec<Symbol>> = BTreeMap::new();
            for name in knowledge
                .symbols
                .iter()
                .filter(|s| s.module.eq_ignore_ascii_case(&module.name))
            {
                names.entry(name.rva).or_default().push(name.clone());
            }
            if names.is_empty() {
                continue;
            }
            let digest = if names.values().flatten().any(|s| s.image_sha256.is_some()) {
                module_digest(&module, cache)
                    .map(Some)
                    .map_err(|e| e.to_string())
            } else {
                Ok(None)
            };
            entries.push(Entry {
                module,
                names,
                digest,
            });
        }
        Ok(Self { entries })
    }
    pub fn resolve(&self, address: u64, nearest: bool) -> Result<Option<Value>> {
        let Some(entry) = self
            .entries
            .iter()
            .find(|e| address >= e.module.base && address - e.module.base < e.module.size as u64)
        else {
            return Ok(None);
        };
        let rva = address - entry.module.base;
        for (named_rva, names) in entry.names.range(..=rva).rev() {
            if !nearest && *named_rva != rva {
                break;
            }
            let digest = entry.digest.as_ref().map_err(|e| error(e.clone()))?;
            if let Some(name) = names
                .iter()
                .filter(|s| {
                    s.image_sha256
                        .as_ref()
                        .is_none_or(|h| digest.as_ref().is_some_and(|d| h.eq_ignore_ascii_case(d)))
                })
                .max_by_key(|s| s.image_sha256.is_some())
            {
                return Ok(Some(
                    json!({"name":name.name,"module":entry.module.name,"rva":name.rva,"displacement":rva-name.rva,"relation":if rva==name.rva {"exact_named_address"}else{"nearest_preceding_named_address_not_verified_function_owner"},"build_hash_checked":name.image_sha256.is_some(),"author_verified":name.verified,"evidence":name.evidence}),
                ));
            }
        }
        Ok(None)
    }
}
