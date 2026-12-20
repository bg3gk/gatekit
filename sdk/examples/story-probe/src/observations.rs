//! Bounded copies made while the engine still owns a mapping or event.
//! Addresses are never exported. No string representation is assumed for
//! an argument value, even when the declared type is GUIDSTRING.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess,
};

pub trait Memory {
    fn copy(&self, address: usize, out: &mut [u8]) -> bool;

    fn read<const N: usize>(&self, address: usize) -> Option<[u8; N]> {
        let mut out = [0; N];
        (address != 0 && address.checked_add(N).is_some() && self.copy(address, &mut out))
            .then_some(out)
    }

    fn pointer(&self, base: usize, offset: usize) -> Option<usize> {
        if base == 0 {
            return None;
        }
        let p = usize::from_le_bytes(self.read(base.checked_add(offset)?)?);
        (p != 0 && p.is_multiple_of(8)).then_some(p)
    }

    fn word(&self, base: usize, offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.read(base.checked_add(offset)?)?))
    }
}

pub struct Local;
impl Memory for Local {
    fn copy(&self, address: usize, out: &mut [u8]) -> bool {
        let mut count = 0;
        unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                address as _,
                out.as_mut_ptr().cast(),
                out.len(),
                &mut count,
            ) != 0
                && count == out.len()
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Signature {
    name: &'static str,
    ordinal: u32,
    kind: u32,
    types: &'static [u8],
}

const CALL: u32 = 1;
const QUERY: u32 = 2;
const EVENT: u32 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Read {
    UserCount,
    Host,
    Player,
    Region,
    Position,
    Count,
    FindItem,
    Owner,
    Template,
    EquippedItem,
    #[cfg(feature = "dialogue")]
    Exists,
    #[cfg(feature = "dialogue")]
    Character,
    #[cfg(any(feature = "dialogue", feature = "scrolls"))]
    Controlled,
    #[cfg(feature = "dialogue")]
    InParty,
    OnStage,
    InCombat,
    HasDialog,
}

const GAMEPLAY_STARTED: Signature = signature("LevelGameplayStarted", 1053, EVENT, &[4, 1]);

impl Read {
    const ALL: [Self; 5] = [
        Self::UserCount,
        Self::Host,
        Self::Player,
        Self::Region,
        Self::Position,
    ];
    const fn signature(self) -> Signature {
        match self {
            Self::UserCount => signature("GetUserCount", 728, QUERY, &[1]),
            Self::Host => signature("GetHostCharacter", 113, QUERY, &[6]),
            Self::Player => signature("IsPlayer", 172, QUERY, &[6, 1]),
            Self::Region => signature("GetRegion", 820, QUERY, &[5, 4]),
            Self::Position => signature("GetPosition", 543, QUERY, &[5, 3, 3, 3]),
            Self::Count => signature("TemplateIsInInventory", 334, QUERY, &[21, 5, 1]),
            Self::FindItem => signature("GetItemByTemplateInInventory", 337, QUERY, &[21, 5, 7]),
            Self::Owner => signature("GetInventoryOwner", 537, QUERY, &[5, 5]),
            Self::Template => signature("GetTemplate", 953, QUERY, &[5, 5]),
            Self::EquippedItem => signature("GetEquippedItem", 127, QUERY, &[6, 4, 7]),
            #[cfg(feature = "dialogue")]
            Self::Exists => signature("Exists", 551, QUERY, &[5, 1]),
            #[cfg(feature = "dialogue")]
            Self::Character => signature("IsCharacter", 553, QUERY, &[5, 1]),
            #[cfg(any(feature = "dialogue", feature = "scrolls"))]
            Self::Controlled => signature("IsControlled", 92, QUERY, &[6, 1]),
            #[cfg(feature = "dialogue")]
            Self::InParty => signature("IsInPartyWith", 105, QUERY, &[6, 6, 1]),
            Self::OnStage => signature("IsOnStage", 555, QUERY, &[5, 1]),
            Self::InCombat => signature("IsInCombat", 695, QUERY, &[5, 1]),
            Self::HasDialog => signature("GetHasOsirisDialog", 911, QUERY, &[5, 1]),
        }
    }

