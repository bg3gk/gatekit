//! Selected metadata from BG3 LSOF resources. V2 attributes share an opaque
//! owner key. V3 attributes form explicit linked lists headed by the node.
use super::archive::{MAX, bytes, decompress, u32le};
use crate::invalid as fail;
use std::{collections::BTreeMap, io};
pub mod observations;

#[derive(Debug)]
pub struct Node {
    pub name: String,
    pub parent: Option<usize>,
    pub attrs: BTreeMap<String, String>,
}

pub fn guid(raw: &[u8]) -> io::Result<String> {
    // BG3 LSX writes a little-endian GUID, including each final 16-bit pair.
    let [a, b, c, d, e, f, g, h] =
        std::array::from_fn(|i| bytes::<2>(raw, 2 * i).map(u16::from_le_bytes));
    Ok(format!(
        "{:04x}{:04x}-{:04x}-{:04x}-{:04x}-{:04x}{:04x}{:04x}",
        b?, a?, c?, d?, e?, f?, g?, h?
    ))
}

fn value(ty: u32, raw: &[u8]) -> io::Result<Option<String>> {
    Ok(Some(match ty {
        1 | 19 | 27 => bytes::<1>(raw, 0)?[0].to_string(),
        2 | 3 => u16::from_le_bytes(bytes(raw, 0)?).to_string(),
        4 | 5 => u32le(raw, 0)?.to_string(),
        6 => f32::from_le_bytes(bytes(raw, 0)?).to_string(),
        7 => f64::from_le_bytes(bytes(raw, 0)?).to_string(),
        12 => {
            if raw.len() != 12 {
                return Err(fail("Invalid LSF fvec3 length"));
            }
            let [x, y, z] = std::array::from_fn(|i| {
                f32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap())
            });
            format!("{x} {y} {z}")
        }
        13 => {
            if raw.len() != 16 {
                return Err(fail("Invalid LSF fvec4 length"));
            }
            let [x, y, z, w] = std::array::from_fn(|i| {
                f32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap())
            });
            format!("{x} {y} {z} {w}")
        }
        20..=23 => std::str::from_utf8(raw)
            .map_err(io::Error::other)?
            .trim_end_matches('\0')
            .into(),
        24 | 26 | 32 => u64::from_le_bytes(bytes(raw, 0)?).to_string(),
        31 => guid(raw)?,
        _ => return Ok(None),
    }))
}

struct Regions {
    strings: Vec<u8>,
    nodes: Vec<u8>,
    attributes: Vec<u8>,
    values: Vec<u8>,
    long: bool,
    budget: usize,
}

fn sections(raw: &[u8], budget: usize) -> io::Result<Regions> {
    let version = u32le(raw, 4)?;
    if &raw[..4] != b"LSOF" || !(5..=7).contains(&version) {
        return Err(fail("Unsupported BG3 metadata resource"));
    }
    read_sections(raw, budget, version)
}

fn read_sections(raw: &[u8], mut budget: usize, version: u32) -> io::Result<Regions> {
    let build_end = if version < 5 { 12 } else { 16 };
    let key_size = if version >= 6 { 8 } else { 0 };
    let mut at = build_end + 40 + key_size;
    let flags = bytes::<1>(raw, at - 8)?[0];
    let long = u32le(raw, at - 4)? == 1;
    let mut region = |head: usize| -> io::Result<Vec<u8>> {
        let size = u32le(raw, head)? as usize;
        let compressed = u32le(raw, head + 4)? as usize;
        let method = if compressed == 0 { 0 } else { flags & 15 };
        let len = if method == 0 { size } else { compressed };
        budget = budget
            .checked_sub(size)
            .ok_or_else(|| fail("LSF exceeds its decompression limit"))?;
        let chunk = raw
            .get(at..at + len)
            .ok_or_else(|| fail("Truncated LSF data"))?;
        at += len;
        decompress(chunk, size, method, head != build_end)
    };
    let strings = region(build_end)?;
    let nodes = region(build_end + 8 + key_size)?;
    let attributes = region(build_end + 16 + key_size)?;
    let values = region(build_end + 24 + key_size)?;
    if version < 5 && at != raw.len() {
        return Err(fail("Unexpected LSOF bank trailing data"));
    }
    Ok(Regions {
        strings,
        nodes,
        attributes,
        values,
        long,
        budget,
    })
}

