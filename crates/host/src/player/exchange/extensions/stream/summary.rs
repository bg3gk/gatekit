//! Sample a bounded set of event tails. Never enter the provider or move
//! a reader's cursor. The normal registration owns both the schema and data.
use super::*;
use sdk::inapi::{
    INSPECT_SECTIONS, SUMMARY_SECTIONS, SectionCursor, SectionPage, SummaryKey, SummarySection,
    Target,
};
use std::hash::Hasher;

type Hero = ([u8; 16], u64);

pub(in crate::player::exchange::extensions) fn validate_section(schema: &Schema) -> Result<()> {
    if schema.is_summary()
        && !SummarySection::fits(schema, schema.encode().ok_or(Error::Invalid)?.len())
    {
        return Err(Error::Capacity);
    }
    Ok(())
}

pub(super) fn validate_key(world: u64, bytes: &[u8]) -> Result<()> {
    let key = SummaryKey::decode(bytes).ok_or(Error::Invalid)?;
    if key.summary_world != world {
        return Err(Error::Stale);
    }
    if key.uuid == [0; 16]
        || key.instance == 0
        || (key.status != 0 && key.status != Error::Unavailable as u8)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

struct Candidate {
    owner: Endpoint,
    slot: Arc<Registration>,
}

impl Candidate {
    fn sample(self, world: u64, hero: Option<Hero>) -> SummarySection {
        let mut row = SummarySection {
            schema: self.slot.schema.clone(),
            token: self.slot.token,
            revision: 0,
            age_micros: 0,
            value: Err(Error::Unavailable),
        };
        row.value = self.read(world, hero, &mut row);
        // Package reload, native removal or a guest fault can race the
        // inspection. A replacement must never inherit its predecessor's tail.
        match self.owner.lookup(&row.schema) {
            Ok(current) if Arc::ptr_eq(&self.slot, &current) => {}
            Err(Error::Busy) => row.value = Err(Error::Busy),
            _ => row.value = Err(Error::Stale),
        }
        row
    }

    fn read(&self, world: u64, hero: Option<Hero>, row: &mut SummarySection) -> Result<Vec<u8>> {
        // Inspector threads can observe but must never initialize, clear or
        // advance an event-thread journal, including on a world change.
        let log = self
            .slot
            .journal
            .as_ref()
            .ok_or(Error::Invalid)?
            .try_lock()
            .map_err(|_| Error::Busy)?;
        if log.world != world {
            return Err(Error::Unavailable);
        }
        let entry = log.entries.back().ok_or(Error::Unavailable)?;
        let published = log.published.ok_or(Error::Unavailable)?;
        let key = SummaryKey::decode(&entry.key).ok_or(Error::Invalid)?;
        if key.summary_world != world
            || (key.uuid, key.instance) != hero.ok_or(Error::Unavailable)?
        {
            return Err(Error::Stale);
        }
        row.revision = log.tail;
        row.age_micros = published.elapsed().as_micros() as u64;
        if key.status != 0 {
            return Err(Error::Unavailable);
        }
        Ok(entry.fact.to_vec())
    }
}

#[derive(Default)]
pub(in crate::player::exchange::extensions) struct Selection {
    candidates: Vec<Candidate>,
    error: Option<Error>,
}

impl Selection {
    pub(in crate::player::exchange::extensions) fn sample(
        self,
        world: u64,
        hero: Option<Hero>,
    ) -> (Vec<SummarySection>, Option<Error>) {
        let rows = self
            .candidates
            .into_iter()
            .map(|c| c.sample(world, hero))
            .collect();
        (rows, self.error)
    }
}

// Use the same order for previews and pages: packages in session order,
// then temporary scripts by owner, then each owner's sorted export map.
fn visit(
    session: &Session,
    world: u64,
    mut owner: impl FnMut(Endpoint) -> Result<()>,
) -> Result<()> {
    for &ctx in session.extension_endpoints() {
        if !ctx.contracts.exports.is_empty() {
            owner(Endpoint::Package(ctx))?;
        }
    }
    let mut scripts = session.scripts.endpoints(world)?;
    scripts.sort_unstable_by(|a, b| a.id().cmp(b.id()));
    for script in scripts {
        owner(script)?;
    }
    Ok(())
}

fn slots(
    state: &crate::player::exchange::State,
    generation: u64,
) -> impl Iterator<Item = &Arc<Registration>> {
    state
        .provided
        .values()
        .filter_map(Slot::extension)
        .filter(move |slot| generation != 0 && slot.current(generation) && slot.schema.is_summary())
}

pub(in crate::player) fn summary_sections(
    session: &Session,
    world: u64,
    hero: Option<Hero>,
) -> (Vec<SummarySection>, Option<Error>) {
    select(session, world).sample(world, hero)
}

pub(in crate::player::exchange::extensions) fn select(session: &Session, world: u64) -> Selection {
    let mut selection = Selection::default();
    let result = visit(session, world, |endpoint| {
        // In a preview a busy registry need not hide independent providers.
        let result = endpoint.inspect(|state, generation| {
            for slot in slots(state, generation) {
                if selection.candidates.len() == SUMMARY_SECTIONS {
                    return Err(Error::Capacity);
                }
                selection.candidates.push(Candidate {
                    owner: endpoint.clone(),
                    slot: slot.clone(),
                });
            }
            Ok(())
        });
        if result == Err(Error::Busy) {
            selection.error = Some(Error::Busy);
            Ok(())
        } else {
            result
        }
    });
    if let Err(error) = result {
        selection.error = Some(error);
    }
    selection
}

// Two bounded registry scans bracket the page. Never clone unrelated
// schemas, touch unrelated journals or retain a reader between calls.
pub(in crate::player::exchange::extensions) const VISITS: usize = 4096;

fn scan(
    session: &Session,
    target: Target,
    mut register: impl FnMut(u32, &Endpoint, &Arc<Registration>),
) -> Result<(u64, u32)> {
    static SEED: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    if target.world == 0 || session.extension_world() != target.world {
        return Err(Error::Stale);
    }
    let mut budget = VISITS
        .checked_sub(session.extension_endpoints().len())
        .ok_or(Error::Capacity)?;
    let mut hash = SEED.build_hasher();
    hash.write_u64(target.world);
    hash.write(&target.uuid);
    hash.write_u64(target.instance);
    let mut count = 0;
    visit(session, target.world, |endpoint| {
        if matches!(endpoint, Endpoint::Script(_)) {
            budget = budget.checked_sub(1).ok_or(Error::Capacity)?;
        }
        endpoint.inspect(|state, generation| {
            budget = budget
                .checked_sub(state.provided.len())
                .ok_or(Error::Capacity)?;
            for slot in slots(state, generation) {
                // A new token is allocated for every registration, including
                // compatible replacements. A value change keeps its token.
                hash.write_u64(slot.token);
                register(count, &endpoint, slot);
                count += 1;
            }
            Ok(())
        })
    })?;
    Ok((hash.finish().max(1), count))
}

pub(in crate::player) fn section_page(
    session: &Session,
    target: Target,
    after: Option<SectionCursor>,
) -> Result<SectionPage> {
    if after.is_some_and(|c| !c.valid()) {
        return Err(Error::Invalid);
    }
    let offset = after.map_or(0, |c| c.offset);
    let mut candidates = Vec::new();
    let (selection, count) = scan(session, target, |index, owner, slot| {
        if index >= offset && candidates.len() < INSPECT_SECTIONS {
            candidates.push(Candidate {
                owner: owner.clone(),
                slot: slot.clone(),
            });
        }
    })?;
    if after.is_some_and(|c| c.selection != selection) {
        return Err(Error::Changed);
    }
    if after.is_some() && offset >= count {
        return Err(Error::Invalid);
    }
    let offset = offset + candidates.len() as u32;
    let hero = Some((target.uuid, target.instance));
    let sections = candidates
        .into_iter()
        .map(|c| c.sample(target.world, hero))
        .collect();
    if scan(session, target, |_, _, _| {})? != (selection, count) {
        return Err(Error::Changed);
    }
    Ok(SectionPage {
        sections,
        next: (offset < count).then_some(SectionCursor { selection, offset }),
    })
}
