//! Stock Basic_Level_A templates shared with the offline resource audit.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Item {
    Shortsword,
    Dagger,
    Shield,
    Greatsword,
    Longbow,
    HandCrossbow,
    HandCrossbowPlusOne,
    Backpack,
    MageArmor,
    Grease,
    DetectThoughts,
    CharmPerson,
    Fireball,
    Invisibility,
    RayOfSickness,
    FeatherFall,
    Revivify,
}
use Item::*;

pub const ITEMS: [Item; 17] = [
    Shortsword,
    Dagger,
    Shield,
    Greatsword,
    Longbow,
    HandCrossbow,
    HandCrossbowPlusOne,
    Backpack,
    MageArmor,
    Grease,
    DetectThoughts,
    CharmPerson,
    Fireball,
    Invisibility,
    RayOfSickness,
    FeatherFall,
    Revivify,
];

impl Item {
    pub const fn root(self) -> &'static str {
        match self {
            Shortsword => "467ddb4f-6791-41fa-99f7-ee8620d63bbe",
            Dagger => "569b0f3d-abcd-4b01-aaf0-979091288163",
            Shield => "d2af60ea-1b72-4d25-a188-6d8bc4fe255b",
            Greatsword => "ecfb9f69-5bc3-402e-acd8-c91d57e28403",
            Longbow => "86e3d864-309c-4c17-ba38-877ce487d481",
            HandCrossbow => "a5d843ab-c3af-4e60-a925-bb2e15828938",
            HandCrossbowPlusOne => "d2f396c2-9b1b-4eea-bf21-2f25934f092d",
            Backpack => "47805d79-88f1-4933-86eb-f78f67cbc33f",
            MageArmor => "2ccab07d-0ccb-45e6-8f43-8ffb6a62da11",
            Grease => "094c9b7f-0b7d-4813-92ea-7267afb62b07",
            DetectThoughts => "126cc673-1151-4113-b1bf-98457233441b",
            CharmPerson => "2315f935-a188-4665-9ae0-986c7a9b0021",
            Fireball => "79d2bb95-53fc-4e41-a004-5e1b83db8de7",
            Invisibility => "6ed22182-90a6-418a-8aa7-909b9e77aa47",
            RayOfSickness => "22ef638a-206f-4874-8f68-e2a378df1158",
            FeatherFall => "82cbfcd2-cf80-4acd-9f1f-51835693b0e6",
            Revivify => "c1c3e4fb-d68c-4e10-afdc-d4550238d50e",
        }
    }
}