fn symbols(strings: &[u8]) -> io::Result<BTreeMap<u32, &str>> {
    let mut names = BTreeMap::new();
    let buckets = u32le(strings, 0)?;
    if buckets > 65536 {
        return Err(fail("Invalid LSF name index"));
    }
    let mut at = 4;
    for bucket in 0..buckets {
        let count = u16::from_le_bytes(bytes(strings, at)?);
        at += 2;
        for slot in 0..count {
            let len = u16::from_le_bytes(bytes(strings, at)?) as usize;
            at += 2;
            if len > 1024 || names.len() >= 65536 {
                return Err(fail("Oversized LSF symbol table"));
            }
            let name = strings
                .get(at..at + len)
                .ok_or_else(|| fail("Invalid LSF symbol"))?;
            names.insert(
                (bucket << 16) | slot as u32,
                std::str::from_utf8(name).map_err(io::Error::other)?,
            );
            at += len;
        }
    }
    Ok(names)
}

// Globals can contain hundreds of thousands of unrelated nodes. Only extract
// its unique named ScratchBuffer. Looking for magic bytes can match a string
// table entry or an unrelated level's ECS data.
pub fn new_age(raw: &[u8]) -> io::Result<Vec<u8>> {
    let Regions {
        strings,
        attributes,
        mut values,
        long,
        ..
    } = sections(raw, 64 << 20)?;
    let names = symbols(&strings)?;
    let mut offset = 0;
    let mut range = None;
    let rows = attributes.chunks_exact(if long { 16 } else { 12 });
    if !rows.remainder().is_empty() {
        return Err(fail("Truncated global attribute table"));
    }
    for row in rows {
        let kind = u32le(row, 4)?;
        if long {
            offset = u32le(row, 12)? as usize;
        }
        let end = offset + (kind >> 6) as usize;
        if end > values.len() {
            return Err(fail("Invalid global attribute range"));
        }
        if kind & 63 == 25
            && names.get(&u32le(row, 0)?) == Some(&"NewAge")
            && range.replace(offset..end).is_some()
        {
            return Err(fail("Ambiguous NewAge component data"));
        }
        offset = end;
    }
    let range = range.ok_or_else(|| fail("Missing NewAge component data"))?;
    values.copy_within(range.clone(), 0);
    values.truncate(range.len());
    Ok(values)
}

/// Extract only the root GateKit region of a compact BG3 save. Payload
/// fields on other objects are unrelated, even when their bytes match.
pub fn gatekit_payload(raw: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let r = sections(raw, 64 << 20)?;
    if r.long {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Extended save node layout",
        ));
    }
    let names = symbols(&r.strings)?;
    let label = |row: &[u8]| {
        names
            .get(&u32le(row, 0)?)
            .copied()
            .ok_or_else(|| fail("Invalid save symbol"))
    };
    let (nodes, tail) = r.nodes.as_chunks::<12>();
    let (attrs, rest) = r.attributes.as_chunks::<12>();
    if !tail.is_empty() || !rest.is_empty() || nodes.is_empty() {
        return Err(fail("Invalid save tables"));
    }
    let mut head = None;
    for node in nodes {
        if label(node)? == "GateKit"
            && u32le(node, 8)? == u32::MAX
            && head.replace(u32le(node, 4)? as usize).is_some()
        {
            return Err(fail("Duplicate GateKit region"));
        }
    }
    let Some(head) = head else { return Ok(None) };
    let field = attrs
        .get(head)
        .ok_or_else(|| fail("Missing GateKit payload"))?;
    let owner = u32le(field, 8)?;
    if nodes
        .iter()
        .filter(|node| u32le(*node, 4).ok() == Some(head as u32))
        .count()
        != 1
    {
        return Err(fail("Ambiguous GateKit region"));
    }
    let mut offset = 0;
    let mut payload = None;
    for (index, row) in attrs.iter().enumerate() {
        let kind = u32le(row, 4)?;
        let end = offset + (kind >> 6) as usize;
        let bytes = r
            .values
            .get(offset..end)
            .ok_or_else(|| fail("Invalid save value range"))?;
        if u32le(row, 8)? == owner {
            if index != head || label(row)? != "Payload" || kind & 63 != 25 {
                return Err(fail("Unexpected GateKit region fields"));
            }
            payload = Some(bytes.to_vec());
        }
        offset = end;
    }
    Ok(payload)
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "requires a save archive and its independently extracted payload"]
fn saved_payload() -> io::Result<()> {
    let mut archive = crate::archive::Archive::open(std::path::Path::new(
        &std::env::var_os("GATEKIT_LSV").unwrap(),
    ))?;
    let raw = archive.read_bounded("Globals.lsf", 64 << 20)?;
    let expected = std::fs::read(std::env::var_os("GATEKIT_PAYLOAD").unwrap())?;
    assert_eq!(gatekit_payload(&raw)?.as_deref(), Some(expected.as_slice()));
    Ok(())
}

