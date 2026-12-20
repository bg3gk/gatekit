//! Fixed private experiments. The same order drives offline replay.
use crate::kit::Item;

#[derive(Debug, Clone, Copy)]
pub struct Plan {
    pub name: &'static str,
    pub steps: &'static [Slot],
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Slot {
    Shield,
    Main,
    Off,
    Inventory(Item),
}
use Slot::*;

pub const SHIELD: Plan = Plan {
    name: "shield",
    steps: &[Shield],
};
pub const CROSSBOWS: Plan = Plan {
    name: "crossbows",
    steps: &[Main, Off],
};
pub const COMBINED: Plan = Plan {
    name: "shield-and-crossbows",
    steps: &[Main, Off, Shield],
};

// Each group starts from the same unchanged inventory, which already
// contains Revivify. The first group is the surgery camera control.
pub const SCROLLS: [Plan; 3] = [
    Plan {
        name: "scrolls",
        steps: &[
            Inventory(Item::Fireball),
            Inventory(Item::RayOfSickness),
            Inventory(Item::FeatherFall),
        ],
    },
    Plan {
        name: "scrolls",
        steps: &[
            Inventory(Item::MageArmor),
            Inventory(Item::Grease),
            Inventory(Item::DetectThoughts),
        ],
    },
    Plan {
        name: "scrolls",
        steps: &[Inventory(Item::CharmPerson), Inventory(Item::Invisibility)],
    },
];

pub fn scrolls(selector: u64) -> Option<Plan> {
    SCROLLS
        .get(usize::try_from(selector.checked_sub(1)?).ok()?)
        .copied()
}

impl Slot {
    pub const fn item(self) -> Item {
        match self {
            Shield => Item::Shield,
            Main => Item::HandCrossbow,
            Off => Item::HandCrossbowPlusOne,
            Inventory(item) => item,
        }
    }
    pub const fn key(self) -> &'static str {
        match self {
            Shield => "melee_offhand",
            Main => "ranged_main",
            Off => "ranged_offhand",
            Inventory(_) => "inventory",
        }
    }
}
