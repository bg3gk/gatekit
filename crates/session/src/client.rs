//! Bounded copies of published retail client rows. A caller supplies its
//! own reader after checking the image and lifetime. Every handle lookup
//! revalidates the salt and the occupied storage position. No native calls.
use serde_json::{Value, json};
pub mod dialogue;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
/// The handle names a different generation of a published entity slot.
#[derive(Debug)]
pub struct StaleEntity;

impl std::fmt::Display for StaleEntity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("entity generation changed")
    }
}
impl std::error::Error for StaleEntity {}
fn error(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::other(message.into()).into()
}
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn wide(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn small(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}
fn check(ok: bool, reason: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(error(reason)) }
}
// A page can end at an allocation boundary before row 63. Keep holes
// inside the published span, but never assume the unused tail is readable.
fn occupied_column(m: &impl Source, column: u64, stride: usize, last: usize) -> Result<Vec<u8>> {
    check(last < 64, "bad component row")?;
    let len = stride.checked_mul(last + 1).ok_or("column size overflow")?;
    m.at(column, 0, len)
}

pub trait Source {
    fn read(&self, at: u64, len: usize) -> Result<Vec<u8>>;
    fn label(&self, _id: u32) -> Option<String> {
        None
    }
    fn at(&self, base: u64, offset: usize, len: usize) -> Result<Vec<u8>> {
        let at = base.checked_add(offset as u64).ok_or("address overflow")?;
        check(
            base >= 0x10000
                && at
                    .checked_add(len as u64)
                    .is_some_and(|end| end <= 0x8000_0000_0000),
            "invalid client address",
        )?;
        let data = self.read(at, len)?;
        check(data.len() == len, "short client read")?;
        Ok(data)
    }
    fn ptr(&self, base: u64, offset: usize) -> Result<u64> {
        let p = wide(&self.at(base, offset, 8)?, 0);
        check(
            p >= 0x10000 && p.is_multiple_of(8),
            "missing or misaligned object",
        )?;
        Ok(p)
    }
}
pub fn array(row: &[u8], at: usize, limit: usize) -> Result<(u64, usize)> {
    check(at <= row.len() && row.len() - at >= 16, "truncated array")?;
    let data = wide(row, at);
    let capacity = word(row, at + 8) as usize;
    let count = word(row, at + 12) as usize;
    check(
        count <= capacity && count <= limit && (count == 0 || data >= 0x10000),
        "invalid array extent",
    )?;
    Ok((data, count))
}

#[derive(Clone, Copy)]
pub struct Kind {
    pub id: usize,
    pub stride: usize,
    pub size: usize,
    indirect: bool,
}
impl Kind {
    fn read(
        memory: &impl Source,
        types: u64,
        registered: u64,
        n: usize,
        id: usize,
    ) -> Result<Self> {
        check(id < 0x880 && id < n, "invalid persistent component id")?;
        let word = wide(&memory.at(registered, 8 * (id / 64), 8)?, 0);
        let info = memory.at(types, 64 * id, 20)?;
        let stride = small(&info, 16) as usize;
        let total = small(&info, 18) as usize;
        check(
            word & (1 << (id % 64)) != 0
                && small(&info, 0) as usize == id
                && stride > 0
                && total >= stride,
            "unregistered or incomplete component type",
        )?;
        let indirect = stride == 8 && total > 8;
        Ok(Self {
            id,
            stride,
            size: if indirect { total - 8 } else { stride },
            indirect,
        })
    }
    fn object(self, memory: &impl Source, column: u64, row: usize) -> Result<u64> {
        check(row < 64 && column >= 0x10000, "invalid component row")?;
        let cell = column
            .checked_add((self.stride * row) as u64)
            .ok_or("component offset overflow")?;
        if self.indirect {
            memory.ptr(cell, 0)
        } else {
            Ok(cell)
        }
    }
}

pub struct Map<'a> {
    data: &'a [u8],
    count: usize,
}

/// A unique position in an owned sequence of 32-bit IDs. A new table
/// can reuse that position only if the complete sequence still matches.
#[derive(Default)]
pub struct KeyPosition {
    keys: Vec<u8>,
    id: u32,
    position: usize,
}