pub fn decode(raw: &[u8]) -> io::Result<Vec<Node>> {
    tree(raw, MAX, 32768)
}

/// Inspect only fields needed to identify resources. The large timeline
/// budget and the older bank layouts do not apply to activation or save data.
pub fn decode_catalog(raw: &[u8]) -> io::Result<Vec<Node>> {
    let version = u32le(raw, 4)?;
    let regions = if raw.starts_with(b"LSOF") && matches!(version, 2..=4) {
        // Published game banks with 32-bit engine builds use the compact
        // compressed v2 layout or uncompressed v3/v4 linked attributes.
        let supported = match (version, u32le(raw, 44)?, u32le(raw, 48)?) {
            (2, 0x22, 0) => true,
            (3 | 4, 0, 1) => [16, 24, 32, 40]
                .iter()
                .all(|&offset| u32le(raw, offset).ok() == Some(0)),
            _ => false,
        };
        if !supported {
            return Err(fail("Unsupported LSOF bank header"));
        }
        read_sections(raw, MAX, version)?
    } else {
        sections(raw, MAX * 2)?
    };
    // The largest retail timeline contains 295,171 nodes. Avoid retaining
    // unrelated text, vectors or effect properties for these nodes.
    read_tree(regions, 327680, |name| {
        matches!(
            name,
            "UUID"
                | "ID"
                | "MapKey"
                | "Name"
                | "Stats"
                | "TableUUID"
                | "ProgressionTableUUID"
                | "SourceFile"
                | "GTexFileName"
                | "SoundEvent"
                | "SoundEventUUID"
                | "TimelineId"
                | "DialogNodeId"
                | "ReferenceId"
        )
    })
}

/// Return a sparse set of short-format save records containing an exact UUID
/// field. Keys and parents are indices in the original file. Multiple records
/// may reference one UUID. The caller must establish which record owns it.
/// This does not interpret opaque buffers, entity IDs or story conditions.
#[cfg(feature = "portrait-research")]
pub fn save_references(raw: &[u8], ids: &[&str]) -> io::Result<BTreeMap<usize, Node>> {
    if raw.len() > 48 << 20 || raw.len() < 64 || !raw.starts_with(b"LSOF") {
        return Err(fail("Invalid save research input"));
    }
    references(&sections(raw, 48 << 20)?, ids)
}

