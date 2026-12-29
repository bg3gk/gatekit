//! Server PassiveContainer membership on Steam 27290467. The owning
//! server callback bounds the read. No handles or strings survive it.
use super::{Error, Local, Source, World, client, components::kind, stats};

/// Presence alone says nothing about toggle state or eligibility to react.
/// Missing components and incomplete reads cannot prove absence.
pub(super) fn has(w: &World<'_, Local>, dx: bool, actor: u64, name: &[u8]) -> client::Result<bool> {
    let container = kind(w, dx, 613)?;
    let passive = kind(w, dx, 612)?;
    let read = || -> client::Result<_> {
        let at = w
            .column(&w.entity(actor)?, container)?
            .ok_or(Error::Unavailable)?;
        let header = w.m.at(at, 0, container.size)?;
        let (p, n) = client::array(&header, 0, 96)?;
        let rows = if n == 0 {
            Vec::new()
        } else {
            if !p.is_multiple_of(8) {
                return Err(Error::Unavailable.into());
            }
            w.m.at(p, 0, n * 8)?
        };
        Ok((at, header, rows))
    };
    let snapshot = read()?;
    let present = contains(&snapshot.2, name, |handle| {
        let at = w
            .column(&w.entity(handle)?, passive)?
            .ok_or(Error::Unavailable)?;
        let id = u32::from_le_bytes(w.m.at(at, 4, 4)?.as_slice().try_into()?);
        stats::text(w.m, w.base, dx, id)
    })?;
    if snapshot != read()? {
        return Err(Error::Stale.into());
    }
    Ok(present)
}

fn contains(
    rows: &[u8],
    name: &[u8],
    resolve: impl Fn(u64) -> client::Result<Vec<u8>>,
) -> client::Result<bool> {
    let mut present = false;
    for &handle in rows.as_chunks::<8>().0 {
        let id = resolve(u64::from_le_bytes(handle))?;
        if id.is_empty() {
            return Err(Error::Unavailable.into());
        }
        present |= id == name;
    }
    Ok(present)
}

#[test]
fn membership_reads_only_whole_handles_from_unaligned_bytes() {
    #[repr(align(8))]
    struct Buffer([u8; 16]);
    let mut buffer = Buffer([0xff; 16]);
    let handle = 0x0102_0304_0506_0708_u64;
    buffer.0[1..9].copy_from_slice(&handle.to_le_bytes());
    let resolve = |h| {
        assert_eq!(h, handle);
        Ok(b"Passive".to_vec())
    };
    assert!(!contains(&buffer.0[1..8], b"Passive", resolve).unwrap());
    assert!(contains(&buffer.0[1..], b"Passive", resolve).unwrap());
}

#[test]
fn incomplete_membership_does_not_establish_presence_or_absence() {
    let rows = [1_u64.to_le_bytes(), 2_u64.to_le_bytes()].concat();
    let id = b"AttackOfOpportunity";
    assert!(contains(&rows, id, |_| Ok(id.to_vec())).unwrap());
    assert!(!contains(&rows, b"Attack", |_| Ok(id.to_vec())).unwrap());
    for name in [id.as_slice(), b"Sentinel_ZeroSpeed"] {
        let partial = contains(&rows, name, |h| match h {
            1 => Ok(id.to_vec()),
            _ => Err(Error::Stale.into()),
        });
        assert!(partial.is_err());
    }
}
