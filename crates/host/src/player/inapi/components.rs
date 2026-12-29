//! Steam 27290467 persistent ECS slots. The enclosing world observation
//! selects the image. Validate each dependency only when its reader needs it.
use super::{DX11, Error, Kind, Local, Source, VULKAN, World, canonical, client};

pub(super) fn kind(w: &World<'_, Local>, dx: bool, id: usize) -> client::Result<Kind> {
    let (size, vulkan, dx11) = match id {
        474 => (64, 0x630780c, 0x607e05c),   // ActionResources
        498 => (16, 0x63077d0, 0x607e020),   // BoostsContainer
        612 => (32, 0x6307d70, 0x607e5c0),   // Passive
        613 => (16, 0x6307d6c, 0x607e5bc),   // PassiveContainer
        665 => (48, 0x62f0efc, 0x606774c),   // TurnBased
        666 => (80, 0x6307e08, 0x607e658),   // TurnOrder
        685 => (1, 0x6307de4, 0x607e634),    // WeaponSet
        772 => (1, 0x6310138, 0x6086988),    // combat::IsCombatPaused
        775 => (40, 0x62effc0, 0x6066810),   // combat::Participant
        776 => (152, 0x6307960, 0x607e1b0),  // combat::State
        855 => (296, 0x6307b94, 0x607e3e4),  // interrupt::ActionState
        856 => (1, 0x6307b8c, 0x607e3dc),    // interrupt::ConditionallyDisabled
        857 => (16, 0x6307bac, 0x607e3fc),   // interrupt::Container
        858 => (32, 0x6307bb0, 0x607e400),   // interrupt::Data
        860 => (64, 0x6307ba8, 0x607e3f8),   // interrupt::Preferences
        1079 => (64, 0x6307c3c, 0x607e48c),  // spell::AttackSpellOverride
        1080 => (24, 0x6307c58, 0x607e4a8),  // spell::Book
        1082 => (144, 0x6307c54, 0x607e4a4), // spell::BookPrepares
        1084 => (16, 0x6307c5c, 0x607e4ac),  // spell::Container
        1454 => (32, 0x635c2c0, 0x60d2b10),  // esv::interrupt::DataSingleton
        2082 => (16, VULKAN.uuid, DX11.uuid),
        _ => return Err(Error::Unavailable.into()),
    };
    let k = w.kind(if dx { dx11 } else { vulkan })?;
    if (k.id, k.size, k.stride) != (id, size, size) {
        return Err(Error::Unavailable.into());
    }
    Ok(k)
}

/// A single integral action resource at level zero. A missing entry
/// cannot be interpreted as an exhausted pool.
pub(super) fn points(
    w: &World<'_, Local>,
    dx: bool,
    actor: &client::Entity,
    resource: [u8; 16],
) -> client::Result<u32> {
    let k = kind(w, dx, 474)?;
    let at = w.column(actor, k)?.ok_or(Error::Stale)?;
    let row = w.m.at(at, 0, k.size)?;
    let key = canonical(resource);
    let values = client::Map::new(&row, 512)?
        .one(w.m, 16, 16, |b| b == key)?
        .ok_or(Error::Unavailable)?;
    let (p, n) = client::array(&w.m.at(values, 0, 16)?, 0, 1)?;
    if n != 1 {
        return Err(Error::Stale.into());
    }
    let b = w.m.at(p, 0, 40)?;
    let amount = f64::from_le_bytes(b[24..32].try_into()?);
    let max = f64::from_le_bytes(b[32..40].try_into()?);
    if b[..16] != key
        || b[16..20] != [0; 4]
        || !max.is_finite()
        || amount > max
        || f64::from(amount as u32) != amount
    {
        return Err(Error::Stale.into());
    }
    Ok(amount as u32)
}
