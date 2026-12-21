use super::{Manifest, invalid, path, text};
use semver::{Version, VersionReq};
use std::{collections::BTreeSet, io};

fn segment(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn id(name: &str) -> io::Result<()> {
    if gatekit_sdk::valid_package_id(name) {
        return path::relative(name);
    }
    Err(invalid(format!(
        "Expected a lowercase publisher/package ID: {name:?}"
    )))
}

/// Validate package declarations, delegating private destinations to the installation.
pub fn parse(bytes: &[u8], check_target: impl Fn(&str) -> io::Result<()>) -> io::Result<Manifest> {
    let data = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    let m: Manifest = toml::from_str(data)
        .map_err(|error| invalid(format!("manifest.toml: {}", error.message())))?;
    id(&m.id)?;
    for (name, generator) in &m.generators {
        path::component(name)?;
        path::relative(&generator.wasm)?;
        if !generator.wasm.ends_with(".wasm")
            || generator.writes.is_empty()
            || m.entry.as_ref() == Some(&generator.wasm)
            || m.resources.get(super::LOCALE_FORMATTERS) == Some(&generator.wasm)
        {
            return Err(invalid(
                "Expected a separate Prepare guest with declared outputs",
            ));
        }
    }
    if m.api == 0 || m.builds.contains(&0) || !matches!(m.side.as_str(), "client" | "host") {
        return Err(invalid(
            "Expected positive API and builds, and side client or host",
        ));
    }
    m.contracts.validate(&m.id)?;
    if !m.contracts.is_empty() && m.entry.is_none() {
        return Err(invalid("Runtime operations require a package entry"));
    }
    if !m.contracts.exports.is_empty() && !m.is_native() {
        return Err(invalid(
            "Only a native entry can provide operations. Native and Wasm entries can import them.",
        ));
    }
    if m.engine_provider && (!m.is_native() || m.entry.is_none()) {
        return Err(invalid("An engine provider requires a native entry"));
    }
    if m.builds.is_empty()
        && (m.engine_provider
            || !m.deploy.is_empty()
            || m.resources.contains_key("effects")
            || m.resources.contains_key("changes"))
    {
        return Err(invalid(
            "Engine providers and game resources require explicit game builds",
        ));
    }
    if !m.resources.contains_key("locales") {
        gatekit_i18n::validate_card(&m.title, &m.description).map_err(invalid)?;
    }
    if let Some(file) = m.resources.get(super::LOCALE_FORMATTERS)
        && (!m.resources.contains_key("locales")
            || !file.to_ascii_lowercase().ends_with(".wasm")
            || m.entry
                .as_ref()
                .is_some_and(|e| e.eq_ignore_ascii_case(file))
            || m.deploy
                .values()
                .any(|value| value.eq_ignore_ascii_case(file)))
    {
        return Err(invalid(
            "locale_formatters requires locales and a separate private .wasm file",
        ));
    }
    text("author", &m.author, 256)?;
    text("version", &m.version, 128)?;
    Version::parse(&m.version).map_err(io::Error::other)?;
    for (dep, requirement) in &m.dependencies {
        id(dep)?;
        VersionReq::parse(requirement)
            .map_err(|e| invalid(format!("Invalid version range for {dep}: {e}")))?;
    }
    for target in m.load_after.iter().chain(&m.load_before) {
        id(target)?;
        if target == &m.id {
            return Err(invalid("Self-referencing load recommendation"));
        }
    }
    for conflict in &m.conflicts {
        id(conflict)?;
        if conflict == &m.id || m.dependencies.contains_key(conflict) {
            return Err(invalid(format!("Contradictory conflict with {conflict}")));
        }
    }
    for path in m
        .entry
        .iter()
        .chain(&m.icon)
        .chain(&m.banner)
        .chain(m.resources.values())
    {
        path::relative(path)?;
    }
    if m.resources
        .keys()
        .any(|key| !segment(&key.replace('_', "-")))
    {
        return Err(invalid("Resource keys must be lowercase identifiers"));
    }
    if m.entry.is_some() && !m.deploy.is_empty() {
        return Err(invalid(
            "A deployment package cannot also have a plugin entry",
        ));
    }
    let mut targets = BTreeSet::new();
    for (target, input) in &m.deploy {
        path::relative(input)?;
        check_target(target)?;
        if !targets.insert(target.to_lowercase()) {
            return Err(invalid("Duplicate package destination"));
        }
        if target.to_lowercase().ends_with(".dll") != input.to_lowercase().ends_with(".dll") {
            return Err(invalid("DLL sources must map to DLL destinations"));
        }
    }
    Ok(m)
}
