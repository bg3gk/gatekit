//! Snapshot two related function buckets and a bounded adapter prefix.
//! A structural match does not establish that calling the node is safe.
use super::{Memory, Value, json};
use std::collections::BTreeSet;

const NAME: &[u8; 16] = b"QRY_StartDialog\0";
const DEFINITION: &[u8; 23] = b"QRY_StartDialog__DEF__\0";
const ARITY: usize = 3;
const MAX_TREE: usize = 128;
const MAX_ADAPTERS: usize = 4096;

fn bucket(name: &[u8]) -> usize {
    let hash = name[..name.len() - 1]
        .iter()
        .fold(0, |h, b| usize::from(*b | 0x20) + 129 * (h % 4_294_967));
    (hash + ARITY) % 1023
}

fn size(m: &impl Memory, p: usize, offset: usize) -> Option<usize> {
    Some(usize::from_le_bytes(m.read(p.checked_add(offset)?)?))
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
struct Rows {
    count: usize,
    start: usize,
}

fn rows(m: &impl Memory, base: usize, offset: usize, alias: usize) -> Option<Rows> {
    let db = m.pointer(base, offset)?;
    if m.pointer(base, alias)? != db {
        return None;
    }
    let count = m.word(db, 0)? as usize;
    let start = m.pointer(db, 8)?;
    let end = m.pointer(db, 16)?;
    let limit = m.pointer(db, 24)?;
    ((1..=1_000_000).contains(&count) && start.checked_add(count * 8)? == end && end <= limit)
        .then_some(Rows { count, start })
}

fn find<const N: usize>(
    m: &impl Memory,
    db: usize,
    name: &[u8; N],
    out: &mut Value,
) -> Option<usize> {
    let count = m.word(db, 0x3ff0)? as usize;
    out["functions"] = json!(count);
    if !(1..=250_000).contains(&count) {
        return None;
    }
    let sentinel = m.pointer(db, bucket(name) * 16)?;
    if m.read::<1>(sentinel.checked_add(25)?)? != [1] {
        return None;
    }
    let mut stack = vec![m.pointer(sentinel, 8)?];
    let mut visited = BTreeSet::new();
    let mut result = None;
    while let Some(entry) = stack.pop() {
        if entry == sentinel {
            continue;
        }
        if visited.len() >= MAX_TREE.min(count)
            || !visited.insert(entry)
            || m.read::<1>(entry.checked_add(25)?)? != [0]
        {
            return None;
        }
        stack.extend([m.pointer(entry, 0)?, m.pointer(entry, 16)?]);
        let function = m.pointer(entry, 0x40)?;
        let signature = m.pointer(function, 0x18)?;
        let raw = size(m, signature, 8)?;
        if m.read::<N>(raw)?.eq_ignore_ascii_case(name) {
            let params = m.pointer(signature, 16)?;
            if size(m, params, 16)? == ARITY && result.replace(function).is_some() {
                return None;
            }
        }
    }
    out["visited"] = json!(visited.len());
    result
}

fn parameters(m: &impl Memory, signature: usize) -> Option<([u16; ARITY], u8)> {
    let params = m.pointer(signature, 0x10)?;
    let head = m.pointer(params, 8)?;
    let mut cursor = head;
    let mut tags = [0; ARITY];
    for tag in &mut tags {
        let prior = cursor;
        cursor = m.pointer(prior, 0)?;
        if cursor == head || m.pointer(cursor, 8)? != prior {
            return None;
        }
        *tag = u16::from_le_bytes(m.read(cursor.checked_add(16)?)?);
    }
    if m.pointer(cursor, 0)? != head
        || m.pointer(head, 8)? != cursor
        || size(m, params, 16)? != ARITY
    {
        return None;
    }
    let mask = match m.word(signature, 0x20)? {
        0 => 0,
        1 => m.read::<1>(size(m, signature, 0x18)?)?[0],
        _ => return None,
    };
    Some((tags, mask))
}

// These identities never leave the mapping thread or appear in a report.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
struct Route {
    database: usize,
    nodes: Rows,
    function: usize,
    signature: usize,
    id: usize,
    node: usize,
}

fn query<const N: usize>(
    m: &impl Memory,
    base: usize,
    name: &[u8; N],
    out: &mut Value,
) -> Option<(Route, bool)> {
    let db = m.pointer(base, 0x88ca8)?;
    let function = find(m, db, name, out)?;
    let kind = m.word(function, 0x24)?;
    let id = m.word(function, 0x20)? as usize;
    out["kind"] = json!(kind);
    out["node_id"] = json!(id);
    let signature = m.pointer(function, 0x18)?;
    out["output_bytes"] = json!(m.word(signature, 0x20));
    let nodes = rows(m, base, 0x91420, 0x91540)?;
    out["nodes"] = json!(nodes.count);
    if !(1..=nodes.count).contains(&id) {
        return None;
    }
    let node = m.pointer(nodes.start, (id - 1) * 8)?;
    if m.word(node, 8)? as usize != id {
        return None;
    }
    let linked = m.pointer(node, 0x10) == Some(function);
    out["backlink"] = json!(linked);
    let table = m.pointer(node, 0)?;
    let vtable = table.checked_sub(base)?;
    if !(0x6a000..=0x8716c - 0xc0).contains(&vtable) {
        return None;
    }
    let slot = |offset| {
        size(m, table, offset)?
            .checked_sub(base)
            .filter(|rva| (0x1000..0x690e7).contains(rva))
    };
    out["vtable_rva"] = json!(format!("{vtable:x}"));
    let target = slot(0x20)?;
    out["slot_20_rva"] = json!(format!("{target:x}"));
    let apply = slot(0x50)?;
    out["slot_50_rva"] = json!(format!("{apply:x}"));
    let dispatch = if name.as_slice() == NAME {
        let call = slot(0xb8)?;
        out["slot_b8_rva"] = json!(format!("{call:x}"));
        vtable == 0x78470 && target == 0x54820 && call == 0x543b0
    } else {
        vtable == 0x789b8 && target == 0xbd80 && apply == 0x58140
    };
    let (tags, mask) = parameters(m, signature)?;
    out["tags"] = json!(tags);
    out["outputs"] = json!(mask);
    let route = Route {
        database: db,
        nodes,
        function,
        signature,
        id,
        node,
    };
    Some((
        route,
        kind == 8
            && dispatch
            && tags == [11, 5, 5]
            && mask == 0
            && linked
            && rows(m, base, 0x91420, 0x91540)? == nodes
            && m.pointer(nodes.start, (id - 1) * 8)? == node
            && m.pointer(base, 0x88ca8)? == db,
    ))
}

// In the three-entry reverse map the sentinel links the minimum, root
// and maximum. Validate both directions and each key/value pair. The
// sentinel's payload is unused and need not be initialized.
fn inverse(m: &impl Memory, head: usize) -> Option<bool> {
    let [left, root, right] = [
        m.pointer(head, 0)?,
        m.pointer(head, 8)?,
        m.pointer(head, 16)?,
    ];
    if m.read::<2>(head.checked_add(24)?)? != [1, 1] || head == root {
        return Some(false);
    }
    for (node, links, key) in [
        (left, [head, root, head], 0),
        (root, [left, head, right], 1),
        (right, [head, root, head], 2),
    ] {
        let [color, nil, var, column] = m.read(node.checked_add(24)?)?;
        if nil != 0
            || color > 1
            || node == root && color != 1
            || (var, column) != (key, key)
            || [
                m.pointer(node, 0)?,
                m.pointer(node, 8)?,
                m.pointer(node, 16)?,
            ] != links
        {
            return Some(false);
        }
    }
    Some(true)
}

fn adapters(m: &impl Memory, base: usize, out: &mut Value) -> Option<bool> {
    let adapters = rows(m, base, 0x91418, 0x91538)?;
    out["count"] = json!(adapters.count);
    let mut entries = vec![0; adapters.count.min(MAX_ADAPTERS) * 8];
    if !m.copy(adapters.start, &mut entries) {
        return None;
    }
    let mut candidates = 0;
    for (i, raw_entry) in entries.as_chunks::<8>().0.iter().enumerate() {
        let p = usize::from_le_bytes(*raw_entry);
        if p == 0 || !p.is_multiple_of(8) {
            return None;
        }
        let raw = m.read::<0xb8>(p)?;
        let u32_at = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        let word = |at: usize| usize::from_le_bytes(raw[at..at + 8].try_into().unwrap());
        let id = u32_at(0) as usize;
        let map_count = word(0x10);
        let (begin, end, limit) = (word(0x18), word(0x20), word(0x28));
        let constants = u32_at(0xb0);
        let capacity = u32_at(0xb4);
        if i == 0 {
            out["first"] = json!({"id":id,"maps":map_count,"columns":end.checked_sub(begin),
            "constants":constants,"capacity":capacity});
        }
        if id != i + 1 {
            return None;
        }
        if map_count == ARITY {
            candidates += 1;
            if candidates == 1 {
                out["first_three"] = json!({"id":id,"columns":end.checked_sub(begin),
                    "constants":constants,"capacity":capacity});
            }
        }
        if map_count != ARITY
            || constants != 0
            || capacity != 8
            || end > limit
            || begin == 0
            || !(ARITY..=255).contains(&end.checked_sub(begin)?)
        {
            continue;
        }
        let columns = m.read::<ARITY>(begin)?;
        // 5B6C2..5BB14 terminates on the signature's parameter list.
        // Only the first three entries participate in this conversion.
        let head = word(8);
        if columns == [0, 1, 2] && inverse(m, head)? {
            out["id"] = json!(id);
            out["columns"] = json!(columns);
            out["vector_length"] = json!(end - begin);
            out["reverse_identity"] = json!(true);
            out["constants"] = json!(constants);
            out["candidates"] = json!(candidates);
            return Some(
                rows(m, base, 0x91418, 0x91538)? == adapters
                    && m.pointer(adapters.start, i * 8)? == p
                    && m.read::<0xb8>(p)? == raw
                    && m.read::<ARITY>(begin)? == columns
                    && inverse(m, head)?,
            );
        }
    }
    out["candidates"] = json!(candidates);
    Some(false)
}

pub(super) fn snapshot(m: &impl Memory, base: usize) -> Value {
    let mut target = json!({"name":"QRY_StartDialog","arity":ARITY,"bucket":bucket(NAME)});
    let mut definition =
        json!({"name":"QRY_StartDialog__DEF__","arity":ARITY,"bucket":bucket(DEFINITION)});
    let mut adapter = json!({"limit":MAX_ADAPTERS});
    target["shape_match"] = json!(query(m, base, NAME, &mut target).map(|(_, valid)| valid));
    definition["shape_match"] =
        json!(query(m, base, DEFINITION, &mut definition).map(|(_, valid)| valid));
    adapter["shape_match"] = json!(adapters(m, base, &mut adapter));
    json!({"query":target,"definition":definition,"adapter":adapter})
}

#[cfg(feature = "volo-dialog")]
mod dispatch;
#[cfg(feature = "volo-dialog")]
pub(in crate::queries) use dispatch::request;

#[cfg(test)]
mod tests;
