//! Package metadata and module validation shared by installation and activation.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[cfg(feature = "resources")]
pub mod archive;
mod catalog;
pub mod changes;
#[cfg(feature = "resources")]
pub mod lsf;
mod order;
pub use catalog::{Catalog, Disabled, Package, operations};
pub use order::{Rule, RuleSource, RuleState, RuleStatus};
pub mod contracts;
mod manifest;
mod module;
pub mod path;
pub use manifest::{id, parse};
pub use module::{native_export, responder_image, wasm, wasm_import};

pub const LOCALE_FORMATTERS: &str = "locale_formatters";

/// The package verifier checks initial allocations. Wasmi enforces growth.
pub const WASM_MEMORY_BYTES: usize = 4 << 20;
pub const WASM_TABLES: usize = 1;
pub const WASM_TABLE_ELEMENTS: usize = 4096;
pub use gatekit_sdk::WASM_SCRATCH_BYTES;

/// Each callback needs an independent instance, including its scratch area.
/// Partition the generation budget before allocation so a growing handler
/// cannot take memory reserved for another handler.
pub fn wasm_limits(handlers: usize) -> io::Result<(usize, usize)> {
    if !(1..=WASM_MEMORY_BYTES / WASM_SCRATCH_BYTES).contains(&handlers) {
        return Err(invalid("Invalid number of isolated Wasm callbacks"));
    }
    Ok((WASM_MEMORY_BYTES / handlers, WASM_TABLE_ELEMENTS / handlers))
}

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u32,
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub author: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    pub api: u32,
    #[serde(default)]
    pub builds: Vec<u32>,
    #[serde(default)]
    pub engine_provider: bool,
    #[serde(default, skip_serializing_if = "contracts::Requirements::is_empty")]
    pub contracts: contracts::Requirements,
    pub side: String,
    pub schema: u32,
    pub entry: Option<String>,
    pub icon: Option<String>,
    pub banner: Option<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub load_after: Vec<String>,
    #[serde(default)]
    pub load_before: Vec<String>,
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
    #[serde(default)]
    pub resources: BTreeMap<String, String>,
    /// Private Player destination -> relative package file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deploy: BTreeMap<String, String>,
}

impl Manifest {
    pub fn supports_api(&self) -> bool {
        self.api == gatekit_sdk::ABI
    }

    pub fn supports_build(&self, build: u32) -> bool {
        self.builds.is_empty() || self.builds.contains(&build)
    }

    /// Service dependencies affect initialization and failure propagation.
    /// Keep the declared package version requirements unchanged for pinning.
    pub fn required_packages<'a>(&'a self, report: &'a contracts::Report) -> BTreeSet<&'a str> {
        self.dependencies
            .keys()
            .map(String::as_str)
            .chain(report.dependencies(&self.id))
            .collect()
    }

    pub fn candidate(&self) -> contracts::Candidate<'_> {
        contracts::Candidate::new(&self.id, &self.version, &self.contracts)
    }

    pub fn is_native(&self) -> bool {
        self.deploy.keys().any(|path| path.starts_with("bin/"))
            || self
                .entry
                .as_ref()
                .is_some_and(|name| name.to_ascii_lowercase().ends_with(".dll"))
    }

    pub fn is_wasm(&self) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|name| name.to_ascii_lowercase().ends_with(".wasm"))
    }
}

fn text(name: &str, value: &str, limit: usize) -> io::Result<()> {
    if value.trim().is_empty() || value.len() > limit || value.chars().any(char::is_control) {
        return Err(invalid(format!(
            "Invalid or oversized manifest field: {name}"
        )));
    }
    Ok(())
}

pub fn content_packages<'a>(priority: &[String], packages: &'a [Package]) -> Vec<&'a Package> {
    let positions = priority
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect::<BTreeMap<_, _>>();
    let mut ordered = packages.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|p| {
        (
            positions
                .get(p.manifest.id.as_str())
                .copied()
                .unwrap_or(usize::MAX),
            &p.manifest.id,
        )
    });
    ordered
}