    pub fn handle(self) -> u32 {
        self.signature().handle()
    }
    pub fn types(self) -> &'static [u8] {
        self.signature().types
    }
    pub fn name(self) -> &'static str {
        self.signature().name
    }
    pub fn inputs(self) -> usize {
        match self {
            Self::UserCount | Self::Host => 0,
            Self::Count | Self::FindItem | Self::EquippedItem => 2,
            #[cfg(feature = "dialogue")]
            Self::InParty => 2,
            _ => 1,
        }
    }
}

const fn signature(name: &'static str, ordinal: u32, kind: u32, types: &'static [u8]) -> Signature {
    Signature {
        name,
        ordinal,
        kind,
        types,
    }
}

pub const EQUIP: Signature = signature("Equip", 80, CALL, &[6, 7, 1, 1, 1]);
pub const ADD: Signature = signature("TemplateAddTo", 340, CALL, &[21, 5, 1, 1]);
pub const EQUIPPED: Signature = signature("Equipped", 448, EVENT, &[7, 6]);
pub const ADDED: Signature = signature("TemplateAddedTo", 1195, EVENT, &[19, 5, 5, 4]);
pub const UNLOADING: Signature = signature("LevelUnloading", 1062, EVENT, &[4]);
pub const DIALOG_STARTED: Signature = signature("DialogStarted", 489, EVENT, &[11, 1]);
pub const DIALOG_ENDED: Signature = signature("DialogEnded", 495, EVENT, &[11, 1]);
pub const STOP: Signature = signature("DialogRequestStop", 474, CALL, &[5]);
pub const SET_FLAG: Signature = signature("SetFlag", 482, CALL, &[16, 5, 1, 1]);
pub const GET_FLAG: Signature = signature("GetFlag", 483, QUERY, &[16, 5, 1]);
pub const TO_ACTOR: Signature = signature("TeleportTo", 515, CALL, &[5, 5, 4, 1, 1, 1, 1, 1]);
pub const STAGE: Signature = signature("SetOnStage", 556, CALL, &[5, 1]);

// Candidate signatures from the retail story header. The observed row
// must independently supply the same name, id, arity and type bytes.
const EXPECTED: &[Signature] = &[
    #[cfg(all(feature = "scrolls", not(feature = "dialogue")))]
    Read::Controlled.signature(),
    EQUIP,
    Read::Host.signature(),
    Read::EquippedItem.signature(),
    Read::Player.signature(),
    signature("UseStarted", 242, EVENT, &[6, 7]),
    signature("TemplateUseStarted", 247, EVENT, &[6, 21, 7]),
    Read::Count.signature(),
    Read::FindItem.signature(),
    ADD,
    signature("IsLocked", 361, QUERY, &[7, 1]),
    signature("GetOwner", 385, QUERY, &[7, 6]),
    signature("GetCanPickUp", 395, QUERY, &[7, 1]),
    signature("IsPublicDomain", 424, QUERY, &[7, 1]),
    signature("IgnoreGenerics", 425, QUERY, &[7, 1]),
    EQUIPPED,
    signature("Unequipped", 449, EVENT, &[7, 6]),
    signature("DialogRequestStopForDialog", 473, CALL, &[11, 5]),
    STOP,
    SET_FLAG,
    GET_FLAG,
    DIALOG_STARTED,
    DIALOG_ENDED,
    TO_ACTOR,
    Read::Owner.signature(),
    Read::Position.signature(),
    Read::OnStage.signature(),
    STAGE,
    Read::InCombat.signature(),
    Read::UserCount.signature(),
    signature("IsTagged", 755, QUERY, &[5, 15, 1]),
    Read::Region.signature(),
    Read::HasDialog.signature(),
    Read::Template.signature(),
    GAMEPLAY_STARTED,
    signature("LevelLoaded", 1060, EVENT, &[4]),
    UNLOADING,
    signature("RequestCanUse", 1075, EVENT, &[6, 7, 1]),
    signature("StatusAttempt", 1086, EVENT, &[5, 4, 5, 1]),
    signature("StatusApplied", 1088, EVENT, &[5, 4, 5, 1]),
    signature("SavegameLoaded", 1093, EVENT, &[]),
    ADDED,
    signature(
        "StartDialog_Internal",
        1251,
        QUERY,
        &[11, 1, 5, 5, 5, 5, 5, 5, 1, 1, 1],
    ),
];

