//! Static package checks. Only bytes, never executable modules, enter the verifier.
use super::{
    source::{self, Inventory},
    *,
};
use contracts::Requirements;
pub use gatekit_packages::id;
use gatekit_packages::{LOCALE_FORMATTERS, native_export, wasm};
use std::io::Cursor;

pub const WASM_LIMIT: u64 = 4 << 20;

/// Apply the same provider identity checks to Cargo artifacts and packages.
pub fn wasm_entry(bytes: &[u8], owner: &str) -> io::Result<Requirements> {
    if bytes.len() as u64 > WASM_LIMIT {
        return Err(invalid("Wasm mod exceeds package limit"));
    }
    let contracts = wasm(bytes)?;
    for export in &contracts.exports {
        if export.operation.rsplit_once('/').map(|(id, _)| id) != Some(owner) {
            return Err(invalid(format!(
                "{owner} cannot export {}",
                export.operation
            )));
        }
    }
    contracts.validate(owner)?;
    Ok(contracts)
}

/// Use the indexed variant even when the DLL is prebuilt.
pub fn archive_stem(name: &str, version: &str, variant: &str) -> io::Result<String> {
    let mut stem = format!("{name}-{version}");
    if !variant.is_empty() {
        stem.push('-');
        stem.push_str(variant);
    }
    gatekit_packages::path::component(&format!("{stem}.gkm"))?;
    Ok(stem)
}

pub fn manifest(bytes: &[u8]) -> io::Result<Manifest> {
    gatekit_packages::parse(bytes, |name| {
        gatekit_packages::path::package_target(name, |leaf| {
            crate::media::stock_images()
                .keys()
                .any(|item| item.eq_ignore_ascii_case(leaf))
        })
    })
}

impl Source {
    pub fn checked_package(&mut self) -> io::Result<(Package, Inventory)> {
        self.checked_index()
            .map(|(package, inventory, _)| (package, inventory))
    }

    /// The inventory and the index refer to the same pinned inputs.
    pub fn checked_index(&mut self) -> io::Result<(Package, Inventory, Index)> {
        if self.folder_name.eq_ignore_ascii_case(".gatekit") {
            return Err(invalid("Reserved GateKitMods directory"));
        }
        let mut m = manifest(&self.bytes("manifest.toml", 64 << 10)?)?;
        self.check_assets(&mut m, false)?;
        let mut warnings = Vec::new();
        let recommended_name =
            gatekit_sdk::package_name(&m.id).ok_or_else(|| invalid("Invalid ID"))?;
        let mut recommend = |kind: &str, actual: &str, name: String| {
            // Keep acronym spelling such as BG3 or UI.
            if !name.eq_ignore_ascii_case(actual)
                || name
                    .bytes()
                    .zip(actual.bytes())
                    .any(|(want, got)| want.is_ascii_uppercase() && !got.is_ascii_uppercase())
            {
                warnings.push(format!("Recommended {kind}: {name} (found {actual})"));
            }
        };
        recommend("directory", &self.folder_name, recommended_name.clone());
        let files = self.inventory()?;
        let index = self.resource_index(&m, &files)?;
        if self.is_archive()
            && let Ok(stem) = archive_stem(&recommended_name, &m.version, &index.variant)
        {
            let actual = self.root.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // Manager keeps a stable filename across installed versions.
            if actual.strip_suffix(".gkm") != Some(&recommended_name) {
                recommend("archive", actual, format!("{stem}.gkm"));
            }
        }
        if let Some(name) = &m.entry
            && m.is_native()
        {
            recommend("native entry", name, format!("{recommended_name}.dll"));
        }
        Ok((
            Package {
                root: self.root.clone(),
                archive: None,
                manifest: m,
                sha256: index.build.clone(),
                recommended_name,
                warnings,
            },
            files,
            index,
        ))
    }

