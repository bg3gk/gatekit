//! Inspect exported contracts without running package code.
use super::{
    WASM_PROVIDER, WASM_SESSION, WASM_TABLES, WASM_WORLD,
    contracts::{Export, Import, Requirements},
    invalid, text, wasm_limits,
};
use gatekit_binary::pe::PeFile;
use std::io::{self, Read, Seek, SeekFrom};
fn generation(value: &str) -> io::Result<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|n| *n != 0 && n.to_string() == value)
        .ok_or_else(|| invalid("Expected a positive decimal operation generation"))
}

/// Decode the SDK export in both offline inspection and live activation.
/// The suffix names the optional feature, including any punctuation in it.
pub fn wasm_import(name: &str) -> io::Result<Option<Import>> {
    callback(name, "gatekit:")
}

/// Decode a participant in an InAPI Transform, separate from batch callbacks.
pub fn wasm_transform(name: &str) -> io::Result<Option<Import>> {
    callback(name, "gatekit_transform:")
}

fn callback(name: &str, prefix: &str) -> io::Result<Option<Import>> {
    let Some(key) = name.strip_prefix(prefix) else {
        return Ok(None);
    };
    let (key, feature) = match key.split_once('?') {
        Some((key, feature)) => {
            text("optional Wasm feature", feature, 256)?;
            (key, Some(feature))
        }
        None => (key, None),
    };
    let (operation, version) = key
        .rsplit_once('@')
        .ok_or_else(|| invalid("Missing Wasm callback generation"))?;
    if operation.len() > 256 {
        return Err(invalid("Oversized Wasm operation"));
    }
    Ok(Some(Import {
        operation: operation.into(),
        generation: generation(version)?,
        optional: feature.is_some(),
        feature: feature.unwrap_or_default().into(),
        source: Some(format!("{prefix}{key}")),
    }))
}

/// Inspect a provider's declarations and individual service callbacks
/// without invoking any guest code.
pub fn wasm(bytes: &[u8]) -> io::Result<Requirements> {
    inspect_wasm(bytes, true)
}

/// Prepare and locale modules cannot start installed tasks.
pub fn private_wasm(bytes: &[u8]) -> io::Result<Requirements> {
    inspect_wasm(bytes, false)
}

