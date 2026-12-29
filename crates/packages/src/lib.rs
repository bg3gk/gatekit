//! Package metadata and module validation shared by installation and activation.
//! Use [`resources`] for typed content and [`changes`] for edits.
//! Resolve a package before deploying files through the game library.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[cfg(feature = "resources")]
pub mod archive;
mod catalog;
pub mod cbor;
pub mod changes;
#[cfg(feature = "resources")]
pub mod lsf;
mod order;
#[cfg(feature = "resources")]
pub mod projection;
pub mod resources;
pub mod stats;
pub mod storage;
pub use catalog::{Catalog, Disabled, Package, operations};
pub use order::{Rule, RuleSource, RuleState, RuleStatus};
pub mod contracts;
mod manifest;
mod module;
pub mod path;
pub use manifest::{id, parse};
pub use module::{native_export, private_wasm, responder_image, wasm, wasm_import, wasm_transform};

pub const LOCALE_FORMATTERS: &str = "locale_formatters";
/// Dispatch entry shared by the operations of a Wasm InAPI provider.
pub const WASM_PROVIDER: &str = "gatekit_provider";
/// An installed package opts in to one isolated task per world.
pub const WASM_WORLD: &str = "gatekit_world";
/// An installed package opts in to one isolated task for the session.
pub const WASM_SESSION: &str = "gatekit_session";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Generator {
    pub wasm: String,
    pub reads: Vec<resources::Key>,
    pub writes: Vec<resources::Key>,
}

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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub generators: BTreeMap<String, Generator>,
    /// Private Player destination -> relative package file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deploy: BTreeMap<String, String>,
}

impl Manifest {
    pub fn supports_api(&self) -> bool {
        self.api == gatekit_sdk::ABI
    }

    pub fn supports_build(&self, build: impl Into<Option<u32>>) -> bool {
        self.builds.is_empty() || build.into().is_some_and(|id| self.builds.contains(&id))
    }

    pub fn incompatibility(&self, build: Option<u32>) -> Option<String> {
        if !self.supports_api() {
            return Some(format!("Requires GateKit API {}", self.api));
        }
        (!self.supports_build(build)).then(|| match build {
            Some(id) => format!("Incompatible with game build {id}"),
            None => format!("Unknown game build. Requires one of {:?}", self.builds),
        })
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
