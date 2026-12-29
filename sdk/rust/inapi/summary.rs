use super::*;
use crate::INAPI_SUMMARY;
use std::fmt;
mod inspect;
mod page;
pub use inspect::*;
mod sections;
pub use page::*;
pub use sections::*;

/// Inclusive radius around the observed position, in metres.
pub const SUMMARY_RADIUS: f32 = 15.0;
/// Maximum number of nearby rows, across both kinds.
pub const SUMMARY_LIMIT: usize = 8;

/// One local observation. Each failed section retains its reason. A failed
/// selection also prevents reading its properties and a missing position
/// prevents the search. Format with `Display` for a short account.
#[derive(Debug, PartialEq)]
pub struct Summary {
    /// Generation of the active world in this session.
    pub world: u64,
    /// The local player's controlled character, independent of party order.
    pub hero: Result<Controlled, Error>,
    pub health: Result<Health, Error>,
    pub position: Result<Position, Error>,
    pub nearby: Result<SummaryNearby, Error>,
    /// Latest publications for this character. An absent owner contributes no row.
    pub sections: Vec<SummarySection>,
    /// Incomplete discovery, independent of the rows already read.
    pub sections_error: Option<Error>,
}

/// A bounded sample of the same published entities as [`Nearby`], excluding
/// the controlled character. Distance says nothing about access or visibility.
#[derive(Debug, PartialEq)]
pub struct SummaryNearby {
    pub revision: u64,
    pub age_micros: u64,
    /// Matches before truncation, including those without a stable UUID.
    pub total: u32,
    /// At most [`SUMMARY_LIMIT`] nearest matches. When necessary the last
    /// slot is reserved for the nearest container with a stable UUID.
    pub rows: Vec<Found>,
}

impl SummaryNearby {
    /// Whether the search found additional matches outside the returned list.
    pub fn truncated(&self) -> bool {
        self.rows.len() < self.total as usize
    }
}

impl Summary {
    /// Container targets in the returned rows with a stable UUID. An empty
    /// list does not rule out containers outside the search or without a UUID.
    pub fn containers(&self) -> Result<Vec<Target>, Error> {
        Ok(self
            .nearby
            .as_ref()
            .map_err(|e| *e)?
            .rows
            .iter()
            .filter(|row| row.kind == CONTAINER && row.uuid != [0; 16])
            .map(|row| row.target(self.world))
            .collect())
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_base(f)?;
        for row in &self.sections {
            write!(f, " | {row}")?;
        }
        if let Some(error) = self.sections_error {
            write!(f, " | Sections {error}")?;
        }
        Ok(())
    }
}

impl Summary {
    fn write_base(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "World {}", self.world)?;
        match self.hero {
            Ok(hero) => write!(f, " | Player {} controls {}", hero.player, hero.uuid())?,
            Err(error) => return write!(f, " | Controlled character {error}"),
        }
        match self.health {
            Ok(hp) => write!(f, " | HP {}/{}", hp.current, hp.maximum)?,
            Err(error) => write!(f, " | HP {error}")?,
        }
        match self.position {
            Ok(p) => write!(f, " | XYZ ({:.2}, {:.2}, {:.2}) m", p.x, p.y, p.z)?,
            Err(error) => return write!(f, " | Position {error}, nearby unavailable"),
        }
        write!(f, " | Within {SUMMARY_RADIUS} m ")?;
        match &self.nearby {
            Err(error) => write!(f, "{error}"),
            Ok(area) => {
                let containers = area.rows.iter().filter(|row| row.kind == CONTAINER).count();
                write!(
                    f,
                    "showing {} of {} (other characters {}, containers {containers})",
                    area.rows.len(),
                    area.total,
                    area.rows.len() - containers
                )
            }
        }
    }
}

query! {
    @emit SUMMARY, Game::summary(&self) -> Summary {
        let mut bytes = [0; SUMMARY_SIZE];
        decode_summary(request(self.0, INAPI_SUMMARY, &[], &mut bytes)?)
    }
    "inapi.summary", "query", &[], Found as "Summary",
    "Shows the hero, HP, position, nearby targets and four mod sections. Use inapi.inspect for more.",
    "let summary = game.summary()?;\nclient.log(&summary.to_string());\nlet fresh = game.snapshot(summary.hero?.target())?;",
    steam_platform!(),
    "One offline local player. Published client observations are non-atomic. Selection and properties require a running world.",
    "Summary contains world, hero, health, position, nearby and sections. Read each section independently. HP excludes temporary HP. XYZ is in metres with Y vertical. Nearby uses world.nearby within 15 m, excluding the hero. It reports the total and up to eight nearest matches, reserving a place for the nearest container with a UUID. Output fields describe one match. Distance implies no right to interact. Reuse targets only within this session. The hero and properties share a revision. Nearby has its own revision. Each age_micros measures elapsed microseconds since sampling or mod publication. Up to four mod sections include owner, operation, description, generation, fields, token, revision and value or error. Revision zero means no matching publication was read. Missing providers have no row. sections_error indicates incomplete discovery.",
    "NoWorld means no active world. Stale means a changed world, identity or provider. Internal means an inconsistent reply. Unavailable means missing or unverifiable data. Ambiguous means no unique selection. Changed means samples differed. Capacity means the search exceeded 512 matches or discovery exceeded four sections. Busy means a registry or publication was in use.",
    "inapi.summary",
    guest: Summary {
        decode_summary(&self.0.request(INAPI_SUMMARY, &[]).await?)
    },
    script: "let summary = game.summary().await?;\nemit(summary.to_string());"
}

