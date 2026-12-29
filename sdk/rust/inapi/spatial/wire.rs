use super::*;
use std::collections::HashSet;

// Status, event, cursor, then at most three counted lists of character rows.
const PREFIX: usize = 2 + SpatialCursor::SIZE;
pub const SPATIAL_UPDATE_SIZE: usize = PREFIX + 3 + 2 * MAX_SPATIAL_ROWS * Found::SIZE;
const _: () = assert!(MAX_SPATIAL_ROWS <= u8::MAX as usize);

pub(super) fn valid(event: &SpatialEvent) -> bool {
    let mut instances = HashSet::new();
    let mut unique = |row: &Found| {
        row.kind == CHARACTER
            && row.instance != 0
            && [row.x, row.y, row.z].into_iter().all(f32::is_finite)
            && instances.insert(row.instance)
    };
    match event {
        SpatialEvent::Snapshot(rows) | SpatialEvent::Gap(Ok(rows)) => {
            rows.len() <= MAX_SPATIAL_ROWS && rows.iter().all(unique)
        }
        SpatialEvent::Changed {
            entered,
            left,
            removed,
        } => {
            entered.len() <= MAX_SPATIAL_ROWS
                && left.len() + removed.len() <= MAX_SPATIAL_ROWS
                && !(entered.is_empty() && left.is_empty() && removed.is_empty())
                && entered.iter().chain(left).chain(removed).all(&mut unique)
        }
        _ => true,
    }
}

pub fn encode_spatial_update(result: Result<Option<SpatialUpdate>, Error>) -> Vec<u8> {
    let update = match result {
        Err(error) => return vec![error as u8],
        Ok(None) => return vec![0, 0],
        Ok(Some(update)) => update,
    };
    if !update.cursor.valid() || !valid(&update.event) {
        return vec![Error::Unavailable as u8];
    }
    encode(&update).unwrap_or_else(|| vec![Error::Unavailable as u8])
}

fn encode(update: &SpatialUpdate) -> Option<Vec<u8>> {
    let mut bytes = vec![0; PREFIX];
    update.cursor.encode(&mut bytes[2..])?;
    bytes[1] = match &update.event {
        SpatialEvent::Snapshot(rows) => {
            append(&mut bytes, rows)?;
            1
        }
        SpatialEvent::Changed {
            entered,
            left,
            removed,
        } => {
            for rows in [entered, left, removed] {
                append(&mut bytes, rows)?;
            }
            2
        }
        SpatialEvent::CenterLost => 3,
        SpatialEvent::WorldEnded => 4,
        SpatialEvent::Gap(Ok(rows)) => {
            append(&mut bytes, rows)?;
            5
        }
        SpatialEvent::Gap(Err(e)) => {
            bytes.push(*e as u8);
            6
        }
    };
    Some(bytes)
}

fn append(bytes: &mut Vec<u8>, rows: &[Found]) -> Option<()> {
    bytes.push(rows.len() as u8);
    let start = bytes.len();
    bytes.resize(start + rows.len() * Found::SIZE, 0);
    for (row, dst) in rows
        .iter()
        .zip(bytes[start..].as_chunks_mut::<{ Found::SIZE }>().0)
    {
        row.encode(dst)?;
    }
    Some(())
}

fn take(bytes: &mut &[u8]) -> Option<Vec<Found>> {
    let (&count, body) = bytes.split_first()?;
    if count as usize > MAX_SPATIAL_ROWS {
        return None;
    }
    let (rows, tail) = body.split_at_checked(count as usize * Found::SIZE)?;
    *bytes = tail;
    rows.as_chunks::<{ Found::SIZE }>()
        .0
        .iter()
        .map(|row| Found::decode(row))
        .collect()
}

fn event(tag: u8, mut bytes: &[u8]) -> Option<SpatialEvent> {
    let value = match tag {
        1 => SpatialEvent::Snapshot(take(&mut bytes)?),
        2 => SpatialEvent::Changed {
            entered: take(&mut bytes)?,
            left: take(&mut bytes)?,
            removed: take(&mut bytes)?,
        },
        3 => SpatialEvent::CenterLost,
        4 => SpatialEvent::WorldEnded,
        5 => SpatialEvent::Gap(Ok(take(&mut bytes)?)),
        6 if bytes.len() == 1 => {
            return Some(SpatialEvent::Gap(Err(Error::from_status(bytes[0])?)));
        }
        _ => return None,
    };
    bytes.is_empty().then_some(value)
}