// Prospective calls and creation queries are metadata only. The dialogue
// observer cannot select or dispatch them through the Read enum.
#[cfg(feature = "dialogue")]
const SCENE: &[Signature] = &[
    Read::Exists.signature(),
    Read::Character.signature(),
    signature("CharacterMoveToAndTalk", 48, CALL, &[6, 5, 11, 4, 4, 3]),
    Read::Controlled.signature(),
    signature("MakePlayer", 94, CALL, &[6, 6, 1]),
    Read::InParty.signature(),
    signature("RequestDeleteTemporary", 193, CALL, &[6]),
    signature(
        "CharacterMoveToAndTalkRequestDialog",
        256,
        EVENT,
        &[6, 5, 11, 4],
    ),
    signature("CharacterMadePlayer", 275, EVENT, &[6]),
    signature("CharacterJoinedParty", 288, EVENT, &[6]),
    CREATE,
    VALID_POSITION,
    signature("MakePlayerActive", 681, CALL, &[6]),
    #[cfg(feature = "staging")]
    ENTERED,
    #[cfg(feature = "staging")]
    MARKER,
    #[cfg(feature = "staging")]
    signature("WentOnStage", 1079, EVENT, &[5, 1]),
];

#[cfg(feature = "dialogue")]
pub const CREATE: Signature = signature("CreateAt", 507, QUERY, &[5, 3, 3, 3, 1, 1, 4, 5]);
#[cfg(feature = "staging")]
pub const ENTERED: Signature = signature("EnteredLevel", 1063, EVENT, &[5, 19, 4]);
#[cfg(feature = "staging")]
pub const MARKER: Signature = signature("EntityEvent", 1077, EVENT, &[5, 4]);

#[cfg(feature = "dialogue")]
pub const VALID_POSITION: Signature = signature(
    "FindValidPosition",
    573,
    QUERY,
    &[3, 3, 3, 3, 5, 1, 3, 3, 3],
);

#[cfg(feature = "guide-check")]
pub const TELEPORT: Signature = signature(
    "TeleportToPosition",
    514,
    CALL,
    &[5, 3, 3, 3, 4, 1, 1, 1, 1, 1],
);
#[cfg(feature = "guide-check")]
pub const IN_TRIGGER: Signature = signature("IsInTrigger", 571, QUERY, &[5, 8, 1]);
#[cfg(feature = "guide-check")]
pub const TARGET_IN_TRIGGER: Signature =
    signature("PositionIsInTrigger", 572, QUERY, &[3, 3, 3, 8, 1]);
#[cfg(any(feature = "guide-check", feature = "volo-check"))]
pub const CONDITIONS: [Signature; 5] = [
    signature("IsDead", 29, QUERY, &[6, 1]),
    signature("CanMove", 71, QUERY, &[6, 1]),
    signature("IsMovementBlocked", 72, QUERY, &[6, 1]),
    signature("IsDialogueBlocked", 171, QUERY, &[6, 1]),
    signature("IsInForceTurnBasedMode", 923, QUERY, &[6, 1]),
];
#[cfg(feature = "guide-check")]
pub const ENTER_TRIGGER: Signature = signature("EnteredTrigger", 266, EVENT, &[6, 8]);
#[cfg(any(feature = "guide-check", feature = "volo-check"))]
pub const DIALOG_JOINED: Signature = signature("DialogActorJoined", 497, EVENT, &[11, 1, 5, 1]);
#[cfg(any(feature = "guide-entry", feature = "volo-check"))]
pub const RESERVED: Signature = signature("IsSpeakerReserved", 1262, QUERY, &[5, 1]);
#[cfg(feature = "volo-check")]
pub const FLAG_NAME: Signature = signature("GetFlagName", 487, QUERY, &[16, 4]);
#[cfg(feature = "volo-check")]
pub const DISTANCE: Signature = signature("GetDistanceTo", 545, QUERY, &[5, 5, 3]);
#[cfg(feature = "volo-check")]
pub const TELEPORTED: Signature = signature("Teleported", 226, EVENT, &[6, 6, 3, 3, 3, 3, 3, 3, 4]);
#[cfg(feature = "volo-check")]
pub const DIALOG_FAILED: Signature = signature("DialogRequestFailed", 496, EVENT, &[11, 1]);
#[cfg(feature = "volo-check")]
pub const DIALOG_LEFT: Signature = signature("DialogActorLeft", 499, EVENT, &[11, 1, 5, 1]);
#[cfg(any(feature = "volo-interaction", feature = "camp-check"))]
pub mod interaction {
    use super::*;