impl<'a> Map<'a> {
    pub fn new(data: &'a [u8], limit: usize) -> Result<Self> {
        check(data.len() >= 60, "truncated map")?;
        let (_, count) = array(data, 32, limit)?;
        check(
            count == 0
                || (count <= word(data, 56) as usize
                    && array(data, 16, limit)?.1 == count
                    && word(data, 8) > 0),
            "incomplete key/value map",
        )?;
        Ok(Self { data, count })
    }
    fn rows(&self, memory: &impl Source, key: usize, value: usize) -> Result<(Vec<u8>, Vec<u8>)> {
        if self.count == 0 {
            return Ok((vec![], vec![]));
        }
        Ok((
            memory.at(wide(self.data, 32), 0, self.count * key)?,
            memory.at(wide(self.data, 48), 0, self.count * value)?,
        ))
    }
    pub fn one(
        &self,
        memory: &impl Source,
        key: usize,
        value: usize,
        predicate: impl Fn(&[u8]) -> bool,
    ) -> Result<Option<u64>> {
        if self.count == 0 {
            return Ok(None);
        }
        check(key > 0 && value > 0, "invalid map stride")?;
        let keys = memory.at(
            wide(self.data, 32),
            0,
            self.count.checked_mul(key).ok_or("map size overflow")?,
        )?;
        let Some(i) = unique_position(&keys, key, predicate)? else {
            return Ok(None);
        };
        self.value_at(i, value).map(Some)
    }

    /// Avoid rescanning a large, unchanged ID list. Always take the value
    /// address from this observation, including when the table moved.
    pub fn one_u32(
        &self,
        memory: &impl Source,
        id: u32,
        value: usize,
        prior: &mut KeyPosition,
    ) -> Result<Option<u64>> {
        if self.count == 0 {
            return Ok(None);
        }
        check(value > 0, "invalid map stride")?;
        let keys = memory.at(
            wide(self.data, 32),
            0,
            self.count.checked_mul(4).ok_or("map size overflow")?,
        )?;
        if prior.id != id || prior.keys != keys {
            let Some(position) = unique_position(&keys, 4, |k| word(k, 0) == id)? else {
                return Ok(None);
            };
            *prior = KeyPosition { keys, id, position };
        }
        self.value_at(prior.position, value).map(Some)
    }

    fn value_at(&self, i: usize, value: usize) -> Result<u64> {
        let values = wide(self.data, 48);
        check(values >= 0x10000, "unpublished values")?;
        values
            .checked_add((i.checked_mul(value).ok_or("map offset overflow")?) as u64)
            .ok_or_else(|| error("map overflow"))
    }
}

fn unique_position(
    keys: &[u8],
    key: usize,
    predicate: impl Fn(&[u8]) -> bool,
) -> Result<Option<usize>> {
    let mut matches = keys
        .chunks_exact(key)
        .enumerate()
        .filter(|(_, k)| predicate(k));
    let Some((i, _)) = matches.next() else {
        return Ok(None);
    };
    check(matches.next().is_none(), "ambiguous map key")?;
    Ok(Some(i))
}

struct Storage {
    header: Vec<u8>,
    index: usize,
}
impl Storage {
    fn has(&self, kind: Kind) -> bool {
        self.header[kind.id / 8] & (1 << (kind.id % 8)) != 0
    }
    fn field(&self, m: &impl Source, kind: Kind) -> Result<Option<usize>> {
        if !self.has(kind) {
            return Ok(None);
        }
        let map = Map::new(&self.header[0x180..], 256)?;
        let cell = map
            .one(m, 2, 1, |k| small(k, 0) as usize == kind.id)?
            .ok_or("missing component field")?;
        let field = m.at(cell, 0, 1)?[0] as usize;
        check(
            field < map.count
                && small(&m.at(wide(&self.header, 0x118), field * 2, 2)?, 0) as usize
                    == kind.stride,
            "inconsistent component stride",
        )?;
        Ok(Some(field))
    }
    fn column(&self, m: &impl Source, field: usize, page: usize) -> Result<u64> {
        let (pages, count) = array(&self.header, 0x138, 65536)?;
        check(page < count, "missing component page")?;
        m.ptr(m.ptr(pages, 8 * page)?, 16 * field)
    }
    fn locations(&self) -> Result<Map<'_>> {
        Map::new(&self.header[0x1c0..], 1 << 20)
    }
}