#[cfg(feature = "portrait-research")]
fn references(r: &Regions, ids: &[&str]) -> io::Result<BTreeMap<usize, Node>> {
    let (attributes, tail) = r.attributes.as_chunks::<12>();
    let (nodes, remainder) = r.nodes.as_chunks::<12>();
    if r.long
        || ids.is_empty()
        || ids.len() > 8
        || ids.iter().any(|id| !crate::changes::valid_uuid(id))
        || !tail.is_empty()
        || !remainder.is_empty()
        || attributes.len() > 600_000
        || nodes.len() > 300_000
    {
        return Err(fail("Invalid save reference bounds"));
    }
    let symbols = symbols(&r.strings)?;
    let label = |row: &[u8]| {
        symbols
            .get(&u32le(row, 0)?)
            .copied()
            .ok_or_else(|| fail("Invalid save symbol"))
    };
    let mut offsets = Vec::with_capacity(attributes.len() + 1);
    let mut offset = 0;
    let mut selected = BTreeMap::new();
    // V2 keys need not equal a node index. Resolve only complete typed
    // values, then associate them through the owning node's first field.
    for row in attributes {
        let kind = u32le(row, 4)?;
        offsets.push(offset);
        let end = offset + (kind >> 6) as usize;
        let bytes = r
            .values
            .get(offset..end)
            .ok_or_else(|| fail("Invalid save reference range"))?;
        offset = end;
        let candidate = match (kind & 63, bytes.len()) {
            (31, 16) => guid(bytes)?,
            (20..=23, 36 | 37) => std::str::from_utf8(bytes)
                .map_err(io::Error::other)?
                .trim_end_matches('\0')
                .to_owned(),
            _ => continue,
        };
        if ids.iter().any(|id| id.eq_ignore_ascii_case(&candidate)) {
            selected.insert(u32le(row, 8)?, (None, BTreeMap::new()));
            if selected.len() > 128 {
                return Err(fail("Too many matching save records"));
            }
        }
    }
    offsets.push(offset);
    for (index, row) in attributes.iter().enumerate() {
        let Some((first, fields)) = selected.get_mut(&u32le(row, 8)?) else {
            continue;
        };
        first.get_or_insert(index);
        let bytes = &r.values[offsets[index]..offsets[index + 1]];
        let ty = u32le(row, 4)? & 63;
        if fields.len() >= 128 || matches!(ty, 20..=23) && bytes.len() > 1024 {
            return Err(fail("Oversized save reference record"));
        }
        if fields.insert(label(row)?, value(ty, bytes)?).is_some() {
            return Err(fail("Repeated save reference field"));
        }
    }
    let mut matched = BTreeMap::new();
    for (index, node) in nodes.iter().enumerate() {
        let head = u32le(node, 4)?;
        if head == u32::MAX {
            continue;
        }
        let row = attributes
            .get(head as usize)
            .ok_or_else(|| fail("Missing save attribute"))?;
        let Some((first, fields)) = selected.get_mut(&u32le(row, 8)?) else {
            continue;
        };
        let parent = u32le(node, 8)?;
        let parent = (parent != u32::MAX).then_some(parent as usize);
        if first.take() != Some(head as usize) || parent.is_some_and(|p| p >= index) {
            return Err(fail("Ambiguous save reference owner"));
        }
        let attrs = std::mem::take(fields)
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v)))
            .collect();
        matched.insert(
            index,
            Node {
                name: label(node)?.to_owned(),
                parent,
                attrs,
            },
        );
    }
    if matched.len() != selected.len() {
        return Err(fail("Unattached save reference"));
    }
    Ok(matched)
}

/// The short Globals format joins a saved entity to its gameplay UUID by
/// Creators/Creator. Extract only requested party members. Other components
/// can reference the same entity and cannot establish this correspondence.
#[cfg(feature = "portrait-research")]
#[derive(Debug, Eq, PartialEq)]
pub struct Creator {
    pub actor: String,
    pub template: String,
}

#[cfg(feature = "portrait-research")]
pub fn creators(raw: &[u8], owners: &[[u8; 16]]) -> io::Result<BTreeMap<[u8; 16], Creator>> {
    selected_creators(&sections(raw, 64 << 20)?, owners)
}