    pub const REQUEST: Signature = signature("DialogStartRequested", 501, EVENT, &[5, 5]);
    pub const ACTIVE: Signature = signature("SpeakerGetDialog", 1263, QUERY, &[5, 1, 11, 1]);
    pub const AUTOMATED: Signature = signature("DialogIsAutomated", 1264, QUERY, &[11, 1]);
    pub const LINES: Signature = signature("DialogSpeakerHasLines", 1265, QUERY, &[11, 1, 1]);
    pub const HAS_DEFAULT: Signature = signature("GetHasDefaultDialog", 1286, QUERY, &[6, 1]);
    pub const DEFAULT: Signature = signature("GetDefaultDialog", 1287, QUERY, &[6, 11]);
    pub const READS: [Signature; 5] = [ACTIVE, AUTOMATED, LINES, HAS_DEFAULT, DEFAULT];
}
#[cfg(feature = "volo-check")]
const VOLO: &[Signature] = &[
    FLAG_NAME,
    DISTANCE,
    signature("FlagSet", 504, EVENT, &[16, 5, 1]),
    signature("FlagCleared", 505, EVENT, &[16, 5, 1]),
    DIALOG_FAILED,
    DIALOG_LEFT,
    TELEPORTED,
];
#[cfg(feature = "guide-check")]
const GUIDE: &[Signature] = &[TELEPORT, IN_TRIGGER, TARGET_IN_TRIGGER, ENTER_TRIGGER];

fn signatures() -> impl Iterator<Item = &'static Signature> {
    let rows = EXPECTED.iter();
    #[cfg(feature = "dialogue")]
    let rows = rows.chain(SCENE);
    #[cfg(feature = "guide-check")]
    let rows = rows.chain(GUIDE);
    #[cfg(feature = "volo-check")]
    let rows = rows.chain(VOLO);
    #[cfg(any(feature = "volo-interaction", feature = "camp-check"))]
    let rows = rows
        .chain(&interaction::READS)
        .chain([&interaction::REQUEST]);
    #[cfg(any(feature = "guide-check", feature = "volo-check"))]
    let rows = rows.chain(&CONDITIONS).chain([&DIALOG_JOINED]);
    #[cfg(any(feature = "guide-entry", feature = "volo-check"))]
    let rows = rows.chain([&RESERVED]);
    rows
}

impl Signature {
    #[cfg(any(feature = "guide-check", feature = "volo-check"))]
    pub fn name(self) -> &'static str {
        self.name
    }
    pub fn handle(self) -> u32 {
        0x8000_0000 | (self.ordinal << 3) | self.kind
    }
    #[cfg(any(feature = "equipment", feature = "staging"))]
    pub fn types(self) -> &'static [u8] {
        self.types
    }
}

const NAME_LIMIT: usize = 64;

fn name(memory: &impl Memory, address: usize) -> Option<[u8; NAME_LIMIT]> {
    if let Some(text) = memory.read(address) {
        return Some(text);
    }
    // A name can end immediately before a page boundary.
    let mut text = [0; NAME_LIMIT];
    for (i, byte) in text.iter_mut().enumerate() {
        *byte = memory.read::<1>(address.checked_add(i)?)?[0];
        if *byte == 0 {
            break;
        }
    }
    Some(text)
}

