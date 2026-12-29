//! Bounded client snapshots and separately scheduled container interactions.
//! Only owned identities cross the caller boundary.
use super::{LIVE, world};
pub(crate) mod activation;
mod boosts;
mod components;
pub(in crate::player) mod container_ui;
mod context_menu;
mod creation_api;
mod creation_ui;
mod dialogue_api;
mod dialogue_ui;
pub(crate) mod events;
mod frame;
pub(super) mod health;
pub(super) mod health_source;
mod split_api;
mod split_players;
mod split_ui;
pub(crate) use health::{
    health_arm, health_disconnect, health_next, health_retire, health_subscribe, health_unsubscribe,
};
pub(super) mod notice;
pub(super) mod opening;
mod passive;
pub(super) mod reaction;
mod roster;
pub(super) mod routing;
pub(super) mod spatial;
mod spatial_source;
mod stats;
pub(crate) use spatial::{
    spatial_arm, spatial_disconnect, spatial_next, spatial_subscribe, spatial_unsubscribe,
};
mod check_api;
mod input_clients;
mod story;
mod summary;
mod trade_api;
mod trade_ui;
pub(super) mod ui;
mod ui_watch;
pub(crate) use input_clients::input_query;
pub(super) use input_clients::{
    Clients as InputClients, input_operation, input_read, input_register, input_retire,
};
pub(crate) use summary::{inspect, summary};
pub(crate) use ui::{native_ui_busy, tab_page_busy, ui_query};