crate::__gatekit_record! {
    #[doc(hidden)]
    NearbyCounts { revision: u64, age_micros: u64, total: u32 }
}

const PREFIX: usize = 1 + 8 + 1 + Controlled::SIZE + 1 + Health::SIZE + 1 + Position::SIZE + 1;
#[doc(hidden)]
pub const SUMMARY_SIZE: usize = BASE_SIZE + sections::MAX_BYTES;
const BASE_SIZE: usize = PREFIX + NearbyCounts::SIZE + SUMMARY_LIMIT * Found::SIZE;

#[doc(hidden)]
pub fn encode_summary(result: Result<Summary, Error>) -> Vec<u8> {
    let summary = match result {
        Ok(summary) => summary,
        Err(error) => return vec![error as u8],
    };
    let mut bytes = Vec::with_capacity(BASE_SIZE);
    bytes.push(0);
    bytes.extend_from_slice(&summary.world.to_le_bytes());
    append(&mut bytes, summary.hero);
    append(&mut bytes, summary.health);
    append(&mut bytes, summary.position);
    match summary.nearby {
        Err(error) => bytes.push(error as u8),
        Ok(area) => {
            if area.rows.len() > SUMMARY_LIMIT {
                return vec![Error::Internal as u8];
            }
            append(
                &mut bytes,
                Ok(NearbyCounts {
                    revision: area.revision,
                    age_micros: area.age_micros,
                    total: area.total,
                }),
            );
            for row in area.rows {
                let start = bytes.len();
                bytes.resize(start + Found::SIZE, 0);
                if row.encode(&mut bytes[start..]).is_none() {
                    return vec![Error::Internal as u8];
                }
            }
        }
    }
    sections::append_sections(&mut bytes, summary.sections, summary.sections_error);
    bytes
}

fn append<T: Record>(bytes: &mut Vec<u8>, value: Result<T, Error>) {
    let start = bytes.len();
    bytes.resize(start + 1 + T::LAYOUT.size, 0);
    encode_fixed(value, &mut bytes[start..]);
}

#[doc(hidden)]
pub fn decode_summary(bytes: &[u8]) -> Result<Summary, Error> {
    match bytes {
        [code] => Err(match Error::from_status(*code) {
            Some(error @ (Error::NoWorld | Error::Unavailable | Error::Stale | Error::Invalid)) => {
                error
            }
            _ => Error::Internal,
        }),
        [0, body @ ..] => parse(body).ok_or(Error::Internal),
        _ => Err(Error::Internal),
    }
}

fn section<T: Reply>(bytes: &mut &[u8]) -> Option<Result<T, Error>> {
    decode_fixed(bytes.split_off(..1 + T::LAYOUT.size)?)
}

fn parse(mut bytes: &[u8]) -> Option<Summary> {
    let world = u64::from_le_bytes(bytes.split_off(..8)?.try_into().ok()?);
    let hero = section::<Controlled>(&mut bytes)?;
    let health = section::<Health>(&mut bytes)?;
    let position = section::<Position>(&mut bytes)?;
    let nearby = match bytes.split_off_first()? {
        0 => {
            let header = bytes.split_off(..NearbyCounts::SIZE)?;
            let counts = NearbyCounts::decode(header)?;
            let count = (counts.total as usize).min(SUMMARY_LIMIT);
            let rows = bytes.split_off(..count * Found::SIZE)?;
            if counts.total as usize > MAX_ROWS || counts.revision == 0 {
                return None;
            }
            let center = hero.ok()?.instance;
            let sphere = Sphere::around(position.ok()?, SUMMARY_RADIUS).ok()?;
            let mut found = Vec::with_capacity(count);
            for bytes in rows.as_chunks::<{ Found::SIZE }>().0 {
                let row = Found::decode_in(bytes, sphere)?;
                if row.instance == center
                    || found
                        .iter()
                        .any(|seen: &Found| seen.instance == row.instance)
                {
                    return None;
                }
                found.push(row);
            }
            Ok(SummaryNearby {
                revision: counts.revision,
                age_micros: counts.age_micros,
                total: counts.total,
                rows: found,
            })
        }
        code => Err(Error::from_status(*code)?),
    };
    if world == 0 || position.is_err_and(|e| nearby != Err(e)) {
        return None;
    }
    match hero {
        Ok(h) => {
            let stamp = (h.revision, h.age_micros);
            if h.world != world
                || health.is_ok_and(|hp| (hp.revision, hp.age_micros) != stamp)
                || position.is_ok_and(|p| (p.revision, p.age_micros) != stamp)
                || health.is_err_and(|e| !matches!(e, Error::Changed | Error::Unavailable))
                || position.is_err_and(|e| !matches!(e, Error::Changed | Error::Unavailable))
                || nearby.as_ref().is_err_and(|e| {
                    !matches!(e, Error::Changed | Error::Unavailable | Error::Capacity)
                })
            {
                return None;
            }
        }
        Err(e @ (Error::Unavailable | Error::Ambiguous))
            if health == Err(e) && position == Err(e) => {}
        Err(_) => return None,
    }
    let (sections, sections_error) = sections::parse_sections(bytes, hero.is_ok())?;
    Some(Summary {
        sections,
        sections_error,
        world,
        hero,
        health,
        position,
        nearby,
    })
}

#[cfg(test)]
mod tests;