#[test]
fn every_selected_row_fits_with_a_terminator() {
    for s in signatures() {
        assert!(s.name.len() < NAME_LIMIT, "{}", s.name);
    }
}

fn pointer(bytes: &[u8]) -> usize {
    usize::from_le_bytes(bytes[..8].try_into().unwrap())
}

#[derive(Default)]
pub struct Table {
    events: BTreeMap<u32, (Signature, u8)>,
    verified: BTreeSet<u32>,
    attempted: bool,
    pub report: Value,
}

pub fn mappings(memory: &impl Memory, address: usize, count: u32) -> Result<Table, &'static str> {
    if !(1..=20_000).contains(&count) || address == 0 || !address.is_multiple_of(8) {
        return Err("invalid table bounds");
    }
    let mut bytes = vec![0; count as usize * 24];
    if address.checked_add(bytes.len()).is_none() || !memory.copy(address, &mut bytes) {
        return Err("unreadable table");
    }
    let mut ids = BTreeSet::new();
    let mut selected = BTreeMap::new();
    for row in bytes.as_chunks::<24>().0 {
        let handle = u32::from_le_bytes(row[8..12].try_into().unwrap());
        if !ids.insert(handle) {
            return Err("duplicate handle");
        }
        let raw = name(memory, pointer(row)).ok_or("unreadable name")?;
        let key = raw.split(|&b| b == 0).next().unwrap();
        let Some(expected) = signatures().find(|s| key == s.name.as_bytes()) else {
            continue;
        };
        let arity = u32::from_le_bytes(row[12..16].try_into().unwrap());
        if arity > 32 {
            return Err("oversized signature");
        }
        let mut types = vec![0; arity as usize];
        let at = pointer(&row[16..]);
        if arity != 0
            && (at == 0 || at.checked_add(types.len()).is_none() || !memory.copy(at, &mut types))
        {
            return Err("unreadable types");
        }
        if selected.insert(expected.name, (handle, types)).is_some() {
            return Err("duplicate selected name");
        }
    }
    let mut missing = vec![];
    let mut events = BTreeMap::new();
    let mut verified = BTreeSet::new();
    let mut rows = vec![];
    for expected in signatures() {
        let Some((handle, types)) = selected.get(expected.name) else {
            missing.push(expected.name);
            continue;
        };
        let matched = *handle == expected.handle() && types == expected.types;
        rows.push(json!({"name":expected.name,"id":format!("{handle:08x}"),"types":types,"match":matched}));
        if matched && expected.kind == EVENT {
            events.insert(*handle, (*expected, 0));
        }
        if matched {
            verified.insert(*handle);
        }
    }
    Ok(Table {
        events,
        verified,
        attempted: false,
        report: json!({"count":count,"rows":rows,"missing":missing}),
    })
}

impl Table {
    #[cfg(any(feature = "scrolls", feature = "guide-check", feature = "volo-check"))]
    pub fn complete(&self) -> bool {
        signatures().all(|s| self.verified.contains(&s.handle()))
    }
    #[cfg(all(feature = "actor-experiment", not(feature = "equipment")))]
    pub fn actor(&self) -> bool {
        self.staging()
            && self.dialogue()
            && self.inventory()
            && [CREATE, ENTERED, MARKER, UNLOADING]
                .iter()
                .all(|s| self.verified.contains(&s.handle()))
    }
    #[cfg(feature = "staging")]
    pub fn staging(&self) -> bool {
        [
            VALID_POSITION,
            Read::Controlled.signature(),
            Read::InParty.signature(),
        ]
        .into_iter()
        .all(|r| self.verified.contains(&r.handle()))
    }
    #[cfg(feature = "dialogue")]
    pub fn dialogue(&self) -> bool {
        [
            Read::Exists,
            Read::Character,
            Read::OnStage,
            Read::InCombat,
            Read::HasDialog,
            Read::Template,
            Read::Region,
            Read::Position,
        ]
        .into_iter()
        .all(|r| self.verified.contains(&r.handle()))
    }
    #[cfg(any(feature = "equipment", feature = "paired-daggers"))]
    pub fn equipment(&self) -> bool {
        self.inventory()
            && [
                ADD,
                EQUIP,
                ADDED,
                EQUIPPED,
                UNLOADING,
                Read::EquippedItem.signature(),
            ]
            .into_iter()
            .all(|s| self.verified.contains(&s.handle()))
    }
    #[cfg(feature = "inventory")]
    pub fn inventory(&self) -> bool {
        [Read::Count, Read::FindItem, Read::Owner, Read::Template]
            .into_iter()
            .all(|r| self.verified.contains(&r.handle()))
    }