#[cfg(feature = "portrait-research")]
fn selected_creators(r: &Regions, owners: &[[u8; 16]]) -> io::Result<BTreeMap<[u8; 16], Creator>> {
    let mut actors = BTreeMap::new();
    if r.long || owners.is_empty() {
        return Ok(actors);
    }
    if owners.len() > 64
        || !r.attributes.len().is_multiple_of(12)
        || !r.nodes.len().is_multiple_of(12)
    {
        return Err(fail("Invalid character metadata bounds"));
    }
    let names = symbols(&r.strings)?;
    let name = |row: &[u8]| {
        names
            .get(&u32le(row, 0)?)
            .copied()
            .ok_or_else(|| fail("Invalid character metadata symbol"))
    };
    let attributes = r.attributes.as_chunks::<12>().0;
    let nodes = r.nodes.as_chunks::<12>().0;
    let mut first = std::collections::BTreeSet::new();
    for (idx, node) in nodes.iter().enumerate() {
        if name(node)? != "Creator" {
            continue;
        }
        let parent = u32le(node, 8)? as usize;
        if parent >= idx || name(&nodes[parent])? != "Creators" {
            continue;
        }
        let at = u32le(node, 4)? as usize;
        if at >= attributes.len() || first.len() >= 65536 || !first.insert(at) {
            return Err(fail("Invalid or shared Creator row"));
        }
    }
    let mut offset = 0usize;
    let mut keys = BTreeMap::new();
    for (idx, row) in attributes.iter().enumerate() {
        let kind = u32le(row, 4)?;
        let end = offset + (kind >> 6) as usize;
        let bytes = r
            .values
            .get(offset..end)
            .ok_or_else(|| fail("Invalid Creator value"))?;
        offset = end;
        let key = u32le(row, 8)?;
        if let Some(&last) = keys.get(&key)
            && idx > last
        {
            return Err(fail("Repeated Creator fields"));
        }
        if !first.contains(&idx) || name(row)? != "Entity" || kind != (16 << 6 | 31) {
            continue;
        }
        let entity: [u8; 16] = bytes
            .try_into()
            .map_err(|_| fail("Invalid Creator entity"))?;
        if !owners.contains(&entity) {
            continue;
        }
        // V2 ownership keys are opaque. Never join values from neighboring nodes.
        let field = |i: usize, label: &str, ty: u32, len: usize, at: usize| -> io::Result<&[u8]> {
            let other = attributes
                .get(idx + i)
                .ok_or_else(|| fail("Truncated Creator"))?;
            if name(other)? != label
                || u32le(other, 8)? != key
                || u32le(other, 4)? != ((len as u32) << 6 | ty)
            {
                return Err(fail("Unexpected Creator attribute"));
            }
            r.values
                .get(offset + at..offset + at + len)
                .ok_or_else(|| fail("Truncated Creator value"))
        };
        let separate_uuid = match field(1, "TemplateType", 1, 1, 0)? {
            [0] => true,
            [1] => false,
            _ => continue,
        };
        let template = std::str::from_utf8(field(2, "TemplateID", 22, 37, 1)?)
            .map_err(io::Error::other)?
            .strip_suffix('\0')
            .filter(|s| crate::changes::valid_uuid(s))
            .ok_or_else(|| fail("Invalid Creator template"))?;
        // A type 1 Creator uses the placed character's TemplateID directly.
        // Only a type 0 Creator carries a distinct instance UUID.
        let (actor, last) = if separate_uuid {
            (guid(field(3, "UUID", 31, 16, 38)?)?, idx + 3)
        } else {
            (template.to_ascii_lowercase(), idx + 2)
        };
        if !crate::changes::valid_uuid(&actor)
            || actors.values().any(|c: &Creator| c.actor == actor)
            || actors
                .insert(
                    entity,
                    Creator {
                        actor,
                        template: template.into(),
                    },
                )
                .is_some()
        {
            return Err(fail("Ambiguous Creator identity"));
        }
        keys.insert(key, last);
    }
    Ok(actors)
}

#[cfg(all(test, feature = "portrait-research"))]
fn creator_fixture() -> (Regions, &'static str) {
    let names = [
        "Creators",
        "Creator",
        "Entity",
        "TemplateType",
        "TemplateID",
        "UUID",
    ];
    let mut strings = vec![1, 0, 0, 0, names.len() as u8, 0];
    for name in names {
        strings.extend_from_slice(&(name.len() as u16).to_le_bytes());
        strings.extend_from_slice(name.as_bytes());
    }
    let template = "7b532ee4-f59d-418c-8eff-7b6df269c355";
    let mut values = vec![7; 16];
    values.push(0);
    values.extend_from_slice(template.as_bytes());
    values.push(0);
    values.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    let words = |v: &[u32]| v.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>();
    let regions = Regions {
        strings,
        nodes: words(&[0, u32::MAX, u32::MAX, 1, 0, 0]),
        attributes: words(&[
            2,
            16 << 6 | 31,
            91,
            3,
            1 << 6 | 1,
            91,
            4,
            37 << 6 | 22,
            91,
            5,
            16 << 6 | 31,
            91,
        ]),
        values,
        long: false,
        budget: 0,
    };
    (regions, template)
}

