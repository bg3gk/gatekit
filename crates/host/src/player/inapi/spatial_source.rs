//! Client spatial grid, Steam 27290467. Grid records are broad-phase
//! candidates only. Read current transforms and placement from the ECS.
use super::{
    DX11, Error, Field, Fields, Found, Layout, Nearby, Source, Sphere, Target, VULKAN, World,
    canonical, client, coordinates, in_world, inapi, observe, placed, read_target, translation,
};

#[cfg(test)]
mod tests;

const CELLS: usize = 4096;
const CANDIDATES: usize = 4096;
const GRID_SIZE: usize = 152;
const CELL_WIDTH: f32 = 12.727_922;
const RECORD: usize = 24;

#[derive(Default, Clone, Copy, Debug)]
pub(super) struct Stats {
    pub calls: u64,
    pub candidates: u64,
    pub processed: u64,
    pub full_scans: u64,
    pub page_reads: u64,
    pub matched: u64,
}

#[derive(Default)]
pub(super) struct SourceIndex {
    // Cache only the singleton identity. Never retain a component address,
    // a cell membership list, or a pointer into the hash table.
    grid: Option<(u64, u64)>,
    pub stats: Stats,
}

fn grid_slot(layout: Layout) -> Result<usize, Error> {
    match layout {
        VULKAN => Ok(0x630853c),
        DX11 => Ok(0x607ed8c),
        _ => Err(Error::Unavailable),
    }
}

fn word(data: &[u8], at: usize) -> usize {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize
}

