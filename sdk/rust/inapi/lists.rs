use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::INAPI_CHARACTER_SNAPSHOTS;
use crate::INAPI_WORLD_NEARBY;

/// Maximum rows returned by one search or supplied in one batch.
pub const MAX_ROWS: usize = 512;
/// [`Found::kind`] for a character.
pub const CHARACTER: u8 = 1;
/// [`Found::kind`] for a container placed in the world.
pub const CONTAINER: u8 = 2;

crate::__gatekit_record! {
    /// A point and inclusive radius in metres on the current level.
    Sphere { x: f32, y: f32, z: f32, radius: f32 }
}

impl Sphere {
    pub(super) fn around(position: impl Into<[f32; 3]>, radius: f32) -> Result<Self, Error> {
        let [x, y, z] = position.into();
        let sphere = Self { x, y, z, radius };
        sphere.valid().then_some(sphere).ok_or(Error::Invalid)
    }

    /// Check for finite coordinates and a finite, nonnegative radius.
    pub fn valid(&self) -> bool {
        self.radius >= 0.0
            && [self.x, self.y, self.z, self.radius]
                .into_iter()
                .all(f32::is_finite)
    }

    /// Includes the boundary. Widen before subtracting so even extreme
    /// finite coordinates cannot overflow the distance calculation.
    pub fn contains(&self, point: [f32; 3]) -> bool {
        self.valid()
            && [self.x, self.y, self.z]
                .into_iter()
                .zip(point)
                .map(|(a, b)| (f64::from(a) - f64::from(b)).powi(2))
                .sum::<f64>()
                <= f64::from(self.radius).powi(2)
    }
}

impl From<Position> for [f32; 3] {
    fn from(p: Position) -> Self {
        [p.x, p.y, p.z]
    }
}

crate::__gatekit_record! {
    /// One entity at its observed position. Use its instance only within
    /// the session and world of the enclosing [`Nearby`].
    Found {
        instance: u64,
        /// All zero if a stable UUID is absent. Property reads require a UUID.
        uuid: [u8; 16],
        /// Either [`CHARACTER`] or [`CONTAINER`].
        kind: u8,
        x: f32, y: f32, z: f32,
    }
}

impl Found {
    pub(super) fn decode_in(bytes: &[u8], sphere: Sphere) -> Option<Self> {
        let row = Self::decode(bytes)?;
        (matches!(row.kind, CHARACTER | CONTAINER)
            && row.instance != 0
            && sphere.contains([row.x, row.y, row.z]))
        .then_some(row)
    }

    /// Use the world returned by this search, even after a reload.
    pub fn target(&self, world: u64) -> Target {
        Target {
            world,
            uuid: self.uuid,
            instance: self.instance,
        }
    }
}

/// A single search observation. Row order can change on each call.
#[derive(Debug, PartialEq)]
pub struct Nearby {
    pub world: u64,
    pub revision: u64,
    pub age_micros: u64,
    pub rows: Vec<Found>,
}

/// Search access on the current level.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct World(pub(super) Client);

/// An owned [`Nearby`] with the calling mod's client for later queries.
#[cfg(not(target_arch = "wasm32"))]
pub struct Search {
    client: Client,
    result: Nearby,
}

#[cfg(not(target_arch = "wasm32"))]
impl std::ops::Deref for Search {
    type Target = Nearby;
    fn deref(&self) -> &Nearby {
        &self.result
    }
}

impl Nearby {
    fn targets(&self, kind: u8) -> Vec<Target> {
        self.rows
            .iter()
            .filter(|row| row.kind == kind)
            .map(|row| row.target(self.world))
            .collect()
    }