#[cfg(feature = "portrait-research")]
#[test]
fn placed_creator_uses_only_the_complete_three_field_record() -> io::Result<()> {
    let (mut regions, template) = creator_fixture();
    let owner = [7; 16];
    regions.values[16] = 1;
    // A fourth field with the same owner would make the identity ambiguous.
    assert!(selected_creators(&regions, &[owner]).is_err());
    regions.attributes.truncate(3 * 12);
    regions.values.truncate(16 + 1 + 37);
    let rows = selected_creators(&regions, &[owner])?;
    assert_eq!(rows[&owner].actor, template);
    assert_eq!(rows[&owner].template, template);
    assert!(selected_creators(&regions, &[[8; 16]])?.is_empty());
    regions.values[16] = 0;
    assert!(selected_creators(&regions, &[owner]).is_err());
    regions.values[16] = 2;
    assert!(selected_creators(&regions, &[owner])?.is_empty());
    regions.values[16] = 1;
    regions.attributes[32] = 92;
    assert!(selected_creators(&regions, &[owner]).is_err());
    regions.attributes[32] = 91;
    regions.values[17] = b'x';
    assert!(selected_creators(&regions, &[owner]).is_err());
    Ok(())
}

#[cfg(feature = "portrait-research")]
#[test]
fn creator_joins_the_named_owner_only_and_rejects_mixed_fields() -> io::Result<()> {
    let (mut regions, template) = creator_fixture();
    let words = |v: &[u32]| v.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>();
    assert!(selected_creators(&regions, &[[8; 16]])?.is_empty());
    let rows = selected_creators(&regions, &[[7; 16]])?;
    assert_eq!(rows[&[7; 16]].template, template);
    assert_eq!(rows[&[7; 16]].actor, "04030201-0605-0807-0a09-0c0b0e0d100f");
    let refs = references(&regions, &[template, &rows[&[7; 16]].actor])?;
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[&1].attrs["TemplateID"], template);
    assert_eq!(refs[&1].parent, Some(0));
    assert_eq!(refs[&1].name, "Creator");
    assert!(references(&regions, &[]).is_err());
    assert!(references(&regions, &[template; 9]).is_err());
    assert!(save_references(&[], &[template]).is_err());
    regions.attributes[44] = 92;
    assert!(references(&regions, &[&rows[&[7; 16]].actor]).is_err());
    assert!(selected_creators(&regions, &[[7; 16]]).is_err());
    regions.attributes[44] = 91;
    regions.nodes.extend_from_slice(&words(&[1, 0, 0]));
    assert!(references(&regions, &[template]).is_err());
    assert!(selected_creators(&regions, &[[7; 16]]).is_err());
    regions.nodes[28] = 4;
    regions
        .attributes
        .extend_from_slice(&words(&[4, 37 << 6 | 22, 93]));
    regions.values.extend_from_slice(template.as_bytes());
    regions.values.push(0);
    let refs = references(&regions, &[template])?;
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[&2].attrs.len(), 1);
    regions
        .attributes
        .extend_from_slice(&words(&[4, 37 << 6 | 22, 93]));
    regions.values.extend_from_slice(template.as_bytes());
    regions.values.push(0);
    assert!(references(&regions, &[template]).is_err());
    Ok(())
}

/// Large retail root template banks live outside the metadata budget.
/// Only use this on an independently verified stock archive member.
pub fn decode_stock_bank(raw: &[u8]) -> io::Result<Vec<Node>> {
    tree(raw, MAX * 2, 131072)
}

fn tree(raw: &[u8], limit: usize, node_limit: usize) -> io::Result<Vec<Node>> {
    read_tree(sections(raw, limit)?, node_limit, |_| true)
}

