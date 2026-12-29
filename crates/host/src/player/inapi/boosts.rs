//! Server-side guard for quoting an unadjusted resource debit.
use super::{Error, Local, Source, World, client, components::kind};

const ENTRY: usize = 24;
const CONSUME_MULTIPLIER: u8 = 14;
const RESOURCE_BLOCK: u8 = 26;
const PREVENT_REDUCTION: u8 = 120;

/// Boost payloads and conditional activation are not verified for this
/// path. A nonempty group may affect the requested resource, so withhold
/// the quote even if that group might apply to a different resource.
pub(super) fn unmodified(w: &World<'_, Local>, dx: bool, actor: u64) -> client::Result<bool> {
    let container = kind(w, dx, 498)?;
    let read = || -> client::Result<_> {
        let at = w
            .column(&w.entity(actor)?, container)?
            .ok_or(Error::Unavailable)?;
        let header = w.m.at(at, 0, container.size)?;
        let (base, count) = client::array(&header, 0, 256)?;
        if count == 0 || !base.is_multiple_of(8) {
            return Err(Error::Unavailable.into());
        }
        Ok((at, header, w.m.at(base, 0, count * ENTRY)?))
    };
    let snapshot = read()?;
    let clear = groups_clear(&snapshot.2)?;
    if read()? != snapshot {
        return Err(Error::Stale.into());
    }
    Ok(clear)
}

fn groups_clear(bytes: &[u8]) -> client::Result<bool> {
    let (groups, tail) = bytes.as_chunks::<ENTRY>();
    if groups.is_empty() || !tail.is_empty() {
        return Err(Error::Unavailable.into());
    }
    for group in groups {
        let (handles, count) = client::array(group, 8, 4096)?;
        if count != 0 {
            if !handles.is_multiple_of(8) {
                return Err(Error::Unavailable.into());
            }
            if matches!(
                group[0],
                CONSUME_MULTIPLIER | RESOURCE_BLOCK | PREVENT_REDUCTION
            ) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[test]
fn resource_adjustments_and_incomplete_boost_lists_cannot_supply_a_price() {
    let mut normal = [0; ENTRY];
    normal[0] = 4; // ActionResource grants are reflected in the current balance.
    normal[8..16].copy_from_slice(&0x123400u64.to_le_bytes());
    normal[16] = 1;
    normal[20] = 1;
    assert!(groups_clear(&normal).unwrap());
    for ty in [14, 26, 120] {
        let mut altered = normal;
        altered[0] = ty;
        assert!(!groups_clear(&[normal, altered].concat()).unwrap());
        altered[20] = 0;
        assert!(groups_clear(&[normal, altered].concat()).unwrap());
    }
    assert!(groups_clear(&[]).is_err());
    assert!(groups_clear(&normal[..23]).is_err());
    normal[20] = 2;
    assert!(groups_clear(&normal).is_err());
}