pub struct Entity {
    pub handle: u64,
    storage: Storage,
    page: usize,
    row: usize,
}
impl Entity {
    pub fn identity(&self) -> Value {
        json!({"handle":format!("{:016x}",self.handle),"storage":self.storage.index,
            "salt":(self.handle>>32)&0x3fffff,"page":self.page,"row":self.row})
    }
}

pub struct World<'a, M> {
    pub m: &'a M,
    pub base: u64,
    pub anchor: [u64; 6],
    directory: (u64, u64, usize),
    storages: Vec<u8>,
}

/// A narrow index of archetypes containing any of a fixed set of components.
/// Includes empty archetypes. No entity, occupancy, address or selection is
/// retained. An update of the world's type-to-storage map invalidates the set.
#[derive(Default)]
pub struct Archetypes {
    generation: u64,
    kinds: Vec<usize>,
    hashes: Vec<u64>,
    indices: Vec<usize>,
}

fn type_keys(keys: &[u8], indices: &[u8], n: usize) -> Result<Vec<u64>> {
    check(
        n <= 65536 && keys.len() == n * 8 && indices.len() == n * 2,
        "incomplete type map",
    )?;
    let mut hashes = vec![0; n];
    let mut seen = vec![false; n];
    for i in 0..n {
        let index = small(indices, 2 * i) as usize;
        check(index < n && !seen[index], "invalid archetype mapping")?;
        seen[index] = true;
        hashes[index] = wide(keys, 8 * i);
    }
    Ok(hashes)
}

impl<'a, M: Source> World<'a, M> {
    fn type_keys(&self) -> Result<Vec<u64>> {
        let pool = self.m.at(self.anchor[4], 0, 0x50)?;
        let (dir, n) = array(&pool, 0, 65536)?;
        let map = Map::new(&pool[0x10..], 65536)?;
        check(
            dir == self.anchor[5] && n * 8 == self.storages.len() && map.count == n,
            "changing archetype directory",
        )?;
        let (keys, indices) = map.rows(self.m, 8, 2)?;
        type_keys(&keys, &indices, n)
    }