    /// Select container identities from this same observation.
    pub fn containers(&self) -> Vec<Target> {
        self.targets(CONTAINER)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Search {
    /// Select character identities without reading the world again.
    pub fn characters(&self) -> Characters {
        Characters {
            game: Game(self.client),
            targets: self.targets(CHARACTER),
        }
    }
}

/// Ordered targets captured by [`Search::characters`].
#[cfg(not(target_arch = "wasm32"))]
pub struct Characters {
    game: Game,
    targets: Vec<Target>,
}

#[cfg(not(target_arch = "wasm32"))]
impl std::ops::Deref for Characters {
    type Target = [Target];
    fn deref(&self) -> &[Target] {
        &self.targets
    }
}

/// Exactly one result for each input, in input order. Zip with the original
/// targets to retain identity even for absent components or stale handles.
pub type Snapshots = Vec<Result<Snapshot, Error>>;

#[cfg(not(target_arch = "wasm32"))]
impl Characters {
    /// Read these targets together. See [`Game::snapshots`] for errors.
    pub fn snapshots(&self) -> Result<Snapshots, Error> {
        self.game.snapshots(self)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Game {
    /// Search the active world.
    pub fn world(self) -> World {
        World(self.0)
    }

    /// Read one character found by [`World::nearby`]. The same checks and
    /// errors apply as for [`Character::snapshot`].
    pub fn snapshot(self, target: Target) -> Result<Snapshot, Error> {
        read_target(self.0, INAPI_CHARACTER_SNAPSHOT, target)
    }
}

query! {
    NEARBY, World::nearby(&self, position: impl Into<[f32; 3]>, radius: f32) -> Search {
        let sphere = Sphere::around(position, radius)?;
        let mut input = [0; Sphere::SIZE];
        sphere.encode(&mut input).ok_or(Error::Invalid)?;
        let mut output = vec![0; NEARBY_SIZE];
        let bytes = request(self.0, INAPI_WORLD_NEARBY, &input, &mut output)?;
        Ok(Search { client: self.0, result: decode_nearby(bytes, sphere)? })
    }
    command: "inapi.world.", parameters: &["position", "radius"],
    args: r#" [{"x":1,"y":2,"z":3},15]"#,
    output: Found as "Nearby",
    summary: "Finds characters and world containers in an inclusive sphere.",
    conditions: "A Position or XYZ array supplies a point on the current level, never a saved entity reference. The console accepts the position object. Coordinates and radius are finite metres with Y vertical. Radius zero includes the exact centre.",
    result: "One search samples positions once and rechecks the world. It covers published client characters and items with their own inventory, including the centre if eligible. It excludes inventory members, entities marked OffStage and entities without a published position. Distance implies no visibility, path, interaction rights or party membership. JSON returns world, revision, age_micros and two lists, characters and containers. Each entry carries world, uuid, decimal string instance and x, y, z. An all-zero UUID indicates no stable UUID.",
    errors: "Invalid means invalid coordinates or a negative or non-finite radius. Capacity means over 512 matches with no partial result. Stale means the world or an observed identity changed.",
    example: "let hero = game.party().controlled()?;\nlet nearby = game.world().nearby(hero.position()?, 15.0)?;\nlet containers = nearby.containers();",
    guest: Nearby {
        let sphere = Sphere::around(position, radius)?;
        let bytes = guest::request(self.0, INAPI_WORLD_NEARBY, sphere).await?;
        decode_nearby(&bytes, sphere)
    },
    script: concat!(selected!(), "let nearby = game.world().nearby(hero.position().await?, 30.0).await?;\nemit(nearby.containers().len());"),
}

query! {
    SNAPSHOTS, Game::snapshots(&self, targets: &[Target]) -> Snapshots {
        let input = encode_targets(targets)?;
        let size = snapshots_size(input.len()).ok_or(Error::Capacity)?;
        let mut output = vec![0; size];
        let bytes = request(self.0, INAPI_CHARACTER_SNAPSHOTS, &input, &mut output)?;
        decode_snapshots(bytes, targets.len())
    }
    command: "inapi.character.", parameters: &["targets"],
    args: r#" [[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]]"#,
    output: Snapshot as "Snapshots",
    summary: "Reads hit points and positions for saved characters in one Host request.",
    conditions: "Pass targets in the desired order. In the console paste the entire nearby result or a list of character targets as the single argument. Keep instance as a decimal string.",
    result: concat!("Fresh values can differ from the search. Host checks two samples per character. JSON returns rows in input order, each with target and either snapshot or error. ", health_result!(), " ", position_result!()),
    errors: "Capacity means over 512 targets. A world change during sampling can invalidate the whole batch. A per-target Stale means a different world, instance or UUID. Changed means different values for the same identity. Unavailable includes missing UUID or components. Keep the error with the corresponding target.",
    example: "let hero = game.party().controlled()?;\nlet nearby = game.world().nearby(hero.position()?, 15.0)?;\nlet characters = nearby.characters();\nlet states = characters.snapshots()?;\nfor (target, state) in characters.iter().zip(states) {\n    client.log(&format!(\"{}: {state:?}\", target.uuid()));\n}",
}

crate::__gatekit_record! {
    #[doc(hidden)]
    SearchHeader { world: u64, revision: u64, age_micros: u64, count: u32 }
}

const SEARCH_PREFIX: usize = 1 + SearchHeader::SIZE;
const COUNT: usize = size_of::<u32>();
const STATE: usize = 1 + Snapshot::SIZE;
#[doc(hidden)]
pub const NEARBY_SIZE: usize = SEARCH_PREFIX + Found::SIZE * MAX_ROWS;

fn row_count(bytes: usize, stride: usize) -> Option<usize> {
    let count = bytes / stride;
    (count <= MAX_ROWS && bytes.is_multiple_of(stride)).then_some(count)
}

#[doc(hidden)]
pub fn snapshots_size(input_len: usize) -> Option<usize> {
    let count = row_count(input_len.checked_sub(COUNT)?, Target::SIZE)?;
    Some(1 + COUNT + count * STATE)
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_targets(targets: &[Target]) -> Result<Vec<u8>, Error> {
    if targets.len() > MAX_ROWS {
        return Err(Error::Capacity);
    }
    let mut input = vec![0; COUNT + targets.len() * Target::SIZE];
    input[..COUNT].copy_from_slice(&(targets.len() as u32).to_le_bytes());
    for (target, row) in targets
        .iter()
        .zip(input[COUNT..].as_chunks_mut::<{ Target::SIZE }>().0)
    {
        target.encode(row).ok_or(Error::Invalid)?;
    }
    Ok(input)
}

fn counted(bytes: &[u8], stride: usize) -> Option<&[u8]> {
    let (count, rows) = bytes.split_first_chunk::<COUNT>()?;
    (row_count(rows.len(), stride)? == u32::from_le_bytes(*count) as usize).then_some(rows)
}

#[doc(hidden)]
pub fn decode_targets(input: &[u8]) -> Option<Vec<Target>> {
    counted(input, Target::SIZE)?
        .as_chunks::<{ Target::SIZE }>()
        .0
        .iter()
        .map(|row| Target::decode(row))
        .collect()
}

#[doc(hidden)]
pub fn encode_nearby(result: Result<Nearby, Error>) -> Vec<u8> {
    let nearby = match result {
        Ok(value) => value,
        Err(error) => return vec![error as u8],
    };
    if nearby.rows.len() > MAX_ROWS {
        return vec![Error::Capacity as u8];
    }
    let header = SearchHeader {
        world: nearby.world,
        revision: nearby.revision,
        age_micros: nearby.age_micros,
        count: nearby.rows.len() as u32,
    };
    let mut bytes = vec![0; SEARCH_PREFIX + nearby.rows.len() * Found::SIZE];
    if header.encode(&mut bytes[1..SEARCH_PREFIX]).is_none() {
        return vec![Error::Unavailable as u8];
    }
    for (found, row) in nearby
        .rows
        .iter()
        .zip(bytes[SEARCH_PREFIX..].as_chunks_mut::<{ Found::SIZE }>().0)
    {
        if found.encode(row).is_none() {
            return vec![Error::Unavailable as u8];
        }
    }
    bytes
}

#[doc(hidden)]
pub fn encode_snapshots(result: Result<Snapshots, Error>) -> Vec<u8> {
    let states = match result {
        Ok(value) => value,
        Err(error) => return vec![error as u8],
    };
    if states.len() > MAX_ROWS {
        return vec![Error::Capacity as u8];
    }
    let mut bytes = vec![0; 1 + COUNT + states.len() * STATE];
    bytes[1..1 + COUNT].copy_from_slice(&(states.len() as u32).to_le_bytes());
    for (state, row) in states
        .into_iter()
        .zip(bytes[1 + COUNT..].as_chunks_mut::<STATE>().0)
    {
        encode_fixed(state, row);
    }
    bytes
}

fn decode_nearby(bytes: &[u8], sphere: Sphere) -> Result<Nearby, Error> {
    let (head, body) = payload(bytes)?
        .split_at_checked(SearchHeader::SIZE)
        .ok_or(Error::Unavailable)?;
    let header = SearchHeader::decode(head).ok_or(Error::Unavailable)?;
    if header.world == 0
        || header.revision == 0
        || row_count(body.len(), Found::SIZE) != Some(header.count as usize)
    {
        return Err(Error::Unavailable);
    }
    let mut instances = std::collections::HashSet::with_capacity(header.count as usize);
    let mut rows = Vec::with_capacity(header.count as usize);
    for bytes in body.as_chunks::<{ Found::SIZE }>().0 {
        let row = Found::decode_in(bytes, sphere).ok_or(Error::Unavailable)?;
        if !instances.insert(row.instance) {
            return Err(Error::Unavailable);
        }
        rows.push(row);
    }
    Ok(Nearby {
        world: header.world,
        revision: header.revision,
        age_micros: header.age_micros,
        rows,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_snapshots(bytes: &[u8], expected: usize) -> Result<Snapshots, Error> {
    let rows = counted(payload(bytes)?, STATE).ok_or(Error::Unavailable)?;
    if rows.len() / STATE != expected {
        return Err(Error::Unavailable);
    }
    rows.as_chunks::<STATE>()
        .0
        .iter()
        .map(|row| decode_fixed(row))
        .collect::<Option<_>>()
        .ok_or(Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Sphere = Sphere {
        x: 1.,
        y: 2.,
        z: 3.,
        radius: 5.,
    };
    const HERO: Found = Found {
        instance: (1 << 53) + 1,
        uuid: [3; 16],
        kind: CHARACTER,
        x: 4.,
        y: -2.,
        z: 3.,
    };
    const STATE_A: Snapshot = Snapshot {
        current: 0,
        maximum: 20,
        x: 1.,
        y: 2.,
        z: 3.,
        revision: 1,
        age_micros: 10,
    };

    fn nearby(rows: Vec<Found>) -> Nearby {
        Nearby {
            world: u64::MAX,
            revision: 9,
            age_micros: 20,
            rows,
        }
    }

    #[test]
    fn sphere_includes_boundary_and_uses_height() {
        assert!(AREA.contains([4., -2., 3.]));
        assert!(AREA.contains([1., 7., 3.]));
        assert!(!AREA.contains([1., 7f32.next_up(), 3.]));
        assert!(!AREA.contains([1., 2., -3.]));
        let zero = Sphere { radius: 0., ..AREA };
        assert!(zero.contains([1., 2., 3.]));
        assert!(!zero.contains([1., 2., 3f32.next_up()]));
        let extreme = Sphere {
            x: f32::MAX,
            radius: f32::MAX,
            ..AREA
        };
        assert!(!extreme.contains([f32::MIN, 2., 3.]));
        assert!(
            !Sphere {
                radius: -1.,
                ..AREA
            }
            .valid()
        );
        for bad in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY] {
            for invalid in [
                Sphere { x: bad, ..AREA },
                Sphere { y: bad, ..AREA },
                Sphere { z: bad, ..AREA },
                Sphere {
                    radius: bad,
                    ..AREA
                },
            ] {
                assert!(!invalid.valid());
                assert!(!invalid.contains([1., 2., 3.]));
                assert!(invalid.encode(&mut [0; Sphere::SIZE]).is_none());
            }
            assert!(!AREA.contains([1., bad, 3.]));
        }
    }

    #[test]
    fn search_header_and_rows_match_header_without_native_padding() {
        let chest = Found {
            instance: HERO.instance - 1,
            uuid: [0; 16],
            kind: CONTAINER,
            ..HERO
        };
        let bytes = encode_nearby(Ok(nearby(vec![HERO, chest])));
        assert_eq!(
            (Sphere::SIZE, Found::SIZE, NEARBY_SIZE),
            (16, 37, 29 + 37 * 512)
        );
        assert_eq!(bytes.len(), 29 + 2 * 37);
        assert_eq!(bytes[0], 0);
        assert_eq!(bytes[1..9], u64::MAX.to_le_bytes());
        assert_eq!(bytes[9..17], 9u64.to_le_bytes());
        assert_eq!(bytes[17..25], 20u64.to_le_bytes());
        assert_eq!(bytes[25..29], 2u32.to_le_bytes());
        assert_eq!(bytes[29..37], HERO.instance.to_le_bytes());
        assert_eq!(bytes[37..53], HERO.uuid);
        assert_eq!(bytes[53], 1);
        assert_eq!(bytes[54..58], HERO.x.to_le_bytes());
        assert_eq!(bytes[90], 2);
        assert_eq!(decode_nearby(&bytes, AREA), Ok(nearby(vec![HERO, chest])));
        assert_eq!(HERO.target(u64::MAX).world, u64::MAX);
    }

    #[test]
    fn empty_and_exact_capacity_are_distinct_from_overflow() {
        for n in [0, MAX_ROWS] {
            let rows: Vec<_> = (0..n)
                .map(|i| Found {
                    instance: 1 + i as u64,
                    ..HERO
                })
                .collect();
            let bytes = encode_nearby(Ok(nearby(rows.clone())));
            assert_eq!(decode_nearby(&bytes, AREA), Ok(nearby(rows)));
            let targets = vec![HERO.target(1); n];
            let input = encode_targets(&targets).unwrap();
            assert_eq!(decode_targets(&input), Some(targets));
            let states = vec![Ok(STATE_A); n];
            let output = encode_snapshots(Ok(states.clone()));
            assert_eq!(snapshots_size(input.len()), Some(output.len()));
            assert_eq!(decode_snapshots(&output, n), Ok(states));
        }
        let large = MAX_ROWS + 1;
        assert_eq!(
            encode_targets(&vec![HERO.target(1); large]),
            Err(Error::Capacity)
        );
        assert_eq!(encode_nearby(Ok(nearby(vec![HERO; large]))), [6]);
        assert_eq!(encode_snapshots(Ok(vec![Ok(STATE_A); large])), [6]);
        assert_eq!(decode_nearby(&[6], AREA), Err(Error::Capacity));
        assert_eq!(decode_snapshots(&[6], large), Err(Error::Capacity));
        for invalid in [0, 3, 5, 4 + large * 32, usize::MAX] {
            assert_eq!(snapshots_size(invalid), None);
        }
    }

    #[test]
    fn reject_bad_counts_truncation_duplicates_and_out_of_scope_rows() {
        let good = encode_nearby(Ok(nearby(vec![HERO])));
        for n in 0..good.len() {
            assert_eq!(decode_nearby(&good[..n], AREA), Err(Error::Unavailable));
        }
        let mut bad = good.clone();
        bad.push(0);
        assert_eq!(decode_nearby(&bad, AREA), Err(Error::Unavailable));
        for range in [1..9, 9..17, 25..29, 29..37, 53..54] {
            let mut bad = good.clone();
            bad[range].fill(0);
            assert_eq!(decode_nearby(&bad, AREA), Err(Error::Unavailable));
        }
        for range in [25..29, 54..58] {
            let mut bad = good.clone();
            bad[range].fill(0xff);
            assert_eq!(decode_nearby(&bad, AREA), Err(Error::Unavailable));
        }
        for rows in [vec![HERO, HERO], vec![Found { z: 99., ..HERO }]] {
            assert_eq!(
                decode_nearby(&encode_nearby(Ok(nearby(rows))), AREA),
                Err(Error::Unavailable)
            );
        }
        let mut input = encode_targets(&[HERO.target(1)]).unwrap();
        assert_eq!(input.len(), 36);
        assert_eq!(input[..4], 1u32.to_le_bytes());
        assert!(decode_targets(&input[..35]).is_none());
        input.push(0);
        assert!(decode_targets(&input).is_none());
        input.pop();
        input[..4].fill(0xff);
        assert!(decode_targets(&input).is_none());
    }

    #[test]
    fn per_target_failures_preserve_order_and_reject_corrupt_envelopes() {
        let states = vec![
            Ok(STATE_A),
            Err(Error::Stale),
            Err(Error::Changed),
            Err(Error::Unavailable),
            Ok(Snapshot {
                current: 17,
                ..STATE_A
            }),
        ];
        let bytes = encode_snapshots(Ok(states.clone()));
        assert_eq!(bytes.len(), 5 + states.len() * 37);
        assert_eq!(bytes[..5], [0, 5, 0, 0, 0]);
        assert_eq!(bytes[5..42], encode(Ok(STATE_A)));
        assert_eq!(bytes[42], 4);
        assert_eq!(bytes[79], 5);
        assert_eq!(decode_snapshots(&bytes, 5), Ok(states));
        assert_eq!(decode_snapshots(&bytes, 4), Err(Error::Unavailable));
        for n in 0..bytes.len() {
            assert_eq!(decode_snapshots(&bytes[..n], 5), Err(Error::Unavailable));
        }
        let mut extra = bytes.clone();
        extra.push(0);
        assert_eq!(decode_snapshots(&extra, 5), Err(Error::Unavailable));
        for (index, value) in [(0, 1), (1, 255), (26, 0), (42, 255), (43, 1)] {
            let mut bad = bytes.clone();
            bad[index] = value;
            assert_eq!(decode_snapshots(&bad, 5), Err(Error::Unavailable));
        }
        for error in [
            Error::Changed,
            Error::Stale,
            Error::Invalid,
            Error::Capacity,
        ] {
            assert_eq!(
                decode::<Snapshot>(&encode::<Snapshot>(Err(error))),
                Err(error)
            );
            assert_eq!(
                decode_snapshots(&encode_snapshots(Err(error)), 5),
                Err(error)
            );
        }
    }
}
