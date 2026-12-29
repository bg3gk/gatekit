//! Independent Windows x64 process inspection.
//! Start with [`api`] for operation discovery and [`protocol`] for requests.
//! Use [`analysis`] for offline work and [`jobs`] for long-running operations.
pub mod analysis;
pub mod api;
pub mod assembler;
pub mod candlekeep;
pub mod memory;
#[cfg(feature = "native-sink")]
pub mod native_sink;
pub mod numbers;
pub mod protocol;
pub mod replacement;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub fn error(s: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::other(s.into()).into()
}
pub mod captures;
#[cfg(feature = "dbi")]
pub mod dbi;
pub mod debugger;
pub mod decompiler;
pub mod freeze;
pub mod pe;
pub mod scalar;
pub mod scanner;
pub mod scans;
#[cfg(all(
    feature = "dbi",
    target_env = "msvc",
    not(target_feature = "crt-static"),
    not(doc),
    not(doctest)
))]
compile_error!(
    "Frida devkit uses static CRT: build DBI with RUSTFLAGS=-Ctarget-feature=+crt-static (see README)"
);
pub mod codegen;
pub mod conditions;
pub mod explain;
pub mod exports;
pub mod ffi;
pub mod file;
pub mod inspect;
pub mod jobs;
pub mod layouts;
pub mod location;
pub mod stacks;
pub mod symbols;
#[cfg(test)]
mod test_support;
pub mod traces;

pub mod signatures;

pub mod evidence;
