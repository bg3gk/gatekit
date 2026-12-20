//! Bounded copies of published retail client rows. A caller supplies its
//! own reader after checking the image and lifetime. Every handle lookup
//! revalidates the salt and the occupied storage position. No native calls.
use serde_json::{Value, json};
pub mod dialogue;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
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
        let mut matches = keys
            .chunks_exact(key)
            .enumerate()
            .filter(|(_, k)| predicate(k));
        let Some((i, _)) = matches.next() else {
            return Ok(None);
        };
        check(matches.next().is_none(), "ambiguous map key")?;
        let values = wide(self.data, 48);
        check(values >= 0x10000, "unpublished values")?;
        Ok(Some(
            values
                .checked_add((i.checked_mul(value).ok_or("map offset overflow")?) as u64)
                .ok_or("map overflow")?,
        ))
    }
}

struct Storage {
    header: Vec<u8>,
    index: usize,
}
impl Storage {
    fn field(&self, m: &impl Source, kind: Kind) -> Result<Option<usize>> {
        if self.header[kind.id / 8] & (1 << (kind.id % 8)) == 0 {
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
impl<'a, M: Source> World<'a, M> {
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
    pub fn entity(&self, h: u64) -> Result<Entity> {
        let thread = (h >> 54) as usize;
        check(h != 0 && thread < 64, "invalid entity handle")?;
        let owner = self.m.at(self.anchor[4], 0x50 + thread * 16, 16)?;
        let shift = small(&owner, 8);
        let slot = h as u32;
        check(
            shift <= 30 && slot < word(&owner, 12) && slot >> shift < u32::from(small(&owner, 10)),
            "invalid entity directory",
        )?;
        let page = self
            .m
            .ptr(wide(&owner, 0), 8 * ((slot >> shift) as usize))?;
        let salt = self
            .m
            .at(page, 8 * ((slot & ((1 << shift) - 1)) as usize), 8)?;
        check(
            u64::from(word(&salt, 0)) == (h >> 32) & 0x3fffff,
            "entity generation changed",
        )?;
        let storage = self.storage(small(&salt, 4) as usize)?;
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
                let data = self.m.at(column, 0, kind.stride * 64)?;
                for (row, h) in rows {
                    check(row < 64, "bad component row")?;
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
