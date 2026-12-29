//! GateKitMods packages. Discovery and installation never run package code.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

mod catalog;
pub(crate) use catalog::discovered;
pub use gatekit_packages::{
    Catalog, Disabled, Manifest, Package, Rule, RuleSource, RuleState, RuleStatus, contracts,
    operations,
};
#[cfg(test)]
use gatekit_packages::{WASM_MEMORY_BYTES, WASM_SCRATCH_BYTES, wasm_import, wasm_limits};
#[cfg(test)]
pub(crate) mod tests;
mod transaction;
pub use catalog::{
    catalog, check_update, preview, preview_enable, profile_catalog, select, set_enabled,
};
pub(crate) use source::Layout as ResourceLayout;
use source::Source;
pub use transaction::{install, recover, uninstall};
pub use transaction::{install_reviewed, managed, uninstall_profile, uninstall_reviewed};
pub(crate) use transaction::{project_reviewed, projected, write_new};
pub(crate) use validate::validate_loader;

pub use gatekit_session::packages::{Pinned, pin, selected, verify};
use gatekit_session::packages::{source, validate};

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}