    fn candidates<'c>(
        &self,
        cache: &'c mut Archetypes,
        generation: u64,
        kinds: &[Kind],
    ) -> Result<&'c [usize]> {
        let hashes = self.type_keys()?;
        if generation != cache.generation
            || cache.hashes != hashes
            || cache.kinds.iter().copied().ne(kinds.iter().map(|k| k.id))
        {
            let mut indices = Vec::new();
            for index in 0..hashes.len() {
                let storage = self.storage(index)?;
                if kinds.iter().any(|k| storage.has(*k)) {
                    indices.push(index);
                }
            }
            check(
                self.type_keys()? == hashes,
                "archetype change during indexing",
            )?;
            *cache = Archetypes {
                generation,
                kinds: kinds.iter().map(|k| k.id).collect(),
                hashes,
                indices,
            };
        }
        Ok(&cache.indices)
    }
    pub fn anchor(m: &M, base: u64, client_slot: u64, running: u64) -> Result<[u64; 6]> {
        let client = m.ptr(base, client_slot as usize)?;
        let machine = m.ptr(client, 0x90)?;
        let state = m.ptr(machine, 0)?;
        let head = m.at(state, 0, 20)?;
        check(
            word(&m.at(machine, 8, 4)?, 0) == 18
                && word(&head, 16) == 18
                && wide(&head, 8) == machine
                && wide(&head, 0) == base.checked_add(running).ok_or("state address overflow")?,
            "client is outside the verified running state",
        )?;
        let world = m.ptr(client, 0x1a8)?;
        let pool = m.ptr(world, 0x210)?;
        check(m.at(world, 0x191, 1)?[0] != 0, "inactive client world")?;
        Ok([client, machine, state, world, pool, m.ptr(pool, 0)?])
    }
    pub fn open(m: &'a M, base: u64, client_slot: u64, running: u64) -> Result<Self> {
        let anchor = Self::anchor(m, base, client_slot, running)?;
        Self::from_anchor(m, base, anchor)
    }

    /// Open the separately owned server ECS after the caller has matched
    /// local authority, server, state machine, running state and world.
    pub fn server(m: &'a M, base: u64, roots: [u64; 4]) -> Result<Self> {
        let [server, machine, state, world] = roots;
        check(
            m.ptr(server, 0xa0)? == machine
                && m.ptr(machine, 8)? == state
                && word(&m.at(machine, 16, 4)?, 0) == 13
                && m.ptr(state, 8)? == machine
                && word(&m.at(state, 16, 4)?, 0) == 13
                && m.ptr(server, 0x2b0)? == world
                && m.at(world, 0x191, 1)?[0] != 0,
            "server is outside the verified running state",
        )?;
        let pool = m.ptr(world, 0x210)?;
        Self::from_anchor(
            m,
            base,
            [server, machine, state, world, pool, m.ptr(pool, 0)?],
        )
    }

    fn from_anchor(m: &'a M, base: u64, anchor: [u64; 6]) -> Result<Self> {
        let world = m.at(anchor[3], 0, 0x28)?;
        let registered = wide(&world, 8);
        let count = word(&world, 16) as usize;
        check(
            count <= word(&world, 20) as usize && count > 64,
            "invalid type directory",
        )?;
        let types = wide(&world, 0x18);
        let limit = count.min(word(&world, 0x20) as usize);
        let (array, n) = array(&m.at(anchor[4], 0, 16)?, 0, 65536)?;
        check(n > 0 && array == anchor[5], "unpublished storage directory")?;
        Ok(Self {
            m,
            base,
            anchor,
            directory: (types, registered, limit),
            storages: m.at(array, 0, n * 8)?,
        })
    }
    fn storage(&self, index: usize) -> Result<Storage> {
        check(index < self.storages.len() / 8, "invalid archetype index")?;
        let header = self.m.at(wide(&self.storages, index * 8), 0, 0x200)?;
        check(
            small(&header, 0x128) as usize == index,
            "storage index changed",
        )?;
        Ok(Storage { header, index })
    }
    /// Resolve just the salted directory entry without following any component.
    pub fn storage_index(m: &M, directory: u64, h: u64) -> Result<usize> {
        let thread = (h >> 54) as usize;
        check(h != 0 && thread < 64, "invalid entity handle")?;
        let owner = m.at(directory, 0x50 + thread * 16, 16)?;
        let shift = small(&owner, 8);
        let slot = h as u32;
        check(
            shift <= 30 && slot < word(&owner, 12) && slot >> shift < u32::from(small(&owner, 10)),
            "invalid entity directory",
        )?;
        let page = m.ptr(wide(&owner, 0), 8 * ((slot >> shift) as usize))?;
        let salt = m.at(page, 8 * ((slot & ((1 << shift) - 1)) as usize), 8)?;
        if u64::from(word(&salt, 0)) != (h >> 32) & 0x3fffff {
            return Err(StaleEntity.into());
        }
        Ok(small(&salt, 4) as usize)
    }
    pub fn entity(&self, h: u64) -> Result<Entity> {
        let storage = self.storage(Self::storage_index(self.m, self.anchor[4], h)?)?;
        let at = storage
            .locations()?
            .one(self.m, 8, 4, |k| wide(k, 0) == h)?
            .ok_or("entity not published")?;
        let loc = self.m.at(at, 0, 4)?;
        Ok(Entity {
            handle: h,
            storage,
            page: small(&loc, 0) as usize,
            row: small(&loc, 2) as usize,
        })
    }
    pub fn kind(&self, slot: usize) -> Result<Kind> {
        let (types, registered, limit) = self.directory;
        let id = word(&self.m.at(self.base, slot, 4)?, 0) as usize;
        Kind::read(self.m, types, registered, limit, id)
    }
    pub fn column(&self, e: &Entity, kind: Kind) -> Result<Option<u64>> {
        let Some(field) = e.storage.field(self.m, kind)? else {
            return Ok(None);
        };
        let column = e.storage.column(self.m, field, e.page)?;
        Ok(Some(kind.object(self.m, column, e.row)?))
    }
    /// Require one occupied entity per kind across the entire published
    /// directory. None denotes ambiguity. Missing or torn rows are errors.
    pub fn singletons<const N: usize>(
        &self,
        kinds: [Kind; N],
        cache: &mut Archetypes,
        generation: u64,
    ) -> Result<Option<[Entity; N]>> {
        let mut found: [Option<Entity>; N] = std::array::from_fn(|_| None);
        for &index in self.candidates(cache, generation, &kinds)? {
            let storage = self.storage(index)?;
            for (slot, kind) in found.iter_mut().zip(kinds) {
                if storage.field(self.m, kind)?.is_none() {
                    continue;
                }
                let rows = storage.locations()?;
                if rows.count == 0 {
                    continue;
                }
                if rows.count > 1 || slot.is_some() {
                    return Ok(None);
                }
                let (keys, positions) = rows.rows(self.m, 8, 4)?;
                let entity = self.entity(wide(&keys, 0))?;
                check(
                    entity.storage.index == index
                        && entity.page == small(&positions, 0) as usize
                        && entity.row == small(&positions, 2) as usize
                        && self.column(&entity, kind)?.is_some(),
                    "stale singleton",
                )?;
                *slot = Some(entity);
            }
        }
        check(
            self.type_keys()? == cache.hashes,
            "archetypes changed during selection",
        )?;
        check(found.iter().all(Option::is_some), "missing singleton")?;
        Ok(Some(found.map(Option::unwrap)))
    }

    /// Visit occupied rows of selected archetypes. Copy the filter column in
    /// page order, then resolve only hits against the live salt directory.
    #[expect(
        clippy::too_many_arguments,
        reason = "Preserve the public World::visit_inline signature for session clients"
    )]
    pub fn visit_inline<T: Copy>(
        &self,
        cache: &mut Archetypes,
        generation: u64,
        any: &[Kind],
        kind: Kind,
        classify: impl Fn(&dyn Fn(Kind) -> bool) -> Option<T>,
        include: impl Fn(&[u8]) -> Result<bool>,
        mut visit: impl FnMut(T, &Entity, &[u8]) -> Result<()>,
    ) -> Result<()> {
        check(
            !kind.indirect && kind.stride == kind.size,
            "expected inline component",
        )?;
        for &index in self.candidates(cache, generation, any)? {
            let storage = self.storage(index)?;
            let Some(tag) = classify(&|k| storage.has(k)) else {
                continue;
            };
            let locations = storage.locations()?;
            if locations.count == 0 {
                continue;
            }
            let field = storage.field(self.m, kind)?.ok_or("missing filter field")?;
            let (handles, positions) = locations.rows(self.m, 8, 4)?;
            let mut cells = Vec::with_capacity(locations.count);
            let (keys, _) = handles.as_chunks::<8>();
            let (cells_by_key, _) = positions.as_chunks::<4>();
            for (key, cell) in keys.iter().zip(cells_by_key) {
                let row = small(cell, 2) as usize;
                check(row < 64, "bad component row")?;
                cells.push((small(cell, 0) as usize, row, wide(key, 0)));
            }
            cells.sort_unstable();
            for batch in cells.chunk_by(|a, b| a.0 == b.0) {
                let &(page, last, _) = batch.last().unwrap();
                let column = storage.column(self.m, field, page)?;
                let data = occupied_column(self.m, column, kind.stride, last)?;
                let mut previous = None;
                for &(_, row, handle) in batch {
                    check(previous != Some(row), "duplicate component row")?;
                    previous = Some(row);
                    let value = &data[row * kind.stride..(row + 1) * kind.stride];
                    if !include(value)? {
                        continue;
                    }
                    let e = self.entity(handle)?;
                    check(
                        e.storage.index == index
                            && e.page == page
                            && e.row == row
                            && e.storage.header[..0x110] == storage.header[..0x110],
                        "stale component row",
                    )?;
                    visit(tag, &e, value)?;
                }
            }
            let after = self.storage(index)?;
            check(
                after.header[0x1c0..] == storage.header[0x1c0..]
                    && after.locations()?.rows(self.m, 8, 4)? == (handles, positions),
                "membership changed",
            )?;
        }
        check(
            self.type_keys()? == cache.hashes
                && self.m.at(self.anchor[5], 0, self.storages.len())? == self.storages,
            "storage directory changed",
        )
    }

    fn matching<const N: usize>(
        &self,
        kind: Kind,
        size: usize,
        select: impl Fn(&[u8]) -> Option<usize>,
    ) -> Result<[Option<Entity>; N]> {
        check(size > 0 && size <= kind.size, "incompatible column shape")?;
        let mut found: [Option<Entity>; N] = std::array::from_fn(|_| None);
        for index in 0..self.storages.len() / 8 {
            if wide(&self.storages, index * 8) == 0 {
                continue;
            }
            let s = self.storage(index)?;
            let locations = s.locations()?;
            if locations.count == 0 {
                continue;
            }
            let Some(field) = s.field(self.m, kind)? else {
                continue;
            };
            let (handles, positions) = locations.rows(self.m, 8, 4)?;
            let mut pages = std::collections::BTreeMap::<usize, Vec<(usize, u64)>>::new();
            for (key, p) in handles
                .as_chunks::<8>()
                .0
                .iter()
                .zip(positions.as_chunks::<4>().0)
            {
                pages
                    .entry(small(p, 0) as usize)
                    .or_default()
                    .push((small(p, 2) as usize, wide(key, 0)));
            }
            for (page, rows) in pages {
                let column = s.column(self.m, field, page)?;
                let last = rows
                    .iter()
                    .map(|&(row, _)| row)
                    .max()
                    .ok_or("empty component page")?;
                let data = occupied_column(self.m, column, kind.stride, last)?;
                for (row, h) in rows {
                    let at = row * kind.stride;
                    let indirect;
                    let key = if kind.indirect {
                        indirect = self.m.at(wide(&data, at), 0, size)?;
                        indirect.as_slice()
                    } else {
                        &data[at..at + size]
                    };
                    let Some(i) = select(key) else {
                        continue;
                    };
                    let entity = self.entity(h)?;
                    let object = self.column(&entity, kind)?.ok_or("lost component column")?;
                    check(
                        entity.storage.index == index
                            && entity.page == page
                            && entity.row == row
                            && self.m.at(object, 0, size)? == key
                            && i < N
                            && found[i].is_none(),
                        "duplicate or stale component",
                    )?;
                    found[i] = Some(entity);
                }
            }
        }
        Ok(found)
    }
    pub fn find<const N: usize>(
        &self,
        kind: Kind,
        ids: &[[u8; 16]; N],
    ) -> Result<[Option<Entity>; N]> {
        self.matching(kind, 16, |id| ids.iter().position(|v| v == id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_position_rechecks_all_ids_and_uses_current_values() {
        struct Keys([u32; 3]);
        impl Source for Keys {
            fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
                assert_eq!((at, len), (0x10000, 12));
                Ok(self.0.iter().flat_map(|v| v.to_le_bytes()).collect())
            }
        }
        let mut data = [0; 64];
        data[32..40].copy_from_slice(&0x10000u64.to_le_bytes());
        let mut cache = KeyPosition::default();
        let mut lookup = |ids, base: u64, id| {
            data[48..56].copy_from_slice(&base.to_le_bytes());
            Map {
                data: &data,
                count: 3,
            }
            .one_u32(&Keys(ids), id, 8, &mut cache)
        };
        assert_eq!(lookup([1, 2, 3], 0x20000, 2).unwrap(), Some(0x20008));
        assert_eq!(lookup([1, 2, 3], 0x30000, 2).unwrap(), Some(0x30008));
        assert!(lookup([2, 2, 3], 0x30000, 2).is_err());
        assert_eq!(lookup([2, 1, 3], 0x30000, 2).unwrap(), Some(0x30000));
        assert_eq!(lookup([2, 1, 3], 0x30000, 3).unwrap(), Some(0x30010));
        assert_eq!(lookup([2, 1, 4], 0x30000, 3).unwrap(), None);
    }

    #[test]
    fn uuid_page_does_not_read_past_the_highest_occupied_slot() {
        struct Edge;
        impl Source for Edge {
            fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
                assert_eq!(at, 0x1ff00);
                Ok(vec![0; len.min(256)])
            }
        }
        assert_eq!(occupied_column(&Edge, 0x1ff00, 16, 0).unwrap().len(), 16);
        assert_eq!(occupied_column(&Edge, 0x1ff00, 16, 15).unwrap().len(), 256);
        assert!(occupied_column(&Edge, 0x1ff00, 16, 16).is_err());
        assert!(occupied_column(&Edge, 0x1ff00, 16, 64).is_err());
        assert!(occupied_column(&Edge, 0x1ff00, usize::MAX, 1).is_err());
    }

    #[test]
    fn archetype_keys_are_compared_by_slot_and_must_cover_the_directory() {
        let keys = [5u64.to_le_bytes(), 7u64.to_le_bytes()].concat();
        assert_eq!(type_keys(&keys, &[1, 0, 0, 0], 2).unwrap(), [7, 5]);
        assert!(type_keys(&keys, &[0, 0, 0, 0], 2).is_err());
        assert!(type_keys(&keys, &[0, 0, 2, 0], 2).is_err());
        assert!(type_keys(&keys, &[1, 0], 2).is_err());
        assert!(type_keys(&keys, &[0, 0, 1, 0], 3).is_err());
    }

    struct Missing;

    #[test]
    fn candidate_set_tracks_type_map_not_occupancy_or_old_addresses() {
        use std::cell::Cell;
        struct Fixture {
            key: Cell<u64>,
            calls: Cell<usize>,
        }
        impl Source for Fixture {
            fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
                let mut data = vec![0; len];
                match (at, len) {
                    (0x10000, 80) => {
                        data[..8].copy_from_slice(&0x20000u64.to_le_bytes());
                        for i in [8, 12, 24, 40, 44, 56, 60, 72] {
                            data[i..i + 4].copy_from_slice(&1u32.to_le_bytes());
                        }
                        for (i, p) in [(32, 0x30000u64), (48, 0x40000), (64, 0x50000)] {
                            data[i..i + 8].copy_from_slice(&p.to_le_bytes());
                        }
                    }
                    (0x40000, 8) => data.copy_from_slice(&self.key.get().to_le_bytes()),
                    (0x50000, 2) => (),
                    (0x60000 | 0x70000, 512) => {
                        self.calls.set(self.calls.get() + 1);
                        if self.key.get() == 5 {
                            data[0] = 1;
                        }
                    }
                    _ => return Err(error("unexpected read")),
                }
                Ok(data)
            }
        }
        let source = Fixture {
            key: Cell::new(5),
            calls: Cell::new(0),
        };
        let mut world = World {
            m: &source,
            base: 0,
            anchor: [0, 0, 0, 0, 0x10000, 0x20000],
            directory: (0, 0, 0),
            storages: 0x60000u64.to_le_bytes().to_vec(),
        };
        let mut cache = Archetypes::default();
        let kinds = [Kind {
            id: 0,
            stride: 1,
            size: 1,
            indirect: false,
        }];
        assert_eq!(world.candidates(&mut cache, 1, &kinds).unwrap(), [0]);
        world.storages = 0x70000u64.to_le_bytes().to_vec();
        assert_eq!(world.candidates(&mut cache, 1, &kinds).unwrap(), [0]);
        assert_eq!(source.calls.get(), 1);
        assert_eq!(world.candidates(&mut cache, 2, &kinds).unwrap(), [0]);
        assert_eq!(source.calls.get(), 2);
        source.key.set(6);
        assert!(world.candidates(&mut cache, 2, &kinds).unwrap().is_empty());
        assert_eq!(source.calls.get(), 3);
    }
    impl Source for Missing {
        fn read(&self, _: u64, _: usize) -> Result<Vec<u8>> {
            Err(error("no readable actor"))
        }
    }

    #[test]
    fn local_selection_rejects_multiple_players_before_looking_up_any_actor() {
        let world = World {
            m: &Missing,
            base: 0x140000000,
            anchor: [0; 6],
            directory: (0, 0, 0),
            storages: vec![],
        };
        let layout = dialogue::Layout::for_image("bg3.exe").unwrap();
        let mut registry = [0u8; 64];
        assert!(layout.selected(&world, &registry).is_err());
        // Two occupied keys and values, with no readable backing entities.
        for offset in [16, 32, 48] {
            registry[offset..offset + 8].copy_from_slice(&0x10000u64.to_le_bytes());
        }
        for offset in [8, 24, 28, 40, 44, 56] {
            registry[offset..offset + 4].copy_from_slice(&2u32.to_le_bytes());
        }
        assert_eq!(layout.selected(&world, &registry).unwrap(), None);
        registry[28] = 1;
        assert!(layout.selected(&world, &registry).is_err());
    }
}