    pub fn take_start(
        &mut self,
        memory: &impl Memory,
        id: u32,
        args: usize,
        same_thread: bool,
    ) -> bool {
        if id != GAMEPLAY_STARTED.handle()
            || self.attempted
            || !same_thread
            || !Read::ALL
                .iter()
                .all(|r| self.verified.contains(&r.handle()))
            || !self.events.contains_key(&id)
            || !args.is_multiple_of(8)
        {
            return false;
        }
        // Only the retail event with the exact two-node chain and zero editor flag.
        let Some(first) = memory.read::<24>(args) else {
            return false;
        };
        let next = pointer(&first);
        if first[16..19] != [4, 0, 1] || !next.is_multiple_of(8) {
            return false;
        }
        let Some(second) = memory.read::<24>(next) else {
            return false;
        };
        if pointer(&second) != 0 || second[16..19] != [1, 0, 0] || second[8..12] != [0; 4] {
            return false;
        }
        self.attempted = true;
        true
    }

    pub fn sample(&mut self, memory: &impl Memory, handle: u32, mut arg: usize) -> Option<Value> {
        let (expected, samples) = self.events.get_mut(&handle)?;
        if *samples >= 8 {
            return None;
        }
        *samples += 1;
        let mut tags = vec![];
        let mut flags = vec![];
        let mut valid = true;
        for &declared in expected.types {
            let Some(node) = memory.read::<24>(arg).filter(|_| arg.is_multiple_of(8)) else {
                valid = false;
                break;
            };
            let tag = u16::from_le_bytes([node[16], node[17]]);
            tags.push(tag);
            flags.push(node[18]);
            valid &= tag == u16::from(declared);
            arg = pointer(&node);
        }
        Some(
            json!({"name":expected.name, "id":format!("{handle:08x}"), "sample":samples,
            "tags":tags, "byte18":flags, "match":valid && arg==0}),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct World {
    server: usize,
    machine: usize,
    state: usize,
    world: usize,
    table: usize,
    status: u32,
    bit: u8,
    stable: bool,
}

impl World {
    pub fn loaded(self, expected: usize) -> bool {
        self.stable && self.table == expected && self.status == 13 && self.bit == 1
    }
}

pub fn world(memory: &impl Memory, base: usize, offset: usize) -> Option<World> {
    let server = memory.pointer(base, offset)?;
    let machine = memory.pointer(server, 0xa0)?;
    let state = memory.pointer(machine, 8)?;
    let table = memory.pointer(state, 0)?.checked_sub(base)?;
    let status = memory.word(machine, 0x10)?;
    let world = memory.pointer(server, 0x2b0)?;
    let bit = memory.read::<1>(world.checked_add(0x191)?)?[0];
    let stable = memory.pointer(base, offset)? == server
        && memory.pointer(server, 0xa0)? == machine
        && memory.pointer(machine, 8)? == state
        && memory.word(machine, 0x10)? == status
        && memory.pointer(state, 0)?.checked_sub(base)? == table
        && memory.pointer(server, 0x2b0)? == world
        && memory.read::<1>(world.checked_add(0x191)?)?[0] == bit;
    Some(World {
        server,
        machine,
        state,
        world,
        table,
        status,
        bit,
        stable,
    })
}

pub fn server(memory: &impl Memory, base: usize, offset: usize, expected: usize) -> Option<Value> {
    let w = world(memory, base, offset)?;
    Some(
        json!({"rva":format!("{:x}",w.table),"status":w.status,"byte401":w.bit,
        "stable":w.stable,"matches_loaded_sample":w.loaded(expected)}),
    )
}