fn inspect_wasm(bytes: &[u8], allow_tasks: bool) -> io::Result<Requirements> {
    use wasmparser::{ExternalKind, Parser, Payload, ValType, Validator};
    let fail = |error: wasmparser::BinaryReaderError| invalid(format!("Invalid Wasm: {error}"));
    let types = Validator::new().validate_all(bytes).map_err(fail)?;
    let types = types.as_ref();
    if types.memory_count() != 1 || types.memory_at(0).memory64 || types.memory_at(0).shared {
        return Err(invalid("Expected one private Wasm32 memory"));
    }
    let linear = types.memory_at(0);
    if types.table_count() as usize > WASM_TABLES {
        return Err(invalid(format!("Wasm table count exceeds {WASM_TABLES}")));
    }
    let mut requirements = Requirements::default();
    let mut references = Vec::new();
    let (mut memory, mut buffer) = (false, false);
    let mut provider = false;
    let mut tasks = 0;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(fail)? {
            Payload::ImportSection(section) if section.count() != 0 => {
                return Err(invalid("Wasm imports are unavailable"));
            }
            Payload::StartSection { .. } => return Err(invalid("Unexpected Wasm start function")),
            Payload::CustomSection(section) if section.name() == ".gkops" => {
                if section.data().len() > 64 << 10 || !requirements.exports.is_empty() {
                    return Err(invalid("Expected one bounded Wasm .gkops section"));
                }
                let declarations = operation_metadata(section.data())?;
                if declarations.exports.is_empty() {
                    return Err(invalid("Expected Wasm provider exports in .gkops"));
                }
                references = declarations.imports;
                // The dispatch record addresses each schema with a u8 index.
                if declarations.exports.len() > usize::from(u8::MAX) + 1 {
                    return Err(invalid("Too many Wasm provider operations"));
                }
                requirements.exports = declarations.exports;
                requirements.exports.sort();
                if requirements
                    .exports
                    .windows(2)
                    .any(|pair| pair[0].operation == pair[1].operation)
                {
                    return Err(invalid("Duplicate Wasm provider operation"));
                }
            }
            Payload::ExportSection(section) => {
                for entry in section {
                    let entry = entry.map_err(fail)?;
                    if entry.name == "memory" {
                        memory = entry.kind == ExternalKind::Memory;
                        continue;
                    }
                    let parameters: &[ValType] = if entry.name == "gatekit_buffer" {
                        buffer = true;
                        &[]
                    } else if entry.name == WASM_PROVIDER {
                        provider = true;
                        &[ValType::I32]
                    } else if matches!(entry.name, WASM_WORLD | WASM_SESSION) {
                        if !allow_tasks {
                            return Err(invalid("Wasm tasks require a package entry"));
                        }
                        tasks += 1;
                        &[ValType::I32]
                    } else if let Some(import) =
                        wasm_import(entry.name)?.or(wasm_transform(entry.name)?)
                    {
                        if requirements.imports.iter().any(|other| {
                            other.operation == import.operation
                                && other.generation == import.generation
                        }) {
                            return Err(invalid("Duplicate Wasm callback for one operation"));
                        }
                        requirements.imports.push(import);
                        wasm_limits(requirements.imports.len())?;
                        &[ValType::I32]
                    } else {
                        continue;
                    };
                    if entry.kind != ExternalKind::Func {
                        return Err(invalid(format!(
                            "Expected a Wasm function for {}",
                            entry.name
                        )));
                    }
                    let function = types[types.core_function_at(entry.index)].unwrap_func();
                    if function.params() != parameters || function.results() != [ValType::I32] {
                        return Err(invalid(format!(
                            "Invalid Wasm signature for {}",
                            entry.name
                        )));
                    }
                }
            }
            _ => {}
        }
    }
    if provider == requirements.exports.is_empty() {
        return Err(invalid(
            "Wasm provider requires both gatekit_provider and .gkops exports",
        ));
    }
    if !memory || !buffer || (tasks == 0 && requirements.is_empty()) {
        return Err(invalid(
            "Expected memory, gatekit_buffer and at least one Wasm callback",
        ));
    }
    // Larger declared maxima are legal. Wasmi checks subsequent growth.
    // Related operations share one provider instance. Other callbacks
    // keep their own instance and an equal share of the generation limits.
    let (bytes, elements) =
        wasm_limits(requirements.imports.len() + usize::from(provider) + tasks)?;
    // Outbound calls use the provider's instance. They declare dependencies
    // but never allocate another callback or import a Wasm function.
    requirements.imports.extend(references);
    if linear.initial > (bytes as u64 >> linear.page_size_log2.unwrap_or(16)) {
        return Err(invalid(format!(
            "Initial Wasm memory exceeds {bytes} bytes per callback"
        )));
    }
    for index in 0..types.table_count() {
        let table = types.table_at(index);
        if table.table64 || table.shared {
            return Err(invalid("Expected a private Wasm32 table"));
        }
        if table.initial > elements as u64 {
            return Err(invalid(format!(
                "Initial Wasm table exceeds {elements} elements per callback"
            )));
        }
    }
    Ok(requirements)
}

fn library<R: Read + Seek>(mut file: R) -> io::Result<PeFile<R>> {
    file.seek(SeekFrom::Start(0x3c))?;
    let mut nt = [0; 4];
    file.read_exact(&mut nt)?;
    file.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(nt)) + 22))?;
    let mut flags = [0; 2];
    file.read_exact(&mut flags)?;
    if u16::from_le_bytes(flags) & 0x2002 != 0x2002 {
        return Err(invalid("Entry must be an executable AMD64 DLL"));
    }
    PeFile::from_reader(file).map_err(io::Error::other)
}