pub(super) fn decode_update(
    bytes: &[u8],
    previous: Option<SpatialCursor>,
) -> Result<Option<SpatialUpdate>, Error> {
    let payload = payload(bytes)?;
    if payload == [0] && previous.is_some() {
        return Ok(None);
    }
    let (&tag, rest) = payload.split_first().ok_or(Error::Unavailable)?;
    let (head, body) = rest
        .split_at_checked(SpatialCursor::SIZE)
        .ok_or(Error::Unavailable)?;
    let update = SpatialUpdate {
        cursor: SpatialCursor::decode(head).ok_or(Error::Unavailable)?,
        event: event(tag, body).ok_or(Error::Unavailable)?,
    };
    update
        .follows(previous)
        .then_some(Some(update))
        .ok_or(Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CURSOR: SpatialCursor = SpatialCursor {
        world: 17,
        session: u64::MAX,
        id: (1 << 53) + 1,
        position: (1 << 53) + 2,
    };

    fn row(instance: u64) -> Found {
        Found {
            instance,
            uuid: [0; 16],
            kind: CHARACTER,
            x: f32::MAX,
            y: -0.125,
            z: 9.0,
        }
    }

    #[test]
    fn membership_wire_distinguishes_idle_empty_lost_and_unknown() {
        let prior = SpatialCursor {
            position: CURSOR.position - 1,
            ..CURSOR
        };
        for event in [
            SpatialEvent::Snapshot(vec![row(u64::MAX)]),
            SpatialEvent::Snapshot(vec![]),
            SpatialEvent::Changed {
                entered: vec![row((1 << 53) + 1)],
                left: vec![row(1 << 53)],
                removed: vec![row(u64::MAX)],
            },
            SpatialEvent::Gap(Ok(vec![])),
            SpatialEvent::Gap(Ok(vec![row(1)])),
            SpatialEvent::Gap(Err(Error::Capacity)),
            SpatialEvent::CenterLost,
            SpatialEvent::WorldEnded,
        ] {
            let initial = matches!(event, SpatialEvent::Snapshot(_));
            let previous = (!initial).then_some(prior);
            let update = SpatialUpdate {
                cursor: CURSOR,
                event,
            };
            let mut bytes = encode_spatial_update(Ok(Some(update.clone())));
            assert_eq!(decode_update(&bytes, previous), Ok(Some(update.clone())));
            assert!(decode_update(&bytes, Some(CURSOR)).is_err());
            assert!(decode_update(&bytes, initial.then_some(prior)).is_err());
            assert!(decode_update(&bytes, Some(SpatialCursor { id: 77, ..prior })).is_err());
            let missed = SpatialCursor {
                position: 0,
                ..prior
            };
            assert_eq!(
                decode_update(&bytes, Some(missed)).is_ok(),
                update.event.ended() || matches!(update.event, SpatialEvent::Gap(_))
            );
            for i in 0..bytes.len() {
                assert!(decode_update(&bytes[..i], previous).is_err());
            }
            bytes.push(0);
            assert!(decode_update(&bytes, previous).is_err());
        }
        assert_eq!(decode_update(&[0, 0], Some(CURSOR)), Ok(None));
        assert_eq!(decode_update(&[0, 0], None), Err(Error::Unavailable));
        assert_eq!(
            decode_update(&[Error::Stale as u8], Some(CURSOR)),
            Err(Error::Stale)
        );
    }

    #[test]
    fn complete_replacement_fits_header_capacity_and_rejects_malformed_rows() {
        let mut update = SpatialUpdate {
            cursor: CURSOR,
            event: SpatialEvent::Changed {
                entered: (1..=128).map(row).collect(),
                left: (129..=192).map(row).collect(),
                removed: (193..=256).map(row).collect(),
            },
        };
        let prior = Some(SpatialCursor {
            position: CURSOR.position - 1,
            ..CURSOR
        });
        let bytes = encode_spatial_update(Ok(Some(update.clone())));
        assert_eq!(SPATIAL_UPDATE_SIZE, 9509);
        assert_eq!(bytes.len(), SPATIAL_UPDATE_SIZE);
        assert_eq!(decode_update(&bytes, prior), Ok(Some(update.clone())));
        let mut duplicate = bytes.clone();
        let last = duplicate.len() - Found::SIZE;
        duplicate[last..last + 8].copy_from_slice(&1u64.to_le_bytes());
        assert!(decode_update(&duplicate, prior).is_err());
        let mut too_many = bytes;
        too_many[PREFIX] = 129;
        assert!(decode_update(&too_many, prior).is_err());
        for rows in [
            vec![row(0)],
            vec![row(1), row(1)],
            vec![Found {
                kind: CONTAINER,
                ..row(1)
            }],
            vec![Found {
                y: f32::NAN,
                ..row(1)
            }],
            (1..=129).map(row).collect(),
        ] {
            update.event = SpatialEvent::Snapshot(rows);
            assert!(!update.follows(None));
            assert_eq!(
                encode_spatial_update(Ok(Some(update.clone()))),
                [Error::Unavailable as u8]
            );
        }
    }
}