    /// Validate the assembled view without loading any executable. Only
    /// a separate Cargo entry may be absent during author inspection.
    pub fn check_assets(&mut self, m: &mut Manifest, pending_entry: bool) -> io::Result<()> {
        if let Some(file) = m.resources.get("changes") {
            for input in gatekit_packages::changes::inputs(&self.bytes(file, 1 << 20)?)? {
                source::relative(&input)?;
                self.size(&input)?;
            }
        }
        if let Some(dir) = m.resources.get("locales") {
            use gatekit_i18n::Source;
            let mut formatters = BTreeMap::new();
            let prefix = format!("{dir}/");
            let mut files = BTreeMap::new();
            for path in self.files().filter(|path| path.starts_with(&prefix)) {
                let name = &path[prefix.len()..];
                let Some(lang) = Source::language(Path::new(name)).map_err(invalid)? else {
                    continue;
                };
                if name.contains('/') || files.insert(lang, path.clone()).is_some() {
                    return Err(invalid(format!(
                        "Expected one file per language in {dir}: {path}"
                    )));
                }
            }
            if files.is_empty() {
                return Err(invalid(format!("Expected JSON catalogs in {dir}")));
            }
            // Keep only the English master and one translation in memory.
            let english = files.remove_entry("en");
            let mut master: Option<Source> = None;
            for (lang, path) in english.into_iter().chain(files) {
                let bytes = self.bytes(&path, gatekit_i18n::SOURCE_LIMIT as u64)?;
                let src = Source::parse_for_language(
                    &lang,
                    std::str::from_utf8(&bytes).map_err(io::Error::other)?,
                )
                .map_err(|e| invalid(format!("{path}: {e}")))?;
                for (id, params) in src.formatters() {
                    if formatters
                        .entry(id.to_owned())
                        .or_insert_with(|| params.clone())
                        != params
                    {
                        return Err(invalid(format!(
                            "{path}: conflicting parameters for formatter {id}"
                        )));
                    }
                    gatekit_packages::wasm_limits(formatters.len())?;
                }
                if lang == "en" || src.has_owned_messages() {
                    let base = if lang == "en" {
                        &src
                    } else {
                        master.as_ref().ok_or_else(|| {
                            invalid(format!(
                                "Expected an English master for owned messages in {dir}"
                            ))
                        })?
                    };
                    src.validate_translation(base)
                        .map_err(|e| invalid(format!("{path}: {e}")))?;
                }
                if lang == "en" {
                    if let Some(title) = src.literal("mod.title") {
                        m.title = title.into();
                    }
                    if let Some(description) = src.literal("mod.description") {
                        m.description = description.into();
                    }
                    master = Some(src);
                }
            }
            if let Some(file) = m.resources.get(LOCALE_FORMATTERS) {
                let callbacks = gatekit_packages::private_wasm(&self.bytes(file, WASM_LIMIT)?)?;
                if !callbacks.exports.is_empty() {
                    return Err(invalid("Locale formatters cannot publish InAPI operations"));
                }
                for callback in callbacks.imports {
                    let id = callback.operation;
                    if callback.optional
                        || !callback
                            .source
                            .as_deref()
                            .is_some_and(|name| name.starts_with("gatekit:"))
                        || callback.generation != gatekit_sdk::formatter::GENERATION
                        || formatters.remove(&id).is_none()
                    {
                        return Err(invalid(format!("{file}: unexpected locale formatter {id}")));
                    }
                }
            }
            if let Some(id) = formatters.keys().next() {
                return Err(invalid(format!(
                    "Missing locale formatter {id} in resources.locale_formatters"
                )));
            }
            gatekit_i18n::validate_card(&m.title, &m.description).map_err(invalid)?;
        }
        for path in m.resources.values() {
            if !self.is_dir(path) && self.size(path).is_err() {
                return Err(invalid(format!("Missing package resource: {path}")));
            }
        }
        if let Some(effects) = m.resources.get("effects") {
            let prefix = format!("{effects}/Public/");
            let mut resources = self
                .files()
                .filter(|path| path.starts_with(&prefix))
                .peekable();
            if resources.peek().is_none() {
                return Err(invalid("Effects require files under Public"));
            }
            if resources.any(|p| p.to_ascii_lowercase().ends_with(".pak")) {
                return Err(invalid("Effect resources cannot include PAK archives"));
            }
        }
        for (target, path) in &m.deploy {
            self.size(path)?;
            if target.to_lowercase().ends_with(".dll") {
                self.native(path, false)?;
            }
        }
        use gatekit_packages::resources::prepare;
        if m.generators.len() > prepare::MAX_GUESTS {
            return Err(invalid("Too many Prepare generators"));
        }
        let mut remaining = prepare::GRAPH_CODE;
        for generator in m.generators.values() {
            let bytes = self.bytes(&generator.wasm, remaining.min(prepare::CODE) as u64)?;
            prepare::inspect(&bytes)?;
            remaining -= bytes.len();
        }
        for path in self.files() {
            let name = path.rsplit('/').next().unwrap().to_ascii_lowercase();
            if name == "manifest.toml" && path != "manifest.toml" {
                return Err(invalid("Nested or incorrectly named package manifest"));
            }
            let mapped = m.deploy.values().any(|src| src == path);
            if (!mapped && matches!(name.as_str(), "version.dll" | "dwrite.dll" | "dxgi.dll"))
                || matches!(
                    name.as_str(),
                    "gatekit.dll" | "steam_api64.dll" | "galaxy64.dll"
                )
                || name.ends_with(".exe")
                || (name.ends_with(".wasm")
                    && !m.generators.values().any(|g| &g.wasm == path)
                    && m.entry.as_deref() != Some(path)
                    && m.resources.get(LOCALE_FORMATTERS) != Some(path))
                || ((!m.is_native() || (!m.deploy.is_empty() && !mapped)) && name.ends_with(".dll"))
            {
                return Err(invalid(format!("Unexpected executable in package: {path}")));
            }
        }
        for path in m.icon.iter().chain(&m.banner) {
            let bytes = self.bytes(path, 8 << 20)?;
            artwork(&bytes).map_err(|e| invalid(format!("Invalid WebP {path}: {e}")))?;
        }
        if !pending_entry {
            self.entry_contracts(m)?;
        }
        Ok(())
    }

