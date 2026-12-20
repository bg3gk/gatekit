use crate::kit::{Item, Item::*};

pub struct Loadout {
    pub main: Item,
    pub off: Option<Item>,
    pub ranged: Item,
    pub ranged_off: Option<Item>,
}

pub const LOADOUTS: [Loadout; 3] = [
    Loadout {
        main: Shortsword,
        off: Some(Shield),
        ranged: HandCrossbow,
        ranged_off: Some(HandCrossbowPlusOne),
    },
    Loadout {
        main: Shortsword,
        off: Some(Dagger),
        ranged: HandCrossbow,
        ranged_off: Some(HandCrossbowPlusOne),
    },
    Loadout {
        main: Greatsword,
        off: None,
        ranged: Longbow,
        ranged_off: None,
    },
];

pub fn scroll_sets() -> [Vec<Item>; 3] {
    crate::loadouts::SCROLLS.map(|plan| {
        std::iter::once(Revivify)
            .chain(plan.steps.iter().map(|slot| slot.item()))
            .collect()
    })
}
