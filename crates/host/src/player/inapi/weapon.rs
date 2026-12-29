//! Resolve unmodified weapon actions on the server owner thread.
//! The book can hold both ranged and melee weapon spells at the same time.
use super::{Error, Local, Source, World, client, components::kind, stats, story::Name};

const SPELL_DATA: usize = 104;
const WEAPON_SPELL: u8 = 7;

#[derive(PartialEq)]
struct Book {
    active: u8,
    at: u64,
    header: Vec<u8>,
    rows: Vec<u8>,
}

fn snapshot(w: &World<'_, Local>, dx: bool, actor: u64) -> client::Result<Book> {
    let set = kind(w, dx, 685)?;
    let overrides = kind(w, dx, 1079)?;
    let book = kind(w, dx, 1080)?;
    let entity = w.entity(actor)?;
    let active = w.column(&entity, set)?.ok_or(Error::Unavailable)?;
    let active = w.m.at(active, 0, 1)?[0];
    if active > 1 {
        return Err(Error::Unavailable.into());
    }
    if let Some(at) = w.column(&entity, overrides)? {
        // AttackSpellOverride maps hand slots to replacement spells.
        // Without a verified slot mapping only an empty map is safe.
        client::array(&w.m.at(at, 0, overrides.size)?, 32, 0)?;
    }
    let at = w.column(&entity, book)?.ok_or(Error::Unavailable)?;
    let header = w.m.at(at, 0, book.size)?;
    let (base, count) = client::array(&header, 8, 128)?;
    if header[..8] != actor.to_le_bytes() || count == 0 || !base.is_multiple_of(8) {
        return Err(Error::Unavailable.into());
    }
    Ok(Book {
        active,
        at,
        header,
        rows: w.m.at(base, 0, count * SPELL_DATA)?,
    })
}

pub(super) fn melee(w: &World<'_, Local>, dx: bool, actor: u64) -> client::Result<[u8; 128]> {
    let book = snapshot(w, dx, actor)?;
    if book.active != 0 {
        return Err(Error::Unavailable.into());
    }
    let index = select(&book.rows, |index| {
        stats::melee_attack(w.m, w.base, dx, index)
    })?;
    let name = Name::new(&stats::text(w.m, w.base, dx, index)?).ok_or(Error::Unavailable)?;
    if book != snapshot(w, dx, actor)? {
        return Err(Error::Stale.into());
    }
    Ok(name.into_array())
}

fn select(rows: &[u8], matches: impl Fn(u32) -> client::Result<bool>) -> client::Result<u32> {
    let mut selected = None;
    let (rows, tail) = rows.as_chunks::<SPELL_DATA>();
    if !tail.is_empty() {
        return Err(Error::Unavailable.into());
    }
    for row in rows {
        // Validate the Charged byte and trailing CastRequirements array
        // across the book before trusting a candidate's prototype offset.
        if row[81] > 1 {
            return Err(Error::Unavailable.into());
        }
        client::array(row, 88, 4096)?;
        if row[8] != WEAPON_SPELL {
            continue;
        }
        // Only the ordinary grant is covered. Variants, progression grants
        // and preparations can select an action by different rules.
        if row[..4] != row[48..52] || row[16..48] != [0; 32] || row[82] != 0 {
            return Err(Error::Unavailable.into());
        }
        let index = u32::from_le_bytes(row[48..52].try_into()?);
        if matches(index)? && selected.replace(index).is_some() {
            return Err(Error::Ambiguous.into());
        }
    }
    Ok(selected.ok_or(Error::Unavailable)?)
}

// The ordinary main-hand spell must have the same unique grant in the
// spellbook, prepared list and container. Skip native alignment padding.
fn grant(rows: &[u8], stride: usize, index: u32) -> client::Result<&[u8]> {
    let mut matching = rows
        .chunks_exact(stride)
        .filter(|r| r[..4] == index.to_le_bytes());
    let row = matching.next().ok_or(Error::Unavailable)?;
    if matching.next().is_some() {
        return Err(Error::Ambiguous.into());
    }
    if row[8] != WEAPON_SPELL || row[16..48] != [0; 32] {
        return Err(Error::Unavailable.into());
    }
    Ok(row)
}

pub(super) fn main_hand(
    w: &World<'_, Local>,
    dx: bool,
    actor: &client::Entity,
) -> client::Result<(u32, bool)> {
    let book = snapshot(w, dx, actor.handle)?;
    let expected: &[u8] = if book.active == 0 {
        b"Target_MainHandAttack"
    } else {
        b"Projectile_MainHandAttack"
    };
    let index = select(&book.rows, |i| {
        Ok(stats::text(w.m, w.base, dx, i)? == expected)
    })?;
    let charged = grant(&book.rows, SPELL_DATA, index)?[81] == 1;
    for (id, stride) in [(1082, 48), (1084, 96)] {
        let at = w
            .column(actor, kind(w, dx, id)?)?
            .ok_or(Error::Unavailable)?;
        let (base, count) = client::array(&w.m.at(at, 0, 16)?, 0, 96)?;
        if count == 0 || !base.is_multiple_of(8) {
            return Err(Error::Unavailable.into());
        }
        grant(&w.m.at(base, 0, count * stride)?, stride, index)?;
    }
    if book != snapshot(w, dx, actor.handle)? {
        return Err(Error::Stale.into());
    }
    Ok((u32::from(book.active) + 1, charged))
}

#[test]
fn preparation_must_belong_to_the_same_unique_weapon_grant() {
    for stride in [48, 96, SPELL_DATA] {
        let mut row = vec![0; stride];
        row[..4].copy_from_slice(&42u32.to_le_bytes());
        row[8] = WEAPON_SPELL;
        row[7] = 3;
        assert!(grant(&row, stride, 42).is_ok());
        assert!(grant(&row, stride, 43).is_err());
        assert!(grant(&row.repeat(2), stride, 42).is_err());
        for i in [8, 16, 47] {
            let mut other = row.clone();
            other[i] ^= 1;
            assert!(grant(&other, stride, 42).is_err());
        }
    }
}

#[test]
fn only_a_unique_ordinary_melee_weapon_grant_identifies_the_action() {
    let grant = |source, id: u32| {
        let mut row = [0; SPELL_DATA];
        row[8] = source;
        row[..4].copy_from_slice(&id.to_le_bytes());
        row[48..52].copy_from_slice(&id.to_le_bytes());
        row
    };
    let melee = grant(WEAPON_SPELL, 42);
    let ranged = grant(WEAPON_SPELL, 18);
    let other = grant(9, 42);
    let matches = |id| Ok(id == 42);
    assert_eq!(
        select(&[other, ranged, melee].concat(), matches).unwrap(),
        42
    );
    assert!(select(&[other, ranged].concat(), matches).is_err());
    assert!(select(&[melee, melee].concat(), matches).is_err());
    assert!(select(&melee[..100], matches).is_err());
    assert!(
        select(&[melee, ranged].concat(), |id| {
            if id == 42 {
                Ok(true)
            } else {
                Err(Error::Unavailable.into())
            }
        })
        .is_err()
    );
    for (at, bad) in [(0, 27), (16, 1), (81, 2), (82, 1), (100, 1)] {
        let mut changed = melee;
        changed[at] = bad;
        assert!(select(&changed, matches).is_err());
    }
}