    pub fn verify(&mut self) -> io::Result<Package> {
        Ok(self.checked_package()?.0)
    }

    /// Inspect a supplied plugin without executing it. Author projects without
    /// a Cargo build use the same entry checks as their packaged output.
    fn entry_contracts(&mut self, m: &mut Manifest) -> io::Result<()> {
        if let Some(entry) = &m.entry {
            let generated = if m.is_native() {
                self.native(entry, true)
            } else if m.is_wasm() {
                self.bytes(entry, WASM_LIMIT)
                    .and_then(|bytes| wasm_entry(&bytes, &m.id))
            } else {
                return Err(invalid("Expected a .dll or .wasm entry point"));
            }
            .map_err(|error| io::Error::new(error.kind(), format!("{entry}: {error}")))?;
            m.contracts.merge(generated);
            m.contracts.validate(&m.id)?;
            if !m.engine_provider
                && let Some(op) = m
                    .contracts
                    .exports
                    .iter()
                    .find(|op| gatekit_sdk::exchange::requires_engine_provider(&op.operation))
            {
                return Err(invalid(format!(
                    "Providing {} requires engine_provider and an exact game build",
                    op.operation
                )));
            }
        }
        Ok(())
    }

    fn native(&mut self, entry: &str, plugin: bool) -> io::Result<Requirements> {
        if self.size(entry)? > 256 << 20 {
            return Err(invalid("Native library exceeds 256 MiB"));
        }
        if !self.is_folder() {
            // Verify the selected member in memory, without a system TEMP file.
            native_export(Cursor::new(self.bytes(entry, 256 << 20)?), plugin)
        } else {
            native_export(source::regular(&self.root.join(entry))?, plugin)
        }
    }
}

pub fn artwork(bytes: &[u8]) -> io::Result<image::DynamicImage> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::WebP);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    reader.decode().map_err(io::Error::other)
}

pub fn validate_loader(path: &Path) -> io::Result<()> {
    native_export(source::regular(path)?, false).map(drop)
}
