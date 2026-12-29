use super::*;
use std::cell::Cell;

const GRID: u64 = 0x10000;
const HEADS: usize = 160;
const NEXT: usize = 176;
const KEYS: usize = 192;
const VALUES: usize = 208;
const RECORDS: usize = 384;

struct Fixture {
    bytes: [u8; 512],
    reads: Cell<usize>,
    change: Option<usize>,
}

impl Fixture {
    fn set(&mut self, at: usize, value: u32) {
        self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn pointer(&mut self, at: usize, offset: usize) {
        self.bytes[at..at + 8].copy_from_slice(&(GRID + offset as u64).to_le_bytes());
    }

    // Keys 0 and 3 collide. Key 1 has no character array.
    fn grid() -> Self {
        let mut f = Self {
            bytes: [0; 512],
            reads: Cell::new(0),
            change: None,
        };
        f.pointer(0, HEADS);
        f.pointer(16, NEXT);
        f.pointer(32, KEYS);
        f.pointer(48, VALUES);
        for offset in [8, 24, 28, 40, 44, 56] {
            f.set(offset, 3);
        }
        f.set(140, 3);
        for (i, (head, next, key)) in [(1, -2, 0), (2, 0, 3), (-1, -3, 1)].into_iter().enumerate() {
            f.set(HEADS + i * 4, head as u32);
            f.set(NEXT + i * 4, next as u32);
            f.set(KEYS + i * 4, key);
        }
        for (i, id) in [21, 12].into_iter().enumerate() {
            let array = VALUES + i * 48;
            let record = RECORDS + i * RECORD;
            f.pointer(array, record);
            f.set(array + 8, 1);
            f.set(array + 12, 1);
            f.set(record, id);
            f.set(record + 4, 9);
        }
        f
    }
}

impl Source for Fixture {
    fn read(&self, at: u64, len: usize) -> client::Result<Vec<u8>> {
        let p = (at - GRID) as usize;
        let mut data = self.bytes.get(p..p + len).ok_or("invalid read")?.to_vec();
        self.reads.set(self.reads.get() + 1);
        if self.change == Some(p) && self.reads.get() > 5 {
            data[0] ^= 1;
        }
        Ok(data)
    }
}

fn sphere(x: f32, z: f32, radius: f32) -> Sphere {
    Sphere {
        x,
        y: 5.,
        z,
        radius,
    }
}

#[test]
fn horizontal_cover_includes_boundaries_and_clamps_once() {
    let origin = [0.; 3];
    assert_eq!(
        cells(sphere(3.75, 2.25, 0.), [-100., 0., -89.], 16),
        Ok(vec![135])
    );
    assert_eq!(cells(sphere(-123., -5., 0.), origin, 3), Ok(vec![0]));
    assert_eq!(
        cells(sphere(0., 0., CELL_WIDTH), origin, 3),
        Ok(vec![0, 1, 3, 4])
    );
    assert_eq!(
        cells(sphere(20., 20., f32::MAX), origin, 3).unwrap(),
        (0..=12).collect::<Vec<_>>()
    );
    assert_eq!(
        cells(sphere(20., 20., f32::MAX), origin, 256),
        Err(Error::Capacity)
    );
    assert_eq!(cells(sphere(0., 0., -1.), origin, 3), Err(Error::Invalid));
    assert_eq!(
        cells(sphere(0., 0., 0.), origin, 0),
        Err(Error::Unavailable)
    );
}

#[test]
fn moving_centre_reads_only_intersecting_cells_and_follows_collisions() {
    let f = Fixture::grid();
    let mut stats = Stats::default();
    let a = (9u64 << 32) + 21;
    let b = (9u64 << 32) + 12;
    assert_eq!(
        collect(&f, GRID, sphere(1., 1., 0.), &mut stats).unwrap(),
        [a]
    );
    assert_eq!(
        collect(&f, GRID, sphere(14., 1., 0.), &mut stats).unwrap(),
        [b]
    );
    assert_eq!(
        collect(&f, GRID, sphere(12., 1., 2.), &mut stats).unwrap(),
        [b, a]
    );
    assert!(
        collect(&f, GRID, sphere(1., 14., 0.), &mut stats)
            .unwrap()
            .is_empty()
    );
    assert_eq!(stats.candidates, 4);
    assert_eq!(stats.page_reads, 4);
    assert_eq!(stats.full_scans, 0);
}

#[test]
fn new_occupancy_and_reused_slots_do_not_require_a_known_handle() {
    let mut f = Fixture::grid();
    let mut stats = Stats::default();
    let point = sphere(1., 14., 0.);
    assert!(collect(&f, GRID, point, &mut stats).unwrap().is_empty());
    f.pointer(VALUES + 96, RECORDS);
    f.set(VALUES + 104, 1);
    f.set(VALUES + 108, 1);
    assert_eq!(
        collect(&f, GRID, point, &mut stats).unwrap(),
        [(9u64 << 32) + 21]
    );
    f.set(RECORDS + 4, 10);
    assert_eq!(
        collect(&f, GRID, point, &mut stats).unwrap(),
        [(10u64 << 32) + 21]
    );
    f.set(VALUES + 108, 0);
    assert!(collect(&f, GRID, point, &mut stats).unwrap().is_empty());
}

#[test]
fn broken_chains_and_changing_tables_never_publish_an_empty_set() {
    let mut f = Fixture::grid();
    let point = sphere(1., 1., 0.);
    let read = |f: &Fixture| collect(f, GRID, point, &mut Stats::default());
    f.set(HEADS, 666);
    assert!(read(&f).is_err());
    f.set(HEADS, 1);
    f.set(NEXT + 4, 1);
    assert!(read(&f).is_err());
    assert!(f.reads.get() < 32);
    f.set(NEXT + 4, 0);
    f.reads.set(0);
    f.change = Some(0);
    assert!(read(&f).is_err());
    f.change = None;
    assert_eq!(read(&f).unwrap().len(), 1);
    f.set(VALUES + 8, CANDIDATES as u32 + 1);
    f.set(VALUES + 12, CANDIDATES as u32 + 1);
    assert_eq!(
        read(&f).map_err(super::super::failure),
        Err(Error::Capacity)
    );
}

#[test]
fn duplicate_and_null_members_are_not_evidence_of_an_exit() {
    let mut f = Fixture::grid();
    let read = |f: &Fixture| collect(f, GRID, sphere(12., 1., 2.), &mut Stats::default());
    f.set(RECORDS + RECORD, 21);
    assert!(read(&f).is_err());
    f.set(RECORDS + RECORD, 0);
    f.set(RECORDS + RECORD + 4, 0);
    assert!(read(&f).is_err());
}

#[test]
fn missing_data_does_not_prove_centre_loss() {
    assert_eq!(
        center_position(Err(client::StaleEntity.into())).unwrap(),
        None
    );
    assert_eq!(center_position(Err(Error::Stale.into())).unwrap(), None);
    assert!(center_position(Err(Error::Unavailable.into())).is_err());
    assert!(center_position(Err(Error::Changed.into())).is_err());
    assert_eq!(
        center_position(Ok([1., 2., 3.])).unwrap(),
        Some([1., 2., 3.])
    );
}

#[test]
fn a_retired_neighbour_does_not_interrupt_other_members() {
    let mut kept = Vec::new();
    for read in [Ok(Some(1)), Err(client::StaleEntity.into()), Ok(Some(3))] {
        kept.extend(candidate(read, || panic!("already checked")).unwrap());
    }
    assert_eq!(kept, [1, 3]);
    let missing = || -> client::Result<Option<u64>> { Err("entity not published".into()) };
    assert!(candidate(missing(), || false).is_err());
    assert_eq!(candidate(missing(), || true).unwrap(), None);
    assert!(candidate(Err::<Option<u64>, _>(Error::Stale.into()), || false).is_err());
}