fn entry(image: &mut PeFile<impl Read + Seek>, name: &str, sole: bool) -> io::Result<()> {
    let exports = image
        .info
        .directories
        .first()
        .filter(|dir| dir.address != 0 && dir.size >= 40)
        .ok_or_else(|| invalid("DLL has no export directory"))?;
    let header = image
        .read_rva(u64::from(exports.address), 40)
        .map_err(io::Error::other)?;
    for field in [20, 24] {
        if u32::from_le_bytes(header[field..field + 4].try_into().unwrap()) > 8192 {
            return Err(invalid("Too many DLL exports"));
        }
    }
    let symbols = image.exports().map_err(io::Error::other)?;
    if sole && (symbols.len() != 1 || symbols[0].names.len() != 1) {
        return Err(invalid("Expected only the responder entry point"));
    }
    let mut matches = symbols
        .iter()
        .flat_map(|s| s.names.iter().filter(|n| *n == name).map(move |_| s));
    let symbol = matches
        .next()
        .ok_or_else(|| invalid(format!("Missing {name} export")))?;
    if symbol.forwarded.is_some()
        || matches.next().is_some()
        || !image.info.sections.iter().any(|s| {
            s.characteristics & 0x20000000 != 0
                && symbol
                    .rva
                    .checked_sub(s.rva)
                    .is_some_and(|d| d < s.raw_size.min(s.virtual_size))
        })
    {
        return Err(invalid(format!(
            "Expected a unique, executable, non-forwarded {name} export"
        )));
    }
    image
        .raw_span(u64::from(symbol.rva))
        .map_err(io::Error::other)?;
    Ok(())
}

fn metadata(image: &mut PeFile<impl Read + Seek>, name: &str) -> io::Result<Vec<u8>> {
    let mut sections = image.info.sections.iter().filter(|s| s.name == name);
    let Some(section) = sections.next() else {
        return Ok(Vec::new());
    };
    if sections.next().is_some()
        || section.characteristics & 0xe0000000 != 0x40000000
        || section.virtual_size > section.raw_size
        || section.virtual_size > 64 << 10
    {
        return Err(invalid(format!(
            "Expected one bounded read-only {name} section"
        )));
    }
    let bytes = image
        .read_rva(u64::from(section.rva), section.virtual_size as usize)
        .map_err(io::Error::other)?;
    Ok(bytes)
}

pub fn native_export(file: impl Read + Seek, plugin: bool) -> io::Result<Requirements> {
    let mut image = library(file)?;
    if !plugin {
        return Ok(Requirements::default());
    }
    entry(&mut image, "GateKitPluginInit", false)?;
    operation_metadata(&metadata(&mut image, ".gkops")?)
}

/// Inspect the installed plugin or its single-function replacement before activation.
pub fn responder_image(file: impl Read + Seek, installed: bool) -> io::Result<(u32, Vec<u8>)> {
    use gatekit_sdk::exchange::{UNIT_EXPORT, UNIT_SECTION};
    let mut image = library(file)?;
    if installed {
        entry(&mut image, "GateKitPluginInit", false)?;
    } else {
        entry(&mut image, UNIT_EXPORT, true)?;
    }
    Ok((image.info.image_size, metadata(&mut image, UNIT_SECTION)?))
}

fn operation_metadata(bytes: &[u8]) -> io::Result<Requirements> {
    let mut data = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    let mut requirements = Requirements::default();
    // The linker may pad between independently retained declarations.
    while !data.trim_start_matches('\0').is_empty() {
        let (line, rest) = data
            .trim_start_matches('\0')
            .split_once('\n')
            .ok_or_else(|| invalid("Truncated .gkops declaration"))?;
        data = rest;
        let mut fields = line.split('\t');
        let [
            Some("GK1"),
            Some(kind),
            Some(operation),
            Some(version),
            Some(feature),
            Some(source),
            None,
        ] = std::array::from_fn(|_| fields.next())
        else {
            return Err(invalid("Malformed .gkops declaration"));
        };
        let generation = generation(version)?;
        text("operation source", source, 512)?;
        match kind {
            "export" if feature.is_empty() => requirements.exports.push(Export {
                operation: operation.to_owned(),
                generation,
            }),
            "required" | "optional" => requirements.imports.push(Import {
                operation: operation.to_owned(),
                generation,
                optional: kind == "optional",
                feature: feature.to_owned(),
                source: Some(source.to_owned()),
            }),
            _ => return Err(invalid("Unknown .gkops declaration")),
        }
    }
    Ok(requirements)
}