fn wide(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

fn cells(sphere: Sphere, min: [f32; 3], size: usize) -> Result<Vec<usize>, Error> {
    if !sphere.valid() {
        return Err(Error::Invalid);
    }
    if !(1..=32767).contains(&size) || !min.into_iter().all(f32::is_finite) {
        return Err(Error::Unavailable);
    }
    let axis = |p: f32, origin: f32| {
        let cell = |v: f32| (((v - origin) / CELL_WIDTH) as usize).min(size);
        cell(p - sphere.radius)..=cell(p + sphere.radius)
    };
    let x = axis(sphere.x, min[0]);
    let z = axis(sphere.z, min[2]);
    if x.clone().count() * z.clone().count() > CELLS {
        return Err(Error::Capacity);
    }
    let mut keys: Vec<_> = x
        .flat_map(|x| z.clone().map(move |z| x * size + z))
        .collect();
    // The upper clamp is inclusive, so two perimeter cells can share a key.
    keys.dedup();
    Ok(keys)
}

// Integer keys use the key itself modulo bucket count. A negative link
// terminates a chain. A bad link is loss of the source, never an empty cell.
fn cell(m: &impl Source, h: &[u8], key: usize) -> client::Result<Option<u64>> {
    let n = word(h, 44);
    if n == 0 {
        return Ok(None);
    }
    let buckets = word(h, 8);
    if !(1..=1 << 20).contains(&buckets) {
        return Err(Error::Unavailable.into());
    }
    let bucket = key % buckets;
    let link = |base, i| -> client::Result<i32> { Ok(word(&m.at(base, i * 4, 4)?, 0) as i32) };
    let mut i = link(wide(h, 0), bucket)?;
    for _ in 0..=n.min(64) {
        if i < 0 {
            if i == -1 || i == -2 - bucket as i32 {
                return Ok(None);
            }
            return Err(Error::Changed.into());
        }
        let index = i as usize;
        if index >= n {
            return Err(Error::Changed.into());
        }
        let current = word(&m.at(wide(h, 32), 4 * index, 4)?, 0);
        if current % buckets != bucket {
            return Err(Error::Changed.into());
        }
        if current == key {
            let values = wide(h, 48);
            if values < 0x10000 {
                return Err(Error::Unavailable.into());
            }
            return Ok(Some(
                values
                    .checked_add((index * 48) as u64)
                    .ok_or(Error::Unavailable)?,
            ));
        }
        i = link(wide(h, 16), index)?;
    }
    Err(Error::Unavailable.into())
}

fn collect(
    m: &impl Source,
    grid: u64,
    sphere: Sphere,
    stats: &mut Stats,
) -> client::Result<Vec<u64>> {
    let header = m.at(grid, 0, GRID_SIZE)?;
    client::Map::new(&header, 65536)?;
    let mut handles = Vec::new();
    for key in cells(sphere, coordinates(&header[128..140])?, word(&header, 140))? {
        let Some(at) = cell(m, &header, key)? else {
            continue;
        };
        let array = m.at(at, 0, 16)?;
        let (base, n) = client::array(&array, 0, 65536)?;
        if n == 0 {
            continue;
        }
        if handles.len() + n > CANDIDATES {
            return Err(Error::Capacity.into());
        }
        let records = m.at(base, 0, n * RECORD)?;
        stats.page_reads += 1;
        stats.candidates += n as u64;
        for record in records.as_chunks::<RECORD>().0 {
            handles.push(wide(record, 0));
        }
        if array != m.at(at, 0, 16)? {
            return Err(Error::Changed.into());
        }
    }
    if header != m.at(grid, 0, GRID_SIZE)? {
        return Err(Error::Changed.into());
    }
    handles.sort_unstable();
    if handles.first() == Some(&0) || handles.windows(2).any(|p| p[0] == p[1]) {
        return Err(Error::Changed.into());
    }
    Ok(handles)
}

fn retired(m: &impl Source, directory: u64, instance: u64) -> bool {
    World::storage_index(m, directory, instance).is_err_and(|e| e.is::<client::StaleEntity>())
}

pub(super) fn removed(world: u64, instance: u64) -> bool {
    observe(Some(world), |source, proof, _| {
        Ok(retired(source, proof.directory(), instance))
    })
    .is_ok_and(|(_, gone, _, _)| gone)
}

// The cell can still carry a retired generation. If retirement races the
// row read, only a fresh salt mismatch can turn another error into absence.
fn candidate<T>(
    read: client::Result<Option<T>>,
    gone: impl FnOnce() -> bool,
) -> client::Result<Option<T>> {
    match read {
        Err(e) if e.is::<client::StaleEntity>() || gone() => Ok(None),
        other => other,
    }
}

// Only the centre lookup itself may turn a stale salt or changed UUID
// into a terminal event. Keep this inside both world consistency checks.
fn center_position(result: client::Result<[f32; 3]>) -> client::Result<Option<[f32; 3]>> {
    match result {
        Err(e) if e.is::<client::StaleEntity>() || e.downcast_ref() == Some(&Error::Stale) => {
            Ok(None)
        }
        other => other.map(Some),
    }
}

impl SourceIndex {
    pub(super) fn sample(&mut self, center: Target, radius: f32) -> Result<Nearby, Error> {
        self.stats.calls += 1;
        let result = observe(Some(center.world), |source, proof, generation| {
            in_world(source, proof, |w| {
                let layout = proof.party;
                let fields = Fields::new(layout);
                let grid = Field::new(grid_slot(layout)?, 1074, GRID_SIZE).resolve(w)?;
                let instance = match self.grid {
                    Some((g, h)) if g == generation => h,
                    _ => {
                        self.stats.full_scans += 1;
                        let [entity] = w
                            .singletons([grid], &mut Default::default(), generation)?
                            .ok_or(Error::Ambiguous)?;
                        self.grid = Some((generation, entity.handle));
                        entity.handle
                    }
                };
                let singleton = w.entity(instance).inspect_err(|e| {
                    if e.is::<client::StaleEntity>() {
                        self.grid = None;
                    }
                })?;
                let Some(location) = w.column(&singleton, grid)? else {
                    self.grid = None;
                    return Err(Error::Changed.into());
                };
                let Some([x, y, z]) =
                    center_position(read_target(w, &fields, center, |r| r.position()))?
                else {
                    return Ok(None);
                };
                let sphere = Sphere { x, y, z, radius };
                let candidates = collect(source, location, sphere, &mut self.stats)?;
                let character = fields.character.resolve(w)?;
                let item = Field::new(layout.item, 902, 1).resolve(w)?;
                let member = Field::new(layout.inventory_member, 873, 16).resolve(w)?;
                let off = Field::new(layout.off_stage, 607, 1).resolve(w)?;
                let transform = fields.transform.resolve(w)?;
                let uuid = fields.uuid.resolve(w)?;
                let read = |instance| -> client::Result<Option<Found>> {
                    let entity = w.entity(instance)?;
                    let has = |k| w.column(&entity, k).map(|v| v.is_some());
                    if placed(has(character)?, has(item)?, false, has(member)?, has(off)?)
                        != Some(inapi::CHARACTER)
                    {
                        return Ok(None);
                    }
                    let Some(column) = w.column(&entity, transform)? else {
                        return Ok(None);
                    };
                    let pos = translation(source, Some(column))?;
                    if !sphere.contains(pos) {
                        return Ok(None);
                    }
                    let uuid = match w.column(&entity, uuid)? {
                        Some(at) => canonical(source.at(at, 0, 16)?.try_into().unwrap()),
                        None => [0; 16],
                    };
                    let [x, y, z] = pos;
                    Ok(Some(Found {
                        kind: inapi::CHARACTER,
                        instance,
                        uuid,
                        x,
                        y,
                        z,
                    }))
                };
                let mut rows = Vec::new();
                for instance in candidates {
                    self.stats.processed += 1;
                    if let Some(row) = candidate(read(instance), || {
                        retired(source, proof.directory(), instance)
                    })? {
                        if rows.len() >= inapi::MAX_SPATIAL_ROWS {
                            return Err(Error::Capacity.into());
                        }
                        rows.push(row);
                    }
                }
                let Some(position) = center_position(read_target(w, &fields, center, |r| {
                    if rows.iter().all(|row| row.instance != center.instance)
                        && w.column(&r.entity, off)?.is_none()
                        && w.column(&r.entity, member)?.is_none()
                        && w.column(&r.entity, item)?.is_none()
                    {
                        return Err(Error::Changed.into());
                    }
                    r.position()
                }))?
                else {
                    return Ok(None);
                };
                if position != [x, y, z] {
                    return Err(Error::Changed.into());
                }
                Ok(Some(rows))
            })
        });
        match result {
            Ok((_, None, _, _)) => Err(Error::Stale),
            Ok((world, Some(rows), revision, age_micros)) => {
                self.stats.matched += rows.len() as u64;
                Ok(Nearby {
                    world,
                    rows,
                    revision,
                    age_micros,
                })
            }
            Err(Error::Stale) => Err(Error::Changed),
            Err(e) => Err(e),
        }
    }
}
