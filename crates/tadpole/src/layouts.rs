//! Declarative, build-qualified data layouts. Pointer recursion is bounded; names are user evidence.
use crate::{Result, error, memory::Process, scalar::Kind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub type Catalogue = BTreeMap<String, Layout>;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub module: String,
    pub sha256: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub name: String,
    pub size: usize,
    pub fields: Vec<Field>,
    #[serde(default)]
    pub build: Option<Build>,
    #[serde(default)]
    pub evidence: Vec<String>,
}
fn one() -> usize {
    1
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub name: String,
    pub offset: usize,
    #[serde(default = "one")]
    pub count: usize,
    #[serde(default)]
    pub stride: Option<usize>,
    pub value: FieldType,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FieldType {
    Scalar { r#type: Kind },
    Bytes { size: usize },
    Utf8 { size: usize },
    Utf16 { units: usize },
    Pointer { layout: String },
    Struct { layout: String },
}
fn width(field: &FieldType, catalogue: &Catalogue) -> Result<usize> {
    Ok(match field {
        FieldType::Scalar { r#type } => r#type.width(),
        FieldType::Bytes { size } | FieldType::Utf8 { size } => *size,
        FieldType::Utf16 { units } => units
            .checked_mul(2)
            .ok_or_else(|| error("UTF-16 layout overflow"))?,
        FieldType::Pointer { .. } => 8,
        FieldType::Struct { layout } => {
            catalogue
                .get(layout)
                .ok_or_else(|| error(format!("unknown inline layout {layout}")))?
                .size
        }
    })
}
pub fn validate(catalogue: &Catalogue) -> Result<()> {
    if catalogue.len() > 10000 {
        return Err(error("at most 10000 layouts"));
    }
    fn inline(
        name: &str,
        c: &Catalogue,
        ancestors: &mut BTreeSet<String>,
        depth: usize,
    ) -> Result<()> {
        if depth > 64 || !ancestors.insert(name.into()) {
            return Err(error("cyclic/deep inline structure layout"));
        }
        for field in &c[name].fields {
            if let FieldType::Struct { layout } = &field.value {
                inline(layout, c, ancestors, depth + 1)?;
            }
        }
        ancestors.remove(name);
        Ok(())
    }
    for (name, layout) in catalogue {
        if name != &layout.name
            || name.is_empty()
            || layout.size == 0
            || layout.size > 1024 * 1024
            || layout.fields.len() > 4096
        {
            return Err(error(
                "layout requires matching nonempty name, size 1..1MiB and at most 4096 fields",
            ));
        }
        if let Some(build) = &layout.build
            && (build.module.is_empty()
                || build.sha256.len() != 64
                || !build.sha256.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(error("invalid layout build identity"));
        }
        let mut names = BTreeSet::new();
        for field in &layout.fields {
            if field.name.is_empty()
                || !names.insert(&field.name)
                || field.count == 0
                || field.count > 10000
            {
                return Err(error("fields require distinct names and count 1..10000"));
            }
            if let FieldType::Pointer { layout } = &field.value
                && !catalogue.contains_key(layout)
            {
                return Err(error(format!("unknown pointed layout {layout}")));
            }
            let size = width(&field.value, catalogue)?;
            let stride = field.stride.unwrap_or(size);
            let end = (field.count - 1)
                .checked_mul(stride)
                .and_then(|x| x.checked_add(size))
                .and_then(|x| x.checked_add(field.offset))
                .ok_or_else(|| error("layout field arithmetic overflow"))?;
            if size == 0 || stride < size || end > layout.size {
                return Err(error(format!(
                    "field {} lies outside layout {name} or has overlapping array stride",
                    field.name
                )));
            }
        }
    }
    for name in catalogue.keys() {
        inline(name, catalogue, &mut BTreeSet::new(), 0)?;
    }
    Ok(())
}
#[derive(Serialize)]
pub struct Value {
    pub path: String,
    pub address: u64,
    pub kind: String,
    pub value: Option<String>,
    pub hex: Option<String>,
    pub error: Option<String>,
    pub children: Vec<Value>,
}
#[derive(Serialize)]
pub struct Dissection {
    pub layout: String,
    pub address: u64,
    pub fields: Vec<Value>,
    pub bytes_read: usize,
    pub truncated: bool,
    pub consistency: &'static str,
}
struct Reader<'a> {
    source: Source<'a>,
    c: &'a Catalogue,
    budget: usize,
    nodes: usize,
    truncated: bool,
    max_depth: usize,
    builds: BTreeSet<String>,
    output_budget: usize,
}
enum Source<'a> {
    Live(&'a Process),
    Captured {
        address: u64,
        bytes: &'a [u8],
        module_hashes: &'a BTreeMap<String, String>,
    },
}
impl Source<'_> {
    fn read(&self, address: u64, size: usize) -> Result<Vec<u8>> {
        match self {
            Self::Live(p) => p.read(address, size),
            Self::Captured {
                address: base,
                bytes,
                ..
            } => {
                let offset: usize = address
                    .checked_sub(*base)
                    .ok_or_else(|| error("pointer outside captured bytes"))?
                    .try_into()?;
                let end = offset
                    .checked_add(size)
                    .ok_or_else(|| error("captured range overflow"))?;
                Ok(bytes
                    .get(offset..end)
                    .ok_or_else(|| {
                        error("pointer outside captured bytes; no live memory read attempted")
                    })?
                    .to_vec())
            }
        }
    }
    fn qualify(&self, build: &Build) -> Result<()> {
        let actual = match self {
            Self::Live(p) => {
                let module = p
                    .modules()?
                    .into_iter()
                    .find(|m| m.name.eq_ignore_ascii_case(&build.module))
                    .ok_or_else(|| error("layout build module not loaded"))?;
                crate::analysis::file_sha256(std::path::Path::new(&module.path))?
            }
            Self::Captured { module_hashes, .. } => module_hashes
                .iter()
                .find(|(module, _)| module.eq_ignore_ascii_case(&build.module))
                .map(|(_, hash)| hash.clone())
                .ok_or_else(|| {
                    error("captured layout requires a caller-supplied module_hashes build identity")
                })?,
        };
        if !actual.eq_ignore_ascii_case(&build.sha256) {
            return Err(error("layout build hash mismatch"));
        }
        Ok(())
    }
}
impl Reader<'_> {
    fn bytes(&mut self, address: u64, size: usize) -> Result<Vec<u8>> {
        if size > self.budget {
            self.truncated = true;
            return Err(error("layout read byte budget exhausted"));
        }
        self.budget -= size;
        self.source.read(address, size)
    }
    fn object(&mut self, name: &str, address: u64, path: &str, depth: usize) -> Result<Vec<Value>> {
        if depth > self.max_depth {
            self.truncated = true;
            return Err(error("layout pointer depth limit reached"));
        }
        let layout = self
            .c
            .get(name)
            .ok_or_else(|| error("unknown layout"))?
            .clone();
        if let Some(build) = &layout.build {
            let key = format!("{}:{}", build.module, build.sha256);
            if !self.builds.contains(&key) {
                self.source.qualify(build)?;
                self.builds.insert(key);
            }
        }
        address
            .checked_add(layout.size as u64)
            .ok_or_else(|| error("layout address overflow"))?;
        let bytes = self.bytes(address, layout.size)?;
        let mut fields = vec![];
        for field in &layout.fields {
            let size = width(&field.value, self.c)?;
            for index in 0..field.count {
                if self.nodes >= 10000 {
                    self.truncated = true;
                    return Ok(fields);
                }
                self.nodes += 1;
                let offset = field.offset + index * field.stride.unwrap_or(size);
                let at = address + offset as u64;
                let path = if field.count > 1 {
                    format!("{path}.{}[{index}]", field.name)
                } else {
                    format!("{path}.{}", field.name)
                };
                let raw = &bytes[offset..offset + size];
                let hex_size = if matches!(field.value, FieldType::Struct { .. }) {
                    0
                } else {
                    size.saturating_mul(3)
                };
                let output_cost = hex_size.saturating_add(path.len()).saturating_add(128);
                if output_cost > self.output_budget {
                    self.truncated = true;
                    return Ok(fields);
                }
                self.output_budget -= output_cost;
                let mut value = Value {
                    path: path.clone(),
                    address: at,
                    kind: String::new(),
                    value: None,
                    hex: if hex_size == 0 {
                        None
                    } else {
                        Some(crate::analysis::hex(raw))
                    },
                    error: None,
                    children: vec![],
                };
                match &field.value {
                    FieldType::Scalar { r#type } => {
                        value.kind = format!("{:?}", r#type).to_lowercase();
                        value.value = Some(r#type.display(raw)?);
                    }
                    FieldType::Bytes { .. } => value.kind = "bytes".into(),
                    FieldType::Utf8 { .. } => {
                        value.kind = "utf8".into();
                        let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
                        match std::str::from_utf8(&raw[..end]) {
                            Ok(s) => value.value = Some(s.into()),
                            Err(e) => value.error = Some(e.to_string()),
                        }
                    }
                    FieldType::Utf16 { .. } => {
                        value.kind = "utf16".into();
                        let chars: Vec<_> = raw
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|p| u16::from_le_bytes([p[0], p[1]]))
                            .take_while(|c| *c != 0)
                            .collect();
                        match String::from_utf16(&chars) {
                            Ok(s) => value.value = Some(s),
                            Err(e) => value.error = Some(e.to_string()),
                        }
                    }
                    FieldType::Struct { layout } => {
                        value.kind = format!("struct:{layout}");
                        value.hex = None;
                        match self.object(layout, at, &path, depth + 1) {
                            Ok(children) => value.children = children,
                            Err(e) => value.error = Some(e.to_string()),
                        }
                    }
                    FieldType::Pointer { layout } => {
                        value.kind = format!("pointer:{layout}");
                        let pointer = u64::from_le_bytes(raw.try_into().unwrap());
                        value.value = Some(format!("0x{pointer:x}"));
                        if pointer != 0 {
                            match self.object(layout, pointer, &path, depth + 1) {
                                Ok(children) => value.children = children,
                                Err(e) => value.error = Some(e.to_string()),
                            }
                        }
                        match self.bytes(at, 8) {
                            Ok(after) if after != raw => {
                                value.error=Some("pointer changed during recursive read; children are unqualified".into());
                            }
                            Err(e) => value.error = Some(e.to_string()),
                            _ => {}
                        }
                    }
                }
                fields.push(value);
            }
        }
        Ok(fields)
    }
}
pub fn read(
    p: &Process,
    catalogue: &Catalogue,
    name: &str,
    address: u64,
    max_depth: usize,
    max_bytes: usize,
) -> Result<Dissection> {
    read_source(
        Source::Live(p),
        catalogue,
        name,
        address,
        max_depth,
        max_bytes,
        "non-atomic typed view; pointer slots rechecked; no object lifetime/ABA guarantee; names and types are supplied research assertions",
    )
}
/// Interpret an immutable captured address range. Pointer reads never escape that range.
/// Optional build identities come from caller-supplied capture metadata, not a live process.
pub fn decode(
    catalogue: &Catalogue,
    name: &str,
    address: u64,
    bytes: &[u8],
    module_hashes: &BTreeMap<String, String>,
    max_depth: usize,
    max_bytes: usize,
) -> Result<Dissection> {
    if bytes.len() > 16 * 1024 * 1024 || address.checked_add(bytes.len() as u64).is_none() {
        return Err(error("captured layout range exceeds 16MiB or overflows"));
    }
    read_source(
        Source::Captured {
            address,
            bytes,
            module_hashes,
        },
        catalogue,
        name,
        address,
        max_depth,
        max_bytes,
        "immutable captured bytes only; pointer reads outside range reported; build identities are caller-supplied capture assertions",
    )
}
fn read_source(
    source: Source<'_>,
    catalogue: &Catalogue,
    name: &str,
    address: u64,
    max_depth: usize,
    max_bytes: usize,
    consistency: &'static str,
) -> Result<Dissection> {
    validate(catalogue)?;
    if max_depth > 16 || max_bytes == 0 || max_bytes > 16 * 1024 * 1024 {
        return Err(error("layout read max_depth 0..16, max_bytes 1..16MiB"));
    }
    let mut reader = Reader {
        source,
        c: catalogue,
        budget: max_bytes,
        nodes: 0,
        truncated: false,
        max_depth,
        builds: BTreeSet::new(),
        output_budget: max_bytes
            .saturating_mul(4)
            .saturating_add(65536)
            .min(16 * 1024 * 1024),
    };
    let fields = reader.object(name, address, name, 0)?;
    Ok(Dissection {
        layout: name.into(),
        address,
        fields,
        bytes_read: max_bytes - reader.budget,
        truncated: reader.truncated,
        consistency,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn captured_decode_never_reads_live_pointer_targets() {
        let layout:Layout=serde_json::from_value(serde_json::json!({"name":"Node","size":16,"fields":[{"name":"value","offset":0,"value":{"kind":"scalar","type":"i32"}},{"name":"next","offset":8,"value":{"kind":"pointer","layout":"Node"}}]})).unwrap();
        let catalogue = Catalogue::from([("Node".into(), layout)]);
        let mut bytes = vec![0; 32];
        bytes[..4].copy_from_slice(&(-7i32).to_le_bytes());
        bytes[8..16].copy_from_slice(&0x1010u64.to_le_bytes());
        bytes[16..20].copy_from_slice(&42i32.to_le_bytes());
        bytes[24..32].copy_from_slice(&0x2000u64.to_le_bytes());
        let result = decode(
            &catalogue,
            "Node",
            0x1000,
            &bytes,
            &BTreeMap::new(),
            4,
            1024,
        )
        .unwrap();
        assert_eq!(result.fields[0].value.as_deref(), Some("-7"));
        assert_eq!(result.fields[1].children[0].value.as_deref(), Some("42"));
        assert!(
            result.fields[1].children[1]
                .error
                .as_ref()
                .unwrap()
                .contains("outside captured")
        );
        assert!(
            decode(
                &catalogue,
                "Node",
                u64::MAX,
                &bytes,
                &BTreeMap::new(),
                4,
                1024
            )
            .is_err()
        );
    }
    #[test]
    fn validates_cycles_bounds_and_pointer_recursion() {
        let layout:Layout=serde_json::from_value(serde_json::json!({"name":"Node","size":16,"fields":[{"name":"value","offset":0,"value":{"kind":"scalar","type":"i32"}},{"name":"next","offset":8,"value":{"kind":"pointer","layout":"Node"}}]})).unwrap();
        let mut c = Catalogue::from([("Node".into(), layout)]);
        validate(&c).unwrap();
        c.get_mut("Node").unwrap().fields[1].value = FieldType::Struct {
            layout: "Node".into(),
        };
        assert!(validate(&c).is_err());
        c.get_mut("Node").unwrap().fields.pop();
        c.get_mut("Node").unwrap().fields[0].offset = 15;
        assert!(validate(&c).is_err());
    }
}
