//! The provider publishes one immutable row per observed equipment slot.
//! IDs are opaque and meaningful only in this world and generation.
pub const VISIBILITY_SLOTS: [&str; 4] = [
    "MeleeMainHand",
    "MeleeOffHand",
    "RangedMainHand",
    "RangedOffHand",
];

impl visibility::Resolution {
    /// A listener proposes a value. Only Host can assign a receipt.
    pub const fn propose(visible: Option<bool>) -> Self {
        Self {
            choice: match visible {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            },
            receipt: 0,
        }
    }
}

crate::service! {
    pub mod visibility {
        operation: "gatekit/equipment.visibility",
        generation: 1,
        side: "client",
        phase: "visibility",
        description: "Propose visibility of an equipped item for this actor and view. Slots 0–3 are melee main, melee off, ranged main and ranged off. Zero abstains, one hides and two shows. Drawn items stay under game control. An unresolved conflict leaves the game baseline in force.",
        request Observation {
            world:u64, subject:u64, item:u64, model:u64, skeleton:u64, generation:u64,
            camera:u64, slot:u8, view:u8, drawn:u8, cinematic:u8, dialogue:u8, visible:u8, proposal:u8
        },
        response Resolution { choice:u8, receipt:u64 }
    }
}

crate::service! {
    pub mod receipt {
        operation: "gatekit/equipment.receipt",
        generation: 1,
        side: "client",
        phase: "visibility",
        description: "Confirm the row operation and report a separate read of the slot. Applied and observed use 0 for unknown, 1 for hidden and 2 for visible. A zero receipt has no pending decision. A slot observation does not establish final pixels.",
        request Outcome { receipt:u64, applied:u8, observed:u8 },
        response Confirmation { accepted:u8 }
    }
}

crate::service! {
    pub mod withdraw {
        operation: "gatekit/equipment.withdraw",
        generation: 1,
        side: "client",
        phase: "visibility",
        description: "End one equipment observation when a slot disappears or leaves coverage. Use the previous observation's identity. Accepted confirms processing, including an already expired identity. Other slots, views and replacement generations stay live.",
        request Withdrawal {
            world:u64, subject:u64, item:u64, generation:u64, camera:u64, slot:u8, view:u8
        },
        response Acknowledgement { accepted:u8 }
    }
}

impl From<&visibility::Observation> for withdraw::Withdrawal {
    fn from(row: &visibility::Observation) -> Self {
        Self {
            world: row.world,
            subject: row.subject,
            item: row.item,
            generation: row.generation,
            camera: row.camera,
            slot: row.slot,
            view: row.view,
        }
    }
}
