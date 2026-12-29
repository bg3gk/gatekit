//! The armed Opportunity Attack uses either a weapon attack or an explicit
//! spell. Only evaluate the observed player and source-passive predicates.
use super::super::{
    passive,
    stats::{self, Effect, Property},
    weapon,
};
use super::*;

fn applies(condition: &[u8], has: &mut impl FnMut(&[u8]) -> Option<bool>) -> Option<bool> {
    match condition {
        b"" | b"Player(context.Source)" => Some(true),
        b"not Player(context.Source)" => Some(false),
        _ => {
            let player_excluded = condition.strip_prefix(b"not Player(context.Source) and ");
            let expression = player_excluded.unwrap_or(condition);
            let negated = expression.strip_prefix(b"not ");
            let name = negated
                .unwrap_or(expression)
                .strip_prefix(b"HasPassive('")?
                .strip_suffix(b"',context.Source)")?;
            if name.is_empty() || !name.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_') {
                return None;
            }
            if player_excluded.is_some() {
                return Some(false);
            }
            Some(has(name)? != negated.is_some())
        }
    }
}

fn select(properties: &[Property], mut has: impl FnMut(&[u8]) -> Option<bool>) -> Option<&Effect> {
    let mut selected = None;
    for item in properties {
        if applies(&item.condition, &mut has)?
            && !matches!(item.effect, Effect::Tutorial)
            && selected.replace(&item.effect).is_some()
        {
            return None;
        }
    }
    selected
}

pub(super) fn action(
    w: &client::World<'_, Local>,
    dx: bool,
    actor: u64,
    properties: &[Property],
) -> Option<[u8; 128]> {
    // Player control is required by the server and cross-checked in the UI.
    let mut cached = None;
    let selected = select(properties, |name| {
        if let Some((key, value)) = &cached
            && name == key
        {
            return Some(*value);
        }
        let found = passive::has(w, dx, actor, name).ok()?;
        cached = Some((name.to_vec(), found));
        Some(found)
    })?;
    match selected {
        Effect::Attack => weapon::melee(w, dx, actor).ok(),
        Effect::Spell(index) => {
            if !stats::melee_attack(w.m, w.base, dx, *index).ok()? {
                return None;
            }
            let id = stats::text(w.m, w.base, dx, *index).ok()?;
            super::super::story::Name::new(&id).map(|n| n.into_array())
        }
        Effect::Tutorial => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_only_a_unique_applicable_branch() {
        let mut items = [
            Property {
                condition: b"not HasPassive('Example',context.Source)".to_vec(),
                effect: Effect::Attack,
            },
            Property {
                condition: b"HasPassive('Example',context.Source)".to_vec(),
                effect: Effect::Spell(7),
            },
        ];
        assert!(matches!(
            select(&items, |_| Some(false)),
            Some(Effect::Attack)
        ));
        assert!(matches!(
            select(&items, |_| Some(true)),
            Some(Effect::Spell(_))
        ));
        assert!(select(&items, |_| None).is_none());
        items[0].condition = b"Player(context.Source)".to_vec();
        assert!(select(&items, |_| Some(true)).is_none());
        items[1].condition =
            b"not Player(context.Source) and HasPassive('Example',context.Source)".to_vec();
        assert!(matches!(select(&items, |_| None), Some(Effect::Attack)));
        items[1].condition.extend_from_slice(b" or Other()");
        assert!(select(&items, |_| None).is_none());
    }
}