mod weapon;
use gatekit_sdk::{
    self as sdk,
    inapi::{self, Controlled, Error, Found, Health, Nearby, Position, Snapshot, Sphere, Target},
};
use gatekit_session::client::{self, Kind, Source, World, dialogue};
pub(crate) use opening::{open, open_cancel, open_key, open_status, open_with};
pub(crate) use reaction::{
    reaction_answer, reaction_cancel, reaction_disconnect, reaction_key, reaction_status,
    reactions, tool_next as reaction_next, tool_subscribe as reaction_subscribe,
    tool_unsubscribe as reaction_unsubscribe, view,
};
use std::{
    cell::{Cell, OnceCell},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

pub(in crate::player) fn retire_ui_readers(owner: &str, generation: u64) {
    ui::keyboard::SOURCE.retire(owner, generation);
    ui::mouse::SOURCE.retire(owner, generation);
    for source in &ui::pad::SOURCES {
        source.retire(owner, generation);
    }
    dialogue_api::SOURCE.retire(owner, generation);
    creation_api::SOURCE.retire(owner, generation);
    split_api::SOURCE.retire(owner, generation);
    trade_api::SOURCE.retire(owner, generation);
    check_api::SOURCE.retire(owner, generation);
    ui::property::SOURCE.retire(owner, generation);
    ui::focus::SOURCE.retire(owner, generation);
}

pub(in crate::player) fn lose_ui_readers() {
    ui::keyboard::SOURCE.lost();
    ui::mouse::SOURCE.lost();
    for source in &ui::pad::SOURCES {
        source.lost();
    }
    dialogue_api::SOURCE.lost();
    creation_api::SOURCE.lost();
    split_api::SOURCE.lost();
    trade_api::SOURCE.lost();
    check_api::SOURCE.lost();
    ui::property::SOURCE.lost();
    ui::focus::SOURCE.lost();
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Layout {
    image: &'static str,
    control: usize,
    character: usize,
    member: usize,
    uuid: usize,
    health: usize,
    transform: usize,
    item: usize,
    inventory_owner: usize,
    inventory_member: usize,
    off_stage: usize,
}

// Steam 27290467 persistent component registrations. The world provider
// selects these only after matching the executable digest.
pub(super) const VULKAN: Layout = Layout {
    image: "bg3.exe",
    control: 0x62f0ef8,
    character: 0x63079b4,
    member: 0x6307d80,
    uuid: 0x62dac9c,
    health: 0x6307c2c,
    transform: 0x62de568,
    item: 0x6307b34,
    inventory_owner: 0x6307b80,
    inventory_member: 0x6307b6c,
    off_stage: 0x6307da4,
};
pub(super) const DX11: Layout = Layout {
    image: "bg3_dx11.exe",
    control: 0x6067748,
    character: 0x607e204,
    member: 0x607e5d0,
    uuid: 0x60514ec,
    health: 0x607e47c,
    transform: 0x6054db8,
    item: 0x607e384,
    inventory_owner: 0x607e3d0,
    inventory_member: 0x607e3bc,
    off_stage: 0x607e5f4,
};

struct Local {
    reads: Cell<usize>,
    bytes: Cell<usize>,
}

impl Source for Local {
    fn read(&self, at: u64, len: usize) -> client::Result<Vec<u8>> {
        self.reads
            .set(self.reads.get().checked_sub(1).ok_or("read limit")?);
        self.bytes
            .set(self.bytes.get().checked_sub(len).ok_or("byte limit")?);
        let mut bytes = vec![0; len];
        if !world::local(at.try_into()?, &mut bytes) {
            return Err("unpublished client data".into());
        }
        Ok(bytes)
    }
}

#[derive(PartialEq, Eq, Debug)]
struct Actor {
    player: u32,
    instance: u64,
    uuid: [u8; 16],
}

fn identity(player: u32, instance: u64, selected: u64, uuid: [u8; 16]) -> Result<Actor, Error> {
    if player == 0 || player > i32::MAX as u32 || instance == 0 || uuid == [0; 16] {
        return Err(Error::Unavailable);
    }
    if selected != instance {
        return Err(Error::Stale);
    }
    Ok(Actor {
        player,
        instance,
        uuid: canonical(uuid),
    })
}

fn canonical(mut uuid: [u8; 16]) -> [u8; 16] {
    // BG3 stores the first word and each subsequent half-word little endian.
    uuid[..4].reverse();
    for pair in uuid[4..].as_chunks_mut::<2>().0 {
        pair.reverse();
    }
    uuid
}

thread_local! {
    static SELECTION: std::cell::RefCell<client::Archetypes> = Default::default();
    static SPATIAL: std::cell::RefCell<client::Archetypes> = Default::default();
}

fn sample(
    source: &impl Source,
    proof: world::Inspection,
    generation: u64,
) -> client::Result<Actor> {
    Ok(sample_local(source, proof, generation)?.0)
}

fn sample_local(
    source: &impl Source,
    proof: world::Inspection,
    generation: u64,
) -> client::Result<(Actor, u64)> {
    in_world(source, proof, |w| {
        let (actor, local, _) = selection(w, proof, generation)?;
        Ok((actor, local))
    })
}

// Keep the validated row with its owning view for any additional fields
// needed in the same sample. The enclosing in_world rechecks the anchor.
fn selection(
    w: &World<'_, impl Source>,
    proof: world::Inspection,
    generation: u64,
) -> client::Result<(Actor, u64, client::Entity)> {
    let source = w.m;
    let layout = proof.party;
    let ui = dialogue::Layout::for_image(layout.image)?;
    let kind = |slot, id, width| -> client::Result<_> {
        let k = w.kind(slot)?;
        if k.size != width || k.id != id {
            return Err(Error::Unavailable.into());
        }
        Ok(k)
    };
    let control = kind(layout.control, 523, 1)?;
    let character = kind(layout.character, 749, 1)?;
    let member = kind(layout.member, 998, 56)?;
    let uuid = kind(layout.uuid, 2082, 16)?;
    let players = kind(ui.local_player_slot(), 1821, 64)?;
    let [actor, registry] = SELECTION
        .with_borrow_mut(|cache| w.singletons([control, players], cache, generation))?
        .ok_or(Error::Ambiguous)?;
    let slot = w.column(&registry, players)?.ok_or(Error::Unavailable)?;
    let data = source.at(slot, 0, 64)?;
    let (selected, local) = ui.selected(w, &data)?.ok_or(Error::Ambiguous)?;
    w.column(&actor, character)?.ok_or(Error::Unavailable)?;
    let user = w.column(&actor, member)?.ok_or(Error::Unavailable)?;
    let guid = w.column(&actor, uuid)?.ok_or(Error::Unavailable)?;
    let selected = identity(
        u32::from_le_bytes(source.at(user, 0, 4)?.try_into().unwrap()),
        actor.handle,
        selected,
        source.at(guid, 0, 16)?.try_into().unwrap(),
    )?;
    Ok((selected, local, actor))
}

fn observe<T>(
    expected: Option<u64>,
    sample: impl FnOnce(&Local, world::Inspection, u64) -> client::Result<T>,
) -> Result<(u64, T, u64, u64), Error> {
    static REVISION: AtomicU64 = AtomicU64::new(0);
    let session = LIVE.get().ok_or(Error::Unavailable)?;
    let (world, proof) = session.client_view()?;
    if let Some(generation) = expected {
        unchanged(generation, world)?;
    }
    let start = Instant::now();
    let source = Local {
        reads: Cell::new(32768),
        bytes: Cell::new(16 << 20),
    };
    let values = sample(&source, proof, world);
    unchanged(Some((world, proof)), session.client_view().ok())?;
    let values = values.map_err(failure)?;
    let revision = REVISION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| Error::Unavailable)?
        + 1;
    Ok((world, values, revision, start.elapsed().as_micros() as u64))
}

fn failure(why: Box<dyn std::error::Error + Send + Sync>) -> Error {
    if why.is::<client::StaleEntity>() {
        return Error::Stale;
    }
    why.downcast_ref::<Error>()
        .copied()
        .unwrap_or(Error::Unavailable)
}

fn unchanged<T: PartialEq>(first: T, second: T) -> Result<T, Error> {
    (first == second).then_some(first).ok_or(Error::Stale)
}

pub(crate) fn controlled() -> Result<Controlled, Error> {
    let (world, actor, revision, age_micros) = observe(None, |source, proof, generation| {
        Ok(unchanged(
            sample(source, proof, generation)?,
            sample(source, proof, generation)?,
        )?)
    })?;
    Ok(Controlled {
        world,
        player: actor.player,
        uuid: actor.uuid,
        instance: actor.instance,
        revision,
        age_micros,
    })
}

// Resolve requested descriptors once per copy, including for a whole batch.
// Do not require a health registration for a position-only read.
struct Field {
    slot: usize,
    id: usize,
    width: usize,
    checked: OnceCell<Result<Kind, Error>>,
}
impl Field {
    fn new(slot: usize, id: usize, width: usize) -> Self {
        Self {
            slot,
            id,
            width,
            checked: OnceCell::new(),
        }
    }
    fn resolve(&self, world: &World<'_, Local>) -> Result<Kind, Error> {
        *self.checked.get_or_init(|| {
            let k = world.kind(self.slot).map_err(failure)?;
            if k.id != self.id || k.size != self.width || k.stride != self.width {
                return Err(Error::Unavailable);
            }
            Ok(k)
        })
    }
}

struct Fields {
    character: Field,
    uuid: Field,
    health: Field,
    transform: Field,
}
impl Fields {
    fn new(l: Layout) -> Self {
        Self {
            character: Field::new(l.character, 749, 1),
            uuid: Field::new(l.uuid, 2082, 16),
            health: Field::new(l.health, 574, 40),
            transform: Field::new(l.transform, 1997, 40),
        }
    }
}

struct Row<'a, 'w> {
    source: &'a Local,
    world: &'w World<'a, Local>,
    entity: client::Entity,
    fields: &'w Fields,
}

impl Row<'_, '_> {
    fn column(&self, field: &Field) -> client::Result<Option<u64>> {
        self.world.column(&self.entity, field.resolve(self.world)?)
    }

    fn health(&self) -> client::Result<[i32; 2]> {
        hit_points(self.source, self.column(&self.fields.health)?)
    }

    fn position(&self) -> client::Result<[f32; 3]> {
        translation(self.source, self.column(&self.fields.transform)?)
    }
}

fn hit_points(source: &impl Source, column: Option<u64>) -> client::Result<[i32; 2]> {
    // eoc::HealthComponent stores temporary HP separately at +8.
    let data = source.at(column.ok_or(Error::Unavailable)?, 0, 8)?;
    Ok([
        i32::from_le_bytes(data[..4].try_into()?),
        i32::from_le_bytes(data[4..].try_into()?),
    ])
}

fn translation(source: &impl Source, column: Option<u64>) -> client::Result<[f32; 3]> {
    let data = source.at(column.ok_or(Error::Unavailable)?, 0x10, 12)?;
    coordinates(&data)
}

fn coordinates(data: &[u8]) -> client::Result<[f32; 3]> {
    let xyz =
        std::array::from_fn(|i| f32::from_le_bytes(data[4 * i..4 * i + 4].try_into().unwrap()));
    if !xyz.iter().all(|v| v.is_finite()) {
        return Err(Error::Unavailable.into());
    }
    Ok(xyz)
}

fn in_world<T, M: Source>(
    source: &M,
    proof: world::Inspection,
    read: impl FnOnce(&World<'_, M>) -> client::Result<T>,
) -> client::Result<T> {
    let world = World::open(source, proof.base, proof.client, proof.running)?;
    if !proof.matches(world.anchor) {
        return Err(Error::Stale.into());
    }
    let value = read(&world)?;
    if world.anchor != World::anchor(source, proof.base, proof.client, proof.running)? {
        return Err(Error::Stale.into());
    }
    Ok(value)
}

fn read_target<T>(
    world: &World<'_, Local>,
    fields: &Fields,
    target: Target,
    properties: impl Fn(&Row<'_, '_>) -> client::Result<T>,
) -> client::Result<T> {
    let source = world.m;
    let entity = world.entity(target.instance)?;
    let row = Row {
        source,
        world,
        entity,
        fields,
    };
    row.column(&fields.character)?.ok_or(Error::Unavailable)?;
    let guid = row.column(&fields.uuid)?.ok_or(Error::Unavailable)?;
    let uuid = canonical(source.at(guid, 0, 16)?.try_into().unwrap());
    if uuid == [0; 16] {
        return Err(Error::Unavailable.into());
    }
    unchanged(target.uuid, uuid)?;
    properties(&row)
}

fn compare<T: PartialEq>(first: Result<T, Error>, second: Result<T, Error>) -> Result<T, Error> {
    match (first, second) {
        (Err(Error::Stale), _) | (_, Err(Error::Stale)) => Err(Error::Stale),
        (Err(e), _) | (_, Err(e)) => Err(e),
        (Ok(a), Ok(b)) => (a == b).then_some(a).ok_or(Error::Changed),
    }
}

// Resolve once on the Story owner. Later reads must validate the retained
// server handles, even if a new entity has acquired the same UUID.
fn server_handles<const N: usize>(
    world: u64,
    ids: [[u8; 16]; N],
    prior: Option<[u64; N]>,
) -> Result<[u64; N], Error> {
    let (_, handles, _, _) = observe(Some(world), |s, p, _| {
        let w = World::server(s, p.base, p.server())?;
        let kind = Field::new(p.party.uuid, 2082, 16).resolve(&w)?;
        let ids = ids.map(canonical);
        let handles = if let Some(handles) = prior {
            handles
        } else {
            let mut result = [0; N];
            for (out, found) in result.iter_mut().zip(w.find(kind, &ids)?) {
                *out = found.ok_or(Error::Stale)?.handle;
            }
            result
        };
        for (h, id) in handles.into_iter().zip(ids) {
            let entity = w.entity(h)?;
            let at = w.column(&entity, kind)?.ok_or(Error::Stale)?;
            if s.at(at, 0, 16)? != id {
                return Err(Error::Stale.into());
            }
        }
        unchanged(w.anchor, World::server(s, p.base, p.server())?.anchor)?;
        Ok(handles)
    })?;
    Ok(handles)
}

fn character<T: PartialEq>(
    target: Target,
    properties: impl Fn(&Row<'_, '_>) -> client::Result<T>,
) -> Result<(T, u64, u64), Error> {
    let (_, values, revision, age) = observe(Some(target.world), |source, proof, _| {
        let copy = || {
            in_world(source, proof, |w| {
                read_target(w, &Fields::new(proof.party), target, &properties)
            })
            .map_err(failure)
        };
        Ok(compare(copy(), copy())?)
    })?;
    Ok((values, revision, age))
}

pub(crate) fn health(target: Target) -> Result<Health, Error> {
    let ([current, maximum], revision, age_micros) = character(target, |row| row.health())?;
    Ok(Health {
        current,
        maximum,
        revision,
        age_micros,
    })
}

pub(crate) fn position(target: Target) -> Result<Position, Error> {
    let ([x, y, z], revision, age_micros) = character(target, |row| row.position())?;
    Ok(Position {
        x,
        y,
        z,
        revision,
        age_micros,
    })
}

pub(crate) fn snapshot(target: Target) -> Result<Snapshot, Error> {
    let (([current, maximum], [x, y, z]), revision, age_micros) =
        character(target, |row| Ok((row.health()?, row.position()?)))?;
    Ok(Snapshot {
        current,
        maximum,
        x,
        y,
        z,
        revision,
        age_micros,
    })
}

fn placed(character: bool, item: bool, owner: bool, member: bool, off_stage: bool) -> Option<u8> {
    if member || off_stage {
        return None;
    }
    match (character, item, owner) {
        (true, false, _) => Some(inapi::CHARACTER),
        (false, true, true) => Some(inapi::CONTAINER),
        _ => None,
    }
}

pub(crate) fn nearby(sphere: Sphere) -> Result<Nearby, Error> {
    nearby_in(sphere, None)
}

fn nearby_in(sphere: Sphere, expected: Option<u64>) -> Result<Nearby, Error> {
    if !sphere.valid() {
        return Err(Error::Invalid);
    }
    let (world, rows, revision, age_micros) = observe(expected, |source, proof, generation| {
        in_world(source, proof, |w| {
            let l = proof.party;
            let fields = Fields::new(l);
            let character = fields.character.resolve(w)?;
            let item = Field::new(l.item, 902, 1).resolve(w)?;
            let owner = Field::new(l.inventory_owner, 877, 24).resolve(w)?;
            let member = Field::new(l.inventory_member, 873, 16).resolve(w)?;
            let off_stage = Field::new(l.off_stage, 607, 1).resolve(w)?;
            let transform = fields.transform.resolve(w)?;
            let guid = fields.uuid.resolve(w)?;
            let mut rows = Vec::new();
            SPATIAL.with_borrow_mut(|cache| {
                w.visit_inline(
                    cache,
                    generation,
                    &[character, owner],
                    transform,
                    |has| {
                        if !has(transform) {
                            return None;
                        }
                        placed(
                            has(character),
                            has(item),
                            has(owner),
                            has(member),
                            has(off_stage),
                        )
                    },
                    |value| Ok(sphere.contains(coordinates(&value[16..28])?)),
                    |kind, entity, value| {
                        if rows.len() >= inapi::MAX_ROWS {
                            return Err(Error::Capacity.into());
                        }
                        let [x, y, z] = coordinates(&value[16..28])?;
                        let uuid = match w.column(entity, guid)? {
                            Some(at) => canonical(source.at(at, 0, 16)?.try_into().unwrap()),
                            None => [0; 16],
                        };
                        rows.push(Found {
                            kind,
                            instance: entity.handle,
                            uuid,
                            x,
                            y,
                            z,
                        });
                        Ok(())
                    },
                )
            })?;
            rows.sort_unstable_by_key(|row| row.instance);
            if rows
                .windows(2)
                .any(|pair| pair[0].instance == pair[1].instance)
            {
                return Err(Error::Stale.into());
            }
            Ok(rows)
        })
    })?;
    Ok(Nearby {
        world,
        rows,
        revision,
        age_micros,
    })
}

pub(crate) fn snapshots(targets: &[Target]) -> Result<Vec<Result<Snapshot, Error>>, Error> {
    if targets.len() > inapi::MAX_ROWS {
        return Err(Error::Capacity);
    }
    let (_, rows, revision, age_micros) = observe(None, |source, proof, generation| {
        let copy = || {
            in_world(source, proof, |w| {
                let fields = Fields::new(proof.party);
                Ok(targets
                    .iter()
                    .map(|&target| {
                        unchanged(generation, target.world)?;
                        read_target(w, &fields, target, |row| {
                            Ok((row.health()?, row.position()?))
                        })
                        .map_err(failure)
                    })
                    .collect::<Vec<_>>())
            })
        };
        Ok((copy()?, copy()?))
    })?;
    Ok(rows
        .0
        .into_iter()
        .zip(rows.1)
        .map(|(a, b)| {
            let ([current, maximum], [x, y, z]) = compare(a, b)?;
            Ok(Snapshot {
                current,
                maximum,
                x,
                y,
                z,
                revision,
                age_micros,
            })
        })
        .collect())
}

type QueryHandler = fn(&str, &[u8]) -> Option<Vec<u8>>;

pub(super) struct Query {
    pub input: usize,
    pub output: usize,
    pub invoke: QueryHandler,
}

impl Query {
    // Read-only operations on one saved identity. Console scripts share
    // this exact dispatch with native clients, without admitting actions.
    pub(super) fn character(key: u32) -> Option<Self> {
        let (output, invoke): (_, QueryHandler) = match key {
            sdk::INAPI_CHARACTER_HEALTH => (Health::SIZE, |_, b| {
                Some(inapi::encode(health(Target::decode(b)?)))
            }),
            sdk::INAPI_CHARACTER_POSITION => (Position::SIZE, |_, b| {
                Some(inapi::encode(position(Target::decode(b)?)))
            }),
            sdk::INAPI_CHARACTER_SNAPSHOT => (Snapshot::SIZE, |_, b| {
                Some(inapi::encode(snapshot(Target::decode(b)?)))
            }),
            _ => return None,
        };
        Some(Self {
            input: Target::SIZE,
            output: output + 1,
            invoke,
        })
    }

    pub(super) fn for_request(key: u32, len: usize) -> Option<Self> {
        if key == sdk::INAPI_VIEW {
            return Some(Self {
                input: 4,
                output: 1 + inapi::PlayerView::SIZE,
                invoke: |owner, b| {
                    let player = u32::from_le_bytes(b.try_into().ok()?);
                    Some(inapi::encode(reaction::presented(player, owner.is_empty())))
                },
            });
        }
        if key == sdk::INAPI_INSPECT {
            return Some(Self {
                input: inapi::InspectRequest::SIZE,
                output: inapi::INSPECTION_SIZE,
                invoke: |_, b| {
                    let request = inapi::InspectRequest::decode(b)?;
                    Some(inapi::encode_inspection(if request.valid() {
                        inspect(request.target(), request.after())
                    } else {
                        Err(Error::Invalid)
                    }))
                },
            });
        }
        if key == sdk::INAPI_SUMMARY {
            return Some(Self {
                input: 0,
                output: inapi::SUMMARY_SIZE,
                invoke: |_, _| Some(inapi::encode_summary(summary())),
            });
        }
        if key == sdk::INAPI_CHARACTER_SNAPSHOTS {
            return Some(Self {
                input: len,
                output: inapi::snapshots_size(len)?,
                invoke: |_, b| {
                    Some(inapi::encode_snapshots(snapshots(&inapi::decode_targets(
                        b,
                    )?)))
                },
            });
        }
        if key == sdk::INAPI_COMBAT_REACTIONS {
            return Some(Self {
                input: 0,
                output: inapi::REACTIONS_SIZE,
                invoke: |owner, _| {
                    Some(inapi::encode_reactions(reaction::offers(owner.is_empty())))
                },
            });
        }
        if key == sdk::INAPI_WORLD_NEARBY {
            return Some(Self {
                input: Sphere::SIZE,
                output: inapi::NEARBY_SIZE,
                invoke: |_, b| Some(inapi::encode_nearby(nearby(Sphere::decode(b)?))),
            });
        }
        let (input, output, invoke): (_, _, QueryHandler) = match key {
            sdk::INAPI_ARM => (12 + inapi::ReactionCursor::SIZE, 1, events::arm),
            sdk::INAPI_DIALOGUE_READ => (0, inapi::DIALOGUE_MAX_BYTES - 1, |owner, _| {
                Some(inapi::encode_dialogue(dialogue_api::SOURCE.read(owner)))
            }),
            sdk::INAPI_DIALOGUE_WATCH => (0, inapi::DialogueWatch::SIZE, |owner, _| {
                Some(inapi::encode(
                    dialogue_api::SOURCE
                        .watch(owner)
                        .map(|id| inapi::DialogueWatch { id }),
                ))
            }),
            sdk::INAPI_DIALOGUE_NEXT => (
                inapi::DialogueWatch::SIZE,
                inapi::DIALOGUE_MAX_BYTES - 1,
                |owner, b| {
                    let key = inapi::DialogueWatch::decode(b)?;
                    Some(inapi::encode_dialogue(
                        dialogue_api::SOURCE.next(owner, key.id),
                    ))
                },
            ),
            sdk::INAPI_DIALOGUE_STOP => (
                inapi::DialogueWatch::SIZE,
                inapi::DialogueWatch::SIZE,
                |owner, b| {
                    let key = inapi::DialogueWatch::decode(b)?;
                    Some(inapi::encode(
                        dialogue_api::SOURCE.stop(owner, key.id).map(|_| key),
                    ))
                },
            ),
            sdk::INAPI_DIALOGUE_SUBMIT => (
                inapi::DialogueAction::SIZE,
                inapi::DialogueTicket::SIZE,
                |owner, b| {
                    let action = inapi::DialogueAction::decode(b)?;
                    Some(inapi::encode(
                        dialogue_api::SOURCE
                            .submit(owner, action)
                            .map(|id| inapi::DialogueTicket { id }),
                    ))
                },
            ),
            sdk::INAPI_DIALOGUE_STATUS => (inapi::DialogueTicket::SIZE, 2, |owner, b| {
                let ticket = inapi::DialogueTicket::decode(b)?;
                Some(inapi::encode_dialogue_status(
                    dialogue_api::SOURCE.status(owner, ticket.id),
                ))
            }),
            sdk::INAPI_CREATION_READ => (0, inapi::CREATION_MAX_BYTES - 1, |owner, _| {
                Some(inapi::encode_creation(creation_api::SOURCE.read(owner)))
            }),
            sdk::INAPI_CREATION_WATCH => (0, inapi::CreationWatch::SIZE, |owner, _| {
                Some(inapi::encode(
                    creation_api::SOURCE
                        .watch(owner)
                        .map(|id| inapi::CreationWatch { id }),
                ))
            }),
            sdk::INAPI_CREATION_NEXT => (
                inapi::CreationWatch::SIZE,
                inapi::CREATION_MAX_BYTES - 1,
                |owner, b| {
                    let key = inapi::CreationWatch::decode(b)?;
                    Some(inapi::encode_creation(
                        creation_api::SOURCE.next(owner, key.id),
                    ))
                },
            ),
            sdk::INAPI_CREATION_STOP => (
                inapi::CreationWatch::SIZE,
                inapi::CreationWatch::SIZE,
                |owner, b| {
                    let key = inapi::CreationWatch::decode(b)?;
                    Some(inapi::encode(
                        creation_api::SOURCE.stop(owner, key.id).map(|_| key),
                    ))
                },
            ),
            sdk::INAPI_CREATION_SUBMIT => (
                inapi::CreationAction::SIZE,
                inapi::CreationTicket::SIZE,
                |owner, b| {
                    let action = inapi::CreationAction::decode(b)?;
                    Some(inapi::encode(
                        creation_api::SOURCE
                            .submit(owner, action)
                            .map(|id| inapi::CreationTicket { id }),
                    ))
                },
            ),
            sdk::INAPI_CREATION_STATUS => (inapi::CreationTicket::SIZE, 2, |owner, b| {
                let ticket = inapi::CreationTicket::decode(b)?;
                Some(inapi::encode_creation_status(
                    creation_api::SOURCE.status(owner, ticket.id),
                ))
            }),
            sdk::INAPI_PAD_READ => (1, inapi::PadState::SIZE, |owner, b| {
                Some(inapi::encode(ui::pad::read(owner, *b.first()?)))
            }),
            sdk::INAPI_PAD_WATCH => (1, inapi::PadWatch::SIZE, |owner, b| {
                Some(inapi::encode(ui::pad::watch(owner, *b.first()?)))
            }),
            sdk::INAPI_PAD_NEXT => (inapi::PadWatch::SIZE, inapi::PadState::SIZE, |owner, b| {
                Some(inapi::encode(ui::pad::next(
                    owner,
                    inapi::PadWatch::decode(b)?,
                )))
            }),
            sdk::INAPI_PAD_STOP => (inapi::PadWatch::SIZE, inapi::PadWatch::SIZE, |owner, b| {
                Some(inapi::encode(ui::pad::stop(
                    owner,
                    inapi::PadWatch::decode(b)?,
                )))
            }),
            sdk::INAPI_PAD_SUBMIT => (
                inapi::PadRequest::SIZE,
                inapi::PadTicket::SIZE,
                |owner, b| {
                    Some(inapi::encode(ui::pad::submit(
                        owner,
                        inapi::PadRequest::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_PAD_STATUS => (inapi::PadTicket::SIZE, 2, |owner, b| {
                Some(ui::pad::status(owner, inapi::PadTicket::decode(b)?))
            }),
            sdk::INAPI_PAD_CANCEL => (
                inapi::PadTicket::SIZE,
                inapi::PadTicket::SIZE,
                |owner, b| {
                    Some(inapi::encode(ui::pad::cancel(
                        owner,
                        inapi::PadTicket::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_MOUSE_READ => (0, inapi::MouseState::SIZE, |owner, _| {
                Some(inapi::encode(
                    ui::mouse::SOURCE
                        .read(owner)
                        .and_then(|v| v.ok_or(Error::Unavailable)),
                ))
            }),
            sdk::INAPI_MOUSE_WATCH => (0, 8, |owner, _| {
                Some(inapi::encode(
                    ui::mouse::SOURCE
                        .watch(owner)
                        .map(|id| inapi::MouseWatch { id }),
                ))
            }),
            sdk::INAPI_MOUSE_NEXT => (8, inapi::MouseState::SIZE, |owner, b| {
                let watch = inapi::MouseWatch::decode(b)?;
                Some(inapi::encode(
                    ui::mouse::SOURCE
                        .next(owner, watch.id)
                        .and_then(|v| v.ok_or(Error::Unavailable)),
                ))
            }),
            sdk::INAPI_MOUSE_STOP => (8, 8, |owner, b| {
                let watch = inapi::MouseWatch::decode(b)?;
                Some(inapi::encode(
                    ui::mouse::SOURCE.stop(owner, watch.id).map(|_| watch),
                ))
            }),
            sdk::INAPI_MOUSE_SUBMIT => (inapi::MouseRequest::SIZE, 8, |owner, b| {
                Some(inapi::encode(ui::mouse::submit(
                    owner,
                    inapi::MouseRequest::decode(b)?,
                )))
            }),
            sdk::INAPI_MOUSE_STATUS => (8, 2, |owner, b| {
                Some(ui::mouse::status(owner, inapi::MouseTicket::decode(b)?.id))
            }),
            sdk::INAPI_MOUSE_CANCEL => (8, 8, |owner, b| {
                let ticket = inapi::MouseTicket::decode(b)?;
                Some(inapi::encode(
                    ui::mouse::cancel(owner, ticket.id).map(|_| ticket),
                ))
            }),
            sdk::INAPI_KEYBOARD_READ => (0, inapi::KeyboardState::SIZE, |owner, _| {
                Some(inapi::encode(
                    ui::keyboard::SOURCE
                        .read(owner)
                        .and_then(|v| v.ok_or(Error::Unavailable)),
                ))
            }),
            sdk::INAPI_KEYBOARD_WATCH => (0, 8, |owner, _| {
                Some(inapi::encode(
                    ui::keyboard::SOURCE
                        .watch(owner)
                        .map(|id| inapi::KeyboardWatch { id }),
                ))
            }),
            sdk::INAPI_KEYBOARD_NEXT => (8, inapi::KeyboardState::SIZE, |owner, b| {
                let watch = inapi::KeyboardWatch::decode(b)?;
                Some(inapi::encode(
                    ui::keyboard::SOURCE
                        .next(owner, watch.id)
                        .and_then(|v| v.ok_or(Error::Unavailable)),
                ))
            }),
            sdk::INAPI_KEYBOARD_STOP => (8, 8, |owner, b| {
                let watch = inapi::KeyboardWatch::decode(b)?;
                Some(inapi::encode(
                    ui::keyboard::SOURCE.stop(owner, watch.id).map(|_| watch),
                ))
            }),
            sdk::INAPI_KEYBOARD_SUBMIT => (inapi::KeyboardRequest::SIZE, 8, |owner, b| {
                Some(inapi::encode(ui::keyboard::submit(
                    owner,
                    inapi::KeyboardRequest::decode(b)?,
                )))
            }),
            sdk::INAPI_KEYBOARD_STATUS => (8, 2, |owner, b| {
                Some(ui::keyboard::status(owner, inapi::KeyTicket::decode(b)?.id))
            }),
            sdk::INAPI_KEYBOARD_CANCEL => (8, 8, |owner, b| {
                let ticket = inapi::KeyTicket::decode(b)?;
                Some(inapi::encode(
                    ui::keyboard::cancel(owner, ticket.id).map(|_| ticket),
                ))
            }),
            sdk::INAPI_SPLIT_READ => (0, inapi::SplitScreen::SIZE, |owner, _| {
                Some(inapi::encode_split(split_api::SOURCE.read(owner)))
            }),
            sdk::INAPI_SPLIT_WATCH => (0, inapi::SplitWatch::SIZE, |owner, _| {
                Some(inapi::encode(
                    split_api::SOURCE
                        .watch(owner)
                        .map(|id| inapi::SplitWatch { id }),
                ))
            }),
            sdk::INAPI_SPLIT_NEXT => (
                inapi::SplitWatch::SIZE,
                inapi::SplitScreen::SIZE,
                |owner, b| {
                    let key = inapi::SplitWatch::decode(b)?;
                    Some(inapi::encode_split(split_api::SOURCE.next(owner, key.id)))
                },
            ),
            sdk::INAPI_SPLIT_STOP => (
                inapi::SplitWatch::SIZE,
                inapi::SplitWatch::SIZE,
                |owner, b| {
                    let key = inapi::SplitWatch::decode(b)?;
                    Some(inapi::encode(
                        split_api::SOURCE.stop(owner, key.id).map(|_| key),
                    ))
                },
            ),
            sdk::INAPI_SPLIT_SUBMIT => (
                inapi::SplitAction::SIZE,
                inapi::SplitTicket::SIZE,
                |owner, b| {
                    let action = inapi::SplitAction::decode(b)?;
                    Some(inapi::encode(
                        split_api::SOURCE
                            .submit(owner, action)
                            .map(|id| inapi::SplitTicket { id }),
                    ))
                },
            ),
            sdk::INAPI_SPLIT_STATUS => (inapi::SplitTicket::SIZE, 2, |owner, b| {
                let ticket = inapi::SplitTicket::decode(b)?;
                Some(inapi::encode_creation_status(
                    split_api::SOURCE.status(owner, ticket.id),
                ))
            }),
            sdk::INAPI_FOCUS_READ => (inapi::UiKey::SIZE, inapi::FocusRow::SIZE, |owner, b| {
                Some(inapi::encode_focus(ui::focus::read(
                    owner,
                    inapi::UiKey::decode(b)?,
                )))
            }),
            sdk::INAPI_FOCUS_WATCH => {
                (inapi::UiKey::SIZE, inapi::UiFocusWatch::SIZE, |owner, b| {
                    Some(inapi::encode(
                        ui::focus::watch(owner, inapi::UiKey::decode(b)?)
                            .map(|id| inapi::UiFocusWatch { id }),
                    ))
                })
            }
            sdk::INAPI_FOCUS_NEXT => (
                inapi::UiFocusWatch::SIZE,
                inapi::FocusRow::SIZE,
                |owner, b| {
                    let watch = inapi::UiFocusWatch::decode(b)?;
                    Some(inapi::encode_focus(
                        ui::focus::SOURCE
                            .next(owner, watch.id)
                            .and_then(|r| r.ok_or(Error::Stale)),
                    ))
                },
            ),
            sdk::INAPI_FOCUS_STOP => (
                inapi::UiFocusWatch::SIZE,
                inapi::UiFocusWatch::SIZE,
                |owner, b| {
                    let watch = inapi::UiFocusWatch::decode(b)?;
                    Some(inapi::encode(ui::focus::SOURCE.access(owner, |book| {
                        book.stop(owner, watch.id)?;
                        book.policy.frame.take_if(|p| p.owner.as_ref() == owner);
                        Ok(watch)
                    })))
                },
            ),
            sdk::INAPI_KEYBOARD_TEXT => (inapi::KeyboardText::SIZE, 8, |owner, b| {
                let request = inapi::KeyboardText::decode(b)?;
                let (row, text) = request.parse()?;
                Some(inapi::encode(
                    ui::focus::SOURCE
                        .submit(owner, (row, ui::focus::Action::Text(text.into())))
                        .map(|id| inapi::UiInputTicket { id }),
                ))
            }),
            sdk::INAPI_INPUT_SUBMIT => (
                inapi::UiInputRequest::SIZE,
                inapi::UiInputTicket::SIZE,
                |owner, b| {
                    let (row, inapi::UiInput::Escape) =
                        inapi::UiInputRequest::decode(b)?.input()?;
                    let action = (row, ui::focus::Action::Escape);
                    Some(inapi::encode(
                        ui::focus::SOURCE
                            .submit(owner, action)
                            .map(|id| inapi::UiInputTicket { id }),
                    ))
                },
            ),
            sdk::INAPI_INPUT_STATUS => (inapi::UiInputTicket::SIZE, 2, |owner, b| {
                let ticket = inapi::UiInputTicket::decode(b)?;
                Some(inapi::encode_trade_status(
                    ui::focus::SOURCE.status(owner, ticket.id),
                ))
            }),
            sdk::INAPI_INPUT_CANCEL => (
                inapi::UiInputTicket::SIZE,
                inapi::UiInputTicket::SIZE,
                |owner, b| {
                    let ticket = inapi::UiInputTicket::decode(b)?;
                    Some(inapi::encode(
                        ui::focus::SOURCE.cancel(owner, ticket.id).map(|_| ticket),
                    ))
                },
            ),
            sdk::INAPI_FRAME_REQUEST => (
                inapi::UiFrameRequest::SIZE,
                inapi::UiFrameTicket::SIZE,
                |owner, b| {
                    let (focus, region) = inapi::UiFrameRequest::decode(b)?.frame()?;
                    Some(inapi::encode(frame::request(owner, focus, region)))
                },
            ),
            sdk::INAPI_FRAME_READ => (
                inapi::UiFrameTicket::SIZE,
                inapi::UI_FRAME_MAX_BYTES - 1,
                |owner, b| {
                    Some(inapi::encode_frame(frame::read(
                        owner,
                        inapi::UiFrameTicket::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_FRAME_CANCEL => (
                inapi::UiFrameTicket::SIZE,
                inapi::UiFrameTicket::SIZE,
                |owner, b| {
                    Some(inapi::encode(frame::cancel(
                        owner,
                        inapi::UiFrameTicket::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_PROPERTY_READ => {
                (inapi::UiKey::SIZE, inapi::PropertyRow::SIZE, |owner, b| {
                    Some(inapi::encode_property(ui::property::read(
                        owner,
                        inapi::UiKey::decode(b)?,
                    )))
                })
            }
            sdk::INAPI_PROPERTY_WATCH => (
                inapi::UiKey::SIZE,
                inapi::UiPropertyWatch::SIZE,
                |owner, b| {
                    Some(inapi::encode(
                        ui::property::watch(owner, inapi::UiKey::decode(b)?)
                            .map(|id| inapi::UiPropertyWatch { id }),
                    ))
                },
            ),
            sdk::INAPI_PROPERTY_NEXT => (
                inapi::UiPropertyWatch::SIZE,
                inapi::PropertyRow::SIZE,
                |owner, b| {
                    let watch = inapi::UiPropertyWatch::decode(b)?;
                    Some(inapi::encode_property(
                        ui::property::SOURCE
                            .next(owner, watch.id)
                            .and_then(|r| r.ok_or(Error::Stale)),
                    ))
                },
            ),
            sdk::INAPI_PROPERTY_STOP => (
                inapi::UiPropertyWatch::SIZE,
                inapi::UiPropertyWatch::SIZE,
                |owner, b| {
                    let watch = inapi::UiPropertyWatch::decode(b)?;
                    Some(inapi::encode(
                        ui::property::SOURCE.stop(owner, watch.id).map(|_| watch),
                    ))
                },
            ),
            sdk::INAPI_PROPERTY_EDIT => (
                inapi::PropertyEdit::SIZE,
                inapi::UiPropertyTicket::SIZE,
                |owner, b| {
                    let action = inapi::PropertyEdit::decode(b)?.edit()?;
                    Some(inapi::encode(
                        ui::property::SOURCE
                            .submit(owner, action)
                            .map(|id| inapi::UiPropertyTicket { id }),
                    ))
                },
            ),
            sdk::INAPI_PROPERTY_STATUS => (inapi::UiPropertyTicket::SIZE, 2, |owner, b| {
                let ticket = inapi::UiPropertyTicket::decode(b)?;
                Some(inapi::encode_trade_status(
                    ui::property::SOURCE.status(owner, ticket.id),
                ))
            }),
            sdk::INAPI_CHECK_READ => (0, inapi::CheckRow::SIZE, |owner, _| {
                Some(inapi::encode_check(check_api::SOURCE.read(owner)))
            }),
            sdk::INAPI_CHECK_WATCH => (0, inapi::UiCheckWatch::SIZE, |owner, _| {
                Some(inapi::encode(
                    check_api::SOURCE
                        .watch(owner)
                        .map(|id| inapi::UiCheckWatch { id }),
                ))
            }),
            sdk::INAPI_CHECK_NEXT => (
                inapi::UiCheckWatch::SIZE,
                inapi::CheckRow::SIZE,
                |owner, b| {
                    let watch = inapi::UiCheckWatch::decode(b)?;
                    Some(inapi::encode_check(check_api::SOURCE.next(owner, watch.id)))
                },
            ),
            sdk::INAPI_CHECK_STOP => (
                inapi::UiCheckWatch::SIZE,
                inapi::UiCheckWatch::SIZE,
                |owner, b| {
                    let watch = inapi::UiCheckWatch::decode(b)?;
                    Some(inapi::encode(
                        check_api::SOURCE.stop(owner, watch.id).map(|_| watch),
                    ))
                },
            ),
            sdk::INAPI_CHECK_TOGGLE => (
                inapi::CheckRow::SIZE,
                inapi::UiCheckTicket::SIZE,
                |owner, b| {
                    let row = inapi::CheckRow::decode(b)?.control()?;
                    Some(inapi::encode(
                        check_api::SOURCE
                            .submit(owner, row)
                            .map(|id| inapi::UiCheckTicket { id }),
                    ))
                },
            ),
            sdk::INAPI_CHECK_STATUS => (inapi::UiCheckTicket::SIZE, 2, |owner, b| {
                let ticket = inapi::UiCheckTicket::decode(b)?;
                Some(inapi::encode_trade_status(
                    check_api::SOURCE.status(owner, ticket.id),
                ))
            }),
            sdk::INAPI_TRADE_READ => (0, inapi::TRADE_MAX_BYTES - 1, |owner, _| {
                Some(inapi::encode_trade(trade_api::SOURCE.read(owner)))
            }),
            sdk::INAPI_TRADE_WATCH => (0, inapi::TradeWatch::SIZE, |owner, _| {
                Some(inapi::encode(
                    trade_api::SOURCE
                        .watch(owner)
                        .map(|id| inapi::TradeWatch { id }),
                ))
            }),
            sdk::INAPI_TRADE_NEXT => (
                inapi::TradeWatch::SIZE,
                inapi::TRADE_MAX_BYTES - 1,
                |owner, b| {
                    let key = inapi::TradeWatch::decode(b)?;
                    Some(inapi::encode_trade(trade_api::SOURCE.next(owner, key.id)))
                },
            ),
            sdk::INAPI_TRADE_STOP => (
                inapi::TradeWatch::SIZE,
                inapi::TradeWatch::SIZE,
                |owner, b| {
                    let key = inapi::TradeWatch::decode(b)?;
                    Some(inapi::encode(
                        trade_api::SOURCE.stop(owner, key.id).map(|_| key),
                    ))
                },
            ),
            sdk::INAPI_TRADE_SUBMIT => (
                inapi::TradeAction::SIZE,
                inapi::TradeTicket::SIZE,
                |owner, b| {
                    let action = inapi::TradeAction::decode(b)?;
                    Some(inapi::encode(
                        trade_api::SOURCE
                            .submit(owner, action)
                            .map(|id| inapi::TradeTicket { id }),
                    ))
                },
            ),
            sdk::INAPI_TRADE_STATUS => (inapi::TradeTicket::SIZE, 2, |owner, b| {
                let ticket = inapi::TradeTicket::decode(b)?;
                Some(inapi::encode_trade_status(
                    trade_api::SOURCE.status(owner, ticket.id),
                ))
            }),
            sdk::INAPI_PARTY_BEGIN => (
                inapi::PartyKey::SIZE,
                inapi::ReactionSubscription::SIZE,
                |o, b| {
                    Some(inapi::encode(events::travel::begin_party(
                        o,
                        inapi::PartyKey::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_PARTY_NEXT => (
                inapi::ReactionCursor::SIZE,
                inapi::PARTY_UPDATE_SIZE - 1,
                |o, b| {
                    Some(inapi::encode_party_update(events::travel::next_party(
                        o,
                        inapi::ReactionCursor::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_PARTY_COMMAND => (
                inapi::PartyCommand::SIZE,
                inapi::PartyCommand::SIZE,
                |o, b| {
                    let cmd = inapi::PartyCommand::decode(b)?;
                    Some(inapi::encode(
                        events::travel::PARTY
                            .command(o, cmd.cursor, cmd.operation, cmd.request)
                            .map(|_| cmd),
                    ))
                },
            ),
            sdk::INAPI_PARTY_UNSUBSCRIBE => (
                inapi::ReactionSubscription::SIZE,
                inapi::ReactionSubscription::SIZE,
                |o, b| {
                    Some(inapi::encode(
                        events::travel::PARTY.close(o, inapi::ReactionSubscription::decode(b)?),
                    ))
                },
            ),
            sdk::INAPI_ZONE_BEGIN => (
                inapi::ZoneKey::SIZE,
                inapi::ReactionSubscription::SIZE,
                |o, b| {
                    Some(inapi::encode(events::travel::begin_zone(
                        o,
                        inapi::ZoneKey::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_ZONE_NEXT => (
                inapi::ReactionCursor::SIZE,
                inapi::ZONE_UPDATE_SIZE - 1,
                |o, b| {
                    Some(inapi::encode_zone_update(events::travel::next_zone(
                        o,
                        inapi::ReactionCursor::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_ZONE_COMMAND => (
                inapi::ZoneCommand::SIZE,
                inapi::ZoneCommand::SIZE,
                |o, b| {
                    let cmd = inapi::ZoneCommand::decode(b)?;
                    Some(inapi::encode(
                        events::travel::ZONE
                            .command(o, cmd.cursor, cmd.operation, cmd.request)
                            .map(|_| cmd),
                    ))
                },
            ),
            sdk::INAPI_ZONE_UNSUBSCRIBE => (
                inapi::ReactionSubscription::SIZE,
                inapi::ReactionSubscription::SIZE,
                |o, b| {
                    Some(inapi::encode(
                        events::travel::ZONE.close(o, inapi::ReactionSubscription::decode(b)?),
                    ))
                },
            ),
            sdk::INAPI_COWER_BEGIN => (
                Target::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::cower::begin(
                        owner,
                        Target::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_COWER_NEXT => (
                inapi::ReactionCursor::SIZE,
                inapi::COWER_UPDATE_SIZE - 1,
                |owner, b| {
                    Some(inapi::encode_cower_update(events::cower::next(
                        owner,
                        inapi::ReactionCursor::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_COWER_COMMAND => (
                inapi::CowerCommand::SIZE,
                inapi::CowerCommand::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::cower::command(
                        owner,
                        inapi::CowerCommand::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_COWER_UNSUBSCRIBE => (
                inapi::ReactionSubscription::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::cower::close(
                        owner,
                        inapi::ReactionSubscription::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_STATUS_REQUEST => (
                Target::SIZE + inapi::StatusRequest::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    let (target, op) = b.split_at_checked(Target::SIZE)?;
                    Some(inapi::encode(events::status_request::begin(
                        owner,
                        Target::decode(target)?,
                        inapi::StatusRequest::decode(op)?,
                    )))
                },
            ),
            sdk::INAPI_STATUS_REPLY => (
                inapi::ReactionSubscription::SIZE,
                inapi::STATUS_REPLY_SIZE - 1,
                |owner, b| {
                    let ticket = inapi::ReactionSubscription::decode(b)?;
                    Some(inapi::encode_status_reply(
                        ticket,
                        events::status_request::try_reply(owner, ticket)?,
                    ))
                },
            ),
            sdk::INAPI_STATUS_CANCEL => (
                inapi::ReactionSubscription::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::status_request::cancel(
                        owner,
                        inapi::ReactionSubscription::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_STATUS_CHANGE_BEGIN => (
                Target::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::status_change::begin(
                        owner,
                        Target::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_STATUS_CHANGE_NEXT => (
                inapi::ReactionCursor::SIZE,
                inapi::STATUS_CHANGE_UPDATE_SIZE - 1,
                |owner, b| {
                    Some(inapi::encode_status_change_update(
                        events::status_change::next(owner, inapi::ReactionCursor::decode(b)?),
                    ))
                },
            ),
            sdk::INAPI_STATUS_CHANGE_UNSUBSCRIBE => (
                inapi::ReactionSubscription::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::status_change::close(
                        owner,
                        inapi::ReactionSubscription::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_STORY_FLAG_BEGIN => (
                inapi::StoryFlag::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::flag::begin(
                        owner,
                        inapi::StoryFlag::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_STORY_FLAG_NEXT => (
                inapi::ReactionCursor::SIZE,
                inapi::STORY_FLAG_UPDATE_SIZE - 1,
                |owner, b| {
                    Some(inapi::encode_story_flag_update(events::flag::next(
                        owner,
                        inapi::ReactionCursor::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_STORY_FLAG_COMMAND => (
                inapi::StoryFlagCommand::SIZE,
                inapi::StoryFlagCommand::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::flag::command(
                        owner,
                        inapi::StoryFlagCommand::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_STORY_FLAG_UNSUBSCRIBE => (
                inapi::ReactionSubscription::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::flag::close(
                        owner,
                        inapi::ReactionSubscription::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_ATTACK_BEGIN => (
                inapi::WeaponAttack::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::attack::begin(
                        owner,
                        inapi::WeaponAttack::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_ATTACK_NEXT => (
                inapi::ReactionCursor::SIZE,
                inapi::ATTACK_UPDATE_SIZE - 1,
                |owner, b| {
                    Some(inapi::encode_attack_update(events::attack::next(
                        owner,
                        inapi::ReactionCursor::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_ATTACK_COMMAND => (
                inapi::AttackCommand::SIZE,
                inapi::AttackCommand::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::attack::command(
                        owner,
                        inapi::AttackCommand::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_ATTACK_UNSUBSCRIBE => (
                inapi::ReactionSubscription::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(events::attack::close(
                        owner,
                        inapi::ReactionSubscription::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_SPATIAL_SUBSCRIBE => (
                Target::SIZE + 4,
                inapi::SPATIAL_UPDATE_SIZE - 1,
                |owner, b| {
                    let (target, radius) = b.split_at_checked(Target::SIZE)?;
                    Some(inapi::encode_spatial_update(
                        spatial_subscribe(
                            owner,
                            Target::decode(target)?,
                            f32::from_le_bytes(radius.try_into().ok()?),
                        )
                        .map(Some),
                    ))
                },
            ),
            sdk::INAPI_SPATIAL_NEXT => (
                inapi::SpatialCursor::SIZE,
                inapi::SPATIAL_UPDATE_SIZE - 1,
                |owner, b| {
                    Some(inapi::encode_spatial_update(spatial_next(
                        owner,
                        inapi::SpatialCursor::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_SPATIAL_UNSUBSCRIBE => (
                inapi::SpatialSubscription::SIZE,
                inapi::SpatialSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(spatial_unsubscribe(
                        owner,
                        inapi::SpatialSubscription::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_DISARM => (12 + inapi::ReactionCursor::SIZE, 1, events::disarm),
            sdk::INAPI_HEALTH_SUBSCRIBE => {
                (Target::SIZE, inapi::HEALTH_UPDATE_SIZE - 1, |owner, b| {
                    Some(inapi::encode_health_update(
                        health_subscribe(owner, Target::decode(b)?).map(Some),
                    ))
                })
            }
            sdk::INAPI_HEALTH_NEXT => (
                inapi::HealthCursor::SIZE,
                inapi::HEALTH_UPDATE_SIZE - 1,
                |owner, b| {
                    Some(inapi::encode_health_update(health_next(
                        owner,
                        inapi::HealthCursor::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_HEALTH_UNSUBSCRIBE => (
                inapi::HealthSubscription::SIZE,
                inapi::HealthSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(health_unsubscribe(
                        owner,
                        inapi::HealthSubscription::decode(b)?,
                    )))
                },
            ),
            sdk::INAPI_COMBAT_BEGIN => (0, inapi::ReactionSubscription::SIZE, |owner, _| {
                Some(inapi::encode(reaction::begin(owner, false)))
            }),
            sdk::INAPI_COMBAT_INITIAL => (
                inapi::ReactionSubscription::SIZE,
                inapi::REACTION_UPDATE_SIZE - 1,
                |owner, b| {
                    Some(inapi::encode_reaction_update(reaction::initial(
                        owner,
                        inapi::ReactionSubscription::decode(b)?,
                        false,
                    )))
                },
            ),
            sdk::INAPI_COMBAT_SUBSCRIBE => (0, inapi::REACTION_UPDATE_SIZE - 1, |owner, _| {
                Some(inapi::encode_reaction_update(
                    reaction::subscribe(owner, false).map(Some),
                ))
            }),
            sdk::INAPI_COMBAT_NEXT => (
                inapi::ReactionCursor::SIZE,
                inapi::REACTION_UPDATE_SIZE - 1,
                |owner, b| {
                    Some(inapi::encode_reaction_update(reaction::next(
                        owner,
                        inapi::ReactionCursor::decode(b)?,
                        false,
                    )))
                },
            ),
            sdk::INAPI_COMBAT_UNSUBSCRIBE => (
                inapi::ReactionSubscription::SIZE,
                inapi::ReactionSubscription::SIZE,
                |owner, b| {
                    Some(inapi::encode(reaction::unsubscribe(
                        owner,
                        inapi::ReactionSubscription::decode(b)?,
                        false,
                    )))
                },
            ),
            sdk::INAPI_UI_KEY => (0, inapi::ActivationKey::SIZE, |owner, _| {
                Some(inapi::encode(activation::reserve(owner)))
            }),
            sdk::INAPI_UI_ACTIVATE => (
                inapi::ActivationRequest::SIZE + inapi::ActivationKey::SIZE,
                inapi::ActivationTicket::SIZE,
                |owner, b| {
                    let (request, key) = inapi::ActivationRequest::decode_with(b)?;
                    Some(inapi::encode(activation::submit(request, key, owner)))
                },
            ),
            sdk::INAPI_UI_STATUS => (
                inapi::ActivationTicket::SIZE,
                inapi::ActivationStatus::SIZE,
                |owner, b| {
                    Some(inapi::encode(activation::read(
                        inapi::ActivationTicket::decode(b)?,
                        false,
                        owner,
                    )))
                },
            ),
            sdk::INAPI_UI_CANCEL => (
                inapi::ActivationTicket::SIZE,
                inapi::ActivationStatus::SIZE,
                |owner, b| {
                    Some(inapi::encode(activation::read(
                        inapi::ActivationTicket::decode(b)?,
                        true,
                        owner,
                    )))
                },
            ),
            sdk::INAPI_COMBAT_KEY => (0, inapi::ReactionKey::SIZE, |owner, _| {
                Some(inapi::encode(reaction::reserve(owner)))
            }),
            sdk::INAPI_COMBAT_ANSWER => (
                inapi::ReactionRequest::SIZE + inapi::ReactionKey::SIZE,
                inapi::ReactionTicket::SIZE,
                |owner, b| {
                    let (request, key) = inapi::ReactionRequest::decode_with(b)?;
                    Some(inapi::encode(reaction::submit(request, key, owner)))
                },
            ),
            sdk::INAPI_COMBAT_STATUS => (
                inapi::ReactionTicket::SIZE,
                inapi::ReactionStatus::SIZE,
                |owner, b| {
                    Some(inapi::encode(reaction::status(
                        inapi::ReactionTicket::decode(b)?,
                        owner,
                    )))
                },
            ),
            sdk::INAPI_COMBAT_CANCEL => (
                inapi::ReactionTicket::SIZE,
                inapi::ReactionStatus::SIZE,
                |owner, b| {
                    Some(inapi::encode(reaction::cancel(
                        inapi::ReactionTicket::decode(b)?,
                        owner,
                    )))
                },
            ),
            sdk::INAPI_OPEN_KEY => (0, inapi::OpenKey::SIZE, |owner, _| {
                Some(inapi::encode(opening::reserve(owner)))
            }),
            sdk::INAPI_CHARACTER_OPEN_WITH => (
                inapi::OpenRequest::SIZE + inapi::OpenKey::SIZE,
                inapi::OpenTicket::SIZE,
                |owner, b| {
                    let (request, key) = inapi::OpenRequest::decode_with(b)?;
                    Some(inapi::encode(opening::submit(request, owner, Some(key))))
                },
            ),
            sdk::INAPI_CHARACTER_OPEN => (
                inapi::OpenRequest::SIZE,
                inapi::OpenTicket::SIZE,
                |owner, b| {
                    let request = inapi::OpenRequest::decode(b)?;
                    Some(inapi::encode(if owner.is_empty() {
                        open(request)
                    } else {
                        opening::reserve(owner)
                            .and_then(|key| opening::submit(request, owner, Some(key)))
                    }))
                },
            ),
            sdk::INAPI_OPEN_STATUS => (
                inapi::OpenTicket::SIZE,
                inapi::OpenStatus::SIZE,
                |owner, b| {
                    Some(inapi::encode(opening::read(
                        inapi::OpenTicket::decode(b)?,
                        false,
                        owner,
                    )))
                },
            ),
            sdk::INAPI_OPEN_CANCEL => (
                inapi::OpenTicket::SIZE,
                inapi::OpenStatus::SIZE,
                |owner, b| {
                    Some(inapi::encode(opening::read(
                        inapi::OpenTicket::decode(b)?,
                        true,
                        owner,
                    )))
                },
            ),
            sdk::INAPI_PARTY_CONTROLLED => (0, Controlled::SIZE, |_, _| {
                Some(inapi::encode(controlled()))
            }),
            _ => return Self::character(key),
        };
        Some(Self {
            input,
            output: output + 1,
            invoke,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counted_requests_reject_bad_extents_before_reading_and_mismatched_counts_before_dispatch() {
        for n in [
            0,
            3,
            5,
            4 + (inapi::MAX_ROWS + 1) * Target::SIZE,
            usize::MAX,
        ] {
            assert!(Query::for_request(sdk::INAPI_CHARACTER_SNAPSHOTS, n).is_none());
        }
        let q = Query::for_request(sdk::INAPI_CHARACTER_SNAPSHOTS, 4).unwrap();
        assert!((q.invoke)("test", &1u32.to_le_bytes()).is_none());
        assert_eq!(
            (q.invoke)("test", &0u32.to_le_bytes()).unwrap(),
            [Error::Unavailable as u8]
        );
        let q = Query::for_request(sdk::INAPI_WORLD_NEARBY, Sphere::SIZE).unwrap();
        assert!((q.invoke)("test", &[0; 15]).is_none());
        // Non-finite floats are malformed records. A finite negative radius
        // passes the binary codec but is invalid for this operation.
        assert!((q.invoke)("test", &[0xff; 16]).is_none());
        let mut input = [0; Sphere::SIZE];
        input[12..].copy_from_slice(&(-1.0f32).to_le_bytes());
        assert_eq!((q.invoke)("test", &input).unwrap(), [Error::Invalid as u8]);
    }

    #[test]
    fn inventory_members_offstage_entities_and_ordinary_items_are_excluded() {
        assert_eq!(
            placed(false, true, true, false, false),
            Some(inapi::CONTAINER)
        );
        assert_eq!(
            placed(true, false, true, false, false),
            Some(inapi::CHARACTER)
        );
        assert_eq!(placed(false, true, false, false, false), None);
        assert_eq!(placed(false, true, true, true, false), None);
        assert_eq!(placed(false, true, true, false, true), None);
        assert_eq!(placed(true, false, true, false, true), None);
    }

    #[test]
    fn movement_and_identity_loss_have_distinct_results() {
        let a = Ok([0., 1., 2.]);
        let b = Ok([0., 1., 3.]);
        assert_eq!(compare(a, b), Err(Error::Changed));
        assert_eq!(compare(a, Err(Error::Stale)), Err(Error::Stale));
        assert_eq!(compare(Err(Error::Unavailable), b), Err(Error::Unavailable));
        assert_eq!(compare(a, a), a);
    }

    #[test]
    fn saved_queries_require_exact_binary_targets_and_a_live_session() {
        let mut bytes = [0; Target::SIZE];
        Target {
            world: 1,
            instance: 108086395351860760,
            uuid: [0xff; 16],
        }
        .encode(&mut bytes)
        .unwrap();
        for (key, size) in [
            (sdk::INAPI_CHARACTER_HEALTH, Health::SIZE),
            (sdk::INAPI_CHARACTER_POSITION, Position::SIZE),
            (sdk::INAPI_CHARACTER_SNAPSHOT, Snapshot::SIZE),
        ] {
            let query = Query::for_request(key, bytes.len()).unwrap();
            assert_eq!(query.input, bytes.len());
            assert_eq!(query.output, 1 + size);
            assert!((query.invoke)("test", &bytes[..31]).is_none());
            assert!((query.invoke)("test", &[0; 33]).is_none());
            let reply = (query.invoke)("test", &bytes).unwrap();
            assert_eq!(reply.len(), query.output);
            assert_eq!(reply[0], Error::Unavailable as u8);
            assert!(reply[1..].iter().all(|b| *b == 0));
        }
    }

    #[test]
    fn missing_components_are_distinct_from_zero_and_temporary_hp() {
        struct Data([u8; 40]);
        impl Source for Data {
            fn read(&self, at: u64, len: usize) -> client::Result<Vec<u8>> {
                let i = (at - 0x10000) as usize;
                Ok(self.0[i..i + len].to_vec())
            }
        }
        let at = Some(0x10000);
        let mut data = Data([0; 40]);
        data.0[4..8].copy_from_slice(&1000_i32.to_le_bytes());
        data.0[8..12].copy_from_slice(&7_i32.to_le_bytes());
        assert_eq!(hit_points(&data, at).unwrap(), [0, 1000]);
        data.0[8..12].copy_from_slice(&99_i32.to_le_bytes());
        assert_eq!(hit_points(&data, at).unwrap(), [0, 1000]);
        assert_eq!(translation(&data, at).unwrap(), [0.; 3]);
        data.0[20..24].copy_from_slice(&(-1.25_f32).to_le_bytes());
        assert_eq!(translation(&data, at).unwrap(), [0., -1.25, 0.]);
        data.0[24..28].copy_from_slice(&f32::NAN.to_le_bytes());
        for err in [
            hit_points(&data, None).unwrap_err(),
            translation(&data, None).unwrap_err(),
            translation(&data, at).unwrap_err(),
        ] {
            assert_eq!(err.downcast_ref::<Error>(), Some(&Error::Unavailable));
        }
    }

    #[test]
    fn no_partial_snapshot_or_stale_identity() {
        assert_eq!(unchanged([1; 16], [2; 16]), Err(Error::Stale));
        assert_eq!(unchanged(Some(1), None), Err(Error::Stale));
        assert_eq!(unchanged(1, 2), Err(Error::Stale));
        let point = [0., 2., 0.];
        assert_eq!(
            unchanged(([1, 10], point), ([0, 10], point)),
            Err(Error::Stale)
        );
        assert_eq!(
            unchanged(([1, 10], point), ([1, 10], [0.; 3])),
            Err(Error::Stale)
        );
    }

    #[test]
    fn requires_assigned_member_and_matching_local_selection() {
        let raw = 0x04030201_0605_0807_0a09_0c0b0e0d100fu128.to_be_bytes();
        let actor = identity(1, 42, 42, raw).unwrap();
        assert_eq!(
            actor.uuid,
            0x01020304_0506_0708_090a_0b0c0d0e0f10u128.to_be_bytes()
        );
        assert_eq!(identity(1, 42, 43, raw), Err(Error::Stale));
        for user in [0, 0xffff0000, u32::MAX] {
            assert_eq!(identity(user, 42, 42, raw), Err(Error::Unavailable));
        }
        assert_eq!(identity(1, 42, 42, [0; 16]), Err(Error::Unavailable));
    }
}