fn read_tree(
    regions: Regions,
    node_limit: usize,
    include: impl Fn(&str) -> bool,
) -> io::Result<Vec<Node>> {
    let Regions {
        strings,
        nodes,
        attributes,
        values,
        long,
        mut budget,
    } = regions;
    let names = symbols(&strings)?;
    let name = |r: &[u8]| {
        names
            .get(&u32le(r, 0)?)
            .copied()
            .ok_or_else(|| fail("Unresolved LSF symbol"))
    };
    let stride = if long { 16 } else { 12 };
    if nodes.len() % stride != 0
        || attributes.len() % stride != 0
        || nodes.len() / stride > node_limit
        || attributes.len() / stride > node_limit * 4
    {
        return Err(fail("Invalid LSF node table"));
    }
    let mut attrs = Vec::new();
    let mut offset = 0;
    let mut previous = BTreeMap::new();
    let mut next = vec![u32::MAX; attributes.len() / stride];
    for (i, row) in attributes.chunks_exact(stride).enumerate() {
        let kind = u32le(row, 4)?;
        let key = u32le(row, 8)?;
        if long {
            next[i] = key;
            offset = u32le(row, 12)? as usize;
        } else if let Some(index) = previous.insert(key, i) {
            next[index] = i as u32;
        }
        let len = (kind >> 6) as usize;
        budget = budget
            .checked_sub(len)
            .ok_or_else(|| fail("Excessive LSF attribute data"))?;
        let bytes = values
            .get(offset..offset + len)
            .ok_or_else(|| fail("Invalid LSF value offset"))?;
        let field = name(row)?;
        let field_value = if include(field) {
            value(kind & 63, bytes)?
        } else {
            None
        };
        attrs.push(Some((field, field_value)));
        offset += len;
    }
    let mut result = Vec::new();
    for row in nodes.chunks_exact(stride) {
        let p = u32le(row, if long { 4 } else { 8 })?;
        let parent = (p != u32::MAX).then_some(p as usize);
        if parent.is_some_and(|i| i >= result.len()) {
            return Err(fail("Invalid LSF parent"));
        }
        let mut map = BTreeMap::new();
        let mut id = u32le(row, if long { 12 } else { 4 })?;
        while id != u32::MAX {
            let i = id as usize;
            let (k, v) = attrs
                .get_mut(i)
                .and_then(Option::take)
                .ok_or_else(|| fail("Invalid or cyclic LSF attribute chain"))?;
            if let Some(v) = v
                && map.insert(k.into(), v).is_some()
            {
                return Err(fail("Repeated LSF attribute"));
            }
            id = next[i];
        }
        result.push(Node {
            name: name(row)?.to_owned(),
            parent,
            attrs: map,
        });
    }
    Ok(result)
}

#[test]
fn fvec3_requires_three_little_endian_coordinates() -> io::Result<()> {
    let bytes: Vec<_> = [1.5f32, -0.125, 27.0]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    assert_eq!(value(12, &bytes)?.as_deref(), Some("1.5 -0.125 27"));
    assert!(value(12, &bytes[..11]).is_err());
    assert!(value(12, &[0; 16]).is_err());
    Ok(())
}

#[test]
fn quaternion_keeps_the_fourth_coordinate() -> io::Result<()> {
    let bytes: Vec<_> = [-0.5f32, 0.5, -0.5, 0.5]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    assert_eq!(value(13, &bytes)?.as_deref(), Some("-0.5 0.5 -0.5 0.5"));
    assert!(value(13, &bytes[..12]).is_err());
    assert!(value(13, &[0; 20]).is_err());
    Ok(())
}

#[test]
fn retail_banks_do_not_change_the_default_node_limit() -> io::Result<()> {
    let mut bytes = vec![0; 64];
    bytes[..8].copy_from_slice(b"LSOF\x07\0\0\0");
    let names = b"\x01\0\0\0\x01\0\x01\0X";
    bytes[16..20].copy_from_slice(&(names.len() as u32).to_le_bytes());
    bytes[32..36].copy_from_slice(&(32769u32 * 12).to_le_bytes());
    bytes.extend_from_slice(names);
    for _ in 0..32769 {
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
    }
    assert!(decode(&bytes).is_err());
    assert_eq!(decode_stock_bank(&bytes)?.len(), 32769);
    assert_eq!(decode_catalog(&bytes)?.len(), 32769);
    Ok(())
}

#[test]
fn v3_linked_attributes_are_inspection_only() -> io::Result<()> {
    let mut raw = vec![0; 52];
    raw[..8].copy_from_slice(b"LSOF\x03\0\0\0");
    let names = b"\x01\0\0\0\x01\0\x01\0X";
    raw[12] = names.len() as u8;
    raw[20] = 16;
    raw[48] = 1;
    raw.extend_from_slice(names);
    raw.extend_from_slice(&0u32.to_le_bytes());
    raw.extend_from_slice(&[255; 12]);
    assert_eq!(decode_catalog(&raw)?[0].name, "X");
    assert!(decode(&raw).is_err());
    assert!(decode_stock_bank(&raw).is_err());
    raw[16] = 1;
    assert!(decode_catalog(&raw).is_err());
    raw[16] = 0;
    raw.pop();
    assert!(decode_catalog(&raw).is_err());
    Ok(())
}
