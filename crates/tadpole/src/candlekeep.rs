use crate::{
    Result, error,
    memory::{Module, Process},
    symbols::{HashCache, module_digest},
};
use gatekit_candlekeep::{Location, Store, Symbol};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

/// A process address and the file-relative identity that can be recorded in Candlekeep.
#[derive(Serialize)]
pub struct Observation {
    pub address: u64,
    pub pid: u32,
    pub creation_filetime: u64,
    pub module: Module,
    pub location: Location,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<crate::evidence::Entry>,
}

pub fn observe(process: &Process, address: u64, cache: &mut HashCache) -> Result<Observation> {
    let module = process
        .modules()?
        .into_iter()
        .find(|module| contains(module, address))
        .ok_or_else(|| error("address outside loaded images"))?;
    let location = location(&module, address, cache)?;
    Ok(Observation {
        address,
        pid: process.pid,
        creation_filetime: process.creation_filetime,
        module,
        location,
        artifact: None,
    })
}

pub fn lookup(path: &Path, location: &Location) -> Result<Vec<Symbol>> {
    Store::open_read_only(path)?.at(location)
}

/// Resolve one batch of distinct process addresses against a single store snapshot.
pub fn lookup_live(
    store: &Store,
    process: &Process,
    addresses: impl IntoIterator<Item = u64>,
    cache: &mut HashCache,
) -> Result<BTreeMap<u64, Vec<Symbol>>> {
    let modules = process.modules()?;
    let mut keys = BTreeMap::new();
    let mut digests = BTreeMap::new();
    for address in addresses {
        if keys.contains_key(&address) {
            continue;
        }
        if let Some(module) = modules.iter().find(|module| contains(module, address)) {
            let digest = match digests.entry(module.base) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(module_digest(module, cache)?)
                }
            };
            keys.insert(
                address,
                Location {
                    image_sha256: digest.clone(),
                    rva: (address - module.base).try_into()?,
                },
            );
        }
    }
    let (addresses, locations): (Vec<_>, Vec<_>) = keys.into_iter().unzip();
    let matches = store.at_many(&locations)?;
    Ok(addresses
        .into_iter()
        .zip(matches)
        .filter(|(_, matches)| !matches.is_empty())
        .collect())
}

fn contains(module: &Module, address: u64) -> bool {
    address >= module.base && address - module.base < u64::from(module.size)
}

fn location(module: &Module, address: u64, cache: &mut HashCache) -> Result<Location> {
    Ok(Location {
        image_sha256: module_digest(module, cache)?,
        rva: (address - module.base).try_into()?,
    })
}
