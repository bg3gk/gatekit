use gatekit_sdk::{extension, extensions::Contract, service};

service! {
    pub mod adjust {
        operation: "gatekit/reputation/adjust",
        generation: 1, side: "client", phase: "transform",
        description: "Propose a Lantern Guild point change before writing. Abstain (0), replace (1) or cancel (2). Conflicting replacements keep the original.",
        request Snapshot {
            uuid: [u8; 16], instance: u64, revision: u64, before: i32, original: i32
        },
        response Offer { kind: u8, value: i32 }
    }
}

pub const ADJUST: Contract<adjust::Snapshot, adjust::Offer> = extension!(
    adjust,
    Cheat,
    r#"{"uuid":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1],"instance":"1","revision":"0","before":0,"original":12}"#,
    cancel
);
